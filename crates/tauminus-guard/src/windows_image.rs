// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Pin an on-disk Windows executable and its directory chain for as long as it
//! can be started by name. The expected digest comes from the producer.
use std::fmt::Write as _;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::io::AsRawHandle as _;
use std::path::{Component, Path, PathBuf, Prefix};

use sha2::{Digest as _, Sha256};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_TAG_INFO,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_LIST_DIRECTORY,
    FILE_READ_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, FileAttributeTagInfo, GetDriveTypeW,
    GetFileInformationByHandleEx, READ_CONTROL,
};

use windows_sys::Win32::System::SystemServices::IO_REPARSE_TAG_MOUNT_POINT;
use windows_sys::Win32::System::WindowsProgramming::{
    DRIVE_CDROM, DRIVE_FIXED, DRIVE_RAMDISK, DRIVE_REMOVABLE,
};

/// The OS denies replacement of these directory entries and writes to the image.
#[derive(Debug)]
pub struct PinnedImage {
    path: PathBuf,
    _file: File,
    _parents: Vec<File>,
}

pub(crate) fn local_disk(path: &Path) -> bool {
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return false;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    if !matches!(parts.next(), Some(Component::RootDir))
        || !parts.all(|c| matches!(c, Component::Normal(n) if n.to_str().is_some_and(|s| !s.contains([':', '/']) && !s.ends_with([' ', '.']))))
    {
        return false;
    }
    let root = [u16::from(letter), u16::from(b':'), u16::from(b'\\'), 0];
    #[allow(
        unsafe_code,
        reason = "the Windows drive table distinguishes mapped network drives from local volumes"
    )]
    // SAFETY: GetDriveTypeW only reads the NUL-terminated root during this call.
    let kind = unsafe { GetDriveTypeW(root.as_ptr()) };
    matches!(
        kind,
        DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_RAMDISK | DRIVE_CDROM
    )
}

pub(crate) fn pin_directories(directory: &Path) -> io::Result<Vec<File>> {
    if !local_disk(directory) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut chain = directory.ancestors().collect::<Vec<_>>();
    chain.reverse();
    let mut pins = Vec::new();
    for part in chain {
        let file = OpenOptions::new()
            .access_mode(FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES | READ_CONTROL)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(part)?;
        let meta = file.metadata()?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        pins.push(file);
    }
    Ok(pins)
}

pub(crate) fn junction_target(path: &Path) -> io::Result<PathBuf> {
    // Keep the junction itself immutable between checking its type and reading its target.
    let _parents = pin_directories(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let link = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(FILE_SHARE_READ)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)?;
    let mut tag = FILE_ATTRIBUTE_TAG_INFO::default();
    #[allow(unsafe_code, reason = "query the reparse tag on the open link handle")]
    // SAFETY: the handle stays live and the output buffer has the size and alignment of FILE_ATTRIBUTE_TAG_INFO.
    let ok = unsafe {
        GetFileInformationByHandleEx(
            link.as_raw_handle(),
            FileAttributeTagInfo,
            std::ptr::from_mut(&mut tag).cast(),
            u32::try_from(size_of::<FILE_ATTRIBUTE_TAG_INFO>()).map_err(io::Error::other)?,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if tag.FileAttributes & FILE_ATTRIBUTE_DIRECTORY == 0
        || tag.ReparseTag != IO_REPARSE_TAG_MOUNT_POINT
    {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let target = fs::read_link(path)?;
    if !local_disk(&target) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(target)
}

impl PinnedImage {
    /// Open a regular image on a local drive without traversing reparse points,
    /// deny write/delete sharing, and hash the file read through that handle.
    ///
    /// # Errors
    /// Returns an error for an inaccessible, mutable, oversized or unexpected image.
    pub fn verify(path: &Path, digest: &str, limit: u64) -> io::Result<Self> {
        if !local_disk(path) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let parents = pin_directories(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        let meta = file.metadata()?;
        if !meta.is_file()
            || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
            || meta.len() == 0
            || meta.len() > limit
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let mut hash = Sha256::new();
        let mut chunk = vec![0_u8; 64 * 1024];
        loop {
            let n = file.read(&mut chunk)?;
            if n == 0 {
                break;
            }
            hash.update(&chunk[..n]);
        }
        let mut actual = String::with_capacity(64);
        for byte in hash.finalize() {
            write!(actual, "{byte:02x}").map_err(io::Error::other)?;
        }
        if !actual.eq_ignore_ascii_case(digest) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(Self {
            path: path.to_owned(),
            _file: file,
            _parents: parents,
        })
    }
    /// The exact, still-pinned path passed to `CreateProcess`.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn image_must_match_its_pin_and_stays_immutable_through_launch() {
        let mut nonce = [0; 8];
        getrandom::fill(&mut nonce).unwrap();
        let root =
            std::env::temp_dir().join(format!("tauminus-image-{:016x}", u64::from_le_bytes(nonce)));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("fixture.exe");
        std::fs::write(&path, b"abc").unwrap();
        let digest = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(PinnedImage::verify(&path, &"0".repeat(64), 100).is_err());
        let image = PinnedImage::verify(&path, digest, 100).unwrap();
        assert_eq!(image.path(), path);
        assert!(std::fs::write(&path, b"changed").is_err());
        assert!(std::fs::rename(&path, root.join("moved")).is_err());
        drop(image);
        std::fs::write(&path, b"changed").unwrap();
        assert!(PinnedImage::verify(&path, digest, 100).is_err());
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir(root).unwrap();
    }
}
