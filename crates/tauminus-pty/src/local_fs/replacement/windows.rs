// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::File;
use std::io;
use std::os::windows::{fs::OpenOptionsExt as _, io::AsRawHandle as _};
use std::path::Path;
use std::ptr;
use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetKernelObjectSecurity, GetSecurityDescriptorControl,
    GetSecurityDescriptorDacl, PROTECTED_DACL_SECURITY_INFORMATION, SE_DACL_PROTECTED,
    SetKernelObjectSecurity, UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_READ_ATTRIBUTES, GetVolumeInformationByHandleW, READ_CONTROL, WRITE_DAC,
};
use windows_sys::Win32::System::SystemServices::FILE_PERSISTENT_ACLS;

// Capture the DACL in an aligned self-relative security descriptor. Access
// checks depend on ACE order as well as the DACL protection bit.
struct Dacl {
    descriptor: Vec<u32>,
    protected: bool,
    acl: Option<Vec<u8>>,
}

#[allow(
    unsafe_code,
    reason = "Windows exposes security descriptors through handle-based APIs"
)]
impl Dacl {
    fn read(file: &File) -> io::Result<Self> {
        let mut needed = 0;
        // SAFETY: the first request only queries the required buffer size.
        unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                DACL_SECURITY_INFORMATION,
                ptr::null_mut(),
                0,
                &raw mut needed,
            );
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != i32::try_from(ERROR_INSUFFICIENT_BUFFER).ok() || needed == 0 {
            return Err(error);
        }
        let mut descriptor = vec![0u32; (needed as usize).div_ceil(4)];
        let sd = descriptor.as_mut_ptr().cast();
        // SAFETY: the aligned allocation holds at least the requested bytes.
        if unsafe {
            GetKernelObjectSecurity(
                file.as_raw_handle(),
                DACL_SECURITY_INFORMATION,
                sd,
                needed,
                &raw mut needed,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut control = 0;
        let mut revision = 0;
        let mut present = 0;
        let mut defaulted = 0;
        let mut acl: *mut ACL = ptr::null_mut();
        // SAFETY: sd is a valid security descriptor for the lifetime of descriptor.
        if unsafe { GetSecurityDescriptorControl(sd, &raw mut control, &raw mut revision) } == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: sd is still valid, and acl is set to point into it, not to new memory.
        if unsafe {
            GetSecurityDescriptorDacl(sd, &raw mut present, &raw mut acl, &raw mut defaulted)
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        if present == 0 {
            return Err(io::Error::other("The destination did not report its DACL"));
        }
        let acl = if acl.is_null() {
            None
        } else {
            // SAFETY: Windows returned an ACL owned by sd with AclSize bytes.
            Some(
                unsafe {
                    std::slice::from_raw_parts(acl.cast::<u8>(), usize::from((*acl).AclSize))
                }
                .to_vec(),
            )
        };
        Ok(Self {
            descriptor,
            protected: control & SE_DACL_PROTECTED != 0,
            acl,
        })
    }

    fn apply(&self, file: &File) -> io::Result<()> {
        let flags = DACL_SECURITY_INFORMATION
            | if self.protected {
                PROTECTED_DACL_SECURITY_INFORMATION
            } else {
                UNPROTECTED_DACL_SECURITY_INFORMATION
            };
        // SAFETY: file has WRITE_DAC, and the descriptor remains live during the call.
        if unsafe {
            SetKernelObjectSecurity(
                file.as_raw_handle(),
                flags,
                self.descriptor.as_ptr().cast_mut().cast(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let actual = Self::read(file)?;
        if actual.protected != self.protected || actual.acl != self.acl {
            return Err(io::Error::other(
                "Windows did not preserve the destination DACL",
            ));
        }
        Ok(())
    }
}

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
    let policy = Dacl::read(&original)?;
    let replacement = File::options()
        .access_mode(READ_CONTROL | WRITE_DAC)
        .open(replacement)?;
    policy.apply(&replacement)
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
        let policy = |path: &Path| Dacl::read(&File::open(path).unwrap()).unwrap();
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
        assert_eq!(after.acl, before.acl);
        assert_eq!(std::fs::read(destination).unwrap(), b"new");
    }
}
