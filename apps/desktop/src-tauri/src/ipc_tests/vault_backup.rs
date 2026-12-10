// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tauminus_app::vault::Vault;
use tauminus_store::state::SqliteStateStore;
use tauminus_store::vault::{SecretKey, SlotKind, VaultFile, backup::RestoreOutcome};
use tauri::test::MockRuntime;
use tauri::{App, Manager};

use super::{call, save_password_identity};
use crate::vault::backup::Picker;

const MASTER: &str = "synthetic-source-master";
const LOCAL: &str = "synthetic-destination-master";
const SECRET: &str = "synthetic-identity-secret";
const SHARED: &str = "synthetic-default-identity";
const PHASE: &str = "TAUMINUS_BACKUP_TEST_PROFILE";

fn desktop(dir: &Path, selection: Arc<Mutex<Option<PathBuf>>>) -> App<MockRuntime> {
    let picker: Picker<MockRuntime> = Box::new(move |_, _| Ok(selection.lock().unwrap().take()));
    let app = tauri::test::mock_builder()
        .manage(picker)
        .invoke_handler(crate::bounded_invoke_handler(crate::invoke_handler()))
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .unwrap();
    std::fs::create_dir_all(dir.join("home/.ssh")).unwrap();
    crate::install(
        &app,
        crate::Paths {
            config_dir: dir.join("config"),
            local_data_dir: dir.join("local"),
            cache_dir: dir.join("cache"),
            home: Some(dir.join("home")),
            downloads: Some(dir.join("downloads")),
        },
    );
    app
}

fn set(app: &App<MockRuntime>, id: &str, value: &str) {
    call(app, "settings_set", json!({"id":id,"value":{"text":value}})).unwrap();
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a fresh process releases all desktop adapters before restarting the same temporary profile"
)]
fn protected_backup_round_trips_through_desktop_and_restart() {
    if let Some(root) = std::env::var_os(PHASE) {
        exercise_desktop(Path::new(&root));
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "ipc_tests::vault_backup::protected_backup_round_trips_through_desktop_and_restart",
            "--nocapture",
        ])
        .env(PHASE, dir.path())
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "child fixture failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    for profile in ["destination", "fresh"] {
        let root = dir.path().join(profile);
        let config = root.join("config");
        assert_eq!(
            SqliteStateStore::finish_vault_restore(&config).unwrap(),
            RestoreOutcome::Applied
        );
        assert_eq!(
            SqliteStateStore::finish_vault_restore(&config).unwrap(),
            RestoreOutcome::None
        );
        assert!(
            !VaultFile::new(config.join("vault.json"))
                .has_keychain_slot()
                .unwrap()
        );
        check_restored(&desktop(&root, Arc::default()), profile == "destination");
    }
}

fn check_restored(reopened: &App<MockRuntime>, existing: bool) {
    assert!(
        !call(reopened, "vault_status", json!({})).unwrap()["unlocked"]
            .as_bool()
            .unwrap()
    );
    call(reopened, "vault_unlock", json!({"password":MASTER})).unwrap();
    let rows = call(reopened, "identities_list", json!({})).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 1);
    let id = rows[0]["id"].as_str().unwrap();
    let vault = reopened.state::<Arc<Vault>>();
    let credentials = tauri::async_runtime::block_on(vault.credentials(id)).unwrap();
    assert!(
        credentials
            .password
            .is_some_and(|value| value.as_str() == SECRET)
    );
    let settings = call(reopened, "settings_list", json!({"host":null})).unwrap();
    for (id, expected) in [
        ("appearance.theme", "dark"),
        ("workspace.onLaunch", "terminal"),
        ("connections.identity", SHARED),
    ] {
        let entry = settings
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["id"] == id)
            .unwrap();
        assert_eq!(entry["value"], json!({"text":expected}));
    }
    let overrides = call(reopened, "settings_overrides", json!({})).unwrap();
    assert_eq!(overrides.as_array().unwrap().len(), 1);
    assert_eq!(
        overrides[0]["values"],
        json!([{"id":"terminal.bell","value":{"text":"off"}}])
    );
    let state = reopened.state::<crate::settings::StateDb>();
    let store = state.store.as_ref().unwrap();
    assert_eq!(
        tauri::async_runtime::block_on(store.setting("_unrelated".into()))
            .unwrap()
            .as_deref(),
        existing.then_some("keep")
    );
}

fn export_source(root: &Path, select: &Arc<Mutex<Option<PathBuf>>>, path: &Path) -> Vec<u8> {
    let source = desktop(&root.join("source"), Arc::clone(select));
    save_password_identity(&source, MASTER, SECRET);
    set(&source, "appearance.theme", "dark");
    set(&source, "workspace.onLaunch", "terminal");
    set(&source, "connections.identity", SHARED);
    let host = call(
        &source,
        "host_save",
        json!({"host":{"label":"Backup fixture","address":"synthetic.invalid"}}),
    )
    .unwrap();
    call(
        &source,
        "settings_override",
        json!({"host":host["hosts"][0]["id"],"id":"terminal.bell","value":{"text":"off"}}),
    )
    .unwrap();
    call(&source, "vault_lock", json!({})).unwrap();
    let file = VaultFile::new(root.join("source/config/vault.json"));
    let mut raw = file.open_with_password(MASTER.as_bytes()).unwrap();
    raw.set_keychain_key(&SecretKey::random().unwrap(), SlotKind::KeychainPresence)
        .unwrap();
    raw.save(&file).unwrap();
    let backup = |pw: &str| call(&source, "vault_backup", json!({"password":pw}));
    assert_eq!(backup("cancelled").unwrap(), false);
    *select.lock().unwrap() = Some(path.to_owned());
    assert!(backup("incorrect").is_err());
    assert!(!path.exists());
    *select.lock().unwrap() = Some(path.to_owned());
    assert_eq!(backup(MASTER).unwrap(), true);
    assert_eq!(
        call(&source, "vault_status", json!({})).unwrap()["unlocked"],
        false
    );
    let bytes = std::fs::read(path).unwrap();
    for canary in [
        MASTER,
        SECRET,
        SHARED,
        "appearance.theme",
        "keychainPresence",
        "workspace.onLaunch",
    ] {
        assert!(
            !bytes
                .windows(canary.len())
                .any(|part| part == canary.as_bytes())
        );
    }

    bytes
}

fn exercise_desktop(root: &Path) {
    let path = root.join("snapshot.taubackup");
    let select = Arc::new(Mutex::new(None));
    let bytes = export_source(root, &select, &path);
    let destination = root.join("destination");
    let app = desktop(&destination, Arc::clone(&select));
    let old_id = save_password_identity(&app, LOCAL, "synthetic-prior-secret");
    set(&app, "appearance.theme", "light");
    set(&app, "workspace.onLaunch", "restore");
    set(&app, "connections.identity", "prior-default");
    let state = app.state::<crate::settings::StateDb>();
    let store = state.store.as_ref().unwrap();
    tauri::async_runtime::block_on(store.put_setting("_unrelated".into(), "keep".into())).unwrap();
    let config = destination.join("config");
    call(&app, "vault_lock", json!({})).unwrap();
    // A normal unlock migrates this older inline certificate. Checking a backup
    // password must leave even these exact pre-migration bytes untouched.
    let file = VaultFile::new(config.join("vault.json"));
    let mut raw = file.open_with_password(LOCAL.as_bytes()).unwrap();
    let record = format!("identity-{}", old_id.as_str().unwrap());
    let mut inline: Value = serde_json::from_slice(raw.get(&record).unwrap()).unwrap();
    inline["certificate"] = json!("synthetic-legacy-certificate");
    raw.put(&record, serde_json::to_vec(&inline).unwrap())
        .unwrap();
    raw.save(&file).unwrap();
    let original = [
        std::fs::read(config.join("vault.json")).unwrap(),
        std::fs::read(config.join("settings.json")).unwrap(),
    ];
    let device = || tauri::async_runtime::block_on(store.settings()).unwrap();
    let original_device = device();
    let restore = |pw: &str, local: &str| {
        call(
            &app,
            "vault_restore",
            json!({"password":pw,"currentPassword":local}),
        )
    };
    assert_eq!(restore(MASTER, LOCAL).unwrap(), false);
    for (pw, local) in [("incorrect", LOCAL), (MASTER, "incorrect")] {
        *select.lock().unwrap() = Some(path.clone());
        assert!(restore(pw, local).is_err());
    }
    let mut corrupt: Value = serde_json::from_slice(&bytes).unwrap();
    corrupt["preferences"]["data"] = json!("AAAA");
    let bad = root.join("damaged.taubackup");
    std::fs::write(&bad, serde_json::to_vec(&corrupt).unwrap()).unwrap();
    *select.lock().unwrap() = Some(bad);
    assert!(restore(MASTER, LOCAL).is_err());
    assert_eq!(
        std::fs::read(config.join("vault.json")).unwrap(),
        original[0]
    );
    assert_eq!(
        std::fs::read(config.join("settings.json")).unwrap(),
        original[1]
    );
    assert_eq!(device(), original_device);
    assert!(!config.join("vault-restore.pending").exists());
    assert!(!config.join("vault-restore.key").exists());
    *select.lock().unwrap() = Some(path.clone());
    assert_eq!(restore(MASTER, LOCAL).unwrap(), true);
    let staged = std::fs::read(config.join("vault-restore.pending")).unwrap();
    for canary in [MASTER, LOCAL, SECRET, SHARED, "workspace.onLaunch"] {
        assert!(
            !staged
                .windows(canary.len())
                .any(|bytes| bytes == canary.as_bytes())
        );
    }
    assert_eq!(
        std::fs::read(config.join("vault.json")).unwrap(),
        original[0]
    );

    let fresh = desktop(&root.join("fresh"), Arc::clone(&select));
    *select.lock().unwrap() = Some(path);
    assert_eq!(
        call(
            &fresh,
            "vault_restore",
            json!({"password": MASTER, "currentPassword": null})
        )
        .unwrap(),
        true
    );
    assert!(!root.join("fresh/config/vault.json").exists());
}
