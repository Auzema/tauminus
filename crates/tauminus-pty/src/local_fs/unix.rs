// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};

use nix::dir::Dir;
use nix::errno::Errno;
use nix::fcntl::{self, AtFlags, OFlag};
use nix::sys::stat::{FileStat, Mode, SFlag, fstat, fstatat, mkdirat};
use nix::unistd::{UnlinkatFlags, unlinkat};
use tauminus_app::ports::{EntryKind, FsError, FsStat, RemoteEntry};
#[cfg(target_os = "linux")]
use xattr::FileExt as _;

use super::{RenameMode, map_io, read_listing, relative_path, stage_changed, utf8_name};

#[derive(Debug)]
pub(super) struct Root {
    original: PathBuf,
    canonical: PathBuf,
    dir: File,
}

pub(super) struct Located {
    parent: File,
    leaf: OsString,
    path: PathBuf,
}

pub(super) type StageIdentity = (nix::libc::dev_t, nix::libc::ino_t);

/// A private same-filesystem folder for a recursive pane copy.
#[derive(Debug)]
pub struct LocalCopyStage {
    target: File,
    name: OsString,
    base: File,
    holder_name: OsString,
    holder: File,
    file: File,
    path: PathBuf,
}

impl LocalCopyStage {
    /// Prepare an unpublished child path under a protected directory.
    pub fn create(parent: &Path, name: &OsStr) -> io::Result<Self> {
        super::check_copy_name(name)?;
        let target = File::open(parent)?;
        Self::create_with(target, &parent.canonicalize()?, name, || Ok(()))
    }

    pub(super) fn in_root(root: &Root, name: &OsStr) -> io::Result<Self> {
        super::check_copy_name(name)?;
        // Publication stays relative to the selected directory, even if its
        // displayed name changes. Only the private staging search needs a path.
        Self::create_with(root.dir.try_clone()?, &root.canonical, name, || Ok(()))
    }

    fn create_with(
        target: File,
        parent: &Path,
        name: &OsStr,
        before_open: impl FnOnce() -> io::Result<()>,
    ) -> io::Result<Self> {
        use std::os::unix::fs::MetadataExt as _;
        let selected = target.metadata()?;
        let device = selected.dev();
        let mut failure = io::Error::new(
            io::ErrorKind::PermissionDenied,
            "No protected staging directory on the destination filesystem",
        );
        let home = std::env::home_dir();
        let temp = std::env::temp_dir().canonicalize().ok();
        for path in parent
            .ancestors()
            .chain(home.as_deref())
            .chain(temp.as_deref())
        {
            let Some(base) = protected_copy_base(path, device)? else {
                continue;
            };
            if path == parent && base.metadata()?.ino() != selected.ino() {
                continue;
            }
            let holder_name = OsString::from(super::copy_stage_name());
            let holder_path = path.join(&holder_name);
            let private = Mode::from_bits_truncate(0o700);
            if let Err(errno) = mkdirat(Some(base.as_raw_fd()), holder_name.as_os_str(), private) {
                let error = io::Error::from(errno);
                if matches!(errno, Errno::ENOSPC | Errno::EDQUOT)
                    || failure.kind() == io::ErrorKind::PermissionDenied
                {
                    failure = error;
                }
                continue;
            }
            let open_dir = |parent: &File, leaf: &OsStr, label: &Path| {
                open_at(
                    Some(parent.as_raw_fd()),
                    leaf,
                    DIR_FLAGS | OFlag::O_RDONLY,
                    Mode::empty(),
                    label,
                )
                .map_err(io::Error::other)
            };
            // mkdir succeeded. Keep its identity even if mode/umask prevents
            // opening it. Never clean up a different directory at that name.
            let stat_holder = || {
                fstatat(
                    Some(base.as_raw_fd()),
                    holder_name.as_os_str(),
                    AtFlags::AT_SYMLINK_NOFOLLOW,
                )
            };
            let identity = stat_holder().map_err(|_| StageSetupResidue::error(&holder_name))?;
            let remove_holder = || -> io::Result<()> {
                let current = stat_holder()?;
                if (identity.st_dev, identity.st_ino) != (current.st_dev, current.st_ino) {
                    return Err(io::Error::other(
                        "The staging directory changed during setup",
                    ));
                }
                unlinkat(
                    Some(base.as_raw_fd()),
                    holder_name.as_os_str(),
                    UnlinkatFlags::RemoveDir,
                )?;
                Ok(())
            };
            let after_cleanup = |primary, cleaned: io::Result<()>| match cleaned {
                Ok(()) => primary,
                Err(_) => StageSetupResidue::error(&holder_name),
            };
            let holder = open_dir(&base, &holder_name, &holder_path)
                .map_err(|error| after_cleanup(error, remove_holder()))?;
            let contents = OsStr::new("contents");
            let work = holder_path.join(contents);
            mkdirat(Some(holder.as_raw_fd()), contents, private)
                .map_err(|error| after_cleanup(io::Error::from(error), remove_holder()))?;
            let file = before_open()
                .and_then(|()| open_dir(&holder, contents, &work))
                .map_err(|error| {
                    let cleaned =
                        unlinkat(Some(holder.as_raw_fd()), contents, UnlinkatFlags::RemoveDir)
                            .map_err(io::Error::from)
                            .and_then(|()| remove_holder());
                    after_cleanup(error, cleaned)
                })?;
            return Ok(Self {
                target,
                name: name.into(),
                base,
                holder_name,
                holder,
                file,
                path: work,
            });
        }
        Err(failure)
    }
    pub fn selection(&self) -> Result<super::TransferDirectory, FsError> {
        let dir = self
            .file
            .try_clone()
            .map_err(|error| map_io(error, &self.path))?;
        let root = Root {
            original: self.path.clone(),
            canonical: self.path.clone(),
            dir,
        };
        Ok(super::TransferDirectory(std::sync::Arc::new(root)))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
    pub fn file(&self) -> &File {
        &self.file
    }
    pub fn publish(&self) -> io::Result<()> {
        self.publish_as(&self.name)
    }

    /// Publishes the staged directory under another name in the held parent.
    pub fn publish_as(&self, name: &OsStr) -> io::Result<()> {
        super::check_copy_name(name)?;
        if !names_directory(&self.holder, OsStr::new("contents"), &self.file)? {
            return Err(io::Error::other(
                "The staged directory changed before publication",
            ));
        }
        rename_exclusive(
            self.holder.as_raw_fd(),
            OsStr::new("contents"),
            self.target.as_raw_fd(),
            name,
        )?;
        self.clean_holder();
        Ok(())
    }
    pub fn discard_empty(&self) -> io::Result<()> {
        self.remove_contents()?;
        self.clean_holder();
        Ok(())
    }

    fn finish_private_export(
        &self,
        result: Result<(), super::PrivateFileError>,
    ) -> Result<(), super::PrivateFileError> {
        // The key can have reached its destination even if the outer directory
        // could not be removed. Tell the owner which temporary name to find.
        if self
            .remove_contents()
            .and_then(|()| self.remove_holder())
            .is_err()
        {
            return Err(super::PrivateFileError::cleanup(
                result.is_ok(),
                &self.holder_name,
            ));
        }
        result
    }

    fn remove_contents(&self) -> io::Result<()> {
        let contents = OsStr::new("contents");
        if !names_directory(&self.holder, contents, &self.file)? {
            return Err(io::Error::other(
                "The staged directory changed before cleanup",
            ));
        }
        unlinkat(
            Some(self.holder.as_raw_fd()),
            contents,
            UnlinkatFlags::RemoveDir,
        )?;
        Ok(())
    }

    fn remove_holder(&self) -> io::Result<()> {
        if !names_directory(&self.base, &self.holder_name, &self.holder)? {
            return Err(io::Error::other(
                "The staging directory changed before cleanup",
            ));
        }
        unlinkat(
            Some(self.base.as_raw_fd()),
            self.holder_name.as_os_str(),
            UnlinkatFlags::RemoveDir,
        )?;
        Ok(())
    }

    fn clean_holder(&self) {
        if let Err(error) = self.remove_holder() {
            tracing::warn!(%error, "could not remove empty directory-copy stage");
        }
    }
}

/// Only keep the app-generated name when the caller must locate an empty or
/// partly initialized directory. Its parent may contain private path details.
#[derive(Debug)]
struct StageSetupResidue(OsString);

impl StageSetupResidue {
    fn error(name: &OsStr) -> io::Error {
        io::Error::other(Self(name.to_owned()))
    }
}

impl std::fmt::Display for StageSetupResidue {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            out,
            "Staging setup failed and {} may remain",
            self.0.to_string_lossy()
        )
    }
}

impl std::error::Error for StageSetupResidue {}

fn names_directory(parent: &File, name: &OsStr, held: &File) -> io::Result<bool> {
    let named = fstatat(Some(parent.as_raw_fd()), name, AtFlags::AT_SYMLINK_NOFOLLOW)?;
    let held = fstat(held.as_raw_fd())?;
    Ok((named.st_dev, named.st_ino) == (held.st_dev, held.st_ino))
}

/// Walk the same handles whose ownership and permissions are checked. Every
/// subsequent mkdir, open, rename and removal is relative to a held directory.
fn protected_copy_base(path: &Path, dev: u64) -> io::Result<Option<File>> {
    use std::os::unix::fs::MetadataExt as _;
    if !path.is_absolute() {
        return Ok(None);
    }
    let uid = nix::unistd::Uid::effective().as_raw();
    let mut directory = File::open("/")?;
    for part in path.components() {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => {
                let Ok(child) = open_at(
                    Some(directory.as_raw_fd()),
                    name,
                    WALK_FLAGS,
                    Mode::empty(),
                    path,
                ) else {
                    return Ok(None);
                };
                directory = child;
            }
            _ => return Ok(None),
        }
        let meta = directory.metadata()?;
        if !meta.is_dir()
            || (meta.uid() != 0 && meta.uid() != uid)
            || (meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0)
        {
            return Ok(None);
        }
        #[cfg(target_os = "macos")]
        if macos_acl::has_macos_extended_acl(&directory)? {
            return Ok(None);
        }
    }
    Ok((directory.metadata()?.dev() == dev).then_some(directory))
}

#[cfg(test)]
#[test]
fn directory_copy_changes_only_its_stage_when_the_destination_appears_before_open() {
    use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
    let root = std::env::temp_dir().join(super::copy_stage_name());
    fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
    let shared = root.join("shared");
    fs::create_dir(&shared).unwrap();
    fs::set_permissions(&shared, fs::Permissions::from_mode(0o777)).unwrap();
    let target = shared.join("copy");
    let stage = LocalCopyStage::create_with(
        File::open(&shared).unwrap(),
        &shared.canonicalize().unwrap(),
        OsStr::new("copy"),
        || fs::DirBuilder::new().mode(0o700).create(&target),
    )
    .unwrap();
    assert!(!stage.path().starts_with(&shared));
    fs::write(stage.path().join("child"), b"complete").unwrap();
    stage
        .file()
        .set_permissions(fs::Permissions::from_mode(0o755))
        .unwrap();
    assert_eq!(
        stage.publish().unwrap_err().kind(),
        io::ErrorKind::AlreadyExists
    );
    assert_eq!(
        fs::metadata(&target).unwrap().permissions().mode() & 0o777,
        0o700
    );
    fs::remove_dir(&target).unwrap();
    stage.publish().unwrap();
    assert_eq!(fs::read(target.join("child")).unwrap(), b"complete");
    fs::remove_dir_all(root).unwrap();
}

#[cfg(test)]
#[test]
fn private_export_setup_reports_residue_only_when_cleanup_failed() {
    let scratch = tempfile::tempdir().unwrap();
    let root = Root::open(scratch.path().to_owned()).unwrap();
    for leave_blocker in [false, true] {
        let failure = root
            .write_private_with_stage(
                OsStr::new("fixture.key"),
                b"disposable fixture",
                |root, name| {
                    LocalCopyStage::create_with(
                        root.dir.try_clone()?,
                        &root.canonical,
                        name,
                        || {
                            if leave_blocker {
                                let holder = fs::read_dir(scratch.path())?.next().unwrap()?.path();
                                fs::write(
                                    holder.join("contents/fixture-blocker"),
                                    b"keep the fixture",
                                )?;
                            }
                            Err(io::Error::other("fixture refuses stage setup"))
                        },
                    )
                },
            )
            .unwrap_err()
            .to_string();
        assert!(!scratch.path().join("fixture.key").exists());
        assert!(!failure.contains(&*scratch.path().to_string_lossy()));
        let holders: Vec<_> = fs::read_dir(scratch.path())
            .unwrap()
            .map(Result::unwrap)
            .collect();
        if leave_blocker {
            assert_eq!(holders.len(), 1);
            assert!(failure.contains("The key was not saved."));
            assert!(failure.contains(holders[0].file_name().to_str().unwrap()));
            assert_eq!(
                fs::read(holders[0].path().join("contents/fixture-blocker")).unwrap(),
                b"keep the fixture"
            );
        } else {
            assert!(holders.is_empty());
            assert!(!failure.contains("may remain"));
        }
    }
}

#[cfg(test)]
#[test]
fn private_export_reports_an_outer_directory_that_cannot_be_removed() {
    let scratch = tempfile::tempdir().unwrap();
    let root = Root::open(scratch.path().to_owned()).unwrap();
    let area = LocalCopyStage::in_root(&root, OsStr::new("fixture.key")).unwrap();
    let outer = area.path().parent().unwrap();
    fs::write(outer.join("cleanup-blocker"), b"fixture").unwrap();
    let result = area.finish_private_export(Ok(())).unwrap_err().to_string();
    assert!(result.contains("The key was saved."));
    assert!(result.contains(area.holder_name.to_str().unwrap()));
    assert!(!result.contains(&*outer.to_string_lossy()));
    assert!(!area.path().exists());
    assert!(outer.join("cleanup-blocker").is_file());
}

#[cfg(test)]
#[test]
fn private_export_preserves_existing_entries_and_uses_the_selected_directory() {
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink};
    let scratch = tempfile::tempdir().unwrap();
    let selected = scratch.path().join("selected");
    fs::create_dir(&selected).unwrap();
    fs::set_permissions(&selected, fs::Permissions::from_mode(0o777)).unwrap();
    let destination = super::PrivateFileDestination::open(&selected.join("fixture.key")).unwrap();
    let moved = scratch.path().join("moved");
    fs::rename(&selected, &moved).unwrap();
    fs::create_dir(&selected).unwrap();
    destination.write(b"disposable private fixture").unwrap();
    assert!(!selected.join("fixture.key").exists());
    let key = moved.join("fixture.key");
    let meta = fs::metadata(&key).unwrap();
    assert_eq!(meta.mode() & 0o777, 0o600);
    assert_eq!(meta.uid(), nix::unistd::Uid::effective().as_raw());
    let link = moved.join("existing-link");
    symlink(&key, &link).unwrap();
    for occupied in [&key, &link] {
        assert!(
            super::PrivateFileDestination::open(occupied)
                .unwrap()
                .write(b"other fixture")
                .is_err()
        );
    }
    assert_eq!(fs::read(&key).unwrap(), b"disposable private fixture");
    assert_eq!(fs::read_link(link).unwrap(), key);
    assert_eq!(fs::read_dir(moved).unwrap().count(), 2);
}

#[cfg(any(test, target_os = "macos"))]
fn macos_acl_errno_means_absent(errno: Errno) -> bool {
    [
        Errno::ENOENT,
        Errno::ENOTSUP,
        Errno::EOPNOTSUPP,
        Errno::ENOSYS,
    ]
    .contains(&errno)
}

#[cfg(test)]
#[test]
fn macos_acl_absence_allows_only_missing_or_unsupported_acls() {
    for errno in [
        Errno::ENOENT,
        Errno::ENOTSUP,
        Errno::EOPNOTSUPP,
        Errno::ENOSYS,
    ] {
        assert!(macos_acl_errno_means_absent(errno), "{errno}");
    }
    for errno in [Errno::EACCES, Errno::EPERM, Errno::EINVAL, Errno::EBADF] {
        assert!(!macos_acl_errno_means_absent(errno), "{errno}");
    }
}

pub(super) fn stage_identity(file: &File, path: &Path) -> Result<StageIdentity, FsError> {
    let stat = fstat(file.as_raw_fd()).map_err(|_| stage_changed(path))?;
    Ok((stat.st_dev, stat.st_ino))
}

#[cfg(target_os = "linux")]
const POSIX_ACL_ACCESS: &str = "system.posix_acl_access";

#[cfg(target_os = "linux")]
fn acl_unavailable(error: &io::Error) -> bool {
    matches!(
        error.raw_os_error().map(Errno::from_raw),
        Some(Errno::ENODATA | Errno::EOPNOTSUPP | Errno::ENOSYS)
    )
}

#[cfg(target_os = "linux")]
fn read_posix_acl(file: &File) -> io::Result<Option<Vec<u8>>> {
    match file.get_xattr(POSIX_ACL_ACCESS) {
        Err(error) if acl_unavailable(&error) => Ok(None),
        result => result,
    }
}

#[cfg(target_os = "linux")]
pub(super) fn strip_posix_acl(file: &File) -> io::Result<()> {
    match file.remove_xattr(POSIX_ACL_ACCESS) {
        Err(error) if acl_unavailable(&error) => Ok(()),
        result => result,
    }?;
    #[cfg(test)]
    super::acl_test_hooks::record(file);
    Ok(())
}

#[cfg(target_os = "linux")]
pub(super) fn verify_no_posix_acl(file: &File) -> io::Result<()> {
    if read_posix_acl(file)?.is_some() {
        return Err(io::Error::other("staged file still has a POSIX access ACL"));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code, reason = "nix has no Darwin extended ACL wrapper")]
mod macos_acl {
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::fd::{AsRawFd, RawFd};
    use std::ptr::{NonNull, null_mut};

    use nix::errno::Errno;
    use nix::libc::c_int;

    use super::macos_acl_errno_means_absent;

    const ACL_TYPE_EXTENDED: u32 = 0x0000_0100;
    const ACL_FIRST_ENTRY: c_int = 0;
    const ACL_NEXT_ENTRY: c_int = -1;
    const ACL_ENTRY_FILE_INHERIT: u32 = 1 << 5;

    unsafe extern "C" {
        fn acl_get_fd_np(fd: RawFd, acl_type: u32) -> *mut c_void;
        fn acl_get_entry(acl: *mut c_void, entry_id: c_int, entry: *mut *mut c_void) -> c_int;
        fn acl_get_flagset_np(object: *mut c_void, flagset: *mut *mut c_void) -> c_int;
        fn acl_get_flag_np(flagset: *mut c_void, flag: u32) -> c_int;
        fn acl_free(object: *mut c_void) -> c_int;
    }

    struct MacosAcl(*mut c_void);

    impl Drop for MacosAcl {
        fn drop(&mut self) {
            // SAFETY: get owns this non-null ACL allocation and Drop runs once.
            unsafe { acl_free(self.0) };
        }
    }

    impl MacosAcl {
        fn get(file: &File) -> Result<Option<Self>, Errno> {
            // SAFETY: file keeps the descriptor live and the ACL type is a Darwin constant.
            let acl = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
            if !acl.is_null() {
                return Ok(Some(Self(acl)));
            }
            let errno = Errno::last();
            if macos_acl_errno_means_absent(errno) {
                Ok(None)
            } else {
                Err(errno)
            }
        }

        fn entry(&mut self, id: c_int) -> Result<Option<NonNull<c_void>>, Errno> {
            let mut entry = null_mut();
            // SAFETY: self owns a live ACL and entry is a writable out parameter.
            if unsafe { acl_get_entry(self.0, id, &raw mut entry) } == 0 {
                return NonNull::new(entry).map(Some).ok_or(Errno::EINVAL);
            }
            // Darwin reports EINVAL at the end of this valid ACL's entry sequence.
            match Errno::last() {
                Errno::EINVAL => Ok(None),
                errno => Err(errno),
            }
        }
    }

    pub(crate) fn has_macos_extended_acl(file: &File) -> Result<bool, Errno> {
        let Some(mut acl) = MacosAcl::get(file)? else {
            return Ok(false);
        };
        Ok(acl.entry(ACL_FIRST_ENTRY)?.is_some())
    }

    pub(super) fn has_file_inheritable_acl(parent: &File) -> Result<bool, Errno> {
        let Some(mut acl) = MacosAcl::get(parent)? else {
            return Ok(false);
        };
        let mut id = ACL_FIRST_ENTRY;
        while let Some(entry) = acl.entry(id)? {
            let mut flagset = null_mut();
            // SAFETY: entry belongs to the live ACL above and flagset is a writable out parameter.
            if unsafe { acl_get_flagset_np(entry.as_ptr(), &raw mut flagset) } != 0 {
                return Err(Errno::last());
            }
            if flagset.is_null() {
                return Err(Errno::EINVAL);
            }
            // SAFETY: flagset borrows storage from the live ACL entry and needs no separate free.
            match unsafe { acl_get_flag_np(flagset, ACL_ENTRY_FILE_INHERIT) } {
                0 => id = ACL_NEXT_ENTRY,
                flag if flag > 0 => return Ok(true),
                _ => return Err(Errno::last()),
            }
        }
        Ok(false)
    }
}

#[cfg(target_os = "macos")]
pub(crate) use macos_acl::has_macos_extended_acl;

#[cfg(target_os = "macos")]
pub(super) fn verify_no_macos_acl(file: &File, path: &Path) -> Result<(), FsError> {
    match macos_acl::has_macos_extended_acl(file) {
        Ok(false) => Ok(()),
        Ok(true) => Err(acl_error(
            path,
            "staged file has an extended access control list",
        )),
        Err(_) => Err(acl_error(
            path,
            "cannot verify staged file access control list",
        )),
    }
}

#[cfg(any(test, target_os = "macos"))]
mod macos_target_security {
    const ATTR_CMN_DEVID: u32 = 0x0000_0002;
    const ATTR_CMN_OBJTYPE: u32 = 0x0000_0008;
    const ATTR_CMN_EXTENDED_SECURITY: u32 = 0x0040_0000;
    const ATTR_CMN_FILEID: u32 = 0x0200_0000;
    const IDENTITY_ATTRS: u32 = ATTR_CMN_DEVID | ATTR_CMN_OBJTYPE | ATTR_CMN_FILEID;
    const VREG: u32 = 1;
    const KAUTH_FILESEC_MAGIC: u32 = 0x012c_c16d;
    const KAUTH_FILESEC_NOACL: u32 = u32::MAX;
    // The native filesec header contains the magic, two 16-byte GUIDs,
    // and the ACL entry count and flags. Each ACE adds a GUID, flags, and rights.
    const ACL_COUNT_OFFSET: usize = 36;
    const FILESEC_HEADER_SIZE: usize = 44;
    const ACE_SIZE: usize = 24;

    fn bytes_at<const N: usize>(buffer: &[u8], offset: usize) -> Option<[u8; N]> {
        buffer.get(offset..)?.first_chunk().copied()
    }

    // Some(false) alone establishes that this is the expected file and it has no ACL.
    fn parse(buffer: &[u8], identity: (i32, u64)) -> Option<bool> {
        const SECURITY_REF_OFFSET: usize = 32;

        // FSOPT_REPORT_FULLSIZE gives the required size even when Darwin copied less.
        let length = usize::try_from(u32::from_ne_bytes(bytes_at(buffer, 0)?)).ok()?;
        let buffer = buffer.get(..length)?;
        let common = u32::from_ne_bytes(bytes_at(buffer, 4)?);
        if common & IDENTITY_ATTRS != IDENTITY_ATTRS {
            return None;
        }
        // After the length and five returned attribute bitmaps, fixed fields
        // follow common attribute bit order. An omitted ACL has no reference.
        let dev = i32::from_ne_bytes(bytes_at(buffer, 24)?);
        let kind = u32::from_ne_bytes(bytes_at(buffer, 28)?);
        let has_security = common & ATTR_CMN_EXTENDED_SECURITY != 0;
        let file_id_offset = SECURITY_REF_OFFSET + if has_security { 8 } else { 0 };
        let file_id = u64::from_ne_bytes(bytes_at(buffer, file_id_offset)?);
        if kind != VREG || (dev, file_id) != identity {
            return None;
        }
        if !has_security {
            return Some(false);
        }

        let length = usize::try_from(u32::from_ne_bytes(bytes_at(
            buffer,
            SECURITY_REF_OFFSET + 4,
        )?))
        .ok()?;
        if length == 0 {
            return Some(false);
        }
        let relative = i32::from_ne_bytes(bytes_at(buffer, SECURITY_REF_OFFSET)?);
        let offset = SECURITY_REF_OFFSET.checked_add(usize::try_from(relative).ok()?)?;
        if offset < file_id_offset + size_of::<u64>() {
            return None;
        }
        let security = buffer.get(offset..)?.get(..length)?;
        if u32::from_ne_bytes(bytes_at(security, 0)?) != KAUTH_FILESEC_MAGIC {
            return None;
        }
        let count = u32::from_ne_bytes(bytes_at(security, ACL_COUNT_OFFSET)?);
        let count = if count == KAUTH_FILESEC_NOACL {
            0
        } else {
            count
        };
        let ace_bytes = usize::try_from(count).ok()?.checked_mul(ACE_SIZE)?;
        (security.len() == FILESEC_HEADER_SIZE.checked_add(ace_bytes)?).then_some(count != 0)
    }

    #[cfg(target_os = "macos")]
    #[allow(unsafe_code, reason = "nix has no wrapper for Darwin getattrlistat")]
    pub(super) fn read(target: &super::Located, identity: super::StageIdentity) -> Option<bool> {
        use std::os::fd::AsRawFd as _;

        use nix::{NixPath as _, libc};

        let mut attributes = libc::attrlist {
            bitmapcount: libc::ATTR_BIT_MAP_COUNT,
            reserved: 0,
            commonattr: libc::ATTR_CMN_RETURNED_ATTRS | IDENTITY_ATTRS | ATTR_CMN_EXTENDED_SECURITY,
            volattr: 0,
            dirattr: 0,
            fileattr: 0,
            forkattr: 0,
        };
        // All no-ACL results fit. Larger responses are rejected as truncated.
        let mut buffer = [0_u8; 128];
        let result = target
            .leaf
            .with_nix_path(|leaf| {
                // SAFETY: the parent descriptor is live, leaf is a C string,
                // and attributes and buffer are writable for the syscall.
                unsafe {
                    libc::getattrlistat(
                        target.parent.as_raw_fd(),
                        leaf.as_ptr(),
                        (&raw mut attributes).cast(),
                        buffer.as_mut_ptr().cast(),
                        buffer.len(),
                        libc::c_ulong::from(libc::FSOPT_NOFOLLOW | libc::FSOPT_REPORT_FULLSIZE),
                    )
                }
            })
            .ok()?;
        if result != 0 {
            return None;
        }
        parse(&buffer, identity)
    }

    #[cfg(test)]
    mod tests {
        use super::parse;

        const IDENTITY: (i32, u64) = (-7, 0x0123_4567_89ab_cdef);

        fn attributes(security: Option<&[u8]>) -> Vec<u8> {
            // Length, attribute_set_t, dev_t, fsobj_type_t, optional
            // attrreference_t, file ID, then the referenced security data.
            let mut result = vec![0; 24];
            let mut common = 0x8200_000a_u32;
            result.extend_from_slice(&IDENTITY.0.to_ne_bytes());
            result.extend_from_slice(&1_u32.to_ne_bytes());
            if let Some(security) = security {
                common |= 0x0040_0000;
                result.extend_from_slice(&16_i32.to_ne_bytes());
                result.extend_from_slice(&u32::try_from(security.len()).unwrap().to_ne_bytes());
            }
            result.extend_from_slice(&IDENTITY.1.to_ne_bytes());
            result.extend_from_slice(security.unwrap_or_default());
            let len = u32::try_from(result.len()).unwrap();
            result[..4].copy_from_slice(&len.to_ne_bytes());
            result[4..8].copy_from_slice(&common.to_ne_bytes());
            result
        }

        fn filesec(entry_count: u32, with_entry: bool) -> Vec<u8> {
            let mut security = vec![0; if with_entry { 68 } else { 44 }];
            security[..4].copy_from_slice(&0x012c_c16d_u32.to_ne_bytes());
            security[36..40].copy_from_slice(&entry_count.to_ne_bytes());
            security
        }

        #[test]
        fn accepts_absent_and_empty_acls() {
            assert_eq!(parse(&attributes(None), IDENTITY), Some(false));
            assert_eq!(parse(&attributes(Some(&[])), IDENTITY), Some(false));
            for count in [0, u32::MAX] {
                let buffer = attributes(Some(&filesec(count, false)));
                assert_eq!(parse(&buffer, IDENTITY), Some(false));
            }
        }

        #[test]
        fn detects_an_extended_acl() {
            let buffer = attributes(Some(&filesec(1, true)));
            assert_eq!(parse(&buffer, IDENTITY), Some(true));
        }

        #[test]
        fn rejects_malformed_and_truncated_acls() {
            let empty = filesec(0, false);
            let mut bad_magic = empty.clone();
            bad_magic[..4].fill(0);
            for security in [&empty[..43], &bad_magic[..], &filesec(1, false)[..]] {
                assert_eq!(parse(&attributes(Some(security)), IDENTITY), None);
            }
            let mut buffer = attributes(Some(&empty));
            assert_eq!(parse(&buffer[..buffer.len() - 1], IDENTITY), None);
            buffer[32..36].copy_from_slice(&(-4_i32).to_ne_bytes());
            assert_eq!(parse(&buffer, IDENTITY), None);
            buffer[32..36].copy_from_slice(&8_i32.to_ne_bytes());
            assert_eq!(parse(&buffer, IDENTITY), None);
        }

        #[test]
        fn rejects_missing_identity_fields_and_mismatched_files() {
            let mut buffer = attributes(None);
            assert_eq!(parse(&buffer, (0, IDENTITY.1)), None);
            assert_eq!(parse(&buffer, (IDENTITY.0, 0)), None);
            for bit in [0x0000_0002, 0x0000_0008, 0x0200_0000] {
                buffer[4..8].copy_from_slice(&(0x8200_000a_u32 & !bit).to_ne_bytes());
                assert_eq!(parse(&buffer, IDENTITY), None);
            }
            buffer[4..8].copy_from_slice(&0x8200_000a_u32.to_ne_bytes());
            buffer[28..32].copy_from_slice(&2_u32.to_ne_bytes());
            assert_eq!(parse(&buffer, IDENTITY), None);
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn acl_error(path: &Path, reason: &str) -> FsError {
    FsError::CannotReplace {
        path: path.display().to_string(),
        reason: reason.into(),
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) struct PublishAcl {
    #[cfg(target_os = "linux")]
    target: File,
    identity: StageIdentity,
    stat: FsStat,
    #[cfg(target_os = "linux")]
    bytes: Option<Vec<u8>>,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl PublishAcl {
    #[cfg(target_os = "linux")]
    pub(super) fn apply_to(
        &self,
        stage: &File,
        stage_path: &Path,
        target: &Located,
    ) -> Result<(), FsError> {
        use std::os::unix::fs::PermissionsExt as _;

        let cannot_preserve =
            || acl_error(target.path(), "cannot preserve target access control list");
        if let Some(bytes) = &self.bytes {
            // Linux updates the ACL and derived mode in the same operation.
            stage
                .set_xattr(POSIX_ACL_ACCESS, bytes)
                .map_err(|_| cannot_preserve())?;
            #[cfg(test)]
            {
                super::acl_test_hooks::record(stage);
                super::acl_test_hooks::run(|hooks| hooks.after_apply_acl.take());
            }
        } else {
            super::apply_mode(stage, self.stat.entry.mode, stage_path)?;
        }
        let mode = stage
            .metadata()
            .map_err(|_| cannot_preserve())?
            .permissions()
            .mode()
            & 0o777;
        if Some(mode) != self.stat.entry.mode.map(|mode| mode & 0o777)
            || read_posix_acl(stage).map_err(|_| cannot_preserve())? != self.bytes
        {
            return Err(cannot_preserve());
        }
        Ok(())
    }

    pub(super) fn verify(&self, target: &Located) -> Result<(), FsError> {
        let cannot_verify = || acl_error(target.path(), "cannot verify target access control list");
        #[cfg(target_os = "linux")]
        if read_posix_acl(&self.target).map_err(|_| cannot_verify())? != self.bytes {
            return Err(cannot_verify());
        }
        #[cfg(target_os = "macos")]
        if macos_target_security::read(target, self.identity) != Some(false) {
            return Err(cannot_verify());
        }
        let (current, identity) = target.lstat_with_identity().map_err(|_| cannot_verify())?;
        if identity != self.identity
            || current.entry.kind != EntryKind::File
            || current.entry.mode != self.stat.entry.mode
            || current.entry.uid != self.stat.entry.uid
            || current.entry.gid != self.stat.entry.gid
            || current.hard_links != self.stat.hard_links
        {
            return Err(cannot_verify());
        }
        Ok(())
    }
}

const DIR_FLAGS: OFlag = OFlag::O_DIRECTORY.union(OFlag::O_NOFOLLOW);
#[cfg(target_os = "linux")]
const WALK_FLAGS: OFlag = DIR_FLAGS.union(OFlag::O_PATH);
#[cfg(not(target_os = "linux"))]
const WALK_FLAGS: OFlag = DIR_FLAGS.union(OFlag::O_RDONLY);

impl Root {
    pub(super) fn write_new_private_file(
        &self,
        name: &OsStr,
        bytes: &[u8],
    ) -> Result<(), super::PrivateFileError> {
        self.write_private_with_stage(name, bytes, LocalCopyStage::in_root)
    }

    fn write_private_with_stage(
        &self,
        name: &OsStr,
        bytes: &[u8],
        prepare: impl FnOnce(&Self, &OsStr) -> io::Result<LocalCopyStage>,
    ) -> Result<(), super::PrivateFileError> {
        use std::io::Write as _;
        use std::os::unix::fs::MetadataExt as _;

        let target = self.locate(&self.canonical.join(name))?;
        let area =
            prepare(self, name).map_err(|error| match error.downcast::<StageSetupResidue>() {
                Ok(residue) => super::PrivateFileError::cleanup(false, &residue.0),
                Err(primary) => map_io(primary, target.path()).into(),
            })?;
        let save = || {
            let stage = Located {
                parent: area.file.try_clone().map_err(|e| map_io(e, area.path()))?,
                leaf: OsString::from("key"),
                path: area.path().join("key"),
            };
            #[cfg(target_os = "macos")]
            stage.ensure_private_staging_parent()?;
            let mut file = stage.create(true)?;
            let result = (|| {
                super::make_stage_private(&file, stage.path())?;
                let meta = file.metadata().map_err(|e| map_io(e, stage.path()))?;
                if meta.uid() != nix::unistd::Uid::effective().as_raw()
                    || meta.mode() & 0o777 != 0o600
                {
                    return Err(FsError::PermissionDenied(
                        "The filesystem did not grant owner-only access.".into(),
                    ));
                }
                file.write_all(bytes)
                    .and_then(|()| file.sync_all())
                    .map_err(|e| map_io(e, stage.path()))?;
                // Only the owner can change names in the private source directory.
                stage.rename(&target, RenameMode::NoReplace)
            })();
            result.map_err(|primary| match stage.remove() {
                Ok(()) => primary.into(),
                Err(_) => super::PrivateFileError::cleanup(false, &area.holder_name),
            })
        };
        area.finish_private_export(save())
    }

    pub(super) fn open(original: PathBuf) -> Result<Self, FsError> {
        let canonical = fs::canonicalize(&original).map_err(|error| map_io(error, &original))?;
        let mut dir = open_at(None, Path::new("/"), WALK_FLAGS, Mode::empty(), &canonical)?;
        // Pin the root without following a link substituted after canonicalize.
        for part in canonical.components() {
            if let Component::Normal(name) = part {
                dir = open_at(
                    Some(dir.as_raw_fd()),
                    name,
                    WALK_FLAGS,
                    Mode::empty(),
                    &canonical,
                )?;
            }
        }
        Ok(Self {
            original,
            canonical,
            dir,
        })
    }

    pub(super) fn descend(&self, relative: &Path) -> Result<Self, FsError> {
        let canonical = self.canonical.join(relative);
        let mut directory = self
            .dir
            .try_clone()
            .map_err(|error| map_io(error, &canonical))?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(FsError::EscapesRoot);
            };
            directory = open_at(
                Some(directory.as_raw_fd()),
                name,
                WALK_FLAGS,
                Mode::empty(),
                &canonical,
            )?;
        }
        Ok(Self {
            original: self.original.join(relative),
            canonical,
            dir: directory,
        })
    }

    pub(super) fn selected_path(&self) -> &Path {
        &self.canonical
    }

    pub(super) fn transfer_io_path(&self) -> Result<PathBuf, FsError> {
        use std::os::unix::fs::MetadataExt as _;
        let metadata = self
            .dir
            .metadata()
            .map_err(|error| map_io(error, &self.canonical))?;
        #[cfg(target_os = "linux")]
        let path = PathBuf::from(format!("/proc/self/fd/{}", self.dir.as_raw_fd()));
        #[cfg(target_os = "macos")]
        let path = PathBuf::from(format!("/.vol/{}/{}", metadata.dev(), metadata.ino()));
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        let path = PathBuf::from(format!("/dev/fd/{}", self.dir.as_raw_fd()));
        // Verify that pathname operations on children address the held directory.
        let named = fs::metadata(path.join(".")).map_err(|error| map_io(error, &self.canonical))?;
        if (named.dev(), named.ino()) != (metadata.dev(), metadata.ino()) {
            return Err(FsError::EscapesRoot);
        }
        Ok(path)
    }

    pub(super) fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        let relative = relative_path(path, &self.original, &self.canonical)?;
        let mut pending = components(relative);
        let mut dirs = vec![self.dir.try_clone().map_err(|error| map_io(error, path))?];
        let mut resolved = self.canonical.clone();
        let mut links = 0;
        while let Some(part) = pending.pop_front() {
            if part == ".." {
                if dirs.len() == 1 {
                    return Err(FsError::EscapesRoot);
                }
                dirs.pop();
                resolved.pop();
                continue;
            }
            let fd = dirs.last().ok_or(FsError::EscapesRoot)?.as_raw_fd();
            let stat = fstatat(Some(fd), part.as_os_str(), AtFlags::AT_SYMLINK_NOFOLLOW)
                .map_err(|error| map_errno(error, path))?;
            if file_kind(&stat) == EntryKind::Link {
                links += 1;
                if links > 40 {
                    return Err(FsError::Io(format!(
                        "{}: too many symbolic links",
                        path.display()
                    )));
                }
                let link = fcntl::readlinkat(Some(fd), part.as_os_str())
                    .map_err(|error| map_errno(error, path))?;
                let link = Path::new(&link);
                let target = if link.is_absolute() {
                    dirs.truncate(1);
                    resolved.clone_from(&self.canonical);
                    link.strip_prefix(&self.canonical)
                        .or_else(|_| link.strip_prefix(&self.original))
                        .map_err(|_| FsError::EscapesRoot)?
                } else {
                    link
                };
                let mut target_parts = components(target);
                target_parts.append(&mut pending);
                pending = target_parts;
            } else {
                if !pending.is_empty() {
                    dirs.push(open_at(Some(fd), &part, WALK_FLAGS, Mode::empty(), path)?);
                }
                resolved.push(part);
            }
        }
        Ok(resolved)
    }

    pub(super) fn locate(&self, path: &Path) -> Result<Located, FsError> {
        let relative = relative_path(path, &self.original, &self.canonical)?;
        let mut parent = self.dir.try_clone().map_err(|error| map_io(error, path))?;
        let mut parts = relative.components().peekable();
        let mut leaf = OsString::from(".");
        while let Some(Component::Normal(name)) = parts.next() {
            if parts.peek().is_none() {
                name.clone_into(&mut leaf);
                break;
            }
            parent = open_at(
                Some(parent.as_raw_fd()),
                name,
                WALK_FLAGS,
                Mode::empty(),
                path,
            )?;
        }
        Ok(Located {
            parent,
            leaf,
            path: self.canonical.join(relative),
        })
    }
}

fn components(path: &Path) -> VecDeque<OsString> {
    path.components()
        .filter_map(|part| match part {
            Component::Normal(name) => Some(name.to_owned()),
            Component::ParentDir => Some(OsString::from("..")),
            _ => None,
        })
        .collect()
}

impl Located {
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn lstat(&self) -> Result<FsStat, FsError> {
        let name = self.path.file_name().unwrap_or(self.path.as_os_str());
        stat_at(self.parent.as_raw_fd(), &self.leaf, name, &self.path)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) fn lstat_with_identity(&self) -> Result<(FsStat, StageIdentity), FsError> {
        let metadata = fstatat(
            Some(self.parent.as_raw_fd()),
            self.leaf.as_os_str(),
            AtFlags::AT_SYMLINK_NOFOLLOW,
        )
        .map_err(|error| map_errno(error, &self.path))?;
        let stat = stat_from_metadata(&metadata, &self.leaf, &self.path)?;
        Ok((stat, (metadata.st_dev, metadata.st_ino)))
    }

    #[cfg(target_os = "linux")]
    fn open_publish_target(&self, identity: StageIdentity) -> Result<File, FsError> {
        let cannot_verify = || acl_error(self.path(), "cannot verify target access control list");
        let file = self
            .open(OFlag::O_RDONLY | OFlag::O_NONBLOCK, Mode::empty())
            .map_err(|_| cannot_verify())?;
        let metadata = fstat(file.as_raw_fd()).map_err(|_| cannot_verify())?;
        if file_kind(&metadata) != EntryKind::File || (metadata.st_dev, metadata.st_ino) != identity
        {
            return Err(cannot_verify());
        }
        Ok(file)
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pub(super) fn capture_publish_acl(
        &self,
        stat: FsStat,
        identity: StageIdentity,
    ) -> Result<PublishAcl, FsError> {
        #[cfg(target_os = "linux")]
        let target = self.open_publish_target(identity)?;
        #[cfg(target_os = "linux")]
        let bytes = read_posix_acl(&target)
            .map_err(|_| acl_error(self.path(), "cannot verify target access control list"))?;
        #[cfg(target_os = "macos")]
        if macos_target_security::read(self, identity) != Some(false) {
            return Err(acl_error(
                self.path(),
                "cannot preserve target access control list",
            ));
        }
        Ok(PublishAcl {
            #[cfg(target_os = "linux")]
            target,
            identity,
            stat,
            #[cfg(target_os = "linux")]
            bytes,
        })
    }

    #[cfg(target_os = "macos")]
    pub(super) fn ensure_private_staging_parent(&self) -> Result<(), FsError> {
        match macos_acl::has_file_inheritable_acl(&self.parent) {
            Ok(false) => Ok(()),
            Ok(true) => Err(acl_error(
                self.path(),
                "parent directory has an inheritable access control list that can expose staged files",
            )),
            Err(_) => Err(acl_error(
                self.path(),
                "cannot verify parent directory access control list",
            )),
        }
    }

    pub(super) fn list(&self) -> Result<Vec<RemoteEntry>, FsError> {
        let mut dir = Dir::openat(
            Some(self.parent.as_raw_fd()),
            self.leaf.as_os_str(),
            DIR_FLAGS | OFlag::O_RDONLY | OFlag::O_CLOEXEC,
            Mode::empty(),
        )
        .map_err(|error| map_errno(error, &self.path))?;
        let fd = dir.as_raw_fd();
        let items = dir.iter().map(|entry| {
            let entry = entry.map_err(|error| map_errno(error, &self.path))?;
            Ok(OsStr::from_bytes(entry.file_name().to_bytes()).to_owned())
        });
        read_listing(items, |name| stat_at(fd, name, name, &self.path.join(name)))
    }

    pub(super) fn open_regular(&self, write: bool) -> Result<File, FsError> {
        let bad_type = || FsError::NotAFile(self.path.display().to_string());
        if self.lstat()?.entry.kind != EntryKind::File {
            return Err(bad_type());
        }
        let access = if write {
            OFlag::O_WRONLY
        } else {
            OFlag::O_RDONLY
        };
        let file = self.open(access | OFlag::O_NONBLOCK, Mode::empty())?;
        let stat = file.metadata().map_err(|error| map_io(error, &self.path))?;
        if !stat.is_file() {
            return Err(bad_type());
        }
        Ok(file)
    }

    fn open(&self, flags: OFlag, mode: Mode) -> Result<File, FsError> {
        open_at(
            Some(self.parent.as_raw_fd()),
            &self.leaf,
            flags | OFlag::O_NOFOLLOW,
            mode,
            &self.path,
        )
    }

    pub(super) fn create(&self, staged: bool) -> Result<File, FsError> {
        let (access, mode) = if staged {
            (OFlag::O_RDWR, Mode::S_IRUSR | Mode::S_IWUSR)
        } else {
            (OFlag::O_WRONLY, Mode::from_bits_truncate(0o666))
        };
        self.open(access | OFlag::O_CREAT | OFlag::O_EXCL, mode)
    }

    pub(super) fn verify_stage(
        &self,
        file: &File,
        identity: StageIdentity,
    ) -> Result<FsStat, FsError> {
        let fd = self.parent.as_raw_fd();
        let held = stage_identity(file, &self.path)?;
        let named = fstatat(
            Some(fd),
            self.leaf.as_os_str(),
            AtFlags::AT_SYMLINK_NOFOLLOW,
        )
        .map_err(|_| stage_changed(&self.path))?;
        if held != identity || (named.st_dev, named.st_ino) != identity {
            return Err(stage_changed(&self.path));
        }
        stat_from_metadata(&named, &self.leaf, &self.path)
    }

    pub(super) fn discard_stage(
        &self,
        file: &File,
        identity: StageIdentity,
    ) -> Result<(), FsError> {
        self.verify_stage(file, identity)?;
        self.remove()
    }

    fn remove(&self) -> Result<(), FsError> {
        self.remove_git_entry(EntryKind::File)
    }

    pub(super) fn remove_git_entry(&self, kind: EntryKind) -> Result<(), FsError> {
        unlinkat(
            Some(self.parent.as_raw_fd()),
            self.leaf.as_os_str(),
            if kind == EntryKind::Dir {
                UnlinkatFlags::RemoveDir
            } else {
                UnlinkatFlags::NoRemoveDir
            },
        )
        .map_err(|error| map_errno(error, &self.path))
    }

    pub(super) fn mkdir(&self) -> Result<(), FsError> {
        self.mkdir_mode(0o777)
    }

    pub(super) fn mkdir_mode(&self, mode: u32) -> Result<(), FsError> {
        #[cfg(not(target_os = "linux"))]
        let mode = mode
            .try_into()
            .map_err(|_| FsError::Io("invalid directory mode".into()))?;
        mkdirat(
            Some(self.parent.as_raw_fd()),
            self.leaf.as_os_str(),
            Mode::from_bits_truncate(mode),
        )
        .map_err(|error| map_errno(error, &self.path))
    }

    pub(super) fn rename(&self, to: &Self, mode: RenameMode) -> Result<(), FsError> {
        let from_fd = self.parent.as_raw_fd();
        let to_fd = to.parent.as_raw_fd();
        if !matches!(mode, RenameMode::NoReplace) {
            return fcntl::renameat(
                Some(from_fd),
                self.leaf.as_os_str(),
                Some(to_fd),
                to.leaf.as_os_str(),
            )
            .map_err(|error| map_errno(error, &to.path));
        }
        rename_exclusive(from_fd, &self.leaf, to_fd, &to.leaf).map_err(|error| {
            let unsupported = matches!(error, Errno::ENOSYS | Errno::EOPNOTSUPP);
            #[cfg(target_os = "macos")]
            let unsupported = unsupported || error == Errno::ENOTSUP;
            if unsupported {
                FsError::CannotReplace {
                    path: to.path.display().to_string(),
                    reason: "filesystem does not support atomic no-replace rename".into(),
                }
            } else {
                map_errno(error, &to.path)
            }
        })
    }
}

fn open_at(
    parent: Option<RawFd>,
    leaf: impl AsRef<OsStr>,
    flags: OFlag,
    mode: Mode,
    label: &Path,
) -> Result<File, FsError> {
    let fd = fcntl::openat(parent, leaf.as_ref(), flags | OFlag::O_CLOEXEC, mode)
        .map_err(|error| map_errno(error, label))?;
    #[allow(unsafe_code, reason = "nix 0.28 returns a raw descriptor from openat")]
    // SAFETY: openat returned a new descriptor owned by this call.
    let file = unsafe { File::from_raw_fd(fd) };
    Ok(file)
}

fn map_errno(error: Errno, path: &Path) -> FsError {
    if error == Errno::ELOOP {
        return FsError::EscapesRoot;
    }
    map_io(io::Error::from_raw_os_error(error as i32), path)
}

fn stat_at(parent: RawFd, leaf: &OsStr, name: &OsStr, path: &Path) -> Result<FsStat, FsError> {
    let metadata = fstatat(Some(parent), leaf, AtFlags::AT_SYMLINK_NOFOLLOW)
        .map_err(|error| map_errno(error, path))?;
    stat_from_metadata(&metadata, name, path)
}

fn stat_from_metadata(metadata: &FileStat, name: &OsStr, path: &Path) -> Result<FsStat, FsError> {
    let size = unsigned(metadata.st_size);
    Ok(FsStat {
        entry: RemoteEntry {
            name: utf8_name(name, path)?.to_owned(),
            kind: file_kind(metadata),
            size: size.unwrap_or(0),
            modified: unsigned(metadata.st_mtime),
            mode: Some(mode_bits(metadata.st_mode & 0o7777)),
            uid: Some(metadata.st_uid),
            gid: Some(metadata.st_gid),
            owner: None,
            group: None,
        },
        known_size: size,
        hard_links: unsigned(metadata.st_nlink),
    })
}

fn mode_bits(mode: impl Into<u32>) -> u32 {
    mode.into()
}

fn unsigned(value: impl TryInto<u64>) -> Option<u64> {
    value.try_into().ok()
}

fn file_kind(stat: &FileStat) -> EntryKind {
    match SFlag::from_bits_truncate(stat.st_mode) & SFlag::S_IFMT {
        SFlag::S_IFLNK => EntryKind::Link,
        SFlag::S_IFREG => EntryKind::File,
        SFlag::S_IFDIR => EntryKind::Dir,
        _ => EntryKind::Other,
    }
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn rename_exclusive(from_fd: RawFd, from: &OsStr, to_fd: RawFd, to: &OsStr) -> nix::Result<()> {
    fcntl::renameat2(
        Some(from_fd),
        from,
        Some(to_fd),
        to,
        fcntl::RenameFlags::RENAME_NOREPLACE,
    )
}

#[cfg(any(target_os = "macos", all(target_os = "linux", not(target_env = "gnu"))))]
#[allow(
    unsafe_code,
    reason = "nix has no exclusive rename wrapper on these targets"
)]
fn rename_exclusive(from_fd: RawFd, from: &OsStr, to_fd: RawFd, to: &OsStr) -> nix::Result<()> {
    use nix::{NixPath as _, libc};

    from.with_nix_path(|from| {
        to.with_nix_path(|to| {
            #[cfg(target_os = "macos")]
            // SAFETY: the directory descriptors are live and NixPath supplies valid C strings.
            let result = unsafe {
                libc::renameatx_np(
                    from_fd,
                    from.as_ptr(),
                    to_fd,
                    to.as_ptr(),
                    libc::RENAME_EXCL,
                )
            };
            #[cfg(target_os = "linux")]
            // SAFETY: the directory descriptors are live and NixPath supplies valid C strings.
            let result = unsafe {
                libc::syscall(
                    libc::SYS_renameat2,
                    from_fd,
                    from.as_ptr(),
                    to_fd,
                    to.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            };
            Errno::result(result).map(drop)
        })
    })??
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn rename_exclusive(_: RawFd, _: &OsStr, _: RawFd, _: &OsStr) -> nix::Result<()> {
    Err(Errno::ENOSYS)
}

pub(super) fn local_umask() -> Option<u32> {
    #[cfg(target_os = "linux")]
    {
        let status = fs::read_to_string("/proc/self/status").ok()?;
        status
            .lines()
            .find_map(|line| u32::from_str_radix(line.strip_prefix("Umask:")?.trim(), 8).ok())
    }
    #[cfg(not(target_os = "linux"))]
    None
}
