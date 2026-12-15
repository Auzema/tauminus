// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Read-only recovery information for the transfer queue after a restart.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};

/// A record written before a local original is captured. The backup keeps its basename.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocalSwap {
    version: u8,
    pub destination: PathBuf,
    pub original: PathBuf,
    pub published: bool,
}

fn local_record_name(original: &Path) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    let digest = Sha256::digest(original.as_os_str().as_encoded_bytes());
    let mut filename = String::with_capacity(64 + ".local-swap".len());
    for byte in digest {
        let _ = write!(filename, "{byte:02x}");
    }
    filename.push_str(".local-swap");
    filename
}

impl LocalSwap {
    fn valid(&self) -> bool {
        let Some(work) = self.original.parent().and_then(Path::parent) else {
            return false;
        };
        self.version == 1
            && self.destination.is_absolute()
            && self.destination.file_name().is_some()
            && self.destination.file_name() == self.original.file_name()
            && self.original.parent().and_then(Path::file_name) == Some("original".as_ref())
            && work.parent() == self.destination.parent()
            && work
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.strip_prefix(".tauminus-replace-").is_some_and(|tail| {
                        !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_alphanumeric())
                    })
                })
    }

    fn write(&self, path: &Path, new: bool) -> io::Result<()> {
        let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
        let mut next = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(next.as_file_mut(), self)?;
        next.flush()?;
        next.as_file().sync_all()?;
        if new {
            next.persist_noclobber(path)?;
        } else {
            next.persist(path)?;
        }
        sync_directory(parent)
    }

    /// Hide a settled notice only when the recorded original is confirmed absent.
    /// Permission errors and other uncertain lookups keep its recovery information available.
    pub fn original_missing(&self) -> bool {
        matches!(fs::symlink_metadata(&self.original), Err(error) if error.kind() == io::ErrorKind::NotFound)
    }

    /// Decode an existing local journal without reading or changing the destination.
    pub fn read(path: &Path) -> io::Result<Self> {
        let bytes = read_journal(path)?;
        let value: Self = serde_json::from_slice(&bytes)?;
        if !value.valid()
            || path.file_name().and_then(|n| n.to_str())
                != Some(local_record_name(&value.original).as_str())
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(value)
    }
}

/// Read one bounded recovery record through a single handle. The local and
/// SFTP journals live in the same device-private transfer directory.
pub fn read_journal(path: &Path) -> io::Result<Vec<u8>> {
    const LIMIT: u64 = 64 * 1024;
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_NOCTTY);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        // FILE_FLAG_OPEN_REPARSE_POINT opens a link itself.
        options.custom_flags(0x0020_0000);
    }
    let file = options.open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        if meta.uid() != nix::unistd::getuid().as_raw()
            || meta.nlink() != 1
            || meta.mode() & 0o022 != 0
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt as _;
        // FILE_ATTRIBUTE_REPARSE_POINT includes junctions as well as symlinks.
        if meta.file_attributes() & 0x400 != 0 {
            return Err(io::ErrorKind::InvalidData.into());
        }
    }
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > LIMIT {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(bytes)
}

/// Persists changes to a directory where the OS provides directory fsync.
pub fn sync_directory(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::File::open(path)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

/// The path of a folder named by volume and file ID, as `/.vol/<device>/<id>`
/// names a held transfer folder. `realpath` cannot resolve one: it looks up
/// the name a part at a time, and `/.vol/<device>` alone names nothing. The
/// open folder reports its own path. Called directly rather than through
/// nix, whose `F_GETPATH` panics on a path that is not UTF-8.
#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "nix's F_GETPATH wrapper panics on a path that is not UTF-8"
)]
fn held_folder_path(folder: &Path) -> io::Result<PathBuf> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::ffi::OsStringExt as _;
    let folder = fs::File::open(folder)?;
    let size = usize::try_from(nix::libc::PATH_MAX).map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut path = vec![0_u8; size];
    // SAFETY: the descriptor stays open for the call, and F_GETPATH writes
    // at most PATH_MAX bytes, its NUL included, into the buffer.
    if unsafe { nix::libc::fcntl(folder.as_raw_fd(), nix::libc::F_GETPATH, path.as_mut_ptr()) }
        == -1
    {
        return Err(io::Error::last_os_error());
    }
    let end = path
        .iter()
        .position(|&byte| byte == 0)
        .ok_or(io::ErrorKind::InvalidData)?;
    path.truncate(end);
    Ok(PathBuf::from(std::ffi::OsString::from_vec(path)))
}

/// A retained journal is the evidence available after a crash or failed cleanup.
/// Dropping this handle never deletes the record.
#[derive(Debug)]
pub struct LocalJournal {
    path: PathBuf,
    swap: LocalSwap,
}

impl LocalJournal {
    pub fn begin(state: &Path, destination: &Path, original: &Path) -> io::Result<Self> {
        let display_path = |path: &Path| -> io::Result<PathBuf> {
            let path = std::path::absolute(path)?;
            let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
            let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
            #[cfg(target_os = "linux")]
            if parent.starts_with("/proc/self/fd") {
                return Ok(parent.canonicalize()?.join(name));
            }
            #[cfg(target_os = "macos")]
            if parent.starts_with("/.vol") {
                return Ok(held_folder_path(parent)?.join(name));
            }
            let _ = (parent, name);
            Ok(path)
        };
        let destination = display_path(destination)?;
        let original = display_path(original)?;
        let path = state.join(local_record_name(&original));
        let swap = LocalSwap {
            version: 1,
            destination,
            original,
            published: false,
        };
        if !swap.valid() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        fs::create_dir_all(state)?;
        swap.write(&path, true)?;
        Ok(Self { path, swap })
    }

    pub fn confirm(&mut self) -> io::Result<()> {
        self.swap.published = true;
        self.swap.write(&self.path, false)
    }

    pub fn clear(&self) -> io::Result<()> {
        fs::remove_file(&self.path)?;
        sync_directory(self.path.parent().ok_or(io::ErrorKind::InvalidInput)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restarted_reader_distinguishes_confirmation_and_rejects_a_misnamed_record() {
        let root = tempfile::tempdir().unwrap();
        let destination = root.path().join("report");
        let original = root.path().join(".tauminus-replace-abc123/original/report");
        fs::create_dir_all(original.parent().unwrap()).unwrap();
        fs::write(&original, b"approved original").unwrap();
        let mut journal =
            LocalJournal::begin(&root.path().join("state"), &destination, &original).unwrap();
        assert!(!LocalSwap::read(&journal.path).unwrap().published);
        fs::write(&destination, b"published").unwrap();
        journal.confirm().unwrap();
        let found = LocalSwap::read(&journal.path).unwrap();
        assert!(found.published);
        assert_eq!(fs::read(found.destination).unwrap(), b"published");
        assert_eq!(fs::read(found.original).unwrap(), b"approved original");
        let wrong = root.path().join("wrong.local-swap");
        fs::copy(&journal.path, &wrong).unwrap();
        assert!(LocalSwap::read(&wrong).is_err());
        journal.clear().unwrap();
        assert!(!journal.path.exists());
    }

    /// A transfer into a held folder names it as its I/O path does
    /// (`/proc/self/fd/<n>` on Linux, `/.vol/<device>/<id>` on macOS). The
    /// record keeps the folder's own path, which a later start can open.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_journal_through_a_held_folder_records_the_folders_own_path() {
        let root = tempfile::tempdir().unwrap();
        let real = root.path().canonicalize().unwrap();
        let held = crate::TransferDirectory::open(&real).unwrap();
        let io = held.io_path().unwrap();
        assert_ne!(io, real);
        let original = Path::new(".tauminus-replace-abc123/original/report");
        fs::create_dir_all(io.join(original).parent().unwrap()).unwrap();
        let journal =
            LocalJournal::begin(&real.join("state"), &io.join("report"), &io.join(original))
                .unwrap();
        let found = LocalSwap::read(&journal.path).unwrap();
        assert_eq!(found.destination, real.join("report"));
        assert_eq!(found.original, real.join(original));
    }
}
