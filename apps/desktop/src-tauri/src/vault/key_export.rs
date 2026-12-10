// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;
use std::sync::Arc;

use tauminus_app::vault::{Vault, VaultError};
use tauri::{AppHandle, Manager as _, Runtime, State};
use tauri_plugin_dialog::DialogExt as _;

use crate::ipc::{CommandError, ErrorCode};

type Selection = Result<Option<PathBuf>, CommandError>;
pub(crate) struct KeyExportPicker<R: Runtime>(pub(crate) fn(&AppHandle<R>) -> Selection);

pub(crate) fn pick<R: Runtime>(app: &AppHandle<R>) -> Selection {
    app.dialog()
        .file()
        .set_title("Export private SSH key")
        .set_file_name("identity.key")
        .blocking_save_file()
        .map(|file| {
            file.into_path()
                .map_err(|_| CommandError::new(ErrorCode::InvalidArgument, "Choose a local file."))
        })
        .transpose()
}

/// Exports a personal vault key to a new file selected in the native dialog.
#[tauri::command]
#[specta::specta]
pub(crate) async fn identity_export_private_key<R: Runtime>(
    app: AppHandle<R>,
    vault: State<'_, Arc<Vault>>,
    id: String,
    password: String,
) -> Result<bool, CommandError> {
    let password = super::secret(password);
    let session = vault.session().await.ok_or(VaultError::Locked)?;
    let path =
        tauri::async_runtime::spawn_blocking(move || (app.state::<KeyExportPicker<R>>().0)(&app))
            .await
            .map_err(|_| {
                CommandError::new(ErrorCode::Internal, "The file picker was interrupted.")
            })??;
    let Some(path) = path else {
        return Ok(false);
    };
    vault
        .export_private_key(session, id, password, move |bytes| {
            tauminus_pty::write_new_private_file(&path, bytes, rand::random()).map_err(|_| {
                VaultError::Io(
                    "Choose an unused file name in a writable folder for the private key.".into(),
                )
            })
        })
        .await?;
    Ok(true)
}
