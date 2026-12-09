// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauri::Manager as _;
use tauri::ipc::{CallbackFn, InvokeResponseBody};
use tauri::test::mock_builder;

use super::{SecretFlowCanaries, app_with_builder, call, save_password_identity};

#[test]
fn selected_herdr_terminal_delivers_its_key_and_screen_to_the_webview() {
    const MASTER: &str = "fixture-228-herdr-master";
    const PASSWORD: &str = r"fixture-228\herdr-password";
    const CREATED: f64 = 1_700_000_000_456.0;
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD]);
    if canaries.checked_child(selected_herdr_terminal_delivers_its_key_and_screen_to_the_webview) {
        return;
    }

    let (connector, operations) = tauminus_app::two_terminal_herdr_fixture();
    let (send, deliveries) = mpsc::channel();
    let builder =
        mock_builder()
            .manage(connector)
            .channel_interceptor(move |_, CallbackFn(id), _, body| {
                let payload = match body {
                    InvokeResponseBody::Raw(bytes) => Ok(bytes.clone()),
                    InvokeResponseBody::Json(text) => {
                        Err(serde_json::from_str::<Value>(text).unwrap())
                    }
                };
                let _ = send.send((id, payload));
                true
            });
    let (app, _scratch) = app_with_builder("selected-herdr-pty", |_| {}, builder);
    assert!(app.manage(canaries.clone()));
    let identity = save_password_identity(&app, MASTER, PASSWORD);
    let saved = call(
        &app,
        "host_save",
        json!({"host": {"label": "Build host", "address": "build.invalid", "settings": {"identity": identity}}}),
    )
    .unwrap();
    let id = saved["hosts"][0]["id"].as_str().unwrap();
    let attempt = call(
        &app,
        "host_open_begin",
        json!({"hostId": id, "kind": "runtime"}),
    )
    .unwrap();
    let key = json!({"instance": "herdr:core-1", "runtimeId": "t2"});
    let attached = call(
        &app,
        "runtime_attach",
        json!({
            "id": id, "attempt": attempt, "key": key, "witness": CREATED,
            "size": {"cols": 80, "rows": 24}, "onTopology": "__CHANNEL__:41",
            "onOutput": "__CHANNEL__:42", "onExit": "__CHANNEL__:43", "onPrompt": "__CHANNEL__:44"
        }),
    )
    .unwrap();
    let session = attached["session"].as_u64().expect("native PTY session");
    assert_eq!(
        attached,
        json!({
            "path": "pty", "key": key, "witness": CREATED, "session": session,
            "herdr": {"session": "build", "space": "s1"},
            "firstScreenMark": true, "screenCheck": false, "screenRead": false
        })
    );
    assert_eq!(operations(), ["rescan", "attach t2", "status"]);

    let mut screen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let (id, payload) = deliveries
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("selected terminal's first screen");
        assert_eq!(id, 42, "expected only the terminal output callback");
        let bytes = payload.expect("expected raw terminal output");
        if bytes.is_empty() {
            break;
        }
        screen.extend(bytes);
    }
    canaries.check("Herdr webview screen", &screen);
    assert_eq!(screen, b"\x18\x1b[H\x1b[2J$ release ready");
    assert_eq!(
        call(&app, "session_close", json!({"id": session})),
        Ok(Value::Null)
    );
    let (id, payload) = deliveries
        .recv_timeout(Duration::from_secs(5))
        .expect("closed terminal's exit callback");
    assert_eq!(
        id, 43,
        "unexpected delivery after the complete first screen"
    );
    let exit = payload.expect_err("expected JSON terminal exit");
    canaries.check_json("Herdr webview exit", &exit);
    assert_eq!(exit, json!({"exitCode": null, "lost": false}));
}
