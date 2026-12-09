// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use serde_json::json;
use tauminus_app::host_install::{InstallRuns, RunPhase, RunRecord, StoredOutcome, StoredRun};
use tauminus_app::preflight::InventoryStore;
use tauminus_domain::host_install::{InstallRuntime, Interruption};
use tauminus_domain::preflight::{
    CheckStatus, Discovery, HostInventory, ProbeResult, SignIn, TmuxPackage,
};
use tauminus_domain::{HostId, HostRef};
use tauminus_store::{install_runs::StateInstallRuns, preflight::StateInventory};
use tauri::test::MockRuntime;
use tauri::{App, Manager as _};

use super::{SecretFlowCanaries, app, call};
use crate::{preflight::PreflightState, runtime_install::InstallState, settings::StateDb};

const PREVIOUS_PATH: &str = "/home/ops/fixture-228-previous-host/bin/tmux";
const STEP_TOKEN: &str = "55c0ffeefaceb00c2280aabbccddeeff";
const ENDPOINT: &str = "ops@build.invalid:22";

fn cached_inventory(binding: &str, path: &str, checked_ms: i64) -> HostInventory {
    HostInventory {
        host_binding: Some(binding.into()),
        probes: vec![ProbeResult {
            group: "runtimes".into(),
            status: CheckStatus::Found,
            reason: None,
            checked_ms,
            observed_ms: Some(checked_ms),
            data: vec![Discovery {
                name: "tmux".into(),
                path: path.into(),
                version: Some("3.4".into()),
                signed_in: SignIn::Unknown,
                login: false,
                args: Vec::new(),
                observed_ms: Some(checked_ms),
            }],
        }],
        ..HostInventory::default()
    }
}

async fn recover_interrupted_run(app: &App<MockRuntime>, host: HostRef, binding: String) {
    let run = StoredRun {
        record: RunRecord {
            id: "fixture-228-run".into(),
            host,
            runtime: InstallRuntime::Tmux,
            account: "ops".into(),
            argv: vec!["tmux -V".into()],
            digest: "d".repeat(64),
            binding: Some(binding),
            endpoint: ENDPOINT.into(),
            programs: String::new(),
            recovery: String::new(),
            step_token: STEP_TOKEN.into(),
            step_sent_ms: Some(42),
            dispatched_ms: Some(42),
            root: false,
            started_ms: 42,
            inherits_since_ms: None,
        },
        phase: RunPhase::AwaitingCheck,
        outcome: Some(StoredOutcome::Interrupted),
        ended_ms: Some(43),
        why: Some(Interruption::AppClosed),
    };
    let db = app.state::<StateDb>();
    let runs = StateInstallRuns::new(Arc::clone(db.store.as_ref().unwrap()));
    runs.put(run.clone()).await.unwrap();
    assert_eq!(runs.open().await.unwrap(), [run]);
    let installs = app.state::<InstallState>();
    installs.inner().0.as_ref().unwrap().recover().await;
}

#[test]
fn saved_host_views_hide_stale_paths_and_install_tokens() {
    const MASTER: &str = "fixture-228-saved-host-master";
    const PASSWORD: &str = "fixture-228-saved-host-password";
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD, PREVIOUS_PATH, STEP_TOKEN]);
    if canaries.checked_child(saved_host_views_hide_stale_paths_and_install_tokens) {
        return;
    }
    let (app, _dir) = app("saved-host-status");
    app.manage(canaries);
    call(&app, "vault_create", json!({"password": MASTER})).unwrap();
    let identity = call(
        &app,
        "identity_save",
        json!({"identity": {"name": "Build user", "user": "ops", "password": PASSWORD}}),
    )
    .unwrap();
    let identities = call(&app, "identities_list", json!({})).unwrap();
    assert_eq!(identities[0]["id"], identity);
    assert_eq!(identities[0]["hasPassword"], true);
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

    let tmux = || {
        let reply = call(&app, "host_dependencies_get", json!({"hostId": id})).unwrap();
        reply["rows"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == "tmux")
            .unwrap()
            .clone()
    };
    let status = || call(&app, "runtime_install_status", json!({"hostId": id})).unwrap();
    let inventory = || call(&app, "inventory_get", json!({"hostId": id})).unwrap();
    assert_eq!(inventory()["probes"], json!([]));
    let uncached = tmux();
    assert_eq!(uncached["status"], "unknown");
    assert!(uncached["source"].is_null());
    assert_eq!(status()["phase"], "idle");

    let mut fresh = cached_inventory(&binding, "/usr/bin/tmux", 41);
    fresh.tmux_package = Some(TmuxPackage {
        source: Some("apt-get".into()),
        installed: Some("3.4-1".into()),
        candidate: Some("3.4-2".into()),
        newer: Some(true),
        checked_ms: 41,
        ..TmuxPackage::default()
    });
    tauri::async_runtime::block_on(cache.put(&host, &fresh, 41)).unwrap();
    let snapshot = inventory();
    let probe = &snapshot["probes"][0];
    assert_eq!(probe["group"], "runtimes");
    assert_eq!(probe["data"][0]["path"], "/usr/bin/tmux");
    assert_eq!(probe["data"][0]["version"], "3.4");
    let before = tmux();
    assert_eq!(before["source"], "apt-get");
    assert_eq!(before["version"], "3.4");
    assert_eq!(before["availableVersion"], "3.4-2");
    assert_eq!(before["status"], "updateAvailable");
    assert_eq!(before["action"], "update");

    // Recovery of AwaitingCheck restores the saved status of an installer that already exited.
    tauri::async_runtime::block_on(recover_interrupted_run(&app, host, binding));
    let after = status();
    assert_eq!(after["phase"], "ended");
    assert_eq!(after["outcome"]["kind"], "interrupted");
    assert_eq!(after["unknownSinceMs"], json!(42.0));
    assert_eq!(
        after["interrupted"],
        json!([{"endpoint": ENDPOINT, "sinceMs": 42.0, "current": true}])
    );
    let pending = tmux();
    assert_eq!(pending["status"], "unknown");
    assert_eq!(pending["availableVersion"], before["availableVersion"]);
    assert!(pending["action"].is_null());
    for cmd in [
        "inventory_get",
        "host_dependencies_get",
        "runtime_install_status",
    ] {
        let error = call(&app, cmd, json!({"hostId": ""})).unwrap_err();
        assert_eq!(error["code"], "invalid_argument", "{cmd}");
    }
}
