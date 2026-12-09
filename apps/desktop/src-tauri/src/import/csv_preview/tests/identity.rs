// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::ipc_tests::{app, call};
use serde_json::json;
use tauminus_app::vault::Vault;
use tauminus_domain::{IdentityId, LinkSettings};
use tauri::Manager as _;

async fn assert_saved_account(
    book: &HostBook,
    vault: &Vault,
    name: &str,
    id: &IdentityId,
    account: &str,
) {
    let inventory = book.snapshot().await;
    let host = inventory
        .hosts()
        .find(|host| host.label.as_str() == name)
        .unwrap();
    assert_eq!(book.identity(&host.id).await.unwrap().as_ref(), Some(id));
    let local = UserName::parse("local-fixture").unwrap();
    let login = tauminus_app::Login::resolve(book, vault, &host.id, &local)
        .await
        .unwrap();
    assert_eq!(login.target.destination.user.as_str(), account);
    assert_eq!(login.target.destination.port, 2222);
}

#[test]
fn moba_requires_a_new_selection_after_the_same_vault_identity_changes() {
    let (desktop, _scratch) = app("moba-vault-revision");
    call(
        &desktop,
        "vault_create",
        json!({"password":"fixture passphrase"}),
    )
    .unwrap();
    let id = call(
        &desktop,
        "identity_save",
        json!({"identity":{"name":"Build","user":"first-account"}}),
    )
    .unwrap();
    let id = IdentityId::parse(id.as_str().unwrap()).unwrap();
    let vault = desktop.state::<Arc<Vault>>();
    let dir = scratch("moba-vault-revision");
    let path = dir.join("bookmarks.ini");
    std::fs::write(
        &path,
        "[Bookmarks]\nhost=#109#0%build.example%2222%fallback\n",
    )
    .unwrap();
    let book = tauri::async_runtime::block_on(book_in(&dir));
    tauri::async_runtime::block_on(book.edit(|inventory| {
        let mut root = group("moba", "MobaXterm", None, None);
        root.settings.identity = Some(id.clone());
        inventory.put_group(root)
    }))
    .unwrap();
    let import = CsvImport::default();
    let preview = async || {
        preview_rows(
            &mut *import.0.lock().await,
            &book,
            Source::MobaXterm,
            vec![],
            moba_rows(&path, &dir).unwrap(),
            Some(&vault),
        )
        .await
        .unwrap()
    };
    let first = tauri::async_runtime::block_on(preview());
    assert_eq!(first.rows[0].identity.as_deref(), Some(id.as_str()));
    call(
        &desktop,
        "identity_save",
        json!({"identity":{"id":id.as_str(),"name":"Build","user":"second-account"}}),
    )
    .unwrap();
    tauri::async_runtime::block_on(async {
        let result = apply(&import, &book, first.token, vec![0])
            .await
            .unwrap()
            .result;
        assert_eq!(result.added, 0);
        assert_eq!(result.skipped_count, 1);
        assert!(result.skipped[0].reason.contains("SSH identity changed"));
        assert_eq!(book_in(&dir).await.snapshot().await.hosts().count(), 0);
        let fresh = preview().await;
        assert_eq!(
            apply(&import, &book, fresh.token, vec![0])
                .await
                .unwrap()
                .result
                .added,
            1
        );
        assert_saved_account(&book_in(&dir).await, &vault, "host", &id, "second-account").await;
    });
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn remapped_and_concurrently_changed_identities_match_the_saved_login() {
    let (desktop, _scratch) = app("csv-identity-selection");
    call(
        &desktop,
        "vault_create",
        json!({"password":"csv test passphrase"}),
    )
    .unwrap();
    let save = |name: &str, user: &str| {
        let value = call(
            &desktop,
            "identity_save",
            json!({"identity":{"name":name,"user":user}}),
        )
        .unwrap();
        IdentityId::parse(value.as_str().unwrap()).unwrap()
    };
    let blue = save("Blue fixture", "fixture-blue-account");
    let green = save("Green fixture", "fixture-green-account");
    let vault = Arc::clone(desktop.state::<Arc<Vault>>().inner());
    tauri::async_runtime::block_on(async {
        let dir = scratch("csv-identity-accounts");
        let book = book_in(&dir).await;
        book.edit(|inventory| {
            let mut root = group("csv", GROUP, None, Some(2222));
            root.settings.user = Some(UserName::parse("fixture-fallback").unwrap());
            inventory.put_group(root)?;
            for (id, name, identity) in [("blue", "Blue", &blue), ("green", "Green", &green)] {
                let mut child = group(id, name, Some("csv"), None);
                child.settings.identity = Some(identity.clone());
                inventory.put_group(child)?;
            }
            Ok(())
        })
        .await
        .unwrap();
        let import = CsvImport::default();
        let source: Arc<str> =
            "Name,Host,Folder,Alternate\nfirst,lab.example,Blue,Green/West\n".into();
        let before = prepare(
            &mut *import.0.lock().await,
            &book,
            Arc::clone(&source),
            None,
        )
        .await
        .unwrap();
        let fields = vec![
            Some(CsvField::Name),
            Some(CsvField::Host),
            None,
            Some(CsvField::Group),
        ];
        let remapped = prepare(&mut *import.0.lock().await, &book, source, Some(fields))
            .await
            .unwrap();
        assert_eq!(before.rows[0].user, remapped.rows[0].user);
        assert_eq!(before.rows[0].port, remapped.rows[0].port);
        assert_eq!(before.rows[0].identity.as_deref(), Some(blue.as_str()));
        assert_eq!(remapped.rows[0].identity.as_deref(), Some(green.as_str()));
        for view in [&before, &remapped] {
            let wire = serde_json::to_value(view).unwrap();
            assert_eq!(wire["rows"][0]["user"], "fixture-fallback");
            assert_eq!(
                wire["rows"][0]["identity"],
                view.rows[0].identity.as_deref().unwrap()
            );
            let wire = wire.to_string();
            assert!(
                !wire.contains("fixture-blue-account") && !wire.contains("fixture-green-account")
            );
        }
        assert!(apply(&import, &book, before.token, vec![0]).await.is_err());
        assert_eq!(
            apply(&import, &book, remapped.token, vec![0])
                .await
                .unwrap()
                .result
                .added,
            1
        );
        assert_saved_account(
            &book_in(&dir).await,
            &vault,
            "first",
            &green,
            "fixture-green-account",
        )
        .await;

        let source: Arc<str> = "Name,Host,Folder\nsecond,other.example,Green/West\n".into();
        let previous = prepare(
            &mut *import.0.lock().await,
            &book,
            Arc::clone(&source),
            None,
        )
        .await
        .unwrap();
        book_in(&dir)
            .await
            .edit(|inventory| {
                let mut group = group("green", "Green", Some("csv"), None);
                group.settings.identity = Some(blue.clone());
                inventory.put_group(group)
            })
            .await
            .unwrap();
        assert!(
            apply(&import, &book, previous.token, vec![0])
                .await
                .is_err()
        );
        assert!(
            apply(&import, &book, previous.token, vec![0])
                .await
                .is_err()
        );
        assert_eq!(book_in(&dir).await.snapshot().await.hosts().count(), 1);
        let fresh = prepare(&mut *import.0.lock().await, &book, source, None)
            .await
            .unwrap();
        assert_eq!(previous.rows[0].port, fresh.rows[0].port);
        assert_eq!(previous.rows[0].user, fresh.rows[0].user);
        assert_eq!(fresh.rows[0].identity.as_deref(), Some(blue.as_str()));
        assert_eq!(
            apply(&import, &book, fresh.token, vec![0])
                .await
                .unwrap()
                .result
                .added,
            1
        );
        assert_saved_account(
            &book_in(&dir).await,
            &vault,
            "second",
            &blue,
            "fixture-blue-account",
        )
        .await;
        std::fs::remove_dir_all(dir).unwrap();
    });
}

#[tokio::test]
async fn a_changed_connections_default_identity_requires_a_refreshed_selection() {
    struct Defaults(std::sync::Mutex<IdentityId>);
    impl tauminus_app::link_settings::LinkSettingsSource for Defaults {
        fn link_settings(&self, host: Option<&tauminus_domain::HostId>) -> LinkSettings {
            let identity = if host.is_some_and(|id| id.as_str() == "preview") {
                IdentityId::parse("existing-host-override").unwrap()
            } else {
                self.0.lock().unwrap().clone()
            };
            LinkSettings {
                identity: Some(identity),
                ..LinkSettings::default()
            }
        }
    }
    let dir = scratch("csv-default-identity");
    let book = book_in(&dir).await;
    let defaults = Arc::new(Defaults(std::sync::Mutex::new(
        IdentityId::parse("first-default").unwrap(),
    )));
    assert!(book.set_link_settings(defaults.clone()));
    let import = CsvImport::default();
    let source: Arc<str> = "Name,Host\nentry,lab.example\n".into();
    let old = prepare(
        &mut *import.0.lock().await,
        &book,
        Arc::clone(&source),
        None,
    )
    .await
    .unwrap();
    assert_eq!(old.rows[0].identity.as_deref(), Some("first-default"));
    *defaults.0.lock().unwrap() = IdentityId::parse("second-default").unwrap();
    assert!(apply(&import, &book, old.token, vec![0]).await.is_err());
    assert_eq!(book_in(&dir).await.snapshot().await.hosts().count(), 0);
    let fresh = prepare(&mut *import.0.lock().await, &book, source, None)
        .await
        .unwrap();
    assert_eq!(fresh.rows[0].identity.as_deref(), Some("second-default"));
    assert_eq!(
        apply(&import, &book, fresh.token, vec![0])
            .await
            .unwrap()
            .result
            .added,
        1
    );
    std::fs::remove_dir_all(dir).unwrap();
}
