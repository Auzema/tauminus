// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

#[test]
fn paths_from_the_view_are_bounded() {
    assert!(checked("/srv").is_ok());
    assert!(checked("").is_err());
    assert!(checked("a\0b").is_err());
    assert!(checked(&"a".repeat(MAX_PATH + 1)).is_err());
}

#[test]
fn a_local_listing_shows_links_as_links_and_names_its_parent() {
    let dir = std::env::temp_dir().join(format!("tauminus-local-list-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("file"), b"abc").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink("file", dir.join("link")).unwrap();
    assert!(read_local(&dir, 1).is_err());
    let listing = read_local(&dir, MAX_LOCAL_ENTRIES).unwrap();
    let mut kinds: Vec<_> = listing
        .entries
        .iter()
        .map(|e| (e.name.clone(), e.kind, e.size))
        .collect();
    kinds.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(kinds[0], ("file".into(), EntryKindSpec::File, 3.0));
    #[cfg(unix)]
    assert_eq!(kinds[1].1, EntryKindSpec::Link);
    assert!(
        kinds
            .iter()
            .any(|k| k.0 == "sub" && k.1 == EntryKindSpec::Dir)
    );
    assert!(listing.parent.is_some());
    assert!(read_local(&dir.join("missing"), MAX_LOCAL_ENTRIES).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn file_errors_map_to_stable_codes() {
    let code = |error: FilesError| CommandError::from(error).code;
    assert!(matches!(code(FilesError::NoSession), ErrorCode::NotFound));
    assert!(matches!(
        code(FilesError::TooManySessions),
        ErrorCode::LimitReached
    ));
    assert!(matches!(
        code(FilesError::Sftp(SftpError::Cancelled)),
        ErrorCode::Cancelled
    ));
    assert!(matches!(
        code(FilesError::Connect(
            tauminus_app::ports::ConnectError::AuthFailed {
                endpoint: "a@b".into(),
                tried: vec![],
            }
        )),
        ErrorCode::AuthFailed
    ));
    assert!(matches!(
        code(FilesError::Connect(
            tauminus_app::ports::ConnectError::Secret(tauminus_app::vault::SecretError {
                manager: "1Password",
                message: "not signed in".into(),
                sign_in: "run op signin",
            })
        )),
        ErrorCode::SecretUnavailable
    ));
}

#[test]
fn local_transfer_accepts_only_ordinary_verbatim_windows_roots() {
    for (native, ordinary) in [
        (r"\\?\C:\Work", r"C:\Work"),
        (r"\\?\UNC\files\share\Work", r"\\files\share\Work"),
    ] {
        assert_eq!(
            local::windows_transfer_root(native).unwrap().as_str(),
            ordinary
        );
    }
    for invalid in [
        r"\\?\Volume{test}\Work",
        r"\\.\device",
        r"\\?\C:\Work\..\other",
        r"\\?\C:\Work\CON",
    ] {
        assert!(local::windows_transfer_root(invalid).is_err());
    }
}

#[test]
fn a_local_file_copies_between_paths_returned_by_native_listings() {
    use tauri::Manager as _;

    let (app, _scratch) = crate::ipc_tests::app("listing-transfer");
    let root = std::env::temp_dir().join(format!("pane-copy-listing-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    // As the native dialog spells it, which is how listings spell it too.
    let root = crate::ipc_tests::physical(&root);
    let from = root.join("Work");
    let into = root.join("Backup");
    std::fs::create_dir_all(&from).unwrap();
    std::fs::create_dir_all(&into).unwrap();
    std::fs::write(from.join("notes.txt"), b"fixture").unwrap();
    tauri::async_runtime::block_on(async {
        let source = local_list(from.to_str().unwrap().into()).await.unwrap();
        let destination = local_list(into.to_str().unwrap().into()).await.unwrap();
        let path = Path::new(&source.path).join(&source.entries[0].name);
        let grants = app.state::<TransferGrants>();
        let plan = grants.selected_plan(&path, &into);
        let id = transfer_sftp_file(
            app.state(),
            app.state(),
            app.state(),
            app.state(),
            SftpCopySpec {
                from: None,
                to: None,
                path: path.to_str().unwrap().into(),
                into: destination.path,
                name: path.file_name().unwrap().to_str().unwrap().into(),
                replace: None,
            },
            plan,
            Some(37),
        )
        .await
        .unwrap();
        assert!(matches!(grants.plan(plan).unwrap().receipt(37, false),
            Some(grants::TransferReceipt::File { id: queued }) if queued == id));
        let files = app.state::<Arc<Files>>();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                let row = files
                    .transfers()
                    .into_iter()
                    .find(|row| row.id == u64::from(id))
                    .unwrap();
                if row.status == TransferStatus::Completed {
                    break;
                }
                assert_ne!(row.status, TransferStatus::Failed, "{row:?}");
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    });
    assert_eq!(std::fs::read(into.join("notes.txt")).unwrap(), b"fixture");
    app.state::<Arc<Files>>().clear_history();
    // The plan pins the selected folders against deletion until a reload ends it.
    app.state::<TransferGrants>().page_reloaded();
    drop(app);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_local_conflict_can_replace_or_keep_both_without_losing_the_original() {
    use tauri::Manager as _;

    let (app, _scratch) = crate::ipc_tests::app("local-sftp-conflict");
    let home = app.state::<Home>();
    let root = home.0.as_ref().unwrap();
    let source = root.join("source");
    let destination = root.join("destination");
    std::fs::create_dir(&source).unwrap();
    std::fs::create_dir(&destination).unwrap();
    let path = source.join("release.tar.gz");
    let original = destination.join("release.tar.gz");
    let taken = destination.join("release (1).tar.gz");
    std::fs::write(&path, b"incoming").unwrap();
    std::fs::write(&original, b"existing").unwrap();
    std::fs::write(&taken, b"keep this too").unwrap();
    tauri::async_runtime::block_on(async {
        let files = app.state::<Arc<Files>>();
        let project = app.state::<Arc<ProjectFiles>>();
        let grants = app.state::<TransferGrants>();
        let plan = grants.selected_plan(&path, &destination);
        let queue = |approval| {
            local::transfer_local_file(
                &files,
                &project,
                &grants.plan(plan).unwrap(),
                path.to_str().unwrap(),
                destination.to_str().unwrap(),
                Some(("release.tar.gz", approval)),
            )
            .unwrap()
        };
        let wait_for = |id, status| {
            let files = Arc::clone(&files);
            async move {
                tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    loop {
                        let row = files
                            .transfers()
                            .into_iter()
                            .find(|row| row.id == u64::from(id))
                            .unwrap();
                        if row.status == status {
                            break row;
                        }
                        assert_ne!(row.status, TransferStatus::Failed, "{row:?}");
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap()
            }
        };
        let id = queue(None);
        let row = wait_for(id, TransferStatus::Conflict).await;
        assert_eq!(std::fs::read(&original).unwrap(), b"existing");
        assert!(
            local::transfer_local_file(
                &files,
                &project,
                &grants.plan(plan).unwrap(),
                path.to_str().unwrap(),
                destination.to_str().unwrap(),
                Some(("../out.tar.gz", None)),
            )
            .is_err()
        );
        let session = Arc::new(PromptBroker::default());
        let prompts = Channel::new(|_| Ok(()));
        files
            .resolve_conflict(
                u64::from(id),
                row.revision,
                ConflictChoice::KeepBoth,
                crate::ssh::prompter(&session, prompts),
            )
            .await
            .unwrap();
        wait_for(id, TransferStatus::Completed).await;
        assert_eq!(std::fs::read(&original).unwrap(), b"existing");
        assert_eq!(std::fs::read(&taken).unwrap(), b"keep this too");
        assert_eq!(
            std::fs::read(destination.join("release (2).tar.gz")).unwrap(),
            b"incoming"
        );
        wait_for(
            queue(FileVersion::read_local(&original).unwrap()),
            TransferStatus::Completed,
        )
        .await;
        assert_eq!(std::fs::read(&original).unwrap(), b"incoming");
    });
}

fn state(status: TransferStatus) -> TransferState {
    TransferState {
        id: 7,
        session: 2,
        direction: Direction::Upload,
        name: "a.log".into(),
        source: "/home/me/a.log".into(),
        destination: "/srv/a.log".into(),
        publication_pending: false,
        hosts: vec![tauminus_domain::HostId::parse("web").unwrap()],
        progress: tauminus_app::ports::TransferProgress {
            done: 5,
            total: 10,
            resumed_from: 2,
        },
        status,
        cause: None,
        conflict_version: None,
        note: None,
        stop_requested: None,
        resume: None,
        reselect_upload: false,
        speed: None,
        seconds_left: None,
        leftover: None,
        cleaning: false,
        revision: 7,
    }
}

#[test]
fn every_state_reaches_the_view_with_its_name() {
    let kind = |status| {
        serde_json::to_value(TransferView::from(state(status))).unwrap()["status"]["kind"].clone()
    };
    assert_eq!(kind(TransferStatus::Queued), "queued");
    assert_eq!(kind(TransferStatus::Transferring), "transferring");
    assert_eq!(kind(TransferStatus::Paused), "paused");
    assert_eq!(kind(TransferStatus::Completed), "completed");
    assert_eq!(kind(TransferStatus::Failed), "failed");
    assert_eq!(kind(TransferStatus::Cancelled), "cancelled");
}

#[test]
fn a_failed_row_carries_its_cause_and_the_resume_note() {
    let mut failed = state(TransferStatus::Failed);
    failed.cause = Some("no space left".into());
    failed.resume = Some(Start::Resume { offset: 4096 });
    let view = serde_json::to_value(TransferView::from(failed)).unwrap();
    assert_eq!(view["status"]["reason"], "no space left");
    assert_eq!(view["resume"]["kind"], "from");
    assert_eq!(view["resume"]["offset"], 4096.0);
    assert_eq!(view["source"], "/home/me/a.log");
    assert_eq!(view["destination"], "/srv/a.log");
    assert_eq!(view["hosts"], serde_json::json!(["web"]));
    let mut paused = state(TransferStatus::Paused);
    paused.resume = Some(Start::Fresh);
    let view = serde_json::to_value(TransferView::from(paused)).unwrap();
    assert_eq!(view["resume"]["kind"], "again");
    let mut disconnected = state(TransferStatus::Failed);
    disconnected.cause = Some("connection closed".into());
    disconnected.resume = Some(Start::Fresh);
    disconnected.reselect_upload = true;
    let view = serde_json::to_value(TransferView::from(disconnected)).unwrap();
    assert_eq!(view["status"]["reason"], "connection closed");
    assert_eq!(view["resume"]["kind"], "chooseFile");
}

#[test]
fn speed_and_time_left_are_missing_until_the_queue_has_them() {
    let view =
        serde_json::to_value(TransferView::from(state(TransferStatus::Transferring))).unwrap();
    assert!(view["speed"].is_null() && view["secondsLeft"].is_null());
    let mut known = state(TransferStatus::Transferring);
    known.speed = Some(2048);
    known.seconds_left = Some(30);
    let view = serde_json::to_value(TransferView::from(known)).unwrap();
    assert_eq!(view["speed"], 2048.0);
    assert_eq!(view["secondsLeft"], 30.0);
}

#[test]
fn queue_errors_map_to_stable_codes() {
    let code = |error: FilesError| CommandError::from(error).code;
    assert!(matches!(code(FilesError::NoTransfer), ErrorCode::NotFound));
    assert!(matches!(
        code(FilesError::TooManyTransfers),
        ErrorCode::LimitReached
    ));
    let illegal = FilesError::Transition(tauminus_domain::TransferTransitionError::Illegal {
        from: TransferStatus::Completed,
        action: "pause",
    });
    assert!(matches!(code(illegal), ErrorCode::NotAllowed));
}

#[test]
fn a_host_to_host_copy_reaches_the_view_as_a_copy() {
    let mut copy = state(TransferStatus::Transferring);
    copy.direction = Direction::Copy;
    let view = serde_json::to_value(TransferView::from(copy)).unwrap();
    assert_eq!(view["direction"], "copy");
}

#[test]
fn a_part_file_left_behind_reaches_the_view() {
    let mut row = state(TransferStatus::Cancelled);
    row.leftover = Some("The part file was left on the host".into());
    let view = serde_json::to_value(TransferView::from(row)).unwrap();
    assert_eq!(view["leftover"], "The part file was left on the host");
    let clean = serde_json::to_value(TransferView::from(state(TransferStatus::Cancelled))).unwrap();
    assert!(clean["leftover"].is_null());
}

#[test]
fn a_row_being_cleaned_says_so() {
    let mut row = state(TransferStatus::Cancelled);
    row.cleaning = true;
    let view = serde_json::to_value(TransferView::from(row)).unwrap();
    assert_eq!(view["cleaning"], true);
    let idle = serde_json::to_value(TransferView::from(state(TransferStatus::Cancelled))).unwrap();
    assert_eq!(idle["cleaning"], false);
}

#[test]
fn the_revision_reaches_the_view_and_an_ack_names_one() {
    let view = serde_json::to_value(TransferView::from(state(TransferStatus::Completed))).unwrap();
    assert_eq!(view["revision"], 7);
    let ack: AckSpec = serde_json::from_str(r#"{"id":3,"revision":7}"#).unwrap();
    assert_eq!((ack.id, ack.revision), (3, 7));
}

#[tokio::test]
async fn local_pane_rename_preserves_an_existing_destination() {
    let dir = std::env::temp_dir().join(format!("tauminus-pane-rename-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let from = dir.join("from");
    let to = dir.join("to");
    std::fs::write(&from, b"source").unwrap();
    std::fs::write(&to, b"destination").unwrap();
    let change = || ChangeSpec::Rename {
        from: from.to_str().unwrap().into(),
        to: to.to_str().unwrap().into(),
    };
    assert!(local::apply_change(change()).await.is_err());
    assert_eq!(std::fs::read(&from).unwrap(), b"source");
    assert_eq!(std::fs::read(&to).unwrap(), b"destination");
    std::fs::remove_file(&to).unwrap();
    local::apply_change(change()).await.unwrap();
    assert_eq!(std::fs::read(to).unwrap(), b"source");
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_local_folder_keeps_its_native_backslash_component() {
    let dir = std::env::temp_dir().join(format!("pane-native-name-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let name = r"work\notes";
    let make = |name: &str, local_source| ChangeSpec::TransferMkdir {
        parent: dir.to_str().unwrap().into(),
        name: name.into(),
        local_source,
        source_sessions: vec![],
        interactive: false,
        mode: Some(0o700),
        modified: None,
    };
    assert!(local::apply_change(make(name, false)).await.is_err());
    for invalid in [".", "..", "a/b", "a/", "./a", "/a"] {
        assert!(local::apply_change(make(invalid, true)).await.is_err());
    }
    let (_, _, stage) = local::apply_change(make(name, true))
        .await
        .unwrap()
        .unwrap();
    assert!(!dir.join(name).exists());
    let (_stop, cancel) = tokio::sync::watch::channel(());
    stage.finish(cancel).await.unwrap();
    assert_eq!(read_local(&dir, 1).unwrap().entries[0].name, name);
    assert!(dir.join(name).is_dir());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn local_pane_owner_can_change_a_mode_zero_file_without_reading_it() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = std::env::temp_dir().join(format!("tauminus-pane-chmod-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("private");
    std::fs::write(&file, b"fixture").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o000)).unwrap();
    let chmod = |path: &Path| ChangeSpec::Chmod {
        path: path.to_str().unwrap().into(),
        mode: 0o600,
    };
    local::apply_change(chmod(&file)).await.unwrap();
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o7777,
        0o600
    );
    let link = dir.join("link");
    std::os::unix::fs::symlink(&file, &link).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
    let _ = local::apply_change(chmod(&link)).await;
    assert_eq!(
        std::fs::metadata(file).unwrap().permissions().mode() & 0o7777,
        0o400
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn listing_refuses_unrepresentable_names_before_exposing_an_action() {
    use std::os::unix::ffi::OsStrExt as _;
    let dir = std::env::temp_dir().join(format!("tauminus-pane-names-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let invalid = dir.join(std::ffi::OsStr::from_bytes(b"notes-\xff"));
    let literal = dir.join("notes-\u{fffd}");
    let kept = crate::ipc_tests::write_non_utf8(&invalid, b"first");
    std::fs::write(&literal, b"second").unwrap();
    assert_eq!(read_local(&dir, 100).is_err(), kept);
    let selected =
        tauri::async_runtime::block_on(local_entry(literal.to_str().unwrap().into())).unwrap();
    assert_eq!(selected.name, "notes-\u{fffd}");
    assert!(matches!(selected.kind, EntryKindSpec::File));
    assert_eq!(std::fs::read(&literal).unwrap(), b"second");
    if kept {
        assert_eq!(std::fs::read(&invalid).unwrap(), b"first");
        std::fs::remove_file(invalid).unwrap();
    }
    assert_eq!(
        read_local(&dir, 100).unwrap().entries[0].name,
        "notes-\u{fffd}"
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn remote_folder_component_uses_the_download_name_policy() {
    let dir = std::env::temp_dir().join(format!("tauminus-pane-component-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let make = |name: &str| ChangeSpec::TransferMkdir {
        parent: dir.to_str().unwrap().into(),
        name: name.into(),
        local_source: false,
        source_sessions: vec![],
        interactive: false,
        mode: Some(0o700),
        modified: None,
    };
    assert!(local::apply_change(make("notes\u{202e}")).await.is_err());
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    let (_, _, stage) = local::apply_change(make("notes")).await.unwrap().unwrap();
    let (_stop, cancel) = tokio::sync::watch::channel(());
    stage.finish(cancel).await.unwrap();
    assert!(dir.join("notes").is_dir());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(dir.join("notes"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    // The stage pins its folder against deletion until it is dropped.
    drop(stage);
    std::fs::remove_dir_all(dir).unwrap();
}

async fn wait_for_transfer_status(files: &Files, id: u32, status: TransferStatus) {
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !files
            .transfers()
            .iter()
            .any(|row| row.id == u64::from(id) && row.status == status)
        {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("waiting for {status:?}: {:?}", files.transfers()));
}

#[test]
fn retiring_a_plan_discards_only_its_unsealed_private_directory() {
    use tauri::Manager as _;

    let (app, _scratch) = crate::ipc_tests::app("unconfirmed-directory");
    let root =
        std::env::temp_dir().join(format!("pane-unconfirmed-directory-{}", std::process::id()));
    let source = root.join("source");
    let dest = root.join("dest");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::create_dir_all(&dest).unwrap();
    tauri::async_runtime::block_on(async {
        let registry = app.state::<TransferGrants>();
        let plan = registry.selected_plan(&source, &dest);
        let held = registry.plan(plan).unwrap();
        let work = local::local_change(
            app.state(),
            app.state(),
            ChangeSpec::TransferMkdir {
                interactive: false,
                parent: dest.to_str().unwrap().into(),
                name: "folder".into(),
                local_source: true,
                source_sessions: vec![],
                mode: None,
                modified: None,
            },
            plan,
            Some(6),
        )
        .await
        .unwrap()
        .unwrap();
        let files = app.state::<Arc<Files>>();
        assert!(files.unsealed_directory(u64::from(work.id)));
        assert!(Path::new(&work.work_path).is_dir());
        registry.release_plan(Some(plan)).unwrap();
        assert!(registry.plan(plan).is_err());
        wait_for_transfer_status(&files, work.id, TransferStatus::Cancelled).await;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while Path::new(&work.work_path).exists() {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            held.directory_work(&files, u64::from(work.id), work.work_path.clone(), None)
                .is_err()
        );
        assert!(!dest.join("folder").exists());
    });
    std::fs::remove_dir_all(root).unwrap();
}

#[cfg(unix)]
fn readonly_copy_source(folder: &Path, stamp: std::time::SystemTime) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;

    std::fs::create_dir_all(folder).unwrap();
    let child = folder.join(r"work\notes");
    std::fs::write(&child, b"fixture bytes").unwrap();
    for (path, mode) in [(child.as_path(), 0o755), (folder, 0o555)] {
        let file = std::fs::File::open(path).unwrap();
        file.set_modified(stamp).unwrap();
        file.set_permissions(std::fs::Permissions::from_mode(mode))
            .unwrap();
    }
    child
}

#[cfg(unix)]
#[test]
fn a_nonempty_readonly_folder_finishes_after_its_child_retries() {
    use std::os::unix::fs::PermissionsExt as _;
    use tauri::Manager as _;

    let (app, _scratch) = crate::ipc_tests::app("folder-mode");
    let root = std::env::temp_dir().join(format!("pane-mode-{}", std::process::id()));
    let source = root.join("source").join("folder");
    let parent = root.join("target");
    let target = parent.join("folder");
    std::fs::create_dir_all(&parent).unwrap();
    let stamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_600_000_000);
    let child = readonly_copy_source(&source, stamp);
    let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;

    tauri::async_runtime::block_on(async {
        let files = app.state::<Arc<Files>>();
        let grants = app.state::<TransferGrants>();
        let plan = grants.selected_plan(&source, &parent);
        let folder = local::local_change(
            app.state(),
            app.state(),
            ChangeSpec::TransferMkdir {
                parent: parent.to_str().unwrap().into(),
                name: "folder".into(),
                local_source: true,
                source_sessions: vec![],
                interactive: false,
                mode: Some(mode(&source)),
                modified: Some(1_600_000_000),
            },
            plan,
            Some(81),
        )
        .await
        .unwrap()
        .unwrap();
        let work = Path::new(&folder.work_path);
        assert!(matches!(grants.plan(plan).unwrap().receipt(81, false),
            Some(grants::TransferReceipt::Directory { work }) if work.id == folder.id && work.work_path == folder.work_path));
        let folder = folder.id;
        assert!(!target.exists());
        assert_eq!(mode(work), 0o700);
        // A stage that refuses new files makes the child fail for real, then retry.
        let allow = |mode| {
            std::fs::set_permissions(work, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(0o500);
        let file = transfer_sftp_file(
            app.state(),
            app.state(),
            app.state(),
            app.state(),
            SftpCopySpec {
                from: None,
                to: None,
                path: child.to_str().unwrap().into(),
                into: work.to_str().unwrap().into(),
                name: child.file_name().unwrap().to_str().unwrap().into(),
                replace: None,
            },
            plan,
            None,
        )
        .await
        .unwrap();
        files.pause(u64::from(folder)).unwrap();
        local::local_change(
            app.state(),
            app.state(),
            ChangeSpec::SealDirectory {
                id: folder,
                // An already queued child remains a native dependency if its UI list is stale.
                children: vec![],
            },
            plan,
            Some(82),
        )
        .await
        .unwrap();
        assert!(matches!(
            grants.plan(plan).unwrap().receipt(82, false),
            Some(grants::TransferReceipt::Sealed)
        ));
        grants.release_plan(Some(plan)).unwrap();
        wait_for_transfer_status(&files, file, TransferStatus::Failed).await;
        files.resume(u64::from(folder)).unwrap();
        wait_for_transfer_status(&files, folder, TransferStatus::Queued).await;
        assert!(!target.exists());
        allow(0o700);
        files.retry(u64::from(file)).unwrap();
        wait_for_transfer_status(&files, file, TransferStatus::Completed).await;
        wait_for_transfer_status(&files, folder, TransferStatus::Completed).await;
    });
    let copied = target.join(r"work\notes");
    assert_eq!(std::fs::read(&copied).unwrap(), b"fixture bytes");
    for (path, expected_mode) in [(&target, 0o555), (&copied, 0o755)] {
        assert_eq!(mode(path), expected_mode);
        assert_eq!(std::fs::metadata(path).unwrap().modified().unwrap(), stamp);
    }
    for path in [&target, &source] {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    std::fs::remove_dir_all(root).unwrap();
}
