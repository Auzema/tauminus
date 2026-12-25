// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use serde_json::json;
use tauminus_app::LocalShells;
use tauminus_domain::{LocalShell, TerminalSize};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::test::MockRuntime;
use tauri::{App, Manager as _};

use super::{cast_output, recording_app};
use crate::ipc::ChannelSink;
use crate::ipc_tests::{SecretFlowCanaries, call, save_password_identity};

const WAIT: Duration = Duration::from_secs(15);
const BODY: &str = "printf 'report:%s\\n' '{{label}}' > report.txt && cat report.txt";
const READY: &str = "ready\n";
const REPORT: &str = "report:December\n";

fn report_shell(app: &App<MockRuntime>, folder: &Path) -> (String, Receiver<Vec<u8>>) {
    // Suppress the tty's input echo so only executing the snippet can produce the receipt.
    let shell = LocalShell {
        program: Some("/usr/bin/env".into()),
        args: vec![
            "-i".into(),
            format!("HOME={}", folder.display()),
            "PATH=/usr/bin:/bin".into(),
            "/bin/sh".into(),
            "-c".into(),
            r"stty -echo -opost && printf 'ready\n' && exec /bin/sh /dev/stdin".into(),
        ],
        cwd: Some(folder.to_owned()),
        ..LocalShell::default()
    };
    let (tx, rx) = mpsc::channel();
    let sink = ChannelSink::new(
        Channel::new(move |message| {
            let InvokeResponseBody::Raw(bytes) = message else {
                panic!("expected raw pane output");
            };
            let _ = tx.send(crate::ipc_tests::output_of(&bytes));
            Ok(())
        }),
        Channel::new(|_| Ok(())),
        app.state::<std::sync::Arc<tauminus_app::SessionManager>>()
            .page(),
    );
    let shells = app.state::<LocalShells>().inner().clone();
    let open = tauri::async_runtime::spawn_blocking(move || {
        shells.open(&shell, TerminalSize::new(80, 24).unwrap(), sink)
    });
    let session = tauri::async_runtime::block_on(open).unwrap().unwrap();
    (session.hex(), rx)
}

fn expect_pane_output(output: &Receiver<Vec<u8>>, expected: &str) {
    let deadline = Instant::now() + WAIT;
    let mut received = Vec::new();
    while received.len() < expected.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        received.extend(output.recv_timeout(remaining).expect("pane output"));
    }
    assert_eq!(received, expected.as_bytes());
}

fn run_report_snippet(app: &App<MockRuntime>, session: &str) {
    let library = call(
        app,
        "snippet_save",
        json!({"snippet": {"name": "Publish report", "body": BODY}}),
    )
    .unwrap();
    let snippet = &library[0];
    assert_eq!(
        snippet["variables"],
        json!([{"name": "label", "default": null}])
    );
    let command = call(
        app,
        "snippet_command",
        json!({"id": snippet["id"], "values": {"label": "December"}, "expectedBody": BODY}),
    )
    .unwrap();
    assert_eq!(
        command,
        "printf 'report:%s\\n' 'December' > report.txt && cat report.txt\r"
    );
    let allowed = json!({"kind": "allowed"});
    assert_eq!(
        call(app, "agent_gate_input", json!({"session": session})).unwrap(),
        allowed
    );
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let result = call(
            app,
            "agent_write_input",
            json!({"session": session, "data": command, "confirmed": null, "guards": []}),
        )
        .unwrap();
        if result == allowed {
            break;
        }
        assert!(
            result["kind"] == "skipped" && result["busy"] == true && Instant::now() < deadline,
            "snippet was not admitted: {result}"
        );
        tauri::async_runtime::block_on(async {
            tokio::time::sleep(Duration::from_millis(10)).await;
        });
    }
}

#[test]
fn saved_snippet_output_reaches_the_recording_export() {
    const MASTER: &str = "fixture-228-snippet-master";
    const PASSWORD: &str = "fixture-228-snippet-password";
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD]);
    if canaries.checked_child(saved_snippet_output_reaches_the_recording_export) {
        return;
    }
    let (app, scratch, chunks) = recording_app("snippet-recording");
    app.manage(canaries);
    save_password_identity(&app, MASTER, PASSWORD);
    let folder = scratch.0.join("home");
    let (session, pane) = report_shell(&app, &folder);
    expect_pane_output(&pane, READY);

    let recording = call(
        &app,
        "recording_start",
        json!({
            "session": session, "size": {"cols": 80, "rows": 24}, "host": null,
            "title": "Demo terminal", "project": "home", "initial": READY, "sessionKey": null
        }),
    )
    .unwrap();
    let id = recording["id"].as_str().unwrap();
    let active = || call(&app, "recordings_active", json!({})).unwrap();
    let rows = active();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    assert_eq!(rows[0]["session"], session);
    assert_eq!(rows[0]["recording"]["id"], id);

    run_report_snippet(&app, &session);
    expect_pane_output(&pane, REPORT);
    assert_eq!(
        std::fs::read(folder.join("report.txt")).unwrap(),
        REPORT.as_bytes()
    );
    let stopped = call(&app, "recording_stop", json!({"session": session})).unwrap();
    assert_eq!(stopped["id"], id);
    assert_eq!(active(), json!([]));
    call(
        &app,
        "session_write",
        json!({"id": session, "data": "printf 'after stop\\n'\r"}),
    )
    .unwrap();
    expect_pane_output(&pane, "after stop\n");
    call(&app, "session_close", json!({"id": session})).unwrap();

    let deadline = Instant::now() + WAIT;
    loop {
        let list = call(&app, "recordings_list", json!({})).unwrap();
        if list[0]["complete"] == true {
            assert_eq!(list.as_array().unwrap().len(), 1);
            assert_eq!(list[0]["id"], id);
            assert_eq!(list[0]["title"], "Demo terminal");
            assert_eq!(list[0]["project"], "home");
            assert_eq!(list[0]["truncated"], false);
            break;
        }
        assert!(Instant::now() < deadline, "recording was not sealed");
        tauri::async_runtime::block_on(async {
            tokio::time::sleep(Duration::from_millis(10)).await;
        });
    }
    let done = call(
        &app,
        "recording_read",
        json!({"id": id, "onChunk": "__CHANNEL__:43"}),
    )
    .unwrap();
    assert_eq!(done, json!({"complete": true}));
    assert_eq!(cast_output(&app, &chunks, 43), format!("{READY}{REPORT}"));
}
