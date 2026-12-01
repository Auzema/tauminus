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

use rusqlite::{Connection, ErrorCode, OpenFlags};
use tauminus_app::state::{QuarantineNotice, StateError};

use super::schema;

pub(super) const DB: &str = "state.db";
const RECORD: &str = "state.db.quarantine";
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

/// A SQLite error as the port reports it.
pub(super) fn state_error(error: &rusqlite::Error) -> StateError {
    let text = error.to_string();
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
            let mut builder = fs::DirBuilder::new();
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
            match builder.create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => last = Some(e),
                Err(e) => {
                    return Err(StateError::Unavailable(format!("{}: {e}", path.display())));
                }
            }
        }
        Err(StateError::Unavailable(format!(
            "no scratch folder under {}: {}",
            base.display(),
            last.map(|e| e.to_string()).unwrap_or_default()
        )))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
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
    let scratch = Scratch::new()?;
    for suffix in SUFFIXES {
        let from = dir.join(format!("{DB}{suffix}"));
        let to = scratch.0.join(format!("{DB}{suffix}"));
        match fs::copy(&from, &to) {
            Ok(_) => {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let _ = fs::set_permissions(&to, fs::Permissions::from_mode(0o600));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(StateError::Unavailable(format!(
                    "copy {} to check it: {e}",
                    from.display()
                )));
            }
        }
    }
    let conn =
        match Connection::open_with_flags(scratch.0.join(DB), OpenFlags::SQLITE_OPEN_READ_WRITE) {
            Ok(conn) => conn,
            Err(e) => return judge(&e),
        };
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
    match integrity(&conn) {
        Ok(None) => Ok(Health::Healthy),
        Ok(Some(problem)) => Ok(Health::Corrupt(problem)),
        Err(e) => judge(&e),
    }
}

fn judge(error: &rusqlite::Error) -> Result<Health, StateError> {
    match cause(error) {
        Cause::Corrupt => Ok(Health::Corrupt(error.to_string())),
        _ => Err(StateError::Unavailable(error.to_string())),
    }
}

/// `None` when `PRAGMA integrity_check` says `ok`, else its first complaint.
pub(super) fn integrity(conn: &Connection) -> rusqlite::Result<Option<String>> {
    let mut statement = conn.prepare("PRAGMA integrity_check")?;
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
        let paths = value["paths"]
            .as_array()?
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
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            return Err(StateError::Quarantine(format!(
                "the quarantine record {} cannot be read: {e}",
                path.display()
            )));
        }
    };
    Record::decode(&text).map(Some).ok_or_else(|| {
        StateError::Quarantine(format!(
            "the quarantine record {} is not readable; starting empty moves it aside",
            path.display()
        ))
    })
}

/// Moves a record that cannot be used to `state.db.quarantine.broken-<time>`
/// and returns its new path, so the notice can list it. Nothing is deleted.
///
/// # Errors
/// No free name, or the rename failed.
pub(super) fn set_record_aside(dir: &Path, now_secs: u64) -> Result<String, StateError> {
    let from = dir.join(RECORD);
    let to = (0..1_000)
        .map(|i| {
            dir.join(format!(
                "{RECORD}.broken-{}",
                format_stamp(now_secs.saturating_add(i))
            ))
        })
        .find(|path| !path.exists())
        .ok_or_else(|| StateError::Quarantine("no free name for the quarantine record".into()))?;
    fs::rename(&from, &to).map_err(|e| {
        StateError::Quarantine(format!(
            "move the quarantine record {} to {}: {e}",
            from.display(),
            to.display()
        ))
    })?;
    sync_dir(dir);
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
                .all(|suffix| !target(dir, stamp, suffix).exists())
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
    for suffix in SUFFIXES {
        let from = dir.join(format!("{DB}{suffix}"));
        let to = target(dir, &record.stamp, suffix);
        if !from.exists() {
            continue;
        }
        if to.exists() {
            return Err(StateError::Quarantine(format!(
                "{} and {} both exist",
                from.display(),
                to.display()
            )));
        }
        fs::rename(&from, &to)
            .map_err(|e| StateError::Quarantine(format!("rename {}: {e}", from.display())))?;
    }
    sync_dir(dir);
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

/// Phase 3: the fresh database is committed.
pub(super) fn notice_pending(dir: &Path, mut record: Record) -> Result<Record, StateError> {
    record.phase = Phase::NoticePending;
    write_record(dir, &record)?;
    Ok(record)
}

/// Phase 4: the user dismissed the notice. Removes the record.
pub(super) fn done(dir: &Path) -> Result<(), StateError> {
    match fs::remove_file(dir.join(RECORD)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(StateError::Quarantine(format!("remove the record: {e}"))),
    }
    sync_dir(dir);
    Ok(())
}

/// Writes the record whole through a temporary file and a rename, so a
/// crash leaves the old record or the new one.
fn write_record(dir: &Path, record: &Record) -> Result<(), StateError> {
    let io = |e: std::io::Error| StateError::Quarantine(format!("quarantine record: {e}"));
    let temporary = dir.join(format!("{RECORD}.tmp"));
    let mut file = fs::File::create(&temporary).map_err(io)?;
    file.write_all(record.encode().as_bytes()).map_err(io)?;
    file.sync_all().map_err(io)?;
    drop(file);
    fs::rename(&temporary, dir.join(RECORD)).map_err(io)?;
    sync_dir(dir);
    Ok(())
}

/// Makes renames durable where the platform allows; a failure only widens
/// the crash window the record already covers.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = fs::File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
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
