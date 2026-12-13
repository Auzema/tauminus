// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Files dropped on the window from the OS. The window event carries
//! their paths; the view takes them through a channel it registers, so it
//! needs no permission to listen to app events in general.

use std::sync::{Mutex, PoisonError};

use serde::Serialize;
use specta::Type;
use tauri::ipc::Channel;
use tauri::{Manager, Runtime, State};

/// Most paths passed on from one drop.
const MAX_PATHS: usize = 1_000;

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DroppedFiles {
    pub(crate) paths: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    /// Where they were dropped, in CSS pixels from the window's top left.
    pub(crate) x: f64,
    pub(crate) y: f64,
}

/// The view's channel for drops, the latest one registered.
#[derive(Default)]
pub(crate) struct Drops(Mutex<Option<Channel<DroppedFiles>>>);

pub(crate) fn install<R: Runtime>(app: &tauri::App<R>) {
    app.manage(Drops::default());
    if let Some(main) = app.get_webview("main") {
        let window = main.window();
        // With child webviews, drops belong to the individual webview.
        main.on_webview_event(move |event| {
            if let tauri::WebviewEvent::DragDrop(tauri::DragDropEvent::Drop { paths, position }) =
                event
            {
                let scale = window.scale_factor().unwrap_or(1.0);
                let grants = window.state::<crate::files::grants::TransferGrants>();
                window.state::<Drops>().dropped(
                    paths,
                    position.x / scale,
                    position.y / scale,
                    &grants,
                );
            }
        });
    }
}

impl Drops {
    /// Passes a drop on, if the view is listening.
    fn dropped(
        &self,
        paths: &[std::path::PathBuf],
        x: f64,
        y: f64,
        grants: &crate::files::grants::TransferGrants,
    ) {
        let channel = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(channel) = channel.as_ref() {
            let mut event = drop_event(paths, x, y);
            let count = event.paths.len();
            event.paths.retain(|path| grants.dropped(path));
            if event.paths.len() != count {
                event.error = Some("Some dropped paths could not be opened.".into());
            }
            let _ = channel.send(event);
        }
    }
}

/// Sends each later drop of files on the window to `on_drop`.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn file_drops(drops: State<'_, Drops>, on_drop: Channel<DroppedFiles>) {
    *drops.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(on_drop);
}

fn drop_event(paths: &[std::path::PathBuf], x: f64, y: f64) -> DroppedFiles {
    let valid: Vec<_> = paths
        .iter()
        .take(MAX_PATHS)
        .filter_map(|p| p.to_str().map(str::to_owned))
        .collect();
    let error = (valid.len() != paths.len())
        .then(|| "Some dropped paths could not be included.".to_owned());
    DroppedFiles {
        paths: valid,
        error,
        x,
        y,
    }
}
#[cfg(all(test, unix))]
mod tests {
    #[test]
    fn mixed_drop_keeps_representable_files_and_reports_skipped_paths() {
        use std::os::unix::ffi::OsStrExt as _;
        let paths = [
            std::path::PathBuf::from("/tmp/readme"),
            std::ffi::OsStr::from_bytes(b"/tmp/name-\xff").into(),
        ];
        let drop = super::drop_event(&paths, 20., 30.);
        assert_eq!(drop.paths, ["/tmp/readme"]);
        assert!(drop.error.is_some());
        assert_eq!((drop.x, drop.y), (20., 30.));
    }
}
