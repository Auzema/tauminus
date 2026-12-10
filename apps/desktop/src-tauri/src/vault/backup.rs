// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
//! Password-protected local backup. Only the native picker supplies a path.
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use tauminus_app::vault::Vault;
use tauminus_store::vault::backup;
use tauri::{AppHandle, Manager, Runtime, State};
use tauri_plugin_dialog::DialogExt;
use zeroize::Zeroizing;

use crate::ipc::{CommandError, ErrorCode};
use crate::{Paths, settings};

pub(crate) type Picker<R> =
    Box<dyn Fn(&AppHandle<R>, bool) -> Result<Option<PathBuf>, CommandError> + Send + Sync>;

fn failed(e: impl std::fmt::Display) -> CommandError {
    CommandError::new(ErrorCode::StoreFailed, e.to_string())
}

pub(crate) fn pick<R: Runtime>(
    app: &AppHandle<R>,
    restore: bool,
) -> Result<Option<PathBuf>, CommandError> {
    let chooser = app
        .dialog()
        .file()
        .add_filter("Protected Tauminus backup", &["taubackup"]);
    let selected = if restore {
        chooser
            .set_title("Restore protected backup")
            .blocking_pick_file()
    } else {
        chooser
            .set_title("Save protected backup")
            .set_file_name("Tauminus.taubackup")
            .blocking_save_file()
    };
    selected
        .map(|p| p.into_path().map_err(|_| failed("Choose a local file.")))
        .transpose()
}

async fn selected<R: Runtime>(
    app: AppHandle<R>,
    restore: bool,
) -> Result<Option<PathBuf>, CommandError> {
    tauri::async_runtime::spawn_blocking(move || (app.state::<Picker<R>>())(&app, restore))
        .await
        .map_err(failed)?
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn vault_backup<R: Runtime>(
    app: AppHandle<R>,
    password: String,
    vault: State<'_, Arc<Vault>>,
    settings: State<'_, settings::Settings>,
    state: State<'_, settings::StateDb>,
) -> Result<bool, CommandError> {
    let password = Zeroizing::new(password);
    let Some(path) = selected(app.clone(), false).await? else {
        return Ok(false);
    };
    let guards = settings.book()?.hold_saved_settings().await?;
    let device = state
        .store
        .as_ref()
        .map_err(failed)?
        .settings()
        .await
        .map_err(failed)?;
    let dir = app.state::<Paths>().config_dir.clone();
    let bytes = vault
        .with_password_attempt(move || {
            let _guards = guards;
            backup::export(&dir, password.as_bytes(), device).map_err(Into::into)
        })
        .await?;
    tauri::async_runtime::spawn_blocking(move || {
        let parent = path
            .parent()
            .ok_or_else(|| failed("Choose a local file."))?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(failed)?;
        temp.write_all(&bytes).map_err(failed)?;
        temp.as_file().sync_all().map_err(failed)?;
        temp.persist_noclobber(&path).map_err(|e| {
            if e.error.kind() == std::io::ErrorKind::AlreadyExists {
                failed("Choose a new backup file name.")
            } else {
                failed(e.error)
            }
        })?;
        #[cfg(unix)]
        std::fs::File::open(parent)
            .and_then(|dir| dir.sync_all())
            .map_err(failed)?;
        Ok(true)
    })
    .await
    .map_err(failed)?
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn vault_restore<R: Runtime>(
    app: AppHandle<R>,
    password: String,
    current_password: Option<String>,
    vault: State<'_, Arc<Vault>>,
    settings: State<'_, settings::Settings>,
    state: State<'_, settings::StateDb>,
) -> Result<bool, CommandError> {
    let password = Zeroizing::new(password);
    let current = current_password.map(Zeroizing::new);
    let Some(path) = selected(app.clone(), true).await? else {
        return Ok(false);
    };
    let guards = settings.book()?.hold_saved_settings().await?;
    let device = state
        .store
        .as_ref()
        .map_err(failed)?
        .settings()
        .await
        .map_err(failed)?;
    let dir = app.state::<Paths>().config_dir.clone();
    vault
        .with_password_attempt(move || {
            let _guards = guards;
            backup::stage(
                &dir,
                &path,
                password.as_bytes(),
                current.as_ref().map(|s| s.as_bytes()),
                device,
            )
            .map_err(Into::into)
        })
        .await?;
    Ok(true)
}
