// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The hook journal on this host (ADR 0037, "One journal per host"): its
//! files, the header, the repair of a missing file and the rotation. `status`
//! writes a line with these, and `journal` streams the files to the desktop.
//!
//! Every file is opened without following a symbolic link and checked after
//! it is opened: a regular file of this user with mode 0600. Anything else is
//! refused, and nothing is written to it.

use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use nix::fcntl::OFlag;
use serde::{Deserialize, Serialize};
use tauminus_domain::agent_journal::{self as layout, MAX_LINE};

use crate::sys::{self, Lock, Unsafe};

/// Each lock wait of a hook or a rotation (ADR 0037, "Hook contract").
pub(crate) const LOCK_WAIT: Duration = Duration::from_secs(1);

/// The first line of each journal file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Header {
    pub(crate) generation: u64,
    pub(crate) created_ms: u64,
}

impl Header {
    /// The header as its line, the newline included.
    pub(crate) fn line(self) -> Vec<u8> {
        format!(
            "{{\"generation\":{},\"created_ms\":{}}}\n",
            self.generation, self.created_ms
        )
        .into_bytes()
    }
}

/// Why a journal file cannot be used.
#[derive(Debug)]
pub(crate) enum Refused {
    /// The folder or the file is a link, of another user, or open to others.
    Unsafe(Unsafe),
    /// The file has no valid header.
    NoHeader,
    Io(io::Error),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsafe(Unsafe::Missing) => f.write_str("a journal folder is missing"),
            Self::Unsafe(Unsafe::WrongType) => {
                f.write_str("a journal file or folder is a link or of the wrong type")
            }
            Self::Unsafe(Unsafe::WrongOwner) => {
                f.write_str("a journal file or folder belongs to another user")
            }
            Self::Unsafe(Unsafe::WrongMode) => {
                f.write_str("a journal file or folder is open to other users")
            }
            Self::NoHeader => f.write_str("a journal file has no valid header"),
            Self::Io(error) => write!(f, "the journal could not be used: {}", error.kind()),
        }
    }
}

impl From<io::Error> for Refused {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The journal's files for the user whose home folder is `home`.
#[derive(Debug, Clone)]
pub(crate) struct Journal {
    folder: PathBuf,
    uid: u32,
}

impl Journal {
    /// `uid` is the user every file must belong to: this process's in the
    /// helper, another one in a test that checks the refusal.
    pub(crate) fn new(home: &Path, uid: u32) -> Self {
        Self {
            folder: home.join(layout::FOLDER),
            uid,
        }
    }

    #[cfg(test)]
    pub(crate) fn folder(&self) -> &Path {
        &self.folder
    }

    pub(crate) fn current(&self) -> PathBuf {
        self.folder.join(layout::CURRENT)
    }

    pub(crate) fn previous(&self) -> PathBuf {
        self.folder.join(layout::PREVIOUS)
    }

    fn next(&self) -> PathBuf {
        self.folder.join(layout::NEXT)
    }

    pub(crate) fn seq(&self, agent: &str) -> PathBuf {
        self.folder.join(layout::SEQ).join(agent)
    }

    pub(crate) fn lost(&self, agent: &str) -> PathBuf {
        self.folder.join(layout::SEQ).join(format!("{agent}.lost"))
    }

    /// The agent's sequence lock: a stable file, never replaced while the
    /// session runs, so every hook of the agent locks the same one.
    pub(crate) fn seq_lock(&self, agent: &str) -> PathBuf {
        self.folder.join(layout::SEQ).join(format!("{agent}.lock"))
    }

    /// Where the agent's next number is written before it replaces the
    /// sequence file.
    pub(crate) fn seq_next(&self, agent: &str) -> PathBuf {
        self.folder.join(layout::SEQ).join(format!("{agent}.new"))
    }

    /// Opens a staging file to write it whole: created with mode 0600 when
    /// missing, checked on the opened file, and only then emptied. A file
    /// that fails the check keeps its content.
    pub(crate) fn open_staging(&self, path: &Path) -> Result<File, Refused> {
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(OFlag::O_NOFOLLOW.bits() | OFlag::O_CLOEXEC.bits())
            .open(path)?;
        self.check(&file)?;
        file.set_len(0)?;
        Ok(file)
    }

    /// Creates the folder and its `seq` folder with mode 0700 when missing,
    /// then checks the folder: this user's, not a link, closed to others.
    pub(crate) fn prepare(&self) -> Result<(), Refused> {
        sys::create_private_dir(&self.folder.join(layout::SEQ))?;
        sys::check_folder(&self.folder, self.uid).map_err(Refused::Unsafe)?;
        sys::check_folder(&self.folder.join(layout::SEQ), self.uid).map_err(Refused::Unsafe)
    }

    /// `journal.lock`, shared while a hook writes, until `deadline`.
    pub(crate) fn lock_shared(&self, deadline: Instant) -> Option<Lock> {
        let file = self.open_lock().ok()?;
        sys::lock_shared_until(file, deadline).ok()
    }

    /// `journal.lock`, exclusive while a rotation or a repair runs, until
    /// `deadline`.
    pub(crate) fn lock_exclusive(&self, deadline: Instant) -> Option<Lock> {
        let file = self.open_lock().ok()?;
        sys::lock_until(file, deadline).ok()
    }

    fn open_lock(&self) -> Result<File, Refused> {
        let file = sys::open_private(&self.folder.join(layout::LOCK), false)?;
        self.check(&file)?;
        Ok(file)
    }

    /// Opens the current file to append a line: never created here, so a
    /// journal file never lacks its header. `Ok(None)` when it is missing.
    pub(crate) fn open_append(&self) -> Result<Option<File>, Refused> {
        let opened = OpenOptions::new()
            .append(true)
            .custom_flags(OFlag::O_NOFOLLOW.bits() | OFlag::O_CLOEXEC.bits())
            .open(self.current());
        match opened {
            Ok(file) => {
                self.check(&file)?;
                Ok(Some(file))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Opens `path` to read it, checked. `Ok(None)` when it is missing.
    pub(crate) fn open_read(&self, path: &Path) -> Result<Option<File>, Refused> {
        let opened = OpenOptions::new()
            .read(true)
            .custom_flags(OFlag::O_NOFOLLOW.bits() | OFlag::O_CLOEXEC.bits())
            .open(path);
        match opened {
            Ok(file) => {
                self.check(&file)?;
                Ok(Some(file))
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// The rule for every journal file, on the opened file itself: a
    /// regular file of this user with mode 0600.
    fn check(&self, file: &File) -> Result<(), Refused> {
        let meta = file.metadata()?;
        if !meta.file_type().is_file() {
            return Err(Refused::Unsafe(Unsafe::WrongType));
        }
        if meta.uid() != self.uid {
            return Err(Refused::Unsafe(Unsafe::WrongOwner));
        }
        if meta.mode() & 0o777 != 0o600 {
            return Err(Refused::Unsafe(Unsafe::WrongMode));
        }
        Ok(())
    }

    /// The header of `path`, `Ok(None)` when the file is missing.
    pub(crate) fn header_of(&self, path: &Path) -> Result<Option<Header>, Refused> {
        let Some(mut file) = self.open_read(path)? else {
            return Ok(None);
        };
        read_header(&mut file).map(Some)
    }

    /// With `journal.lock` held exclusive: makes the current file exist.
    /// A rotation cut between its two renames is finished; otherwise a new
    /// file gets the generation after the previous file's, or 1.
    pub(crate) fn repair(&self, now_ms: u64) -> Result<(), Refused> {
        if self.open_read(&self.current())?.is_some() {
            return Ok(());
        }
        if matches!(self.header_of(&self.next()), Ok(Some(_))) {
            fs::rename(self.next(), self.current())?;
            return Ok(());
        }
        let generation = match self.header_of(&self.previous()) {
            Ok(Some(header)) => header.generation.saturating_add(1),
            _ => 1,
        };
        self.start_generation(generation, now_ms)
    }

    /// With `journal.lock` held exclusive: moves the current file aside and
    /// starts the next generation. No line is copied.
    pub(crate) fn rotate(&self, now_ms: u64) -> Result<(), Refused> {
        let header = self.header_of(&self.current())?.ok_or(Refused::NoHeader)?;
        self.start_generation(header.generation.saturating_add(1), now_ms)
    }

    /// Writes the next file with its header, `fsync`s it, moves the current
    /// file (if any) to the previous one and the next file into its place.
    fn start_generation(&self, generation: u64, now_ms: u64) -> Result<(), Refused> {
        let mut next = self.open_staging(&self.next())?;
        next.write_all(
            &Header {
                generation,
                created_ms: now_ms,
            }
            .line(),
        )?;
        next.sync_all()?;
        drop(next);
        match fs::rename(self.current(), self.previous()) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        fs::rename(self.next(), self.current())?;
        Ok(())
    }
}

/// Reads the header line from the start of `file` and leaves the file
/// positioned after it.
pub(crate) fn read_header(file: &mut File) -> Result<Header, Refused> {
    file.seek(SeekFrom::Start(0))?;
    let mut line = Vec::with_capacity(64);
    let mut byte = [0_u8; 1];
    while line.len() < MAX_LINE {
        if file.read(&mut byte)? == 0 {
            return Err(Refused::NoHeader);
        }
        if byte[0] == b'\n' {
            return serde_json::from_slice(&line).map_err(|_| Refused::NoHeader);
        }
        line.push(byte[0]);
    }
    Err(Refused::NoHeader)
}

/// Milliseconds since the Unix epoch.
pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[cfg(test)]
mod tests;
