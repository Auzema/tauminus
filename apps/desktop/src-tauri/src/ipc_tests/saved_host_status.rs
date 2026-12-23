// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use serde_json::json;
use tauminus_app::preflight::InventoryStore;
use tauminus_domain::preflight::{
    CheckStatus, Discovery, HostInventory, LatestRelease, ProbeResult, SignIn,
};
use tauminus_domain::{HostId, HostRef};
use tauminus_store::preflight::StateInventory;
use tauri::Manager as _;

use super::{SecretFlowCanaries, app, call, save_password_identity};
use crate::{preflight::PreflightState, settings::StateDb};

const PREVIOUS_PATH: &str = "/home/ops/fixture-228-previous-host/bin/claude";

fn cached_inventory(binding: &str, path: &str, checked_ms: i64) -> HostInventory {
    HostInventory {
        host_binding: Some(binding.into()),
        probes: vec![ProbeResult {
            group: "claude".into(),
            status: CheckStatus::Found,
            reason: None,
            checked_ms,
            observed_ms: Some(checked_ms),
            data: vec![Discovery {
                name: "claude".into(),
                path: path.into(),
                version: Some("2.1.4".into()),
                distro_id: None,
                signed_in: SignIn::Unknown,
                login: false,
                args: Vec::new(),
                observed_ms: Some(checked_ms),
            }],
        }],
        ..HostInventory::default()
    }
}

#[test]
fn saved_host_views_hide_stale_paths() {
    const MASTER: &str = "fixture-228-saved-host-master";
    const PASSWORD: &str = "fixture-228-saved-host-password";
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD, PREVIOUS_PATH]);
    if canaries.checked_child(saved_host_views_hide_stale_paths) {
        return;
    }
    let (app, _dir) = app("saved-host-status");
    app.manage(canaries);
    let identity = save_password_identity(&app, MASTER, PASSWORD);
    let save = |id: Option<&str>, address: &str| {
        call(
            &app,
            "host_save",
            json!({"host": {
                "id": id, "label": "Build", "address": address, "settings": {"user": "ops", "identity": identity}
            }}),
        )
        .unwrap()
    };
    let saved = save(None, "previous.invalid");
    let id = saved["hosts"][0]["id"].as_str().unwrap();
    let host = HostRef::Saved(HostId::parse(id).unwrap());
    let db = app.state::<StateDb>();
    let store = db.store.as_ref().unwrap();
    let cache = StateInventory::new(Arc::clone(store));
    let preflight = app.state::<PreflightState>();
    let current_binding = || {
        tauri::async_runtime::block_on(preflight.ready().unwrap().0.current_binding(&host))
            .flatten()
            .expect("saved host binding")
    };
    let previous = current_binding();
    assert_eq!(save(Some(id), "build.invalid")["hosts"][0]["id"], id);
    let binding = current_binding();
    assert_ne!(binding, previous);
    // Seed the on-disk cache from the previous endpoint before reading the views.
    let old = cached_inventory(&previous, PREVIOUS_PATH, 40);
    tauri::async_runtime::block_on(async {
        cache.put(&host, &old, 40).await.unwrap();
        assert_eq!(cache.get(&host).await.unwrap(), old);
    });

    let claude = || {
        let reply = call(&app, "host_dependencies_get", json!({"hostId": id})).unwrap();
        reply["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "claude")
            .unwrap()
            .clone()
    };
    let inventory = || call(&app, "inventory_get", json!({"hostId": id})).unwrap();
    assert_eq!(inventory()["probes"], json!([]));
    let uncached = claude();
    assert_eq!(uncached["status"], "notChecked");
    assert!(uncached["source"].is_null());

    let mut fresh = cached_inventory(&binding, "/usr/bin/claude", 41);
    fresh.agent_latest.insert(
        "claude".into(),
        LatestRelease {
            version: Some("2.1.5".into()),
            failed: None,
            checked_ms: 41,
            path: Some("/usr/bin/claude".into()),
            package: Some("@anthropic-ai/claude-code".into()),
        },
    );
    tauri::async_runtime::block_on(cache.put(&host, &fresh, 41)).unwrap();
    let snapshot = inventory();
    let probe = &snapshot["probes"][0];
    assert_eq!(probe["group"], "claude");
    assert_eq!(probe["data"][0]["path"], "/usr/bin/claude");
    assert_eq!(probe["data"][0]["version"], "2.1.4");
    let checked = claude();
    assert_eq!(checked["version"], "2.1.4");
    assert_eq!(checked["availableVersion"], "2.1.5");
    assert_eq!(checked["status"], "updateAvailable");

    for cmd in ["inventory_get", "host_dependencies_get"] {
        let error = call(&app, cmd, json!({"hostId": ""})).unwrap_err();
        assert_eq!(error["code"], "invalid_argument", "{cmd}");
    }
}

/// The OS-only check of a saved host with no open connection opens none: it answers
/// `not connected` and leaves the host never checked.
#[test]
fn the_os_check_of_a_host_with_no_open_connection_opens_none_and_stores_nothing() {
    let (app, _dir) = app("os-check-not-connected");
    let saved = call(
        &app,
        "host_save",
        json!({"host": {"id": null, "label": "Build", "address": "build.invalid", "settings": {"user": "ops"}}}),
    )
    .unwrap();
    let id = saved["hosts"][0]["id"].as_str().unwrap();
    let answer = call(&app, "preflight_os", json!({"hostId": id})).unwrap();
    let probes = answer["probes"].as_array().unwrap();
    assert_eq!(probes.len(), 1, "{answer}");
    assert_eq!(probes[0]["group"], "os");
    assert_eq!(probes[0]["status"], "failed");
    assert_eq!(probes[0]["reason"], "not connected");
    let stored = call(&app, "inventory_get", json!({"hostId": id})).unwrap();
    assert_eq!(stored["probes"], json!([]));
    let error = call(&app, "preflight_os", json!({"hostId": ""})).unwrap_err();
    assert_eq!(error["code"], "invalid_argument");
}
