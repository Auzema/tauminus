// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{SecretFlowCanaries, app_with_config, call, save_password_identity};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use tauminus_pty::transfer_recovery::LocalJournal;
use tauri::Manager as _;

const REMOTE: &str = "407ad04012f2f657cb0c8e677c447a9badbdf13c6b6b32a89036cc7b44339138.copy.swap";
const DESTINATION: &str = "/srv/report";
const ASIDE: &str = "/srv/report.tauminus-old-0000000000000001";

/// Where a local replacement kept `name`'s original, in native separators:
/// the journal records the absolute path, and Windows writes it with `\`.
fn kept_original(config: &Path, tag: &str, name: &str) -> PathBuf {
    config
        .join(format!(".tauminus-replace-{tag}"))
        .join("original")
        .join(name)
}

fn remote(dir: &Path, original: &str, phase: &str) {
    let hex = |s: &str| {
        s.as_bytes().iter().fold(String::new(), |mut text, byte| {
            use std::fmt::Write as _;
            let _ = write!(text, "{byte:02x}");
            text
        })
    };
    fs::write(
        dir.join(REMOTE),
        format!(
            "tauminus-exclusive-swap 7\n{phase}\n-\n{}\n{}\n{}\n{}\n",
            hex("saved-login"),
            hex(DESTINATION),
            hex(original),
            hex("archive")
        ),
    )
    .unwrap();
}

#[test]
fn offline_recovery_reports_the_startup_generation_and_preserves_newer_bytes() {
    const MASTER: &str = "fixture-228-recovery-master";
    const PASSWORD: &str = r"fixture-228\recovery-password";
    const CONTENT: &str = "fixture-228-unpublished-file-body";
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD, CONTENT]);
    if canaries
        .checked_child(offline_recovery_reports_the_startup_generation_and_preserves_newer_bytes)
    {
        return;
    }
    let (app, scratch) = app_with_config("transfer-recovery-generations", |config| {
        let state = config.join("transfers");
        fs::create_dir_all(&state).unwrap();
        let original = kept_original(config, "abc", "report");
        fs::create_dir_all(original.parent().unwrap()).unwrap();
        let destination = config.join("report");
        LocalJournal::begin(&state, &destination, &original).unwrap();
        fs::write(original, CONTENT.as_bytes()).unwrap();
        fs::write(destination, b"new arrival").unwrap();
        remote(&state, ASIDE, "moved");
    });
    app.manage(canaries);
    save_password_identity(&app, MASTER, PASSWORD);
    let config = scratch.0.join("config");
    let state = config.join("transfers");
    let original = kept_original(&config, "abc", "report");
    let destination = config.join("report");
    let read = || call(&app, "transfer_recovery", json!({})).unwrap();
    assert!(read().as_array().unwrap().contains(&json!({
        "kind":"unavailableHost","host":"archive","destination":DESTINATION,"original":ASIDE,
        "record":state.join(REMOTE),"published":false
    })));
    remote(&state, ASIDE, "published");
    assert!(
        read()
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["original"] == ASIDE && r["published"] == true)
    );
    fs::remove_file(state.join(REMOTE)).unwrap();
    remote(&state, "/srv/report.tauminus-old-0000000000000002", "moved");
    let local_record = fs::read_dir(&state)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|p| p.extension().is_some_and(|e| e == "local-swap"))
        .unwrap();
    let remaining = read();
    assert_eq!(
        remaining,
        json!([{"kind":"local","record":local_record,"destination":destination,"original":original,"published":false}])
    );
    assert_eq!(fs::read(&destination).unwrap(), b"new arrival");
    assert_eq!(fs::read(&original).unwrap(), CONTENT.as_bytes());
    assert!(state.join(REMOTE).is_file());
}

#[test]
fn a_manual_recovery_hides_the_missing_original_while_leaving_the_occupied_destination_alone() {
    let (app, scratch) = app_with_config("transfer-recovery-manual-restore", |config| {
        let state = config.join("transfers");
        for (name, tag) in [("first", "one"), ("second", "two"), ("third", "three")] {
            let original = kept_original(config, tag, name);
            fs::create_dir_all(original.parent().unwrap()).unwrap();
            LocalJournal::begin(&state, &config.join(name), &original).unwrap();
            fs::write(&original, format!("{name} original")).unwrap();
            fs::write(config.join(name), format!("{name} arrival")).unwrap();
            if name == "third" {
                fs::rename(original, config.join("third-recovered")).unwrap();
            }
        }
    });
    let config = scratch.0.join("config");
    let read = || call(&app, "transfer_recovery", json!({})).unwrap();
    let initial = read();
    let rows = initial.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let first = kept_original(&config, "one", "first");
    let second = kept_original(&config, "two", "second");
    let row = |original: &Path| {
        rows.iter()
            .find(|r| r["original"] == json!(original))
            .unwrap()
    };
    let first_row = row(&first);
    let second_row = row(&second);
    let journals = [first_row, second_row].map(|r| {
        let journal = Path::new(r["record"].as_str().unwrap());
        (journal, fs::read(journal).unwrap())
    });
    fs::rename(&first, config.join("first-recovered")).unwrap();
    assert_eq!(read(), json!([second_row]));
    assert_eq!(fs::read(&second).unwrap(), b"second original");
    for (journal, evidence) in journals {
        assert_eq!(fs::read(journal).unwrap(), evidence);
    }
    for name in ["first", "second", "third"] {
        assert_eq!(
            fs::read(config.join(name)).unwrap(),
            format!("{name} arrival").as_bytes()
        );
    }
    for name in ["first", "third"] {
        assert_eq!(
            fs::read(config.join(format!("{name}-recovered"))).unwrap(),
            format!("{name} original").as_bytes()
        );
    }
}

#[test]
fn startup_limits_report_where_the_remaining_journals_can_be_found() {
    let (app, scratch) = app_with_config("transfer-recovery-bound", |config| {
        let state = config.join("transfers");
        fs::create_dir_all(&state).unwrap();
        for i in 0..257 {
            fs::write(state.join(format!("{i}.local-swap")), b"damaged").unwrap();
        }
        fs::write(state.join("not-a-journal"), b"other").unwrap();
    });
    let list = call(&app, "transfer_recovery", json!({})).unwrap();
    let rows = list.as_array().unwrap();
    assert_eq!(rows.len(), 257);
    assert_eq!(
        rows.last(),
        Some(&json!({"kind":"more","directory":scratch.0.join("config").join("transfers")}))
    );
    assert!(rows[..256].iter().all(|r| r["kind"] == "unreadable"));
}

#[test]
fn a_locked_identity_username_keeps_both_historical_paths_available() {
    use std::sync::Arc;
    use tauminus_app::vault::Vault;
    use tauminus_domain::{HostId, UserName};
    use tauri::Manager as _;

    let (app, scratch) = app_with_config("transfer-recovery-identity", |config| {
        let state = config.join("transfers");
        fs::create_dir_all(&state).unwrap();
        remote(&state, ASIDE, "moved");
    });
    call(
        &app,
        "vault_create",
        json!({"password":"transfer fixture password"}),
    )
    .unwrap();
    let identity = call(
        &app,
        "identity_save",
        json!({"identity":{"name":"Archive login","user":"deploy"}}),
    )
    .unwrap();
    call(
        &app,
        "host_save",
        json!({"host":{
            "id":"archive", "label":"Archive", "address":"archive.test",
            "settings":{"identity":identity,"user":"inventory"}
        }}),
    )
    .unwrap();

    let hosts = app.state::<crate::hosts::Hosts>();
    let vault = app.state::<Arc<Vault>>();
    let login = tauri::async_runtime::block_on(tauminus_app::Login::resolve(
        hosts.book().unwrap(),
        &vault,
        &HostId::parse("archive").unwrap(),
        &UserName::parse("local").unwrap(),
    ))
    .unwrap();
    assert_eq!(login.target.destination.user.as_str(), "deploy");
    call(&app, "vault_lock", json!({})).unwrap();
    let records = call(&app, "transfer_recovery", json!({})).unwrap();
    assert_eq!(
        records,
        json!([{
            "kind":"unavailableHost", "host":"archive", "destination":DESTINATION, "original":ASIDE,
            "published":false, "record":scratch.0.join("config").join("transfers").join(REMOTE),
        }])
    );
    assert!(!tauri::async_runtime::block_on(vault.status()).unlocked);
}
