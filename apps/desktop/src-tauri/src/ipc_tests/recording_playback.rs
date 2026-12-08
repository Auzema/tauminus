// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tauminus_app::SessionManager;
use tauminus_app::ports::{Secret, TerminalEvent, TerminalInput, TerminalStream, Terminator};
use tauminus_app::recording::Recordings;
use tauminus_domain::{SessionMeta, TerminalSize};
use tauri::ipc::{CallbackFn, Channel, InvokeResponseBody};
use tauri::test::{MockRuntime, mock_builder};
use tauri::{App, Manager as _};
use tokio::sync::mpsc;

use super::{app_with_builder, call};
use crate::ipc::ChannelSink;

const PRIVATE: &str = "fixture-228-private-playback-input";
const VISIBLE: &str = "ordinary playback output";

struct NoProcess;

impl Terminator for NoProcess {
    fn terminate(&self) {}
}

async fn completed_recording(app: &App<MockRuntime>) -> String {
    let sessions = app.state::<Arc<SessionManager>>();
    let recordings = app.state::<Arc<Recordings>>();
    let (input, mut writer) = mpsc::channel(1);
    let (send, events) = mpsc::channel(2);
    let session = sessions.attach(
        sessions.reserve().unwrap(),
        TerminalStream {
            input,
            events,
            terminator: Box::new(NoProcess),
        },
        ChannelSink {
            output: Channel::new(|_| Ok(())),
            exit: Channel::new(|_| Ok(())),
        },
        SessionMeta::local(),
    );
    let size = TerminalSize::new(80, 24).unwrap();
    let id = recordings
        .start(session, size, "fixture".into(), None, None)
        .await
        .unwrap()
        .id;

    sessions
        .write_secret(session, Secret::new(PRIVATE.to_owned()))
        .await
        .unwrap();
    let (input, delivery) = writer.recv().await.unwrap().at_writer().unwrap();
    assert!(matches!(input, TerminalInput::Secret(value) if value.as_str() == PRIVATE));
    if let Some(delivery) = delivery {
        delivery.finished();
    }
    send.send(TerminalEvent::Output(VISIBLE.as_bytes().to_vec()))
        .await
        .unwrap();
    send.send(TerminalEvent::Exited { code: Some(0) })
        .await
        .unwrap();

    // The file writer publishes complete metadata after it seals the final frame.
    while !recordings
        .list()
        .await
        .unwrap()
        .iter()
        .any(|recording| recording.id == id && recording.complete)
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    id
}

#[test]
fn recording_read_streams_only_output_and_sends_no_chunks_when_locked() {
    let (send, chunks) = std::sync::mpsc::channel();
    let builder = mock_builder().channel_interceptor(move |_, CallbackFn(id), _, body| {
        let raw = if let InvokeResponseBody::Raw(bytes) = body {
            Some(bytes.clone())
        } else {
            None
        };
        send.send((id, raw)).unwrap();
        true
    });
    let (app, _dir) = app_with_builder("recording-playback", |_| {}, builder);
    call(
        &app,
        "vault_create",
        json!({"password": "fixture vault password"}),
    )
    .unwrap();
    let id = tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(15), completed_recording(&app))
            .await
            .expect("recording did not finish")
    });
    let read = |callback: u32| {
        call(
            &app,
            "recording_read",
            json!({"id": id, "onChunk": format!("__CHANNEL__:{callback}")}),
        )
    };
    assert_eq!(read(41).unwrap(), json!({"complete": true}));

    let mut bytes = Vec::new();
    for (callback, chunk) in chunks.try_iter() {
        assert_eq!(callback, 41);
        bytes.extend(chunk.expect("recording_read must send raw bytes"));
    }
    let cast = std::str::from_utf8(&bytes).unwrap();
    assert!(!cast.contains(PRIVATE), "private input reached playback");
    let mut lines = cast.lines();
    let header: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert_eq!(header["version"], 2);
    let mut output = String::new();
    for line in lines {
        let event: Value = serde_json::from_str(line).unwrap();
        assert_eq!(event[1], "o");
        output.push_str(event[2].as_str().unwrap());
    }
    assert_eq!(output, VISIBLE);

    call(&app, "vault_lock", json!({})).unwrap();
    assert_eq!(read(42).unwrap_err()["code"], "vault_locked");
    assert_eq!(chunks.try_iter().count(), 0, "locked playback sent a chunk");
}
