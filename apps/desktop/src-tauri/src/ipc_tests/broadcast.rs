// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use serde_json::json;
use tauminus_app::SessionManager;
use tauminus_app::ports::{TerminalEvent, TerminalInput};
use tauminus_domain::{SessionKind, SessionMeta};
use tauri::Manager as _;
use tauri::ipc::{Channel, InvokeResponseBody};

use super::{SecretFlowCanaries, app, attach_terminal, call, output_of, save_password_identity};

fn shared_input(
    app: &tauri::App<tauri::test::MockRuntime>,
    source: &str,
    peer: &str,
    data: &str,
    epoch: u32,
) -> serde_json::Value {
    // The broadcast UI retries an unqueued, busy write with the same guards.
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut wait = Duration::from_millis(10);
    loop {
        let reply = call(
            app,
            "agent_write_input",
            json!({
                "session": peer, "data": data, "confirmed": null,
                "guards": [
                    {"session": peer, "epoch": 1, "seen": null},
                    {"session": source, "epoch": epoch, "seen": null}
                ]
            }),
        )
        .unwrap();
        if reply["busy"] != true || Instant::now() + wait > deadline {
            break reply;
        }
        std::thread::park_timeout(wait);
        wait = (wait * 2).min(Duration::from_millis(100));
    }
}

fn input_changed(app: &tauri::App<tauri::test::MockRuntime>, id: &str, epoch: u32) {
    call(
        app,
        "agent_input_changed",
        json!({"session": id, "epoch": epoch}),
    )
    .unwrap();
}

fn write_focused(app: &tauri::App<tauri::test::MockRuntime>, source: &str, data: &str) {
    let reply = call(app, "session_write", json!({"id": source, "data": data})).unwrap();
    assert!(reply.is_null());
}

#[test]
fn broadcast_writers_receive_public_input_and_only_the_focused_writer_gets_sign_in() {
    const MASTER: &str = "fixture-228-broadcast-master";
    const TYPED: &str = "fixture-228-private-sign-in\r";
    const BEFORE: &str = "echo before\r";
    const AFTER: &str = "echo after\r";
    let canaries = SecretFlowCanaries(vec![MASTER, TYPED.trim_end()]);
    if canaries.checked_child(
        broadcast_writers_receive_public_input_and_only_the_focused_writer_gets_sign_in,
    ) {
        return;
    }
    let (app, _scratch) = app("broadcast-writers");
    app.manage(canaries.clone());
    save_password_identity(&app, MASTER, TYPED.trim_end());
    let open = || {
        let (send, screen) = mpsc::channel();
        let (id, events, mut writer) = tauri::async_runtime::block_on(async {
            attach_terminal(
                &app.state::<Arc<SessionManager>>(),
                SessionMeta::of(SessionKind::Ssh),
                Channel::new(move |body| {
                    let InvokeResponseBody::Raw(bytes) = body else {
                        panic!("expected terminal bytes");
                    };
                    send.send(output_of(&bytes)).unwrap();
                    Ok(())
                }),
            )
        });
        let received = tauri::async_runtime::spawn(async move {
            let mut inputs = Vec::new();
            while let Some(message) = writer.recv().await {
                if let Some((input, delivery)) = message.at_writer() {
                    let TerminalInput::Text(text) = input else {
                        panic!("expected typed text");
                    };
                    inputs.push(text);
                    if let Some(delivery) = delivery {
                        delivery.finished();
                    }
                }
            }
            inputs
        });
        (id.hex(), events, screen, received)
    };
    let (source, events, screen, source_inputs) = open();
    let (peer, _peer_events, _peer_screen, peer_inputs) = open();
    assert_ne!(source, peer);
    let show = |bytes: &[u8]| {
        events
            .blocking_send(TerminalEvent::Output(bytes.to_vec()))
            .unwrap();
        let mut shown = Vec::new();
        while shown.len() < bytes.len() {
            shown.extend(screen.recv_timeout(Duration::from_secs(5)).unwrap());
        }
        canaries.check("broadcast terminal output", &shown);
        assert!(shown == bytes, "unexpected terminal output");
    };
    for id in [&source, &peer] {
        input_changed(&app, id, 1);
    }
    write_focused(&app, &source, BEFORE);
    assert_eq!(
        shared_input(&app, &source, &peer, BEFORE, 1),
        json!({"kind":"allowed"})
    );

    show(b"Password: ");
    input_changed(&app, &source, 2);
    write_focused(&app, &source, TYPED);
    assert_eq!(
        shared_input(&app, &source, &peer, "public gate control\r", 2),
        json!({
            "kind": "skipped", "busy": false, "confirmation": null,
            "reason": "the terminal is asking for a password or another secret"
        })
    );
    show(b"\r\n$ ");
    input_changed(&app, &source, 3);
    write_focused(&app, &source, AFTER);
    assert_eq!(
        shared_input(&app, &source, &peer, AFTER, 3),
        json!({"kind":"allowed"})
    );
    for id in [&source, &peer] {
        call(&app, "session_close", json!({"id":id})).unwrap();
    }
    let (source, peer) = tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(5), async {
            (source_inputs.await.unwrap(), peer_inputs.await.unwrap())
        })
        .await
        .unwrap()
    });
    assert!(
        source == [BEFORE, TYPED, AFTER],
        "unexpected focused writer input"
    );
    assert!(peer == [BEFORE, AFTER], "unexpected peer writer input");
}
