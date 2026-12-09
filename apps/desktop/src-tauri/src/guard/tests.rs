// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use tauminus_app::guard_broker::{Unavailable, wire::Key};
use tauminus_app::state::MemoryStateStore;

fn login() -> CheckedLogin {
    CheckedLogin {
        binding: "b1".into(),
        endpoint: "dev@web.example:22".into(),
        via: vec!["jump@bastion.example:22".into()],
    }
}

#[test]
fn launcher_and_native_admission_agree_for_every_cli() {
    use tauminus_agents::capability::{Support, guarded_launch};
    use tauminus_domain::agent_launch::AgentCli;

    for cli in AgentCli::ALL {
        assert_eq!(
            guarded_launch(cli, Some(tauminus_domain::OsFamily::Posix)) == Support::Available,
            hook_in_plan(cli),
            "{cli}"
        );
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tauminus-guard-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_windows_host_says_agents_are_unavailable_and_offers_no_action() {
    let view = helper_view(
        HelperStatus::Unavailable {
            why: Unavailable::WindowsHost,
            offer: None,
            remove: None,
        },
        Some(&login()),
    );
    let HelperStateView::Unavailable {
        code,
        reason,
        action,
        offer,
        remove,
    } = view
    else {
        panic!("not unavailable");
    };
    assert_eq!(code, "windows-host");
    assert!(reason.contains("unavailable") && reason.contains("no Windows build"));
    assert_eq!(action, None);
    assert_eq!(offer, None);
    assert_eq!(remove, None);
}

#[test]
fn a_failed_file_at_the_helper_path_carries_the_manual_step_and_no_action() {
    let path = "/home/a/.local/share/tauminus/guard/1.2.3/tauminus-guard";
    let HelperStateView::Unavailable {
        code,
        reason,
        action,
        offer,
        remove,
    } = helper_view(
        HelperStatus::Unavailable {
            why: Unavailable::CheckFailed,
            offer: None,
            remove: Some(path.into()),
        },
        Some(&login()),
    )
    else {
        panic!("not unavailable");
    };
    assert_eq!(code, "check-failed");
    assert!(reason.contains("Remove it by hand"), "{reason}");
    assert_eq!((action, offer), (None, None));
    assert_eq!(
        remove,
        Some(RemoveStepView {
            target: "dev@web.example:22".into(),
            via: vec!["jump@bastion.example:22".into()],
            path: path.into(),
            command: format!("rm '{path}'"),
        })
    );
    // With no login to name, no removal is shown.
    let HelperStateView::Unavailable { remove, .. } = helper_view(
        HelperStatus::Unavailable {
            why: Unavailable::CheckFailed,
            offer: None,
            remove: Some(path.into()),
        },
        None,
    ) else {
        panic!("not unavailable");
    };
    assert_eq!(remove, None);
}

#[test]
fn a_server_without_hardlink_names_the_extension_and_offers_nothing() {
    let HelperStateView::Unavailable {
        code,
        reason,
        action,
        offer,
        remove,
    } = helper_view(
        HelperStatus::Unavailable {
            why: Unavailable::PublishUnsupported {
                extension: tauminus_app::guard_broker::HARDLINK,
            },
            offer: None,
            remove: None,
        },
        Some(&login()),
    )
    else {
        panic!("not unavailable");
    };
    assert_eq!(code, "publish-unsupported");
    assert!(
        reason.contains("hardlink@openssh.com") && reason.contains("OpenSSH 5.7"),
        "{reason}"
    );
    assert_eq!((action, offer, remove), (None, None, None));
    let ended = install_view(&InstallOutcome::PublishUnsupported {
        extension: tauminus_app::guard_broker::HARDLINK,
    });
    assert_eq!(ended.kind, "publishUnsupported");
    assert!(!ended.installed);
    assert!(
        ended.message.contains("hardlink@openssh.com") && ended.message.contains("removed"),
        "{}",
        ended.message
    );
}

#[test]
fn a_missing_or_older_helper_names_its_action_and_carries_the_offer() {
    let offer = InstallOffer {
        host: HostId::parse("web").unwrap(),
        version: "1.2.3".into(),
        sha256: "ab".repeat(32),
        size: 2048,
        account: "1000".into(),
        path: "/home/a/.local/share/tauminus/guard/1.2.3/tauminus-guard".into(),
        steps: vec![
            HostAction::new(Transport::Sftp, "mkdir /home/a/.local, mode 0700")
                .when("only if it is missing"),
            HostAction::new(Transport::Exec, "/home/a/x version"),
        ],
        lookups: vec![HostAction::new(Transport::Exec, "uname -sm")],
        confirm_required: true,
        digest: "cd".repeat(32),
        update: true,
    };
    for (why, code, action) in [
        (
            Unavailable::NotInstalled,
            "not-installed",
            Some(GuardActionView::Install),
        ),
        (
            Unavailable::TooOld {
                have: "1.2.2".into(),
                need: "1.2.3".into(),
            },
            "too-old",
            Some(GuardActionView::Update),
        ),
        (Unavailable::CheckFailed, "check-failed", None),
        (Unavailable::NoExec, "no-exec", None),
        (Unavailable::Unchecked, "unchecked", None),
    ] {
        let HelperStateView::Unavailable {
            code: got,
            action: got_action,
            offer: got_offer,
            reason,
            remove,
        } = helper_view(
            HelperStatus::Unavailable {
                why,
                offer: Some(Box::new(offer.clone())),
                remove: None,
            },
            Some(&login()),
        )
        else {
            panic!();
        };
        assert_eq!((got.as_str(), got_action), (code, action));
        assert!(!reason.is_empty(), "a reason");
        assert_eq!(remove, None);
        let got_offer = got_offer.unwrap();
        assert_eq!(got_offer.size, 2048);
        assert_eq!(got_offer.digest, "cd".repeat(32));
        assert!(got_offer.confirm_required);
        assert!(got_offer.update);
        // The steps keep their order, transport and case.
        assert_eq!(
            got_offer.steps,
            [
                HostActionView {
                    transport: TransportView::Sftp,
                    action: "mkdir /home/a/.local, mode 0700".into(),
                    when: Some("only if it is missing".into()),
                },
                HostActionView {
                    transport: TransportView::Exec,
                    action: "/home/a/x version".into(),
                    when: None,
                },
            ]
        );
        assert_eq!(got_offer.lookups.len(), 1);
    }
}

#[test]
fn the_broker_states_map_one_to_one() {
    assert_eq!(broker_view(None), BrokerStateView::None);
    assert_eq!(
        broker_view(Some(BrokerState::Starting)),
        BrokerStateView::Starting
    );
    assert_eq!(
        broker_view(Some(BrokerState::Waiting("link lost"))),
        BrokerStateView::Waiting {
            reason: "link lost".into()
        }
    );
    assert_eq!(
        broker_view(Some(BrokerState::NeedsAttention("folder-unsafe"))),
        BrokerStateView::NeedsAttention {
            reason: "folder-unsafe".into()
        }
    );
    let BrokerStateView::Blocked { reason } =
        broker_view(Some(BrokerState::Blocked(Unavailable::WindowsHost)))
    else {
        panic!();
    };
    assert!(reason.contains("Windows"));
}

#[test]
fn an_install_result_has_a_fixed_kind_and_a_message() {
    assert_eq!(install_view(&InstallOutcome::Corrupted).kind, "corrupted");
    assert!(
        install_view(&InstallOutcome::Corrupted)
            .message
            .contains("corrupted")
    );
    assert_eq!(install_view(&InstallOutcome::NoExec).kind, "noExec");
    let done = install_view(&InstallOutcome::Installed {
        path: "/x".into(),
        version: "1.2.3".into(),
        recorded: true,
    });
    assert!(done.installed);
    assert_eq!(done.kind, "installed");
}

#[test]
fn ids_and_revisions_from_the_view_are_digits_below_2_pow_53() {
    assert_eq!(whole("0").unwrap(), 0);
    assert_eq!(whole("7").unwrap(), 7);
    assert_eq!(whole("9007199254740991").unwrap(), 9_007_199_254_740_991);
    for bad in [
        "",
        "-1",
        "+1",
        "1.5",
        " 1",
        "1 ",
        "1e3",
        "0x10",
        "9007199254740992",
        "99999999999999999999",
        "٣",
    ] {
        assert!(whole(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_reply_error_maps_to_a_code_and_a_sentence_the_dialog_can_show() {
    for (error, code) in [
        (ReplyError::Unknown, ErrorCode::NotFound),
        (ReplyError::Revision, ErrorCode::NotAllowed),
        (ReplyError::NotLive, ErrorCode::Unavailable),
        (ReplyError::Busy, ErrorCode::Busy),
        (ReplyError::Ended(Why::NoAnswer), ErrorCode::NotFound),
        (ReplyError::Unconfirmed, ErrorCode::Busy),
    ] {
        let mapped = reply_error(error);
        assert_eq!(
            serde_json::to_value(&mapped).unwrap()["code"],
            serde_json::to_value(code).unwrap()
        );
    }
    assert!(
        reply_error(ReplyError::Revision)
            .message
            .contains("policy changed")
    );
    // Busy says nothing was sent; an answer sent and not confirmed says so.
    assert!(
        reply_error(ReplyError::Busy)
            .message
            .contains("Nothing was sent")
    );
    assert!(
        reply_error(ReplyError::Unconfirmed)
            .message
            .contains("was sent")
    );
    // An answer the helper did not act on names why the call ended.
    assert!(
        reply_error(ReplyError::Ended(Why::ClientGone))
            .message
            .contains(Why::ClientGone.text())
    );
}

#[test]
fn an_approval_and_its_end_reach_the_view_with_their_ids() {
    let key = |text: &str| Key::new(text).unwrap();
    let host = HostId::parse("web").unwrap();
    let approval = Approval {
        id: ApprovalId { run: 9, id: 3 },
        revision: 5,
        agent: key("0123456789abcdef0123456789abcdef"),
        session: None,
        cwd: "/srv".into(),
        command: "rm -rf build".into(),
        findings: vec![("recursive-delete".into(), "rm -rf build".into())],
        confirm_required: true,
    };
    let GuardApprovalEventView::Request { approval: shown } = event_view(ApprovalEvent::Request {
        host: host.clone(),
        approval,
    }) else {
        panic!();
    };
    assert_eq!(
        (
            shown.run.as_str(),
            shown.id.as_str(),
            shown.revision.as_str()
        ),
        ("9", "3", "5")
    );
    assert_eq!(shown.host_id, "web");
    assert!(shown.confirm_required);
    assert_eq!(shown.findings[0].rule, "recursive-delete");
    let GuardApprovalEventView::Withdrawn {
        reason, run, id, ..
    } = event_view(ApprovalEvent::Withdrawn {
        host,
        id: ApprovalId { run: 9, id: 3 },
        why: Why::PolicyChanged,
    })
    else {
        panic!();
    };
    assert_eq!((run.as_str(), id.as_str()), ("9", "3"));
    assert_eq!(reason, "policy changed, ask again");
}

#[tokio::test]
async fn the_bundled_helpers_are_read_once_per_target_and_capped_at_3_mib() {
    // No folder: no helper, and the guard says so.
    assert!(
        BundledHelpers::new(None)
            .helper(Target::LinuxX86_64)
            .await
            .is_none()
    );
    let dir = temp_dir("bundle");
    let helpers = BundledHelpers::new(Some(dir.clone()));
    assert!(helpers.helper(Target::LinuxX86_64).await.is_none());
    std::fs::write(dir.join("tauminus-guard-x86_64-unknown-linux-musl"), b"abc").unwrap();
    // "No such file" is a fact about the build and was kept: a file that
    // appears later is not read.
    assert!(helpers.helper(Target::LinuxX86_64).await.is_none());
    let fresh = BundledHelpers::new(Some(dir.clone()));
    let bundled = fresh.helper(Target::LinuxX86_64).await.unwrap();
    assert_eq!(bundled.version(), HELPER_VERSION);
    assert_eq!(
        bundled.sha256(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    // Another target has no file.
    assert!(fresh.helper(Target::MacAarch64).await.is_none());
    // Over 3 MiB, and empty: none.
    std::fs::write(
        dir.join("tauminus-guard-aarch64-unknown-linux-musl"),
        vec![0_u8; MAX_HELPER_BYTES + 1],
    )
    .unwrap();
    std::fs::write(dir.join("tauminus-guard-aarch64-apple-darwin"), b"").unwrap();
    assert!(fresh.helper(Target::LinuxAarch64).await.is_none());
    assert!(fresh.helper(Target::MacAarch64).await.is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_read_that_failed_is_not_remembered() {
    let dir = temp_dir("failed-read");
    let file = dir.join("tauminus-guard-x86_64-unknown-linux-musl");
    // A folder where the file belongs: it opens and cannot be read.
    std::fs::create_dir(&file).unwrap();
    let helpers = BundledHelpers::new(Some(dir.clone()));
    assert!(helpers.helper(Target::LinuxX86_64).await.is_none());
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, b"abc").unwrap();
    // The failure was not kept: the next ask reads the file.
    assert!(helpers.helper(Target::LinuxX86_64).await.is_some());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_view_that_reloads_replaces_its_oldest_subscription_instead_of_being_refused() {
    let mut streams = Vec::new();
    for _ in 0..(MAX_STREAMS * 3) {
        make_room(&mut streams);
        streams.push(tauri::async_runtime::spawn(std::future::pending::<()>()));
        assert!(streams.len() <= MAX_STREAMS);
    }
    assert_eq!(streams.len(), MAX_STREAMS);
    for task in streams {
        task.abort();
    }
}

mod book {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use tauminus_app::ports::{BoxFuture, HostStore, StoreError, StoreVersion};
    use tauminus_domain::{Host, HostName, Inventory, Label, Tag};

    use super::*;

    #[derive(Default)]
    struct MemoryStore {
        saved: Mutex<Inventory>,
        next: AtomicUsize,
    }

    impl HostStore for MemoryStore {
        fn load(&self) -> BoxFuture<'_, Result<(Inventory, StoreVersion), StoreError>> {
            let inventory = self.saved.lock().unwrap().clone();
            Box::pin(async move { Ok((inventory, StoreVersion(None))) })
        }

        fn save<'a>(
            &'a self,
            inventory: &'a Inventory,
            _read: StoreVersion,
        ) -> BoxFuture<'a, Result<StoreVersion, StoreError>> {
            *self.saved.lock().unwrap() = inventory.clone();
            Box::pin(async { Ok(StoreVersion(None)) })
        }

        fn new_id(&self) -> String {
            format!("id{}", self.next.fetch_add(1, Ordering::Relaxed))
        }
    }

    async fn book_with(label: &str, tags: &[&str]) -> (Arc<HostBook>, HostId) {
        let book = Arc::new(
            HostBook::open(Arc::new(MemoryStore::default()))
                .await
                .unwrap(),
        );
        let mut host = Host::new(
            book.new_host_id().unwrap(),
            Label::parse(label).unwrap(),
            HostName::parse("db.example.com").unwrap(),
        );
        host.set_tags(tags.iter().map(|t| Tag::parse(t).unwrap()).collect())
            .unwrap();
        let id = host.id.clone();
        book.edit(|inventory| inventory.put_host(host))
            .await
            .unwrap();
        (book, id)
    }

    #[tokio::test]
    async fn a_prod_host_asks_for_its_name_on_an_allow_and_another_host_does_not() {
        let (book, prod) = book_with("prod-db", &["prod"]).await;
        let snapshot = BookPolicy(Arc::clone(&book)).snapshot(&prod).await.unwrap();
        assert_eq!(snapshot.confirm_name.as_deref(), Some("prod-db"));
        let (book, plain) = book_with("scratch", &[]).await;
        let snapshot = BookPolicy(book).snapshot(&plain).await.unwrap();
        assert_eq!(snapshot.confirm_name, None);
        // A host that is not saved is gone, not unavailable.
        let (book, _) = book_with("x", &[]).await;
        let nobody = HostId::parse("nobody").unwrap();
        assert_eq!(
            BookPolicy(book).snapshot(&nobody).await.err(),
            Some(PolicyError::NoSuchHost)
        );
    }

    /// The fence of a reply reads the policy and the name of a `prod` host.
    /// A rename saved while that read waits lands on one side of it: the
    /// read never pairs the old revision with the new name.
    #[tokio::test]
    async fn the_policy_and_the_name_of_a_prod_host_come_from_one_saved_list() {
        let (book, prod) = book_with("prod-db", &["prod"]).await;
        let before = BookPolicy(Arc::clone(&book)).snapshot(&prod).await.unwrap();
        // The list is held: the read queues for it first, the rename second.
        let reading = book.reading().await;
        let read = tokio::spawn({
            let (book, prod) = (Arc::clone(&book), prod.clone());
            async move { BookPolicy(book).snapshot(&prod).await }
        });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        let rename = tokio::spawn({
            let (book, prod) = (Arc::clone(&book), prod.clone());
            async move {
                book.edit(|inventory| {
                    let mut host = inventory.host(&prod).unwrap().clone();
                    host.label = Label::parse("prod-db2").unwrap();
                    inventory.put_host(host)
                })
                .await
            }
        });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        drop(reading);
        let read = read.await.unwrap().unwrap();
        rename.await.unwrap().unwrap();
        let after = BookPolicy(book).snapshot(&prod).await.unwrap();
        assert!(
            after.revision > before.revision,
            "a rename of a prod host is a new revision"
        );
        assert_eq!(after.confirm_name.as_deref(), Some("prod-db2"));
        let pair = (read.revision, read.confirm_name);
        assert!(
            pair == (before.revision, before.confirm_name.clone())
                || pair == (after.revision, after.confirm_name.clone()),
            "{pair:?} is neither {before:?} nor {after:?}"
        );
    }
}

#[test]
fn a_missing_typed_name_maps_to_a_confirmation_the_view_can_ask_for() {
    let error = reply_error(ReplyError::Confirm);
    assert_eq!(
        serde_json::to_value(&error).unwrap()["code"],
        serde_json::to_value(ErrorCode::NeedsConfirmation).unwrap()
    );
}

#[tokio::test]
async fn the_device_id_is_made_once_and_kept() {
    let state: Arc<dyn StateStore> = Arc::new(MemoryStateStore::default());
    let first = device_id(&state).await.unwrap();
    assert_eq!(first.len(), 32);
    assert!(first.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(device_id(&state).await.unwrap(), first);
    let other: Arc<dyn StateStore> = Arc::new(MemoryStateStore::default());
    assert_ne!(device_id(&other).await.unwrap(), first);
}

#[test]
fn the_run_seed_and_the_jitter_stay_in_range() {
    assert!(run_seed() < (1 << 51));
    let unit = jitter();
    assert!((0.0..1.0).contains(&unit));
}

#[test]
fn a_build_without_the_guard_answers_every_command_with_a_store_failure() {
    let error = GuardState(None).ready().err().expect("no guard");
    assert_eq!(
        serde_json::to_value(&error).unwrap()["code"],
        serde_json::to_value(ErrorCode::StoreFailed).unwrap()
    );
}

/// The conf bundles the folder the loader reads, so a packaged app has the
/// helpers the installer offers.
#[test]
fn the_tauri_conf_bundles_the_folder_the_loader_reads() {
    const CONF: &str = include_str!("../../tauri.conf.json");
    let conf: serde_json::Value = serde_json::from_str(CONF).unwrap();
    let resources = conf["bundle"]["resources"]
        .as_object()
        .expect("bundle.resources is a map of source to destination");
    // The files of the folder, into a folder of the same name under the
    // resource directory, which is where `resource_dir().join(BUNDLE_DIR)` looks.
    assert_eq!(
        resources.get(&format!("{BUNDLE_DIR}/*")),
        Some(&serde_json::Value::String(format!("{BUNDLE_DIR}/")))
    );
    // The source folder exists in the repository, so a build with no helpers
    // still has something to bundle.
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(BUNDLE_DIR);
    assert!(folder.join("README.txt").is_file());
    // The loader's file names are those the helper build writes.
    assert_eq!(
        bundled_name(Target::LinuxAarch64),
        "tauminus-guard-aarch64-unknown-linux-musl"
    );
}

/// The release workflow builds the helpers for the four targets and puts them
/// in the folder the conf bundles, before the bundle is made.
#[test]
fn the_release_workflow_puts_the_helpers_in_the_bundled_folder() {
    const FLOW: &str = include_str!("../../../../../.github/workflows/release.yml");
    assert!(FLOW.contains("cargo xtask guard-helper"));
    for target in [
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
        "x86_64-apple-darwin",
        "aarch64-apple-darwin",
    ] {
        assert!(FLOW.contains(target), "{target}");
    }
    assert!(FLOW.contains(&format!("path: apps/desktop/src-tauri/{BUNDLE_DIR}")));
    assert!(FLOW.contains("needs: guard-helper"));
    assert!(FLOW.contains("pattern: guard-helper-*"));
}

/// The macOS helpers are signed once, in the job that builds them and before
/// it uploads them, so every bundle job ships the same bytes: a bundle job
/// signs nothing and checks the helpers it bundles against the checksums the
/// guard-helper job wrote.
#[test]
fn the_helpers_are_signed_before_upload_and_every_bundle_checks_their_bytes() {
    const FLOW: &str = include_str!("../../../../../.github/workflows/release.yml");
    // A job runs from its key, two spaces in, to the next key at that depth.
    let job = |name: &str| {
        let start = FLOW
            .find(&format!("\n  {name}:\n"))
            .unwrap_or_else(|| panic!("no job {name}"))
            + 1;
        let rest = &FLOW[start..];
        let end = rest
            .match_indices("\n  ")
            .map(|(at, _)| at)
            .find(|&at| rest[at + 3..].starts_with(|c: char| c.is_ascii_lowercase()))
            .unwrap_or(rest.len());
        &rest[..end]
    };
    let helper = job("guard-helper");
    let build = job("build");
    let at = |text: &str, what: &str| {
        text.find(what)
            .unwrap_or_else(|| panic!("{what:?} is missing"))
    };
    // Signed, checked and size-capped, then hashed, then uploaded.
    let sign = at(helper, "codesign --force --options runtime");
    assert!(helper.contains("trap cleanup EXIT"), "the keychain cleanup");
    assert!(helper.contains("3145728"), "the 3 MiB cap");
    assert!(helper.contains("target/guard-helper-dist/tauminus-guard-$target"));
    let sums = at(helper, "name: Write the helper checksums");
    let upload = at(helper, "name: guard-helper-${{ matrix.name }}");
    assert!(
        sign < sums && sums < upload,
        "signed after it was hashed or uploaded"
    );
    // The checksums travel apart from the bundled folder.
    assert!(helper.contains("name: guard-sums-${{ matrix.name }}"));
    // A bundle job never changes a helper, and checks each before tauri runs.
    assert!(!build.contains("codesign"), "a bundle job signs a helper");
    assert!(!build.contains("keychain"), "a bundle job opens a keychain");
    let check = at(
        build,
        "name: Check the guard helpers against their checksums",
    );
    let tauri = at(build, "tauri-apps/tauri-action");
    assert!(at(build, "pattern: guard-sums-*") < check && check < tauri);
    let executable = at(build, r#"chmod 755 "$helper""#);
    assert!(check < executable && executable < tauri);
}
