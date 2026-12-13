// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::ipc::{CommandError, ErrorCode};
use sha2::{Digest as _, Sha256};
use std::{fs, io::Read as _, path::Path};
use tauminus_app::ports::HostExec as _;

fn failed(message: &str) -> CommandError {
    CommandError::new(ErrorCode::CheckFailed, message)
}

/// Adds the native directory identity and the Git directory or pinned gitfile
/// to the caller's hash in the managed checkout ID's established byte order.
pub(super) async fn hash_identity(
    folder: &Path,
    hash: &mut Sha256,
    root: Option<tauminus_app::ports::DirIdentity>,
) -> Result<(), CommandError> {
    let local = tauminus_pty::LocalHost::new()
        .bind(&tauminus_domain::HostRef::Local, false)
        .await
        .map_err(|_| failed("Could not identify the local checkout."))?;
    let git = folder.join(".git");
    for path in [folder, git.as_path()] {
        if path == folder
            && let Some(id) = root
        {
            hash.update(id.device.to_le_bytes());
            hash.update(id.inode.to_le_bytes());
            continue;
        }
        let text = path
            .to_str()
            .ok_or_else(|| failed("Invalid checkout path."))?;
        let metadata = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if path == git && e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err(failed("Could not identify the checkout.")),
        };
        let id = if metadata.is_dir() {
            local
                .dir_identity(text)
                .await
                .ok()
                .flatten()
                .ok_or_else(|| failed("Could not identify the checkout directory."))?
        } else if path == git && metadata.is_file() {
            let (f, id) = tauminus_pty::open_pinned_file(path)
                .map_err(|_| failed("Could not pin the checkout's Git link."))?;
            let mut bytes = Vec::new();
            f.take(8193)
                .read_to_end(&mut bytes)
                .map_err(|_| failed("Could not read the checkout's Git link."))?;
            if bytes.len() > 8192 {
                return Err(failed("Invalid Git link."));
            }
            hash.update(bytes);
            id
        } else {
            return Err(failed("Unexpected checkout or Git link type."));
        };
        hash.update(id.device.to_le_bytes());
        hash.update(id.inode.to_le_bytes());
    }
    Ok(())
}

pub(super) async fn identity(folder: &Path) -> Result<[u8; 32], CommandError> {
    let mut hash = Sha256::new();
    hash_identity(folder, &mut hash, None).await?;
    Ok(hash.finalize().into())
}
