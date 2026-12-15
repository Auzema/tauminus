// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A command's full output over IPC (ADR 0048): watched from the settings
//! and the saved host, claimed only by `history_record`, read back with
//! the vault open, and deleted with "Delete all".

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauminus_app::SessionManager;
use tauminus_app::ports::TerminalEvent;
use tauminus_domain::{
    Endpoint, HostId, HostName, SavedHost, SessionId, SessionKind, SessionMeta, UserName,
};
use tauri::ipc::{CallbackFn, Channel, InvokeResponseBody};
use tauri::test::{MockRuntime, mock_builder};
use tauri::{App, Manager as _};

use super::{Scratch, app_with_builder, attach_terminal, call};
use crate::ipc::SessionHandle;

type Chunks = std::sync::mpsc::Receiver<(u32, Option<Vec<u8>>)>;

fn outputs_app(name: &str) -> (App<MockRuntime>, Scratch, Chunks) {
    let (send, chunks) = std::sync::mpsc::channel();
    let builder = mock_builder().channel_interceptor(move |_, CallbackFn(id), _, body| {
        let raw = if let InvokeResponseBody::Raw(bytes) = body {
            Some(bytes.clone())
        } else {
            None
        };
        // Only the reads' channels; a pane's output goes to its own.
        if id >= 100 {
            send.send((id, raw)).unwrap();
        }
        true
    });
    let (app, scratch) = app_with_builder(name, |_| {}, builder);
    (app, scratch, chunks)
}

/// A pane whose output the test writes; returns its id, its input and how
/// many bytes the view got.
fn pane(
    app: &App<MockRuntime>,
    meta: SessionMeta,
) -> (
    SessionId,
    tokio::sync::mpsc::Sender<TerminalEvent>,
    Arc<AtomicUsize>,
    tokio::sync::mpsc::Receiver<tauminus_app::ports::TerminalInput>,
) {
    let got = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&got);
    let output = Channel::new(move |body| {
        if let InvokeResponseBody::Raw(bytes) = body {
            counted.fetch_add(bytes.len(), Ordering::SeqCst);
        }
        Ok(())
    });
    let sessions = app.state::<Arc<SessionManager>>();
    // The pump is a task on the app's runtime.
    let (id, send, writer) =
        tauri::async_runtime::block_on(async { attach_terminal(&sessions, meta, output) });
    (id, send, got, writer)
}

fn handle(id: SessionId) -> Value {
    json!(SessionHandle::try_from(id).unwrap())
}

fn watch(app: &App<MockRuntime>, id: SessionId) -> Value {
    call(
        app,
        "command_output_watch",
        json!({"session": handle(id), "size": {"cols": 80, "rows": 24}}),
    )
    .unwrap()
}

/// Writes `bytes` as the pane's output and waits until the view has it:
/// the outputs tap heard it first.
fn write(send: &tokio::sync::mpsc::Sender<TerminalEvent>, got: &AtomicUsize, bytes: &[u8]) {
    let want = got.load(Ordering::SeqCst) + bytes.len();
    tauri::async_runtime::block_on(send.send(TerminalEvent::Output(bytes.to_vec()))).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while got.load(Ordering::SeqCst) < want {
        assert!(Instant::now() < deadline, "the view never got the output");
        std::thread::yield_now();
    }
}

/// Waits a moment on the app's runtime, where the timer lives.
fn pause() {
    tauri::async_runtime::block_on(async { tokio::time::sleep(Duration::from_millis(20)).await });
}

fn command(text: &str) -> Vec<u8> {
    format!("\u{1b}]133;A\u{7}$ \u{1b}]133;B\u{7}{text}\r\n\u{1b}]133;C\u{7}").into_bytes()
}

fn record(app: &App<MockRuntime>, id: SessionId, ordinal: u32, host: Option<&str>) -> Value {
    call(
        app,
        "history_record",
        json!({"entry": {
            "host": host, "label": "Local", "command": "ls", "output": "file1",
            "exit": 0, "terminal": handle(id), "mark": {"ordinal": ordinal, "exit": 0}
        }}),
    )
    .unwrap()
}

/// Reads output `id` as `format` on channel `callback`: what came, and
/// whether it was whole.
fn read(
    app: &App<MockRuntime>,
    chunks: &Chunks,
    id: &str,
    format: &str,
    callback: u32,
) -> (Vec<u8>, bool) {
    let done = call(
        app,
        "command_output_read",
        json!({"id": id, "format": format, "onChunk": format!("__CHANNEL__:{callback}")}),
    )
    .unwrap();
    let mut bytes = Vec::new();
    let mut ended = false;
    for (from, chunk) in chunks.try_iter() {
        assert_eq!(from, callback);
        assert!(!ended, "data followed the end marker");
        let chunk = chunk.expect("raw bytes");
        ended = chunk.is_empty();
        bytes.extend(chunk);
    }
    assert!(ended, "the read must end its channel");
    (bytes, done["complete"] == true)
}

#[test]
fn a_kept_output_goes_with_the_entry_that_claims_it_and_reads_back() {
    let (app, _scratch, chunks) = outputs_app("outputs-claim");
    call(&app, "vault_create", json!({"password": "fixture outputs"})).unwrap();
    let (id, send, got, _input) = pane(&app, SessionMeta::local());
    assert_eq!(watch(&app, id), json!({"on": true, "why": null}));
    write(&send, &got, &command("ls"));
    write(&send, &got, b"\x1b[1mfile1\x1b[0m\r\n");
    write(&send, &got, b"\x1b]133;D;0\x07\x1b]133;A\x07$ ");

    let recorded = record(&app, id, 1, None);
    assert_eq!(recorded["recorded"], "stored");
    let output = &recorded["fullOutput"];
    let output_id = output["id"].as_str().unwrap().to_owned();
    assert_eq!(output_id.len(), 32);
    assert_eq!(output["bytes"], 15.0);
    assert_eq!(output["cut"], false);
    assert_eq!(output["kept"], true);
    // Claimed once: the same command again names nothing.
    assert_eq!(record(&app, id, 1, None)["fullOutput"], Value::Null);

    let hits = call(&app, "history_search", json!({"query": {"limit": 5}})).unwrap();
    let named: Vec<_> = hits
        .as_array()
        .unwrap()
        .iter()
        .filter(|hit| hit["fullOutput"]["id"] == output_id.as_str())
        .collect();
    assert_eq!(named.len(), 1);
    assert_eq!(named[0]["fullOutput"]["kept"], true);

    // The writer finishes the file a moment after the command ends.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut callback = 100;
    let text = loop {
        let (text, whole) = read(&app, &chunks, &output_id, "text", callback);
        callback += 1;
        if whole {
            break text;
        }
        assert!(Instant::now() < deadline, "the output never finished");
        pause();
    };
    assert_eq!(text, b"file1\n");
    let (raw, _) = read(&app, &chunks, &output_id, "raw", callback);
    assert_eq!(raw, b"\x1b[1mfile1\x1b[0m\r\n");
    let (records, whole) = read(&app, &chunks, &output_id, "records", callback + 1);
    assert!(whole);
    let mut decoder = tauminus_domain::command_output::RecordDecoder::new();
    let mut played = Vec::new();
    decoder.push(&records, &mut played).unwrap();
    assert!(decoder.ended());
    assert_eq!(played.len(), 3);

    let usage = call(&app, "command_outputs_usage", json!({})).unwrap();
    assert_eq!(usage["files"], 1);
    // Delete all: entries stop naming it, then the file goes.
    assert_eq!(call(&app, "command_outputs_clear", json!({})).unwrap(), 1);
    let usage = call(&app, "command_outputs_usage", json!({})).unwrap();
    assert_eq!(usage, json!({"files": 0, "bytes": 0.0}));
    let hits = call(&app, "history_search", json!({"query": {"limit": 5}})).unwrap();
    assert!(
        hits.as_array()
            .unwrap()
            .iter()
            .all(|hit| hit["fullOutput"].is_null())
    );
}

#[test]
fn an_output_the_history_does_not_keep_is_not_named() {
    let (app, _scratch, _chunks) = outputs_app("outputs-dropped");
    call(&app, "vault_create", json!({"password": "fixture outputs"})).unwrap();
    let (id, send, got, _input) = pane(&app, SessionMeta::local());
    assert_eq!(watch(&app, id)["on"], true);
    write(&send, &got, &command("ls"));
    write(&send, &got, b"x\r\n\x1b]133;D;0\x07");
    // History off: dropped, and the output with it.
    call(
        &app,
        "settings_set",
        json!({"id": "history.enabled", "value": {"bool": false}}),
    )
    .unwrap();
    let recorded = record(&app, id, 1, None);
    assert_eq!(recorded, json!({"recorded": "dropped", "fullOutput": null}));
    call(
        &app,
        "settings_set",
        json!({"id": "history.enabled", "value": {"bool": true}}),
    )
    .unwrap();
    assert_eq!(record(&app, id, 1, None)["fullOutput"], Value::Null);
    // The entry's host must be the pane's: a local pane's output never
    // goes with a saved host's entry.
    write(&send, &got, &command("two"));
    write(&send, &got, b"y\r\n\x1b]133;D;0\x07");
    let saved = call(
        &app,
        "host_save",
        json!({"host": {"label": "web", "address": "web.test"}}),
    )
    .unwrap();
    let host = saved["hosts"][0]["id"].as_str().unwrap().to_owned();
    // Kept as an entry, so it is the host check that refuses the output.
    let mismatched = record(&app, id, 2, Some(&host));
    assert_eq!(mismatched["recorded"], "stored");
    assert_eq!(mismatched["fullOutput"], Value::Null);
    assert_eq!(record(&app, id, 2, None)["fullOutput"], Value::Null);
}

fn ssh_meta(host: &str) -> SessionMeta {
    SessionMeta {
        host: Some(SavedHost {
            id: HostId::parse(host).unwrap(),
            identity: None,
            login: Endpoint::new(
                UserName::parse("ops").unwrap(),
                HostName::parse("web.test").unwrap(),
                22,
            )
            .unwrap(),
        }),
        ..SessionMeta::of(SessionKind::Ssh)
    }
}

#[test]
fn the_settings_and_the_saved_host_decide_and_any_doubt_keeps_none() {
    let (app, _scratch, _chunks) = outputs_app("outputs-policy");
    call(&app, "vault_create", json!({"password": "fixture outputs"})).unwrap();
    let why = |meta: SessionMeta| {
        let (id, _send, _got, _input) = pane(&app, meta);
        watch(&app, id)["why"].clone()
    };
    let set = |id: &str, value: Value| {
        call(&app, "settings_set", json!({"id": id, "value": value})).unwrap();
    };
    assert_eq!(why(SessionMeta::local()), Value::Null);
    set("history.keepFullOutput", json!({"bool": false}));
    assert_eq!(why(SessionMeta::local()), "disabled");
    set("history.keepFullOutput", json!({"bool": true}));
    set("terminal.shellIntegration", json!({"bool": false}));
    assert_eq!(why(SessionMeta::local()), "disabled");
    set("terminal.shellIntegration", json!({"bool": true}));
    // Serial lines and Mosh keep none.
    assert_eq!(why(SessionMeta::of(SessionKind::Serial)), "pane");

    // A Telnet pane whose host the backend does not know keeps none.
    assert_eq!(why(SessionMeta::of(SessionKind::Telnet)), "hostHistoryOff");
    // A saved host that is gone keeps none.
    let gone = "0123456789abcdef0123456789abcdef";
    assert_eq!(why(ssh_meta(gone)), "hostHistoryOff");

    let save = |host: Value| {
        call(&app, "host_save", json!({"host": host})).unwrap()["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|saved| saved["label"] == host["label"])
            .unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    let web = save(json!({"label": "web", "address": "web.test"}));
    assert_eq!(why(ssh_meta(&web)), Value::Null);
    let quiet =
        save(json!({"label": "quiet", "address": "quiet.test", "settings": {"history": false}}));
    assert_eq!(why(ssh_meta(&quiet)), "hostHistoryOff");
    // A prod host keeps none unless its own history is on.
    let prod = save(json!({"label": "prod", "address": "prod.test", "tags": ["prod"]}));
    assert_eq!(why(ssh_meta(&prod)), "prod");
    let own = save(json!({
        "label": "prod-own", "address": "own.test", "tags": ["prod"], "settings": {"history": true}
    }));
    assert_eq!(why(ssh_meta(&own)), Value::Null);

    // A Telnet pane follows the host it opened from.
    let outputs = app.state::<crate::command_outputs::Outputs>();
    let (telnet, _send, _got, _input) = pane(&app, SessionMeta::of(SessionKind::Telnet));
    outputs.telnet_opened(telnet, HostId::parse(&prod).unwrap());
    assert_eq!(watch(&app, telnet)["why"], "prod");
    let (telnet, _send, _got, _input) = pane(&app, SessionMeta::of(SessionKind::Telnet));
    outputs.telnet_opened(telnet, HostId::parse(&web).unwrap());
    assert_eq!(watch(&app, telnet)["why"], Value::Null);
}

#[test]
fn a_changed_setting_stops_a_watched_pane_keeping_output() {
    let (app, _scratch, _chunks) = outputs_app("outputs-follow");
    call(&app, "vault_create", json!({"password": "fixture outputs"})).unwrap();
    let (id, send, got, _input) = pane(&app, SessionMeta::local());
    assert_eq!(watch(&app, id)["on"], true);
    call(
        &app,
        "settings_set",
        json!({"id": "history.keepFullOutput", "value": {"bool": false}}),
    )
    .unwrap();
    // The backend watches the pane again on each change, from a task of
    // its own; done here directly, so the command below runs after it.
    tauri::async_runtime::block_on(crate::command_outputs::refresh(app.handle()));
    write(&send, &got, &command("ls"));
    write(&send, &got, b"x\r\n\x1b]133;D;0\x07");
    call(
        &app,
        "settings_set",
        json!({"id": "history.keepFullOutput", "value": {"bool": true}}),
    )
    .unwrap();
    assert_eq!(record(&app, id, 1, None)["fullOutput"], Value::Null);
    let usage = call(&app, "command_outputs_usage", json!({})).unwrap();
    assert_eq!(usage["files"], 0);
}

#[test]
fn reads_check_the_id_and_need_the_vault_open() {
    let (app, _scratch, _chunks) = outputs_app("outputs-read");
    let read = |id: &str| {
        call(
            &app,
            "command_output_read",
            json!({"id": id, "format": "text", "onChunk": "__CHANNEL__:200"}),
        )
        .unwrap_err()
    };
    // Never a path: an id is 32 hex digits.
    assert_eq!(read("../../vault")["code"], "invalid_argument");
    assert_eq!(
        read("0123456789ABCDEF0123456789ABCDEF")["code"],
        "invalid_argument"
    );
    call(&app, "vault_create", json!({"password": "fixture outputs"})).unwrap();
    assert_eq!(
        read("0123456789abcdef0123456789abcdef")["code"],
        "not_found"
    );
    call(&app, "vault_lock", json!({})).unwrap();
    assert_eq!(
        read("0123456789abcdef0123456789abcdef")["code"],
        "vault_locked"
    );
    // Delete all needs the history, which needs the vault.
    assert_eq!(
        call(&app, "command_outputs_clear", json!({})).unwrap_err()["code"],
        "vault_locked"
    );
}

#[test]
fn retention_follows_the_settings_and_never_outlives_the_history() {
    let (app, _scratch, _chunks) = outputs_app("outputs-retention");
    let settings = app.state::<crate::settings::Settings>();
    let book = settings.book().unwrap();
    let day = 24 * 60 * 60 * 1000;
    let policy = crate::command_outputs::retention(book);
    assert_eq!(policy.max_age_ms, 30 * day);
    assert_eq!(policy.max_bytes, 2 << 30);
    let set = |id: &str, value: i64| {
        call(
            &app,
            "settings_set",
            json!({"id": id, "value": {"int": value}}),
        )
        .unwrap();
    };
    set("history.retentionDays", 7);
    set("history.fullOutputMiB", 64);
    let policy = crate::command_outputs::retention(book);
    assert_eq!(policy.max_age_ms, 7 * day);
    assert_eq!(policy.max_bytes, 64 << 20);
    // 0 keeps the history until its size limit: the output's own days rule.
    set("history.retentionDays", 0);
    set("history.fullOutputDays", 90);
    assert_eq!(crate::command_outputs::retention(book).max_age_ms, 90 * day);
}

#[test]
fn a_claim_after_the_session_ended_is_checked_as_the_pane_was() {
    let (app, _scratch, _chunks) = outputs_app("outputs-ended");
    call(&app, "vault_create", json!({"password": "fixture outputs"})).unwrap();
    let saved = call(
        &app,
        "host_save",
        json!({"host": {"label": "web", "address": "web.test"}}),
    )
    .unwrap();
    let host = saved["hosts"][0]["id"].as_str().unwrap().to_owned();
    let (id, send, got, _input) = pane(&app, SessionMeta::local());
    assert_eq!(watch(&app, id)["on"], true);
    for (name, end) in [("one", 1), ("two", 2)] {
        write(&send, &got, &command(name));
        write(&send, &got, format!("{end}\r\n\x1b]133;D;0\x07").as_bytes());
    }
    // The session ends; its last commands are recorded just after.
    tauri::async_runtime::block_on(send.send(TerminalEvent::Exited { code: Some(0) })).unwrap();
    drop(send);
    let sessions = app.state::<Arc<SessionManager>>();
    for _ in 0..250 {
        if sessions.meta(id).is_err() {
            break;
        }
        pause();
    }
    assert!(sessions.meta(id).is_err());
    // Another host's entry never gets this pane's output, ended or not.
    let mismatched = record(&app, id, 1, Some(&host));
    assert_eq!(mismatched["recorded"], "stored");
    assert_eq!(mismatched["fullOutput"], Value::Null);
    assert!(record(&app, id, 2, None)["fullOutput"]["id"].is_string());
}

#[test]
fn a_pane_watched_before_the_vault_existed_keeps_output_once_it_does() {
    let (app, _scratch, _chunks) = outputs_app("outputs-unlock");
    let (id, send, got, _input) = pane(&app, SessionMeta::local());
    assert_eq!(watch(&app, id), json!({"on": false, "why": "noVault"}));
    call(&app, "vault_create", json!({"password": "fixture outputs"})).unwrap();
    // The unlock watches the pane again from a task of its own: each try
    // is a new command, kept once that has happened.
    let deadline = Instant::now() + Duration::from_secs(10);
    for ordinal in 1.. {
        write(&send, &got, &command("ls"));
        write(&send, &got, b"x\r\n\x1b]133;D;0\x07");
        if record(&app, id, ordinal, None)["fullOutput"]["id"].is_string() {
            break;
        }
        assert!(Instant::now() < deadline, "the pane never kept output");
        pause();
    }
}
