// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::super::{Remote, create, join};
use crate::seal::Kdf;
use crate::target::{Folder, Target as _, parse_object};
use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use tauminus_app::ports::{SnippetStore, SyncData, SyncPart, SyncRemote};
use tauminus_domain::{Label, Library, Snippet, SnippetId};
use tauminus_store::JsonSnippetStore;

fn previous(binary: &Path, root: &Path, profile: &Path, phase: &str) -> Command {
    let mut command = Command::new(binary);
    command
        .args([
            "--ignored",
            "--exact",
            "engine::tests::previous_snippet_client",
            "--nocapture",
        ])
        .env("TAUMINUS_SNIPPET_ROOT", root)
        .env("TAUMINUS_SNIPPET_PROFILE", profile)
        .env("TAUMINUS_SNIPPET_PHASE", phase);
    command
}

#[expect(
    clippy::disallowed_methods,
    reason = "collects the previous test binary and its assertion output"
)]
fn finish(command: &mut Command) {
    let output = command.output().unwrap();
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
        "{} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn hold_old_publication(binary: &Path, root: &Path, dir: &Path) -> Child {
    let mut child = previous(binary, root, dir, "hold")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while output.read_line(&mut line).unwrap() != 0 {
        if line.contains("SNIPPET_PUBLICATION_STAGED") {
            child.stdout = Some(output.into_inner());
            return child;
        }
        line.clear();
    }
    panic!(
        "old process did not reach staged publication: {:?}",
        child.wait()
    );
}

fn snippet(id: &str, body: &str) -> Snippet {
    Snippet::new(
        SnippetId::parse(id).unwrap(),
        Label::parse(id).unwrap(),
        None,
        body.into(),
    )
    .unwrap()
}

fn assert_contents(library: &Library, description: &str) {
    let ids: Vec<_> = library.snippets().map(|s| s.id.to_string()).collect();
    assert_eq!(ids, ["described", "first"]);
    let added = library
        .get(&SnippetId::parse("described").unwrap())
        .unwrap();
    assert_eq!(added.description(), description);
    assert_eq!(added.body(), "new body");
}

async fn observe(folder: &Arc<Folder>, profile: PathBuf, description: &str) {
    let observer = Remote::new(
        folder.clone(),
        join(&**folder, "correct horse").unwrap(),
        profile,
    );
    let result = observer.merge(SyncData::default()).await.unwrap();
    assert_contents(&result.data.snippets, description);
    assert_eq!(result.data.identities.len(), 0);
}

#[tokio::test]
#[ignore = "ci/certificate-rollback.sh supplies the compiled old client"]
async fn both_clients_keep_the_upgraded_library() {
    let binary = PathBuf::from(std::env::var_os("TAUMINUS_PREVIOUS_SYNC_TEST").unwrap());
    for (case, description) in [
        ("plain", ""),
        ("description", "project note"),
        ("staged", "project note"),
        ("restored", ""),
        ("restored-description", "project note"),
        ("credential", ""),
    ] {
        let root =
            std::env::temp_dir().join(format!("tauminus-snippet-{}-{}", std::process::id(), case));
        fs::create_dir(&root).unwrap();
        let profile = root.join("profile");
        let folder = Arc::new(Folder::new(root.join("target")));
        let key = create(&*folder, "correct horse", Kdf::LEAST).unwrap();
        finish(&mut previous(
            &binary,
            &root,
            &profile,
            if case == "credential" {
                "init-credential"
            } else {
                "init"
            },
        ));
        let mut names = folder
            .list()
            .unwrap()
            .into_iter()
            .filter(|n| parse_object(n).is_some());
        let predecessor = names.next().unwrap();
        assert!(names.next().is_none());
        let restored = root.join("restored");
        if case.starts_with("restored") {
            fs::create_dir(&restored).unwrap();
            for file in fs::read_dir(&profile).unwrap() {
                let file = file.unwrap();
                fs::copy(file.path(), restored.join(file.file_name())).unwrap();
            }
        }
        let mut held = (case == "staged").then(|| hold_old_publication(&binary, &root, &profile));
        let store = JsonSnippetStore::for_config(&profile).await.unwrap();
        let seed = store.load().await.unwrap();
        assert!(seed.get(&SnippetId::parse("removed").unwrap()).is_some());
        let library = Library::new(vec![
            snippet("first", "original"),
            snippet("described", "new body")
                .with_description(description.into())
                .unwrap(),
        ])
        .unwrap();
        store.save(&library).await.unwrap();
        let remote = Remote::new(folder.clone(), key, profile.join("state"));
        let merged = remote
            .merge(SyncData {
                snippets: library,
                ..SyncData::default()
            })
            .await
            .unwrap();
        assert_contents(&merged.data.snippets, description);
        store.save(&merged.data.snippets).await.unwrap();
        let local = fs::read(profile.join("snippets-v2.json")).unwrap();
        for part in [
            SyncPart::Hosts,
            SyncPart::Projects,
            SyncPart::Settings,
            SyncPart::Snippets,
            SyncPart::Identities,
        ] {
            remote.adopt(part).await.unwrap();
        }
        remote.publish().await.unwrap();
        assert!(!folder.list().unwrap().contains(&predecessor));
        assert_eq!(fs::read(profile.join("snippets-v2.json")).unwrap(), local);
        observe(&folder, root.join("observer-before"), description).await;
        if let Some(mut child) = held.take() {
            child.stdin.take().unwrap().write_all(b"x").unwrap();
            assert!(child.wait_with_output().unwrap().status.success());
        } else {
            finish(&mut previous(
                &binary,
                &root,
                if case.starts_with("restored") {
                    &restored
                } else {
                    &profile
                },
                if description.is_empty() {
                    "edit"
                } else {
                    "refuse"
                },
            ));
        }
        assert_eq!(fs::read(profile.join("snippets-v2.json")).unwrap(), local);
        assert_contents(&store.load().await.unwrap(), description);
        observe(&folder, root.join("observer-after"), description).await;
        fs::remove_dir_all(root).unwrap();
    }
}

async fn sync(remote: &Remote, store: &JsonSnippetStore) -> Library {
    let merged = remote
        .merge(SyncData {
            snippets: store.load().await.unwrap(),
            ..SyncData::default()
        })
        .await
        .unwrap();
    store.save(&merged.data.snippets).await.unwrap();
    for part in [
        SyncPart::Hosts,
        SyncPart::Projects,
        SyncPart::Settings,
        SyncPart::Snippets,
        SyncPart::Identities,
    ] {
        remote.adopt(part).await.unwrap();
    }
    remote.publish().await.unwrap();
    merged.data.snippets
}

#[tokio::test]
async fn old_edits_after_upgrade_opens_survive_the_first_upgraded_sync() {
    for mode in ["complete", "header-only", "missing-header"] {
        let root = std::env::temp_dir().join(format!(
            "tauminus-snippet-delay-{mode}-{}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let folder = Arc::new(Folder::new(root.join("target")));
        let key = create(&*folder, "correct horse", Kdf::LEAST).unwrap();
        let state = root.join("state");
        let old = Remote::at_profile(folder.clone(), key, state.clone());
        let legacy = JsonSnippetStore::new(root.join("snippets.json"));
        let mut library = Library::new(vec![
            snippet("first", "initial"),
            snippet("removed", "intentional deletion"),
            snippet("local-edit", "before"),
        ])
        .unwrap();
        legacy.save(&library).await.unwrap();
        sync(&old, &legacy).await;
        let current = JsonSnippetStore::for_config(&root).await.unwrap();
        library.put(snippet("old-only", "first edit")).unwrap();
        legacy.save(&library).await.unwrap();
        sync(&old, &legacy).await;
        library.put(snippet("old-only", "second edit")).unwrap();
        library.put(snippet("first", "legacy body")).unwrap();
        legacy.save(&library).await.unwrap();
        sync(&old, &legacy).await;
        let upgraded_library = Library::new(vec![
            snippet("first", "initial")
                .with_description("upgraded description".into())
                .unwrap(),
            snippet("new-only", "added in upgraded library"),
            snippet("local-edit", "after"),
        ])
        .unwrap();
        current.save(&upgraded_library).await.unwrap();
        if mode == "header-only" {
            fs::remove_file(state.with_extension("doc")).unwrap();
        } else if mode == "missing-header" {
            fs::remove_file(&state).unwrap();
        }
        let upgraded = Remote::new(
            folder.clone(),
            join(&*folder, "correct horse").unwrap(),
            state,
        );
        let merged = sync(&upgraded, &current).await;
        let id = |name| SnippetId::parse(name).unwrap();
        assert_eq!(
            merged.get(&id("old-only")).unwrap().body(),
            "second edit",
            "{mode}"
        );
        assert_eq!(
            merged.get(&id("first")).unwrap().body(),
            "legacy body",
            "{mode}"
        );
        assert_eq!(
            merged.get(&id("first")).unwrap().description(),
            "upgraded description",
            "{mode}"
        );
        assert!(merged.get(&id("new-only")).is_some(), "{mode}");
        assert_eq!(
            merged.get(&id("local-edit")).unwrap().body(),
            "after",
            "{mode}"
        );
        assert!(merged.get(&id("removed")).is_none(), "{mode}");
        assert!(!root.join("snippets-v2.seed").exists());
        let observer = Remote::at_profile(
            folder.clone(),
            join(&*folder, "correct horse").unwrap(),
            root.join("observer"),
        );
        assert_eq!(
            observer
                .merge(SyncData::default())
                .await
                .unwrap()
                .data
                .snippets,
            merged
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[tokio::test]
async fn partial_backups_preserve_uncertain_records_and_empty_files_apply_deletions() {
    for mode in ["no-ancestor", "no-previous", "neither", "empty"] {
        let root = std::env::temp_dir().join(format!(
            "tauminus-snippet-partial-{mode}-{}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let folder = Arc::new(Folder::new(root.join("target")));
        let key = create(&*folder, "correct horse", Kdf::LEAST).unwrap();
        let state = root.join("state");
        let old = Remote::at_profile(folder.clone(), key, state.clone());
        let legacy = JsonSnippetStore::new(root.join("snippets.json"));
        let mut data = Library::new(vec![snippet("known", "original")]).unwrap();
        legacy.save(&data).await.unwrap();
        sync(&old, &legacy).await;
        let current = JsonSnippetStore::for_config(&root).await.unwrap();
        data.put(snippet("late", "old client")).unwrap();
        legacy.save(&data).await.unwrap();
        sync(&old, &legacy).await;
        let peer = Remote::at_profile(
            folder.clone(),
            join(&*folder, "correct horse").unwrap(),
            root.join("peer"),
        );
        let peer_store = JsonSnippetStore::new(root.join("peer.json"));
        peer_store
            .save(&Library::new(vec![snippet("remote", "fresh peer")]).unwrap())
            .await
            .unwrap();
        sync(&peer, &peer_store).await;
        if mode == "no-ancestor" || mode == "neither" {
            fs::remove_file(root.join("snippets-v2.seed")).unwrap();
            current.save(&Library::default()).await.unwrap();
        }
        if mode == "no-previous" || mode == "neither" {
            fs::remove_file(root.join("snippets.json")).unwrap();
        } else if mode == "empty" {
            legacy.save(&Library::default()).await.unwrap();
        }
        let upgraded = Remote::new(
            folder.clone(),
            join(&*folder, "correct horse").unwrap(),
            state,
        );
        let merged = sync(&upgraded, &current).await;
        for (name, present) in [
            ("known", mode != "empty"),
            ("late", mode != "empty"),
            ("remote", true),
        ] {
            assert_eq!(
                merged.get(&SnippetId::parse(name).unwrap()).is_some(),
                present,
                "{mode}: {name}"
            );
        }
        let observer = Remote::at_profile(
            folder.clone(),
            join(&*folder, "correct horse").unwrap(),
            root.join("observer"),
        );
        assert_eq!(
            observer
                .merge(SyncData::default())
                .await
                .unwrap()
                .data
                .snippets,
            merged
        );
        fs::remove_dir_all(root).unwrap();
    }
}

#[tokio::test]
async fn a_durable_fork_retries_cleanup_only_for_its_own_ancestor() {
    for replace in [false, true] {
        let root = std::env::temp_dir().join(format!(
            "tauminus-snippet-clean-{replace}-{}",
            std::process::id()
        ));
        fs::create_dir(&root).unwrap();
        let folder = Arc::new(Folder::new(root.join("target")));
        let key = create(&*folder, "correct horse", Kdf::LEAST).unwrap();
        let state = root.join("state");
        let legacy = JsonSnippetStore::new(root.join("snippets.json"));
        legacy
            .save(&Library::new(vec![snippet("known", "stored")]).unwrap())
            .await
            .unwrap();
        let _current = JsonSnippetStore::for_config(&root).await.unwrap();
        let remote = Remote::new(folder.clone(), key, state.clone());
        remote.inner.prepare_snippet_profile().unwrap();
        let seed = root.join("snippets-v2.seed");
        assert!(seed.is_file());
        if replace {
            fs::remove_file(root.join("snippets-v2.json")).unwrap();
            let _new = JsonSnippetStore::for_config(&root).await.unwrap();
        }
        let contents = fs::read(&seed).unwrap();
        let restarted = Remote::new(
            folder.clone(),
            join(&*folder, "correct horse").unwrap(),
            state,
        );
        let loaded = restarted.inner.load();
        if replace {
            assert!(
                matches!(loaded, Err(super::SyncError::Target(message)) if message.contains("different upgrades"))
            );
            assert_eq!(fs::read(&seed).unwrap(), contents);
        } else {
            loaded.unwrap();
            assert!(!seed.exists());
        }
        fs::remove_dir_all(root).unwrap();
    }
}

#[tokio::test]
async fn a_pre_upgrade_staged_value_keeps_its_stamp_against_a_later_peer_edit() {
    let root = std::env::temp_dir().join(format!("tauminus-snippet-stage-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let folder = Arc::new(Folder::new(root.join("target")));
    let key = create(&*folder, "correct horse", Kdf::LEAST).unwrap();
    let state = root.join("state");
    let old = Remote::at_profile(folder.clone(), key, state.clone());
    let legacy = JsonSnippetStore::new(root.join("snippets.json"));
    sync(&old, &legacy).await;
    let peer = Remote::at_profile(
        folder.clone(),
        join(&*folder, "correct horse").unwrap(),
        root.join("other"),
    );
    let peer_store = JsonSnippetStore::new(root.join("other-snippets.json"));
    let library = |body| Library::new(vec![snippet("p", body)]).unwrap();
    peer_store.save(&library("before")).await.unwrap();
    sync(&peer, &peer_store).await;
    let staged = old.merge(SyncData::default()).await.unwrap();
    legacy.save(&staged.data.snippets).await.unwrap();
    let current = JsonSnippetStore::for_config(&root).await.unwrap();
    peer_store.save(&library("after")).await.unwrap();
    sync(&peer, &peer_store).await;
    let upgraded = Remote::new(
        folder.clone(),
        join(&*folder, "correct horse").unwrap(),
        state,
    );
    assert_eq!(sync(&upgraded, &current).await, library("after"));
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn a_header_only_legacy_backup_recovers_its_published_snippets() {
    let root = std::env::temp_dir().join(format!("tauminus-snippet-header-{}", std::process::id()));
    fs::create_dir(&root).unwrap();
    let folder = Arc::new(Folder::new(root.join("target")));
    let key = create(&*folder, "correct horse", Kdf::LEAST).unwrap();
    let path = root.join("state");
    let old = Remote::at_profile(folder.clone(), key, path.clone());
    old.merge(SyncData {
        snippets: Library::new(vec![snippet("saved", "body")]).unwrap(),
        ..SyncData::default()
    })
    .await
    .unwrap();
    for part in [
        SyncPart::Hosts,
        SyncPart::Projects,
        SyncPart::Settings,
        SyncPart::Snippets,
        SyncPart::Identities,
    ] {
        old.adopt(part).await.unwrap();
    }
    old.publish().await.unwrap();
    fs::remove_file(path.with_extension("doc")).unwrap();
    let recovered = Remote::new(
        folder.clone(),
        join(&*folder, "correct horse").unwrap(),
        path,
    );
    let merged = recovered.merge(SyncData::default()).await.unwrap();
    assert_eq!(
        merged
            .data
            .snippets
            .get(&SnippetId::parse("saved").unwrap())
            .unwrap()
            .body(),
        "body"
    );
    fs::remove_dir_all(root).unwrap();
}
