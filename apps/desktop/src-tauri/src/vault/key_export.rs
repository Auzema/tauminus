// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{VaultError, VaultState, secret};
use crate::ipc::{CommandError, ErrorCode};
use std::path::PathBuf;
use tauri::{AppHandle, Manager as _, Runtime};
use tauri_plugin_dialog::{DialogExt as _, MessageDialogButtons, MessageDialogKind};

pub(crate) struct ExportPicker<R: Runtime> {
    pub(crate) confirm: fn(&AppHandle<R>, &str) -> bool,
    pub(crate) choose: fn(&AppHandle<R>) -> Result<Option<PathBuf>, CommandError>,
}

impl<R: Runtime> Default for ExportPicker<R> {
    fn default() -> Self {
        Self { confirm, choose }
    }
}

fn confirm<R: Runtime>(app: &AppHandle<R>, identity: &str) -> bool {
    app.dialog()
        .message(format!("Export the private SSH key for {identity}? Anyone with the file may be able to sign in as this identity."))
        .title("Export private key")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom("Export".into(), "Cancel".into()))
        .blocking_show()
}

fn choose<R: Runtime>(app: &AppHandle<R>) -> Result<Option<PathBuf>, CommandError> {
    app.dialog()
        .file()
        .set_title("Export private SSH key to a new file")
        .set_file_name("identity.key")
        .blocking_save_file()
        .map(|file| {
            file.into_path()
                .map_err(|_| CommandError::new(ErrorCode::InvalidArgument, "Choose a local file."))
        })
        .transpose()
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn identity_export_private_key<R: Runtime>(
    app: AppHandle<R>,
    vault: VaultState<'_>,
    id: String,
    name: String,
    public_key: Option<String>,
    password: String,
) -> Result<bool, CommandError> {
    let password = secret(password);
    let approval = vault
        .authorize_private_key_export(id, &name, public_key.as_deref(), password)
        .await?;
    // Names may repeat. Include the same stable identity ID the owner sees
    // beside the fresh-password field. Escape nonprinting characters in IDs.
    let label = format!(
        "{} ({})",
        tauminus_cli::shown(&name, 128),
        approval.identity_id().escape_default()
    );
    let destination = tauri::async_runtime::spawn_blocking(move || {
        let picker = app.state::<ExportPicker<R>>();
        if !(picker.confirm)(&app, &label) {
            return Ok(None);
        }
        (picker.choose)(&app)?
            .map(|path| {
                tauminus_pty::PrivateFileDestination::open(&path).map_err(|_| {
                    CommandError::new(
                        ErrorCode::InvalidArgument,
                        "Choose an accessible local folder.",
                    )
                })
            })
            .transpose()
    })
    .await
    .map_err(|_| CommandError::new(ErrorCode::Internal, "The export dialog stopped."))??;
    let Some(destination) = destination else {
        return Ok(false);
    };
    vault
        .export_private_key(approval, move |bytes| {
            destination
                .write(bytes)
                .map_err(|error| VaultError::Io(error.to_string()))
        })
        .await?;
    Ok(true)
}
