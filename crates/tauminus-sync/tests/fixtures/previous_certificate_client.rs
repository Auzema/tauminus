// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Test adapter for the ee785c7b checkout. Include in engine/identity_tests.rs,
// then point TAUMINUS_PREVIOUS_SYNC_TEST at its compiled sync library tests.
#[tokio::test]
#[ignore = "launched by the current build with an isolated compatibility profile"]
async fn previous_certificate_client() {
    let root = PathBuf::from(std::env::var_os("TAUMINUS_ROLLBACK_FIXTURE").unwrap());
    let target = Arc::new(Folder::new(root.join("target")));
    let key = || join(target.as_ref(), "correct horse").unwrap();
    let profile = root.join("profile");
    if std::env::var("TAUMINUS_ROLLBACK_PHASE").unwrap() == "initialize" {
        let a = device(&profile, &target, key()).await;
        a.vault
            .save_identity(identity("ordinary", "one", true))
            .await
            .unwrap();
        a.sync().await;
        std::fs::write(root.join("verified-initialize"), []).unwrap();
        return;
    }
    let open = |dir: &Path| {
        let backend =
            FileVaultBackend::new(VaultFile::new(dir.join("vault.json")), Arc::new(NoKeychain));
        Vault::new(Arc::new(backend), tauminus_app::vault::DEFAULT_IDLE)
    };
    let upgraded = open(&profile);
    upgraded
        .unlock(Secret::new("vault password".into()))
        .await
        .unwrap();
    let mut names: Vec<_> = upgraded
        .identities()
        .await
        .unwrap()
        .into_iter()
        .map(|i| i.name)
        .collect();
    names.sort();
    assert_eq!(names, ["certified", "ordinary"]);
    upgraded
        .save_identity(identity("local edit on previous build", "three", false))
        .await
        .unwrap();
    let dir = root.join("restored");
    let vault = open(&dir);
    vault
        .unlock(Secret::new("vault password".into()))
        .await
        .unwrap();
    let hosts = HostBook::open(Arc::new(JsonHostStore::new(dir.join("hosts.json"))))
        .await
        .unwrap();
    let snippets = SnippetBook::open(Arc::new(JsonSnippetStore::new(dir.join("snippets.json"))))
        .await
        .unwrap();
    let trust = Trust::open(Arc::new(JsonTrustStore::new(dir.join("sync-review.json"))))
        .await
        .unwrap();
    let remote = Remote::new(target.clone(), key(), dir.join("sync-state.json"));
    let result = Syncer::default()
        .run(
            &hosts,
            &snippets,
            None,
            Some(&SharedIdentities {
                vault: &vault,
                deriver: Arc::new(Derive),
            }),
            &trust,
            &remote,
        )
        .await;
    assert!(
        matches!(
            result,
            Err(tauminus_app::SyncRunError::Sync(SyncError::Newer(_)))
        ),
        "{result:?}"
    );
    std::fs::write(root.join("verified-rollback"), []).unwrap();
}
