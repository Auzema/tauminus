// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The child only returns text from a user-initiated pick. `WebKit`'s isolated
//! world keeps page-defined functions and globals out of the collector.

use javascriptcore::ValueExt as _;
use tauminus_app::PreviewHostError;
use tauri::{Runtime, Webview};
use tokio::sync::oneshot;
use webkit2gtk::{
    UserContentInjectedFrames, UserContentManagerExt as _, UserScript, UserScriptInjectionTime,
    WebViewExt as _,
};

pub(super) const WORLD: &str = "TauminusDesignPick";

pub(super) fn install(view: &webkit2gtk::WebView, port: u16) {
    if let Some(manager) = view.user_content_manager() {
        let source = format!(
            "if (location.origin === 'http://127.0.0.1:{port}') {{\n{}\n}}",
            include_str!("design-input.js")
        );
        manager.add_script(&UserScript::for_world(
            &source,
            UserContentInjectedFrames::TopFrame,
            UserScriptInjectionTime::Start,
            WORLD,
            &[],
            &[],
        ));
    }
}

pub(super) fn pick<R: Runtime>(
    webview: &Webview<R>,
    port: u16,
    reply: oneshot::Sender<Result<Option<String>, PreviewHostError>>,
) -> Result<(), PreviewHostError> {
    let script = format!(
        "{}\nreturn await pickDesignElement('http://127.0.0.1:{port}');",
        include_str!("design-pick.js"),
    );
    webview.set_focus().map_err(super::host_error)?;
    webview
        .with_webview(move |native| {
            native.inner().call_async_javascript_function(
                &script,
                None,
                Some(WORLD),
                None,
                None::<&webkit2gtk::gio::Cancellable>,
                move |result| {
                    let outcome = result
                        .map_err(|_| {
                            PreviewHostError("The browser could not inspect this element.".into())
                        })
                        .and_then(|v| {
                            if !v.is_string() {
                                return Err(PreviewHostError(
                                    "The browser returned invalid element context.".into(),
                                ));
                            }
                            let text = v.to_str();
                            let refusal = match text.as_str() {
                                "!origin" => Some("The preview navigated. Pick the element again."),
                                "!target" => Some("This element has no inspectable HTML container."),
                                "!frame" => Some("This element is in an embedded frame. Pick an element in the main preview."),
                                "!focused-frame" => Some("Keyboard focus is inside a protected frame. Click outside the frame and pick again."),
                                "!protected" => Some("This element contains protected content. Pick a surrounding element."),
                                "!hidden" => Some("This element is hidden or fully clipped."),
                                "!depth" => Some("This element is too deeply nested to identify safely."),
                                "!siblings" => Some("This element has too many preceding siblings to identify safely."),
                                _ => None,
                            };
                            if let Some(reason) = refusal {
                                Err(PreviewHostError(reason.into()))
                            } else if text.is_empty() {
                                Ok(None)
                            } else if text.len() <= 24 * 1024 {
                                Ok(Some(text.to_string()))
                            } else {
                                Err(PreviewHostError(
                                    "The element exceeds the preview size limit.".into(),
                                ))
                            }
                        });
                    let _ = reply.send(outcome);
                },
            );
        })
        .map_err(super::host_error)
}

pub(super) fn cancel<R: Runtime>(webview: &Webview<R>) -> Result<(), PreviewHostError> {
    webview
        .with_webview(|native| {
            native.inner().evaluate_javascript(
                "globalThis.cancelDesignPick?.()",
                Some(WORLD),
                None,
                None::<&webkit2gtk::gio::Cancellable>,
                |_| {},
            );
        })
        .map_err(super::host_error)
}
