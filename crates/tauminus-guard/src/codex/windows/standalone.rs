// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Resolve the two directory junctions maintained by the official standalone installer.
use crate::windows_image::{PinnedImage, junction_target};
use std::io;
use std::path::{Path, PathBuf};

const RELEASE: &str = "0.175.0-x86_64-pc-windows-msvc";

pub(super) fn verify(executable: &Path, digest: &str) -> io::Result<PinnedImage> {
    const MAX_IMAGE_BYTES: u64 = 512 << 20;
    match PinnedImage::verify(executable, digest, MAX_IMAGE_BYTES) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            PinnedImage::verify(&target(executable)?, digest, MAX_IMAGE_BYTES)
        }
        result => result,
    }
}

fn target(executable: &Path) -> io::Result<PathBuf> {
    let visible = executable.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let target = junction_target(visible)?;
    // The package layout exposes current/bin. The legacy standalone layout exposes current.
    let with_bin = target.ends_with("bin");
    let selection = if with_bin {
        target.parent().ok_or(io::ErrorKind::InvalidInput)?
    } else {
        &target
    };
    let release = if selection.ends_with(r"packages\standalone\current") {
        let release = junction_target(selection)?;
        let expected = selection.with_file_name("releases").join(RELEASE);
        if !release
            .as_os_str()
            .eq_ignore_ascii_case(expected.as_os_str())
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        release
    } else if selection.ends_with(Path::new(r"packages\standalone\releases").join(RELEASE)) {
        // A junction created with an already-resolved target points directly into the release.
        selection.to_owned()
    } else {
        return Err(io::ErrorKind::PermissionDenied.into());
    };
    let directory = if with_bin {
        release.join("bin")
    } else {
        release
    };
    Ok(directory.join(executable.file_name().ok_or(io::ErrorKind::InvalidInput)?))
}

#[cfg(test)]
mod tests;
