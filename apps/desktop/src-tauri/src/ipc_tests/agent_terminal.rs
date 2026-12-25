// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauminus_app::helper_host::{HelperConnector, helper_hosts};
use tauminus_app::ports::{SshConnector, TerminalEvent, TerminalInput};
use tauri::Manager as _;
use tauri::ipc::{CallbackFn, InvokeResponseBody};
use tauri::test::mock_builder;

use super::{SecretFlowCanaries, app_with_builder, call, save_password_identity};

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one agent from its host's connect to its exit"
)]
fn a_saved_host_agent_delivers_its_key_and_screen_to_the_webview() {
    const MASTER: &str = "fixture-228-agent-master";
    const PASSWORD: &str = r"fixture-228\agent-password";
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD]);
    if canaries.checked_child(a_saved_host_agent_delivers_its_key_and_screen_to_the_webview) {
        return;
    }

    let remote = tauri::async_runtime::block_on(helper_hosts("web")).host;
    let (screen, mut typed) = remote.next_agent();
    let (send, deliveries) = mpsc::channel();
    let builder = mock_builder()
        .manage(Arc::new(HelperConnector(Arc::clone(&remote))) as Arc<dyn SshConnector>)
        .channel_interceptor(move |_, CallbackFn(id), _, body| {
            let payload = match body {
                InvokeResponseBody::Raw(bytes) => Ok(super::output_of(bytes)),
                InvokeResponseBody::Json(text) => Err(serde_json::from_str::<Value>(text).unwrap()),
            };
            let _ = send.send((id, payload));
            true
        });
    let (app, _scratch) = app_with_builder("saved-host-agent", |_| {}, builder);
    assert!(app.manage(canaries.clone()));
    let identity = save_password_identity(&app, MASTER, PASSWORD);
    let saved = call(
        &app,
        "host_save",
        json!({"host": {"label": "Build host", "address": "build.invalid", "settings": {"identity": identity}}}),
    )
    .unwrap();
    let host = saved["hosts"][0]["id"].as_str().unwrap();
    let next = || {
        deliveries
            .recv_timeout(Duration::from_secs(10))
            .expect("a delivery to the webview")
    };
    call(
        &app,
        "link_status",
        json!({"id": host, "onStatus": "__CHANNEL__:31"}),
    )
    .unwrap();
    call(
        &app,
        "link_reconnect",
        json!({"id": host, "onPrompt": "__CHANNEL__:32"}),
    )
    .unwrap();
    loop {
        let status = next().1.expect_err("a link status is JSON");
        canaries.check_json("link status", &status);
        if status["connection"]["kind"] == "connected" {
            break;
        }
    }
    // Connecting ran nothing on the host.
    assert_eq!(remote.record(|host| host.execs.clone()), [""; 0]);

    let opened = call(
        &app,
        "agent_open_plain",
        json!({
            "request": {"hostId": host, "cli": "custom", "executable": "/opt/agent/run", "args": []},
            "size": {"cols": 80, "rows": 24},
            "onOutput": "__CHANNEL__:42", "onExit": "__CHANNEL__:43"
        }),
    )
    .unwrap();
    canaries.check_json("opened agent", &opened);
    let session = opened["session"].as_str().unwrap().to_owned();
    assert_eq!(opened["key"]["hostId"], host);
    assert_eq!(opened["key"]["runtimeId"], "pty");
    // What brings a kept session back to its host finds it by this.
    let sessions = call(&app, "session_list", json!({})).unwrap();
    assert_eq!(sessions[0]["hostId"], host, "{sessions}");
    let commands = remote.record(|host| host.agents.clone());
    assert_eq!(commands.len(), 1);
    canaries.check("agent command", commands[0].as_bytes());

    screen
        .try_send(TerminalEvent::Output(b"$ release ready".to_vec()))
        .unwrap();
    let mut shown = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while shown != b"$ release ready" {
        assert!(Instant::now() < deadline, "{shown:?}");
        let (id, payload) = next();
        if id == 42 {
            shown.extend(payload.expect("raw terminal output"));
        }
    }
    canaries.check("agent webview screen", &shown);

    call(&app, "session_write", json!({"id": session, "data": "y"})).unwrap();
    let key = tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(5), typed.recv()).await
    })
    .unwrap()
    .unwrap();
    assert!(matches!(key.at_writer(), Some((TerminalInput::Text(key), _)) if key == "y"));

    assert_eq!(
        call(&app, "session_close", json!({"id": session})),
        Ok(Value::Null)
    );
    loop {
        let (id, payload) = next();
        if id != 43 {
            continue;
        }
        let exit = payload.expect_err("a JSON terminal exit");
        canaries.check_json("agent webview exit", &exit);
        assert_eq!(exit["lost"], false);
        break;
    }
}
