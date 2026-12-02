// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What happens to the `state.db` file before it is opened: telling a damaged
//! file from one that is merely busy, refusing a newer version in place, and
//! quarantining a damaged file with its `-wal` and `-shm` (ADR 0042).
//!
//! A quarantine is a sequence of renames followed by a notice. The record
//! `state.db.quarantine` is durable through four phases: renaming, creating
//! the fresh database, notice pending, and done (the record removed when the
//! user dismisses the notice). A restart in any phase resumes from the
//! record. No fresh database is created in phase 1. Nothing is deleted.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use rusqlite::config::DbConfig;
use rusqlite::{Connection, ErrorCode, OpenFlags};
use tauminus_app::state::{
    MAX_ID_BYTES, MAX_NAME_BYTES, MAX_PANE_TREE_BYTES, MAX_PATH_BYTES, MAX_TABS, QuarantineNotice,
    StateError,
};

use super::schema;

pub(super) const DB: &str = "state.db";
const RECORD: &str = "state.db.quarantine";
pub(super) const LOCK: &str = "state.db.lock";
/// The files that belong to one database, as suffixes of `state.db`.
const SUFFIXES: [&str; 3] = ["", "-wal", "-shm"];

/// What a SQLite failure says about the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Cause {
    /// The file is not a database or is malformed.
    Corrupt,
    /// The file is fine and the call can work later: busy, locked, read-only,
    /// disk full, permission, I/O.
    Retryable,
    /// Anything else. Never a reason to move a file.
    Other,
}

/// Sorts a SQLite error code. Only `Corrupt` leads to quarantine.
pub(super) fn classify(code: ErrorCode) -> Cause {
    match code {
        ErrorCode::NotADatabase | ErrorCode::DatabaseCorrupt => Cause::Corrupt,
        ErrorCode::DatabaseBusy
        | ErrorCode::DatabaseLocked
        | ErrorCode::DiskFull
        | ErrorCode::ReadOnly
        | ErrorCode::CannotOpen
        | ErrorCode::PermissionDenied
        | ErrorCode::SystemIoFailure
        | ErrorCode::OutOfMemory
        | ErrorCode::OperationInterrupted
        | ErrorCode::FileLockingProtocolFailed => Cause::Retryable,
        _ => Cause::Other,
    }
}

pub(super) fn cause(error: &rusqlite::Error) -> Cause {
    error.sqlite_error_code().map_or(Cause::Other, classify)
}

/// A stored value that is over its byte bound: the file was not written by
/// this store.
#[derive(Debug)]
pub(super) struct OverLimit;

impl std::fmt::Display for OverLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a stored value is over its limit")
    }
}

impl std::error::Error for OverLimit {}

/// The text of a SQLite error without the SQL it came from: a failed
/// statement's error can carry its text, and the DDL is not for the user.
pub(super) fn safe_text(error: &rusqlite::Error) -> String {
    match error {
        rusqlite::Error::SqliteFailure(failure, message) => {
            message.clone().unwrap_or_else(|| failure.to_string())
        }
        rusqlite::Error::SqlInputError { error, msg, .. } => {
            format!("{error}: {msg}")
        }
        rusqlite::Error::FromSqlConversionFailure(_, _, source) if source.is::<OverLimit>() => {
            OverLimit.to_string()
        }
        other => other.to_string(),
    }
}

/// A SQLite error as the port reports it. The detail goes to the log.
pub(super) fn state_error(error: &rusqlite::Error) -> StateError {
    tracing::warn!(%error, "state.db call failed");
    let text = safe_text(error);
    if matches!(
        error,
        rusqlite::Error::FromSqlConversionFailure(_, _, source) if source.is::<OverLimit>()
    ) {
        return StateError::Corrupt(text);
    }
    match cause(error) {
        Cause::Corrupt => StateError::Corrupt(text),
        Cause::Retryable => StateError::Unavailable(text),
        Cause::Other => StateError::Database(text),
    }
}

/// What a look at an existing file found.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Health {
    Healthy,
    Corrupt(String),
}

/// A private scratch folder, removed when it drops on every path.
pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    /// Creates a new folder under the system temp folder, 0700 on Unix.
    pub(super) fn new() -> Result<Self, StateError> {
        let base = std::env::temp_dir();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let mut last = None;
        for attempt in 0..100 {
            let path = base.join(format!(
                "tauminus-state-check-{}-{nanos}-{attempt}",
                std::process::id()
            ));
            #[cfg_attr(not(unix), allow(unused_mut, reason = "only Unix sets a mode"))]
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "cannot create the scratch folder");
                    return Err(StateError::Unavailable(
                        "a scratch folder for the check could not be created".into(),
                    ));
                }
            }
        }
        tracing::warn!(base = %base.display(), error = ?last, "no free scratch folder name");
        Err(StateError::Unavailable(
            "a scratch folder for the check could not be created".into(),
        ))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Largest copy made for the check, by file: the database matches the page
/// limit, the WAL is generous for one checkpoint interval, the shm is a
/// fixed-size index.
const COPY_BUDGETS: [(&str, u64); 3] = [
    ("", MAX_COPY_DB_BYTES),
    ("-wal", MAX_COPY_WAL_BYTES),
    ("-shm", MAX_COPY_SHM_BYTES),
];
/// The database's budget equals the size the store lets SQLite grow to.
pub(super) const MAX_COPY_DB_BYTES: u64 = 512 * 1024 * 1024;
/// The WAL a legal write can leave behind after an unclean exit. The largest
/// transaction is a replacement of `MAX_TABS` tabs with a full pane tree and
/// full fields each: `MAX_TABS * (MAX_PANE_TREE_BYTES + 5 * MAX_ID_BYTES +
/// MAX_PATH_BYTES + MAX_NAME_BYTES)`, 137 MiB. The WAL holds every page the
/// transaction touches, and a page the cache spills mid-transaction and
/// changes again is written twice, so twice the payload is the bound; 32 MiB
/// more covers frame headers, index pages and a small write after it. About
/// 306 MiB. After a checkpoint `journal_size_limit` truncates the WAL to
/// 64 MiB, so only a crash leaves more than that.
pub(super) const MAX_COPY_WAL_BYTES: u64 = 2 * WORST_TRANSACTION_BYTES + 32 * 1024 * 1024;
/// Payload bytes of the largest accepted write.
pub(super) const WORST_TRANSACTION_BYTES: u64 =
    (MAX_TABS * (MAX_PANE_TREE_BYTES + 5 * MAX_ID_BYTES + MAX_PATH_BYTES + MAX_NAME_BYTES)) as u64;
/// What `journal_size_limit` keeps of the WAL after a checkpoint.
pub(super) const WAL_KEEP_BYTES: i64 = 64 * 1024 * 1024;
pub(super) const MAX_COPY_SHM_BYTES: u64 = 1024 * 1024;
/// Time the check of the copy may take before SQLite is interrupted.
const DIAGNOSE_BUDGET: std::time::Duration = std::time::Duration::from_secs(60);
/// The quarantine record is read whole; it is far smaller than this.
pub(super) const MAX_RECORD_BYTES: u64 = 1024 * 1024;
/// Preserved paths a record keeps. Older ones stay on disk and drop out of
/// the notice, so the record cannot grow without bound.
const MAX_RECORD_PATHS: usize = 64;

/// Copies at most `max` bytes of `from` to `to`, mode 0600. A missing source
/// is skipped; a source that turns out larger than `max` while copying is
/// [`StateError::TooLarge`].
fn copy_bounded(from: &Path, to: &Path, max: u64) -> Result<(), StateError> {
    use std::io::Read as _;
    let mut source = match fs::File::open(from) {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(copy_failure(from, &e)),
    };
    let mut target = create_new_private(to).map_err(|e| copy_failure(to, &e))?;
    let copied = std::io::copy(&mut (&mut source).take(max + 1), &mut target)
        .map_err(|e| copy_failure(from, &e))?;
    if copied > max {
        return Err(StateError::TooLarge {
            file: short_name(from),
            bytes: copied,
            max,
        });
    }
    Ok(())
}

fn copy_failure(path: &Path, error: &std::io::Error) -> StateError {
    tracing::warn!(path = %path.display(), %error, "cannot copy to check");
    StateError::Unavailable(format!(
        "{} could not be copied to be checked",
        short_name(path)
    ))
}

/// Examines the database in `dir` on a copy of `state.db`, `state.db-wal` and
/// `state.db-shm`, whichever exist. SQLite creates or rewrites the `-shm`
/// and creates the `-wal` even for a read-only connection, so looking at the
/// real files would change them; a file that is refused must stay exactly as
/// it was. The copy still sees a version that lives only in the WAL. Reads the
/// schema version, refuses a newer one, then runs `PRAGMA integrity_check`.
/// O(size of the files): the copy, then the check.
///
/// # Errors
/// [`StateError::NewerVersion`], or a retryable [`StateError::Unavailable`]
/// when the files cannot be examined for a reason that says nothing about
/// them.
pub(super) fn diagnose(dir: &Path) -> Result<Health, StateError> {
    // Sizes first, without following links and without reading: a file over
    // its budget is neither copied nor opened.
    for (suffix, max) in COPY_BUDGETS {
        let path = dir.join(format!("{DB}{suffix}"));
        if let Ok(meta) = fs::symlink_metadata(&path)
            && meta.len() > max
        {
            return Err(StateError::TooLarge {
                file: short_name(&path),
                bytes: meta.len(),
                max,
            });
        }
    }
    let scratch = Scratch::new()?;
    for (suffix, max) in COPY_BUDGETS {
        let from = dir.join(format!("{DB}{suffix}"));
        let to = scratch.0.join(format!("{DB}{suffix}"));
        copy_bounded(&from, &to, max)?;
    }
    let mut conn =
        match Connection::open_with_flags(scratch.0.join(DB), OpenFlags::SQLITE_OPEN_READ_WRITE) {
            Ok(conn) => conn,
            Err(e) => return judge(&e),
        };
    // The copy is examined with the same distrust as the real file, and the
    // whole check has a time budget.
    let _ = conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false);
    let _ = conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true);
    let _ = conn.pragma_update(None, "cell_size_check", true);
    let started = std::time::Instant::now();
    let _ = conn.progress_handler(1000, Some(move || started.elapsed() > DIAGNOSE_BUDGET));
    let version = match schema::version(&conn) {
        Ok(version) => version,
        Err(e) => return judge(&e),
    };
    let supported = schema::latest();
    if version > supported {
        return Err(StateError::NewerVersion {
            found: version,
            supported,
        });
    }
    if version < 0 {
        // Neither refused as newer nor migrated: not a value this store writes.
        return Ok(Health::Corrupt("the schema version is negative".into()));
    }
    match integrity(&conn) {
        Ok(None) => {}
        Ok(Some(problem)) => return Ok(Health::Corrupt(problem)),
        Err(e) => return judge(&e),
    }
    // A file this store did not make is set aside, not adopted: a version 0
    // file that already holds objects, or a current file whose schema is not
    // the one the migrations build.
    if version == 0 {
        return match schema::foreign(&conn) {
            Ok(false) => Ok(Health::Healthy),
            Ok(true) => Ok(Health::Corrupt(
                "the file holds tables this store did not create".into(),
            )),
            Err(e) => judge(&e),
        };
    }
    if version == supported {
        return match schema::verify(&conn) {
            Ok(None) => Ok(Health::Healthy),
            Ok(Some(problem)) => Ok(Health::Corrupt(problem)),
            Err(e) => judge(&e),
        };
    }
    Ok(Health::Healthy)
}

fn judge(error: &rusqlite::Error) -> Result<Health, StateError> {
    match cause(error) {
        Cause::Corrupt => Ok(Health::Corrupt(error.to_string())),
        _ => Err(StateError::Unavailable(error.to_string())),
    }
}

/// `None` when `PRAGMA integrity_check` says `ok`, else its first complaint.
pub(super) fn integrity(conn: &Connection) -> rusqlite::Result<Option<String>> {
    let mut statement = conn.prepare("PRAGMA integrity_check(1)")?;
    let mut rows = statement.query([])?;
    let mut first = None;
    if let Some(row) = rows.next()? {
        first = Some(row.get::<_, String>(0)?);
    }
    Ok(match first {
        Some(text) if text == "ok" => None,
        Some(text) => Some(text),
        None => Some("integrity_check returned nothing".into()),
    })
}

pub(super) fn main_path(dir: &Path) -> PathBuf {
    dir.join(DB)
}

/// True when any of `state.db`, its WAL or its shm file exists.
pub(super) fn any_exists(dir: &Path) -> bool {
    SUFFIXES
        .iter()
        .any(|suffix| dir.join(format!("{DB}{suffix}")).exists())
}

/// Where a quarantine stands (ADR 0042). The record file holds it, so a
/// restart in any phase resumes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Record {
    pub phase: Phase,
    pub stamp: String,
    /// Full paths of the preserved files. In phase 1 these are the files of
    /// earlier quarantines whose notice was never dismissed; from phase 2 on
    /// they also hold this quarantine's files.
    pub paths: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    /// Moving the files; the fresh database does not exist yet.
    Renaming = 1,
    /// All renames are done; the fresh database is being created.
    Creating = 2,
    /// The fresh database is committed; the notice shows until dismissed.
    NoticePending = 3,
}

impl Record {
    fn encode(&self) -> String {
        serde_json::json!({
            "phase": self.phase as u8,
            "time": self.stamp,
            "paths": self.paths,
        })
        .to_string()
    }

    fn decode(text: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        let phase = match value["phase"].as_u64()? {
            1 => Phase::Renaming,
            2 => Phase::Creating,
            3 => Phase::NoticePending,
            _ => return None,
        };
        let stamp = value["time"].as_str()?.to_string();
        if !valid_stamp(&stamp) {
            return None;
        }
        let listed = value["paths"].as_array()?;
        // A record this store wrote holds at most MAX_RECORD_PATHS. More is
        // not one of ours, and is refused before any per-path work.
        if listed.len() > MAX_RECORD_PATHS {
            return None;
        }
        let paths = listed
            .iter()
            .map(|p| p.as_str().map(str::to_string))
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            phase,
            stamp,
            paths,
        })
    }

    /// The notice the record stands for: the folder and the preserved names.
    pub(super) fn notice(&self, dir: &Path) -> QuarantineNotice {
        // The record is read back from disk, so only names that exist in the
        // folder are shown; a name with a path in it reduces to its last part.
        let files = self
            .paths
            .iter()
            .filter_map(|p| Path::new(p).file_name())
            .filter(|n| dir.join(n).exists())
            .map(|n| n.to_string_lossy().into_owned())
            .collect();
        QuarantineNotice {
            folder: dir.display().to_string(),
            files,
        }
    }
}

/// The record, if one exists.
///
/// # Errors
/// The record cannot be read or is not one. The store stays closed.
pub(super) fn read_record(dir: &Path) -> Result<Option<Record>, StateError> {
    let path = dir.join(RECORD);
    if let Ok(meta) = fs::symlink_metadata(&path)
        && meta.len() > MAX_RECORD_BYTES
    {
        return Err(StateError::TooLarge {
            file: RECORD.into(),
            bytes: meta.len(),
            max: MAX_RECORD_BYTES,
        });
    }
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "quarantine record unreadable");
            return Err(StateError::Quarantine(format!(
                "the quarantine record {RECORD} cannot be read"
            )));
        }
    };
    Record::decode(&text).map(Some).ok_or_else(|| {
        tracing::warn!(path = %path.display(), "quarantine record does not parse");
        StateError::Quarantine(format!(
            "the quarantine record {RECORD} is not readable; starting empty moves it aside"
        ))
    })
}

/// Keeps a copy of the record that start-empty is about to replace, as
/// `state.db.quarantine.broken-<time>`, and returns its path so the notice
/// can list it. The active record stays where it is: it is replaced
/// atomically by the next record written, never removed first, so a failure
/// at any point leaves a record for the next start. The copy is a hard link
/// (no read of a record that may be oversize or unreadable); where hard links
/// are not supported a record within the size cap is copied. Nothing is
/// deleted.
///
/// # Errors
/// No free name, the link or copy failed, or the folder could not be flushed.
pub(super) fn archive_record(dir: &Path, now_secs: u64) -> Result<String, StateError> {
    let from = dir.join(RECORD);
    let to = (0..1_000)
        .map(|i| {
            dir.join(format!(
                "{RECORD}.broken-{}",
                format_stamp(now_secs.saturating_add(i))
            ))
        })
        .find(|path| !lexists(path))
        .ok_or_else(|| StateError::Quarantine("no free name for the quarantine record".into()))?;
    let fail = |e: std::io::Error| {
        tracing::warn!(from = %from.display(), to = %to.display(), error = %e, "cannot archive the record");
        StateError::Quarantine(format!(
            "the quarantine record {RECORD} could not be archived"
        ))
    };
    if fs::hard_link(&from, &to).is_err() {
        let size = fs::symlink_metadata(&from).map_err(fail)?.len();
        if size > MAX_RECORD_BYTES {
            return Err(StateError::TooLarge {
                file: RECORD.into(),
                bytes: size,
                max: MAX_RECORD_BYTES,
            });
        }
        let mut target = create_new_private(&to).map_err(fail)?;
        target
            .write_all(&fs::read(&from).map_err(fail)?)
            .map_err(fail)?;
        target.sync_all().map_err(fail)?;
    }
    sync_dir(dir)?;
    Ok(to.display().to_string())
}

/// Removes the temporary database of a creation that did not finish. It is
/// this store's own file and is never reused.
pub(super) fn remove_stray_creating(dir: &Path) {
    for suffix in ["", "-wal", "-shm"] {
        let _ = fs::remove_file(dir.join(format!("{DB}.creating{suffix}")));
    }
}

/// `YYYYMMDDTHHMMSSZ`. The stamp becomes part of a file name, so a record
/// holding anything else is refused.
fn valid_stamp(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 16
        && bytes.iter().enumerate().all(|(i, b)| match i {
            8 => *b == b'T',
            15 => *b == b'Z',
            _ => b.is_ascii_digit(),
        })
}

fn target(dir: &Path, stamp: &str, suffix: &str) -> PathBuf {
    dir.join(format!("{DB}.broken-{stamp}{suffix}"))
}

/// Starts a quarantine: picks a free name and writes the phase 1 record.
/// `earlier` are the preserved paths of a notice nobody dismissed yet.
///
/// # Errors
/// No free name, or the record could not be written. Nothing was moved.
pub(super) fn begin(dir: &Path, now_secs: u64, earlier: Vec<String>) -> Result<Record, StateError> {
    let stamp = (0..1_000)
        .map(|i| format_stamp(now_secs.saturating_add(i)))
        .find(|stamp| {
            SUFFIXES
                .iter()
                .all(|suffix| !lexists(&target(dir, stamp, suffix)))
        })
        .ok_or_else(|| StateError::Quarantine("no free quarantine name".into()))?;
    let record = Record {
        phase: Phase::Renaming,
        stamp,
        paths: earlier,
    };
    write_record(dir, &record)?;
    Ok(record)
}

/// Phase 1: runs the renames that remain, then records phase 2 with the full
/// paths of the preserved files. Safe to run again after any partial run.
/// O(1): three renames.
///
/// # Errors
/// A rename failed, or a source and its target both exist. The record stays
/// in phase 1.
pub(super) fn finish_renames(dir: &Path, mut record: Record) -> Result<Record, StateError> {
    // A record that is visible is not yet known to be durable: the flush that
    // followed its rename may have failed. Flush before the first move, and
    // move nothing if that fails, so a power loss cannot leave a partly
    // moved set without the record that ties it together.
    sync_dir(dir)?;
    for suffix in SUFFIXES {
        let from = dir.join(format!("{DB}{suffix}"));
        let to = target(dir, &record.stamp, suffix);
        if !from.exists() {
            continue;
        }
        if lexists(&to) && same_file(&from, &to) {
            // A crash between the link and the removal: finish the move.
            fs::remove_file(&from).map_err(|e| {
                tracing::warn!(path = %from.display(), error = %e, "cannot remove the old name");
                StateError::Quarantine(format!("{} could not be moved", short_name(&from)))
            })?;
            continue;
        }
        move_no_replace(&from, &to).map_err(|e| {
            tracing::warn!(from = %from.display(), to = %to.display(), error = %e, "rename failed");
            if lexists(&to) {
                StateError::Quarantine(format!(
                    "{} and {} both exist",
                    short_name(&from),
                    short_name(&to)
                ))
            } else {
                StateError::Quarantine(format!("{} could not be moved", short_name(&from)))
            }
        })?;
    }
    sync_dir(dir)?;
    for suffix in SUFFIXES {
        let moved = target(dir, &record.stamp, suffix);
        if moved.exists() {
            record.paths.push(moved.display().to_string());
        }
    }
    record.phase = Phase::Creating;
    write_record(dir, &record)?;
    Ok(record)
}

/// Full paths of the files already archived under `stamp`: the targets that
/// exist now. A record that is discarded or archived must carry these
/// forward, or moves it had made but not yet written down would go
/// unlisted in the notice.
pub(super) fn archived_paths(dir: &Path, stamp: &str) -> Vec<String> {
    SUFFIXES
        .iter()
        .map(|suffix| target(dir, stamp, suffix))
        .filter(|path| lexists(path))
        .map(|path| path.display().to_string())
        .collect()
}

/// Phase 3: the fresh database is committed.
pub(super) fn notice_pending(dir: &Path, mut record: Record) -> Result<Record, StateError> {
    record.phase = Phase::NoticePending;
    write_record(dir, &record)?;
    Ok(record)
}

/// Phase 4: the user dismissed the notice. Removes the record.
///
/// Nothing moves after this step, so the order it needs is only that the
/// removal is eventually durable. If the flush fails the error is reported;
/// after a power loss the record may come back in phase 3, which shows the
/// notice once more and is dismissed again. Nothing is lost either way.
pub(super) fn done(dir: &Path) -> Result<(), StateError> {
    match fs::remove_file(dir.join(RECORD)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(StateError::Quarantine(format!("remove the record: {e}"))),
    }
    sync_dir(dir)?;
    Ok(())
}

/// Writes the record whole through a temporary file and a rename, so a
/// crash leaves the old record or the new one.
fn write_record(dir: &Path, record: &Record) -> Result<(), StateError> {
    let fail = |e: std::io::Error| {
        tracing::warn!(error = %e, dir = %dir.display(), "cannot write the quarantine record");
        StateError::Quarantine(format!(
            "the quarantine record {RECORD} could not be written"
        ))
    };
    let temporary = dir.join(format!("{RECORD}.tmp"));
    let mut kept = record.clone();
    if kept.paths.len() > MAX_RECORD_PATHS {
        kept.paths.drain(..kept.paths.len() - MAX_RECORD_PATHS);
    }
    let mut file = replace_private(&temporary).map_err(fail)?;
    file.write_all(kept.encode().as_bytes()).map_err(fail)?;
    file.sync_all().map_err(fail)?;
    drop(file);
    fs::rename(&temporary, dir.join(RECORD)).map_err(fail)?;
    sync_dir(dir)?;
    Ok(())
}

/// The last part of a path, for messages. Full paths go to the log only.
pub(super) fn short_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(|| "?".into(), |n| n.to_string_lossy().into_owned())
}

/// Creates a file that must not exist yet, mode 0600 on Unix. `create_new`
/// is `O_CREAT | O_EXCL`, which fails on a symbolic link at the name instead
/// of following it.
pub(super) fn create_new_private(path: &Path) -> std::io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// Removes a stale file at `path`, then creates it new and private.
pub(super) fn replace_private(path: &Path) -> std::io::Result<fs::File> {
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    create_new_private(path)
}

/// Refuses a symbolic link or anything but a regular file at the names the
/// store reads or writes: a planted link would make a write land elsewhere.
///
/// # Errors
/// [`StateError::Unavailable`] naming the file.
pub(super) fn check_regular(dir: &Path) -> Result<(), StateError> {
    for name in ["state.db", "state.db-wal", "state.db-shm", RECORD, LOCK] {
        match fs::symlink_metadata(dir.join(name)) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => {
                tracing::warn!(path = %dir.join(name).display(), "not a regular file");
                return Err(StateError::Unavailable(format!(
                    "{name} is a link or not a regular file"
                )));
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(path = %dir.join(name).display(), error = %e, "cannot examine");
                return Err(StateError::Unavailable(format!(
                    "{name} cannot be examined"
                )));
            }
        }
    }
    Ok(())
}

/// True when a name exists, a dangling link included.
pub(super) fn lexists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Moves `from` to `to` without ever replacing `to`.
///
/// On Unix a hard link fails when the target exists, then the source name is
/// removed; an interruption between the two leaves both names on one file,
/// which [`same_file`] recognises at the next start. Elsewhere the target is
/// checked first and the file renamed: the store holds its lock, so nothing
/// else creates the target in between, and no half-moved state exists.
pub(super) fn move_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        match fs::hard_link(from, to) {
            Ok(()) => fs::remove_file(from),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(e),
            Err(_) if lexists(to) => Err(std::io::ErrorKind::AlreadyExists.into()),
            Err(_) => fs::rename(from, to),
        }
    }
    #[cfg(not(unix))]
    {
        if lexists(to) {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        fs::rename(from, to)
    }
}

/// True when both names are regular files and the same file: the state after
/// a crash between the link and the removal in [`move_no_replace`]. Links are
/// not followed, so an archive name that is a symbolic link to the active
/// file is never taken for a completed hard link.
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        match (fs::symlink_metadata(a), fs::symlink_metadata(b)) {
            (Ok(a), Ok(b)) => {
                a.is_file() && b.is_file() && a.dev() == b.dev() && a.ino() == b.ino()
            }
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        // Nothing here makes a hard link, so no half-moved pair arises.
        let _ = (a, b);
        false
    }
}

/// Flushes the folder so the renames and creations in it are durable.
///
/// Fail closed: where a directory flush is supported, an error is returned
/// and the caller stops, so the record never runs ahead of the moves it
/// orders. Two cases are not errors. Where the filesystem does not support a
/// directory flush (`Unsupported` or `InvalidInput`, as some network
/// filesystems answer), the flush is skipped. On Windows a directory cannot
/// be opened for a flush: there, rename durability relies on the filesystem,
/// and the record phases keep a restart safe regardless, because the record
/// file itself is flushed before the first move and each move is resumed
/// file by file, whichever subset of them survived.
pub(super) fn sync_dir(dir: &Path) -> Result<(), StateError> {
    match flush_dir(dir) {
        Ok(()) => Ok(()),
        Err(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::Unsupported | std::io::ErrorKind::InvalidInput
            ) =>
        {
            tracing::debug!(error = %e, "directory flush is not supported here");
            Ok(())
        }
        Err(e) => {
            tracing::warn!(dir = %dir.display(), error = %e, "cannot flush the state folder");
            Err(StateError::Quarantine(
                "the state folder could not be flushed to disk".into(),
            ))
        }
    }
}

#[cfg_attr(
    not(unix),
    allow(clippy::unnecessary_wraps, reason = "only Unix flushes a folder")
)]
fn flush_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if let Some(result) = FLUSH_HOOK.with(|hook| hook.borrow_mut().as_mut().map(|f| f(dir))) {
        return result;
    }
    #[cfg(unix)]
    {
        fs::File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

#[cfg(test)]
type FlushHook = Box<dyn FnMut(&Path) -> std::io::Result<()>>;

#[cfg(test)]
thread_local! {
    /// Replaces the folder flush on this thread, for tests.
    pub(super) static FLUSH_HOOK: std::cell::RefCell<Option<FlushHook>> =
        const { std::cell::RefCell::new(None) };
}

/// UTC time as `YYYYMMDDTHHMMSSZ`.
pub(super) fn format_stamp(secs: u64) -> String {
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rest = secs % 86_400;
    let (year, month, day) = civil(days);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// Days since 1970-01-01 to (year, month, day), proleptic Gregorian.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}
