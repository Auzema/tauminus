// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Opens the exact Android document selected in the native file picker.
//!
//! No shell registers this plugin yet. The desktop shell has no Android
//! entry point; the one tracked in #990 will register it and route content
//! URIs from the upload picker here.

#![cfg(target_os = "android")]

use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Seek as _;
use std::os::fd::{AsRawFd as _, RawFd};
use tauri::plugin::{Builder, PluginHandle, TauriPlugin};
use tauri::{AppHandle, Manager, Runtime};

struct Provider<R: Runtime>(PluginHandle<R>);

pub fn init<R: Runtime>() -> TauriPlugin<R> {
    Builder::new("picked-document")
        .setup(|app, api| {
            let handle =
                api.register_android_plugin("org.tauminus.picker", "PickedDocumentPlugin")?;
            app.manage(Provider(handle));
            Ok(())
        })
        .build()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Stage<'a> {
    uri: &'a str,
    destination_fd: RawFd,
    limit: u64,
}

#[derive(Deserialize)]
struct Selection {
    name: String,
}

/// A provider may grant a slice of a larger file, or a non-seekable pipe.
/// Stage that stream in private cache so retries can read the same bytes.
pub fn open<R: Runtime>(
    app: &AppHandle<R>,
    uri: &str,
    limit: u64,
) -> Result<(File, String), String> {
    let unavailable = || "The selected document could not be read.".to_owned();
    let cache = app.path().app_cache_dir().map_err(|_| unavailable())?;
    let mut file = tempfile::tempfile_in(cache).map_err(|_| unavailable())?;
    let selection: Selection = app
        .state::<Provider<R>>()
        .0
        .run_mobile_plugin(
            "stage",
            Stage {
                uri,
                destination_fd: file.as_raw_fd(),
                limit,
            },
        )
        .map_err(|_| unavailable())?;
    file.rewind().map_err(|_| unavailable())?;
    Ok((file, selection.name))
}
