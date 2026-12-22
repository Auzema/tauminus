// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use tauminus_app::ports::BoxFuture;

/// Only the native dialog can approve YOLO launches on this computer.
pub(crate) trait AgentConsent: Send + Sync + 'static {
    fn approve(&self, message: String) -> BoxFuture<'_, bool>;
}

pub(super) struct DenyAgentConsent;

impl AgentConsent for DenyAgentConsent {
    fn approve(&self, _: String) -> BoxFuture<'_, bool> {
        Box::pin(async { false })
    }
}

pub(crate) struct DialogAgentConsent<R: tauri::Runtime>(pub(crate) tauri::AppHandle<R>);

impl<R: tauri::Runtime> AgentConsent for DialogAgentConsent<R> {
    fn approve(&self, message: String) -> BoxFuture<'_, bool> {
        use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

        let app = self.0.clone();
        Box::pin(async move {
            tauri::async_runtime::spawn_blocking(move || {
                app.dialog()
                    .message(message)
                    .title("Enable YOLO on this computer?")
                    .kind(MessageDialogKind::Warning)
                    .buttons(MessageDialogButtons::OkCancelCustom(
                        "Enable YOLO".into(),
                        "Cancel".into(),
                    ))
                    .blocking_show()
            })
            .await
            .unwrap_or(false)
        })
    }
}
