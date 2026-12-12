// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tauminus_app::SessionManager;
use tauminus_app::ports::{Secret, TerminalEvent, TerminalInput};
use tauminus_app::recording::Recordings;
use tauminus_domain::{SessionMeta, TerminalSize};
use tauri::ipc::{CallbackFn, Channel, InvokeResponseBody};
use tauri::test::{MockRuntime, mock_builder};
use tauri::{App, Manager as _};

use super::{Scratch, SecretFlowCanaries, app_with_builder, attach_terminal, call};

#[cfg(unix)]
mod agent_timeline;
#[cfg(unix)]
mod snippet;

const PRIVATE: &str = "fixture-228-private-playback-input";
const VISIBLE: &str = "ordinary playback output";

type Chunks = std::sync::mpsc::Receiver<(u32, Option<Vec<u8>>)>;

fn recording_app(name: &str) -> (App<MockRuntime>, Scratch, Chunks) {
    recording_app_with(name, mock_builder())
}

fn recording_app_with(
    name: &str,
    builder: tauri::Builder<MockRuntime>,
) -> (App<MockRuntime>, Scratch, Chunks) {
    let (send, chunks) = std::sync::mpsc::channel();
    let builder = builder.channel_interceptor(move |_, CallbackFn(id), _, body| {
        let raw = if let InvokeResponseBody::Raw(bytes) = body {
            Some(bytes.clone())
        } else {
            None
        };
        send.send((id, raw)).unwrap();
        true
    });
    let (app, scratch) = app_with_builder(name, |_| {}, builder);
    (app, scratch, chunks)
}

fn cast_output(app: &App<MockRuntime>, chunks: &Chunks, callback: u32) -> String {
    let mut bytes = Vec::new();
    let mut ended = false;
    for (id, chunk) in chunks.try_iter() {
        assert_eq!(id, callback);
        assert!(!ended, "recording data followed the end marker");
        let chunk = chunk.expect("recording_read must send raw bytes");
        ended = chunk.is_empty();
        bytes.extend(chunk);
    }
    assert!(ended, "recording_read must end the ordered channel");
    app.state::<SecretFlowCanaries>()
        .check("recording_read", &bytes);
    let cast = std::str::from_utf8(&bytes).unwrap();
    let mut lines = cast.lines();
    let header: Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    assert_eq!(header["version"], 2);
    let mut output = String::new();
    for line in lines {
        let event: Value = serde_json::from_str(line).unwrap();
        assert_eq!(event[1], "o");
        output.push_str(event[2].as_str().unwrap());
    }
    output
}

async fn completed_recording(app: &App<MockRuntime>) -> String {
    let sessions = app.state::<Arc<SessionManager>>();
    let recordings = app.state::<Arc<Recordings>>();
    let (session, send, mut writer) =
        attach_terminal(&sessions, SessionMeta::local(), Channel::new(|_| Ok(())));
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
    const MASTER: &str = "fixture vault password";
    let canaries = SecretFlowCanaries(vec![MASTER, PRIVATE]);
    if canaries.checked_child(recording_read_streams_only_output_and_sends_no_chunks_when_locked) {
        return;
    }
    let (app, _dir, chunks) = recording_app("recording-playback");
    app.manage(canaries);
    call(&app, "vault_create", json!({"password": MASTER})).unwrap();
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

    let output = cast_output(&app, &chunks, 41);
    assert_eq!(output, VISIBLE);

    let checkpoints = |callback: u32| {
        call(
            &app,
            "recording_checkpoints",
            json!({"id": id, "onCheckpoints": format!("__CHANNEL__:{callback}")}),
        )
    };
    let bookmarks = || call(&app, "recording_bookmarks", json!({"id": id}));
    assert_eq!(checkpoints(43).unwrap(), json!(false));
    assert_eq!(chunks.try_iter().count(), 0);
    let marks = json!([{"atMs": 10.0, "label": "deploy", "comment": "ordinary note"}]);
    call(&app, "vault_lock", json!({})).unwrap();
    // These writes seal to the recording's public key while the vault is locked.
    call(
        &app,
        "recording_save_checkpoints",
        json!({"id": id, "checkpoints": output}),
    )
    .unwrap();
    call(
        &app,
        "recording_save_bookmarks",
        json!({"id": id, "bookmarks": marks}),
    )
    .unwrap();
    assert_eq!(read(42).unwrap_err()["code"], "vault_locked");
    assert_eq!(checkpoints(44).unwrap_err()["code"], "vault_locked");
    assert_eq!(bookmarks().unwrap_err()["code"], "vault_locked");
    assert_eq!(chunks.try_iter().count(), 0, "locked playback sent a chunk");

    call(&app, "vault_unlock", json!({"password": MASTER})).unwrap();
    assert_eq!(checkpoints(45).unwrap(), json!(true));
    assert_eq!(
        chunks.try_iter().collect::<Vec<_>>(),
        [(45, Some(VISIBLE.as_bytes().to_vec()))]
    );
    assert_eq!(bookmarks().unwrap(), marks);

    let command = "recording_save_checkpoints";
    let header = "x-tauminus-recording-id";
    let snapshot = vec![b'r'; 10 * 1024 * 1024 + 1];
    let save = |id: &str, bytes| {
        super::call_raw_header(
            &app,
            command,
            header,
            id,
            tauri::ipc::InvokeBody::Raw(bytes),
        )
    };
    assert!(save("invalid", b"sample".to_vec()).is_err());
    assert!(save(&id, vec![0xff]).is_err());
    save(&id, snapshot.clone()).unwrap();
    assert_eq!(checkpoints(46).unwrap(), json!(true));
    assert_eq!(
        chunks.try_iter().collect::<Vec<_>>(),
        [(46, Some(snapshot))]
    );
}

mod import;
