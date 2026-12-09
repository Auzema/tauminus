// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::File;
use std::io;
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
struct DirectoryId {
    volume: u64,
    file: [u8; 16],
}

impl DirectoryId {
    fn new(volume: u64, file: [u8; 16]) -> io::Result<Self> {
        if volume == 0 || file == [0; 16] {
            return Err(io::Error::other(
                "The filesystem did not identify the checkout directory.",
            ));
        }
        Ok(Self { volume, file })
    }
}

#[derive(Debug)]
pub(super) struct HeldDirectory {
    id: DirectoryId,
    // Keeping the directory open prevents its ID from being recycled during approval.
    _handle: File,
}

impl PartialEq for HeldDirectory {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
    }
}

impl Eq for HeldDirectory {}

impl HeldDirectory {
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
            id,
            _handle: handle,
        })
    }

    #[cfg(windows)]
    #[allow(
        unsafe_code,
        reason = "OpenFileById returns an owned handle to the named directory"
    )]
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        use std::os::windows::fs::OpenOptionsExt as _;
        use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
        use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows_sys::Win32::Storage::FileSystem::{
            ExtendedFileIdType, FILE_FLAG_BACKUP_SEMANTICS, FILE_ID_128, FILE_ID_DESCRIPTOR,
            FILE_ID_DESCRIPTOR_0, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ,
            FILE_SHARE_WRITE, OpenFileById,
        };
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let named = File::options()
            .access_mode(FILE_READ_ATTRIBUTES)
            .share_mode(share)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?;
        if !named.metadata()?.is_dir() {
            return Err(io::Error::other(
                "The selected checkout path is not a directory.",
            ));
        }
        let id = windows_id(&named)?;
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
                share,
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
            id,
            _handle: handle,
        })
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
    fn a_held_directory_can_be_renamed_and_differs_from_its_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let original = temp.path().join("selected");
        let moved = temp.path().join("moved");
        let git = original.join(".git");
        std::fs::create_dir_all(&git).unwrap();
        let held = HeldDirectory::open(&original).unwrap();
        let held_git = HeldDirectory::open(&git).unwrap();
        std::fs::rename(&original, &moved).unwrap();
        std::fs::create_dir(&original).unwrap();
        assert_eq!(held, HeldDirectory::open(&moved).unwrap());
        assert_eq!(held_git, HeldDirectory::open(&moved.join(".git")).unwrap());
        assert_ne!(held, HeldDirectory::open(&original).unwrap());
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
}
