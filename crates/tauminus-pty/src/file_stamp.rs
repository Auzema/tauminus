// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A stamp of the file a path on This computer leads to, so that a YOLO
//! grant can tell when the file behind a tool's path was replaced or
//! rewritten after it was granted (#1136), and the open file it was read
//! from, so that nobody swaps it before it loads (#1144).

use std::fs::File;
use std::io::{self, Read as _};
use std::path::Path;

use sha2::{Digest as _, Sha256};

/// How much of a file's start [`HeldFile::head`] keeps: a `#!` line.
const HEAD_BYTES: usize = 256;

/// The regular file a path leads to once its links are followed, still open.
///
/// On Windows nothing can write, replace, rename or delete the file, or
/// rename a folder above it, until this is dropped. Unix has no such lock:
/// there the stamp says what the file held when it was read, and no more.
#[derive(Debug)]
pub struct HeldFile {
    /// Where the file is, with no link on the way.
    pub path: String,
    /// The file's volume and id (the device and inode on Unix) and the
    /// SHA-256 of its contents. Times are left out: a writer can set them
    /// back, and `chmod` or another hard link moves `ctime` (#1144). The text
    /// is opaque: compare it and store it, never parse it.
    pub stamp: String,
    /// The file's first bytes, from the read that made the stamp.
    pub head: Vec<u8>,
    _file: File,
}

/// Opens, reads and holds the file `path` leads to. Blocking, O(n) in the
/// file: run it off the async runtime.
///
/// # Errors
/// A path that is not absolute or not Unicode, one that does not lead to a
/// regular file or, on Windows, leads to a network share or a file open for
/// writing, and what opening or reading it fails with.
pub fn hold_file(path: &str) -> io::Result<HeldFile> {
    if !Path::new(path).is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the path is not absolute",
        ));
    }
    let (mut file, real, id) = open(path)?;
    let path = real
        .into_os_string()
        .into_string()
        .map_err(|_| io::Error::other("the path is not valid Unicode"))?;
    let mut hash = Sha256::new();
    let mut head = Vec::new();
    let mut chunk = vec![0_u8; 1 << 20];
    loop {
        let count = match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        hash.update(&chunk[..count]);
        let missing = HEAD_BYTES - head.len();
        head.extend_from_slice(&chunk[..count.min(missing)]);
    }
    let mut stamp = format!("2:{id}:");
    for byte in hash.finalize() {
        use std::fmt::Write as _;
        write!(stamp, "{byte:02x}").map_err(io::Error::other)?;
    }
    Ok(HeldFile {
        path,
        stamp,
        head,
        _file: file,
    })
}

#[cfg(windows)]
use crate::local_fs::hold_resolved_file as open;

#[cfg(unix)]
fn open(path: &str) -> io::Result<(File, std::path::PathBuf, String)> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let real = std::fs::canonicalize(path)?;
    // A FIFO put at the path does not block the open, nothing opened becomes
    // the controlling terminal, and a link put there now is not followed.
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NONBLOCK | nix::libc::O_NOCTTY | nix::libc::O_NOFOLLOW)
        .open(&real)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    let id = format!("{:x}:{:x}", metadata.dev(), metadata.ino());
    Ok((file, real, id))
}

#[cfg(test)]
mod tests {
    use super::hold_file;
    use std::fs;
    use std::path::Path;

    fn stamp(path: &Path) -> std::io::Result<String> {
        hold_file(path.to_str().unwrap()).map(|held| held.stamp)
    }

    /// A file renamed over the path is another file, even with the same
    /// contents; the same file rewritten in place has other contents. Either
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

    /// The same size and the old times set back do not hide a rewrite, and
    /// new times alone are not one (#1144).
    #[test]
    fn a_stamp_follows_the_contents_and_not_the_times() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("codex.js");
        fs::write(&file, "one").unwrap();
        let first = stamp(&file).unwrap();
        let written = fs::metadata(&file).unwrap().modified().unwrap();
        let set_written = |time| {
            let open = fs::OpenOptions::new().write(true).open(&file).unwrap();
            open.set_times(fs::FileTimes::new().set_modified(time))
                .unwrap();
        };

        fs::write(&file, "two").unwrap();
        set_written(written);
        assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), written);
        assert_ne!(stamp(&file).unwrap(), first);

        fs::write(&file, "one").unwrap();
        set_written(written + std::time::Duration::from_secs(60));
        assert_eq!(stamp(&file).unwrap(), first);
    }

    /// Another hard link and a `chmod`, as pnpm and Nix make, move `ctime`
    /// and nothing the stamp holds (#1144).
    #[cfg(unix)]
    #[test]
    fn a_hard_link_or_chmod_keeps_the_stamp() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("codex");
        fs::write(&file, "one").unwrap();
        let first = stamp(&file).unwrap();
        fs::hard_link(&file, dir.path().join("store")).unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(stamp(&file).unwrap(), first);
    }

    /// A folder, a path that is not there and a relative path have none.
    #[test]
    fn only_a_regular_file_at_an_absolute_path_is_stamped() {
        let dir = tempfile::tempdir().unwrap();
        assert!(stamp(dir.path()).is_err());
        assert!(stamp(&dir.path().join("gone")).is_err());
        assert!(hold_file("codex.js").is_err());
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
        assert_eq!(
            hold_file(link.to_str().unwrap()).unwrap().path,
            fs::canonicalize(&a).unwrap().to_str().unwrap()
        );
        fs::remove_file(&link).unwrap();
        std::os::unix::fs::symlink(&b, &link).unwrap();
        assert_eq!(stamp(&link).unwrap(), stamp(&b).unwrap());
        assert_ne!(stamp(&a).unwrap(), stamp(&b).unwrap());
    }

    /// While a file is held, nothing writes, replaces, renames or deletes it,
    /// and no folder above it is renamed away; a program can still be read
    /// (#1144). A file someone has open for writing is not held at all.
    #[cfg(windows)]
    #[test]
    fn a_held_file_cannot_be_swapped_until_it_is_dropped() {
        let dir = tempfile::tempdir().unwrap();
        let above = dir.path().join("package");
        fs::create_dir_all(above.join("bin")).unwrap();
        let file = above.join("bin").join("codex.exe");
        let other = dir.path().join("evil.exe");
        fs::write(&file, "one").unwrap();
        fs::write(&other, "two").unwrap();

        let writer = fs::OpenOptions::new().write(true).open(&file).unwrap();
        assert!(stamp(&file).is_err());
        drop(writer);

        let held = hold_file(file.to_str().unwrap()).unwrap();
        assert!(fs::write(&file, "two").is_err());
        assert!(fs::rename(&other, &file).is_err());
        assert!(fs::rename(&file, dir.path().join("moved.exe")).is_err());
        assert!(fs::remove_file(&file).is_err());
        assert!(fs::rename(above.join("bin"), above.join("old")).is_err());
        assert!(fs::rename(&above, dir.path().join("old")).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"one");
        drop(held);
        fs::rename(&above, dir.path().join("old")).unwrap();
    }

    /// A junction on the way is resolved: the held path does not go through
    /// it, so moving the junction changes nothing that starts from there.
    #[cfg(windows)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a plain test thread, not a runtime worker: blocking stalls nothing"
    )]
    fn a_held_file_is_named_without_the_junctions_that_lead_to_it() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        let link = dir.path().join("link");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("codex.exe"), "one").unwrap();
        let made = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .args([&link, &real])
            .output()
            .unwrap();
        assert!(made.status.success());
        let through = hold_file(link.join("codex.exe").to_str().unwrap()).unwrap();
        let direct = hold_file(real.join("codex.exe").to_str().unwrap()).unwrap();
        assert_eq!(through.path, direct.path);
        assert_eq!(through.stamp, direct.stamp);
        assert!(through.path.ends_with(r"\real\codex.exe"));
        fs::remove_dir(&link).unwrap();
    }
}
