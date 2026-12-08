// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{app, call};
use serde_json::{Value, json};
use std::sync::Arc;
use tauminus_app::ports::{BoxFuture, Merged, SyncData, SyncError, SyncPart, SyncRemote};
use tauminus_domain::{Host, HostId, HostName, Label};
use tauri::Manager as _;

fn create_identity(app: &tauri::App<tauri::test::MockRuntime>) -> Value {
    call(app, "vault_create", json!({"password": "vault password 1"})).unwrap();
    call(
        app,
        "identity_save",
        json!({"identity": {"name": "Release", "user": "ops"}}),
    )
    .unwrap()
}

#[test]
fn identity_delete_checks_effective_assignments_and_requires_the_current_labels() {
    let (app, _dir) = app("delete-effective-assignments");
    let id = create_identity(&app);
    call(
        &app,
        "settings_set",
        json!({"id": "connections.identity", "value": {"text": id}}),
    )
    .unwrap();
    call(
        &app,
        "group_save",
        json!({"group": {"id": "team", "name": "Team", "settings": {"identity": id}}}),
    )
    .unwrap();
    for host in [
        json!({"id":"direct", "label":"Direct", "address":"one.test", "settings":{"identity":id}}),
        json!({"id":"grouped", "label":"Grouped", "address":"two.test", "group":"team"}),
        json!({"id":"default", "label":"Default", "address":"three.test", "protocol":"mosh"}),
        json!({"id":"override", "label":"Override", "address":"four.test"}),
        json!({"id":"cleared", "label":"Cleared", "address":"five.test"}),
        json!({"id":"telnet", "label":"Telnet", "address":"six.test", "protocol":"telnet"}),
    ] {
        call(&app, "host_save", json!({"host":host})).unwrap();
    }
    // A host or group selection outranks even an explicit empty override.
    for (host, value) in [
        ("direct", json!("")),
        ("grouped", json!("")),
        ("cleared", json!("")),
        ("override", id.clone()),
    ] {
        call(
            &app,
            "settings_override",
            json!({"host":host, "id":"connections.identity", "value":{"text":value}}),
        )
        .unwrap();
    }
    let delete = |expected: Value| {
        call(
            &app,
            "identity_delete",
            json!({"id":id,"expectedHosts":expected}),
        )
    };
    let before = call(&app, "identities_list", json!({})).unwrap();
    assert_eq!(
        delete(json!([
            ["direct", "Direct"],
            ["grouped", "Grouped"],
            ["default", "Old label"],
            ["override", "Override"]
        ]))
        .unwrap_err()["code"],
        "needs_review"
    );
    assert_eq!(call(&app, "identities_list", json!({})).unwrap(), before);
    call(
        &app,
        "settings_set",
        json!({"id":"connections.identity","value":{"text":""}}),
    )
    .unwrap();
    assert_eq!(
        delete(json!([
            ["direct", "Direct"],
            ["grouped", "Grouped"],
            ["default", "Default"],
            ["override", "Override"]
        ]))
        .unwrap_err()["code"],
        "needs_review"
    );
    delete(json!([
        ["override", "Override"],
        ["grouped", "Grouped"],
        ["direct", "Direct"]
    ]))
    .unwrap();
    assert_eq!(call(&app, "identities_list", json!({})).unwrap(), json!([]));
}

#[test]
fn identity_delete_refreshes_independent_host_and_settings_books_for_retry() {
    use tauminus_app::{HostBook, settings::SettingsBook};
    use tauminus_domain::IdentityId;
    use tauminus_domain::settings::{Registry, Scope, Value as SettingValue};
    use tauminus_store::{JsonHostStore, JsonSettingsStore};

    let (app, dir) = app("delete-independent-books");
    let id = create_identity(&app);
    let key = id.as_str().unwrap();
    let delete = |expected: Value| {
        call(
            &app,
            "identity_delete",
            json!({"id": id, "expectedHosts": expected}),
        )
    };
    assert_eq!(
        call(&app, "hosts_list", json!({})).unwrap()["hosts"],
        json!([])
    );
    tauri::async_runtime::block_on(async {
        let hosts = HostBook::open(Arc::new(JsonHostStore::new(
            dir.0.join("config/hosts.json"),
        )))
        .await
        .unwrap();
        hosts
            .edit(|inventory| {
                for (name, label) in [
                    ("direct", "Direct"),
                    ("default", "Default"),
                    ("override", "Override"),
                ] {
                    let mut host = Host::new(
                        HostId::parse(name).unwrap(),
                        Label::parse(label).unwrap(),
                        HostName::parse("example.test").unwrap(),
                    );
                    if name == "direct" {
                        host.settings.identity = Some(IdentityId::parse(key).unwrap());
                    }
                    inventory.put_host(host)?;
                }
                Ok(())
            })
            .await
            .unwrap();
        let settings = SettingsBook::open_without_device(
            Registry::builtin(),
            Arc::new(JsonSettingsStore::new(dir.0.join("config/settings.json"))),
            "unused".into(),
        )
        .await
        .unwrap();
        settings
            .write(
                &Scope::App,
                "connections.identity",
                SettingValue::Text(key.into()),
            )
            .await
            .unwrap();
        settings
            .write(
                &Scope::Host(HostId::parse("override").unwrap()),
                "connections.identity",
                SettingValue::Text(String::new()),
            )
            .await
            .unwrap();
    });
    assert_eq!(delete(json!([])).unwrap_err()["code"], "needs_review");
    assert_eq!(
        call(&app, "identities_list", json!({})).unwrap()[0]["id"],
        id
    );
    let listed = call(&app, "hosts_list", json!({})).unwrap();
    assert_eq!(listed["hosts"].as_array().unwrap().len(), 3);
    let settings = call(&app, "settings_list", json!({"host":null})).unwrap();
    assert_eq!(
        super::setting(&settings, "connections.identity")["value"],
        json!({"text":key})
    );
    let overrides = call(&app, "settings_overrides", json!({})).unwrap();
    assert_eq!(overrides[0]["host"], "override");
    assert_eq!(overrides[0]["values"][0]["value"], json!({"text":""}));
    delete(json!([["default", "Default"], ["direct", "Direct"]])).unwrap();
    assert_eq!(call(&app, "identities_list", json!({})).unwrap(), json!([]));
}

/// Adds a host at merge and pauses publication after all the local saves.
#[derive(Default)]
struct PausedPublish {
    saved: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

impl SyncRemote for PausedPublish {
    fn merge(&self, mut data: SyncData) -> BoxFuture<'_, Result<Merged, SyncError>> {
        Box::pin(async move {
            data.hosts
                .put_host(Host::new(
                    HostId::parse("builder").unwrap(),
                    Label::parse("Builder").unwrap(),
                    HostName::parse("builder.test").unwrap(),
                ))
                .unwrap();
            Ok(Merged {
                resolved: Vec::new(),
                data,
                repairs: vec![],
                clashes: vec![],
                notices: vec![],
            })
        })
    }
    fn adopt(&self, _: SyncPart) -> BoxFuture<'_, Result<(), SyncError>> {
        Box::pin(async { Ok(()) })
    }
    fn publish(&self) -> BoxFuture<'_, Result<(), SyncError>> {
        Box::pin(async {
            self.saved.notify_one();
            self.resume.notified().await;
            Ok(())
        })
    }
}

#[test]
fn identity_delete_rechecks_the_host_saved_by_an_unpublished_sync() {
    let (app, dir) = app("delete-sync-before-publish");
    let id = create_identity(&app);
    call(
        &app,
        "settings_set",
        json!({"id":"connections.identity","value":{"text":id}}),
    )
    .unwrap();
    assert_eq!(
        call(&app, "hosts_list", json!({})).unwrap()["hosts"],
        json!([])
    );
    let id = id.as_str().unwrap().to_owned();
    tauri::async_runtime::block_on(async {
        let hosts = app.state::<crate::hosts::Hosts>();
        let snippets = app.state::<crate::snippets::Snippets>();
        let trust = tauminus_app::trust::Trust::open(Arc::new(
            tauminus_store::JsonTrustStore::new(dir.0.join("review.json")),
        ))
        .await
        .unwrap();
        let remote = PausedPublish::default();
        let syncer = tauminus_app::Syncer::default();
        let sync = syncer.run(
            hosts.book().unwrap(),
            snippets.book().unwrap(),
            None,
            None,
            &trust,
            &remote,
        );
        tokio::pin!(sync);
        tokio::select! {
            () = remote.saved.notified() => {},
            result = &mut sync => panic!("sync finished before publication was released: {result:?}"),
        }
        let delete = |hosts| crate::vault::identity_delete(app.handle().clone(), id.clone(), hosts);
        let stale = delete(vec![]).await.unwrap_err();
        assert_eq!(stale.code, crate::ipc::ErrorCode::NeedsReview);
        let vault = app.state::<Arc<tauminus_app::vault::Vault>>();
        assert_eq!(vault.identities().await.unwrap()[0].id, id);
        delete(vec![("builder".into(), "Builder".into())])
            .await
            .unwrap();
        remote.resume.notify_one();
        sync.await.unwrap();
    });
    assert_eq!(call(&app, "identities_list", json!({})).unwrap(), json!([]));
}
