// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{SecretFlowCanaries, app_with_builder, call, save_password_identity, setting};
use crate::profile_backup::{BackupPicker, complete};
use serde_json::json;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::test::{MockRuntime, mock_builder, mock_context, noop_assets};
use tauri::{AppHandle, Manager as _};

struct Selection(Mutex<Option<PathBuf>>);
fn pick(
    app: &AppHandle<MockRuntime>,
    _save: bool,
) -> Result<Option<PathBuf>, crate::ipc::CommandError> {
    Ok(app.state::<Selection>().0.lock().unwrap().take())
}

#[test]
fn restores_settings_and_protected_personal_vault_through_desktop_ipc() {
    const PASS: &str = "synthetic archive passphrase";
    const MASTER: &str = "synthetic vault master phrase";
    const SECRET: &str = "synthetic private login value";
    let canaries = SecretFlowCanaries(vec![PASS, MASTER, SECRET]);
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
        mock_builder().manage(BackupPicker(pick)),
    );
    scratch = source_dir;
    app.manage(canaries);
    app.manage(Selection(Mutex::default()));
    let file = scratch.0.join("fixture.taubackup");
    let select = || *app.state::<Selection>().0.lock().unwrap() = Some(file.clone());
    let save = || call(&app, "profile_backup_save", json!({"passphrase":PASS}));
    let restore = |pass: &str, master: &str| {
        call(
            &app,
            "profile_backup_restore",
            json!({"passphrase":pass,"masterPassword":master}),
        )
    };
    assert!(save().unwrap().is_null());
    assert_eq!(restore(PASS, MASTER).unwrap(), json!(null));
    let identity = save_password_identity(&app, MASTER, SECRET);
    call(
        &app,
        "settings_set",
        json!({"id":"appearance.theme","value":{"text":"dark"}}),
    )
    .unwrap();
    call(
        &app,
        "settings_set",
        json!({"id":"appearance.uiFont","value":{"text":"system-ui"}}),
    )
    .unwrap();
    call(
        &app,
        "host_save",
        json!({"host":{"id":"database","label":"Database","address":"database.test"}}),
    )
    .unwrap();
    call(
        &app,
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
    call(&app, "vault_lock", json!({})).unwrap();
    select();
    assert_eq!(save().unwrap()["flushConfirmed"], cfg!(unix));
    let bytes = std::fs::read(&file).unwrap();
    for secret in [PASS, MASTER, SECRET, "never exported", "appearance.theme"] {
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
    assert!(restore("wrong archive passphrase", MASTER).is_err());
    select();
    assert!(restore(PASS, "wrong master password").is_err());
    let mut damaged = bytes.clone();
    *damaged.last_mut().unwrap() ^= 1;
    std::fs::write(&file, &damaged).unwrap();
    select();
    assert!(restore(PASS, MASTER).is_err());
    std::fs::write(&file, bytes).unwrap();
    let roots = || {
        std::fs::read_dir(&scratch.0)
            .unwrap()
            .flatten()
            .filter(|e| complete(&e.path()))
            .count()
    };
    assert_eq!(roots(), 0);
    select();
    let id = restore(PASS, MASTER).unwrap();
    assert_eq!(id["flushConfirmed"], cfg!(unix));
    let id = id["id"].as_str().unwrap();
    assert_eq!(roots(), 1);
    assert_eq!(
        call(&app, "profile_backup_recent", json!({})).unwrap()["id"],
        id
    );
    assert!(restore(PASS, MASTER).unwrap().is_null());
    assert_eq!(
        call(&app, "profile_backup_recent", json!({})).unwrap()["id"],
        id
    );
    let dir = scratch
        .0
        .join(format!("io.github.kkloudtarus.tauminus.recovery-{id}"));
    assert!(complete(&dir));
    let original_settings = call(&app, "settings_list", json!({})).unwrap();
    assert_eq!(
        setting(&original_settings, "appearance.theme")["value"],
        json!({"text":"dark"})
    );
    call(&app, "vault_unlock", json!({"password":MASTER})).unwrap();
    assert_eq!(
        call(&app, "identities_list", json!({})).unwrap()[0]["id"],
        identity
    );
    assert_eq!(
        tauri::async_runtime::block_on(db.setting("_fixture.unrelated".into()))
            .unwrap()
            .as_deref(),
        Some("never exported")
    );

    let mut context = mock_context(noop_assets());
    crate::profile_backup::configure_recovery(&mut context, id).unwrap();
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
    recovered.manage(SecretFlowCanaries(vec![PASS, MASTER, SECRET]));
    let settings = call(&recovered, "settings_list", json!({})).unwrap();
    assert_eq!(
        setting(&settings, "appearance.theme")["value"],
        json!({"text":"dark"})
    );
    assert_eq!(
        setting(&settings, "appearance.uiFont")["value"],
        json!({"text":"system-ui"})
    );
    let shared = tauri::async_runtime::block_on(
        recovered
            .state::<crate::settings::Settings>()
            .book()
            .unwrap()
            .saved_snapshot(),
    )
    .unwrap();
    let host = tauminus_domain::HostId::parse("database").unwrap();
    assert_eq!(
        shared.hosts[&host]["connections.identity"].to_plain(),
        identity.as_str().unwrap()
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
    call(&recovered, "vault_unlock", json!({"password":MASTER})).unwrap();
    let identities = call(&recovered, "identities_list", json!({})).unwrap();
    assert_eq!(identities[0]["id"], identity);
    assert_eq!(identities[0]["hasPassword"], true);
    for profile in [&app, &recovered] {
        let vault = profile.state::<std::sync::Arc<tauminus_app::vault::Vault>>();
        let credentials =
            tauri::async_runtime::block_on(vault.credentials(identity.as_str().unwrap())).unwrap();
        assert_eq!(credentials.user.as_deref(), Some("ops"));
        assert!(
            credentials
                .password
                .as_ref()
                .is_some_and(|value| value.as_str() == SECRET),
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

#[test]
fn a_published_profile_remains_openable_when_the_source_cannot_persist_its_receipt() {
    const PASS: &str = "synthetic receipts passphrase";
    let (source, source_dir) = app_with_builder(
        "receipt-source",
        |_| {},
        mock_builder().manage(BackupPicker(pick)),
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
            .manage(BackupPicker(pick))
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
        mock_builder().manage(BackupPicker(pick)),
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
    eprintln!(
        "loopback S3: source={source:?}, restore and first unlock added zero requests, re-enabled={reactivated:?}"
    );
}
