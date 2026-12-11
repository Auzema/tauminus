SPDX-FileCopyrightText: 2026 Tauminus contributors
SPDX-License-Identifier: GPL-3.0-or-later

The guard helper binaries of a release build go in this folder, one file per
host target, named tauminus-guard-<target triple>: `cargo xtask guard-helper`
builds them on Linux (the two musl targets) and on macOS (the two Apple
targets). Each binary reports the tauminus-guard package version. The desktop
installs it in that version's directory on the host. The release workflow downloads them here before the bundle is made,
and tauri.conf.json bundles this folder's files as resources. This file only
keeps the folder in the repository, so a build without the helpers still has a
folder to bundle.

The Windows x64 desktop uses tauminus-guard-x86_64-pc-windows.exe for local supervised Codex 0.175.0. The Windows release build places the native helper here before compiling its SHA-256 into the desktop. This executable is never installed on a saved host.
