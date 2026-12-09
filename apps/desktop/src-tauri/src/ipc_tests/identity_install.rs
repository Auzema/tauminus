// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use serde_json::{Value, json};
use tauminus_app::ports::{
    Answer, BoxFuture, ConnectError, Credentials, Prompt, Prompter, ScriptOutcome, SshConnection,
    SshConnector,
};
use tauminus_app::vault::{IdentityInput, Vault};
use tauminus_domain::{PublicKeyLine, SshTarget, install_script};
use tauri::Manager as _;
use tauri::ipc::{CallbackFn, InvokeResponseBody};
use tauri::test::mock_builder;

use super::{SecretFlowCanaries, app_with_builder, call, call_from, save_password_identity};

const MASTER: &str = "fixture-228-install-master";
const PASSWORD: &str = r"fixture-228\install-login";
const PRIVATE: &str = r"fixture-228\inert-key-slot";
const OUTPUT: &str = r"fixture-228\installer-output";
const PRIVATE_MARKERS: [&str; 4] = [MASTER, PASSWORD, PRIVATE, OUTPUT];
const PUBLIC: &str = "ssh-ed25519 Zml4dHVyZQ== install-fixture";
const HOST: &str = "install-fixture.invalid";
const EXISTING: &[u8] = b"# existing fixture entry\n";
const WAIT: Duration = Duration::from_secs(10);

#[derive(Default)]
struct FixtureInstaller {
    destination: OnceLock<PathBuf>,
}

impl SshConnector for FixtureInstaller {
    fn connection<'a>(
        &'a self,
        _: &'a SshTarget,
        _: Arc<dyn Prompter>,
        _: Arc<Credentials>,
        _: bool,
    ) -> BoxFuture<'a, Result<Arc<dyn SshConnection>, ConnectError>> {
        Box::pin(async { Err(ConnectError::Cancelled) })
    }

    fn run_script<'a>(
        &'a self,
        target: &'a SshTarget,
        prompter: Arc<dyn Prompter>,
        credentials: Arc<Credentials>,
        script: &'a str,
    ) -> BoxFuture<'a, Result<ScriptOutcome, ConnectError>> {
        Box::pin(async move {
            // The installer receives the quoted public line in the script.
            let line = script
                .split('\'')
                .find_map(|part| PublicKeyLine::parse(part).ok())
                .ok_or_else(|| ConnectError::Protocol("missing fixture public line".into()))?;
            if target.destination.user.as_str() != "ops"
                || credentials.password.as_deref().map(String::as_str) != Some(PASSWORD)
                || credentials.private_key.is_some()
                || PRIVATE_MARKERS
                    .into_iter()
                    .any(|marker| script.contains(marker))
                || script != install_script(&line)
            {
                return Err(ConnectError::Protocol(
                    "unexpected fixture install request".into(),
                ));
            }
            let prompt = Prompt::UnknownHostKey {
                host: target.destination.host.to_string(),
                port: target.destination.port,
                algorithm: "ssh-ed25519".into(),
                fingerprint: "fixture-fingerprint".into(),
                certificate_expected: false,
            };
            let answer = tokio::time::timeout(WAIT, prompter.ask(prompt)).await;
            if !matches!(answer, Ok(Answer::TrustHostKey { remember: false })) {
                return Err(ConnectError::Cancelled);
            }
            let mut file = OpenOptions::new()
                .append(true)
                .open(self.destination.get().expect("fixture destination"))?;
            writeln!(file, "{}", line.as_str())?;
            Ok(ScriptOutcome {
                status: Some(0),
                output: OUTPUT.into(),
                peer: None,
            })
        })
    }
}

#[test]
fn confirmed_install_writes_only_the_selected_public_key() {
    let canaries = SecretFlowCanaries(PRIVATE_MARKERS.to_vec());
    if canaries.checked_child(confirmed_install_writes_only_the_selected_public_key) {
        return;
    }
    let installer = Arc::new(FixtureInstaller::default());
    let (send, deliveries) = mpsc::channel();
    let builder = mock_builder()
        .manage(installer.clone() as Arc<dyn SshConnector>)
        .channel_interceptor(move |_, CallbackFn(callback), _, body| {
            let payload = if let InvokeResponseBody::Json(text) = body {
                serde_json::from_str::<Value>(text).ok()
            } else {
                None
            };
            let _ = send.send((callback, payload));
            true
        });
    let (app, scratch) = app_with_builder("confirmed-identity-install", |_| {}, builder);
    assert!(app.manage(canaries.clone()));
    let path = installer
        .destination
        .get_or_init(|| scratch.0.join("installed-public-lines"));
    fs::write(path, EXISTING).unwrap();

    let login = save_password_identity(&app, MASTER, PASSWORD);
    let host = call(
        &app,
        "host_save",
        json!({"host": {"label": "Fixture", "address": HOST, "settings": {"identity": login}}}),
    )
    .unwrap();
    // Seed the two halves independently so the private slot needs no usable key material.
    let vault = app.state::<Arc<Vault>>();
    let key = tauri::async_runtime::block_on(vault.save_identity(IdentityInput {
        name: "Install fixture".into(),
        private_key: Some(PRIVATE.to_owned().into()),
        public_key: Some(PUBLIC.into()),
        ..IdentityInput::default()
    }))
    .unwrap();
    let identities = call(&app, "identities_list", json!({})).unwrap();
    let selected = identities
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == key)
        .expect("saved install identity");
    assert_eq!(selected["hasKey"], true);
    assert_eq!(selected["publicKey"], PUBLIC);

    let host_id = host["hosts"][0]["id"].as_str().unwrap();
    let webview = app.get_webview_window("main").unwrap();
    std::thread::scope(|scope| {
        let install = scope.spawn(|| {
            call_from(
                &webview,
                "identity_install",
                json!({"identity": key, "host": host_id, "onPrompt": "__CHANNEL__:37"}),
            )
        });
        let (callback, payload) = deliveries.recv_timeout(WAIT).expect("install prompt");
        let request = payload.expect("JSON install prompt");
        canaries.check_json("install prompt", &request);
        assert_eq!(callback, 37);
        let id = request["id"].as_u64().expect("prompt ID");
        assert_eq!(
            request,
            json!({"id": id, "prompt": {
                "kind": "unknownHostKey", "host": HOST, "port": 22, "algorithm": "ssh-ed25519",
                "fingerprint": "fixture-fingerprint", "certificateExpected": false
            }})
        );
        assert!(fs::read(path).unwrap() == EXISTING, "write before approval");
        assert_eq!(
            call_from(
                &webview,
                "ssh_prompt_reply",
                json!({"id": id, "answer": {"kind": "trustHostKey", "remember": false}}),
            ),
            Ok(json!(true))
        );
        assert_eq!(install.join().unwrap(), Ok(Value::Null));
    });
    assert!(deliveries.try_recv().is_err(), "unexpected second prompt");
    let installed = fs::read(path).unwrap();
    canaries.check("fixture destination", &installed);
    assert_eq!(installed, [EXISTING, PUBLIC.as_bytes(), b"\n"].concat());
}
