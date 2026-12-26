// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tauminus_app::Files;
use tauminus_app::notify::TransferNotice;
use tauminus_domain::HostId;
use tauri::test::MockRuntime;
use tauri::{App, Manager as _};
use tokio::sync::broadcast;

use super::status_subscriptions::app_with_events;
use super::{SecretFlowCanaries, call, project_with_remote, save_password_identity};

#[cfg(target_os = "linux")]
use super::sshd;

const MASTER: &str = "fixture-228-transfer-vault-master";
const PASSWORD: &str = "fixture-228-transfer-identity-password";
const TOKEN: &str = "fixture-228-transfer-git-token";
const BODY_ONLY: &str = "fixture-228-transfer-body-only";
const NOTE: &str = "notes.txt";
const WAIT: Duration = Duration::from_secs(10);

fn queue_note(app: &App<MockRuntime>, plan: u32, source: &Path, into: &Path) -> u64 {
    call(
        app,
        "transfer_sftp_file",
        json!({"plan": plan, "spec": {"from": null, "path": source, "to": null, "into": into,
            "name": NOTE, "replace": null}}),
    )
    .unwrap()
    .as_u64()
    .unwrap()
}

fn transfer_row(app: &App<MockRuntime>, id: u64) -> Value {
    let rows = call(app, "transfers_status", json!({})).unwrap();
    rows.as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap()
        .clone()
}

fn expect_completion(events: &mut broadcast::Receiver<(Option<HostId>, TransferNotice)>) {
    let event = tauri::async_runtime::block_on(async {
        tokio::time::timeout(WAIT, events.recv())
            .await
            .unwrap()
            .unwrap()
    });
    assert_eq!(event, (None, TransferNotice::Completed));
}

fn copy_folder(
    app: &App<MockRuntime>,
    plan: u32,
    source: &Path,
    into: &Path,
    events: &mut broadcast::Receiver<(Option<HostId>, TransferNotice)>,
) {
    let staged = call(
        app,
        "local_change",
        json!({"plan": plan, "change": {"kind": "transferMkdir", "parent": into, "name": "release",
            "local_source": true, "mode": null, "modified": null}}),
    )
    .unwrap();
    let folder = staged["id"].as_u64().unwrap();
    call(app, "transfer_pause", json!({"id": folder})).unwrap();
    assert_eq!(transfer_row(app, folder)["status"]["kind"], "paused");

    let child = queue_note(
        app,
        plan,
        source,
        Path::new(staged["workPath"].as_str().unwrap()),
    );
    expect_completion(events);
    let file = transfer_row(app, child);
    assert_eq!(file["status"]["kind"], "completed");
    assert_eq!(file["direction"], "download");
    assert_eq!(file["name"], NOTE);
    assert_eq!(Path::new(file["source"].as_str().unwrap()), source);
    assert_eq!(file["hosts"], json!([]));
    assert_eq!(file["publicationPending"], true);
    assert_eq!(file["destination"], json!(into.join("release").join(NOTE)));
    let size = u32::try_from(fs::metadata(source).unwrap().len()).unwrap();
    assert_eq!(file["done"], f64::from(size));
    assert_eq!(file["done"], file["total"]);
    assert!(!into.join("release").exists());

    call(
        app,
        "transfer_resume",
        json!({"id": folder, "onPrompt": "__CHANNEL__:51"}),
    )
    .unwrap();
    assert_eq!(transfer_row(app, folder)["status"]["kind"], "queued");
    call(
        app,
        "local_change",
        json!({"plan": plan, "change": {"kind": "sealDirectory", "id": folder, "children": [child]}}),
    )
    .unwrap();
    expect_completion(events);
    let published = transfer_row(app, folder);
    assert_eq!(published["status"]["kind"], "completed");
    assert_eq!(published["destination"], json!(into.join("release")));
    assert_eq!(transfer_row(app, child)["publicationPending"], false);
}

fn copy_again(app: &App<MockRuntime>, plan: u32, source: &Path, into: &Path) -> u64 {
    let existing = call(
        app,
        "transfer_existing_entries",
        json!({"plan": plan, "id": null, "folder": into, "names": [NOTE], "fingerprint": true}),
    )
    .unwrap();
    assert_eq!(existing.as_array().unwrap().len(), 1);
    assert_eq!(existing[0]["name"], NOTE);
    assert_eq!(existing[0]["kind"], "file");
    let replaceable = existing[0]["canReplace"].as_bool().unwrap();
    assert_eq!(
        existing[0]["digest"].as_str().map(str::len),
        replaceable.then_some(64)
    );
    let id = queue_note(app, plan, source, into);
    let deadline = Instant::now() + WAIT;
    let revision = loop {
        let row = transfer_row(app, id);
        let status = &row["status"];
        if status["kind"] == "conflict" && status["can_replace"] == replaceable {
            assert_eq!(status["reason"], "The destination already exists");
            break row["revision"].as_u64().unwrap();
        }
        assert!(matches!(
            status["kind"].as_str(),
            Some("queued" | "transferring" | "conflict")
        ));
        assert!(
            Instant::now() < deadline,
            "waiting for the destination check"
        );
        tauri::async_runtime::block_on(async {
            tokio::time::sleep(Duration::from_millis(10)).await;
        });
    };
    let resolve = |revision| {
        call(
            app,
            "transfer_resolve",
            json!({"id": id, "revision": revision, "choice": "keepBoth",
                "prompts": "__CHANNEL__:52"}),
        )
    };
    let stale = revision.checked_sub(1).unwrap();
    assert_eq!(resolve(stale).unwrap_err()["code"], "not_allowed");
    assert_eq!(resolve(revision).unwrap(), Value::Null);
    id
}

fn acknowledge_copy(app: &App<MockRuntime>, id: u64, revision: u64) {
    call(
        app,
        "settings_set",
        json!({"id": "files.historyKeep", "value": {"int": 0}}),
    )
    .unwrap();
    let ack = |revision: u64| {
        call(
            app,
            "transfers_ack",
            json!({"acks": [{"id": id, "revision": revision}]}),
        )
        .unwrap()
    };
    assert_eq!(ack(revision.checked_sub(1).unwrap()), Value::Null);
    assert_eq!(transfer_row(app, id)["revision"], revision);
    assert_eq!(ack(revision), Value::Null);
    let remaining = call(app, "transfers_status", json!({})).unwrap();
    let rows = remaining.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row["id"] != id));
}

#[test]
fn paused_directory_cancellation_dispatches_cleanup_off_the_ui_thread() {
    let (app, scratch, _prompts) = app_with_events("cancel-paused-directory");
    let source = scratch.0.join("sample.txt");
    let into = scratch.0.join("out");
    fs::write(&source, b"source").unwrap();
    fs::create_dir(&into).unwrap();
    let grants = app.state::<crate::files::grants::TransferGrants>();
    let plan = grants.selected_plan(&source, &into);
    for name in ["single", "group"] {
        let row = call(
            &app,
            "local_change",
            json!({"plan": plan, "change": {"kind": "transferMkdir", "parent": into,
                "name": name, "local_source": true, "mode": null, "modified": null}}),
        )
        .unwrap();
        let id = row["id"].as_u64().unwrap();
        let work = Path::new(row["workPath"].as_str().unwrap());
        call(&app, "transfer_pause", json!({"id": id})).unwrap();
        assert_eq!(transfer_row(&app, id)["status"]["kind"], "paused");
        if name == "single" {
            assert_eq!(
                call(&app, "transfer_cancel", json!({"id": id})).unwrap(),
                true
            );
        } else {
            assert_eq!(
                call(&app, "transfer_cancel_group", json!({"ids": [id]})).unwrap(),
                1
            );
        }
        let started = Instant::now();
        while work.exists() {
            assert!(started.elapsed() < WAIT, "cancelled staging folder remains");
            tauri::async_runtime::block_on(async {
                tokio::time::sleep(Duration::from_millis(10)).await;
            });
        }
        assert!(!into.join(name).exists());
    }
    assert_eq!(fs::read(source).unwrap(), b"source");
}

#[test]
fn local_project_transfer_reports_progress_and_preserves_both_copies() {
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD, TOKEN, BODY_ONLY]);
    if canaries.checked_child(local_project_transfer_reports_progress_and_preserves_both_copies) {
        return;
    }
    let (app, scratch, prompts) = app_with_events("local-project-transfer");
    app.manage(canaries);
    save_password_identity(&app, MASTER, PASSWORD);
    let origin = format!("https://fixture:{TOKEN}@build.invalid/repo.git");
    let project = project_with_remote(&app, &scratch, &origin);
    let source = scratch.0.join("home/repo/release");
    let into = scratch.0.join("export");
    fs::create_dir(&source).unwrap();
    fs::create_dir(&into).unwrap();
    let body = format!("Public build log\n{BODY_ONLY}\n");
    fs::write(source.join(NOTE), &body).unwrap();
    let listed = call(
        &app,
        "fs_list",
        json!({"projectId": project, "path": "release"}),
    )
    .unwrap();
    let [note] = listed["entries"].as_array().unwrap().as_slice() else {
        panic!("expected the selected project file");
    };
    assert_eq!(note["name"], NOTE);
    assert_eq!(note["kind"], "file");
    let source = source.join(note["rawName"].as_str().unwrap());
    // The native user selection precedes enqueue, as it does in the SFTP pane.
    let grants = app.state::<crate::files::grants::TransferGrants>();
    let plan = grants.selected_plan(&source, &into);
    let mut events = app.state::<Arc<Files>>().notice_events();
    copy_folder(&app, plan, &source, &into, &mut events);

    let folder = into.join("release");
    let original = folder.join(NOTE);
    assert_eq!(fs::read(&original).unwrap(), body.as_bytes());
    fs::write(&original, b"locally edited notes\n").unwrap();
    let duplicate = copy_again(&app, plan, &source, &folder);
    expect_completion(&mut events);
    let copy = folder.join("notes (1).txt");
    let row = transfer_row(&app, duplicate);
    assert_eq!(row["status"]["kind"], "completed");
    assert_eq!(row["destination"], json!(copy));
    assert_eq!(fs::read(&original).unwrap(), b"locally edited notes\n");
    assert_eq!(fs::read(&copy).unwrap(), body.as_bytes());
    acknowledge_copy(&app, duplicate, row["revision"].as_u64().unwrap());
    assert_eq!(call(&app, "transfers_clear_history", json!({})).unwrap(), 2);
    assert_eq!(
        call(&app, "transfers_status", json!({})).unwrap(),
        json!([])
    );
    assert_eq!(fs::read(copy).unwrap(), body.as_bytes());
    assert!(matches!(
        events.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
    assert_eq!(prompts.try_iter().count(), 0);
}

#[cfg(target_os = "linux")]
#[test]
fn transfer_upload_replies_exclude_vault_secrets() {
    let Some(sshd) = sshd::sshd_binary() else {
        return;
    };
    let Some((app, scratch)) = super::app_with_saved_credentials(
        "files-pane-upload",
        transfer_upload_replies_exclude_vault_secrets,
    ) else {
        return;
    };
    sshd::keygen(&scratch.0, &["-q", "-t", "ed25519", "-N", "", "-f", "id"]);
    let server = sshd::Sshd::start(
        &sshd,
        &[&scratch.0.join("id.pub")],
        None,
        sshd::SshdOptions {
            extra: vec!["Subsystem sftp internal-sftp".into()],
            ..Default::default()
        },
    );
    fs::write(
        scratch.0.join("home/.ssh/known_hosts"),
        format!("[127.0.0.1]:{} {}", server.port, server.host_public_key()),
    )
    .unwrap();
    let hosts = call(
        &app,
        "host_save",
        json!({"host": {"label": "Upload fixture", "address": "127.0.0.1", "settings": {
            "user": sshd::current_user(), "port": server.port, "identityFiles": [scratch.0.join("id")],
            "identitiesOnly": true
        }}}),
    )
    .unwrap();
    let host = hosts["hosts"][0]["id"].as_str().unwrap();
    let opened = call(
        &app,
        "sftp_open",
        json!({"host": host, "onPrompt": "__CHANNEL__:61", "onClosed": "__CHANNEL__:62"}),
    )
    .unwrap();
    let session = opened["id"].as_u64().unwrap();
    let source = scratch.0.join(NOTE);
    let into = scratch.0.join("incoming");
    let body = b"Release notes\n";
    fs::write(&source, body).unwrap();
    fs::create_dir(&into).unwrap();
    // The user picked the file and approved the remote folder, as the SFTP pane asks.
    let plan = app
        .state::<crate::files::grants::TransferGrants>()
        .upload_plan(&source, u32::try_from(session).unwrap(), &into);
    let upload = || {
        call(
            &app,
            "transfer_sftp_file",
            json!({"spec":{"from":null,"path":source,"to":session,"into":into,"name":NOTE,"replace":null},"plan":plan}),
        )
    };
    let mut notices = app.state::<Arc<Files>>().notice_events();
    let id = tauri::async_runtime::block_on(async {
        let id = upload().unwrap().as_u64().unwrap();
        let (owner, status) = tokio::time::timeout(WAIT, notices.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(owner.as_ref().map(HostId::as_str), Some(host));
        assert_eq!(status, TransferNotice::Completed);
        id
    });
    let row = transfer_row(&app, id);
    assert_eq!(row["direction"], "upload");
    assert_eq!(row["status"]["kind"], "completed");
    assert_eq!(fs::read(into.join(NOTE)).unwrap(), body);

    // Closing the session ends its approval of the remote folder.
    call(&app, "sftp_close", json!({"id": session})).unwrap();
    assert_eq!(upload().unwrap_err(), closed_session_refusal());
}

/// The reply to a transfer into a folder of a closed SFTP session: closing
/// it released the remote folders approved in every plan.
#[cfg(target_os = "linux")]
pub(super) fn closed_session_refusal() -> Value {
    json!({"code": "invalid_argument",
        "message": "Choose this transfer location in the native dialog", "class": null})
}
