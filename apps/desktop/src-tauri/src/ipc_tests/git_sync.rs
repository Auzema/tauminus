// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use flate2::read::DeflateDecoder;
use serde_json::{Value, json};
use tauminus_sync::{
    doc::Doc,
    git::BRANCH,
    seal::SyncKey,
    target::{KEY, parse_object},
};
use tauri::Manager as _;

use super::status_subscriptions::{app_with_events, expect_delivery, finish_status};
use super::{Scratch, SecretFlowCanaries, call, run_test_git, save_password_identity, sync_now};

const REMOTE: &str = "sync.invalid:release.git";
const MASTER: &str = "fixture-228-git-vault-master";
const PASSWORD: &str = "fixture-228-git-identity-password";
const PASSPHRASE: &str = "fixture-228-git-sync-passphrase";
const BODY: &str = "echo release-receipt";
const BARE: &str = "TAUMINUS_TEST_BARE_SYNC_REPOSITORY";

// Git speaks its normal pack protocol to two local Git processes. No SSH client runs.
fn transport(command: &mut Command) -> Scratch {
    let dir = std::env::temp_dir().join(format!("tauminus-git-receiver-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let scratch = Scratch(dir, None);
    let bare = scratch.0.join("release.git");
    run_test_git(
        &scratch.0,
        &["init", "--bare", "--template=", "--quiet", "release.git"],
    );
    let ssh = scratch.0.join("fixture-ssh");
    std::fs::write(
        &ssh,
        r#"#!/bin/sh
[ "$#" = 2 ] && [ "$1" = sync.invalid ] || exit 2
case "$2" in
    "git-upload-pack 'release.git'") exec git upload-pack "$TAUMINUS_TEST_BARE_SYNC_REPOSITORY" ;;
    "git-receive-pack 'release.git'") exec git receive-pack "$TAUMINUS_TEST_BARE_SYNC_REPOSITORY" ;;
    *) exit 2 ;;
esac
"#,
    )
    .unwrap();
    std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
    command
        .env(BARE, bare)
        .env_remove("GIT_SSH_COMMAND")
        .env("GIT_SSH", ssh)
        .env("GIT_SSH_VARIANT", "simple")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null");
    scratch
}

fn check_published(bare: &Path, id: &str, canaries: &SecretFlowCanaries) {
    let contents = run_test_git(bare, &["cat-file", "--batch-all-objects", "--batch"]);
    canaries.check("bare Git objects", &contents);
    SecretFlowCanaries(vec![BODY]).check("bare Git objects", &contents);
    let blob = |name: &str| run_test_git(bare, &["show", &format!("{BRANCH}:{name}")]);
    let key = SyncKey::unwrap(&blob(KEY), PASSPHRASE).unwrap();
    let tree = run_test_git(bare, &["ls-tree", "-r", "--name-only", BRANCH]);
    let names = String::from_utf8(tree).unwrap();
    let mut found = false;
    for name in names.lines().filter(|name| *name != KEY) {
        let (device, seq) = parse_object(name).unwrap();
        let packed = key.open(name, &blob(name)).unwrap();
        let mut payload: Value =
            serde_json::from_reader(DeflateDecoder::new(packed.as_slice())).unwrap();
        canaries.check_json("opened Git document", &payload);
        assert_eq!(payload["device"], device);
        assert_eq!(payload["seq"], seq);
        let doc: Doc = serde_json::from_value(payload["doc"].take()).unwrap();
        if let Some(record) = doc.records.get(&format!("snippet:{id}")) {
            assert!(record.alive());
            assert_eq!(record.values()["body"], BODY);
            found = true;
        }
    }
    assert!(
        found,
        "selected snippet missing from the saved Git repository"
    );
}

#[test]
fn saved_git_sync_delivers_success_and_publishes_the_encrypted_snippet() {
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD, PASSPHRASE]);
    if canaries.checked_child_with(
        saved_git_sync_delivers_success_and_publishes_the_encrypted_snippet,
        transport,
    ) {
        return;
    }
    let bare = PathBuf::from(std::env::var_os(BARE).unwrap());
    let (app, _scratch, events) = app_with_events("saved-git-success");
    app.manage(canaries.clone());
    save_password_identity(&app, MASTER, PASSWORD);
    let mut prefs = call(&app, "sync_status", json!({})).unwrap()["preferences"].clone();
    prefs["automatic"] = false.into();
    prefs["credentials"] = false.into();
    call(&app, "sync_preferences", json!({"preferences":prefs})).unwrap();
    let setup = json!({"kind":"on","through":"git","shown":REMOTE});
    let created = call(
        &app,
        "sync_create",
        json!({"target": {"kind": "git", "address": REMOTE}, "passphrase": PASSPHRASE}),
    )
    .unwrap();
    assert_eq!(created["setup"], setup);
    call(&app, "vault_lock", json!({})).unwrap();
    call(&app, "vault_unlock", json!({"password":MASTER})).unwrap();
    assert_eq!(
        call(&app, "sync_status", json!({})).unwrap()["setup"],
        setup
    );
    call(&app, "sync_listen", json!({"onStatus":"__CHANNEL__:41"})).unwrap();
    let snippets = call(
        &app,
        "snippet_save",
        json!({"snippet": {"name": "Git release", "body": BODY}}),
    )
    .unwrap();
    let entry = snippets
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["body"] == BODY)
        .unwrap();
    let id = entry["id"].as_str().unwrap();
    let complete = |e: &Value| {
        e["setup"] == setup
            && e["running"] == false
            && e["pending"] == false
            && e["offline"] == false
            && e["lastSuccess"].as_f64().is_some_and(|t| t > 0.0)
            && e["last"].get("error").is_some_and(Value::is_null)
    };
    let synced = sync_now(&app);
    assert!(complete(&synced), "saved Git sync did not finish: {synced}");
    prefs["automatic"] = true.into();
    call(&app, "sync_preferences", json!({"preferences":prefs})).unwrap();
    expect_delivery(&events, &canaries, [41], |event| {
        event["preferences"]["automatic"] == true
            && event["setup"] == setup
            && event["running"] == true
    });
    expect_delivery(&events, &canaries, [41], |event| {
        event["preferences"]["automatic"] == true && complete(event)
    });
    assert!(complete(&call(&app, "sync_status", json!({})).unwrap()));
    finish_status(&app, &events, &canaries, vec![]);
    check_published(&bare, id, &canaries);
}
