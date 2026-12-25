// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, Metadata, OpenOptions};
use std::io;
use std::os::windows::ffi::{OsStrExt as _, OsStringExt as _};
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, RawHandle};
use std::path::{Component, Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

use tauminus_app::ports::{EntryKind, FsError, FsStat, PublishTarget, RemoteEntry};

use super::{RenameMode, map_io, meta_to_stat, read_listing, relative_path};
use crate::share_links::{self, Place};

const FILE_ATTRIBUTE_READONLY: u32 = 1;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_TRAVERSE: u32 = 0x20;
const FILE_SHARE_READ: u32 = 1;
const FILE_SHARE_READ_WRITE: u32 = 3;
const FILE_SHARE_ALL: u32 = 7;
const FILE_LIST_DIRECTORY: u32 = 1;
const FILE_DIRECTORY_FILE: u32 = 1;
const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_OPEN: u32 = 1;
const FILE_CREATE: u32 = 2;
const DELETE: u32 = 0x0001_0000;
const READ_CONTROL: u32 = 0x0002_0000;
const WRITE_DAC: u32 = 0x0004_0000;
const SYNCHRONIZE: u32 = 0x0010_0000;
const GENERIC_READ: u32 = 0x8000_0000;
const GENERIC_WRITE: u32 = 0x4000_0000;
const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const OBJ_DONT_REPARSE: u32 = 0x1000;
const FILE_RENAME_INFORMATION: u32 = 10;
const FILE_RENAME_INFORMATION_EX: u32 = 65;
const FILE_RENAME_REPLACE_IF_EXISTS: u32 = 0x0000_0001;
const FILE_RENAME_POSIX_SEMANTICS: u32 = 0x0000_0002;
const STATUS_INVALID_INFO_CLASS: i32 = i32::from_ne_bytes(0xC000_0003_u32.to_ne_bytes());
const STATUS_INVALID_PARAMETER: i32 = i32::from_ne_bytes(0xC000_000D_u32.to_ne_bytes());
const STATUS_NOT_SUPPORTED: i32 = i32::from_ne_bytes(0xC000_00BB_u32.to_ne_bytes());
const FILE_STANDARD_INFO_CLASS: u32 = 1;
const FILE_DISPOSITION_INFORMATION: u32 = 13;
const FILE_FULL_DIR_INFO: u32 = 14;
const FILE_FULL_DIR_RESTART_INFO: u32 = 15;
const ERROR_NO_MORE_FILES: i32 = 18;
const ERROR_INSUFFICIENT_BUFFER: i32 = 122;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_USER_CLASS: u32 = 1;
const SE_FILE_OBJECT: u32 = 1;
const OWNER_SECURITY_INFORMATION: u32 = 1;
const GROUP_SECURITY_INFORMATION: u32 = 2;
const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
const UNPROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x2000_0000;
const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
const SE_DACL_PROTECTED: u16 = 0x1000;
const SDDL_REVISION_1: u32 = 1;
const FSCTL_GET_REPARSE_POINT: u32 = 0x0009_00A8;
const MAXIMUM_REPARSE_DATA_BUFFER_SIZE: usize = 16 * 1024;
static GIT_INDEX_STAGE_SEQUENCE: AtomicU64 = AtomicU64::new(0);

#[repr(C)]
struct UnicodeString {
    length: u16,
    maximum_length: u16,
    buffer: *const u16,
}

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root_directory: RawHandle,
    name: *const UnicodeString,
    attributes: u32,
    security_descriptor: *mut std::ffi::c_void,
    security_quality_of_service: *mut std::ffi::c_void,
}

#[repr(C)]
#[derive(Default)]
struct IoStatus {
    status: usize,
    information: usize,
}

#[repr(C)]
struct FileRenameInfo {
    // BOOLEAN ReplaceIfExists for the old class, ULONG Flags for the Ex class.
    flags: u32,
    root_directory: RawHandle,
    name_length: u32,
    file_name: [u16; 1],
}

#[repr(C)]
#[derive(Default)]
struct ByHandleFileInformation {
    attributes: u32,
    creation_time: [u32; 2],
    last_access_time: [u32; 2],
    last_write_time: [u32; 2],
    volume_serial: u32,
    file_size_high: u32,
    file_size_low: u32,
    number_of_links: u32,
    file_index_high: u32,
    file_index_low: u32,
}

impl ByHandleFileInformation {
    fn identity(&self) -> (u32, u32, u32) {
        (
            self.volume_serial,
            self.file_index_high,
            self.file_index_low,
        )
    }
}

#[repr(C)]
#[derive(Default)]
struct FileStandardInfo {
    allocation_size: i64,
    end_of_file: i64,
    number_of_links: u32,
    delete_pending: u8,
    directory: u8,
}

#[repr(C)]
struct Acl {
    revision: u8,
    reserved: u8,
    size: u16,
    ace_count: u16,
    reserved2: u16,
}

#[allow(
    unsafe_code,
    reason = "these Win32 APIs inspect an already-open handle or free Win32 buffers"
)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetFinalPathNameByHandleW(handle: RawHandle, path: *mut u16, len: u32, flags: u32) -> u32;
    fn GetFileInformationByHandle(handle: RawHandle, info: *mut ByHandleFileInformation) -> i32;
    fn GetFileInformationByHandleEx(handle: RawHandle, class: u32, info: *mut u8, len: u32) -> i32;
    fn GetCurrentProcess() -> RawHandle;
    fn CloseHandle(handle: RawHandle) -> i32;
    fn LocalFree(mem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
    fn DeviceIoControl(
        device: RawHandle,
        code: u32,
        input: *const std::ffi::c_void,
        input_len: u32,
        output: *mut std::ffi::c_void,
        output_len: u32,
        returned: *mut u32,
        overlapped: *mut std::ffi::c_void,
    ) -> i32;
}

#[allow(
    unsafe_code,
    reason = "Win32 security APIs create restrictive staged DACLs and preserve target ACLs"
)]
#[link(name = "advapi32")]
unsafe extern "system" {
    fn OpenProcessToken(process: RawHandle, access: u32, token: *mut RawHandle) -> i32;
    fn GetTokenInformation(
        token: RawHandle,
        class: u32,
        info: *mut u8,
        len: u32,
        ret_len: *mut u32,
    ) -> i32;
    fn ConvertSidToStringSidW(sid: *const std::ffi::c_void, string_sid: *mut *mut u16) -> i32;
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        sddl: *const u16,
        revision: u32,
        sd: *mut *mut std::ffi::c_void,
        sd_size: *mut u32,
    ) -> i32;
    fn EqualSid(left: *const std::ffi::c_void, right: *const std::ffi::c_void) -> i32;
    fn GetSecurityInfo(
        handle: RawHandle,
        object_type: u32,
        info: u32,
        owner: *mut *mut std::ffi::c_void,
        group: *mut *mut std::ffi::c_void,
        dacl: *mut *mut std::ffi::c_void,
        sacl: *mut *mut std::ffi::c_void,
        sd: *mut *mut std::ffi::c_void,
    ) -> u32;
    fn GetSecurityDescriptorControl(
        sd: *const std::ffi::c_void,
        control: *mut u16,
        revision: *mut u32,
    ) -> i32;
    fn SetSecurityInfo(
        handle: RawHandle,
        object_type: u32,
        info: u32,
        owner: *mut std::ffi::c_void,
        group: *mut std::ffi::c_void,
        dacl: *mut std::ffi::c_void,
        sacl: *mut std::ffi::c_void,
    ) -> u32;
}

#[allow(
    unsafe_code,
    reason = "NT APIs expose directory-relative opens and mutations"
)]
#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(
        file: *mut RawHandle,
        access: u32,
        attributes: *const ObjectAttributes,
        status: *mut IoStatus,
        allocation: *const i64,
        file_attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea: *const u8,
        ea_len: u32,
    ) -> i32;
    fn NtSetInformationFile(
        file: RawHandle,
        status: *mut IoStatus,
        buffer: *const u8,
        len: u32,
        class: u32,
    ) -> i32;
    fn RtlNtStatusToDosError(status: i32) -> i32;
}

#[derive(Debug)]
pub(super) struct Root {
    original: PathBuf,
    canonical: PathBuf,
    directory: File,
    // Deny delete sharing on the root's ancestors so the selected directory
    // retains its location for final-path checks.
    ancestry: Vec<File>,
}

pub(super) struct Located<'a> {
    root: &'a Root,
    path: PathBuf,
    parent: File,
    leaf: Option<OsString>,
    _parents: Vec<File>,
}

struct GitIndexStage {
    path: PathBuf,
    file: File,
    published: bool,
}

impl Drop for GitIndexStage {
    fn drop(&mut self) {
        if !self.published {
            let _ = discard_stage(&self.file, &self.path);
        }
    }
}

/// A created directory whose handle pins its identity while children are copied.
#[derive(Debug)]
pub struct LocalCopyStage {
    root: std::sync::Arc<Root>,
    target: PathBuf,
    path: PathBuf,
    holder: File,
    file: File,
}

impl LocalCopyStage {
    pub fn create(parent: &Path, name: &OsStr) -> io::Result<Self> {
        super::check_copy_name(name)?;
        let root = Root::open(parent.to_owned()).map_err(io::Error::other)?;
        Self::in_root(std::sync::Arc::new(root), name)
    }

    pub(super) fn in_root(root: std::sync::Arc<Root>, name: &OsStr) -> io::Result<Self> {
        super::check_copy_name(name)?;
        let parent = &root.canonical;
        let target = parent.join(name);
        let holder_path = parent.join(super::copy_stage_name());
        let location = root.locate(&holder_path).map_err(io::Error::other)?;
        let leaf = location
            .leaf
            .as_deref()
            .ok_or(io::ErrorKind::InvalidInput)?;
        let sid = current_user_sid(&holder_path).map_err(io::Error::other)?;
        let sd = security_descriptor(&format!("D:P(A;OICI;FA;;;{sid})"), &holder_path)
            .map_err(io::Error::other)?;
        // Create and acquire the directory in one syscall. Denying delete sharing
        // pins the child's public work path even in a parent writable by others.
        let holder = relative_open_with_sd(
            &location.parent,
            leaf,
            DELETE | FILE_LIST_DIRECTORY,
            FILE_CREATE,
            FILE_DIRECTORY_FILE,
            FILE_SHARE_READ_WRITE,
            sd.0,
            &holder_path,
        )
        .map_err(io::Error::other)?;
        let path = holder_path.join("contents");
        let file = relative_open(
            &holder,
            OsStr::new("contents"),
            0x0100,
            FILE_CREATE,
            FILE_DIRECTORY_FILE,
            FILE_SHARE_ALL,
            &path,
        )
        .map_err(io::Error::other)?;
        drop(location);
        Ok(Self {
            root,
            target,
            path,
            holder,
            file,
        })
    }
    pub fn selection(&self) -> Result<super::TransferDirectory, FsError> {
        // The private holder already denies delete sharing. Keep its original
        // handles, while allowing the queue to rename the contents at publish.
        let canonical = final_path(&self.file).map_err(|error| map_io(error, &self.path))?;
        let clone = |file: &File| file.try_clone().map_err(|error| map_io(error, &self.path));
        let mut ancestors = self
            .root
            .ancestry
            .iter()
            .map(clone)
            .collect::<Result<Vec<_>, _>>()?;
        ancestors.push(clone(&self.root.directory)?);
        ancestors.push(clone(&self.holder)?);
        let root = Root {
            original: self.path.clone(),
            canonical,
            directory: clone(&self.file)?,
            ancestry: ancestors,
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
        self.publish_as(self.target.file_name().ok_or(io::ErrorKind::InvalidInput)?)
    }

    /// Publishes the staged directory under another name in the held parent.
    pub fn publish_as(&self, name: &OsStr) -> io::Result<()> {
        super::check_copy_name(name)?;
        let target = self.target.with_file_name(name);
        let source = relative_open(
            &self.holder,
            OsStr::new("contents"),
            DELETE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE,
            FILE_SHARE_ALL,
            &self.path,
        )
        .map_err(io::Error::other)?;
        self.root
            .locate(&target)
            .and_then(|to| to.rename_handle(&source, FILE_RENAME_INFORMATION, 0))
            .map_err(|error| match error {
                FsError::AlreadyExists(_) => io::Error::from(io::ErrorKind::AlreadyExists),
                error => io::Error::other(error),
            })?;
        self.clean_holder();
        Ok(())
    }
    pub fn discard_empty(&self) -> io::Result<()> {
        let source = relative_open(
            &self.holder,
            OsStr::new("contents"),
            DELETE,
            FILE_OPEN,
            FILE_DIRECTORY_FILE,
            FILE_SHARE_ALL,
            &self.path,
        )
        .map_err(io::Error::other)?;
        discard_stage(&source, &self.path).map_err(io::Error::other)?;
        self.clean_holder();
        Ok(())
    }
    fn clean_holder(&self) {
        if let Err(error) = discard_stage(&self.holder, &self.path) {
            tracing::warn!(%error, "could not remove empty directory-copy stage");
        }
    }
}

impl Root {
    pub(super) fn open(original: PathBuf) -> Result<Self, FsError> {
        // Following the folder's links by name could contact a network
        // share, with the user's credentials, before its final path could
        // be checked: they are walked through handles instead, unfollowed,
        // and the folder is the handle the walk ended on.
        let text = original.to_str().ok_or_else(|| not_unicode(&original))?;
        let file = open_walked(&original, |links| share_links::resolve(text, links))?;
        let canonical = final_path(&file).map_err(|error| map_io(error, &original))?;
        let mut current = PathBuf::new();
        let mut ancestry = Vec::new();
        for part in canonical.components() {
            current.push(part);
            if matches!(part, Component::RootDir | Component::Normal(_)) {
                ancestry.push(lock_directory(&current, current == canonical)?);
            }
        }
        let directory = ancestry.pop().ok_or(FsError::EscapesRoot)?;
        Ok(Self {
            original,
            canonical,
            directory,
            ancestry,
        })
    }

    pub(super) fn descend(&self, relative: &Path) -> Result<Self, FsError> {
        let mut canonical = self.canonical.clone();
        let mut ancestry = self
            .ancestry
            .iter()
            .map(File::try_clone)
            .collect::<io::Result<Vec<_>>>()
            .map_err(|error| map_io(error, &canonical))?;
        let mut directory = self
            .directory
            .try_clone()
            .map_err(|error| map_io(error, &canonical))?;
        for component in relative.components() {
            let Component::Normal(name) = component else {
                return Err(FsError::EscapesRoot);
            };
            canonical.push(name);
            let child = relative_open(
                &directory,
                name,
                FILE_TRAVERSE | FILE_LIST_DIRECTORY,
                FILE_OPEN,
                FILE_DIRECTORY_FILE,
                FILE_SHARE_READ_WRITE,
                &canonical,
            )?;
            check_directory(&child, &canonical)?;
            ancestry.push(directory);
            directory = child;
        }
        Ok(Self {
            original: self.original.join(relative),
            canonical,
            directory,
            ancestry,
        })
    }

    pub(super) fn selected_path(&self) -> &Path {
        &self.canonical
    }

    pub(super) fn transfer_io_path(&self) -> Result<PathBuf, FsError> {
        // Every ancestor denies delete sharing. Recheck the final handle before
        // handing the canonical spelling to pathname-based Windows APIs.
        self.verified_path(&self.directory, &self.canonical)
    }

    pub(super) fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        let relative = self.relative(path)?;
        if relative.as_os_str().is_empty() {
            return Ok(self.canonical.clone());
        }
        // Resolve in-root symlinks and junctions through handles, one name at
        // a time and never following a link, so one that leads to a network
        // share is refused before anything contacts that server. All
        // subsequent I/O goes through locate(), which pins each ancestor.
        let candidate = self.canonical.join(relative);
        let base = self
            .canonical
            .to_str()
            .ok_or_else(|| not_unicode(&candidate))?;
        let names = relative
            .components()
            .map(|part| part.as_os_str().to_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| not_unicode(&candidate))?;
        let file = open_walked(&candidate, |links| {
            share_links::resolve_below(base, &names, links)
        })?;
        self.verified_path(&file, &candidate)
    }

    fn relative<'a>(&self, path: &'a Path) -> Result<&'a Path, FsError> {
        if path.starts_with(&self.canonical) {
            return relative_path(path, &self.canonical, &self.canonical);
        }
        relative_path(path, &self.original, &normal_path(&self.canonical))
    }

    fn verified_path(&self, file: &File, label: &Path) -> Result<PathBuf, FsError> {
        let path = final_path(file).map_err(|error| map_io(error, label))?;
        if !path.starts_with(&self.canonical) {
            return Err(FsError::EscapesRoot);
        }
        Ok(path)
    }

    pub(super) fn locate(&self, path: &Path) -> Result<Located<'_>, FsError> {
        let relative = self.relative(path)?;
        let mut location = self.canonical.clone();
        let mut parent = self
            .directory
            .try_clone()
            .map_err(|error| map_io(error, path))?;
        let mut parents = Vec::new();
        let mut parts = relative.components().peekable();
        let mut leaf = None;
        while let Some(Component::Normal(name)) = parts.next() {
            location.push(name);
            if parts.peek().is_none() {
                leaf = Some(name.to_owned());
                break;
            }
            let dir = relative_open(
                &parent,
                name,
                FILE_TRAVERSE,
                FILE_OPEN,
                0,
                FILE_SHARE_READ_WRITE,
                &location,
            )?;
            check_directory(&dir, &location)?;
            parents.push(parent);
            parent = dir;
        }
        Ok(Located {
            root: self,
            path: location,
            parent,
            leaf,
            _parents: parents,
        })
    }
}

impl Located<'_> {
    pub(super) fn protect_git_index(&self) -> Result<(), FsError> {
        let file = self.open(
            READ_CONTROL | WRITE_DAC,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
            FILE_SHARE_ALL,
        )?;
        self.verify_git_index_file(&file)?;
        let mut dacl = Dacl::read(&file).map_err(|error| map_io(error, &self.path))?;
        if dacl.acl.is_null() {
            return Err(cannot_replace(
                &self.path,
                "the temporary Git index has no DACL",
            ));
        }
        if !dacl.protected {
            dacl.protected = true;
            dacl.apply(&file)
                .map_err(|error| map_io(error, &self.path))?;
        }
        Ok(())
    }

    pub(super) fn publish_git_index(
        &self,
        destination: &Self,
        policy: &Self,
        had_index: bool,
        before_publish: impl FnOnce() -> io::Result<()>,
    ) -> Result<(), FsError> {
        let mut source = self.open(
            GENERIC_READ,
            FILE_OPEN,
            FILE_NON_DIRECTORY_FILE,
            FILE_SHARE_READ,
        )?;
        self.verify_git_index_file(&source)?;

        let original = policy.open_publish_target()?;
        policy.verify_git_index_file(&original)?;
        let original_info =
            handle_information(&original).map_err(|error| map_io(error, &policy.path))?;
        if had_index && original_info.attributes & FILE_ATTRIBUTE_READONLY != 0 {
            return Err(cannot_replace(
                &destination.path,
                "the Git index is read-only",
            ));
        }
        let dacl = Dacl::read(&original).map_err(|error| map_io(error, &policy.path))?;
        if dacl.acl.is_null() {
            return Err(cannot_replace(
                &policy.path,
                "the Git index policy has no DACL",
            ));
        }

        // Matching the destination parent preserves inherited ACEs. The held
        // handle denies other data opens through the DACL change and rename.
        let mut stage = destination.create_git_index_stage()?;
        io::copy(&mut source, &mut stage.file)
            .and_then(|_| stage.file.sync_all())
            .map_err(|error| map_io(error, &stage.path))?;
        let current = policy.open_publish_target()?;
        policy.verify_git_index_file(&current)?;
        let current_info =
            handle_information(&current).map_err(|error| map_io(error, &policy.path))?;
        let current_dacl = Dacl::read(&current).map_err(|error| map_io(error, &policy.path))?;
        if current_info.identity() != original_info.identity()
            || current_dacl.protected != dacl.protected
            || current_dacl.bytes() != dacl.bytes()
        {
            return Err(cannot_replace(&policy.path, "the Git index policy changed"));
        }

        destination.apply_stage_dacl(&stage.file, &dacl)?;
        before_publish().map_err(|error| cannot_replace(&destination.path, error.to_string()))?;
        let flags = if had_index {
            FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS
        } else {
            0
        };
        destination.rename_handle(&stage.file, FILE_RENAME_INFORMATION_EX, flags)?;
        stage.published = true;
        Ok(())
    }

    fn create_git_index_stage(&self) -> Result<GitIndexStage, FsError> {
        for _ in 0..128 {
            let sequence = GIT_INDEX_STAGE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let path = self
                .path
                .with_file_name(format!("tm-stage.{}.{sequence}", std::process::id()));
            let stage = self.root.locate(&path)?;
            match stage.create_with_sharing(true, 0) {
                Ok(file) => {
                    return Ok(GitIndexStage {
                        path,
                        file,
                        published: false,
                    });
                }
                Err(FsError::AlreadyExists(_)) => (),
                Err(error) => return Err(error),
            }
        }
        Err(cannot_replace(
            &self.path,
            "Git index stage names are occupied",
        ))
    }

    fn verify_git_index_file(&self, file: &File) -> Result<(), FsError> {
        let kind = file_stat(file, &self.path)?.entry.kind;
        if kind != EntryKind::File {
            return Err(FsError::NotAFile(self.path.display().to_string()));
        }
        self.root.verified_path(file, &self.path)?;
        check_links(file, kind, &self.path)
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    pub(super) fn lstat(&self) -> Result<FsStat, FsError> {
        let file = if self.leaf.is_some() {
            self.open(0, FILE_OPEN, 0, FILE_SHARE_ALL)?
        } else {
            self.parent
                .try_clone()
                .map_err(|error| map_io(error, &self.path))?
        };
        file_stat(&file, &self.path)
    }

    pub(super) fn list(&self) -> Result<Vec<RemoteEntry>, FsError> {
        let dir = match &self.leaf {
            Some(_) => self.open(FILE_LIST_DIRECTORY, FILE_OPEN, 0, FILE_SHARE_READ_WRITE)?,
            None => self
                .parent
                .try_clone()
                .map_err(|error| map_io(error, &self.path))?,
        };
        check_directory(&dir, &self.path)?;
        read_listing(DirectoryNames::new(&dir, &self.path), |name| {
            let path = self.path.join(name);
            let file = relative_open(&dir, name, 0, FILE_OPEN, 0, FILE_SHARE_ALL, &path)?;
            file_stat(&file, &path)
        })
    }

    pub(super) fn open_regular(&self, write: bool) -> Result<File, FsError> {
        let access = if write { GENERIC_WRITE } else { GENERIC_READ };
        let file = self.open(access, FILE_OPEN, FILE_NON_DIRECTORY_FILE, FILE_SHARE_ALL)?;
        let stat = file_stat(&file, &self.path)?;
        if stat.entry.kind != EntryKind::File {
            return Err(FsError::NotAFile(self.path.display().to_string()));
        }
        self.root.verified_path(&file, &self.path)?;
        Ok(file)
    }

    pub(super) fn create(&self, staged: bool) -> Result<File, FsError> {
        self.create_with_sharing(staged, FILE_SHARE_ALL)
    }

    fn create_with_sharing(&self, staged: bool, share: u32) -> Result<File, FsError> {
        let sd = if staged {
            Some(restrictive_security_descriptor(&self.path)?)
        } else {
            None
        };
        let leaf = self.leaf.as_deref().ok_or(FsError::EscapesRoot)?;
        relative_open_with_sd(
            &self.parent,
            leaf,
            if staged {
                GENERIC_WRITE | DELETE | WRITE_DAC | READ_CONTROL
            } else {
                GENERIC_WRITE
            },
            FILE_CREATE,
            FILE_NON_DIRECTORY_FILE,
            share,
            sd.as_ref().map_or(ptr::null_mut(), |guard| guard.0),
            &self.path,
        )
    }

    pub(super) fn mkdir(&self) -> Result<(), FsError> {
        self.open(0, FILE_CREATE, FILE_DIRECTORY_FILE, FILE_SHARE_ALL)
            .map(drop)
    }

    pub(super) fn mkdir_mode(&self, mode: u32) -> Result<(), FsError> {
        if mode != 0o700 {
            return Err(FsError::Unsupported(
                "Windows supports owner-private directory creation".into(),
            ));
        }
        let sd = restrictive_security_descriptor(&self.path)?;
        let name = self.leaf.as_deref().ok_or(FsError::EscapesRoot)?;
        relative_open_with_sd(
            &self.parent,
            name,
            0,
            FILE_CREATE,
            FILE_DIRECTORY_FILE,
            FILE_SHARE_ALL,
            sd.0,
            &self.path,
        )
        .map(drop)
    }

    pub(super) fn remove_git_entry(&self, kind: EntryKind) -> Result<(), FsError> {
        let file = self.open(DELETE, FILE_OPEN, 0, FILE_SHARE_ALL)?;
        if file_stat(&file, &self.path)?.entry.kind != kind {
            return Err(FsError::EscapesRoot);
        }
        discard_stage(&file, &self.path)
    }

    pub(super) fn discard_stage(&self, file: &File) -> Result<(), FsError> {
        discard_stage(file, &self.path)
    }

    pub(super) fn rename(&self, to: &Self, mode: RenameMode) -> Result<(), FsError> {
        if matches!(mode, RenameMode::Replace) {
            match to.open_publish_target() {
                Ok(target) => {
                    let source = self
                        .open(DELETE | READ_CONTROL, FILE_OPEN, 0, FILE_SHARE_ALL)
                        .map_err(|error| {
                            cannot_replace(&to.path, format!("cannot verify source: {error}"))
                        })?;
                    let source_kind = file_stat(&source, &self.path)?.entry.kind;
                    let target_kind = file_stat(&target, &to.path)?.entry.kind;
                    if source_kind == EntryKind::Dir || target_kind == EntryKind::Dir {
                        return Err(cannot_replace(
                            &to.path,
                            "atomic replacement requires non-directory entries",
                        ));
                    }
                    check_links(&source, source_kind, &to.path)?;
                    check_links(&target, target_kind, &to.path)?;
                    checked_owner_group(&source, &target, &to.path)?;
                    drop(target);
                    return to.rename_handle(
                        &source,
                        FILE_RENAME_INFORMATION,
                        FILE_RENAME_REPLACE_IF_EXISTS,
                    );
                }
                Err(FsError::NotFound(_)) => {}
                Err(error) => {
                    return Err(cannot_replace(
                        &to.path,
                        format!("cannot verify target: {error}"),
                    ));
                }
            }
        }
        let source = self.open(DELETE, FILE_OPEN, 0, FILE_SHARE_ALL)?;
        to.rename_handle(&source, FILE_RENAME_INFORMATION, 0)
    }

    pub(super) fn publish_stage(&self, source: &File, mode: RenameMode) -> Result<(), FsError> {
        if let RenameMode::PublishReplace(expected) = mode {
            self.publish(
                source,
                expected,
                #[cfg(test)]
                || {},
            )
        } else {
            self.rename_handle(source, FILE_RENAME_INFORMATION, 0)
        }
    }

    fn publish(
        &self,
        source: &File,
        expected: PublishTarget,
        #[cfg(test)] before_commit: impl FnOnce(),
    ) -> Result<(), FsError> {
        let target = self.open_publish_target().map_err(|error| {
            if matches!(error, FsError::NotFound(_)) {
                error
            } else {
                cannot_replace(
                    &self.path,
                    format!("cannot open target for replacement: {error}"),
                )
            }
        })?;
        let kind = file_stat(&target, &self.path)
            .map_err(|error| cannot_replace(&self.path, format!("cannot verify target: {error}")))?
            .entry
            .kind;
        if kind != expected.kind {
            return Err(cannot_replace(
                &self.path,
                "target type changed before replacement",
            ));
        }
        if kind == EntryKind::Dir {
            return Err(cannot_replace(
                &self.path,
                "atomic replacement requires non-directory entries",
            ));
        }
        let info = handle_information(&target).map_err(|error| {
            cannot_replace(&self.path, format!("cannot verify target: {error}"))
        })?;
        check_links(source, EntryKind::File, &self.path)?;
        check_links(&target, kind, &self.path)?;
        let owner_group = checked_owner_group(source, &target, &self.path)?;
        let dacl = if kind == EntryKind::File {
            let dacl = Dacl::read(&target).map_err(|error| {
                cannot_replace(
                    &self.path,
                    format!("cannot read target access restrictions: {error}"),
                )
            })?;
            Some(dacl)
        } else {
            None
        };
        #[cfg(test)]
        before_commit();
        self.verify_publish_target(&target, info.identity(), kind, dacl.as_ref(), &owner_group)?;
        let private_dacl = if dacl.is_some() {
            let private = Dacl::read(source).map_err(|error| {
                cannot_replace(
                    &self.path,
                    format!("cannot capture stage access restrictions: {error}"),
                )
            })?;
            Some(private)
        } else {
            None
        };
        let result = (|| {
            if let Some(dacl) = &dacl {
                self.apply_stage_dacl(source, dacl)?;
                #[cfg(test)]
                BEFORE_POST_APPLY_VERIFY.with(|hook| {
                    if let Some(hook) = hook.take() {
                        hook();
                    }
                });
                self.verify_publish_target(
                    &target,
                    info.identity(),
                    kind,
                    Some(dacl),
                    &owner_group,
                )?;
            }
            self.rename_handle(
                source,
                FILE_RENAME_INFORMATION_EX,
                FILE_RENAME_REPLACE_IF_EXISTS | FILE_RENAME_POSIX_SEMANTICS,
            )
        })();
        // Keep the original destination handle alive through the rename.
        drop(target);
        result.map_err(|primary| {
            if let Some(private) = &private_dacl
                && let Err(error) = private.apply(source)
            {
                return super::append_error_detail(
                    primary,
                    &format!("; could not restore private stage access restrictions: {error}"),
                );
            }
            primary
        })
    }

    fn apply_stage_dacl(&self, source: &File, dacl: &Dacl) -> Result<(), FsError> {
        dacl.apply(source).map_err(|error| {
            cannot_replace(
                &self.path,
                format!("cannot preserve target access restrictions: {error}"),
            )
        })?;
        let applied = Dacl::read(source).map_err(|error| {
            cannot_replace(
                &self.path,
                format!("cannot verify stage access restrictions: {error}"),
            )
        })?;
        if applied.protected != dacl.protected || applied.bytes() != dacl.bytes() {
            return Err(cannot_replace(
                &self.path,
                "staged file access restrictions did not match the target",
            ));
        }
        Ok(())
    }

    fn open_publish_target(&self) -> Result<File, FsError> {
        self.open(
            READ_CONTROL | FILE_READ_ATTRIBUTES,
            FILE_OPEN,
            0,
            FILE_SHARE_ALL,
        )
    }

    fn verify_publish_target(
        &self,
        target: &File,
        identity: (u32, u32, u32),
        kind: EntryKind,
        dacl: Option<&Dacl>,
        owner_group: &OwnerGroup,
    ) -> Result<(), FsError> {
        let changed = || cannot_replace(&self.path, "target changed before replacement");
        let standard = standard_information(target).map_err(|_| changed())?;
        if standard.delete_pending != 0
            || (kind == EntryKind::File && standard.number_of_links != 1)
        {
            return Err(changed());
        }

        // Reopen through the pinned parent. Aliases can spell the same file differently.
        let current = self.open_publish_target().map_err(|_| changed())?;
        let info = handle_information(&current).map_err(|_| changed())?;
        if info.identity() != identity
            || (kind == EntryKind::File && info.number_of_links != 1)
            || file_stat(&current, &self.path)
                .map_err(|_| changed())?
                .entry
                .kind
                != kind
        {
            return Err(changed());
        }
        let current_owner_group = OwnerGroup::read(&current).map_err(|_| changed())?;
        if !owner_group.matches(&current_owner_group) {
            return Err(changed());
        }
        if let Some(dacl) = dacl {
            let current_dacl = Dacl::read(&current).map_err(|_| changed())?;
            if current_dacl.protected != dacl.protected || current_dacl.bytes() != dacl.bytes() {
                return Err(changed());
            }
        }
        Ok(())
    }

    fn rename_handle(&self, source: &File, class: u32, flags: u32) -> Result<(), FsError> {
        let leaf = self.leaf.as_deref().ok_or(FsError::EscapesRoot)?;
        let name = wide_name(leaf, &self.path)?;
        let name_offset = std::mem::offset_of!(FileRenameInfo, file_name);
        let name_length = name.len() * size_of::<u16>();
        let len = (name_offset + name_length).max(size_of::<FileRenameInfo>());
        let mut storage = vec![0_usize; len.div_ceil(size_of::<usize>())];
        let info = FileRenameInfo {
            flags,
            root_directory: self.parent.as_raw_handle(),
            name_length: u32::try_from(name_length)
                .map_err(|error| FsError::Io(error.to_string()))?,
            file_name: [0],
        };
        #[allow(
            unsafe_code,
            reason = "the native rename record has a variable-length filename"
        )]
        // SAFETY: the storage is pointer-aligned and sized for the header
        // and all UTF-16 code units at the flexible array offset.
        let buffer = unsafe {
            let storage = storage.as_mut_ptr();
            storage.cast::<FileRenameInfo>().write(info);
            let buffer = storage.cast::<u8>();
            ptr::copy_nonoverlapping(name.as_ptr().cast(), buffer.add(name_offset), name_length);
            buffer
        };
        let len = u32::try_from(len).map_err(|error| FsError::Io(error.to_string()))?;
        set_information(source, buffer, len, class, &self.path)
    }

    fn open(
        &self,
        access: u32,
        disposition: u32,
        options: u32,
        share: u32,
    ) -> Result<File, FsError> {
        let leaf = self.leaf.as_deref().ok_or(FsError::EscapesRoot)?;
        relative_open(
            &self.parent,
            leaf,
            access,
            disposition,
            options,
            share,
            &self.path,
        )
    }
}

fn file_stat(file: &File, path: &Path) -> Result<FsStat, FsError> {
    let metadata = file.metadata().map_err(|error| map_io(error, path))?;
    meta_to_stat(path, &metadata)
}

pub(super) fn is_reparse(metadata: &Metadata) -> bool {
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

fn not_unicode(path: &Path) -> FsError {
    FsError::PermissionDenied(format!("{}: name is not valid Unicode", path.display()))
}

/// Opens the place `resolve` walks to, with the handles the walk read, and
/// refuses it when a link on the way leads to a network share.
fn open_walked(
    label: &Path,
    resolve: impl FnOnce(&HandleLinks) -> io::Result<Place>,
) -> Result<File, FsError> {
    let links = HandleLinks::default();
    match resolve(&links) {
        Ok(Place::Local { root, names }) => links
            .entry(&root, &names)
            .map_err(|error| map_io(error, label)),
        Ok(Place::Network) => Err(FsError::PermissionDenied(format!(
            "{}: a link here leads to a network share, or to a place that could not be checked",
            label.display()
        ))),
        Err(error) => Err(map_io(error, label)),
    }
}

/// Whether `path` leads to a network share once its links are followed,
/// walked through handles as [`Root::open`] walks it, nothing followed.
pub(crate) fn reaches_network(path: &str) -> io::Result<bool> {
    let links = HandleLinks::default();
    Ok(share_links::resolve(path, &links)? == Place::Network)
}

/// Opens the regular file `path` leads to once its links are followed, for
/// reading and sharing reads only: while the handle is open nothing can
/// write, replace, rename or delete the file. The path is walked through
/// handles as [`reaches_network`] walks it, so nothing on a network share is
/// opened by such a path. A drive letter mapped to a share is opened, and
/// refused by the place its handle is in (#1144).
///
/// With it come the path that handle is at, without links, and the file's
/// volume and id.
pub(crate) fn hold_resolved_file(path: &str) -> io::Result<(File, PathBuf, String)> {
    let network = || {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            "the path leads to a network share, or to a place that could not be checked",
        )
    };
    let links = HandleLinks::default();
    let Place::Local { root, names } = share_links::resolve(path, &links)? else {
        return Err(network());
    };
    let Some((name, parent)) = names.split_last() else {
        return Err(io::Error::other("expected a regular file"));
    };
    let file = relative_open(
        &links.entry(&root, parent)?,
        OsStr::new(name),
        GENERIC_READ,
        FILE_OPEN,
        FILE_NON_DIRECTORY_FILE,
        FILE_SHARE_READ,
        Path::new(path),
    )
    .map_err(|error| io::Error::other(error.to_string()))?;
    let metadata = file.metadata()?;
    if is_reparse(&metadata) || !metadata.is_file() {
        return Err(io::Error::other("expected a regular file"));
    }
    let real = final_path(&file)?;
    if real.as_os_str().to_string_lossy().starts_with(r"\\?\UNC\") {
        return Err(network());
    }
    let id = file_id(&file)?;
    Ok((file, normal_path(&real), id))
}

/// The volume serial and file id of `file`: 128 bits, as `ReFS` needs, or the
/// 64-bit index where the file system has no such id (FAT).
fn file_id(file: &File) -> io::Result<String> {
    use windows_sys::Win32::Storage::FileSystem::{FILE_ID_INFO, FileIdInfo};
    let mut info = FILE_ID_INFO::default();
    let len = u32::try_from(size_of::<FILE_ID_INFO>()).map_err(io::Error::other)?;
    #[allow(unsafe_code, reason = "read the open file's 128-bit id")]
    // SAFETY: file is live and info is a FILE_ID_INFO of the stated size.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FileIdInfo.cast_unsigned(),
            (&raw mut info).cast(),
            len,
        )
    };
    if ok != 0 {
        let id = u128::from_le_bytes(info.FileId.Identifier);
        return Ok(format!("{:x}:{id:x}", info.VolumeSerialNumber));
    }
    let (volume, high, low) = handle_information(file)?.identity();
    Ok(format!("i{volume:x}:{high:x}:{low:x}"))
}

/// Reads links for the share walk through handles. Each name is opened
/// relative to the handle of the folder before it, never following a link,
/// and a link is read from its own handle, so the place the walk ends on is
/// the one it checked, whatever is renamed or swapped meanwhile. Only a
/// root (`C:\`, `\\?\Volume{…}\`) is opened by its name.
#[derive(Default)]
struct HandleLinks {
    /// Every entry read that was not a link, by its root and names.
    opened: RefCell<HashMap<(String, Vec<String>), File>>,
}

impl HandleLinks {
    /// The entry `names` below `root`, from the handles already read. A
    /// folder the walk did not read, such as one of a project root's own,
    /// is opened from the one before it and must not be a link.
    fn entry(&self, root: &str, names: &[String]) -> io::Result<File> {
        let key = (root.to_owned(), names.to_vec());
        if let Some(file) = self.opened.borrow().get(&key) {
            return file.try_clone();
        }
        let file = match names.split_last() {
            None => OpenOptions::new()
                .access_mode(FILE_READ_ATTRIBUTES)
                .share_mode(FILE_SHARE_ALL)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
                .open(share_links::joined(root, &[]))?,
            Some((name, parent)) => {
                let file = open_unfollowed(&self.entry(root, parent)?, name, root, names)?;
                if is_reparse(&file.metadata()?) {
                    return Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "a folder on the path is a link",
                    ));
                }
                file
            }
        };
        self.opened.borrow_mut().insert(key, file.try_clone()?);
        Ok(file)
    }
}

impl share_links::Links for HandleLinks {
    fn target(&self, root: &str, names: &[String]) -> io::Result<Option<String>> {
        let Some((name, parent)) = names.split_last() else {
            return Ok(None);
        };
        let file = open_unfollowed(&self.entry(root, parent)?, name, root, names)?;
        if is_reparse(&file.metadata()?) {
            let target = share_links::reparse_target(&reparse_data(&file)?)?;
            if target.is_some() {
                return Ok(target);
            }
        }
        self.opened
            .borrow_mut()
            .insert((root.to_owned(), names.to_vec()), file);
        Ok(None)
    }
}

/// `name` in `parent`, a link itself rather than what it leads to.
fn open_unfollowed(parent: &File, name: &str, root: &str, names: &[String]) -> io::Result<File> {
    let path = PathBuf::from(share_links::joined(root, names));
    relative_open(
        parent,
        OsStr::new(name),
        0,
        FILE_OPEN,
        0,
        FILE_SHARE_ALL,
        &path,
    )
    .map_err(|error| match error {
        FsError::NotFound(_) => io::Error::new(io::ErrorKind::NotFound, error.to_string()),
        FsError::PermissionDenied(_) => {
            io::Error::new(io::ErrorKind::PermissionDenied, error.to_string())
        }
        FsError::NotADirectory(_) => {
            io::Error::new(io::ErrorKind::NotADirectory, error.to_string())
        }
        error => io::Error::other(error.to_string()),
    })
}

/// The reparse buffer of `file`, a reparse point opened without following it.
fn reparse_data(file: &File) -> io::Result<Vec<u8>> {
    let mut buffer = vec![0_u8; MAXIMUM_REPARSE_DATA_BUFFER_SIZE];
    let mut returned = 0;
    let len = u32::try_from(buffer.len()).map_err(io::Error::other)?;
    #[allow(
        unsafe_code,
        reason = "read a reparse point's data from its open handle"
    )]
    // SAFETY: the handle is live, there is no input, and the output buffer
    // has the stated capacity in bytes.
    let ok = unsafe {
        DeviceIoControl(
            file.as_raw_handle(),
            FSCTL_GET_REPARSE_POINT,
            ptr::null(),
            0,
            buffer.as_mut_ptr().cast(),
            len,
            &raw mut returned,
            ptr::null_mut(),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    buffer.truncate(returned as usize);
    Ok(buffer)
}

fn lock_directory(path: &Path, list: bool) -> Result<File, FsError> {
    let mut access = FILE_READ_ATTRIBUTES | FILE_TRAVERSE;
    if list {
        access |= FILE_LIST_DIRECTORY;
    }
    let file = OpenOptions::new()
        .access_mode(access)
        .share_mode(FILE_SHARE_READ_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|error| map_io(error, path))?;
    check_directory(&file, path)?;
    Ok(file)
}

fn check_directory(file: &File, path: &Path) -> Result<(), FsError> {
    let metadata = file.metadata().map_err(|error| map_io(error, path))?;
    if is_reparse(&metadata) {
        return Err(FsError::EscapesRoot);
    }
    if !metadata.is_dir() {
        return Err(FsError::NotADirectory(path.display().to_string()));
    }
    let actual = final_path(file).map_err(|error| map_io(error, path))?;
    if !same_windows_path(&actual, path) {
        return Err(FsError::EscapesRoot);
    }
    Ok(())
}

fn same_windows_path(left: &Path, right: &Path) -> bool {
    left.as_os_str()
        .to_string_lossy()
        .eq_ignore_ascii_case(&right.as_os_str().to_string_lossy())
}

fn wide_name(name: &OsStr, path: &Path) -> Result<Vec<u16>, FsError> {
    let wide: Vec<u16> = name.encode_wide().collect();
    if wide
        .iter()
        .any(|&unit| matches!(unit, 0 | 0x2f | 0x3a | 0x5c))
    {
        return Err(FsError::Io(format!("{}: invalid filename", path.display())));
    }
    Ok(wide)
}

fn relative_open(
    parent: &File,
    name: &OsStr,
    access: u32,
    disposition: u32,
    options: u32,
    share: u32,
    path: &Path,
) -> Result<File, FsError> {
    relative_open_with_sd(
        parent,
        name,
        access,
        disposition,
        options,
        share,
        ptr::null_mut(),
        path,
    )
}

#[allow(
    clippy::too_many_arguments,
    reason = "maps directly to NtCreateFile's relative-open parameters"
)]
#[allow(
    unsafe_code,
    reason = "NT provides the directory-relative file open and create API"
)]
fn relative_open_with_sd(
    parent: &File,
    name: &OsStr,
    access: u32,
    disposition: u32,
    options: u32,
    share: u32,
    security_descriptor: *mut std::ffi::c_void,
    path: &Path,
) -> Result<File, FsError> {
    let wide = wide_name(name, path)?;
    let length = u16::try_from(wide.len() * size_of::<u16>())
        .map_err(|error| FsError::Io(error.to_string()))?;
    let name = UnicodeString {
        length,
        maximum_length: length,
        buffer: wide.as_ptr(),
    };
    let attributes = ObjectAttributes {
        length: u32::try_from(size_of::<ObjectAttributes>())
            .map_err(|error| FsError::Io(error.to_string()))?,
        root_directory: parent.as_raw_handle(),
        name: &raw const name,
        attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        security_descriptor,
        security_quality_of_service: ptr::null_mut(),
    };
    let mut file = ptr::null_mut();
    let mut io = IoStatus::default();
    // SAFETY: all input and output pointers refer to live objects matching
    // the NT ABI. The single-component name is relative to a live directory.
    let status = unsafe {
        NtCreateFile(
            &raw mut file,
            access | FILE_READ_ATTRIBUTES | SYNCHRONIZE,
            &raw const attributes,
            &raw mut io,
            ptr::null(),
            0,
            share,
            disposition,
            options | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
            ptr::null(),
            0,
        )
    };
    check_status(status, path)?;
    // SAFETY: NtCreateFile returned success and assigned a new owned handle.
    let file = unsafe { File::from_raw_handle(file) };
    Ok(file)
}

struct LocalMem(*mut std::ffi::c_void);

impl Drop for LocalMem {
    fn drop(&mut self) {
        if !self.0.is_null() {
            #[allow(unsafe_code, reason = "free Win32 LocalAlloc buffer")]
            // SAFETY: self.0 was allocated by a Win32 API that requires LocalFree.
            unsafe {
                let _ = LocalFree(self.0);
            }
        }
    }
}

struct OwnedWinHandle(RawHandle);

impl Drop for OwnedWinHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            #[allow(unsafe_code, reason = "close owned Win32 token handle")]
            // SAFETY: self.0 is an owned handle opened by OpenProcessToken.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

#[repr(C)]
struct TokenUserHeader {
    sid: *mut std::ffi::c_void,
    attributes: u32,
}

fn current_user_sid(path: &Path) -> Result<String, FsError> {
    let mut raw_token: RawHandle = ptr::null_mut();
    #[allow(unsafe_code, reason = "query current process user SID for staged ACL")]
    // SAFETY: GetCurrentProcess returns a pseudo-handle; raw_token receives the opened token.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut raw_token) };
    if ok == 0 {
        return Err(map_io(io::Error::last_os_error(), path));
    }
    let token = OwnedWinHandle(raw_token);
    let mut needed = 0_u32;
    #[allow(unsafe_code, reason = "query required buffer size for TokenUser")]
    // SAFETY: null buffer with zero length queries the required byte size.
    let _ = unsafe {
        GetTokenInformation(
            token.0,
            TOKEN_USER_CLASS,
            ptr::null_mut(),
            0,
            &raw mut needed,
        )
    };
    let size_err = io::Error::last_os_error();
    if needed == 0 && size_err.raw_os_error() != Some(ERROR_INSUFFICIENT_BUFFER) {
        return Err(map_io(size_err, path));
    }
    let mut buffer = vec![0_usize; (needed as usize).div_ceil(size_of::<usize>())];
    #[allow(unsafe_code, reason = "read TokenUser into aligned buffer")]
    // SAFETY: buffer is pointer-aligned and holds at least `needed` bytes.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            TOKEN_USER_CLASS,
            buffer.as_mut_ptr().cast(),
            needed,
            &raw mut needed,
        )
    };
    if ok == 0 {
        return Err(map_io(io::Error::last_os_error(), path));
    }
    #[allow(unsafe_code, reason = "read TokenUser SID pointer from filled buffer")]
    // SAFETY: GetTokenInformation succeeded and initialized a TokenUserHeader at offset 0.
    let sid = unsafe { (*buffer.as_ptr().cast::<TokenUserHeader>()).sid };
    let mut wide_sid: *mut u16 = ptr::null_mut();
    #[allow(unsafe_code, reason = "format current user SID to SDDL string")]
    // SAFETY: sid points inside `buffer` which stays alive for this call.
    let ok = unsafe { ConvertSidToStringSidW(sid, &raw mut wide_sid) };
    if ok == 0 {
        return Err(map_io(io::Error::last_os_error(), path));
    }
    let _guard = LocalMem(wide_sid.cast());
    let mut len = 0_usize;
    #[allow(unsafe_code, reason = "measure NUL-terminated UTF-16 SID string")]
    // SAFETY: ConvertSidToStringSidW returns a valid NUL-terminated UTF-16 string.
    let slice = unsafe {
        while *wide_sid.add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(wide_sid, len)
    };
    Ok(OsString::from_wide(slice).to_string_lossy().into_owned())
}

fn restrictive_security_descriptor(path: &Path) -> Result<LocalMem, FsError> {
    let sid = current_user_sid(path)?;
    // Protected DACL blocks inheritance from shared parent directories so staged
    // bytes are readable and writable only by the current user until replacement.
    security_descriptor(&format!("D:P(A;;FA;;;{sid})"), path)
}

/// Protect the directory at creation and pass its DACL to every private copy inside it.
pub(crate) fn create_private_directory(path: &Path) -> io::Result<()> {
    #[repr(C)]
    struct SecurityAttributes {
        length: u32,
        descriptor: *mut std::ffi::c_void,
        inherit_handle: i32,
    }
    #[link(name = "kernel32")]
    #[allow(unsafe_code, reason = "create a directory with an explicit Win32 DACL")]
    unsafe extern "system" {
        fn CreateDirectoryW(name: *const u16, security: *const SecurityAttributes) -> i32;
    }

    let sid = current_user_sid(path).map_err(io::Error::other)?;
    let descriptor = security_descriptor(
        &format!("D:P(A;OICI;GA;;;{sid})(A;OICI;GA;;;SY)(A;OICI;GA;;;BA)"),
        path,
    )
    .map_err(io::Error::other)?;
    let attributes = SecurityAttributes {
        length: u32::try_from(size_of::<SecurityAttributes>()).expect("Win32 struct size"),
        descriptor: descriptor.0,
        inherit_handle: 0,
    };
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let name = path.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let path = fs::canonicalize(parent)?.join(name);
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    if wide[..wide.len() - 1].contains(&0) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    #[allow(
        unsafe_code,
        reason = "create the directory with the protected descriptor"
    )]
    // SAFETY: wide is NUL-terminated and attributes borrows the live descriptor for the call.
    let ok = unsafe { CreateDirectoryW(wide.as_ptr(), &raw const attributes) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn security_descriptor(sddl: &str, path: &Path) -> Result<LocalMem, FsError> {
    let wide: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
    let mut sd: *mut std::ffi::c_void = ptr::null_mut();
    #[allow(
        unsafe_code,
        reason = "build self-relative security descriptor from SDDL"
    )]
    // SAFETY: wide is NUL-terminated UTF-16 and sd receives a LocalAlloc descriptor.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &raw mut sd,
            ptr::null_mut(),
        )
    };
    if ok == 0 || sd.is_null() {
        return Err(map_io(io::Error::last_os_error(), path));
    }
    Ok(LocalMem(sd))
}

fn cannot_replace(path: &Path, reason: impl Into<String>) -> FsError {
    FsError::CannotReplace {
        path: path.display().to_string(),
        reason: reason.into(),
    }
}

fn handle_information(file: &File) -> io::Result<ByHandleFileInformation> {
    let mut info = ByHandleFileInformation::default();
    #[allow(
        unsafe_code,
        reason = "read the opened object's file identity and link count"
    )]
    // SAFETY: file is live and info matches the BY_HANDLE_FILE_INFORMATION layout.
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), &raw mut info) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

fn standard_information(file: &File) -> io::Result<FileStandardInfo> {
    let mut info = FileStandardInfo::default();
    let len = u32::try_from(size_of::<FileStandardInfo>()).map_err(io::Error::other)?;
    #[allow(
        unsafe_code,
        reason = "inspect deletion status and link count on the held handle"
    )]
    // SAFETY: file is live and info is a writable FILE_STANDARD_INFO record of size len.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_STANDARD_INFO_CLASS,
            (&raw mut info).cast(),
            len,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

pub(super) fn discard_stage(file: &File, path: &Path) -> Result<(), FsError> {
    set_information(file, &1_u8, 1, FILE_DISPOSITION_INFORMATION, path)
}

fn check_links(file: &File, kind: EntryKind, path: &Path) -> Result<(), FsError> {
    if kind == EntryKind::File
        && handle_information(file)
            .map_err(|error| cannot_replace(path, format!("cannot verify hard links: {error}")))?
            .number_of_links
            > 1
    {
        return Err(cannot_replace(path, "file has multiple hard links"));
    }
    Ok(())
}

fn checked_owner_group(source: &File, target: &File, path: &Path) -> Result<OwnerGroup, FsError> {
    let rejected = || cannot_replace(path, "owner or group differs or is unavailable");
    let source = OwnerGroup::read(source).map_err(|_| rejected())?;
    let target = OwnerGroup::read(target).map_err(|_| rejected())?;
    if !source.matches(&target) {
        return Err(rejected());
    }
    Ok(target)
}

struct OwnerGroup {
    _descriptor: LocalMem,
    owner: *mut std::ffi::c_void,
    group: *mut std::ffi::c_void,
}

impl OwnerGroup {
    fn read(file: &File) -> io::Result<Self> {
        let (mut owner, mut group, mut sd) = (ptr::null_mut(), ptr::null_mut(), ptr::null_mut());
        #[allow(
            unsafe_code,
            reason = "read owner and group SIDs from a live file handle"
        )]
        // SAFETY: The output pointers refer to valid storage; the returned
        // descriptor owns the SIDs and remains alive with this structure.
        let code = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | GROUP_SECURITY_INFORMATION,
                &raw mut owner,
                &raw mut group,
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut sd,
            )
        };
        if code != 0 {
            return Err(io::Error::from_raw_os_error(
                i32::try_from(code).unwrap_or(i32::MAX),
            ));
        }
        let descriptor = LocalMem(sd);
        if owner.is_null() || group.is_null() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "missing owner or group SID",
            ));
        }
        Ok(Self {
            _descriptor: descriptor,
            owner,
            group,
        })
    }

    fn matches(&self, other: &Self) -> bool {
        #[allow(unsafe_code, reason = "compare SIDs held by live security descriptors")]
        // SAFETY: Both pairs are non-null SIDs owned by the live descriptors.
        unsafe {
            EqualSid(self.owner, other.owner) != 0 && EqualSid(self.group, other.group) != 0
        }
    }
}

pub(super) struct Dacl {
    descriptor: LocalMem,
    acl: *mut std::ffi::c_void,
    pub(super) protected: bool,
    present: bool,
}

impl Dacl {
    fn read(file: &File) -> io::Result<Self> {
        let mut acl = ptr::null_mut();
        let mut sd = ptr::null_mut();
        #[allow(
            unsafe_code,
            reason = "read target DACL from a handle with READ_CONTROL"
        )]
        // SAFETY: file is live and the ACL is owned by the returned security descriptor.
        let code = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut acl,
                ptr::null_mut(),
                &raw mut sd,
            )
        };
        if code != 0 {
            return Err(io::Error::from_raw_os_error(
                i32::try_from(code).unwrap_or(i32::MAX),
            ));
        }
        let descriptor = LocalMem(sd);
        let mut control = 0;
        let mut revision = 0;
        #[allow(unsafe_code, reason = "inspect SE_DACL_PROTECTED on target descriptor")]
        // SAFETY: sd is a live security descriptor returned by GetSecurityInfo.
        let ok = unsafe { GetSecurityDescriptorControl(sd, &raw mut control, &raw mut revision) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            descriptor,
            acl,
            present: control & windows_sys::Win32::Security::SE_DACL_PRESENT != 0,
            protected: control & SE_DACL_PROTECTED != 0,
        })
    }

    pub(super) fn bytes(&self) -> Option<&[u8]> {
        if self.acl.is_null() {
            return None;
        }
        #[allow(unsafe_code, reason = "compare the ACL bytes returned by Windows")]
        // SAFETY: the descriptor owns a valid ACL of AclSize bytes for the life of self.
        let bytes = unsafe {
            let len = usize::from((*self.acl.cast::<Acl>()).size);
            std::slice::from_raw_parts(self.acl.cast::<u8>(), len)
        };
        Some(bytes)
    }

    pub(super) fn read_replacement(file: &File) -> io::Result<Self> {
        let policy = Self::read(file)?;
        if !policy.present {
            return Err(io::Error::other("The destination did not report its DACL"));
        }
        Ok(policy)
    }

    fn flags(&self) -> u32 {
        DACL_SECURITY_INFORMATION
            | if self.protected {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            }
    }

    #[allow(
        unsafe_code,
        reason = "copy the exact descriptor without recalculating inheritance"
    )]
    pub(super) fn apply_replacement(&self, file: &File) -> io::Result<()> {
        // SAFETY: file has WRITE_DAC, and the descriptor remains live during the call.
        if unsafe {
            windows_sys::Win32::Security::SetKernelObjectSecurity(
                file.as_raw_handle(),
                self.flags(),
                self.descriptor.0,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let actual = Self::read_replacement(file)?;
        if actual.protected != self.protected || actual.bytes() != self.bytes() {
            return Err(io::Error::other(
                "Windows did not preserve the destination DACL",
            ));
        }
        Ok(())
    }

    fn apply(&self, staged: &File) -> io::Result<()> {
        #[allow(
            unsafe_code,
            reason = "copy the observed target DACL to the staged handle"
        )]
        // SAFETY: staged is live with WRITE_DAC and self holds the ACL's descriptor.
        let code = unsafe {
            SetSecurityInfo(
                staged.as_raw_handle(),
                SE_FILE_OBJECT,
                self.flags(),
                ptr::null_mut(),
                ptr::null_mut(),
                self.acl,
                ptr::null_mut(),
            )
        };
        if code != 0 {
            return Err(io::Error::from_raw_os_error(
                i32::try_from(code).unwrap_or(i32::MAX),
            ));
        }
        Ok(())
    }
}

fn set_information(
    file: &File,
    buffer: *const u8,
    len: u32,
    class: u32,
    path: &Path,
) -> Result<(), FsError> {
    let mut io = IoStatus::default();
    #[allow(
        unsafe_code,
        reason = "rename and disposition use fixed NT information classes"
    )]
    // SAFETY: the two internal callers supply the initialized record for
    // the information class and keep it live for the synchronous request.
    let status =
        unsafe { NtSetInformationFile(file.as_raw_handle(), &raw mut io, buffer, len, class) };
    if class == FILE_RENAME_INFORMATION_EX
        && matches!(
            status,
            STATUS_INVALID_PARAMETER | STATUS_NOT_SUPPORTED | STATUS_INVALID_INFO_CLASS
        )
    {
        return Err(cannot_replace(
            path,
            "filesystem does not support replacement with an open target handle",
        ));
    }
    check_status(status, path)
}

fn check_status(status: i32, path: &Path) -> Result<(), FsError> {
    if status >= 0 {
        return Ok(());
    }
    #[allow(unsafe_code, reason = "convert an NT status to its Win32 error")]
    // SAFETY: RtlNtStatusToDosError accepts an NTSTATUS value by value.
    let error = unsafe { RtlNtStatusToDosError(status) };
    Err(map_io(io::Error::from_raw_os_error(error), path))
}

struct DirectoryNames<'a> {
    dir: &'a File,
    path: &'a Path,
    buffer: Vec<u64>,
    offset: Option<usize>,
    restart: bool,
    done: bool,
}

impl<'a> DirectoryNames<'a> {
    fn new(dir: &'a File, path: &'a Path) -> Self {
        Self {
            dir,
            path,
            buffer: vec![0; 8192],
            offset: None,
            restart: true,
            done: false,
        }
    }
}

impl Iterator for DirectoryNames<'_> {
    type Item = Result<OsString, FsError>;

    fn next(&mut self) -> Option<Self::Item> {
        const NAME_LENGTH: usize = 60;
        const NAME: usize = 68;
        if self.done {
            return None;
        }
        let capacity = self.buffer.len() * size_of::<u64>();
        if self.offset.is_none() {
            let class = if std::mem::take(&mut self.restart) {
                FILE_FULL_DIR_RESTART_INFO
            } else {
                FILE_FULL_DIR_INFO
            };
            #[allow(
                unsafe_code,
                reason = "enumerate entries through the verified directory handle"
            )]
            // SAFETY: the buffer is writable, aligned and sized for the
            // directory-information records Windows returns.
            let found = unsafe {
                GetFileInformationByHandleEx(
                    self.dir.as_raw_handle(),
                    class,
                    self.buffer.as_mut_ptr().cast(),
                    u32::try_from(capacity).ok()?,
                )
            };
            if found == 0 {
                self.done = true;
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(ERROR_NO_MORE_FILES) {
                    return None;
                }
                return Some(Err(map_io(error, self.path)));
            }
        }
        let offset = self.offset.unwrap_or(0);
        let invalid = || FsError::Io("invalid Windows directory record".into());
        #[allow(
            unsafe_code,
            reason = "read the packed directory-information records as bytes"
        )]
        // SAFETY: every byte in the aligned backing buffer was initialized,
        // and it is borrowed immutably until we return the owned name.
        let bytes =
            unsafe { std::slice::from_raw_parts(self.buffer.as_ptr().cast::<u8>(), capacity) };
        let Some(record) = bytes.get(offset..) else {
            self.done = true;
            return Some(Err(invalid()));
        };
        let word = |at| {
            record
                .get(at..at + 4)
                .and_then(|raw| raw.try_into().ok())
                .map(u32::from_ne_bytes)
        };
        let next = word(0).and_then(|size| usize::try_from(size).ok());
        let name_len = word(NAME_LENGTH).and_then(|size| usize::try_from(size).ok());
        let (Some(next), Some(name_len)) = (next, name_len) else {
            self.done = true;
            return Some(Err(invalid()));
        };
        let Some(name) = record.get(NAME..).and_then(|space| space.get(..name_len)) else {
            self.done = true;
            return Some(Err(invalid()));
        };
        if name_len % 2 != 0 || (next != 0 && (next < NAME + name_len || next >= record.len())) {
            self.done = true;
            return Some(Err(invalid()));
        }
        self.offset = (next != 0).then_some(offset + next);
        let wide: Vec<_> = name
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_ne_bytes)
            .collect();
        Some(Ok(OsString::from_wide(&wide)))
    }
}

fn final_path(file: &File) -> io::Result<PathBuf> {
    let mut buffer = vec![0; 512];
    loop {
        let bound = u32::try_from(buffer.len()).map_err(io::Error::other)?;
        #[allow(
            unsafe_code,
            reason = "resolve the verified handle to its canonical Windows path"
        )]
        // SAFETY: the handle is live and the buffer has the stated capacity in UTF-16 units.
        let len = unsafe {
            GetFinalPathNameByHandleW(file.as_raw_handle(), buffer.as_mut_ptr(), bound, 0)
        };
        if len == 0 {
            return Err(io::Error::last_os_error());
        }
        if len < bound {
            buffer.truncate(len as usize);
            return Ok(PathBuf::from(OsString::from_wide(&buffer)));
        }
        buffer.resize(len as usize, 0);
    }
}

fn normal_path(path: &Path) -> PathBuf {
    let name = path.as_os_str().to_string_lossy();
    if let Some(rest) = name.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    PathBuf::from(
        name.strip_prefix(r"\\?\")
            .map_or_else(|| path.as_os_str(), OsStr::new),
    )
}

#[cfg(test)]
thread_local! {
    static BEFORE_POST_APPLY_VERIFY: RefCell<Option<Box<dyn FnOnce()>>> =
        const { RefCell::new(None) };
}

#[cfg(test)]
pub(crate) mod tests {
    use std::io::Write as _;

    const PUBLISH_FILE: RenameMode = RenameMode::PublishReplace(PublishTarget {
        kind: EntryKind::File,
        mode: None,
    });

    use super::*;

    pub(crate) fn git_test_link_count(path: &Path) -> u32 {
        handle_information(&File::open(path).unwrap())
            .unwrap()
            .number_of_links
    }

    #[test]
    fn normal_path_strips_verbatim_prefixes() {
        assert_eq!(
            normal_path(Path::new(r"\\?\C:\Users\dev\proj")),
            PathBuf::from(r"C:\Users\dev\proj")
        );
        assert_eq!(
            normal_path(Path::new(r"\\?\UNC\server\share\proj")),
            PathBuf::from(r"\\server\share\proj")
        );
        assert_eq!(
            normal_path(Path::new(r"C:\Users\dev\proj")),
            PathBuf::from(r"C:\Users\dev\proj")
        );
    }

    #[test]
    fn bound_root_accepts_canonical_and_case_variant_subdirs() {
        let base = std::env::temp_dir().join(format!("tauminus-win-case-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let sub = base.join("Src");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join("main.rs"), "fn main() {}").unwrap();

        let root = Root::open(base.clone()).unwrap();
        let canonical_no_prefix = normal_path(&root.canonical);
        let case_variant = canonical_no_prefix.join("src").join("main.rs");
        let located = root.locate(&case_variant).unwrap();
        assert_eq!(located.lstat().unwrap().entry.kind, EntryKind::File);

        drop(located);
        drop(root);
        let _ = fs::remove_dir_all(&base);
    }

    fn is_dacl_protected(file: &File) -> bool {
        let mut sd: *mut std::ffi::c_void = ptr::null_mut();
        #[allow(
            unsafe_code,
            reason = "inspect DACL protection flag in Windows ACL test"
        )]
        // SAFETY: file is an open handle with READ_CONTROL.
        let code = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut sd,
            )
        };
        assert_eq!(code, 0, "GetSecurityInfo failed: {code}");
        let _guard = LocalMem(sd);
        let mut control = 0_u16;
        let mut revision = 0_u32;
        #[allow(unsafe_code, reason = "read control bits in Windows ACL test")]
        // SAFETY: sd is a valid security descriptor from GetSecurityInfo.
        let ok = unsafe { GetSecurityDescriptorControl(sd, &raw mut control, &raw mut revision) };
        assert_ne!(ok, 0);
        control & SE_DACL_PROTECTED != 0
    }

    #[allow(
        unsafe_code,
        reason = "Windows ACL test fixtures use security descriptors"
    )]
    pub(crate) fn set_test_dacl(path: &Path, sddl: &str) {
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn GetSecurityDescriptorDacl(
                sd: *const std::ffi::c_void,
                present: *mut i32,
                dacl: *mut *mut std::ffi::c_void,
                defaulted: *mut i32,
            ) -> i32;
        }

        let file = OpenOptions::new()
            .access_mode(READ_CONTROL | WRITE_DAC)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .unwrap();
        let sd = security_descriptor(sddl, path).unwrap();
        let mut present = 0;
        let mut dacl = ptr::null_mut();
        let mut defaulted = 0;
        // SAFETY: sd is alive and the out-pointers refer to writable storage.
        let ok = unsafe {
            GetSecurityDescriptorDacl(sd.0, &raw mut present, &raw mut dacl, &raw mut defaulted)
        };
        assert_ne!(ok, 0);
        assert_ne!(present, 0);
        // SAFETY: file is open with WRITE_DAC and dacl points inside the live descriptor.
        let code = unsafe {
            SetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                dacl,
                ptr::null_mut(),
            )
        };
        assert_eq!(
            code,
            0,
            "SetSecurityInfo failed for {}: {code}",
            path.display()
        );
    }

    #[allow(unsafe_code, reason = "read a Windows ACL as SDDL for assertions")]
    pub(crate) fn git_test_dacl(path: &Path) -> String {
        #[link(name = "advapi32")]
        unsafe extern "system" {
            fn ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd: *const std::ffi::c_void,
                revision: u32,
                information: u32,
                sddl: *mut *mut u16,
                length: *mut u32,
            ) -> i32;
        }
        let file = OpenOptions::new()
            .access_mode(READ_CONTROL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
            .unwrap();
        let mut sd = ptr::null_mut();
        // SAFETY: the handle has READ_CONTROL and the descriptor out-parameter is writable.
        let code = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &raw mut sd,
            )
        };
        assert_eq!(code, 0);
        let _descriptor = LocalMem(sd);
        let mut sddl = ptr::null_mut();
        let mut length = 0;
        // SAFETY: sd is live and both out-parameters are writable.
        let ok = unsafe {
            ConvertSecurityDescriptorToStringSecurityDescriptorW(
                sd,
                SDDL_REVISION_1,
                DACL_SECURITY_INFORMATION,
                &raw mut sddl,
                &raw mut length,
            )
        };
        assert_ne!(ok, 0);
        let _sddl = LocalMem(sddl.cast());
        // SAFETY: the API allocates length UTF-16 units including the terminator.
        String::from_utf16(unsafe { std::slice::from_raw_parts(sddl, length as usize - 1) })
            .unwrap()
    }

    #[test]
    fn both_replacement_modes_refuse_a_hard_linked_target() {
        let base = super::super::tests::temp_dir("windows-hard-links");
        let root = Root::open(base.clone()).unwrap();
        let source = root.locate(&base.join("source")).unwrap();
        let target = root.locate(&base.join("target")).unwrap();
        let stage = source.create(true).unwrap();
        fs::write(target.path(), b"original").unwrap();
        fs::hard_link(target.path(), base.join("alias")).unwrap();
        assert!(matches!(
            source.rename(&target, RenameMode::Replace),
            Err(FsError::CannotReplace { .. })
        ));
        assert!(matches!(
            target.publish_stage(&stage, PUBLISH_FILE),
            Err(FsError::CannotReplace { .. })
        ));
        assert_eq!(fs::read(target.path()).unwrap(), b"original");
        let source_owner = OwnerGroup::read(&stage).unwrap();
        let target_owner = OwnerGroup::read(&target.open_publish_target().unwrap()).unwrap();
        assert!(source_owner.matches(&target_owner));
        drop(stage);
        drop(source);
        drop(target);
        drop(root);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn publish_refuses_a_replaced_destination_before_commit() {
        assert_publish_refuses_target_change(
            "replaced",
            |target, protected| {
                let retired = target.with_file_name("retired.txt");
                fs::rename(target, &retired).unwrap();
                fs::write(target, b"new destination").unwrap();
                set_test_dacl(target, protected);
            },
            b"new destination",
            false,
        );
    }

    #[test]
    fn publish_refuses_a_dacl_tightened_before_commit() {
        assert_publish_refuses_target_change("tightened", set_test_dacl, b"original", false);
    }

    #[test]
    fn late_target_dacl_change_after_stage_apply_is_rejected_and_rolled_back() {
        assert_publish_refuses_target_change("post-apply", set_test_dacl, b"original", true);
    }

    #[test]
    fn publish_verification_accepts_a_non_ascii_case_variant() {
        let base =
            std::env::temp_dir().join(format!("tauminus-win-publish-case-{}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let root = Root::open(base.clone()).unwrap();
        let original = root.locate(&base.join("café.txt")).unwrap();
        drop(original.create(false).unwrap());

        let held = original.open_publish_target().unwrap();
        let info = handle_information(&held).unwrap();
        let dacl = Dacl::read(&held).unwrap();
        let alias = root.locate(&base.join("CAFÉ.TXT")).unwrap();
        assert!(!same_windows_path(
            &final_path(&held).unwrap(),
            alias.path()
        ));
        alias
            .verify_publish_target(
                &held,
                info.identity(),
                EntryKind::File,
                Some(&dacl),
                &OwnerGroup::read(&held).unwrap(),
            )
            .unwrap();

        drop(alias);
        drop(held);
        drop(original);
        drop(root);
        fs::remove_dir_all(base).unwrap();
    }

    fn assert_publish_refuses_target_change(
        label: &str,
        change: impl FnOnce(&Path, &str) + 'static,
        expected: &[u8],
        after_apply: bool,
    ) {
        let base = std::env::temp_dir().join(format!(
            "tauminus-win-publish-{label}-{}",
            std::process::id()
        ));
        fs::create_dir_all(&base).unwrap();
        let root = Root::open(base.clone()).unwrap();
        let target = root.locate(&base.join("target.txt")).unwrap();
        let staged = root.locate(&base.join("staged.txt")).unwrap();
        target
            .create(false)
            .unwrap()
            .write_all(b"original")
            .unwrap();
        let mut stage_file = staged.create(true).unwrap();
        stage_file.write_all(b"staged").unwrap();

        let sid = current_user_sid(&base).unwrap();
        let protected = format!("D:P(A;;FA;;;{sid})");
        let target_handle = target
            .open(READ_CONTROL | WRITE_DAC, FILE_OPEN, 0, FILE_SHARE_ALL)
            .unwrap();
        let mut original = Dacl::read(&target_handle).unwrap();
        original.protected = false;
        original.apply(&target_handle).unwrap();
        assert!(!Dacl::read(&target_handle).unwrap().protected);
        drop(target_handle);
        let private = Dacl::read(&stage_file).unwrap();
        assert!(private.protected);
        let RenameMode::PublishReplace(expected_target) = PUBLISH_FILE else {
            unreachable!()
        };
        let before = if after_apply {
            let target_path = target.path().to_owned();
            let stage_for_hook = stage_file.try_clone().unwrap();
            BEFORE_POST_APPLY_VERIFY.with(|hook| {
                hook.replace(Some(Box::new(move || {
                    assert!(!Dacl::read(&stage_for_hook).unwrap().protected);
                    change(&target_path, &protected);
                })));
            });
            None
        } else {
            Some((change, protected))
        };
        let result = target.publish(&stage_file, expected_target, || {
            if let Some((change, protected)) = before {
                change(target.path(), &protected);
            }
        });
        assert!(
            BEFORE_POST_APPLY_VERIFY.with(|hook| hook.take().is_none()),
            "{result:?}"
        );
        let current = Dacl::read(&stage_file).unwrap();
        assert_eq!(private.protected, current.protected);
        assert_eq!(private.bytes(), current.bytes());
        discard_stage(&stage_file, staged.path()).unwrap();
        drop(stage_file);
        assert!(
            matches!(result, Err(FsError::CannotReplace { .. })),
            "{result:?}"
        );
        assert!(matches!(staged.lstat(), Err(FsError::NotFound(_))));
        assert_eq!(fs::read(target.path()).unwrap(), expected);
        assert!(is_dacl_protected(
            &target
                .open(READ_CONTROL, FILE_OPEN, 0, FILE_SHARE_ALL)
                .unwrap()
        ));
        drop(staged);
        drop(target);
        drop(root);
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn failed_publish_removes_stage_after_dacl_denies_delete() {
        let base =
            std::env::temp_dir().join(format!("tauminus-win-publish-acl-{}", std::process::id()));
        let sub = base.join("sub");
        fs::create_dir_all(&sub).unwrap();
        let target_path = sub.join("target.txt");
        fs::write(&target_path, b"original").unwrap();

        let sid = current_user_sid(&base).unwrap();
        set_test_dacl(
            &target_path,
            &format!("D:P(D;;SD;;;{sid})(A;;GRGWRCWD;;;{sid})"),
        );
        // Generic directory rights permit staging and traversal without FILE_DELETE_CHILD.
        set_test_dacl(&sub, &format!("D:P(A;;GRGWGXRCWD;;;{sid})"));
        let locked_target = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(&target_path)
            .unwrap();

        let root = Root::open(base.clone()).unwrap();
        let sub = normal_path(&root.canonical).join("sub");
        let target = root.locate(&sub.join("target.txt")).unwrap();
        let staged = root.locate(&sub.join("staged.txt")).unwrap();
        let mut stage_file = staged.create(true).unwrap();
        stage_file.write_all(b"replacement").unwrap();
        let private = Dacl::read(&stage_file).unwrap();
        let result = target.publish_stage(&stage_file, PUBLISH_FILE);
        let after = Dacl::read(&stage_file).unwrap();
        let restored_private =
            after.protected == private.protected && after.bytes() == private.bytes();
        discard_stage(&stage_file, staged.path()).unwrap();
        drop(stage_file);
        let stage_stat = staged.lstat();
        let target_bytes = fs::read(&target_path);
        drop(locked_target);

        // Restore deletion rights before checking the results so a regression can clean up too.
        let permissive = format!("D:P(A;;FA;;;{sid})");
        if stage_stat.is_ok() {
            set_test_dacl(staged.path(), &permissive);
        }
        set_test_dacl(&target_path, &permissive);
        set_test_dacl(&sub, &permissive);
        drop(staged);
        drop(target);
        drop(root);
        fs::remove_dir_all(&base).unwrap();

        assert!(result.is_err());
        assert!(
            restored_private,
            "the failed rename changed the staged DACL"
        );
        assert!(
            matches!(stage_stat, Err(FsError::NotFound(_))),
            "staged file remains: {stage_stat:?}"
        );
        assert_eq!(target_bytes.unwrap(), b"original");
    }

    #[test]
    fn failed_ordinary_replace_keeps_source_dacl_protected() {
        let base =
            std::env::temp_dir().join(format!("tauminus-win-rename-acl-{}", std::process::id()));
        fs::create_dir_all(&base).unwrap();
        let root = Root::open(base.clone()).unwrap();
        let dir = normal_path(&root.canonical);
        let source = root.locate(&dir.join("source.txt")).unwrap();
        let target = root.locate(&dir.join("target.txt")).unwrap();

        drop(source.create(true).unwrap());
        drop(target.create(false).unwrap());
        let locked_target = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(target.path())
            .unwrap();
        let open_source = || {
            source
                .open(
                    READ_CONTROL,
                    FILE_OPEN,
                    FILE_NON_DIRECTORY_FILE,
                    FILE_SHARE_ALL,
                )
                .unwrap()
        };
        assert!(!is_dacl_protected(&locked_target));
        assert!(is_dacl_protected(&open_source()));
        assert!(source.rename(&target, RenameMode::Replace).is_err());
        assert!(is_dacl_protected(&open_source()));

        drop(locked_target);
        drop(target);
        drop(source);
        drop(root);
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn staged_create_is_protected_and_replace_preserves_target_dacl() {
        let base = std::env::temp_dir().join(format!("tauminus-win-acl-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let root = Root::open(base.clone()).unwrap();
        let dir_path = normal_path(&root.canonical);

        // 1. A staged file is created with a protected DACL (does not inherit parent ACL).
        let stage_path = dir_path.join(".secret.tauminus-save-1");
        let staged = root.locate(&stage_path).unwrap();
        let staged_file = staged.create(true).unwrap();
        drop(staged_file);
        let staged_ro = staged
            .open(
                READ_CONTROL,
                FILE_OPEN,
                FILE_NON_DIRECTORY_FILE,
                FILE_SHARE_ALL,
            )
            .unwrap();
        assert!(
            is_dacl_protected(&staged_ro),
            "staged file must have a protected DACL"
        );
        drop(staged_ro);

        // 2. Read the target's protected DACL before replacing it.
        let target_path = dir_path.join("secret.txt");
        let target = root.locate(&target_path).unwrap();
        drop(target.create(true).unwrap());
        let original_dacl = Dacl::read(&target.open_publish_target().unwrap()).unwrap();
        assert!(original_dacl.protected);
        assert!(original_dacl.bytes().is_some());

        let next_stage_path = dir_path.join(".secret.tauminus-save-2");
        let next_stage = root.locate(&next_stage_path).unwrap();
        let next_stage_file = next_stage.create(true).unwrap();
        target
            .publish_stage(&next_stage_file, PUBLISH_FILE)
            .unwrap();
        drop(next_stage_file);
        let published_dacl = Dacl::read(&target.open_publish_target().unwrap()).unwrap();
        assert_eq!(published_dacl.protected, original_dacl.protected);
        assert_eq!(published_dacl.bytes(), original_dacl.bytes());

        drop(next_stage);
        drop(target);
        drop(staged);
        drop(root);
        let _ = fs::remove_dir_all(&base);
    }
}
