// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;
use std::sync::Arc;

use tauminus_app::recording::Recordings;
use tauri::{AppHandle, Manager, Runtime, State};
use tauri_plugin_dialog::DialogExt;

use super::{RecordingView, invalid};
use crate::ipc::{CommandError, ErrorCode};

pub(crate) struct RecordingPicker<R: Runtime>(
    pub(crate) fn(&AppHandle<R>) -> Result<Option<PathBuf>, CommandError>,
);

pub(crate) fn pick<R: Runtime>(app: &AppHandle<R>) -> Result<Option<PathBuf>, CommandError> {
    app.dialog()
        .file()
        .set_title("Import session recording")
        .add_filter("Asciicast v2", &["cast"])
        .blocking_pick_file()
        .map(|file| {
            file.into_path()
                .map_err(|_| invalid("Choose a local recording."))
        })
        .transpose()
}

/// Imports a user-selected asciicast v2 recording into personal session logs.
#[tauri::command]
#[specta::specta]
pub(crate) async fn recording_import<R: Runtime>(
    app: AppHandle<R>,
    recordings: State<'_, Arc<Recordings>>,
) -> Result<Option<RecordingView>, CommandError> {
    let source = tauri::async_runtime::spawn_blocking(move || {
        let Some(path) = (app.state::<RecordingPicker<R>>().0)(&app)? else {
            return Ok(None);
        };
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::custom_flags(
            &mut options,
            nix::libc::O_NONBLOCK | nix::libc::O_NOCTTY,
        );
        let file = options
            .open(path)
            .map_err(|_| invalid("Could not open the selected recording."))?;
        let info = file
            .metadata()
            .map_err(|_| invalid("Could not read the selected recording."))?;
        if !info.is_file() || info.len() > tauminus_app::recording::MAX_BYTES {
            return Err(invalid(
                "Choose a regular asciicast file of at most 512 MiB.",
            ));
        }
        Ok(Some(file))
    })
    .await
    .map_err(|_| {
        CommandError::new(ErrorCode::Internal, "Could not open the recording picker.")
    })??;
    match source {
        Some(file) => Ok(Some(recordings.import_cast(file).await?.into())),
        None => Ok(None),
    }
}
