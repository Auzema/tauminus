// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Windows version information for the helper. A release signs the Windows
// helper through SignPath (ADR 0033), whose Foundation terms require every
// signed binary to name the product and the release's version, and the
// signing request refuses a file whose attributes differ. The product
// version is the app's (the workspace version); the file version is this
// crate's. Other targets get nothing.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(windows)]
    windows::version_info();
}

#[cfg(windows)]
#[path = "build/version.rs"]
mod version;

#[cfg(windows)]
mod windows {
    use std::path::PathBuf;

    use super::version::{checked, numbers, workspace_version};

    pub(super) fn version_info() {
        if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
            return;
        }
        let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
        let workspace = manifest_dir.join("../../Cargo.toml");
        println!("cargo:rerun-if-changed={}", workspace.display());
        let text = std::fs::read_to_string(&workspace).expect("read the workspace Cargo.toml");
        let product = workspace_version(&text).expect("[workspace.package] names a version");
        let file = std::env::var("CARGO_PKG_VERSION").unwrap();
        let resource = format!(
            "1 VERSIONINFO\n\
             FILEVERSION {file_numbers}\n\
             PRODUCTVERSION {product_numbers}\n\
             FILEOS 0x40004\n\
             FILETYPE 0x1\n\
             BEGIN\n\
             \x20 BLOCK \"StringFileInfo\"\n\
             \x20 BEGIN\n\
             \x20   BLOCK \"040904b0\"\n\
             \x20   BEGIN\n\
             \x20     VALUE \"FileDescription\", \"Tauminus guard helper\"\n\
             \x20     VALUE \"FileVersion\", \"{file}\"\n\
             \x20     VALUE \"ProductName\", \"Tauminus\"\n\
             \x20     VALUE \"ProductVersion\", \"{product}\"\n\
             \x20   END\n\
             \x20 END\n\
             \x20 BLOCK \"VarFileInfo\"\n\
             \x20 BEGIN\n\
             \x20   VALUE \"Translation\", 0x409, 1200\n\
             \x20 END\n\
             END\n",
            file = checked(&file),
            product = checked(&product),
            file_numbers = numbers(&file),
            product_numbers = numbers(&product),
        );
        let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("version.rc");
        std::fs::write(&out, resource).expect("write the version resource");
        embed_resource::compile(&out, embed_resource::NONE)
            .manifest_required()
            .expect("compile the version resource");
    }
}
