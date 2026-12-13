// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::main_csp::wait_for_value;
use super::{Manager as _, native_app_with, on_private_display};
use std::sync::Arc;
use tauminus_app::ports::{
    Answer, BoxFuture, ConnectError, Credentials, Prompt, Prompter, ScriptOutcome, SshConnection,
    SshConnector,
};
use tauminus_domain::SshTarget;

struct PromptingConnector;

impl SshConnector for PromptingConnector {
    fn connection<'a>(
        &'a self,
        target: &'a SshTarget,
        prompter: Arc<dyn Prompter>,
        _: Arc<Credentials>,
        _: bool,
    ) -> BoxFuture<'a, Result<Arc<dyn SshConnection>, ConnectError>> {
        Box::pin(async move {
            let answer = prompter
                .ask(Prompt::UnknownHostKey {
                    host: target.destination.host.to_string(),
                    port: 22,
                    algorithm: "ssh-ed25519".into(),
                    fingerprint: "fixture key".into(),
                    certificate_expected: false,
                })
                .await;
            assert!(matches!(answer, Answer::Cancel));
            Err(ConnectError::Cancelled)
        })
    }

    fn run_script<'a>(
        &'a self,
        _: &'a SshTarget,
        _: Arc<dyn Prompter>,
        _: Arc<Credentials>,
        _: &'a str,
    ) -> BoxFuture<'a, Result<ScriptOutcome, ConnectError>> {
        Box::pin(async { Err(ConnectError::Cancelled) })
    }
}

#[test]
#[ignore = "needs packaged assets, WebKitGTK and Xvfb"]
fn packaged_pending_ssh_opens_allow_prompt_replies_and_terminal_input() {
    on_private_display(
        "preview::native::admission::packaged_pending_ssh_opens_allow_prompt_replies_and_terminal_input",
        |dir| {
            let mut app = native_app_with(dir, tauri::generate_context!(test = true), |app| {
                assert!(app.manage(Arc::new(PromptingConnector) as Arc<dyn SshConnector>));
            });
            let main = app.get_webview("main").unwrap();
            assert_eq!(
                wait_for_value(
                    &mut app,
                    "document.readyState === 'complete' && document.getElementById('root') ? true : null"
                ),
                true
            );
            let folder = serde_json::to_string(dir.to_str().unwrap()).unwrap();
            main.eval(format!("window.__admissionFolder = {folder}"))
                .unwrap();
            main.eval(include_str!("admission.js")).unwrap();
            // Each step has the same deadline as a normal webview check. The
            // two complete workspaces make hundreds of independent IPC calls.
            let mut previous = serde_json::Value::Null;
            let outcome = loop {
                let expression = format!(
                    "window.__admissionResult ?? (window.__admissionStep !== {previous} ? window.__admissionStep : null)"
                );
                let update = wait_for_value(&mut app, &expression);
                if !update.is_string() {
                    break update;
                }
                previous = update;
            };
            assert_eq!(outcome, serde_json::json!(["direct", "fallback"]));
        },
    );
}
