// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Copying an agent token to This computer through the commands the view
//! calls (spec 27-R9). The fixture runs in a child process whose `HOME` is
//! a scratch folder, so the write lands there, and the parent checks that
//! the token reached no reply and no process output.

use serde_json::json;

#[cfg(target_os = "linux")]
use super::{SecretFlowCanaries, TestConsent};
use super::{app, call};

#[cfg(target_os = "linux")]
#[test]
fn agent_token_copy_needs_the_native_yes_and_a_cancel_writes_nothing() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use tauri::Manager as _;

    const MASTER: &str = "fixture-27r9-master";
    const TOKEN: &str = "sk-fixture27r9AgentToken0123";
    let canaries = SecretFlowCanaries(vec![MASTER, TOKEN]);
    if canaries.checked_child_with(
        agent_token_copy_needs_the_native_yes_and_a_cancel_writes_nothing,
        |command| {
            let home = tempfile::tempdir().unwrap();
            command.env("HOME", home.path());
            home
        },
    ) {
        return;
    }
    let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
    let file = home.join(".codex/auth.json");
    let (app, _scratch) = app("agent-token-copy");
    app.manage(canaries);
    let consent = Arc::clone(app.state::<Arc<TestConsent>>().inner());
    call(&app, "vault_create", json!({"password": MASTER})).unwrap();
    let record = call(
        &app,
        "identity_save",
        json!({"identity": {"name": "Codex key", "password": TOKEN}}),
    )
    .unwrap();
    let review = || {
        call(
            &app,
            "agent_token_review",
            json!({"host": null, "agent": "codex", "credentialRecord": record}),
        )
    };
    let copy = |review: &serde_json::Value| {
        call(
            &app,
            "agent_token_copy",
            json!({"review": review["review"], "host": null, "agent": "codex"}),
        )
    };

    // The review names the host, the record and the file, and writes nothing.
    let first = review().unwrap();
    assert_eq!(first["hostLabel"], "This computer");
    assert_eq!(first["host"], serde_json::Value::Null);
    assert_eq!(first["agentName"], "Codex");
    assert_eq!(first["credentialRecordName"], "Codex key");
    assert_eq!(first["destination"], "~/.codex/auth.json");
    let kind = first["otherUsers"]["kind"].as_str().unwrap();
    assert!(matches!(kind, "known" | "unknown"), "{first}");
    assert_eq!(
        first["shared"],
        kind == "unknown"
            || first["otherUsers"]["count"] != 0
            || first["otherUsers"]["sessions"] != 0
    );
    assert!(!file.exists());

    // Cancel: the review is gone and nothing was asked or written.
    assert_eq!(
        call(
            &app,
            "agent_token_cancel",
            json!({"review": first["review"]})
        )
        .unwrap(),
        true
    );
    assert_eq!(copy(&first).unwrap_err()["code"], "stale");
    assert!(consent.asked.lock().unwrap().is_empty());
    assert!(!file.exists());

    // A "no" in the system dialog writes nothing.
    consent.allow.store(false, Ordering::SeqCst);
    let second = review().unwrap();
    assert_eq!(copy(&second).unwrap_err()["code"], "cancelled");
    let asked = consent.asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains("to This computer?"), "{}", asked[0]);
    assert!(asked[0].contains("~/.codex/auth.json"));
    assert!(!file.exists());

    // A yes writes the token once, readable by this account only.
    consent.allow.store(true, Ordering::SeqCst);
    let third = review().unwrap();
    assert_eq!(copy(&third).unwrap(), serde_json::Value::Null);
    let written = std::fs::read_to_string(&file).unwrap();
    assert_eq!(written, format!("{{\"OPENAI_API_KEY\":\"{TOKEN}\"}}\n"));
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // The review is spent, and a new copy never replaces the file.
    assert_eq!(copy(&third).unwrap_err()["code"], "stale");
    let fourth = review().unwrap();
    assert_eq!(copy(&fourth).unwrap_err()["code"], "already_exists");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), written);

    refusals(&app, &record, MASTER);
}

/// What follows a copy, and what a review refuses: the copied record shared
/// through sync, a synced record, a locked vault, a CLI with no token file.
#[cfg(target_os = "linux")]
fn refusals(app: &tauri::App<tauri::test::MockRuntime>, record: &serde_json::Value, master: &str) {
    let review = || {
        call(
            app,
            "agent_token_review",
            json!({"host": null, "agent": "codex", "credentialRecord": record}),
        )
    };
    // The copied record stays on this device: the identity editor cannot share it.
    let refused = call(
        app,
        "identity_save",
        json!({"identity": {"id": record, "name": "Codex key", "sync": true}}),
    )
    .unwrap_err();
    assert_eq!(refused["code"], "invalid_argument");
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("Agent tokens never sync"),
        "{refused}"
    );
    let rows = call(app, "identities_list", json!({})).unwrap();
    let row = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == *record)
        .unwrap();
    assert_eq!(
        (&row["sync"], &row["deviceOnly"]),
        (&json!(false), &json!(true))
    );
    // A record shared through sync is refused before the host is asked.
    let shared = call(
        app,
        "identity_save",
        json!({"identity": {"name": "Shared key", "password": "sk-sharedFixture0123", "sync": true}}),
    )
    .unwrap();
    assert_eq!(
        call(
            app,
            "agent_token_review",
            json!({"host": null, "agent": "codex", "credentialRecord": shared}),
        )
        .unwrap_err()["code"],
        "not_allowed"
    );

    // A locked vault asks for an unlock.
    call(app, "vault_lock", json!({})).unwrap();
    assert_eq!(review().unwrap_err()["code"], "vault_locked");
    // A CLI with no token file cannot take one.
    call(app, "vault_unlock", json!({"password": master})).unwrap();
    assert_eq!(
        call(
            app,
            "agent_token_review",
            json!({"host": null, "agent": "claude-code", "credentialRecord": record}),
        )
        .unwrap_err()["code"],
        "unsupported"
    );
}

#[test]
fn an_unknown_review_cancels_nothing() {
    let (app, _scratch) = app("agent-token-unknown-review");
    assert_eq!(
        call(&app, "agent_token_cancel", json!({"review": "0011"})).unwrap(),
        false
    );
    assert_eq!(
        call(
            &app,
            "agent_token_copy",
            json!({"review": "0011", "host": null, "agent": "codex"}),
        )
        .unwrap_err()["code"],
        "stale"
    );
    assert_eq!(
        call(
            &app,
            "agent_token_review",
            json!({"host": null, "agent": "nope", "credentialRecord": "x"}),
        )
        .unwrap_err()["code"],
        "invalid_argument"
    );
}
