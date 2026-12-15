// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use crate::ipc_tests::{app, call};
use serde_json::json;
use tauminus_app::vault::Vault;
use tauminus_domain::{IdentityId, LinkSettings};
use tauri::Manager as _;
use tauri::async_runtime::block_on;

async fn assert_saved_account(
    book: &HostBook,
    vault: &Vault,
    name: &str,
    id: Option<&IdentityId>,
    account: &str,
) {
    let inventory = book.snapshot().await;
    let host = inventory
        .hosts()
        .find(|host| host.label.as_str() == name)
        .unwrap();
    assert_eq!(book.identity(&host.id).await.unwrap().as_ref(), id);
    let local = UserName::parse("local-fixture").unwrap();
    let login = tauminus_app::Login::resolve(book, vault, &host.id, &local)
        .await
        .unwrap();
    assert_eq!(login.target.destination.user.as_str(), account);
    assert_eq!(login.target.destination.port, 2222);
}

#[test]
fn a_selected_account_edited_while_the_inventory_writer_is_held_is_not_published() {
    use tauminus_app::ports::HostStore as _;
    use tauminus_app::vault::IdentityInput;

    let (desktop, _scratch) = app("csv-identity-before-publication");
    call(
        &desktop,
        "vault_create",
        json!({"password":"fixture passphrase"}),
    )
    .unwrap();
    let vault = desktop.state::<Arc<Vault>>();
    block_on(async {
        let dir = scratch("identity-before-publication");
        let book = book_in(&dir).await;
        let edit = |id, account: &str| IdentityInput {
            id,
            name: "Build".into(),
            user: Some(account.into()),
            ..Default::default()
        };
        let id = vault.save_identity(edit(None, "reviewed")).await.unwrap();
        book.edit(|inventory| {
            let mut root = group("csv", GROUP, None, None);
            root.settings.identity = Some(IdentityId::parse(id.as_str()).unwrap());
            inventory.put_group(root)
        })
        .await
        .unwrap();
        let import = CsvImport::default();
        let preview = prepare(
            &mut *import.0.lock().await,
            &book,
            "Name,Host\nbuild,build.example\n".into(),
            None,
            Some(&vault),
        )
        .await
        .unwrap();
        let metadata = import.identities(preview.token, &vault).await.unwrap();
        assert_eq!(metadata[0].user.as_deref(), Some("reviewed"));

        let disk = tauminus_store::JsonHostStore::new(dir.join("hosts.json"));
        let writer = disk.hold_writers().await.unwrap();
        let save = apply(&import, &book, preview.token, vec![0]);
        tokio::pin!(save);
        // With an uncontended book, CSV reaches the disk save on its first poll.
        tokio::select! {
            biased;
            _ = &mut save => panic!("the host file writer is still held"),
            () = std::future::ready(()) => {}
        }
        tokio::select! {
            biased;
            _ = book.snapshot() => panic!("the import has not entered the inventory edit"),
            () = std::future::ready(()) => {}
        }
        vault
            .save_identity_printed(edit(Some(id), "changed"))
            .await
            .unwrap();
        drop(writer);
        let result = save.await;
        assert_eq!(disk.load().await.unwrap().0.hosts().count(), 0);
        let failure = result
            .err()
            .expect("a changed CSV account needs a fresh selection");
        assert!(
            failure.message.contains("changed") || failure.message.contains("refresh"),
            "unexpected save failure: {failure:?}"
        );
        std::fs::remove_dir_all(dir).unwrap();
    });
}

#[test]
fn changing_the_connections_default_before_inventory_publication_requires_review() {
    check_default_change_while_saving(ReviewedIdentity::EmptyDefault);
}

#[test]
fn changing_the_connections_default_before_inventory_publication_from_a_to_b_requires_review() {
    check_default_change_while_saving(ReviewedIdentity::DefaultA);
}

#[test]
fn changing_the_connections_default_before_inventory_publication_keeps_the_group_identity() {
    check_default_change_while_saving(ReviewedIdentity::GroupA);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReviewedIdentity {
    EmptyDefault,
    DefaultA,
    GroupA,
}

#[expect(
    clippy::too_many_lines,
    reason = "one save raced against a default change, checked for each reviewed identity"
)]
fn check_default_change_while_saving(reviewed: ReviewedIdentity) {
    use tauminus_app::ports::HostStore as _;
    use tauminus_domain::settings::{Scope, Value};

    let fixture = format!("file-default-before-publication-{reviewed:?}");
    let (desktop, _scratch) = app(&fixture);
    call(
        &desktop,
        "vault_create",
        json!({"password":"fixture passphrase"}),
    )
    .unwrap();
    let identity = |name: &str, user: &str| {
        let id = call(
            &desktop,
            "identity_save",
            json!({"identity":{"name":name,"user":user}}),
        )
        .unwrap();
        IdentityId::parse(id.as_str().unwrap()).unwrap()
    };
    let a = identity("A", "account-a");
    let b = identity("B", "account-b");
    block_on(async {
        let dir = scratch(&fixture);
        let book = book_in(&dir).await;
        let settings = desktop.state::<crate::settings::Settings>();
        let crate::settings::Settings::Ready(settings) = settings.inner() else {
            panic!("the fixture needs a settings book");
        };
        assert!(book.set_link_settings(settings.clone()));
        let set_default = async |identity: &IdentityId| {
            settings
                .write(
                    &Scope::App,
                    "connections.identity",
                    Value::Text(identity.as_str().into()),
                )
                .await
                .unwrap();
        };
        if reviewed != ReviewedIdentity::EmptyDefault {
            set_default(&a).await;
        }
        if reviewed == ReviewedIdentity::GroupA {
            // The group and the initial default deliberately name the same identity.
            book.edit(|inventory| {
                let mut root = group("csv", GROUP, None, None);
                root.settings.identity = Some(a.clone());
                inventory.put_group(root)
            })
            .await
            .unwrap();
        }
        let vault = desktop.state::<Arc<Vault>>();
        let import = CsvImport::default();
        let first = prepare(
            &mut *import.0.lock().await,
            &book,
            "Name,Host,User,Port\nbuild,build.example,file-user,2222\n".into(),
            None,
            Some(&vault),
        )
        .await
        .unwrap();
        let row = &first.rows[0];
        let scoped = import.identities(first.token, &vault).await.unwrap();
        let account = if reviewed == ReviewedIdentity::EmptyDefault {
            assert!(row.identity.is_none());
            assert_eq!(scoped, Vec::<IdentitySummary>::new());
            assert_eq!(row.user.as_deref(), Some("file-user"));
            "file-user"
        } else {
            assert_eq!(row.identity.as_deref(), Some(a.as_str()));
            assert_eq!(scoped.len(), 1);
            assert_eq!(scoped[0].id, a.as_str());
            let user = scoped[0].user.as_deref().unwrap();
            assert_eq!(user, "account-a");
            user
        };
        let disk = tauminus_store::JsonHostStore::new(dir.join("hosts.json"));
        let writer = disk.hold_writers().await.unwrap();
        let save = apply(&import, &book, first.token, vec![0]);
        tokio::pin!(save);
        tokio::select! {
            biased;
            _ = &mut save => panic!("the host file writer is still held"),
            () = std::future::ready(()) => {}
        }
        tokio::select! {
            biased;
            _ = book.snapshot() => panic!("the import has not entered the inventory edit"),
            () = std::future::ready(()) => {}
        }
        set_default(&b).await;
        drop(writer);
        let result = save.await;
        let reopened = book_in(&dir).await;
        let saved = reopened.snapshot().await;
        if reviewed == ReviewedIdentity::GroupA {
            assert_eq!(result.unwrap().result.added, 1);
            assert_eq!(saved.hosts().count(), 1);
            let host = saved.hosts().next().unwrap();
            let group = saved.group(host.group.as_ref().unwrap()).unwrap();
            assert_eq!(group.id.as_str(), "csv");
            assert_eq!(group.settings.identity.as_ref(), Some(&a));
            assert!(host.settings.identity.is_none());
            assert!(reopened.set_link_settings(settings.clone()));
            assert_eq!(reopened.link_settings(&host.id).identity.as_ref(), Some(&b));
            assert_saved_account(&reopened, &vault, "build", Some(&a), account).await;
        } else {
            assert_eq!(saved.hosts().count(), 0);
            let failure = result
                .err()
                .expect("a changed default needs a fresh selection");
            assert!(
                failure.message.contains("changed") || failure.message.contains("refresh"),
                "unexpected save failure: {failure:?}"
            );
        }
        std::fs::remove_dir_all(dir).unwrap();
    });
}

#[test]
fn discarding_a_preview_during_its_identity_read_keeps_the_replacement_preview() {
    let (desktop, _scratch) = app("discard-pending-file-identities");
    call(
        &desktop,
        "vault_create",
        json!({"password":"fixture passphrase"}),
    )
    .unwrap();
    let id = call(
        &desktop,
        "identity_save",
        json!({"identity":{"name":"Build","user":"reviewed"}}),
    )
    .unwrap();
    // The spawned metadata reader can only run when this thread yields.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let hosts = desktop.state::<Hosts>();
        let book = hosts.book().unwrap();
        let vault = desktop.state::<Arc<Vault>>();
        let import = desktop.state::<CsvImport>();
        book.edit(|inventory| {
            let mut root = group("csv", GROUP, None, None);
            root.settings.identity = Some(IdentityId::parse(id.as_str().unwrap()).unwrap());
            inventory.put_group(root)
        })
        .await
        .unwrap();
        let preview = async |source: &'static str| {
            prepare(
                &mut *import.0.lock().await,
                book,
                source.into(),
                None,
                Some(&vault),
            )
            .await
            .unwrap()
        };
        let first = preview("Name,Host\nold,old.example\n").await;
        let read = import.identities(first.token, &vault);
        tokio::pin!(read);
        tokio::select! {
            biased;
            _ = &mut read => panic!("the vault read should still be pending"),
            () = std::future::ready(()) => {}
        }
        tokio::select! {
            biased;
            result = csv_discard(desktop.state(), first.token) => result.unwrap(),
            () = std::future::ready(()) => panic!("discard is waiting for vault metadata"),
        }
        let next = preview("Name,Host\nnew,new.example\n").await;
        assert_ne!(first.token, next.token);
        assert_eq!(read.await.unwrap_err().code, ErrorCode::NotFound);
        let listed = import.identities(next.token, &vault).await.unwrap();
        assert_eq!(listed[0].user.as_deref(), Some("reviewed"));
        let saved = apply(&import, book, next.token, vec![0]).await.unwrap();
        assert_eq!(saved.result.added, 1);
        let inventory = book.snapshot().await;
        assert_eq!(inventory.hosts().next().unwrap().label.as_str(), "new");
    });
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
    let window = call(&desktop, "identities_list", json!({})).unwrap();
    assert_eq!(window[0]["user"], "first-account");
    call(
        &desktop,
        "identity_save",
        json!({"identity":{"id":id.as_str(),"name":"Build","user":"preview-account"}}),
    )
    .unwrap();
    let vault = desktop.state::<Arc<Vault>>();
    let dir = scratch("moba-vault-revision");
    let path = dir.join("bookmarks.ini");
    std::fs::write(
        &path,
        "[Bookmarks]\nhost=#109#0%build.example%2222%fallback\n",
    )
    .unwrap();
    let book = block_on(book_in(&dir));
    block_on(book.edit(|inventory| {
        let mut root = group("moba", "MobaXterm", None, None);
        root.settings.identity = Some(id.clone());
        inventory.put_group(root)
    }))
    .unwrap();
    let import = desktop.state::<CsvImport>();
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
    let first = block_on(preview());
    assert_eq!(first.rows[0].identity.as_deref(), Some(id.as_str()));
    let accounts = || {
        call(
            &desktop,
            "identities_list",
            json!({"previewToken":first.token}),
        )
        .unwrap()
    };
    assert_eq!(accounts()[0]["user"], "preview-account");
    let file = serde_json::to_string(&first).unwrap();
    assert!(!file.contains("first-account") && !file.contains("preview-account"));
    call(
        &desktop,
        "identity_save",
        json!({"identity":{"id":id.as_str(),"name":"Build","user":"second-account"}}),
    )
    .unwrap();
    assert_eq!(accounts(), json!([]));
    block_on(async {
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
        assert_saved_account(
            &book_in(&dir).await,
            &vault,
            "host",
            Some(&id),
            "second-account",
        )
        .await;
    });
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one preview followed through edits, remaps and an unlock"
)]
fn csv_confirms_only_selected_identity_revisions_across_edits_remaps_and_unlock() {
    let (desktop, _scratch) = app("csv-vault-revision");
    let password = json!({"password":"csv test passphrase"});
    call(&desktop, "vault_create", password.clone()).unwrap();
    let save = |id: Option<&str>, name: &str, user: &str| {
        call(
            &desktop,
            "identity_save",
            json!({"identity":{"id":id,"name":name,"user":user}}),
        )
        .unwrap()
    };
    let value = save(None, "Build", "window-account");
    let id = IdentityId::parse(value.as_str().unwrap()).unwrap();
    let stable = save(None, "Stable", "stable-account");
    let stable = IdentityId::parse(stable.as_str().unwrap()).unwrap();
    save(None, "Unrelated", "private-other-account");
    let accounts = |token| call(&desktop, "identities_list", json!({"previewToken":token}));
    let window = call(&desktop, "identities_list", json!({})).unwrap();
    assert_eq!(window.as_array().unwrap().len(), 3);
    assert_eq!(window[0]["user"], "window-account");
    save(Some(id.as_str()), "Build", "reviewed-account");

    let hosts = desktop.state::<Hosts>();
    let book = hosts.book().unwrap();
    let vault = desktop.state::<Arc<Vault>>();
    let import = desktop.state::<CsvImport>();
    block_on(book.edit(|inventory| {
        inventory.put_group(group("csv", GROUP, None, Some(2222)))?;
        for (name, identity) in [("Build", &id), ("Stable", &stable)] {
            let mut child = group(name, name, Some("csv"), None);
            child.settings.identity = Some(identity.clone());
            inventory.put_group(child)?;
        }
        Ok(())
    }))
    .unwrap();
    let source = concat!(
        "Name,Host,User,Folder\n",
        "build,build.example,fallback,Build\n",
        "plain,plain.example,plain-user,\n",
        "stable,stable.example,,Stable\n",
    );
    let open = || {
        block_on(async {
            prepare(
                &mut *import.0.lock().await,
                book,
                source.into(),
                None,
                Some(&vault),
            )
            .await
            .unwrap()
        })
    };
    let confirm = |token, chosen: &[u32]| {
        call(
            &desktop,
            "csv_import_chosen",
            json!({"token":token,"chosen":chosen}),
        )
    };
    let first = open();
    assert_eq!(first.rows[0].identity.as_deref(), Some(id.as_str()));
    assert!(first.rows[1].identity.is_none());
    let scoped = accounts(first.token).unwrap();
    assert_eq!(scoped.as_array().unwrap().len(), 2);
    assert_eq!(scoped[0]["user"], "reviewed-account");
    assert_eq!(scoped[1]["user"], "stable-account");
    let file = serde_json::to_string(&first).unwrap();
    for account in [
        "window-account",
        "reviewed-account",
        "stable-account",
        "private-other-account",
    ] {
        assert!(!file.contains(account));
    }

    save(Some(id.as_str()), "Build", "edited-account");
    assert!(confirm(first.token, &[0]).is_err());
    assert_eq!(block_on(book.snapshot()).hosts().count(), 0);
    assert_eq!(accounts(first.token).unwrap(), json!([scoped[1]]));
    let fields: Vec<_> = first.columns.iter().map(|column| column.field).collect();
    let remapped = call(
        &desktop,
        "csv_remap",
        json!({"token":first.token,"fields":fields}),
    )
    .unwrap();
    assert_eq!(remapped["changedIdentities"], json!([id.as_str()]));
    assert!(accounts(first.token).is_err());
    assert!(remapped.get("token").is_none());
    let token: u32 = serde_json::from_value(remapped["previewId"].clone()).unwrap();
    assert_eq!(accounts(token).unwrap()[0]["user"], "edited-account");
    save(Some(id.as_str()), "Build", "final-account");
    assert!(confirm(token, &[0]).is_err());
    assert_eq!(confirm(token, &[1, 2]).unwrap()["result"]["added"], 2);
    block_on(assert_saved_account(
        book,
        &vault,
        "plain",
        None,
        "plain-user",
    ));
    block_on(assert_saved_account(
        book,
        &vault,
        "stable",
        Some(&stable),
        "stable-account",
    ));

    call(&desktop, "vault_lock", json!({})).unwrap();
    let locked = open();
    assert_eq!(locked.rows[0].user.as_deref(), Some("fallback"));
    assert_eq!(accounts(locked.token).unwrap_err()["code"], "vault_locked");
    call(&desktop, "vault_unlock", password).unwrap();
    assert_eq!(accounts(locked.token).unwrap(), json!([]));
    assert!(confirm(locked.token, &[0]).is_err());
    assert_eq!(block_on(book.snapshot()).hosts().count(), 2);
    let fresh = open();
    assert_eq!(accounts(fresh.token).unwrap()[0]["user"], "final-account");
    assert_eq!(confirm(fresh.token, &[0]).unwrap()["result"]["added"], 1);
    block_on(assert_saved_account(
        book,
        &vault,
        "build",
        Some(&id),
        "final-account",
    ));
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one preview followed through remaps and concurrent changes"
)]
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
    block_on(async {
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
            Some(&vault),
        )
        .await
        .unwrap();
        let fields = vec![
            Some(CsvField::Name),
            Some(CsvField::Host),
            None,
            Some(CsvField::Group),
        ];
        let remapped = prepare(
            &mut *import.0.lock().await,
            &book,
            source,
            Some(fields),
            Some(&vault),
        )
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
            Some(&green),
            "fixture-green-account",
        )
        .await;

        let source: Arc<str> = "Name,Host,Folder\nsecond,other.example,Green/West\n".into();
        let previous = prepare(
            &mut *import.0.lock().await,
            &book,
            Arc::clone(&source),
            None,
            Some(&vault),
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
        let fresh = prepare(
            &mut *import.0.lock().await,
            &book,
            source,
            None,
            Some(&vault),
        )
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
            Some(&blue),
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
        fn link_settings(&self, host: Option<&HostId>) -> LinkSettings {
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
        None,
    )
    .await
    .unwrap();
    assert_eq!(old.rows[0].identity.as_deref(), Some("first-default"));
    *defaults.0.lock().unwrap() = IdentityId::parse("second-default").unwrap();
    assert!(apply(&import, &book, old.token, vec![0]).await.is_err());
    assert_eq!(book_in(&dir).await.snapshot().await.hosts().count(), 0);
    let fresh = prepare(&mut *import.0.lock().await, &book, source, None, None)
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
