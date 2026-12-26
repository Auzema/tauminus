// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Microsoft's console host from Windows Terminal, shipped with the app and
//! used instead of the one built into Windows, which drops an OSC that arrives
//! as input (#1181). Only the files `console-host/SHA256SUMS` pins are used,
//! checked and then held open so that none changes afterwards. Otherwise every
//! terminal opens in the built-in host.

use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use sha2::{Digest as _, Sha256};
use tracing::warn;

use crate::local_fs::hold_resolved_file;

/// The folder in the app's resources, laid out as in the repository.
const FOLDER: &str = "console-host";

/// The pins, compiled in. build.rs and release.yml read the same file.
const SUMS: &str = include_str!("../../../apps/desktop/src-tauri/console-host/SHA256SUMS");

/// The checked files, open for the life of the process: `OpenConsole.exe`
/// starts later, once per terminal.
static HELD: OnceLock<Vec<File>> = OnceLock::new();

/// Makes the terminals of this process use the console host in `resources`,
/// the app's resource folder. Call it once, before the first terminal opens.
/// It reads and hashes 1.2 MB.
///
/// # Errors
/// Why the host built into Windows stays in use. The reason is logged here.
pub fn use_shipped_console_host(resources: &Path) -> io::Result<()> {
    let held = checked(resources, |dll| {
        portable_pty::win::set_conpty_dll(dll).map_err(io::Error::other)
    })?;
    // `set_conpty_dll` succeeds once, so nothing is held yet.
    let _ = HELD.set(held);
    Ok(())
}

/// Each pinned SHA-256 and its file, relative to [`FOLDER`].
fn pins() -> impl Iterator<Item = (&'static str, &'static str)> {
    SUMS.lines().filter_map(|line| line.split_once(" *"))
}

/// Checks the pinned files below `resources` and gives the library's path to
/// `load`. The files come back still held.
fn checked(resources: &Path, load: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<Vec<File>> {
    hold_pinned(resources)
        .and_then(|(dll, held)| load(&dll).map(|()| held))
        .inspect_err(|error| warn!(%error, "terminals use the console host built into Windows"))
}

/// Opens each pinned file, denying writes and deletion, and hashes what it
/// opened. A relative path or a network share is refused. The path returned is
/// where the library's handle is, without links.
fn hold_pinned(resources: &Path) -> io::Result<(PathBuf, Vec<File>)> {
    let mut library = None;
    let mut held = Vec::new();
    for (pin, name) in pins() {
        let path = resources.join(FOLDER).join(name);
        let named =
            |error: io::Error| io::Error::new(error.kind(), format!("{}: {error}", path.display()));
        let text = path
            .to_str()
            .ok_or_else(|| named(io::Error::other("the path is not valid Unicode")))?;
        let (mut file, real, _) = hold_resolved_file(text).map_err(named)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map_err(named)?;
        let mut hash = String::with_capacity(64);
        for byte in Sha256::digest(&bytes) {
            write!(hash, "{byte:02x}").map_err(io::Error::other)?;
        }
        if hash != pin {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} does not have the pinned SHA-256", path.display()),
            ));
        }
        if Path::new(name).extension().is_some_and(|end| end == "dll") {
            library = Some(real);
        }
        held.push(file);
    }
    let library = library.ok_or_else(|| io::Error::other("no library is pinned"))?;
    Ok((library, held))
}

#[cfg(test)]
pub(crate) mod tests;
