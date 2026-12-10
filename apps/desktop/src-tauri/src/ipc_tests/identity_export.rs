// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{SecretFlowCanaries, app_with_builder, call};
use crate::vault::key_export::KeyExportPicker;
use serde_json::json;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt as _;
use std::{
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
};
use tauminus_app::{ports::Secret, vault::Vault};
use tauri::{
    AppHandle, Manager as _,
    test::{MockRuntime, mock_builder},
};

struct Selection(Mutex<Option<(PathBuf, bool)>>);

fn pick(app: &AppHandle<MockRuntime>) -> Result<Option<PathBuf>, crate::ipc::CommandError> {
    let Some((path, lock_during_dialog)) = app
        .state::<Selection>()
        .0
        .lock()
        .map_err(|_| {
            crate::ipc::CommandError::new(
                crate::ipc::ErrorCode::Internal,
                "The test picker is unavailable.",
            )
        })?
        .take()
    else {
        return Ok(None);
    };
    if lock_during_dialog {
        tauri::async_runtime::block_on(app.state::<Arc<Vault>>().lock());
    }
    Ok(Some(path))
}

#[test]
fn exporting_a_personal_key_requires_fresh_authentication_and_a_new_native_file() {
    const MASTER: &str = "qa692 vault master password";
    let key = fixture_key();
    let canaries = SecretFlowCanaries(vec![
        MASTER,
        key.as_str(),
        "-----BEGIN OPENSSH PRIVATE KEY-----",
        key.lines().rev().nth(2).unwrap(),
    ]);
    if canaries.checked_child_with(
        exporting_a_personal_key_requires_fresh_authentication_and_a_new_native_file,
        |cmd| {
            cmd.env(FIXTURE_KEY, key.as_str());
        },
    ) {
        return;
    }
    // Drop the Linux runtime before deleting this profile: unlocking starts history workers.
    let scratch;
    #[cfg(target_os = "linux")]
    let _runtime = {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        tauri::async_runtime::set(rt.handle().clone());
        rt
    };
    let (app, profile) = app_with_builder(
        "key-export",
        |_| {},
        mock_builder().manage(KeyExportPicker(pick)),
    );
    scratch = profile;
    app.manage(Selection(Mutex::default()));
    app.manage(canaries);
    call(&app, "vault_create", json!({"password":MASTER})).unwrap();
    let id = call(
        &app,
        "identity_save",
        json!({"identity":{"name":"Synthetic owner","privateKey":key.as_str()}}),
    )
    .unwrap();
    let empty_id = call(
        &app,
        "identity_save",
        json!({"identity":{"name":"Username only","user":"synthetic"}}),
    )
    .unwrap();
    call(
        &app,
        "settings_set",
        json!({"id":"appearance.theme","value":{"text":"dark"}}),
    )
    .unwrap();
    let folder = scratch.0.join("export");
    std::fs::create_dir(&folder).unwrap();
    #[cfg(unix)]
    let name = std::ffi::OsStr::from_bytes(b"selected-\xff.key");
    #[cfg(not(unix))]
    let name = std::ffi::OsStr::new("selected.key");
    let path = folder.join(name);
    let choose = |lock_during_dialog| {
        *app.state::<Selection>().0.lock().unwrap() = Some((path.clone(), lock_during_dialog));
    };
    let export = |id: &serde_json::Value, password: &str| {
        call(
            &app,
            "identity_export_private_key",
            json!({"id":id,"password":password}),
        )
    };
    let file_count = || std::fs::read_dir(&folder).unwrap().count();
    assert_eq!(export(&id, MASTER).unwrap(), false);
    assert_eq!(file_count(), 0);
    choose(false);
    assert_eq!(
        export(&id, "incorrect fixture password").unwrap_err()["code"],
        "wrong_password"
    );
    assert_eq!(file_count(), 0);
    choose(false);
    assert_eq!(
        export(&empty_id, MASTER).unwrap_err()["code"],
        "invalid_argument"
    );
    assert_eq!(file_count(), 0);
    choose(true);
    assert_eq!(export(&id, MASTER).unwrap_err()["code"], "vault_locked");
    assert_eq!(file_count(), 0);
    call(&app, "vault_unlock", json!({"password":MASTER})).unwrap();
    choose(false);
    assert_eq!(export(&id, MASTER).unwrap(), true);
    check_exported_key(&app, &id, &path, key);
    std::fs::write(&path, b"existing file").unwrap();
    choose(false);
    assert_eq!(export(&id, MASTER).unwrap_err()["code"], "store_failed");
    assert_eq!(std::fs::read(&path).unwrap(), b"existing file");
    assert_eq!(file_count(), 1);
    check_profile(&app, &scratch.0.join("config"));
    tauri::async_runtime::block_on(app.state::<Arc<Vault>>().lock());
}

const FIXTURE_KEY: &str = "TAUMINUS_TEST_692_EXPORT_KEY";

fn fixture_key() -> &'static Secret {
    static SYNTHETIC: OnceLock<Secret> = OnceLock::new();
    SYNTHETIC.get_or_init(|| {
        if let Ok(key) = std::env::var(FIXTURE_KEY) {
            return Secret::new(key);
        }
        tauminus_ssh::generate_key(tauminus_domain::KeyKind::Ed25519, "synthetic-export")
            .unwrap()
            .private_key
    })
}

fn check_exported_key(
    app: &tauri::App<MockRuntime>,
    id: &serde_json::Value,
    path: &std::path::Path,
    key: &Secret,
) {
    let saved = std::fs::read_to_string(path).unwrap();
    assert!(
        saved.as_bytes() == key.as_bytes(),
        "selected file differs from the original key"
    );
    let identities = call(app, "identities_list", json!({})).unwrap();
    let row = identities
        .as_array()
        .unwrap()
        .iter()
        .find(|row| &row["id"] == id)
        .unwrap();
    assert_eq!(
        tauminus_ssh::public_key_line(&saved, None).unwrap(),
        row["publicKey"]
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}

fn check_profile(app: &tauri::App<MockRuntime>, config: &std::path::Path) {
    let scanned = app.state::<SecretFlowCanaries>();
    assert!(config.join("settings.json").is_file());
    for entry in std::fs::read_dir(config).unwrap() {
        let file = entry.unwrap().path();
        if file.is_file() {
            scanned.check(file.display(), &std::fs::read(&file).unwrap());
        }
    }
}
