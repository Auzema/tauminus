// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#[tokio::test]
#[ignore = "run by the current client's isolated compatibility test"]
async fn previous_snippet_client() {
    use std::io::{Read as _, Write as _};
    use tauminus_app::ports::{Secret, SnippetStore, SyncedIdentity};
    use tauminus_domain::{Library, Snippet, SnippetId};
    let root = PathBuf::from(std::env::var_os("TAUMINUS_SNIPPET_ROOT").unwrap());
    let dir = PathBuf::from(std::env::var_os("TAUMINUS_SNIPPET_PROFILE").unwrap());
    let phase = std::env::var("TAUMINUS_SNIPPET_PHASE").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    let folder = Arc::new(Folder::new(root.join("target")));
    let key = join(&*folder, "correct horse").unwrap();
    let remote = Remote::new(folder, key, dir.join("state"));
    let store = JsonSnippetStore::new(dir.join("snippets.json"));
    let mut library = store.load().await.unwrap();
    let make = |id: &str, body: &str| {
        Snippet::new(
            SnippetId::parse(id).unwrap(),
            Label::parse(id).unwrap(),
            None,
            body.into(),
        )
        .unwrap()
    };
    if phase.starts_with("init") {
        library = Library::new(vec![make("first", "original"), make("removed", "old")]).unwrap();
    } else {
        library.put(make("first", "legacy local edit")).unwrap();
    }
    store.save(&library).await.unwrap();
    let mut data = SyncData {
        snippets: library,
        ..SyncData::default()
    };
    if phase == "init-credential" {
        data.identities.push(SyncedIdentity {
            id: "fixture".into(),
            name: "Fixture".into(),
            user: None,
            password: Some(Secret::new("fixture".into())),
            private_key: None,
            passphrase: None,
        });
    }
    let merged = match remote.merge(data).await {
        Ok(result) => {
            assert_ne!(phase, "refuse");
            result
        }
        Err(SyncError::Newer(_)) if phase == "refuse" => return,
        Err(error) => panic!("{error}"),
    };
    store.save(&merged.data.snippets).await.unwrap();
    for part in [
        SyncPart::Hosts,
        SyncPart::Projects,
        SyncPart::Snippets,
        SyncPart::Identities,
    ] {
        remote.adopt(part).await.unwrap();
    }
    if phase == "hold" {
        println!("SNIPPET_PUBLICATION_STAGED");
        std::io::stdout().flush().unwrap();
        std::io::stdin().read_exact(&mut [0]).unwrap();
    }
    remote.publish().await.unwrap();
}
