// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What happens to the `state.db` file before it is opened: telling a damaged
//! file from one that is merely busy, refusing a newer version in place, and
//! quarantining a damaged file with its `-wal` and `-shm` (ADR 0042).
//!
//! A quarantine is a sequence of renames. The store writes a record
//! (`state.db.quarantine`, naming the target time) before the first rename and
//! removes it after the last. A record that is still there at startup means
//! the quarantine was interrupted: the remaining renames run, and no fresh
//! database is created while the record exists. Nothing is deleted.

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

/// What a read-only look at an existing file found.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Health {
    Healthy,
    Corrupt(String),
}

/// Looks at `path` through a read-only connection, so a file that is
/// refused, damaged or newer is never opened for writing and SQLite never
/// checkpoints into it. Reads the schema version, refuses a newer one, then
/// runs `PRAGMA integrity_check`, which is O(size of the file).
///
/// # Errors
/// [`StateError::NewerVersion`], or a retryable [`StateError::Unavailable`]
/// when the file cannot be examined for a reason that says nothing about it.
pub(super) fn diagnose(path: &Path) -> Result<Health, StateError> {
    let conn = match Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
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

/// The time of an interrupted quarantine, if its record exists.
///
/// # Errors
/// The record cannot be read or does not hold a time. The store stays closed.
pub(super) fn read_record(dir: &Path) -> Result<Option<String>, StateError> {
    let text = match fs::read_to_string(dir.join(RECORD)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(StateError::Quarantine(format!("quarantine record: {e}"))),
    };
    let stamp = text.trim();
    if valid_stamp(stamp) {
        Ok(Some(stamp.to_string()))
    } else {
        Err(StateError::Quarantine(
            "the quarantine record does not hold a time".into(),
        ))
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

/// Records the quarantine, then moves the files. O(1): three renames.
///
/// # Errors
/// A rename or the record failed. Nothing is deleted; the record stays so
/// the next start resumes.
pub(super) fn quarantine(dir: &Path, now_secs: u64) -> Result<QuarantineNotice, StateError> {
    let stamp = (0..1_000)
        .map(|i| format_stamp(now_secs.saturating_add(i)))
        .find(|stamp| {
            SUFFIXES
                .iter()
                .all(|suffix| !target(dir, stamp, suffix).exists())
        })
        .ok_or_else(|| StateError::Quarantine("no free quarantine name".into()))?;
    write_record(dir, &stamp)?;
    finish(dir, &stamp)
}

/// Runs the renames that remain for `stamp`, removes the record and returns
/// the notice. Safe to run again after any partial run.
///
/// # Errors
/// A rename failed, or a source and its target both exist. The record stays.
pub(super) fn finish(dir: &Path, stamp: &str) -> Result<QuarantineNotice, StateError> {
    for suffix in SUFFIXES {
        let from = dir.join(format!("{DB}{suffix}"));
        let to = target(dir, stamp, suffix);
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
    fs::remove_file(dir.join(RECORD))
        .map_err(|e| StateError::Quarantine(format!("remove the quarantine record: {e}")))?;
    sync_dir(dir);
    let files = SUFFIXES
        .iter()
        .filter(|suffix| target(dir, stamp, suffix).exists())
        .map(|suffix| format!("{DB}.broken-{stamp}{suffix}"))
        .collect();
    Ok(QuarantineNotice {
        folder: dir.display().to_string(),
        files,
    })
}

/// Writes the record whole through a temporary file and a rename, so a
/// crash leaves a complete record or none.
fn write_record(dir: &Path, stamp: &str) -> Result<(), StateError> {
    let io = |e: std::io::Error| StateError::Quarantine(format!("quarantine record: {e}"));
    let temporary = dir.join(format!("{RECORD}.tmp"));
    let mut file = fs::File::create(&temporary).map_err(io)?;
    file.write_all(stamp.as_bytes()).map_err(io)?;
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
