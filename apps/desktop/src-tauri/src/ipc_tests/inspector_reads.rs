// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;

use serde_json::{Value, json};
use tauminus_domain::project_files::MAX_EDIT_BYTES;
use tauri::ipc::{CallbackFn, InvokeResponseBody};
use tauri::test::{MockRuntime, mock_builder};
use tauri::{App, Manager as _};

use super::{SecretFlowCanaries, call, editor_project};

const MASTER: &str = "fixture-228-inspector-master";
const PASSWORD: &str = "fixture-228-inspector-password";
const KEY_BODY: &str = "fixture-228-inspector-key-body-ready";

fn seed(app: &App<MockRuntime>, root: &Path) {
    call(app, "vault_create", json!({"password": MASTER})).unwrap();
    let id = call(
        app,
        "identity_save",
        json!({"identity": {"name": "Inspector fixture", "password": PASSWORD}}),
    )
    .unwrap();
    let identities = call(app, "identities_list", json!({})).unwrap();
    assert!(id.is_string());
    assert_eq!(identities[0]["id"], id);
    assert_eq!(identities[0]["hasPassword"], true);

    std::fs::write(root.join("id_ed25519"), KEY_BODY).unwrap();
    let prefix = b"state: ready\n";
    let mut log = vec![b'.'; usize::try_from(MAX_EDIT_BYTES + 1).unwrap()];
    log[..prefix.len()].copy_from_slice(prefix);
    std::fs::write(root.join("public.log"), log).unwrap();
}

#[test]
fn only_public_file_contents_reach_the_inspector() {
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD, KEY_BODY]);
    if canaries.checked_child(only_public_file_contents_reach_the_inspector) {
        return;
    }
    let (send, chunks) = std::sync::mpsc::channel();
    let builder = mock_builder().channel_interceptor(move |_, CallbackFn(id), _, body| {
        let bytes = if let InvokeResponseBody::Raw(bytes) = body {
            Some(bytes.clone())
        } else {
            None
        };
        send.send((id, bytes)).unwrap();
        true
    });
    let (app, _dir, root, project, scope) = editor_project("inspector-reads", builder);
    app.manage(canaries);
    seed(&app, &root);
    let read = |scope: &Value, path: &str, callback: u32| {
        call(
            &app,
            "inspector_read",
            json!({"projectId": project, "scope": scope, "path": path,
                "onData": format!("__CHANNEL__:{callback}")}),
        )
    };
    let range = |path: &str, callback: u32| {
        call(
            &app,
            "inspector_read_range",
            json!({"projectId": project, "scope": scope, "path": path,
                "range": {"offset": 7, "length": 5}, "onData": format!("__CHANNEL__:{callback}")}),
        )
    };
    let search = |path: &str, meta: &Value| {
        call(
            &app,
            "inspector_search_range",
            json!({"projectId": project, "scope": scope, "path": path,
            "offset": 0, "query": "ready", "version": {
                "encoding": "UTF-8", "bom": "none",
                "size": std::fs::metadata(root.join(path)).unwrap().len(),
                "modified": meta["entry"]["modified"]
            }}),
        )
    };
    let text = read(&scope, "notes.txt", 31).unwrap();
    assert_eq!(text["kind"], "text");
    assert_eq!(text["byteLength"], json!(8.0));
    let log = read(&scope, "public.log", 32).unwrap();
    assert_eq!(log["kind"], "readOnlyRange");
    let page = range("public.log", 33).unwrap();
    assert_eq!(page["entry"], log["entry"]);
    assert_eq!(page["length"], json!(5.0));
    assert_eq!(
        search("public.log", &log).unwrap(),
        json!({"matches": [7], "windows1252Matches": [], "invalidUtf8": false})
    );
    let mut stale = scope.clone();
    stale["context"] = json!("previous context");
    assert_eq!(
        read(&stale, "notes.txt", 34).unwrap_err()["code"],
        "unavailable"
    );
    let pdf = b"%PDF-1.7\nfixture";
    std::fs::write(root.join("report.pdf"), pdf).unwrap();
    let preview = read(&scope, "report.pdf", 37).unwrap();
    assert_eq!(preview["kind"], "pdf");
    assert_eq!(preview["byteLength"], json!(16.0));
    let private = read(&scope, "id_ed25519", 35).unwrap();
    assert_eq!(private["kind"], "metadataOnly");
    assert_eq!(private["reason"], "privateKey");
    assert_eq!(private["entry"]["name"], "id_ed25519");
    for error in [
        range("id_ed25519", 36).unwrap_err(),
        search("id_ed25519", &private).unwrap_err(),
    ] {
        assert_eq!(error["code"], "not_allowed");
        assert!(error["message"].as_str().unwrap().contains("private key"));
    }

    assert!(
        chunks.try_iter().collect::<Vec<_>>()
            == [
                (31, Some(b"one\ntwo\n".to_vec())),
                (33, Some(b"ready".to_vec())),
                (37, Some(pdf.to_vec()))
            ],
        "unexpected Inspector output or callback"
    );
}
