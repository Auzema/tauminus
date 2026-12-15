// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command history: an SQLite database with a full-text index,
//! encrypted page by page with SQLCipher under a key the vault holds.
//!
//! Every page, the write-ahead log included, is encrypted, so the file says
//! nothing without the key. Deleted rows are overwritten (`secure_delete`),
//! and so are their words in the index (FTS5 `secure-delete`). Searches use
//! FTS5 with diacritics folded, `đ` included, so "dang nhap" finds "đăng
//! nhập". A hidden index column holds a token per host and per exit status,
//! so those filters intersect posting lists instead of scanning. Each row
//! also keeps when it was stored, which never decreases with the rowid, so
//! a start time becomes a rowid bound. A row may name the command's full
//! output, kept in a sealed file of its own (ADR 0048), with its size and
//! whether it was cut.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::Path;
use std::time::{Duration, Instant};

use parking_lot::FairMutex;

use rusqlite::{Connection, OptionalExtension, params};
use tauminus_app::history::Forgotten;
use tauminus_domain::command_output::{FullOutput, OutputId};
use tauminus_domain::{
    EXCERPT_FROM, ExitFilter, HistoryEntry, HistoryHit, HistoryQuery, Retention,
};

use crate::vault::SecretKey;

mod key;
mod pending;

pub use pending::{HistoryKeyPair, Pending, PendingLog};

const SCHEMA_VERSION: i64 = 3;
const DAY_MS: i64 = 24 * 60 * 60 * 1000;

#[derive(Debug, thiserror::Error)]
pub enum HistoryError {
    /// The key does not open the database, or the file is not one.
    #[error("the history key does not open the history file")]
    WrongKey,
    #[error("the history file: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("the history file: {0}")]
    Io(#[from] std::io::Error),
    #[error("the history file is damaged: {0}")]
    Corrupt(String),
    /// Another connection has the file open; trying later works.
    #[error("the history file is open elsewhere")]
    Busy,
}

/// The open history database. Calls block on SQLite: run them off the
/// async workers.
pub struct HistoryDb {
    /// Writes. Handed over in turn: a long prune or clear takes it one
    /// chunk at a time, and a waiting record gets it between chunks.
    conn: FairMutex<Connection>,
    /// Reads, on their own connection: with the write-ahead log, a search
    /// reads the last commit and never waits for a write.
    reader: FairMutex<Connection>,
}

impl std::fmt::Debug for HistoryDb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HistoryDb").finish_non_exhaustive()
    }
}

impl HistoryDb {
    /// Opens or creates the database at `path` with `key`.
    pub fn open(path: &Path, key: &SecretKey) -> Result<Self, HistoryError> {
        if let Some(dir) = path.parent() {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            builder.create(dir)?;
        }
        let mut conn = connect(path, key)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        initialize(&mut conn)?;
        let reader = connect(path, key)?;
        reader.execute_batch("PRAGMA query_only = ON;")?;
        Ok(Self {
            conn: FairMutex::new(conn),
            reader: FairMutex::new(reader),
        })
    }

    /// Encrypts the database at `path` under `new` in place of `old`, as a
    /// password change asks. SQLCipher rewrites every page in one write
    /// transaction, under a rollback journal: the write-ahead log is
    /// checkpointed and turned off first, which fails while any other
    /// connection has the file open, so nothing reads it half rewritten. A
    /// crash leaves it under one key or the other. O(file size), 12 to
    /// 18 ms a MiB, with as much free disk again for the journal.
    pub fn rekey(path: &Path, old: &SecretKey, new: &SecretKey) -> Result<(), HistoryError> {
        let busy = || HistoryError::Busy;
        let conn = connect(path, old)?;
        conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        let mode: String = conn
            .query_row("PRAGMA journal_mode = DELETE", [], |r| r.get(0))
            .map_err(|_| busy())?;
        if !mode.eq_ignore_ascii_case("delete") {
            return Err(busy());
        }
        let rekeyed = key::rekey(&conn, new);
        // Back to the log, under whichever key the file is now.
        let _ = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get::<_, String>(0));
        drop(conn);
        moved(path, new, rekeyed)
    }

    /// Adds `entries` in one transaction, stored at `now_ms`. O(k) rows
    /// plus their index updates.
    pub fn insert(&self, entries: &[HistoryEntry], now_ms: i64) -> Result<(), HistoryError> {
        self.insert_while(entries, now_ms, &|| true).map(|_| ())
    }

    /// As [`HistoryDb::insert`], when `open` still holds once the writer
    /// is taken, which may be seconds later during a forget: `false` when it
    /// does not, and nothing was stored.
    pub fn insert_while(
        &self,
        entries: &[HistoryEntry],
        now_ms: i64,
        open: &dyn Fn() -> bool,
    ) -> Result<bool, HistoryError> {
        let mut conn = self.lock();
        if !open() {
            return Ok(false);
        }
        let tx = conn.transaction()?;
        {
            // Never before the last row's, even if the clock went back, nor
            // before the command started: a stored time that only grows with
            // the rowid, and is never before `at`, bounds searches by start.
            let last: Option<i64> =
                tx.query_row("SELECT max(recorded) FROM entries", [], |r| r.get(0))?;
            let mut recorded = now_ms.max(last.unwrap_or(i64::MIN));
            let mut add = tx.prepare_cached(
                "INSERT INTO entries (host, label, at, exit, command, output, size, meta, recorded, project, session,
                                      full_output, full_bytes, full_cut)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            )?;
            for entry in entries {
                let entry = entry.clone().bounded();
                if entry.command.is_empty() {
                    continue;
                }
                let host = entry.host.as_deref().unwrap_or("");
                recorded = recorded.max(entry.at_ms);
                let mut meta = format!("{} {}", scope_token('h', host), exit_token(entry.exit));
                for (kind, value) in [('p', &entry.project), ('s', &entry.session)] {
                    if let Some(value) = value {
                        meta.push(' ');
                        meta.push_str(&scope_token(kind, value));
                    }
                }
                add.execute(params![
                    host,
                    entry.label,
                    entry.at_ms,
                    entry.exit,
                    entry.command,
                    entry.output,
                    i64::try_from(entry.size()).unwrap_or(i64::MAX),
                    meta,
                    recorded,
                    entry.project,
                    entry.session,
                    entry.full_output.as_ref().map(|f| f.id.as_str()),
                    entry
                        .full_output
                        .as_ref()
                        .map(|f| i64::try_from(f.bytes).unwrap_or(i64::MAX)),
                    entry.full_output.as_ref().map(|f| f.cut),
                ])?;
            }
        }
        tx.commit()?;
        Ok(true)
    }

    /// Newest first. Words, host, and exit status are one FTS5 match, read
    /// in rowid order so it stops at `limit`; a start time bounds the rowids
    /// from below. A query with none of them reads the newest rows.
    /// O(limit + log n) when matches are dense, and no worse than the
    /// matches stored since the start time when they are not.
    pub fn recent_commands(&self, host: &str) -> Result<Vec<String>, HistoryError> {
        let conn = self.reader.lock();
        let mut statement=conn.prepare_cached(
            "SELECT command FROM entries WHERE host = ?1 AND (host != '' OR label = 'Local') ORDER BY id DESC LIMIT 5000"
        )?;
        Ok(statement
            .query_map([host], |row| row.get(0))?
            .collect::<Result<Vec<_>, _>>()?)
    }

    pub fn search(&self, query: &HistoryQuery) -> Result<Vec<HistoryHit>, HistoryError> {
        let conn = self.reader.lock();
        let Some(low) = first_rowid_since(&conn, query.from_ms)? else {
            return Ok(Vec::new());
        };
        let high = i64::MAX;
        let row = |r: &rusqlite::Row<'_>| {
            let host: String = r.get(1)?;
            let head: String = r.get(6)?;
            let full_output = full_output(r.get(9)?, r.get(10)?, r.get(11)?);
            let hit = HistoryHit {
                id: r.get(0)?,
                host: (!host.is_empty()).then_some(host),
                project: r.get(7)?,
                session: r.get(8)?,
                label: r.get(2)?,
                at_ms: r.get(3)?,
                exit: r.get(4)?,
                command: r.get(5)?,
                // An excerpt of the output's start, found in Rust: FTS5's
                // snippet() reads the whole output, at a cost that grows
                // with the square of the words searched.
                snippet: query.excerpt(&head),
                full_output,
            };
            Ok(hit)
        };
        let limit = i64::from(query.limit);
        let times = (
            query.from_ms.unwrap_or(i64::MIN),
            query.to_ms.unwrap_or(i64::MAX),
        );
        let hits = if let Some(fts) = fts_match(query) {
            let mut statement = conn.prepare_cached(
                "SELECT e.id, e.host, e.label, e.at, e.exit, e.command,
                        substr(e.output, 1, ?7), e.project, e.session,
                        e.full_output, e.full_bytes, e.full_cut
                 FROM entries_fts JOIN entries e ON e.id = entries_fts.rowid
                 WHERE entries_fts MATCH ?1
                   AND entries_fts.rowid BETWEEN ?2 AND ?3
                   AND e.at BETWEEN ?4 AND ?5
                 ORDER BY entries_fts.rowid DESC LIMIT ?6",
            )?;
            statement
                .query_map(
                    params![
                        fts,
                        low,
                        high,
                        times.0,
                        times.1,
                        limit,
                        i64::try_from(EXCERPT_FROM).unwrap_or(i64::MAX)
                    ],
                    row,
                )?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            let mut statement = conn.prepare_cached(
                "SELECT e.id, e.host, e.label, e.at, e.exit, e.command, '', e.project, e.session,
                        e.full_output, e.full_bytes, e.full_cut
                 FROM entries e
                 WHERE e.id BETWEEN ?1 AND ?2 AND e.at BETWEEN ?3 AND ?4
                 ORDER BY e.id DESC LIMIT ?5",
            )?;
            statement
                .query_map(params![low, high, times.0, times.1, limit], row)?
                .collect::<Result<Vec<_>, _>>()?
        };
        Ok(hits)
    }

    /// One command's full output, for showing a result.
    pub fn output(&self, id: i64) -> Result<Option<String>, HistoryError> {
        Ok(self
            .reader
            .lock()
            .query_row("SELECT output FROM entries WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?)
    }

    /// Drops commands older than the retention, then the oldest until the
    /// text fits the size cap. Returns how many went. The byte total is kept
    /// by triggers, so a history under its cap costs O(1); dropping k rows
    /// costs O(k), in chunks that let recording and searching in between.
    pub fn prune(&self, retention: Retention, now_ms: i64) -> Result<u64, HistoryError> {
        self.prune_while(retention, now_ms, &|| true)
    }

    /// As [`HistoryDb::prune`], stopping between chunks once `open` no
    /// longer holds: a vault locked meanwhile leaves the rest for later.
    pub fn prune_while(
        &self,
        retention: Retention,
        now_ms: i64,
        open: &dyn Fn() -> bool,
    ) -> Result<u64, HistoryError> {
        let mut removed = 0;
        if retention.max_days > 0 {
            let cutoff = now_ms.saturating_sub(i64::from(retention.max_days) * DAY_MS);
            removed += self.delete_chunks(
                "DELETE FROM entries WHERE id IN (
                     SELECT id FROM entries INDEXED BY entries_at WHERE at < ?1 LIMIT ?2)",
                cutoff,
                open,
            )?;
        }
        let max = i64::try_from(retention.max_bytes).unwrap_or(i64::MAX);
        let mut chunk = Chunk::default();
        while open() {
            let conn = self.lock();
            let started = Instant::now();
            let total: i64 = conn.query_row("SELECT bytes FROM stats", [], |r| r.get(0))?;
            if total <= max {
                break;
            }
            // The oldest rows that free enough, at most a chunk of them.
            let mut excess = total - max;
            let mut last = None;
            {
                let mut oldest =
                    conn.prepare_cached("SELECT id, size FROM entries ORDER BY id LIMIT ?1")?;
                let mut rows = oldest.query([chunk.rows])?;
                while let Some(row) = rows.next()? {
                    last = Some(row.get::<_, i64>(0)?);
                    excess -= row.get::<_, i64>(1)?;
                    if excess <= 0 {
                        break;
                    }
                }
            }
            let Some(last) = last else {
                break;
            };
            removed += conn.execute("DELETE FROM entries WHERE id <= ?1", [last])?;
            drop(conn);
            chunk.took(started.elapsed());
        }
        Ok(removed as u64)
    }

    /// Runs a deletion of at most `?2` rows until it deletes nothing, taking
    /// the connection for one chunk at a time. With secure-delete on, each
    /// row's words leave the index too, which costs 1 to 30 ms a row on a
    /// large index, so chunks are sized by the time they take.
    fn delete_chunks(
        &self,
        sql: &str,
        param: impl rusqlite::ToSql,
        open: &dyn Fn() -> bool,
    ) -> Result<usize, HistoryError> {
        self.delete_chunks_naming(sql, param, open, None)
    }

    /// As [`Self::delete_chunks`]; with `named`, `sql` returns each deleted
    /// row's `full_output`, and the valid ones are added to it.
    fn delete_chunks_naming(
        &self,
        sql: &str,
        param: impl rusqlite::ToSql,
        open: &dyn Fn() -> bool,
        mut named: Option<&mut Vec<OutputId>>,
    ) -> Result<usize, HistoryError> {
        let mut removed = 0;
        let mut chunk = Chunk::default();
        loop {
            if !open() {
                return Ok(removed);
            }
            let conn = self.lock();
            let started = Instant::now();
            let mut statement = conn.prepare_cached(sql)?;
            let n = match named.as_deref_mut() {
                None => statement.execute(rusqlite::params![&param, chunk.rows])?,
                Some(named) => {
                    let mut rows = statement.query(rusqlite::params![&param, chunk.rows])?;
                    let mut n = 0;
                    while let Some(row) = rows.next()? {
                        n += 1;
                        if let Some(id) = row.get::<_, Option<String>>(0)?
                            && let Ok(id) = OutputId::parse(&id)
                        {
                            named.push(id);
                        }
                    }
                    n
                }
            };
            drop(statement);
            drop(conn);
            chunk.took(started.elapsed());
            removed += n;
            if n == 0 {
                return Ok(removed);
            }
        }
    }

    /// Forgets one saved host's commands (`""` for local and ad hoc
    /// sessions), or every command, from the rows and from the index. One
    /// host's rows go in chunks, so recording and searching go on meanwhile,
    /// and then the index is merged, which drops their words; everything
    /// goes at once, with one reset of the index.
    pub fn clear(&self, host: Option<&str>) -> Result<u64, HistoryError> {
        Ok(self.forget(host)?.removed)
    }

    pub fn clear_session(&self, session: &str) -> Result<u64, HistoryError> {
        Ok(self.forget_session(session)?.removed)
    }

    /// As [`Self::clear`], with the full outputs the deleted rows named,
    /// read as they are deleted.
    pub fn forget(&self, host: Option<&str>) -> Result<Forgotten, HistoryError> {
        self.clear_where(host.map(|id| {
            (
                "SELECT id FROM entries INDEXED BY entries_host WHERE host = ?1 LIMIT ?2",
                id,
            )
        }))
    }

    /// As [`Self::clear_session`], with the full outputs the deleted rows
    /// named.
    pub fn forget_session(&self, session: &str) -> Result<Forgotten, HistoryError> {
        self.clear_where(Some((
            "SELECT id FROM entries WHERE session = ?1 LIMIT ?2",
            session,
        )))
    }

    fn clear_where(&self, selection: Option<(&str, &str)>) -> Result<Forgotten, HistoryError> {
        let mut outputs = Vec::new();
        let removed = if let Some((select, value)) = selection {
            // Row by row, secure-delete rewrites index pages for each row;
            // in bulk it is cheaper to leave tombstones and then merge the
            // whole index below, which drops the deleted words with them.
            self.lock().execute_batch(
                "INSERT INTO entries_fts (entries_fts, rank) VALUES ('secure-delete', 0);",
            )?;
            let removed = self.delete_chunks_naming(
                &format!("DELETE FROM entries WHERE id IN ({select}) RETURNING full_output"),
                value,
                &|| true,
                Some(&mut outputs),
            );
            // Whatever happened, word-by-word deletion comes back on and the
            // index is merged, which drops the deleted rows' words. The
            // merge holds the writer for O(index size), seconds on a large
            // history; searches read meanwhile, and records wait.
            let restored = self.lock().execute_batch(
                "INSERT INTO entries_fts (entries_fts, rank) VALUES ('secure-delete', 1);
                 INSERT INTO entries_fts (entries_fts) VALUES ('optimize');",
            );
            let removed = removed?;
            restored?;
            removed
        } else {
            let mut conn = self.lock();
            let tx = conn.transaction()?;
            tx.execute_batch(
                "DROP TRIGGER entries_removed;
                 INSERT INTO entries_fts (entries_fts) VALUES ('delete-all');",
            )?;
            {
                // In the same transaction as the delete: none is missed.
                let mut named = tx.prepare(
                    "SELECT full_output FROM entries INDEXED BY entries_full
                     WHERE full_output IS NOT NULL",
                )?;
                for id in named.query_map([], |r| r.get::<_, String>(0))? {
                    if let Ok(id) = OutputId::parse(&id?) {
                        outputs.push(id);
                    }
                }
            }
            let removed = tx.execute("DELETE FROM entries", [])?;
            tx.execute_batch(REMOVED_TRIGGER)?;
            tx.commit()?;
            removed
        };
        // Hand the freed, zeroed pages back.
        self.lock()
            .execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
        Ok(Forgotten {
            removed: removed as u64,
            outputs,
        })
    }

    /// Every full output a command names. O(rows naming one), from the
    /// partial index.
    pub fn named_outputs(&self) -> Result<HashSet<OutputId>, HistoryError> {
        let conn = self.reader.lock();
        let mut statement = conn.prepare_cached(
            "SELECT full_output FROM entries INDEXED BY entries_full
             WHERE full_output IS NOT NULL",
        )?;
        let mut ids = HashSet::new();
        for id in statement.query_map([], |r| r.get::<_, String>(0))? {
            if let Ok(id) = OutputId::parse(&id?) {
                ids.insert(id);
            }
        }
        Ok(ids)
    }

    /// Commands name no full output any more, as when every one was
    /// deleted; how many did. In chunks, so recording goes on meanwhile.
    pub fn unlink_outputs(&self) -> Result<u64, HistoryError> {
        // Every id sorts after "": the term reads the partial index only.
        let unlinked = self.delete_chunks(
            "UPDATE entries SET full_output = NULL, full_bytes = NULL, full_cut = NULL
             WHERE id IN (SELECT id FROM entries INDEXED BY entries_full
                          WHERE full_output > ?1 LIMIT ?2)",
            "",
            &|| true,
        )?;
        Ok(unlinked as u64)
    }

    /// How many commands are kept.
    pub fn count(&self) -> Result<u64, HistoryError> {
        let n: i64 = self
            .reader
            .lock()
            .query_row("SELECT count(*) FROM entries", [], |r| r.get(0))?;
        Ok(u64::try_from(n).unwrap_or(0))
    }

    fn lock(&self) -> parking_lot::FairMutexGuard<'_, Connection> {
        self.conn.lock()
    }
}

/// Whether a re-encryption moved the file to `new`. SQLCipher answers OK
/// even for a rewrite it rolled back partway (a full disk): only the file
/// says which key it is under. Still under the old one, it is reported, so
/// it is kept and moved later, and never taken for another vault's.
fn moved(path: &Path, new: &SecretKey, rekeyed: bool) -> Result<(), HistoryError> {
    match connect(path, new) {
        Ok(_) if rekeyed => Ok(()),
        Err(HistoryError::WrongKey) | Ok(_) => Err(HistoryError::Corrupt(
            "the history could not be re-encrypted; it stays under its old key".into(),
        )),
        Err(e) => Err(e),
    }
}

/// A connection to the database at `path`, keyed and set up. Only "not a
/// database" means the wrong key.
fn connect(path: &Path, key: &SecretKey) -> Result<Connection, HistoryError> {
    let conn = Connection::open(path)?;
    // The raw key, so SQLCipher runs no KDF of its own: the vault's
    // Argon2id already guards it.
    // The call fails only when SQLCipher cannot start (no memory, no
    // crypto library): a wrong key shows at the first read, below.
    if !key::key(&conn, key) {
        return Err(HistoryError::Corrupt(
            "the history could not be keyed".into(),
        ));
    }
    // SQLCipher 4's page format and KDF settings, pinned: a later SQLCipher
    // with new defaults must still read the file, not set it aside.
    conn.execute_batch("PRAGMA cipher_compatibility = 4;")?;
    // Only "not a database" means the wrong key; a busy or failing
    // disk is reported as itself.
    match conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
        r.get::<_, i64>(0)
    }) {
        Ok(_) => {}
        Err(rusqlite::Error::SqliteFailure(e, _))
            if e.code == rusqlite::ErrorCode::NotADatabase =>
        {
            return Err(HistoryError::WrongKey);
        }
        Err(e) => return Err(e.into()),
    }
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = NORMAL;
         PRAGMA secure_delete = ON;
         PRAGMA temp_store = MEMORY;
         PRAGMA journal_size_limit = 67108864;",
    )?;
    Ok(conn)
}

/// How many rows a deletion takes per hold of the connection: doubled
/// while a chunk takes under half the target, halved while over it, so a
/// waiting record waits about [`Chunk::TARGET`] at most.
struct Chunk {
    rows: i64,
}

impl Chunk {
    // Measured at 100,000 commands: a target of 150 ms made pruning 500
    // rows slower (2.8 s against 1.5 s) and a record wait 500 ms, as a
    // chunk that doubles can run into the index's own merging.
    const TARGET: Duration = Duration::from_millis(40);
    const MAX_ROWS: i64 = 1000;
}

impl Default for Chunk {
    fn default() -> Self {
        Self { rows: 32 }
    }
}

impl Chunk {
    fn took(&mut self, elapsed: Duration) {
        if elapsed > Self::TARGET {
            self.rows = (self.rows / 2).max(1);
        } else if elapsed < Self::TARGET / 2 {
            self.rows = (self.rows * 2).min(Self::MAX_ROWS);
        }
    }
}

/// The lowest rowid a command that started at or after `from` can have.
/// A command is stored after it starts, and stored times never decrease
/// with the rowid, so every such command is at or after the first row
/// stored since `from`. `None` when nothing was stored since. O(log n).
fn first_rowid_since(conn: &Connection, from: Option<i64>) -> Result<Option<i64>, HistoryError> {
    let Some(from) = from else {
        return Ok(Some(i64::MIN));
    };
    Ok(conn
        .query_row(
            "SELECT id FROM entries INDEXED BY entries_recorded
             WHERE recorded >= ?1 ORDER BY recorded, id LIMIT 1",
            [from],
            |r| r.get(0),
        )
        .optional()?)
}

/// The FTS5 expression for a query, or `None` when it has no words and no
/// host or exit filter. Words match command and output; filters match the
/// hidden `meta` column.
fn fts_match(query: &HistoryQuery) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(words) = query.fts_query() {
        parts.push(format!("{{command output}} : ({})", fold(&words)));
    }
    for (kind, value) in [
        ('h', &query.host),
        ('p', &query.project),
        ('s', &query.session),
    ] {
        if let Some(value) = value {
            parts.push(format!("meta : {}", scope_token(kind, value)));
        }
    }
    match query.exit {
        ExitFilter::Any => {}
        ExitFilter::Success => parts.push("meta : xok".into()),
        ExitFilter::Failure => parts.push("meta : xfail".into()),
    }
    (!parts.is_empty()).then(|| parts.join(" AND "))
}

/// A row's full output, when it names a valid one.
fn full_output(id: Option<String>, bytes: Option<i64>, cut: Option<bool>) -> Option<FullOutput> {
    Some(FullOutput {
        id: OutputId::parse(&id?).ok()?,
        bytes: u64::try_from(bytes?).ok()?,
        cut: cut.unwrap_or(false),
    })
}

/// One exact metadata token per scope. Hex keeps punctuation out of FTS syntax.
fn scope_token(kind: char, id: &str) -> String {
    let mut token = String::with_capacity(1 + id.len() * 2);
    token.push(kind);
    for b in id.bytes() {
        let _ = write!(token, "{b:02x}");
    }
    token
}

fn exit_token(exit: Option<i32>) -> &'static str {
    match exit {
        None => "xnone",
        Some(0) => "xok",
        Some(_) => "xfail",
    }
}

/// `đ` and `Đ` have no decomposition, so the tokenizer keeps them; the
/// index and queries fold them the same way.
fn fold(text: &str) -> String {
    text.replace('đ', "d").replace('Đ', "D")
}

const REMOVED_TRIGGER: &str = "CREATE TRIGGER entries_removed AFTER DELETE ON entries BEGIN
     INSERT INTO entries_fts (entries_fts, rowid, command, output, meta)
     VALUES ('delete', old.id,
             replace(replace(old.command, 'đ', 'd'), 'Đ', 'D'),
             replace(replace(old.output, 'đ', 'd'), 'Đ', 'D'),
             old.meta);
 END;";

fn initialize(conn: &mut Connection) -> Result<(), HistoryError> {
    // Another app instance can open the same vault while it is upgrading.
    // Read the version after taking the writer lock so both see the committed schema.
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let version: i64 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if !(0..=SCHEMA_VERSION).contains(&version) {
        return Err(HistoryError::Corrupt(format!(
            "it is version {version}; update Tauminus"
        )));
    }
    if version == 0 {
        create_entries(&tx)?;
    }
    if version < 2 {
        // Older commands have no reliable association with a project or session.
        tx.execute_batch(
            "ALTER TABLE entries ADD COLUMN project TEXT;
             ALTER TABLE entries ADD COLUMN session TEXT;",
        )?;
    }
    if version < 3 {
        // Older commands kept no full output.
        tx.execute_batch(
            "ALTER TABLE entries ADD COLUMN full_output TEXT;
             ALTER TABLE entries ADD COLUMN full_bytes INTEGER;
             ALTER TABLE entries ADD COLUMN full_cut INTEGER;",
        )?;
    }
    if version < SCHEMA_VERSION {
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS entries_session ON entries(session) WHERE session IS NOT NULL;
         CREATE INDEX IF NOT EXISTS entries_full ON entries(full_output) WHERE full_output IS NOT NULL;",
    )?;
    // A clear cut short may have left word-by-word deletion off.
    tx.execute_batch("INSERT INTO entries_fts (entries_fts, rank) VALUES ('secure-delete', 1);")?;
    tx.commit()?;
    Ok(())
}

fn create_entries(conn: &Connection) -> Result<(), HistoryError> {
    conn.execute_batch(&format!(
        "CREATE TABLE entries (
             id INTEGER PRIMARY KEY,
             host TEXT NOT NULL,
             label TEXT NOT NULL,
             at INTEGER NOT NULL,
             exit INTEGER,
             command TEXT NOT NULL,
             output TEXT NOT NULL,
             size INTEGER NOT NULL,
             meta TEXT NOT NULL,
             recorded INTEGER NOT NULL
         );
         CREATE INDEX entries_at ON entries (at);
         CREATE INDEX entries_recorded ON entries (recorded);
         CREATE INDEX entries_host ON entries (host, at);
         -- Prefix indexes make the first keystrokes of a search cheap.
         CREATE VIRTUAL TABLE entries_fts USING fts5(
             command, output, meta,
             content = 'entries', content_rowid = 'id',
             tokenize = 'unicode61 remove_diacritics 2',
             prefix = '2 3 4 5 6 7 8'
         );
         -- The text's byte total, so pruning knows without a scan.
         CREATE TABLE stats (bytes INTEGER NOT NULL);
         INSERT INTO stats (bytes) VALUES (0);
         CREATE TRIGGER entries_counted_in AFTER INSERT ON entries BEGIN
             UPDATE stats SET bytes = bytes + new.size;
         END;
         CREATE TRIGGER entries_counted_out AFTER DELETE ON entries BEGIN
             UPDATE stats SET bytes = bytes - old.size;
         END;
         -- The index takes text with đ folded; snippets read the stored text.
         CREATE TRIGGER entries_added AFTER INSERT ON entries BEGIN
             INSERT INTO entries_fts (rowid, command, output, meta)
             VALUES (new.id,
                     replace(replace(new.command, 'đ', 'd'), 'Đ', 'D'),
                     replace(replace(new.output, 'đ', 'd'), 'Đ', 'D'),
                     new.meta);
         END;
         {REMOVED_TRIGGER}"
    ))?;
    Ok(())
}

#[cfg(test)]
mod tests;
