// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A stamp of the file a path on This computer leads to, so that a YOLO
//! grant can tell when the file behind a tool's path was replaced or
//! rewritten after it was granted (#1136).

use std::io;
use std::path::Path;

/// What tells the regular file `path` leads to, once its links are
/// followed, apart from another file put in its place and from itself
/// rewritten: its volume and file index (the device and inode on Unix), its
/// size, its last write time, and its creation time on Windows or its status
/// change time on Unix. Equal stamps mean the same file, unchanged as far as
/// those tell. The text is opaque: compare it and store it, never parse it.
///
/// Every number is read from one open handle. On Windows the path is walked
/// through handles as [`crate::share_links::reaches_network`] walks it, so
/// nothing on a network share is opened.
///
/// # Errors
/// A path that is not absolute, one that does not lead to a regular file or,
/// on Windows, leads to a network share, and what opening or reading it
/// fails with.
pub fn file_stamp(path: &str) -> io::Result<String> {
    if !Path::new(path).is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path is not absolute",
        ));
    }
    stamp(path)
}

#[cfg(windows)]
fn stamp(path: &str) -> io::Result<String> {
    let [volume, file, size, written, created] = crate::local_fs::resolved_file_stamp(path)?;
    Ok(format!("w:{volume:x}:{file:x}:{size}:{written}:{created}"))
}

#[cfg(unix)]
fn stamp(path: &str) -> io::Result<String> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    // A FIFO put at the path does not block the open, and nothing opened
    // becomes the controlling terminal.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOCTTY)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    Ok(format!(
        "u:{:x}:{:x}:{}:{}.{:09}:{}.{:09}",
        metadata.dev(),
        metadata.ino(),
        metadata.size(),
        metadata.mtime(),
        metadata.mtime_nsec(),
        metadata.ctime(),
        metadata.ctime_nsec(),
    ))
}

#[cfg(test)]
mod tests {
    use super::file_stamp;
    use std::fs;
    use std::path::Path;

    fn stamp(path: &Path) -> std::io::Result<String> {
        file_stamp(path.to_str().unwrap())
    }

    /// A file renamed over the path is another file, even with the same
    /// contents; the same file rewritten in place has another size. Either
    /// way the stamp differs.
    #[test]
    fn a_file_replaced_or_rewritten_at_its_path_gets_another_stamp() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("codex.js");
        fs::write(&file, "one").unwrap();
        let first = stamp(&file).unwrap();
        assert_eq!(stamp(&file).unwrap(), first);

        let other = dir.path().join("codex.js.new");
        fs::write(&other, "one").unwrap();
        fs::rename(&other, &file).unwrap();
        let replaced = stamp(&file).unwrap();
        assert_ne!(replaced, first);

        fs::write(&file, "rewritten").unwrap();
        assert_ne!(stamp(&file).unwrap(), replaced);
    }

    /// A folder, a path that is not there and a relative path have none.
    #[test]
    fn only_a_regular_file_at_an_absolute_path_is_stamped() {
        let dir = tempfile::tempdir().unwrap();
        assert!(stamp(dir.path()).is_err());
        assert!(stamp(&dir.path().join("gone")).is_err());
        assert!(file_stamp("codex.js").is_err());
    }

    /// A link is stamped as the file it leads to, so a link retargeted to
    /// another file has that file's stamp.
    #[cfg(unix)]
    #[test]
    fn a_link_is_stamped_as_the_file_it_leads_to() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.js");
        let b = dir.path().join("b.js");
        fs::write(&a, "a").unwrap();
        fs::write(&b, "b").unwrap();
        let link = dir.path().join("codex");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        assert_eq!(stamp(&link).unwrap(), stamp(&a).unwrap());
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&b, &link).unwrap();
        assert_eq!(stamp(&link).unwrap(), stamp(&b).unwrap());
        assert_ne!(stamp(&a).unwrap(), stamp(&b).unwrap());
    }
}
