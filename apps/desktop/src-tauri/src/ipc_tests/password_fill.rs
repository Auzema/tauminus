// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::{Arc, mpsc};
use std::time::Duration;

use serde_json::json;
use tauminus_app::SessionManager;
use tauminus_app::ports::{TerminalEvent, TerminalInput};
use tauminus_app::vault::Vault;
use tauminus_domain::{SessionKind, SessionMeta};
use tauri::Manager as _;
use tauri::ipc::{Channel, InvokeResponseBody};
use tokio::sync::mpsc::error::TryRecvError;

use super::{SecretFlowCanaries, app, attach_terminal, call};

#[test]
fn a_saved_password_reaches_only_the_terminal_writer_once_after_unlock() {
    const MASTER: &str = "fixture-228-fill-master";
    const PASSWORD: &str = "fixture-228-fill-login-password";
    const PROMPT: &[u8] = b"[sudo] password for ops: ";
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD]);
    if canaries.checked_child(a_saved_password_reaches_only_the_terminal_writer_once_after_unlock) {
        return;
    }
    let (app, _dir) = app("password-fill-writer");
    app.manage(canaries);
    call(&app, "vault_create", json!({"password": MASTER})).unwrap();
    let identity = call(
        &app,
        "identity_save",
        json!({"identity": {"name": "Deploy", "user": "ops", "password": PASSWORD}}),
    )
    .unwrap();
    let hosts = call(
        &app,
        "host_save",
        json!({"host": {"label": "Database", "address": "db.test", "settings": {"identity": identity}}}),
    )
    .unwrap();

    let (output, view) = mpsc::channel();
    let (session, events, mut writer) = tauri::async_runtime::block_on(async {
        let host = crate::ssh::login(
            &app.state::<crate::hosts::Hosts>(),
            &app.state::<Arc<Vault>>(),
            &app.state::<crate::sync::Gate>(),
            hosts["hosts"][0]["id"].as_str().unwrap(),
        )
        .await
        .unwrap()
        .saved();
        attach_terminal(
            &app.state::<Arc<SessionManager>>(),
            SessionMeta {
                host: Some(host),
                ..SessionMeta::of(SessionKind::Ssh)
            },
            Channel::new(move |body| {
                let InvokeResponseBody::Raw(bytes) = body else {
                    panic!("expected raw terminal output");
                };
                output.send(super::output_of(&bytes)).unwrap();
                Ok(())
            }),
        )
    });
    let status = || call(&app, "vault_status", json!({})).unwrap();
    call(&app, "vault_lock", json!({})).unwrap();
    assert_eq!(status()["unlocked"], false);
    events
        .blocking_send(TerminalEvent::Output(PROMPT.to_vec()))
        .unwrap();
    let mut shown = Vec::new();
    while shown.len() < PROMPT.len() {
        shown.extend(view.recv_timeout(Duration::from_secs(5)).unwrap());
    }
    assert!(shown == PROMPT, "unexpected terminal output before fill");
    let offer = || call(&app, "session_fill_offer", json!({"id": session.hex()})).unwrap();
    let fill = || {
        call(
            &app,
            "session_fill_password",
            json!({"id": session.hex(), "seen": shown.len()}),
        )
    };
    assert_eq!(offer(), json!({"identity": null, "login": "ops@db.test"}));
    assert_eq!(fill().unwrap_err()["code"], "vault_locked");
    assert!(matches!(writer.try_recv(), Err(TryRecvError::Empty)));

    call(&app, "vault_unlock", json!({"password": MASTER})).unwrap();
    assert_eq!(status()["unlocked"], true);
    assert_eq!(
        offer(),
        json!({"identity": "Deploy", "login": "ops@db.test"})
    );
    assert_eq!(fill().unwrap(), json!(null));
    let (input, delivery) = writer.try_recv().unwrap().at_writer().unwrap();
    assert!(matches!(input, TerminalInput::Secret(value) if value.as_str() == PASSWORD));
    if let Some(delivery) = delivery {
        delivery.finished();
    }
    assert_eq!(fill().unwrap_err()["code"], "cancelled");
    assert!(matches!(writer.try_recv(), Err(TryRecvError::Empty)));
    events
        .blocking_send(TerminalEvent::Exited { code: Some(0) })
        .unwrap();
    assert!(matches!(
        view.recv_timeout(Duration::from_secs(5)),
        Err(mpsc::RecvTimeoutError::Disconnected)
    ));
}
