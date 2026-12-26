// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::File;
use std::io;
use std::os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _};
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Storage::FileSystem::{
    FILE_READ_ATTRIBUTES, GetVolumeInformationByHandleW, READ_CONTROL, WRITE_DAC,
};
use windows_sys::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;

use super::super::platform::Dacl;

#[allow(
    unsafe_code,
    reason = "query the volume's persistent ACL support on the captured file"
)]
pub(super) fn preserve_dacl(original: &Path, replacement: &Path) -> io::Result<()> {
    let original = File::options()
        .access_mode(FILE_READ_ATTRIBUTES | READ_CONTROL)
        .open(original)?;
    let mut flags = 0;
    // SAFETY: the handle is live and only the filesystem flags output is requested.
    if unsafe {
        GetVolumeInformationByHandleW(
            original.as_raw_handle(),
            ptr::null_mut(),
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            &raw mut flags,
            ptr::null_mut(),
            0,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    if flags & FILE_PERSISTENT_ACLS == 0 {
        return Ok(());
    }
    let policy = Dacl::read_replacement(&original)?;
    let replacement = File::options()
        .access_mode(READ_CONTROL | WRITE_DAC)
        .open(replacement)?;
    policy.apply_replacement(&replacement)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a plain test thread, not a runtime worker: blocking stalls nothing"
    )]
    fn replacing_a_file_preserves_its_protected_dacl() {
        use tauminus_app::FileVersion;
        let folder = tempfile::tempdir().unwrap();
        let destination = folder.path().join("report");
        std::fs::write(&destination, b"old").unwrap();
        let output = std::process::Command::new("icacls.exe")
            .arg(&destination)
            .arg("/inheritance:d")
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let policy = |path: &Path| Dacl::read_replacement(&File::open(path).unwrap()).unwrap();
        let before = policy(&destination);
        assert!(before.protected);
        let mut stage = tempfile::NamedTempFile::new_in(folder.path())
            .unwrap()
            .into_temp_path();
        std::fs::write(&stage, b"new").unwrap();
        assert!(!policy(&stage).protected);
        let metadata = std::fs::metadata(&stage).unwrap();
        let baseline = std::fs::metadata(&destination).unwrap();
        let approval = FileVersion::read_local(&destination).unwrap().unwrap();
        super::super::publish_local_replacement(
            (&mut stage, &metadata),
            &destination,
            approval,
            &baseline,
        )
        .unwrap();
        let after = policy(&destination);
        assert!(after.protected);
        assert_eq!(after.bytes(), before.bytes());
        assert_eq!(std::fs::read(destination).unwrap(), b"new");
    }
}
