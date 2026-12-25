// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Verify the native release resource before passing its path to a local PTY.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read as _, Seek as _};
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::{Component, Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tauminus_app::guard_broker::MAX_HELPER_BYTES;
use tauminus_domain::agent_journal::{HELPER_PROTOCOL, HELPER_VERSION};

/// Return the verified resource's absolute path for the local agent's PTY.
pub async fn verified_bundled_helper(path: PathBuf, digest: &str) -> Option<String> {
    let digest = digest.to_owned();
    let (path, _opened, before) =
        tokio::task::spawn_blocking(move || verify_resource(path, &digest))
            .await
            .ok()??;
    let mut check = tokio::process::Command::new(&path);
    check
        .arg("version")
        .env_clear()
        .current_dir("/")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let version = tokio::time::timeout(Duration::from_secs(5), check.output())
        .await
        .ok()?
        .ok()?;
    let expected = format!("tauminus-guard {HELPER_VERSION} protocol {HELPER_PROTOCOL}\n");
    if !version.status.success() || version.stdout != expected.as_bytes() {
        return None;
    }
    let now = tokio::fs::symlink_metadata(&path).await.ok()?;
    if !now.is_file() || identity(&now) != identity(&before) {
        return None;
    }
    path.into_os_string().into_string().ok()
}

/// Gives a copy of the verified resource at `path` below `folder`, in a
/// directory of its own for each build of it. What runs from there goes on
/// when an update replaces the app. The copy is checked each time.
///
/// Blocks for as long as it takes to read the helper twice.
pub fn installed_helper(path: &Path, digest: &str, folder: &Path) -> Option<PathBuf> {
    use std::io::Write as _;
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    let folder = folder.join(digest.get(..16)?);
    let copy = folder.join("tauminus-guard");
    if let Some((copy, ..)) = verify_resource(copy.clone(), digest) {
        return Some(copy);
    }
    let (_, mut from, _) = verify_resource(path.to_owned(), digest)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .ok()?;
    // A new file, renamed once it is whole: a holder may run from the old one.
    let mut to = tempfile::NamedTempFile::new_in(&folder).ok()?;
    from.rewind().ok()?;
    io::copy(&mut from, &mut to).ok()?;
    to.flush().ok()?;
    to.as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))
        .ok()?;
    to.as_file().sync_all().ok()?;
    to.persist(&copy).ok()?;
    verify_resource(copy, digest).map(|(copy, ..)| copy)
}

fn identity(meta: &Metadata) -> (u64, u64, u64, i64, i64) {
    (
        meta.dev(),
        meta.ino(),
        meta.len(),
        meta.ctime(),
        meta.ctime_nsec(),
    )
}

fn verify_resource(path: PathBuf, digest: &str) -> Option<(PathBuf, File, Metadata)> {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return None;
    }
    let uid = nix::unistd::Uid::effective().as_raw();
    let mut directory = PathBuf::new();
    for part in path.parent()?.components() {
        directory.push(part);
        let meta = fs::symlink_metadata(&directory).ok()?;
        if !trusted_directory(&directory, &meta, uid) {
            return None;
        }
        #[cfg(target_os = "macos")]
        if !acl_permits(&File::open(&directory).ok()?, &directory) {
            return None;
        }
    }
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(&path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file()
        || (meta.uid() != uid && meta.uid() != 0)
        || meta.mode() & 0o6022 != 0
        || meta.mode() & 0o111 == 0
        || meta.len() == 0
        || meta.len() > MAX_HELPER_BYTES as u64
    {
        return None;
    }
    #[cfg(target_os = "macos")]
    if !acl_permits(&file, &path) {
        return None;
    }
    let mut bytes = Vec::new();
    (&file)
        .take(MAX_HELPER_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > MAX_HELPER_BYTES || tauminus_app::ports::sha256_hex(&bytes) != digest {
        return None;
    }
    Some((path, file, meta))
}

fn trusted_directory(path: &Path, meta: &Metadata, uid: u32) -> bool {
    if !meta.is_dir() || (meta.uid() != uid && meta.uid() != 0) {
        return false;
    }
    // A root-owned sticky directory lets only root and the child owner replace
    // the existing child. An AppImage normally mounts below /tmp.
    let root_sticky = meta.uid() == 0 && meta.mode() & 0o1000 != 0;
    // /Applications is writable by Apple's built-in administrators (GID 80).
    let applications = cfg!(target_os = "macos")
        && path == Path::new("/Applications")
        && meta.uid() == 0
        && meta.gid() == 80
        && meta.mode() & 0o002 == 0;
    meta.mode() & 0o022 == 0 || root_sticky || applications
}

#[cfg(target_os = "macos")]
#[expect(
    clippy::disallowed_methods,
    reason = "Darwin ACLs are inspected on the blocking filesystem worker"
)]
fn acl_permits(file: &File, path: &Path) -> bool {
    match crate::local_fs::has_macos_extended_acl(file) {
        Ok(false) => return true,
        Err(_) => return false,
        Ok(true) => {}
    }
    // Standard macOS system and home directories may deny deletion through
    // an ACL in addition to mode bits. Any grant or unreadable ACL fails closed.
    std::process::Command::new("/bin/ls")
        .arg("-ldenq")
        .arg(path)
        .env_clear()
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|out| out.status.success() && deny_only_acl(&out.stdout))
}

#[cfg(any(target_os = "macos", test))]
fn deny_only_acl(output: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(output) else {
        return false;
    };
    let mut entries = text.lines().skip(1).peekable();
    entries.peek().is_some()
        && entries.all(|line| {
            let Some((index, ace)) = line.trim_start().split_once(": ") else {
                return false;
            };
            !index.is_empty()
                && index.bytes().all(|b| b.is_ascii_digit())
                && ace.split_ascii_whitespace().rev().nth(1) == Some("deny")
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    #[tokio::test]
    #[ignore = "requires the executable native release resource and its producer SHA-256"]
    async fn the_native_release_helper_runs_in_place() {
        let path = PathBuf::from(
            std::env::var_os("TAUMINUS_GUARD_HELPER").expect("set the native helper path"),
        );
        let digest = std::env::var("TAUMINUS_GUARD_SHA256").expect("set its expected SHA-256");
        assert_eq!(
            verified_bundled_helper(path.clone(), &digest)
                .await
                .as_deref(),
            path.to_str()
        );
    }

    #[test]
    fn macos_directory_acl_accepts_only_explicit_denials() {
        assert!(deny_only_acl(
            b"drwxrwxr-x+ /Applications\n 0: group:everyone deny delete\n"
        ));
        for acl in [
            "mode path\n",
            "mode path\n0: user:501 allow write\n",
            "mode path\n 0: group:everyone deny delete\n 1: group:42 inherited allow add_file\n",
            "mode path\n unknown\n",
        ] {
            assert!(!deny_only_acl(acl.as_bytes()));
        }
    }

    #[tokio::test]
    async fn only_the_pinned_native_resource_with_the_expected_version_can_run() {
        let root = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(root.path()).unwrap();
        let path = dir.join("tauminus-guard-native");
        let contents = format!(
            "#!/bin/sh\n[ \"$1\" = version ] && echo 'tauminus-guard {HELPER_VERSION} protocol {HELPER_PROTOCOL}'\n"
        );
        fs::write(&path, &contents).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        let digest = tauminus_app::ports::sha256_hex(contents.as_bytes());
        assert_eq!(
            verified_bundled_helper(path.clone(), &digest)
                .await
                .as_deref(),
            path.to_str()
        );
        let alias = dir.join("alias");
        symlink(&path, &alias).unwrap();
        assert!(verified_bundled_helper(alias, &digest).await.is_none());
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert!(
            verified_bundled_helper(path.clone(), &digest)
                .await
                .is_none()
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o702)).unwrap();
        assert!(
            verified_bundled_helper(path.clone(), &digest)
                .await
                .is_none()
        );
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(
            verified_bundled_helper(path.clone(), &digest)
                .await
                .is_none()
        );
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).unwrap();
        let changed = "#!/bin/sh\necho wrong-version\n";
        fs::write(&path, changed).unwrap();
        assert!(
            verified_bundled_helper(path.clone(), &digest)
                .await
                .is_none()
        );
        let new_digest = tauminus_app::ports::sha256_hex(changed.as_bytes());
        assert!(verified_bundled_helper(path, &new_digest).await.is_none());
    }
}
