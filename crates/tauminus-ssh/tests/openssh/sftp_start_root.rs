// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use std::os::unix::fs::MetadataExt as _;
use std::path::PathBuf;
use tauminus_app::ports::{DirectoryIdentity, TransferProgress, Upload};

#[tokio::test]
async fn an_sftp_only_account_stages_in_its_own_incoming_from_a_root_start() {
    let client = Client::new("");
    let local_server;
    let (server, key, incoming, remote) = if let Ok(port) =
        std::env::var("TAUMINUS_TEST_CHROOT_PORT")
    {
        // An administrator can supply a root-owned ChrootDirectory with an
        // account-owned /incoming. Assertions read the host side of that mount.
        let key = PathBuf::from(std::env::var_os("TAUMINUS_TEST_CHROOT_KEY").unwrap());
        let incoming = PathBuf::from(std::env::var_os("TAUMINUS_TEST_CHROOT_INCOMING").unwrap());
        assert_eq!(
            std::fs::metadata(incoming.parent().unwrap()).unwrap().uid(),
            0
        );
        (
            endpoint("127.0.0.1", port.parse().unwrap()),
            key,
            incoming,
            "/incoming/copy".to_owned(),
        )
    } else {
        let Some(sshd) = sshd_binary() else {
            return;
        };
        let key = client.user_key("id", "");
        local_server = Sshd::start(
            &sshd,
            &[&client.scratch.path("id.pub")],
            None,
            SshdOptions {
                extra: vec![
                    "Subsystem sftp internal-sftp".into(),
                    "ForceCommand internal-sftp -d /".into(),
                ],
                ..SshdOptions::default()
            },
        );
        let incoming = client.scratch.path("incoming");
        std::fs::create_dir(&incoming).unwrap();
        let remote = incoming.join("copy").to_str().unwrap().to_owned();
        (local_server.endpoint(), key, incoming, remote)
    };
    let owner = std::fs::metadata(&incoming).unwrap().uid();
    let target = target(server, vec![], Route::Direct, key_auth(&[key]));
    let connection = client
        .connector
        .connection(
            &target,
            prompter(&ScriptedPrompter::trust()),
            Arc::default(),
            false,
        )
        .await
        .unwrap();
    let sftp = connection.open_sftp().await.unwrap();
    assert_eq!(sftp.canonicalize(".").await.unwrap(), "/");
    let stage = sftp
        .copy_directory(&remote, 0o755, Some(1_700_000_000))
        .await
        .unwrap();
    assert!(matches!(stage.identity, DirectoryIdentity::Sftp { uid, .. } if uid == owner));
    assert!(!incoming.join("copy").exists());
    let source = client.scratch.path("source");
    std::fs::write(&source, b"incoming child").unwrap();
    let job = Upload {
        local: source.into(),
        remote: format!("{}/child", stage.work_path),
        host: "fixture".into(),
        destination_login: None,
        overwrite: false,
        state: client.scratch.path("state"),
        resume: true,
        owner: 0,
    };
    let (progress, _) = tokio::sync::watch::channel(TransferProgress::default());
    let (_stop, cancel) = tokio::sync::watch::channel(());
    sftp.upload(&job, progress, cancel).await.unwrap();
    connection
        .open_sftp()
        .await
        .unwrap()
        .publish_directory(&stage)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read(incoming.join("copy/child")).unwrap(),
        b"incoming child"
    );
    let metadata = std::fs::metadata(incoming.join("copy")).unwrap();
    assert_eq!(metadata.mode() & 0o777, 0o755);
    assert_eq!(metadata.mtime(), 1_700_000_000);
}
