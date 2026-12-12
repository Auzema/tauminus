// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use std::fs;
use std::process::{Command, Stdio};

const DIGEST: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const CURRENT: &str = r"packages\standalone\current";
const VERSION: &str = r"packages\standalone\releases\0.175.0-x86_64-pc-windows-msvc";

fn junction(root: &Path, name: &str, target: &str) {
    // Only the fixed relative fixture names are shell arguments; the temp path is the working directory.
    let status = Command::new("cmd.exe")
        .args(["/d", "/c", "mklink", "/j", name, target])
        .current_dir(root)
        .stdout(Stdio::null())
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn installer_bin_and_current_resolve_to_a_pinned_physical_image() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let bin = root.join(VERSION).join("bin");
    fs::create_dir_all(&bin).unwrap();
    let physical = bin.join("codex.exe");
    fs::write(&physical, b"abc").unwrap();
    junction(root, CURRENT, VERSION);
    junction(root, "visible-bin", r"packages\standalone\current\bin");
    let visible = root.join("visible-bin/codex.exe");
    let image = verify(&visible, DIGEST).unwrap();
    assert!(
        image
            .path()
            .ends_with(Path::new(VERSION).join("bin/codex.exe"))
    );
    assert!(PinnedImage::verify(&visible, DIGEST, 1024).is_err());
    fs::remove_dir(root.join("visible-bin")).unwrap();
    fs::remove_dir(root.join(CURRENT)).unwrap();
    assert_eq!(fs::read(image.path()).unwrap(), b"abc");
    assert!(fs::write(&physical, b"changed").is_err());
    assert!(fs::rename(&bin, bin.with_file_name("moved")).is_err());
    drop(image);
    fs::write(&physical, b"changed").unwrap();
}

#[test]
fn vendor_entry_rejects_unverified_bytes_and_unmanaged_junctions() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    let release = root.join(VERSION);
    fs::create_dir_all(&release).unwrap();
    fs::write(release.join("codex.exe"), b"abc").unwrap();
    junction(root, CURRENT, VERSION);
    junction(root, "legacy", CURRENT);
    let exe = root.join("legacy/codex.exe");
    assert!(verify(&exe, DIGEST).is_ok());
    assert_eq!(
        super::super::vendor_image(&exe).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );

    fs::create_dir(root.join("elsewhere")).unwrap();
    fs::write(root.join("elsewhere/codex.exe"), b"abc").unwrap();
    fs::remove_dir(root.join(CURRENT)).unwrap();
    junction(root, CURRENT, "elsewhere");
    assert_eq!(
        verify(&exe, DIGEST).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    junction(root, "unmanaged", "elsewhere");
    assert!(verify(&root.join("unmanaged/codex.exe"), DIGEST).is_err());
}
