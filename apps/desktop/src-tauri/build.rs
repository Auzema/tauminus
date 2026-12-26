// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

include!("src/command_names.rs");

// Release jobs verify each resource against the producing job before this
// build. Pin the native helper's bytes into the corresponding desktop binary
// (one pin per slice in a universal macOS app).
fn native_helper_pin(os: &str) -> Option<(String, String)> {
    let arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap();
    let platform = match (os, arch.as_str()) {
        ("linux", "x86_64" | "aarch64") => "unknown-linux-musl",
        ("macos", "x86_64" | "aarch64") => "apple-darwin",
        ("windows", "x86_64") => "pc-windows.exe",
        _ => return None,
    };
    let name = format!("tauminus-guard-{arch}-{platform}");
    let path = std::path::Path::new("guard-helper").join(&name);
    println!("cargo:rerun-if-changed=guard-helper");
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => panic!("could not read the native helper resource: {error}"),
    };
    Some((name, sha256_hex(&bytes)))
}

// A Windows build ships Microsoft's console host (#1181). Every file that
// console-host/SHA256SUMS pins must be there, byte for byte.
fn check_console_host() {
    println!("cargo:rerun-if-changed=console-host");
    let folder = std::path::Path::new("console-host");
    let sums =
        std::fs::read_to_string(folder.join("SHA256SUMS")).expect("read console-host/SHA256SUMS");
    for line in sums.lines() {
        let (pin, name) = line
            .split_once(" *")
            .expect("a `hash *name` line in console-host/SHA256SUMS");
        let path = folder.join(name);
        let bytes = std::fs::read(&path).unwrap_or_else(|error| {
            panic!(
                "could not read the console host file {}: {error}",
                path.display()
            )
        });
        assert!(
            sha256_hex(&bytes) == pin,
            "the console host file {} does not have the SHA-256 pinned in console-host/SHA256SUMS",
            path.display()
        );
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(bytes) {
        write!(&mut digest, "{byte:02x}").expect("String");
    }
    digest
}

fn main() {
    println!("cargo:rerun-if-changed=src/command_names.rs");
    // Every app command gets generated `allow-*` and `deny-*` permissions, and
    // a window can call only the commands its capability file grants.
    let manifest = tauri_build::AppManifest::new().commands(COMMANDS);
    let mut attributes = tauri_build::Attributes::new().app_manifest(manifest);

    // tauri-build embeds its Windows manifest into the app binary only, so test
    // binaries load Common Controls v5 and fail with STATUS_ENTRYPOINT_NOT_FOUND.
    // Embed the manifest through the linker instead, which reaches every
    // binary of this package.
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if target_os == "windows" {
        check_console_host();
    }
    let pin = native_helper_pin(&target_os);
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(out.join("native-helper.rs"), format!("{pin:?}"))
        .expect("write the native helper resource pin");
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" && target_env == "msvc" {
        attributes = attributes
            .windows_attributes(tauri_build::WindowsAttributes::new_without_app_manifest());
        let manifest_path = std::path::Path::new(&std::env::var("CARGO_MANIFEST_DIR").unwrap())
            .join("windows-app-manifest.xml");
        println!("cargo:rerun-if-changed={}", manifest_path.display());
        println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg=/MANIFESTINPUT:{}",
            manifest_path.display()
        );
    }

    tauri_build::try_build(attributes).expect("tauri build script failed");
}
