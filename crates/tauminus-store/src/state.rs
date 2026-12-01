// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `state.db`: the SQLite adapter of [`StateStore`] (ADR 0042).
//!
//! Plain SQLite in WAL mode with no cipher: the file holds layout and
//! status, no secret. One connection lives on one writer thread. Every call,
//! read or write, is a job on that thread's queue, so calls apply in the
//! order they were made and a read-modify-write step cannot interleave with
//! another write.
//!
//! The schema version is `user_version`. [`SqliteStateStore::open`]:
//!
//! 1. resumes a quarantine from its record, if one exists (see below);
//! 2. examines an existing file through a read-only connection: a newer
//!    version is refused in place with [`StateError::NewerVersion`], a file
//!    that is not a database or fails `integrity_check` is quarantined, and
//!    any other failure is a retryable error that moves nothing;
//! 3. migrates forward in one transaction. A failure rolls back. If the file
//!    still passes `integrity_check` it stays in place with
//!    [`StateError::Migration`]; only confirmed corruption quarantines.
//!
//! A quarantine keeps `state.db.quarantine` through four phases: renaming,
//! creating the fresh database (built under a temporary name and renamed into
//! place, so a half-written file is never reused), notice pending, and done.
//! The record is removed only by [`StateStore::dismiss_notice`]. Every open
//! reports the notice while the record exists.
//!
//! Complexity: a read or write by key is O(log n) in the rows of its table.
//! A write that adds a row to a capped table also counts the table, O(cap)
//! with cap at most 10 000. List loads are O(rows). Open is O(size of the
//! file) for the integrity check.

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread::JoinHandle;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use tauminus_app::ports::BoxFuture;
use tauminus_app::state::{
    DeviceClass, InventoryCacheRecord, MAX_INVENTORY_HOSTS, MAX_MAPPINGS, MAX_RECENT_KINDS,
    MAX_RECENTS_PER_KIND, MAX_SEEN_MARKS, MAX_SESSIONS, MAX_SETTINGS, MAX_TABS, MAX_WORKSPACES,
    QuarantineNotice, RecentRecord, SessionRecord, StateError, StateStore, TabRecord,
    WorkspaceRecord, check_inventory, check_key, check_layout, check_pane_tree, check_seen,
    check_setting,
};

mod files;
mod schema;
#[cfg(test)]
mod tests;

use files::{Cause, Health, Phase, Record, state_error};

type Job = Box<dyn FnOnce(&mut Connection) + Send>;

/// An opened `state.db`, and the quarantine notice still pending, if any.
#[derive(Debug)]
pub struct StateOpened {
    pub store: SqliteStateStore,
    /// Set by every open while a finished quarantine has not been dismissed,
    /// so each window can show it (ADR 0042).
    pub notice: Option<QuarantineNotice>,
}

/// The SQLite state store. Dropping it closes the connection after the
/// queued jobs have run.
#[derive(Debug)]
pub struct SqliteStateStore {
    dir: PathBuf,
    queue: Option<mpsc::Sender<Job>>,
    writer: Option<JoinHandle<()>>,
}

impl SqliteStateStore {
    /// Opens `state.db` in `dir`, creating the folder and the file. Blocking:
    /// call it off the async workers.
    ///
    /// # Errors
    /// [`StateError::NewerVersion`] for a file a newer build wrote (left
    /// untouched); [`StateError::Migration`] or [`StateError::Unavailable`]
    /// for a healthy file that cannot be used now (left in place);
    /// [`StateError::Quarantine`] when a damaged file could not be set aside.
    pub fn open(dir: &Path) -> Result<StateOpened, StateError> {
        Self::open_at(dir, now_secs())
    }

    /// [`open`](Self::open) with the clock given, for the quarantine's name.
    ///
    /// # Errors
    /// As [`open`](Self::open).
    pub fn open_at(dir: &Path, now_secs: u64) -> Result<StateOpened, StateError> {
        Self::open_with(dir, now_secs, false)
    }

    /// Starts empty on the user's choice after a refusal: quarantines the
    /// existing file with its WAL and shm file, then creates a fresh one.
    ///
    /// # Errors
    /// As [`open`](Self::open).
    pub fn start_empty(dir: &Path, now_secs: u64) -> Result<StateOpened, StateError> {
        Self::open_with(dir, now_secs, true)
    }

    fn open_with(dir: &Path, now_secs: u64, reset: bool) -> Result<StateOpened, StateError> {
        std::fs::create_dir_all(dir)
            .map_err(|e| StateError::Unavailable(format!("{}: {e}", dir.display())))?;
        // Starting empty also clears what stops a start: a record that
        // cannot be read, or one whose resume fails, is moved aside and
        // listed in the notice. Nothing is deleted.
        let mut earlier: Vec<String> = Vec::new();
        let mut record = match files::read_record(dir) {
            Ok(record) => record,
            Err(_) if reset => {
                earlier.push(files::set_record_aside(dir, now_secs)?);
                None
            }
            Err(error) => return Err(error),
        };
        let mut fresh_made = false;
        let mut resumed = false;
        if reset && let Some(current) = record.clone().filter(|r| r.phase != Phase::NoticePending) {
            if let Ok((done, made)) = advance(dir, current.clone()) {
                fresh_made = made;
                resumed = true;
                record = Some(done);
            } else {
                earlier.extend(current.paths);
                earlier.push(files::set_record_aside(dir, now_secs)?);
                record = None;
            }
        }
        if record.is_none()
            || record
                .as_ref()
                .is_some_and(|r| r.phase == Phase::NoticePending)
        {
            files::remove_stray_creating(dir);
        }
        if !resumed
            && record
                .as_ref()
                .is_none_or(|r| r.phase == Phase::NoticePending)
            && (files::any_exists(dir) || (reset && !earlier.is_empty()))
        {
            let damaged = reset || {
                // Sidecars without a main file are quarantined too: a WAL
                // can hold committed transactions.
                !files::main_path(dir).exists() || files::diagnose(dir)? != Health::Healthy
            };
            if damaged {
                earlier.extend(record.take().map(|r| r.paths).unwrap_or_default());
                record = Some(files::begin(dir, now_secs, std::mem::take(&mut earlier))?);
            }
        }
        if let Some(current) = record.take() {
            if current.phase == Phase::NoticePending {
                record = Some(current);
            } else {
                let (current, made) = advance(dir, current)?;
                fresh_made = fresh_made || made;
                record = Some(current);
            }
        }
        let conn = match connect(&files::main_path(dir)) {
            Ok(conn) => conn,
            Err(failure) => match failure.corrupt() {
                // A file that was healthy a moment ago and now migrates into
                // corruption evidence: set it aside once. A fresh file that
                // fails is an environment problem and is not moved.
                Some(_) if !fresh_made => {
                    let started = begin(dir, now_secs, record.take())?;
                    let (current, _) = advance(dir, started)?;
                    record = Some(current);
                    connect(&files::main_path(dir)).map_err(Failure::into_error)?
                }
                _ => return Err(failure.into_error()),
            },
        };
        let notice = record.as_ref().map(|r| r.notice(dir));
        Ok(StateOpened {
            store: Self::spawn(dir.to_path_buf(), conn),
            notice,
        })
    }

    fn spawn(dir: PathBuf, mut conn: Connection) -> Self {
        let (queue, jobs) = mpsc::channel::<Job>();
        let writer = std::thread::Builder::new()
            .name("tauminus-state".into())
            .spawn(move || {
                for job in jobs {
                    job(&mut conn);
                }
            })
            .ok();
        Self {
            dir,
            queue: Some(queue),
            writer,
        }
    }

    /// Queues `work` now and returns the future of its result.
    fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> Result<T, StateError> + Send + 'static,
    ) -> BoxFuture<'_, Result<T, StateError>> {
        let (reply, answer) = tokio::sync::oneshot::channel();
        let job: Job = Box::new(move |conn| {
            let _ = reply.send(work(conn));
        });
        let sent = self
            .queue
            .as_ref()
            .is_some_and(|queue| queue.send(job).is_ok());
        Box::pin(async move {
            if !sent {
                return Err(StateError::Closed);
            }
            answer.await.unwrap_or(Err(StateError::Closed))
        })
    }
}

impl Drop for SqliteStateStore {
    fn drop(&mut self) {
        self.queue = None;
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Why a connection could not be made ready.
enum Failure {
    /// The migration failed and the file no longer passes its integrity check.
    Corrupt(String),
    Error(StateError),
}

impl Failure {
    fn corrupt(&self) -> Option<&str> {
        match self {
            Self::Corrupt(why) => Some(why),
            Self::Error(_) => None,
        }
    }

    fn into_error(self) -> StateError {
        match self {
            Self::Corrupt(why) => StateError::Corrupt(why),
            Self::Error(error) => error,
        }
    }
}

/// Starts a quarantine. `earlier` is a notice nobody dismissed: its
/// preserved paths carry over into the new record.
fn begin(dir: &Path, now_secs: u64, earlier: Option<Record>) -> Result<Record, StateError> {
    files::begin(dir, now_secs, earlier.map(|r| r.paths).unwrap_or_default())
}

/// Drives a record to phase 3: finishes the renames (phase 1), creates the
/// fresh database (phase 2) and records that the notice is pending. Returns
/// whether this call created the fresh database.
fn advance(dir: &Path, mut record: Record) -> Result<(Record, bool), StateError> {
    let mut made = false;
    if record.phase == Phase::Renaming {
        record = files::finish_renames(dir, record)?;
    }
    if record.phase == Phase::Creating {
        made = create_fresh(dir)?;
        record = files::notice_pending(dir, record)?;
    }
    Ok((record, made))
}

/// Phase 2. A `state.db` here was renamed into place complete, so it is kept
/// if it examines as healthy. Otherwise the fresh database is built under a
/// temporary name, closed (which folds its WAL in) and renamed to `state.db`;
/// a leftover temporary file from a crashed attempt is this store's own and
/// is discarded, never reused. Returns whether a database was created.
fn create_fresh(dir: &Path) -> Result<bool, StateError> {
    let main = files::main_path(dir);
    if main.exists() {
        return match files::diagnose(dir)? {
            Health::Healthy => Ok(false),
            Health::Corrupt(why) => Err(StateError::Quarantine(format!(
                "the fresh database {} is unusable: {why}",
                main.display()
            ))),
        };
    }
    let building = dir.join("state.db.creating");
    files::remove_stray_creating(dir);
    drop(connect(&building).map_err(Failure::into_error)?);
    for suffix in ["-wal", "-shm"] {
        let _ = std::fs::remove_file(dir.join(format!("state.db.creating{suffix}")));
    }
    std::fs::rename(&building, &main)
        .map_err(|e| StateError::Quarantine(format!("place the fresh database: {e}")))?;
    Ok(true)
}

/// Opens the file, sets WAL, and migrates. A failed migration is judged by
/// [`judge_migration`].
fn connect(path: &Path) -> Result<Connection, Failure> {
    let mut conn = Connection::open(path).map_err(|e| Failure::Error(state_error(&e)))?;
    conn.busy_timeout(std::time::Duration::from_secs(2))
        .map_err(|e| Failure::Error(state_error(&e)))?;
    conn.pragma_update(None, "foreign_keys", true)
        .map_err(|e| Failure::Error(state_error(&e)))?;
    conn.pragma_update_and_check(None, "journal_mode", "WAL", |row| row.get::<_, String>(0))
        .map_err(|e| Failure::Error(state_error(&e)))?;
    conn.pragma_update(None, "synchronous", "NORMAL")
        .map_err(|e| Failure::Error(state_error(&e)))?;
    if let Err(error) = schema::migrate(&mut conn, schema::MIGRATIONS) {
        return Err(judge_migration(&conn, &error));
    }
    Ok(conn)
}

/// A migration failed and rolled back. A file that still passes
/// `integrity_check` is healthy: the error is retryable and the file stays.
/// Corruption, or an integrity check that cannot run because of it, is the
/// only verdict that leads to quarantine.
fn judge_migration(conn: &Connection, error: &rusqlite::Error) -> Failure {
    if files::cause(error) == Cause::Corrupt {
        return Failure::Corrupt(error.to_string());
    }
    match files::integrity(conn) {
        Ok(Some(problem)) => Failure::Corrupt(problem),
        Err(check) if files::cause(&check) == Cause::Corrupt => Failure::Corrupt(check.to_string()),
        Ok(None) | Err(_) => Failure::Error(StateError::Migration(error.to_string())),
    }
}

// Queries. Each runs on the writer thread.

fn db<T>(result: rusqlite::Result<T>) -> Result<T, StateError> {
    result.map_err(|e| state_error(&e))
}

/// Runs `work` in an immediate transaction and commits when it returns Ok.
fn write<T>(
    conn: &mut Connection,
    work: impl FnOnce(&Transaction<'_>) -> Result<T, StateError>,
) -> Result<T, StateError> {
    let tx = db(conn.transaction_with_behavior(TransactionBehavior::Immediate))?;
    let value = work(&tx)?;
    db(tx.commit())?;
    Ok(value)
}

fn exists(tx: &Transaction<'_>, sql: &str, key: &str) -> Result<bool, StateError> {
    db(tx.query_row(sql, [key], |_| Ok(())).optional()).map(|row| row.is_some())
}

/// Refuses a new row when `table` holds `max` rows. O(rows), at most `max`.
fn room(
    tx: &Transaction<'_>,
    table: &str,
    max: usize,
    what: &'static str,
) -> Result<(), StateError> {
    let rows: i64 = db(tx.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)))?;
    if usize::try_from(rows).unwrap_or(usize::MAX) >= max {
        return Err(StateError::Limit { what, max });
    }
    Ok(())
}

fn position(value: i64) -> u32 {
    u32::try_from(value).unwrap_or(0)
}

fn tab_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<TabRecord> {
    Ok(TabRecord {
        id: row.get(0)?,
        workspace_id: row.get(1)?,
        position: position(row.get(2)?),
        host_id: row.get(3)?,
        project_id: row.get(4)?,
        folder: row.get(5)?,
        title: row.get(6)?,
        session_id: row.get(7)?,
    })
}

const TAB_COLUMNS: &str =
    "id, workspace_id, position, host_id, project_id, folder, title, session_id";

fn session_from(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRecord> {
    Ok(SessionRecord {
        id: row.get(0)?,
        host_id: row.get(1)?,
        kind: row.get(2)?,
        status: row.get(3)?,
        created_ms: row.get(4)?,
        updated_ms: row.get(5)?,
    })
}

fn pairs(conn: &Connection, sql: &str) -> Result<Vec<(String, String)>, StateError> {
    let mut statement = db(conn.prepare_cached(sql))?;
    let rows = db(statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?))))?;
    rows.map(db).collect()
}

fn delete_by_key(conn: &Connection, sql: &str, key: &str) -> Result<bool, StateError> {
    Ok(db(conn.execute(sql, [key]))? > 0)
}

impl StateStore for SqliteStateStore {
    fn put_workspace(&self, w: WorkspaceRecord) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(move |conn| {
            w.check()?;
            write(conn, |tx| {
                if !exists(tx, "SELECT 1 FROM workspaces WHERE id = ?1", &w.id)? {
                    room(tx, "workspaces", MAX_WORKSPACES, "workspaces")?;
                }
                db(tx.execute(
                    "INSERT INTO workspaces (id, name, position, active_tab)
                     VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT (id) DO UPDATE SET
                        name = excluded.name,
                        position = excluded.position,
                        active_tab = excluded.active_tab",
                    params![w.id, w.name, w.position, w.active_tab],
                ))?;
                Ok(())
            })
        })
    }

    fn workspaces(&self) -> BoxFuture<'_, Result<Vec<WorkspaceRecord>, StateError>> {
        self.run(|conn| {
            let mut statement = db(conn.prepare_cached(
                "SELECT id, name, position, active_tab FROM workspaces ORDER BY position, id",
            ))?;
            let rows = db(statement.query_map([], |r| {
                Ok(WorkspaceRecord {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    position: position(r.get(2)?),
                    active_tab: r.get(3)?,
                })
            }))?;
            rows.map(db).collect()
        })
    }

    fn delete_workspace(&self, id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(move |conn| {
            write(conn, |tx| {
                delete_by_key(tx, "DELETE FROM workspaces WHERE id = ?1", &id)
            })
        })
    }

    fn put_tab(&self, tab: TabRecord) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(move |conn| {
            tab.check()?;
            write(conn, |tx| {
                if !exists(tx, "SELECT 1 FROM workspaces WHERE id = ?1", &tab.workspace_id)? {
                    return Err(StateError::Missing("workspace"));
                }
                if !exists(tx, "SELECT 1 FROM tabs WHERE id = ?1", &tab.id)? {
                    room(tx, "tabs", MAX_TABS, "tabs")?;
                }
                db(tx.execute(
                    "INSERT INTO tabs (id, workspace_id, position, host_id, project_id, folder, title, session_id)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT (id) DO UPDATE SET
                        workspace_id = excluded.workspace_id,
                        position = excluded.position,
                        host_id = excluded.host_id,
                        project_id = excluded.project_id,
                        folder = excluded.folder,
                        title = excluded.title,
                        session_id = excluded.session_id",
                    params![
                        tab.id,
                        tab.workspace_id,
                        tab.position,
                        tab.host_id,
                        tab.project_id,
                        tab.folder,
                        tab.title,
                        tab.session_id
                    ],
                ))?;
                Ok(())
            })
        })
    }

    fn tabs(&self, workspace_id: String) -> BoxFuture<'_, Result<Vec<TabRecord>, StateError>> {
        self.run(move |conn| {
            let mut statement = db(conn.prepare_cached(&format!(
                "SELECT {TAB_COLUMNS} FROM tabs WHERE workspace_id = ?1 ORDER BY position, id"
            )))?;
            let rows = db(statement.query_map([&workspace_id], tab_from))?;
            rows.map(db).collect()
        })
    }

    fn all_tabs(&self) -> BoxFuture<'_, Result<Vec<TabRecord>, StateError>> {
        self.run(|conn| {
            // A table scan in id order, then one sort in memory: cheaper
            // than 10 000 index-to-row lookups for the same order.
            let mut statement =
                db(conn.prepare_cached(&format!("SELECT {TAB_COLUMNS} FROM tabs")))?;
            let rows = db(statement.query_map([], tab_from))?;
            let mut tabs = rows.map(db).collect::<Result<Vec<_>, _>>()?;
            tabs.sort_unstable_by(|a, b| {
                (&a.workspace_id, a.position, &a.id).cmp(&(&b.workspace_id, b.position, &b.id))
            });
            Ok(tabs)
        })
    }

    fn delete_tab(&self, id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(move |conn| {
            write(conn, |tx| {
                delete_by_key(tx, "DELETE FROM tabs WHERE id = ?1", &id)
            })
        })
    }

    fn put_pane_tree(&self, tab_id: String, tree: String) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(move |conn| {
            check_key("tab id", &tab_id)?;
            check_pane_tree(&tree)?;
            write(conn, |tx| {
                if !exists(tx, "SELECT 1 FROM tabs WHERE id = ?1", &tab_id)? {
                    return Err(StateError::Missing("tab"));
                }
                db(tx.execute(
                    "INSERT INTO pane_trees (tab_id, tree) VALUES (?1, ?2)
                     ON CONFLICT (tab_id) DO UPDATE SET tree = excluded.tree",
                    params![tab_id, tree],
                ))?;
                Ok(())
            })
        })
    }

    fn pane_tree(&self, tab_id: String) -> BoxFuture<'_, Result<Option<String>, StateError>> {
        self.run(move |conn| {
            db(conn
                .query_row(
                    "SELECT tree FROM pane_trees WHERE tab_id = ?1",
                    [&tab_id],
                    |r| r.get(0),
                )
                .optional())
        })
    }

    fn put_layout(
        &self,
        class: DeviceClass,
        layout: String,
    ) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(move |conn| {
            check_layout(&layout)?;
            db(conn.execute(
                "INSERT INTO device_layouts (class, layout) VALUES (?1, ?2)
                 ON CONFLICT (class) DO UPDATE SET layout = excluded.layout",
                params![class.as_str(), layout],
            ))?;
            Ok(())
        })
    }

    fn layout(&self, class: DeviceClass) -> BoxFuture<'_, Result<Option<String>, StateError>> {
        self.run(move |conn| {
            db(conn
                .query_row(
                    "SELECT layout FROM device_layouts WHERE class = ?1",
                    [class.as_str()],
                    |r| r.get(0),
                )
                .optional())
        })
    }

    fn put_setting(&self, id: String, value: String) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(move |conn| {
            check_setting(&id, &value)?;
            write(conn, |tx| {
                if !exists(tx, "SELECT 1 FROM device_settings WHERE id = ?1", &id)? {
                    room(tx, "device_settings", MAX_SETTINGS, "settings")?;
                }
                db(tx.execute(
                    "INSERT INTO device_settings (id, value) VALUES (?1, ?2)
                     ON CONFLICT (id) DO UPDATE SET value = excluded.value",
                    params![id, value],
                ))?;
                Ok(())
            })
        })
    }

    fn setting(&self, id: String) -> BoxFuture<'_, Result<Option<String>, StateError>> {
        self.run(move |conn| {
            db(conn
                .query_row(
                    "SELECT value FROM device_settings WHERE id = ?1",
                    [&id],
                    |r| r.get(0),
                )
                .optional())
        })
    }

    fn settings(&self) -> BoxFuture<'_, Result<Vec<(String, String)>, StateError>> {
        self.run(|conn| pairs(conn, "SELECT id, value FROM device_settings ORDER BY id"))
    }

    fn delete_setting(&self, id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(move |conn| delete_by_key(conn, "DELETE FROM device_settings WHERE id = ?1", &id))
    }

    fn put_session(&self, s: SessionRecord) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(move |conn| {
            s.check()?;
            write(conn, |tx| {
                if !exists(tx, "SELECT 1 FROM sessions WHERE id = ?1", &s.id)? {
                    room(tx, "sessions", MAX_SESSIONS, "session records")?;
                }
                db(tx.execute(
                    "INSERT INTO sessions (id, host_id, kind, status, created_ms, updated_ms)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                     ON CONFLICT (id) DO UPDATE SET
                        host_id = excluded.host_id,
                        kind = excluded.kind,
                        status = excluded.status,
                        created_ms = excluded.created_ms,
                        updated_ms = excluded.updated_ms",
                    params![
                        s.id,
                        s.host_id,
                        s.kind,
                        s.status,
                        s.created_ms,
                        s.updated_ms
                    ],
                ))?;
                Ok(())
            })
        })
    }

    fn session(&self, id: String) -> BoxFuture<'_, Result<Option<SessionRecord>, StateError>> {
        self.run(move |conn| {
            db(conn
                .query_row(
                    "SELECT id, host_id, kind, status, created_ms, updated_ms FROM sessions WHERE id = ?1",
                    [&id],
                    session_from,
                )
                .optional())
        })
    }

    fn sessions(&self) -> BoxFuture<'_, Result<Vec<SessionRecord>, StateError>> {
        self.run(|conn| {
            let mut statement = db(conn.prepare_cached(
                "SELECT id, host_id, kind, status, created_ms, updated_ms FROM sessions ORDER BY id",
            ))?;
            let rows = db(statement.query_map([], session_from))?;
            rows.map(db).collect()
        })
    }

    fn delete_session(&self, id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(move |conn| delete_by_key(conn, "DELETE FROM sessions WHERE id = ?1", &id))
    }

    fn note_seen(&self, session_id: String, seq: u64) -> BoxFuture<'_, Result<u64, StateError>> {
        self.run(move |conn| {
            let seq = check_seen(&session_id, seq)?;
            write(conn, |tx| {
                if !exists(
                    tx,
                    "SELECT 1 FROM seen_marks WHERE session_id = ?1",
                    &session_id,
                )? {
                    room(tx, "seen_marks", MAX_SEEN_MARKS, "seen marks")?;
                }
                let mark: i64 = db(tx.query_row(
                    "INSERT INTO seen_marks (session_id, seq) VALUES (?1, ?2)
                     ON CONFLICT (session_id) DO UPDATE SET seq = MAX(seq, excluded.seq)
                     RETURNING seq",
                    params![session_id, seq],
                    |r| r.get(0),
                ))?;
                Ok(u64::try_from(mark).unwrap_or(0))
            })
        })
    }

    fn seen(&self, session_id: String) -> BoxFuture<'_, Result<Option<u64>, StateError>> {
        self.run(move |conn| {
            let mark: Option<i64> = db(conn
                .query_row(
                    "SELECT seq FROM seen_marks WHERE session_id = ?1",
                    [&session_id],
                    |r| r.get(0),
                )
                .optional())?;
            Ok(mark.map(|m| u64::try_from(m).unwrap_or(0)))
        })
    }

    fn forget_seen(&self, session_id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(move |conn| {
            delete_by_key(
                conn,
                "DELETE FROM seen_marks WHERE session_id = ?1",
                &session_id,
            )
        })
    }

    fn put_mapping(
        &self,
        session_id: String,
        project_id: String,
    ) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(move |conn| {
            check_key("session id", &session_id)?;
            check_key("project id", &project_id)?;
            write(conn, |tx| {
                if !exists(
                    tx,
                    "SELECT 1 FROM mappings WHERE session_id = ?1",
                    &session_id,
                )? {
                    room(tx, "mappings", MAX_MAPPINGS, "mappings")?;
                }
                db(tx.execute(
                    "INSERT INTO mappings (session_id, project_id) VALUES (?1, ?2)
                     ON CONFLICT (session_id) DO UPDATE SET project_id = excluded.project_id",
                    params![session_id, project_id],
                ))?;
                Ok(())
            })
        })
    }

    fn mapping(&self, session_id: String) -> BoxFuture<'_, Result<Option<String>, StateError>> {
        self.run(move |conn| {
            db(conn
                .query_row(
                    "SELECT project_id FROM mappings WHERE session_id = ?1",
                    [&session_id],
                    |r| r.get(0),
                )
                .optional())
        })
    }

    fn mappings(&self) -> BoxFuture<'_, Result<Vec<(String, String)>, StateError>> {
        self.run(|conn| {
            pairs(
                conn,
                "SELECT session_id, project_id FROM mappings ORDER BY session_id",
            )
        })
    }

    fn delete_mapping(&self, session_id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(move |conn| {
            delete_by_key(
                conn,
                "DELETE FROM mappings WHERE session_id = ?1",
                &session_id,
            )
        })
    }

    fn put_inventory(
        &self,
        host_id: String,
        entry: InventoryCacheRecord,
    ) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(move |conn| {
            check_inventory(&host_id, &entry)?;
            write(conn, |tx| {
                if !exists(
                    tx,
                    "SELECT 1 FROM inventory_cache WHERE host_id = ?1",
                    &host_id,
                )? {
                    room(
                        tx,
                        "inventory_cache",
                        MAX_INVENTORY_HOSTS,
                        "cached inventories",
                    )?;
                }
                db(tx.execute(
                    "INSERT INTO inventory_cache (host_id, payload, fetched_ms) VALUES (?1, ?2, ?3)
                     ON CONFLICT (host_id) DO UPDATE SET
                        payload = excluded.payload, fetched_ms = excluded.fetched_ms",
                    params![host_id, entry.payload, entry.fetched_ms],
                ))?;
                Ok(())
            })
        })
    }

    fn inventory(
        &self,
        host_id: String,
    ) -> BoxFuture<'_, Result<Option<InventoryCacheRecord>, StateError>> {
        self.run(move |conn| {
            db(conn
                .query_row(
                    "SELECT payload, fetched_ms FROM inventory_cache WHERE host_id = ?1",
                    [&host_id],
                    |r| {
                        Ok(InventoryCacheRecord {
                            payload: r.get(0)?,
                            fetched_ms: r.get(1)?,
                        })
                    },
                )
                .optional())
        })
    }

    fn delete_inventory(&self, host_id: String) -> BoxFuture<'_, Result<bool, StateError>> {
        self.run(move |conn| {
            delete_by_key(
                conn,
                "DELETE FROM inventory_cache WHERE host_id = ?1",
                &host_id,
            )
        })
    }

    fn push_recent(&self, recent: RecentRecord) -> BoxFuture<'_, Result<(), StateError>> {
        self.run(move |conn| {
            recent.check()?;
            write(conn, |tx| {
                if !exists(tx, "SELECT 1 FROM recents WHERE kind = ?1", &recent.kind)? {
                    let kinds: i64 = db(tx.query_row(
                        "SELECT COUNT(DISTINCT kind) FROM recents",
                        [],
                        |r| r.get(0),
                    ))?;
                    if usize::try_from(kinds).unwrap_or(usize::MAX) >= MAX_RECENT_KINDS {
                        return Err(StateError::Limit {
                            what: "recent kinds",
                            max: MAX_RECENT_KINDS,
                        });
                    }
                }
                db(tx.execute(
                    "INSERT INTO recents (kind, item, used_ms) VALUES (?1, ?2, ?3)
                     ON CONFLICT (kind, item) DO UPDATE SET used_ms = excluded.used_ms",
                    params![recent.kind, recent.item, recent.used_ms],
                ))?;
                db(tx.execute(
                    "DELETE FROM recents WHERE kind = ?1 AND item NOT IN (
                        SELECT item FROM recents WHERE kind = ?1
                        ORDER BY used_ms DESC, item ASC LIMIT ?2)",
                    params![
                        recent.kind,
                        i64::try_from(MAX_RECENTS_PER_KIND).unwrap_or(i64::MAX)
                    ],
                ))?;
                Ok(())
            })
        })
    }

    fn recents(&self, kind: String) -> BoxFuture<'_, Result<Vec<RecentRecord>, StateError>> {
        self.run(move |conn| {
            let mut statement = db(conn.prepare_cached(
                "SELECT kind, item, used_ms FROM recents WHERE kind = ?1 ORDER BY used_ms DESC, item",
            ))?;
            let rows = db(statement.query_map([&kind], |r| {
                Ok(RecentRecord {
                    kind: r.get(0)?,
                    item: r.get(1)?,
                    used_ms: r.get(2)?,
                })
            }))?;
            rows.map(db).collect()
        })
    }

    fn pending_notice(&self) -> BoxFuture<'_, Result<Option<QuarantineNotice>, StateError>> {
        let dir = self.dir.clone();
        self.run(move |_| {
            Ok(files::read_record(&dir)?
                .filter(|r| r.phase == Phase::NoticePending)
                .map(|r| r.notice(&dir)))
        })
    }

    fn dismiss_notice(&self) -> BoxFuture<'_, Result<(), StateError>> {
        let dir = self.dir.clone();
        self.run(move |_| files::done(&dir))
    }
}
