// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::File;
use std::io;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::cloud) struct DirectoryId {
    volume: u64,
    file: [u8; 16],
}

impl DirectoryId {
    // A path-only reservation can still own a directory that moved, even if a
    // replacement exists at the saved path. Only distinct known IDs exclude it.
    pub(in crate::cloud) fn may_match(saved: Option<&Self>, approved: Option<&Self>) -> bool {
        !matches!((saved, approved), (Some(old), Some(current)) if old != current)
    }

    fn new(volume: u64, file: [u8; 16]) -> io::Result<Self> {
        if volume == 0 || file == [0; 16] {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "The filesystem did not identify the checkout directory.",
            ));
        }
        Ok(Self { volume, file })
    }
}

#[derive(Debug, PartialEq, Eq)]
enum DirectoryIdentity {
    File(DirectoryId),
    #[cfg(windows)]
    LockedPath(std::ffi::OsString),
}

#[derive(Debug)]
pub(super) struct HeldDirectory {
    id: DirectoryIdentity,
    // Keep the ID allocated, or keep the named directory locked, for the duration of approval.
    handle: File,
}

impl PartialEq for HeldDirectory {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for HeldDirectory {}

impl HeldDirectory {
    #[cfg_attr(
        not(windows),
        expect(
            clippy::unnecessary_wraps,
            reason = "Only Windows has locked-path directories without a persistent ID"
        )
    )]
    pub(super) fn persistent_id(&self) -> Option<DirectoryId> {
        match &self.id {
            DirectoryIdentity::File(id) => Some(id.clone()),
            #[cfg(windows)]
            DirectoryIdentity::LockedPath(_) => None,
        }
    }

    // The established wire hash uses a 64-bit file index; the local claim
    // uses the full native ID. Read both from the same approved directory.
    #[cfg(unix)]
    pub(super) fn legacy_id(&self) -> io::Result<tauminus_app::ports::DirIdentity> {
        use std::os::unix::fs::MetadataExt as _;
        let meta = self.handle.metadata()?;
        Ok(tauminus_app::ports::DirIdentity {
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    #[cfg(windows)]
    #[allow(
        unsafe_code,
        reason = "Read the original managed checkout wire identity from the held file handle"
    )]
    pub(super) fn legacy_id(&self) -> io::Result<tauminus_app::ports::DirIdentity> {
        use std::os::windows::io::AsRawHandle as _;
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: The handle belongs to self and info is a valid output buffer.
        if unsafe { GetFileInformationByHandle(self.handle.as_raw_handle(), &raw mut info) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(tauminus_app::ports::DirIdentity {
            device: u64::from(info.dwVolumeSerialNumber),
            inode: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        })
    }

    #[cfg(unix)]
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
        let handle = File::options()
            .read(true)
            .custom_flags(nix::libc::O_DIRECTORY)
            .open(path)?;
        let metadata = handle.metadata()?;
        let id = DirectoryId::new(metadata.dev(), u128::from(metadata.ino()).to_le_bytes())?;
        Ok(Self {
            id: DirectoryIdentity::File(id),
            handle,
        })
    }

    #[cfg(windows)]
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        Self::open_windows(path, Self::open_by_id)
    }

    #[cfg(windows)]
    fn open_windows(
        path: &Path,
        by_id: impl FnOnce(&File) -> io::Result<Self>,
    ) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt as _;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, FILE_TRAVERSE,
        };
        let open = |access, share| -> io::Result<File> {
            let handle = File::options()
                .access_mode(access)
                .share_mode(share)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(path)?;
            if !handle.metadata()?.is_dir() {
                return Err(io::Error::other(
                    "The selected checkout path is not a directory.",
                ));
            }
            Ok(handle)
        };
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let named = open(FILE_READ_ATTRIBUTES, share | FILE_SHARE_DELETE)?;
        match by_id(&named) {
            Err(error) if id_unsupported(&error) => {}
            result => return result,
        }

        // Attribute-only opens do not enforce sharing. Traversal access makes delete denial effective.
        let handle = open(FILE_READ_ATTRIBUTES | FILE_TRAVERSE, share)?;
        Ok(Self {
            id: DirectoryIdentity::LockedPath(locked_volume_path(&handle)?),
            handle,
        })
    }

    #[cfg(all(test, windows))]
    pub(super) fn open_without_file_ids(path: &Path) -> io::Result<Self> {
        use windows_sys::Win32::Foundation::ERROR_CALL_NOT_IMPLEMENTED;
        Self::open_windows(path, |_| {
            Err(io::Error::from_raw_os_error(
                i32::try_from(ERROR_CALL_NOT_IMPLEMENTED).unwrap(),
            ))
        })
    }

    #[cfg(windows)]
    #[allow(
        unsafe_code,
        reason = "OpenFileById returns an owned handle to the named directory"
    )]
    fn open_by_id(named: &File) -> io::Result<Self> {
        use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            ExtendedFileIdType, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_128, FILE_ID_DESCRIPTOR,
            FILE_ID_DESCRIPTOR_0, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, OpenFileById,
        };
        let id = windows_id(named)?;
        // A handle opened by name blocks renaming ancestor directories even with delete sharing.
        let descriptor = FILE_ID_DESCRIPTOR {
            dwSize: u32::try_from(size_of::<FILE_ID_DESCRIPTOR>())
                .expect("descriptor fits a DWORD"),
            Type: ExtendedFileIdType,
            Anonymous: FILE_ID_DESCRIPTOR_0 {
                ExtendedFileId: FILE_ID_128 {
                    Identifier: id.file,
                },
            },
        };
        // SAFETY: The named directory pins the ID on this volume for the duration of the call.
        let raw = unsafe {
            OpenFileById(
                named.as_raw_handle(),
                &raw const descriptor,
                FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                std::ptr::null(),
                FILE_FLAG_BACKUP_SEMANTICS,
            )
        };
        if raw == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: OpenFileById returned a new valid handle owned by this function.
        let handle = unsafe { File::from_raw_handle(raw) };
        if windows_id(&handle)? != id {
            return Err(io::Error::other("The checkout directory identity changed."));
        }
        Ok(Self {
            id: DirectoryIdentity::File(id),
            handle,
        })
    }
}

#[cfg(windows)]
fn id_unsupported(error: &io::Error) -> bool {
    use windows_sys::Win32::Foundation::{
        ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION, ERROR_INVALID_LEVEL,
        ERROR_INVALID_PARAMETER, ERROR_NOT_SUPPORTED,
    };
    error.kind() == io::ErrorKind::Unsupported
        || matches!(
            error
                .raw_os_error()
                .and_then(|code| u32::try_from(code).ok()),
            Some(
                ERROR_INVALID_FUNCTION
                    | ERROR_NOT_SUPPORTED
                    | ERROR_INVALID_PARAMETER
                    | ERROR_CALL_NOT_IMPLEMENTED
                    | ERROR_INVALID_LEVEL
            )
        )
}

#[cfg(windows)]
fn locked_volume_path(handle: &File) -> io::Result<std::ffi::OsString> {
    use std::ffi::OsString;
    use std::os::windows::{ffi::OsStringExt as _, io::AsRawHandle as _};
    use windows_sys::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, VOLUME_NAME_GUID};

    // The volume GUID and resolved components distinguish remapped drive letters and junctions.
    let mut buffer = vec![0; 260];
    loop {
        let capacity = u32::try_from(buffer.len()).map_err(io::Error::other)?;
        #[allow(
            unsafe_code,
            reason = "read the resolved volume path from the locked directory handle"
        )]
        // SAFETY: The handle is live and the buffer contains capacity writable UTF-16 units.
        let written = unsafe {
            GetFinalPathNameByHandleW(
                handle.as_raw_handle(),
                buffer.as_mut_ptr(),
                capacity,
                VOLUME_NAME_GUID,
            )
        };
        if written == 0 {
            return Err(io::Error::last_os_error());
        }
        if written < capacity {
            return Ok(OsString::from_wide(&buffer[..written as usize]));
        }
        buffer.resize(written as usize, 0);
    }
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "Windows exposes the complete 128-bit file ID through FileIdInfo"
)]
fn windows_id(handle: &File) -> io::Result<DirectoryId> {
    use std::os::windows::io::AsRawHandle as _;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };
    let mut info = FILE_ID_INFO::default();
    // SAFETY: The live handle and writable FILE_ID_INFO buffer cover the entire call.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            handle.as_raw_handle(),
            FileIdInfo,
            (&raw mut info).cast(),
            u32::try_from(size_of::<FILE_ID_INFO>()).expect("file ID info fits a DWORD"),
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    DirectoryId::new(info.VolumeSerialNumber, info.FileId.Identifier)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn held_checkout_handles_distinguish_or_block_replacement() {
        check_held_checkout(HeldDirectory::open);
        #[cfg(windows)]
        check_held_checkout(HeldDirectory::open_without_file_ids);
    }

    fn check_held_checkout(open: fn(&Path) -> io::Result<HeldDirectory>) {
        let temp = tempfile::tempdir().unwrap();
        let original = temp.path().join("selected");
        let moved = temp.path().join("moved");
        let git = original.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        let held = open(&original).unwrap();
        let held_git = open(&git).unwrap();
        let rename = std::fs::rename(&original, &moved);
        #[cfg(windows)]
        if matches!(held.id, DirectoryIdentity::LockedPath(_))
            || matches!(held_git.id, DirectoryIdentity::LockedPath(_))
        {
            let error = rename.unwrap_err();
            assert!(matches!(error.raw_os_error(), Some(5 | 32)), "{error}");
            drop((held, held_git));
            std::fs::rename(&original, &moved).unwrap();
            return;
        }
        rename.unwrap();
        std::fs::create_dir(&original).unwrap();
        assert_eq!(held, open(&moved).unwrap());
        assert_eq!(held_git, open(&moved.join(".git")).unwrap());
        assert_ne!(held, open(&original).unwrap());
    }

    #[test]
    fn directory_ids_require_the_volume_and_all_file_id_bytes() {
        let file = 1_u128.to_le_bytes();
        let mut other = file;
        other[15] = 1;
        let id = DirectoryId::new(1, file).unwrap();
        assert_ne!(id, DirectoryId::new(1, other).unwrap());
        assert_ne!(id, DirectoryId::new(1 + (1_u64 << 32), file).unwrap());
        assert!(DirectoryId::new(0, file).is_err());
        assert!(DirectoryId::new(1, [0; 16]).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn a_volume_without_file_ids_keeps_checkout_and_git_names_locked_during_consent() {
        let temp = tempfile::tempdir().unwrap();
        let checkout = temp.path().join("checkout");
        let common = temp.path().join("repo.git");
        let admin = common.join("worktrees").join("one");
        let replacement = temp.path().join("replacement");
        std::fs::create_dir(&checkout).unwrap();
        std::fs::create_dir_all(&admin).unwrap();
        std::fs::create_dir(&replacement).unwrap();
        let paths = [&checkout, &admin, &common];
        let resolve = || paths.map(|path| HeldDirectory::open_without_file_ids(path).unwrap());
        let approved = resolve();
        assert_eq!(approved, resolve());
        assert_ne!(
            approved[0],
            HeldDirectory::open_without_file_ids(&replacement).unwrap()
        );
        for path in paths {
            let error = std::fs::rename(path, temp.path().join("moved")).unwrap_err();
            assert!(matches!(error.raw_os_error(), Some(5 | 32)), "{error}");
        }
        assert_eq!(approved, resolve());
        drop(approved);
        std::fs::rename(&checkout, temp.path().join("moved")).unwrap();
        std::fs::rename(replacement, &checkout).unwrap();
        assert_eq!(resolve(), resolve());
    }

    #[cfg(windows)]
    #[test]
    fn an_ordinary_identity_error_does_not_select_the_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let error = HeldDirectory::open_windows(temp.path(), |_| {
            Err(io::ErrorKind::PermissionDenied.into())
        })
        .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    }
}
