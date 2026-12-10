// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use flate2::read::DeflateDecoder;
use serde_json::{Value, json};
use tauminus_app::{ports::SyncTarget, vault::Vault};
use tauminus_sync::{
    doc::Doc,
    seal::SyncKey,
    target::{KEY, parse_object},
};
use tauri::Manager as _;

use super::status_subscriptions::{app_with_events, expect_delivery};
use super::{SecretFlowCanaries, call, save_password_identity, sync_now};
#[path = "../../../../../crates/tauminus-sync/tests/support/s3_bucket.rs"]
mod s3_bucket;
#[path = "../../../../../crates/tauminus-sync/src/s3/sign.rs"]
mod sign;
use s3_bucket::{Bucket, KEY_ID};

/// A loopback-only target. The log includes every request received,
/// including reads and refused requests.
pub(super) fn recovery_receiver() -> (Value, impl Fn() -> Vec<(String, String, bool)>) {
    let bucket = Arc::new(Bucket::default());
    let endpoint = Arc::clone(&bucket).serve();
    let target = json!({"kind":"s3","s3":{
        "endpoint":endpoint,"region":"us-east-1","bucket":"bucket","prefix":"recovery-fixture",
        "keyId":KEY_ID,"secret":"synthetic-backup-receiver-signing-secret"
    }});
    (target, move || bucket.seen.lock().unwrap().clone())
}

const MASTER: &str = "fixture-228-s3-vault-password";
const PASSWORD: &str = r"fixture-228\s3-local-login";
const SIGNING_SECRET: &str = "fixture-228-s3-signing-secret";
const PASSPHRASE: &str = "fixture-228-s3-sync-passphrase";
const LABEL: &str = "Quarterly local report";
const BODY: &str = "echo public-s3-report-228";

pub(super) fn completed(status: &Value, setup: &Value) -> bool {
    status.get("setup") == Some(setup)
        && status["running"] == false
        && status["pending"] == false
        && status["offline"] == false
        && status["lastSuccess"].as_f64().is_some_and(|at| at > 0.0)
        && status["last"].get("error").is_some_and(Value::is_null)
}

fn check_signed_put(bucket: &Bucket, object: &str, body: &[u8]) {
    let puts = bucket.put_headers.lock().unwrap();
    let (target, headers) = puts
        .get_key_value(&format!("/bucket/{object}"))
        .expect("successful PUT of the snippet object");
    let path: Vec<_> = target.split('/').skip(1).collect();
    let request = sign::Request {
        method: "PUT",
        host: &headers["host"],
        path: &path,
        query: &[],
        headers: &[("if-none-match", &headers["if-none-match"])],
        payload: body,
    };
    let sign_with =
        |secret: &str, date: &str| sign::sign(&request, "us-east-1", KEY_ID, secret, date);
    let expected = sign_with(SIGNING_SECRET, &headers["x-amz-date"]);
    assert!(
        headers["x-amz-content-sha256"] == expected.payload_hash,
        "PUT digest does not match its stored bytes"
    );
    assert!(
        headers["authorization"] == expected.authorization,
        "PUT signature does not match the saved fixture secret"
    );
    let wrong = sign_with("fixture-228-s3-other-secret", &expected.date);
    assert!(
        headers["authorization"] != wrong.authorization,
        "the same PUT matched a different fixture secret"
    );
}

fn check_saved_vault(canaries: &SecretFlowCanaries, stored: &[u8]) {
    canaries.check("saved vault", stored);
    let vault: Value = serde_json::from_slice(stored).expect("saved vault must be JSON");
    canaries.check_json("decoded saved vault", &vault);
}

#[test]
fn saved_vault_checks_the_decoded_json_string() {
    let canaries = SecretFlowCanaries(vec![PASSWORD]);
    let saved = |label| serde_json::to_vec(&json!({"identities": [{"label": label}]})).unwrap();
    check_saved_vault(&canaries, &saved(LABEL));

    let leaked = saved(PASSWORD);
    let failure = std::panic::catch_unwind(|| check_saved_vault(&canaries, &leaked))
        .expect_err("the saved vault contains the escaped fixture password");
    assert!(
        failure.downcast_ref::<String>().map(String::as_str)
            == Some("secret in decoded saved vault"),
        "the failure should identify only the decoded receiver"
    );
}

fn check_bucket(bucket: &Bucket, canaries: &SecretFlowCanaries, snippet_id: &str) {
    let seen = bucket.seen.lock().unwrap();
    assert!(seen.iter().all(|(_, _, signed)| *signed));
    drop(seen);

    let objects = bucket.objects.lock().unwrap();
    let key = SyncKey::unwrap(&objects["team/key"], PASSPHRASE).unwrap();
    let public_text = SecretFlowCanaries(vec![LABEL, BODY]);
    let record_id = format!("snippet:{snippet_id}");
    let mut found = false;
    for (path, bytes) in &*objects {
        canaries.check("S3 object name", path.as_bytes());
        canaries.check("S3 stored object", bytes);
        public_text.check("S3 stored object", bytes);
        let name = path.strip_prefix("team/").unwrap();
        if name == KEY {
            continue;
        }
        let (device, seq) = parse_object(name).unwrap();
        let packed = key.open(name, bytes).unwrap();
        let mut payload: Value =
            serde_json::from_reader(DeflateDecoder::new(packed.as_slice())).unwrap();
        canaries.check_json("opened S3 document", &payload);
        assert_eq!(payload["device"], device);
        assert_eq!(payload["seq"], seq);
        let doc: Doc = serde_json::from_value(payload["doc"].take()).unwrap();
        if let Some(record) = doc.records.get(&record_id) {
            assert!(record.alive());
            let values = record.values();
            assert_eq!(values["name"], LABEL);
            assert_eq!(values["body"], BODY);
            check_signed_put(bucket, path, bytes);
            found = true;
        }
    }
    assert!(found, "no S3 object contained the saved snippet");
}

#[test]
fn saved_s3_sync_delivers_status_and_the_encrypted_snippet() {
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD, SIGNING_SECRET, KEY_ID, PASSPHRASE]);
    if canaries.checked_child(saved_s3_sync_delivers_status_and_the_encrypted_snippet) {
        return;
    }
    let bucket = Arc::new(Bucket::default());
    let endpoint = Arc::clone(&bucket).serve();
    let target = json!({"kind":"s3","s3":{
        "endpoint":endpoint,"region":"us-east-1","bucket":"bucket","prefix":"team",
        "keyId":KEY_ID,"secret":SIGNING_SECRET
    }});
    let setup = json!({"kind":"on","through":"s3","shown":format!("bucket/team at {endpoint}")});
    let (app, scratch, events) = app_with_events("saved-s3-sync");
    app.manage(canaries.clone());
    save_password_identity(&app, MASTER, PASSWORD);
    let mut prefs = call(&app, "sync_status", json!({})).unwrap()["preferences"].clone();
    prefs["credentials"] = false.into();
    prefs["automatic"] = false.into();
    call(&app, "sync_preferences", json!({"preferences":prefs})).unwrap();
    let created = call(
        &app,
        "sync_create",
        json!({"target":target,"passphrase":PASSPHRASE}),
    )
    .unwrap();
    assert_eq!(created["setup"], setup);
    call(&app, "vault_lock", json!({})).unwrap();
    let stored = std::fs::read(scratch.0.join("config/vault.json")).unwrap();
    check_saved_vault(&canaries, &stored);
    call(&app, "vault_unlock", json!({"password":MASTER})).unwrap();
    let vault = app.state::<Arc<Vault>>();
    let saved = tauri::async_runtime::block_on(vault.sync_setup())
        .unwrap()
        .unwrap();
    let SyncTarget::S3(s3) = &saved.target else {
        panic!("the reopened vault must have saved the bucket");
    };
    assert!(s3.key_id == KEY_ID && s3.secret.as_str() == SIGNING_SECRET);

    call(&app, "sync_listen", json!({"onStatus":"__CHANNEL__:47"})).unwrap();
    let snippets = call(
        &app,
        "snippet_save",
        json!({"snippet":{"name":LABEL,"body":BODY}}),
    )
    .unwrap();
    let snippet = snippets
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["name"] == LABEL)
        .expect("the saved public snippet");
    assert_eq!(snippet["body"], BODY);
    let id = snippet["id"].as_str().unwrap();
    let synced = sync_now(&app);
    assert!(completed(&synced, &setup), "{synced}");
    let polled = call(&app, "sync_status", json!({})).unwrap();
    assert!(completed(&polled, &setup), "{polled}");
    assert!(
        bucket.seen.lock().unwrap().iter().any(|(method, path, _)| {
            method == "PUT" && path.starts_with("/bucket/team/devices/")
        })
    );

    // Manual Sync now returns its status. Enabling the schedule delivers both states to the view.
    prefs["automatic"] = true.into();
    call(&app, "sync_preferences", json!({"preferences":prefs})).unwrap();
    expect_delivery(&events, &canaries, [47], |event| {
        event["preferences"]["automatic"] == true
            && event["setup"] == setup
            && event["running"] == true
    });
    expect_delivery(&events, &canaries, [47], |event| {
        event["preferences"]["automatic"] == true && completed(event, &setup)
    });
    check_bucket(&bucket, &canaries, id);
    super::status_subscriptions::finish_status(&app, &events, &canaries, vec![]);
}
