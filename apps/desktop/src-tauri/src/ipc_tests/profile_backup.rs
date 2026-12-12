// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{SecretFlowCanaries, app_with_builder, call, save_password_identity, setting};
use crate::profile_backup::{BackupPicker, complete};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::test::{MockRuntime, mock_builder, mock_context, noop_assets};
use tauri::{App, Manager as _};

struct Selection(Mutex<Option<PathBuf>>);

fn backup_picker() -> BackupPicker<MockRuntime> {
    BackupPicker(|app, _| Ok(app.state::<Selection>().0.lock().unwrap().take()))
}

const ARCHIVE_PASS: &str = "synthetic archive passphrase";
const VAULT_MASTER: &str = "synthetic vault master phrase";
const LOGIN_SECRET: &str = "synthetic private login value";

fn check_canceled_backup(app: &App<MockRuntime>) {
    assert!(
        call(
            app,
            "profile_backup_save",
            json!({"passphrase":ARCHIVE_PASS})
        )
        .unwrap()
        .is_null()
    );
    assert!(
        call(
            app,
            "profile_backup_restore",
            json!({"passphrase":ARCHIVE_PASS,"masterPassword":VAULT_MASTER})
        )
        .unwrap()
        .is_null()
    );
}

fn seed_source(app: &App<MockRuntime>) -> serde_json::Value {
    let identity = save_password_identity(app, VAULT_MASTER, LOGIN_SECRET);
    call(
        app,
        "settings_set",
        json!({"id":"appearance.theme","value":{"text":"dark"}}),
    )
    .unwrap();
    call(
        app,
        "settings_set",
        json!({"id":"appearance.uiFont","value":{"text":"system-ui"}}),
    )
    .unwrap();
    call(
        app,
        "host_save",
        json!({"host":{"id":"database","label":"Database","address":"database.test","settings":{"user":"ops"}}}),
    )
    .unwrap();
    call(
        app,
        "settings_override",
        json!({"host":"database","id":"connections.identity","value":{"text":identity}}),
    )
    .unwrap();
    let original = app.state::<crate::settings::StateDb>();
    let db = original.store.as_ref().unwrap();
    tauri::async_runtime::block_on(
        db.put_setting("_fixture.unrelated".into(), "never exported".into()),
    )
    .unwrap();
    call(app, "vault_lock", json!({})).unwrap();
    identity
}

fn exercise_archive(app: &App<MockRuntime>, root: &Path) -> (String, PathBuf) {
    let file = root.join("fixture.taubackup");
    let select = || *app.state::<Selection>().0.lock().unwrap() = Some(file.clone());
    let save = || {
        call(
            app,
            "profile_backup_save",
            json!({"passphrase":ARCHIVE_PASS}),
        )
    };
    let restore = |pass: &str, master: &str| {
        call(
            app,
            "profile_backup_restore",
            json!({"passphrase":pass,"masterPassword":master}),
        )
    };
    select();
    assert_eq!(save().unwrap()["flushConfirmed"], cfg!(unix));
    let bytes = std::fs::read(&file).unwrap();
    for secret in [
        ARCHIVE_PASS,
        VAULT_MASTER,
        LOGIN_SECRET,
        "never exported",
        "appearance.theme",
        "database.test",
    ] {
        assert!(
            !bytes
                .windows(secret.len())
                .any(|window| window == secret.as_bytes())
        );
    }
    select();
    assert!(save().is_err());
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    select();
    assert!(restore("wrong archive passphrase", VAULT_MASTER).is_err());
    select();
    assert!(restore(ARCHIVE_PASS, "wrong master password").is_err());
    let mut damaged = bytes.clone();
    *damaged.last_mut().unwrap() ^= 1;
    std::fs::write(&file, &damaged).unwrap();
    select();
    assert!(restore(ARCHIVE_PASS, VAULT_MASTER).is_err());
    std::fs::write(&file, bytes).unwrap();
    let roots = || {
        std::fs::read_dir(root)
            .unwrap()
            .flatten()
            .filter(|e| complete(&e.path()))
            .count()
    };
    assert_eq!(roots(), 0);
    select();
    let id = restore(ARCHIVE_PASS, VAULT_MASTER).unwrap();
    assert_eq!(id["unmatchedHostCount"], 0);
    assert_eq!(id["flushConfirmed"], cfg!(unix));
    let id = id["id"].as_str().unwrap();
    assert_eq!(roots(), 1);
    assert_eq!(
        call(app, "profile_backup_recent", json!({})).unwrap()["id"],
        id
    );
    assert!(restore(ARCHIVE_PASS, VAULT_MASTER).unwrap().is_null());
    assert_eq!(
        call(app, "profile_backup_recent", json!({})).unwrap()["id"],
        id
    );
    let dir = root.join(format!("io.github.kkloudtarus.tauminus.recovery-{id}"));
    assert!(complete(&dir));
    (id.to_owned(), dir)
}

fn check_recovered_settings(recovered: &App<MockRuntime>, identity: &serde_json::Value) {
    let settings = call(recovered, "settings_list", json!({})).unwrap();
    assert_eq!(
        setting(&settings, "appearance.theme")["value"],
        json!({"text":"dark"})
    );
    assert_eq!(
        setting(&settings, "appearance.uiFont")["value"],
        json!({"text":"system-ui"})
    );
    let inventory = call(recovered, "hosts_list", json!({})).unwrap();
    let host = &inventory["hosts"][0];
    assert_eq!(host["id"], "database");
    assert_eq!(host["label"], "Database");
    assert_eq!(host["address"], "database.test");
    let view = call(recovered, "settings_list", json!({"host":host["id"]})).unwrap();
    assert_eq!(setting(&view, "connections.identity")["source"], "host");
    assert_eq!(
        setting(&view, "connections.identity")["value"],
        json!({"text":identity})
    );
    let restored = recovered.state::<crate::settings::StateDb>();
    assert!(
        tauri::async_runtime::block_on(
            restored
                .store
                .as_ref()
                .unwrap()
                .setting("_fixture.unrelated".into())
        )
        .unwrap()
        .is_none()
    );
    call(recovered, "vault_unlock", json!({"password":VAULT_MASTER})).unwrap();
    let identities = call(recovered, "identities_list", json!({})).unwrap();
    assert_eq!(&identities[0]["id"], identity);
    assert_eq!(identities[0]["hasPassword"], true);
    let login = || call(recovered, "host_login", json!({"host":host})).unwrap();
    assert_eq!(&login()["identity"]["id"], identity);
    let apply = |value: &str| {
        call(
            recovered,
            "settings_override",
            json!({
                "host":host["id"],"id":"connections.identity","value":{"text":value}
            }),
        )
        .unwrap()
    };
    apply("");
    assert!(login()["identity"].is_null());
    apply(identity.as_str().unwrap());
    assert_eq!(&login()["identity"]["id"], identity);
    assert_eq!(
        setting(
            &call(recovered, "settings_list", json!({})).unwrap(),
            "connections.identity"
        )["value"],
        json!({"text":""})
    );
}

#[test]
fn restores_settings_and_protected_personal_vault_through_desktop_ipc() {
    let canaries = SecretFlowCanaries(vec![ARCHIVE_PASS, VAULT_MASTER, LOGIN_SECRET]);
    if canaries.checked_child(restores_settings_and_protected_personal_vault_through_desktop_ipc) {
        return;
    }
    // Both vault unlocks start encrypted-history work. In the dedicated Linux
    // canary child, join those workers before deleting the fixture or exiting.
    let scratch;
    #[cfg(target_os = "linux")]
    let _runtime = {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .unwrap();
        tauri::async_runtime::set(runtime.handle().clone());
        runtime
    };
    let (app, source_dir) = app_with_builder(
        "profile-backup",
        |_| {},
        mock_builder().manage(backup_picker()),
    );
    scratch = source_dir;
    app.manage(canaries);
    app.manage(Selection(Mutex::default()));
    check_canceled_backup(&app);
    let identity = seed_source(&app);
    let (id, dir) = exercise_archive(&app, &scratch.0);
    let original_settings = call(&app, "settings_list", json!({})).unwrap();
    assert_eq!(
        setting(&original_settings, "appearance.theme")["value"],
        json!({"text":"dark"})
    );
    call(&app, "vault_unlock", json!({"password":VAULT_MASTER})).unwrap();
    assert_eq!(
        call(&app, "identities_list", json!({})).unwrap()[0]["id"],
        identity
    );
    assert_eq!(
        tauri::async_runtime::block_on(
            app.state::<crate::settings::StateDb>()
                .store
                .as_ref()
                .unwrap()
                .setting("_fixture.unrelated".into())
        )
        .unwrap()
        .as_deref(),
        Some("never exported")
    );

    let mut context = mock_context(noop_assets());
    crate::profile_backup::configure_recovery(&mut context, &id).unwrap();
    let resolved = scratch.0.join(&context.config().identifier);
    assert_eq!(resolved, dir);
    assert!(complete(&resolved));
    let recovered = mock_builder()
        .invoke_handler(crate::bounded_invoke_handler(crate::invoke_handler()))
        .build(context)
        .unwrap();
    let mut paths = app.state::<crate::Paths>().inner().clone();
    paths.config_dir = resolved;
    paths.cache_dir = scratch.0.join("recovery-cache");
    paths.local_data_dir = scratch.0.join("recovery-local");
    crate::install(&recovered, paths);
    recovered.manage(SecretFlowCanaries(vec![
        ARCHIVE_PASS,
        VAULT_MASTER,
        LOGIN_SECRET,
    ]));
    check_recovered_settings(&recovered, &identity);
    for profile in [&app, &recovered] {
        let vault = profile.state::<std::sync::Arc<tauminus_app::vault::Vault>>();
        let credentials =
            tauri::async_runtime::block_on(vault.credentials(identity.as_str().unwrap())).unwrap();
        assert_eq!(credentials.user.as_deref(), Some("ops"));
        assert!(
            credentials
                .password
                .as_ref()
                .is_some_and(|value| value.as_str() == LOGIN_SECRET),
            "the receiver must return the original fixture credential"
        );
        call(profile, "vault_lock", json!({})).unwrap();
        let history = profile.state::<std::sync::Arc<tauminus_app::history::History>>();
        assert!(matches!(
            tauri::async_runtime::block_on(history.recent_commands("database".into())),
            Err(tauminus_app::history::HistoryError::Locked)
        ));
    }
}

fn write_legacy_archive(file: &Path) {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    // Written and reopened with the V1 writer at c82f30a5. Its settings
    // refer to archived-db; the V1 format has no field for its inventory.
    let bytes = STANDARD
        .decode(concat!(
            "VGF1bWludXMgYmFja3VwAAFUTUsxAAEAAAAAAAMWcg1CF/mB4Uzlh0MR6EkXR74RmkBQgotq",
            "Z2EIIOdzSxA7aG5YB8DYcmZy3/7TEiMIeQeSrjBmxXBFk1Eyxt4ekf4TbAD9t1ClmW6PIjoz",
            "n8SqKjWBQ6HDVE1MMQscl6G3Fu49V4CMhw5UFagci1bzHiW2rJ1VWWFbFW5GyBzvEzOWbrtO",
            "RLqN4I7uAsK23icyZjcqqeaOq1wchdYliv1WvhWn5TLPqVFz/0fVZ7u5JeGznqLMIYV9UZiA",
            "us9EAZ6VBOzZ2OrrfkdU3ycrEJ7f1N1UkcJwo0BWZWDVtqB5IGFDQ5an5m0b",
        ))
        .unwrap();
    std::fs::write(file, bytes).unwrap();
}

fn legacy_inventory() -> serde_json::Value {
    let (old_profile, _old_dir) = super::app("legacy-archive-source");
    let old_inventory = call(&old_profile, "host_save", json!({"host":{"id":"archived-db","label":"Database","address":"original.invalid","settings":{"user":"fixture"}}})).unwrap();
    call(
        &old_profile,
        "settings_override",
        json!({"host":"archived-db","id":"connections.identity","value":{"text":"legacy-login"}}),
    )
    .unwrap();
    old_inventory
}

#[test]
fn a_legacy_host_override_stays_unassigned_across_restore_and_resave() {
    const PASS: &str = "synthetic legacy archive passphrase";
    let (source, scratch) = app_with_builder(
        "backup-v1-host-scope",
        |_| {},
        mock_builder().manage(backup_picker()),
    );
    let file = scratch.0.join("legacy.taubackup");
    write_legacy_archive(&file);
    let old_inventory = legacy_inventory();
    source.manage(Selection(Mutex::new(Some(file))));
    let add_database = |app: &App<MockRuntime>| {
        call(app, "host_save", json!({"host":{"label":"Database","address":"different.invalid","settings":{"user":"fixture"}}})).unwrap()["hosts"][0].clone()
    };
    let existing = add_database(&source);
    assert_eq!(existing["label"], old_inventory["hosts"][0]["label"]);
    assert_ne!(existing["id"], old_inventory["hosts"][0]["id"]);
    assert_ne!(existing["address"], old_inventory["hosts"][0]["address"]);
    let restore = |app: &App<MockRuntime>| {
        call(
            app,
            "profile_backup_restore",
            json!({"passphrase":PASS,"masterPassword":""}),
        )
        .unwrap()
    };
    let receipt = restore(&source);
    assert_eq!(receipt["unmatchedHostCount"], 1);
    assert_eq!(
        call(&source, "profile_backup_recent", json!({})).unwrap(),
        receipt
    );
    assert!(call(&source, "host_login", json!({"host":existing})).unwrap()["identity"].is_null());

    let open_profile = |receipt: &serde_json::Value| {
        let id = receipt["id"].as_str().unwrap();
        let mut context = mock_context(noop_assets());
        crate::profile_backup::configure_recovery(&mut context, id).unwrap();
        let mut paths = source.state::<crate::Paths>().inner().clone();
        paths.config_dir = scratch.0.join(&context.config().identifier);
        paths.cache_dir = scratch.0.join(format!("legacy-cache-{id}"));
        paths.local_data_dir = scratch.0.join(format!("legacy-local-{id}"));
        let profile = mock_builder()
            .manage(backup_picker())
            .invoke_handler(crate::bounded_invoke_handler(crate::invoke_handler()))
            .build(context)
            .unwrap();
        crate::install(&profile, paths);
        profile
    };
    let recovered = open_profile(&receipt);
    let listed = call(&recovered, "hosts_list", json!({})).unwrap();
    assert_eq!(listed["hosts"], json!([]));
    let replacement = add_database(&recovered);
    assert_ne!(replacement["id"], "archived-db");
    call(&recovered, "host_save", json!({"host":{"label":"Database","address":"original.invalid","settings":{"user":"fixture"}}})).unwrap();
    let scopes = call(&recovered, "settings_overrides", json!({})).unwrap();
    assert_eq!(
        scopes,
        json!([{"host":"archived-db","values":[{"id":"connections.identity","value":{"text":"legacy-login"}}]}])
    );
    let login = || call(&recovered, "host_login", json!({"host":replacement})).unwrap();
    assert!(login()["identity"].is_null());

    let new_file = scratch.0.join("v2-resave.taubackup");
    recovered.manage(Selection(Mutex::new(Some(new_file.clone()))));
    call(
        &recovered,
        "profile_backup_save",
        json!({"passphrase":PASS}),
    )
    .unwrap();
    assert!(
        std::fs::read(&new_file)
            .unwrap()
            .starts_with(b"Tauminus backup\0\x02")
    );
    *recovered.state::<Selection>().0.lock().unwrap() = Some(new_file);
    let second_receipt = restore(&recovered);
    assert_eq!(second_receipt["unmatchedHostCount"], 1);
    let second = open_profile(&second_receipt);
    assert_eq!(
        call(&second, "settings_overrides", json!({})).unwrap(),
        scopes
    );
    let inventory = call(&second, "hosts_list", json!({})).unwrap();
    let namesakes = inventory["hosts"].as_array().unwrap();
    assert_eq!(namesakes.len(), 2);
    for host in namesakes {
        assert_eq!(host["label"], "Database");
        assert!(call(&second, "host_login", json!({"host":host})).unwrap()["identity"].is_null());
    }
    assert!(login()["identity"].is_null());
    call(&recovered, "settings_override", json!({"host":replacement["id"],"id":"connections.identity","value":{"text":"legacy-login"}})).unwrap();
    assert_eq!(login()["identity"]["id"], "legacy-login");
}

#[test]
fn a_published_profile_remains_openable_when_the_source_cannot_persist_its_receipt() {
    const PASS: &str = "synthetic receipts passphrase";
    let (source, source_dir) = app_with_builder(
        "receipt-source",
        |_| {},
        mock_builder().manage(backup_picker()),
    );
    let archive = source_dir.0.join("settings.taubackup");
    source.manage(Selection(Mutex::new(Some(archive.clone()))));
    assert!(
        call(&source, "profile_backup_save", json!({"passphrase":PASS}))
            .unwrap()
            .is_object()
    );
    let (receiver, scratch) = app_with_builder(
        "receipt-readonly",
        |_| {},
        mock_builder()
            .manage(backup_picker())
            .manage(crate::settings::StateDb {
                store: Err("fixture unavailable".into()),
                notice: None,
            }),
    );
    receiver.manage(Selection(Mutex::new(Some(archive))));
    let receipt = call(
        &receiver,
        "profile_backup_restore",
        json!({"passphrase":PASS,"masterPassword":""}),
    )
    .unwrap();
    assert_eq!(receipt["receiptSaved"], false);
    let id = receipt["id"].as_str().unwrap();
    assert!(complete(
        &scratch
            .0
            .join(format!("io.github.kkloudtarus.tauminus.recovery-{id}"))
    ));
    assert_eq!(
        call(&receiver, "profile_backup_recent", json!({})).unwrap(),
        receipt
    );
}

#[test]
fn first_recovered_unlock_waits_for_explicit_sync_before_contacting_the_saved_target() {
    const MASTER: &str = "synthetic sync master phrase";
    const PASS: &str = "synthetic sync backup passphrase";
    let (target, requests) = super::s3_sync::recovery_receiver();
    let (app, scratch) = app_with_builder(
        "backup-first-unlock",
        |_| {},
        mock_builder().manage(backup_picker()),
    );
    app.manage(Selection(Mutex::default()));
    let choose =
        || *app.state::<Selection>().0.lock().unwrap() = Some(scratch.0.join("sync.taubackup"));
    call(&app, "vault_create", json!({"password":MASTER})).unwrap();
    let created = call(
        &app,
        "sync_create",
        json!({"target":target,"passphrase":"synthetic sync transport pass"}),
    )
    .unwrap();
    assert_eq!(created["preferences"]["automatic"], true);
    super::sync_now(&app);
    let source = requests();
    assert!(
        !source.is_empty(),
        "the source used the loopback S3 receiver"
    );
    call(&app, "vault_lock", json!({})).unwrap();
    choose();
    assert_eq!(
        call(&app, "profile_backup_save", json!({"passphrase":PASS})).unwrap()["flushConfirmed"],
        cfg!(unix)
    );
    choose();
    let result = call(
        &app,
        "profile_backup_restore",
        json!({"passphrase":PASS,"masterPassword":MASTER}),
    )
    .unwrap();
    let mut context = mock_context(noop_assets());
    crate::profile_backup::configure_recovery(&mut context, result["id"].as_str().unwrap())
        .unwrap();
    let mut paths = app.state::<crate::Paths>().inner().clone();
    paths.config_dir = scratch.0.join(&context.config().identifier);
    paths.cache_dir = scratch.0.join("second-cache");
    paths.local_data_dir = scratch.0.join("second-local");
    assert!(complete(&paths.config_dir));
    let recovered = mock_builder()
        .invoke_handler(crate::bounded_invoke_handler(crate::invoke_handler()))
        .build(context)
        .unwrap();
    crate::install(&recovered, paths);
    let before = requests();
    assert_eq!(
        before, source,
        "restoring the archive contacted the saved target"
    );
    call(&recovered, "vault_unlock", json!({"password":MASTER})).unwrap();
    let status = call(&recovered, "sync_status", json!({})).unwrap();
    assert_eq!(status["setup"], created["setup"]);
    assert_eq!(status["preferences"]["automatic"], false);
    tauri::async_runtime::block_on(async {
        tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    });
    assert_eq!(
        requests(),
        before,
        "first unlock sent a request to the restored destination"
    );
    let mut prefs = status["preferences"].clone();
    prefs["automatic"] = true.into();
    call(&recovered, "sync_preferences", json!({"preferences":prefs})).unwrap();
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            while !super::s3_sync::completed(
                &call(&recovered, "sync_status", json!({})).unwrap(),
                &created["setup"],
            ) {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the reactivated profile must reach the saved S3 receiver");
    });
    let after = requests();
    let reactivated = &after[before.len()..];
    let source_device = source
        .iter()
        .find(|(method, path, _)| method == "PUT" && path.contains("/devices/"))
        .map(|(_, path, _)| path)
        .expect("source device object");
    assert!(
        reactivated
            .iter()
            .any(|(method, path, _)| method == "GET" && path == source_device)
    );
    assert!(reactivated.iter().any(|(method, path, _)| method == "PUT"
        && path.contains("/devices/")
        && path != source_device));
    assert!(reactivated.iter().all(|(_, _, signed)| *signed));
}
