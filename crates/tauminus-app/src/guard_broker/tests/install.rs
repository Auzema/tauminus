// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The install and the status of a host's helper, against an in-memory host.

use std::sync::Arc;

use sha2::{Digest, Sha256};
use tauminus_domain::OsFamily;
use tokio::sync::Notify;

use super::fake_host::{
    FakeFs, Fault, HOME, Node, Rig, UID, VERSION, dir, helper_dir, helper_path, host, rig, server,
};
use super::fakes::{Channels, Policy};
use crate::guard_broker::install::{
    FailedAt, HelperStatus, InstallOffer, InstallOutcome, InstallRequest, Origin, Rejected,
    classify_versions, exec_verdict, parse_version,
};
use crate::guard_broker::launch::{LaunchGuard, LinkIncarnations};
use crate::guard_broker::ports::{BundleError, Bundled, MAX_HELPER_BYTES, RunOutcome, Target, hex};
use crate::guard_broker::{ExpectedHelper, Unavailable};
use crate::guard_broker::{GuardBroker, GuardDeps, OpenError};
use std::sync::atomic::Ordering;

use crate::ports::{ExecError, FsError};

async fn offer(rig: &Rig) -> InstallOffer {
    match rig.installer.status(&host()).await {
        HelperStatus::Unavailable {
            offer: Some(offer), ..
        } => *offer,
        other => panic!("no offer: {other:?}"),
    }
}

fn request(offer: &InstallOffer) -> InstallRequest {
    InstallRequest {
        host: offer.host.clone(),
        digest: offer.digest.clone(),
        confirm_name: None,
    }
}

async fn install(rig: &Rig) -> InstallOutcome {
    let offer = offer(rig).await;
    rig.installer.install(request(&offer), Origin::User).await
}

fn trusted_dirs(rig: &Rig) {
    for path in [
        dir(".local"),
        dir(".local/share"),
        dir(".local/share/tauminus"),
        dir(".local/share/tauminus/guard"),
    ] {
        rig.fs.set(
            &path,
            Node::Dir {
                mode: 0o700,
                uid: UID,
            },
        );
    }
}

#[tokio::test]
async fn the_helper_is_installed_after_the_consent_record_and_checked() {
    let rig = rig();
    let outcome = install(&rig).await;
    assert_eq!(
        outcome,
        InstallOutcome::Installed {
            path: helper_path(),
            version: VERSION.to_owned(),
            recorded: true,
        }
    );
    // The file is the bundled one, mode 0700, in the version folder, and no
    // partial file is left.
    let Some(Node::File { bytes, mode, uid }) = rig.fs.node(&helper_path()) else {
        panic!("no helper");
    };
    assert_eq!(bytes, rig.bytes);
    assert_eq!((mode, uid), (0o700, UID));
    assert!(rig.fs.partials().is_empty(), "expected nothing");
    // The folders were made outermost first, then the file, then published.
    let writes = rig.fs.writes();
    assert_eq!(writes.len(), 5 + 3, "{writes:?}");
    assert!(writes[0].starts_with("mkdir ") && writes[0].contains("/.local"));
    assert!(writes[4].ends_with(VERSION));
    assert!(writes[5].starts_with("write "));
    // Linked to the path, then the staged name removed.
    let partial = writes[5].split(' ').nth(1).unwrap();
    assert_eq!(writes[6], format!("link {partial} {}", helper_path()));
    assert_eq!(writes[7], format!("unlink {partial}"));
    // The record came first, names what was installed, and was closed.
    let log = rig.log.lock().unwrap().clone();
    assert_eq!(log[0], "record:begin");
    let begun = rig.records.begun.lock().unwrap().clone();
    assert_eq!(begun.len(), 1);
    let record = &begun[0];
    assert_eq!(record.host, host());
    assert_eq!(record.version, VERSION);
    assert_eq!(record.sha256, hex(&Sha256::digest(&rig.bytes)));
    assert_eq!(record.account, UID.to_string());
    assert_eq!(record.path, helper_path());
    assert!(
        record
            .steps
            .iter()
            .any(|step| step.starts_with("SFTP: write ")
                && step.contains(&format!(" {} bytes ", rig.bytes.len())))
    );
    assert!(
        record
            .steps
            .iter()
            .any(|step| step.starts_with("SFTP: read ")
                && step.ends_with(&format!("sha256:{}", record.sha256)))
    );
    assert_eq!(
        record.steps_digest,
        hex(&Sha256::digest(record.steps.join("\n").as_bytes()))
    );
    assert_eq!(
        rig.records.finished.lock().unwrap().clone(),
        vec![(record.id.clone(), RunOutcome::Succeeded)]
    );
    // The verdict kept for the host is dropped, so the status is read again.
    assert_eq!(*rig.locator.forgot.lock().unwrap(), 1);
    // The helper was run twice with `version`: the partial and the final file.
    let ran = rig.commands.ran.lock().unwrap().clone();
    let versions: Vec<_> = ran.iter().filter(|argv| argv[1] == "version").collect();
    assert_eq!(versions.len(), 2);
    assert!(versions[0][0].contains(".partial-"));
    assert_eq!(versions[1][0], helper_path());
}

type Change = fn(&Rig);

#[tokio::test]
async fn no_helper_file_is_written_without_a_consent_record() {
    // The record cannot be stored: nothing reaches the host.
    let rig = rig();
    let offer = offer(&rig).await;
    *rig.records.fail.lock().unwrap() = true;
    assert_eq!(
        rig.installer.install(request(&offer), Origin::User).await,
        InstallOutcome::Failed(FailedAt::Record)
    );
    assert!(rig.fs.writes().is_empty(), "expected nothing");
    assert!(
        rig.records.begun.lock().unwrap().is_empty(),
        "expected nothing"
    );

    // Not asked for by a click: no record, no write, nothing run but reads.
    let rig = self::rig();
    let offer = self::offer(&rig).await;
    assert_eq!(
        rig.installer
            .install(request(&offer), Origin::Background)
            .await,
        InstallOutcome::Rejected(Rejected::NotAsked)
    );
    assert!(rig.fs.writes().is_empty(), "expected nothing");
    assert!(
        rig.records.begun.lock().unwrap().is_empty(),
        "expected nothing"
    );

    // What the user confirmed is not what would be installed: the digest
    // differs, or the host, the helper or the policy changed after the offer.
    let changes: [(&str, Change); 4] = [
        ("digest", |_| {}),
        ("policy", |rig| rig.guard.0.lock().unwrap().revision += 1),
        ("bytes", |rig| {
            rig.source.0.lock().unwrap().insert(
                Target::LinuxX86_64.triple().to_owned(),
                Bundled::new(VERSION, vec![9, 9, 9]).unwrap(),
            );
        }),
        ("account", |rig| {
            rig.fs.set(
                HOME,
                Node::Dir {
                    mode: 0o755,
                    uid: UID,
                },
            );
            *rig.commands.uid.lock().unwrap() = 1001;
        }),
    ];
    for (name, change) in changes {
        let rig = self::rig();
        let mut asked = request(&self::offer(&rig).await);
        if name == "digest" {
            asked.digest = "0".repeat(64);
        }
        change(&rig);
        assert_eq!(
            rig.installer.install(asked, Origin::User).await,
            InstallOutcome::Rejected(Rejected::Differs),
            "{name}"
        );
        assert!(rig.fs.writes().is_empty(), "{name}: expected nothing");
        assert!(
            rig.records.begun.lock().unwrap().is_empty(),
            "{name}: expected nothing"
        );
    }
}

#[tokio::test]
async fn a_guarded_host_asks_for_its_typed_name_before_anything_is_written() {
    let rig = rig();
    rig.guard.0.lock().unwrap().confirm_name = Some("prod-name-7".to_owned());
    let shown = offer(&rig).await;
    // The offer says a name is wanted and does not carry it.
    assert!(shown.confirm_required);
    assert!(
        !format!("{shown:?}").contains("prod-name-7"),
        "the offer holds the name"
    );
    let mut asked = request(&shown);
    for typed in [None, Some("db".to_owned()), Some("PROD-NAME-7".to_owned())] {
        asked.confirm_name = typed;
        assert_eq!(
            rig.installer.install(asked.clone(), Origin::User).await,
            InstallOutcome::Rejected(Rejected::Name)
        );
    }
    assert!(
        rig.fs.writes().is_empty() && rig.records.begun.lock().unwrap().is_empty(),
        "expected nothing"
    );
    asked.confirm_name = Some("prod-name-7".to_owned());
    assert!(rig.installer.install(asked, Origin::User).await.installed());
}

#[tokio::test]
async fn an_upload_whose_checksum_differs_is_removed_and_reported() {
    for fault in ["corrupt", "longer"] {
        let rig = rig();
        match fault {
            "corrupt" => {
                rig.fs.state().faults.insert(Fault::CorruptRead);
            }
            _ => rig.fs.state().extra_read = 5,
        }
        assert_eq!(install(&rig).await, InstallOutcome::Corrupted, "{fault}");
        // Removed: no partial, no helper, and nothing was run or published.
        assert!(rig.fs.partials().is_empty(), "expected nothing");
        assert!(rig.fs.node(&helper_path()).is_none());
        let writes = rig.fs.writes();
        assert!(writes.iter().any(|w| w.starts_with("write ")));
        assert!(writes.iter().any(|w| w.starts_with("discard ")));
        assert!(!writes.iter().any(|w| w.starts_with("link ")));
        assert!(
            rig.commands
                .ran
                .lock()
                .unwrap()
                .iter()
                .all(|argv| argv[1] != "version"),
            "a file that failed its checksum was run"
        );
        // Reported, and the record is closed as failed.
        assert!(InstallOutcome::Corrupted.message().contains("corrupted"));
        assert_eq!(
            rig.records.finished.lock().unwrap()[0].1,
            RunOutcome::Failed
        );
    }
}

#[tokio::test]
async fn upgrading_the_protocol_one_helper_keeps_old_hooks_and_installs_the_required_release() {
    check_side_by_side_upgrade("0.0.0", "tauminus-guard").await;
}

#[tokio::test]
async fn the_supervised_helper_is_upgraded_for_guarded_codex_without_replacing_its_binary() {
    check_side_by_side_upgrade("0.0.2", "tauminus-guard").await;
}

#[tokio::test]
async fn updating_for_supervised_codex_0_175_keeps_the_previous_helper() {
    check_side_by_side_upgrade("0.0.3", "tauminus-guard").await;
    check_side_by_side_upgrade("0.0.4", "tauminus").await;
}

async fn check_side_by_side_upgrade(previous: &str, previous_binary: &str) {
    use tauminus_domain::agent_journal::{HELPER_FILE, HELPER_FOLDER, HELPER_VERSION};
    let rig = super::fake_host::rig_for_version(HELPER_VERSION);
    trusted_dirs(&rig);
    let old_dir = dir(&format!("{HELPER_FOLDER}/{previous}"));
    let old_file = format!("{old_dir}/{previous_binary}");
    rig.fs.set(
        &old_dir,
        Node::Dir {
            mode: 0o700,
            uid: UID,
        },
    );
    rig.fs.set(
        &old_file,
        Node::File {
            bytes: b"old helper".to_vec(),
            mode: 0o700,
            uid: UID,
        },
    );
    // Everything a background caller does: status, again and again, and the
    // helper the broker would expect.
    for _ in 0..3 {
        let status = rig.installer.status(&host()).await;
        let HelperStatus::Unavailable { why, offer, .. } = status else {
            panic!("installed");
        };
        assert_eq!(
            why,
            Unavailable::TooOld {
                have: previous.into(),
                need: HELPER_VERSION.into()
            }
        );
        assert!(offer.unwrap().update);
        // The launch gate reads the same diagnosis: the broker is refused for
        // the same reason, before any channel opens.
        assert_eq!(
            rig.installer.expected(&host()).await.unwrap_err(),
            Unavailable::TooOld {
                have: previous.into(),
                need: HELPER_VERSION.into()
            }
        );
    }
    assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
    assert!(
        rig.records.begun.lock().unwrap().is_empty(),
        "expected nothing"
    );
    // A background install request is refused.
    let asked = request(&offer(&rig).await);
    assert_eq!(
        rig.installer
            .install(asked.clone(), Origin::Background)
            .await,
        InstallOutcome::Rejected(Rejected::NotAsked)
    );
    assert!(rig.fs.writes().is_empty(), "expected nothing");
    // The user's install puts the new version beside it and leaves it alone.
    assert!(rig.installer.install(asked, Origin::User).await.installed());
    let Some(Node::File { bytes, .. }) = rig.fs.node(&old_file) else {
        panic!("the older helper is gone");
    };
    assert_eq!(bytes, b"old helper");
    let new_path = dir(&format!("{HELPER_FOLDER}/{HELPER_VERSION}/{HELPER_FILE}"));
    assert!(matches!(rig.fs.node(&new_path), Some(Node::File { bytes, .. }) if bytes == rig.bytes));
    let verified = rig.installer.expected(&host()).await.unwrap();
    assert_eq!(verified.version, HELPER_VERSION);
    assert_eq!(verified.sha256, hex(&Sha256::digest(&rig.bytes)));
    assert_eq!(
        verified.protocol,
        tauminus_domain::agent_journal::HELPER_PROTOCOL
    );
    assert!(
        !rig.fs.writes().iter().any(|w| w.contains(&old_dir)),
        "a write touched the older version's folder"
    );
}

#[tokio::test]
async fn a_target_that_is_a_link_or_another_accounts_is_never_replaced() {
    for node in [
        Node::Link,
        Node::File {
            bytes: b"theirs".to_vec(),
            mode: 0o700,
            uid: 0,
        },
        Node::File {
            bytes: b"open".to_vec(),
            mode: 0o777,
            uid: UID,
        },
        Node::Dir {
            mode: 0o700,
            uid: UID,
        },
    ] {
        let rig = rig();
        trusted_dirs(&rig);
        rig.fs.set(
            &helper_dir(),
            Node::Dir {
                mode: 0o700,
                uid: UID,
            },
        );
        rig.fs.set(&helper_path(), node);
        // Status names the manual step and offers no install.
        let HelperStatus::Unavailable {
            why,
            offer: shown,
            remove,
        } = rig.installer.status(&host()).await
        else {
            panic!("installed");
        };
        assert_eq!(why, Unavailable::CheckFailed);
        assert!(shown.is_none() && remove == Some(helper_path()));
        // An install asked with a clean host's digest is refused before any
        // write.
        let asked = request(&offer(&self::rig()).await);
        let outcome = rig.installer.install(asked, Origin::User).await;
        assert_eq!(outcome, InstallOutcome::Rejected(Rejected::TargetChanged));
        assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
    }
}

#[tokio::test]
async fn a_folder_that_is_a_link_or_open_to_others_refuses_the_install() {
    for (path, node) in [
        (
            HOME.to_owned(),
            Node::Dir {
                mode: 0o775,
                uid: UID,
            },
        ),
        (
            HOME.to_owned(),
            Node::Dir {
                mode: 0o755,
                uid: 0,
            },
        ),
        (dir(".local"), Node::Link),
        (
            dir(".local"),
            Node::Dir {
                mode: 0o757,
                uid: UID,
            },
        ),
        (
            dir(".local"),
            Node::Dir {
                mode: 0o755,
                uid: 0,
            },
        ),
    ] {
        let rig = rig();
        rig.fs.set(&path, node);
        if path != HOME {
            rig.fs.set(
                HOME,
                Node::Dir {
                    mode: 0o755,
                    uid: UID,
                },
            );
        }
        let HelperStatus::Unavailable { why, .. } = rig.installer.status(&host()).await else {
            panic!("installed");
        };
        assert_eq!(why, Unavailable::UnsafeFolder, "{path}");
        // An install asked for by hand is refused at the same folder.
        // The digest of the same offer on a clean host: the facts are the same.
        let clean = self::rig();
        let asked = InstallRequest {
            host: host(),
            digest: offer(&clean).await.digest,
            confirm_name: None,
        };
        let outcome = rig.installer.install(asked, Origin::User).await;
        assert_eq!(outcome, InstallOutcome::Unsafe, "{path}");
        assert!(rig.fs.writes().is_empty(), "{path}: {:?}", rig.fs.writes());
    }
}

#[tokio::test]
async fn a_home_that_does_not_allow_running_programs_is_unsupported_with_nothing_left() {
    let rig = rig();
    *rig.commands.refuse.lock().unwrap() = Some((126, "sh: Permission denied".to_owned()));
    let outcome = install(&rig).await;
    assert_eq!(outcome, InstallOutcome::NoExec);
    assert!(outcome.message().contains("noexec"));
    assert!(rig.fs.partials().is_empty(), "expected nothing");
    assert!(rig.fs.node(&helper_path()).is_none());
    assert!(!rig.fs.writes().iter().any(|w| w.starts_with("link ")));
}

#[tokio::test]
async fn a_helper_that_reports_another_version_is_a_failed_check_and_is_not_published() {
    let rig = rig();
    *rig.commands.says.lock().unwrap() = Some("tauminus-guard 9.9.9 protocol 1\n".to_owned());
    assert_eq!(install(&rig).await, InstallOutcome::CheckFailed);
    assert!(rig.fs.partials().is_empty(), "expected nothing");
    assert!(rig.fs.node(&helper_path()).is_none());
}

#[tokio::test]
async fn a_publish_that_fails_leaves_no_partial_and_the_old_file() {
    let rig = rig();
    rig.fs.state().faults.insert(Fault::Publish);
    assert_eq!(
        install(&rig).await,
        InstallOutcome::Failed(FailedAt::Publish)
    );
    assert!(rig.fs.partials().is_empty(), "expected nothing");
    assert!(rig.fs.node(&helper_path()).is_none());
}

#[tokio::test]
async fn on_a_windows_host_the_launcher_says_agents_are_unavailable_and_why() {
    let rig = rig();
    *rig.hosts.family.lock().unwrap() = OsFamily::Windows;
    let HelperStatus::Unavailable { why, offer, .. } = rig.installer.status(&host()).await else {
        panic!("installed");
    };
    assert_eq!(why, Unavailable::WindowsHost);
    assert!(offer.is_none(), "no install is offered on Windows");
    let message = why.message();
    assert!(message.contains("unavailable"), "{message}");
    assert!(message.contains("guarded Windows host"), "{message}");
    assert!(message.contains("no Windows build"), "{message}");
    assert_eq!(why.action(), None);
    // The broker is refused the same way, and an install writes nothing.
    assert_eq!(
        rig.installer.expected(&host()).await.unwrap_err(),
        Unavailable::WindowsHost
    );
    let asked = InstallRequest {
        host: host(),
        digest: "0".repeat(64),
        confirm_name: None,
    };
    assert_eq!(
        rig.installer.install(asked, Origin::User).await,
        InstallOutcome::Rejected(Rejected::Unavailable(Unavailable::WindowsHost))
    );
    assert!(rig.fs.writes().is_empty(), "expected nothing");
}

#[tokio::test]
async fn systems_and_paths_the_helper_cannot_serve_say_why() {
    let rig = rig();
    *rig.commands.uname.lock().unwrap() = "FreeBSD amd64\n".to_owned();
    assert!(matches!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable {
            why: Unavailable::UnsupportedTarget,
            offer: None,
            remove: None,
        }
    ));
    // Linux on another architecture: supported system, no bundled helper.
    *rig.commands.uname.lock().unwrap() = "Linux aarch64\n".to_owned();
    assert!(matches!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable {
            why: Unavailable::NoBundledHelper,
            offer: None,
            remove: None,
        }
    ));
    // A bundled helper of another version is not this app's.
    *rig.commands.uname.lock().unwrap() = "Linux x86_64\n".to_owned();
    rig.source.0.lock().unwrap().insert(
        Target::LinuxX86_64.triple().to_owned(),
        Bundled::new("1.0.0", vec![1, 2, 3]).unwrap(),
    );
    assert!(matches!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable {
            why: Unavailable::NoBundledHelper,
            ..
        }
    ));
    // A home path a command line would have to quote.
    let rig = self::rig();
    *rig.hosts.home.lock().unwrap() = "/home/a b".to_owned();
    rig.fs.set(
        "/home/a b",
        Node::Dir {
            mode: 0o755,
            uid: UID,
        },
    );
    assert!(matches!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable {
            why: Unavailable::PathNotPlain,
            ..
        }
    ));
}

#[tokio::test]
async fn a_verified_helper_is_installed_and_offers_nothing() {
    let rig = rig();
    assert!(install(&rig).await.installed());
    assert_eq!(
        rig.installer.status(&host()).await,
        HelperStatus::Installed {
            path: helper_path(),
            version: VERSION.to_owned()
        }
    );
    // Decided by its own run of the file, never by the locator.
    assert_eq!(
        *rig.locator.forgot.lock().unwrap(),
        1,
        "only the install forgot"
    );
}

#[tokio::test]
async fn one_install_runs_per_host() {
    let rig = rig();
    let asked = request(&offer(&rig).await);
    let gate = Arc::new(Notify::new());
    *rig.records.gate.lock().unwrap() = Some(Arc::clone(&gate));
    let first = {
        let installer = Arc::clone(&rig.installer);
        let asked = asked.clone();
        tokio::spawn(async move { installer.install(asked, Origin::User).await })
    };
    // The first install is at the consent, holding the host.
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        rig.records.reached.notified(),
    )
    .await
    .expect("the install reached its consent record");
    assert_eq!(
        rig.installer.install(asked, Origin::User).await,
        InstallOutcome::Rejected(Rejected::Busy)
    );
    assert!(rig.fs.writes().is_empty(), "expected nothing");
    gate.notify_one();
    assert!(first.await.unwrap().installed());
    assert_eq!(rig.records.begun.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn the_partial_file_is_private_exclusive_and_named_at_random() {
    let rig = rig();
    install(&rig).await;
    let ran = rig.commands.ran.lock().unwrap().clone();
    let partial = ran
        .iter()
        .find(|argv| argv[1] == "version" && argv[0].contains(".partial-"))
        .unwrap()[0]
        .clone();
    let name = partial.rsplit("partial-").next().unwrap();
    assert_eq!(name.len(), 16);
    assert!(
        name.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    );
    assert!(partial.starts_with(&helper_dir()));
    // Two installs name two files.
    let again = super::fake_host::rig();
    install(&again).await;
    let other = again
        .commands
        .ran
        .lock()
        .unwrap()
        .iter()
        .find(|argv| argv[0].contains(".partial-"))
        .unwrap()[0]
        .clone();
    assert_ne!(partial, other);
}

#[test]
fn the_output_of_version_is_read_strictly() {
    let line = crate::guard_broker::install::expected_version_line(VERSION);
    assert_eq!(
        exec_verdict(VERSION, Some(0), line.as_bytes(), b""),
        crate::guard_broker::install::ExecVerdict::Ok
    );
    for (code, out, err, want) in [
        (Some(0), "tauminus-guard 9.9.9 protocol 1\n", "", "Bad"),
        (Some(0), "tauminus-guard 1.2.3 protocol 99\n", "", "Bad"),
        (Some(0), "", "", "Bad"),
        (Some(1), "", "", "Bad"),
        (None, "", "", "Bad"),
        (Some(126), "", "", "NoExec"),
        (Some(1), "", "Operation not permitted", "NoExec"),
        (Some(1), "", "sh: PERMISSION DENIED", "NoExec"),
        (Some(127), "", "not found", "Bad"),
    ] {
        assert_eq!(
            format!(
                "{:?}",
                exec_verdict(VERSION, code, out.as_bytes(), err.as_bytes())
            ),
            want,
            "{code:?} {out:?} {err:?}"
        );
    }
    // Exit 0 with the right line and more after it is not the helper.
    let more = format!("{line}extra");
    assert_eq!(
        format!("{:?}", exec_verdict(VERSION, Some(0), more.as_bytes(), b"")),
        "Bad"
    );
}

#[test]
fn folder_names_on_a_host_are_parsed_before_they_are_shown() {
    assert_eq!(parse_version("0.5.1"), Some((0, 5, 1)));
    for bad in [
        "",
        "1",
        "1.2",
        "1.2.3.4",
        "1.2.x",
        "1.2.-3",
        "a.b.c",
        "1..3",
        "1.2.3 ",
        "+1.2.3",
        "1.2.3\n",
        "9999999999.0.0",
    ] {
        assert_eq!(parse_version(bad), None, "{bad:?}");
    }
    let current = (0, 6, 0);
    assert_eq!(
        classify_versions(["0.5.1", "0.4.9", "junk", "0.6.0"], current),
        crate::guard_broker::install::Versions::Older((0, 5, 1))
    );
    assert_eq!(
        classify_versions(["0.7.0", "junk"], current),
        crate::guard_broker::install::Versions::Newer
    );
    assert_eq!(
        classify_versions(["junk", "../x", "0.6.0"], current),
        crate::guard_broker::install::Versions::None
    );
}

#[test]
fn targets_come_from_uname_and_a_bundle_is_capped_at_3_mib() {
    assert_eq!(
        Target::from_uname("Linux", "x86_64"),
        Some(Target::LinuxX86_64)
    );
    assert_eq!(
        Target::from_uname("Linux", "arm64"),
        Some(Target::LinuxAarch64)
    );
    assert_eq!(
        Target::from_uname("Darwin", "arm64"),
        Some(Target::MacAarch64)
    );
    assert_eq!(
        Target::from_uname("Darwin", "x86_64"),
        Some(Target::MacX86_64)
    );
    assert_eq!(Target::from_uname("FreeBSD", "amd64"), None);
    assert_eq!(Target::from_uname("Linux", "riscv64"), None);
    assert_eq!(Target::LinuxX86_64.os(), "linux");
    assert_eq!(Target::MacAarch64.os(), "macos");
    assert_eq!(Target::MacAarch64.arch(), "aarch64");
    assert_eq!(Target::MacX86_64.triple(), "x86_64-apple-darwin");
    assert_eq!(MAX_HELPER_BYTES, 3 << 20);
    assert!(Bundled::new("1.0.0", vec![0; MAX_HELPER_BYTES]).is_ok());
    assert_eq!(
        Bundled::new("1.0.0", vec![0; MAX_HELPER_BYTES + 1]).unwrap_err(),
        BundleError::TooLarge
    );
    assert_eq!(
        Bundled::new("1.0.0", Vec::new()).unwrap_err(),
        BundleError::Empty
    );
    let bundled = Bundled::new("1.0.0", b"abc".to_vec()).unwrap();
    assert_eq!(
        bundled.sha256(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[tokio::test]
async fn the_partial_is_owner_executable_before_it_is_run_and_its_folders_are_private() {
    let rig = rig();
    assert!(install(&rig).await.installed());
    let log = rig.log.lock().unwrap().clone();
    let partial = rig
        .commands
        .ran
        .lock()
        .unwrap()
        .iter()
        .find(|argv| argv[0].contains(".partial-"))
        .unwrap()[0]
        .clone();
    let chmod = log.iter().position(|e| e == &format!("fs:chmod {partial}"));
    let exec = log.iter().position(|e| e == &format!("fs:exec {partial}"));
    assert!(chmod.unwrap() < exec.unwrap(), "{log:?}");
    // The folders the install made are 0700, not the host's default.
    for folder in [
        dir(".local"),
        dir(".local/share"),
        dir(".local/share/tauminus"),
        dir(".local/share/tauminus/guard"),
        helper_dir(),
    ] {
        assert!(
            matches!(rig.fs.node(&folder), Some(Node::Dir { mode: 0o700, .. })),
            "{folder}"
        );
    }
    // The file ends 0700 too.
    assert!(matches!(
        rig.fs.node(&helper_path()),
        Some(Node::File { mode: 0o700, .. })
    ));
}

#[tokio::test]
async fn partial_files_of_earlier_installs_are_swept_after_the_consent_and_only_the_old_ones() {
    use super::fake_host::NOW;
    let rig = rig();
    trusted_dirs(&rig);
    let version = helper_dir();
    rig.fs.set(
        &version,
        Node::Dir {
            mode: 0o700,
            uid: UID,
        },
    );
    let file = |uid: u32| Node::File {
        bytes: b"x".to_vec(),
        mode: 0o700,
        uid,
    };
    let old = format!("{version}/tauminus-guard.partial-aaaaaaaaaaaaaaaa");
    let fresh = format!("{version}/tauminus-guard.partial-bbbbbbbbbbbbbbbb");
    let theirs = format!("{version}/tauminus-guard.partial-cccccccccccccccc");
    let link = format!("{version}/tauminus-guard.partial-dddddddddddddddd");
    let other = format!("{version}/other-file");
    rig.fs.set(&old, file(UID));
    rig.fs.set(&fresh, file(UID));
    rig.fs.set(&theirs, file(0));
    rig.fs.set(&link, Node::Link);
    rig.fs.set(&other, file(UID));
    for path in [&old, &theirs, &link, &other] {
        rig.fs.set_mtime(path, NOW - 7200);
    }
    rig.fs.set_mtime(&fresh, NOW - 100);
    assert!(install(&rig).await.installed());
    assert!(
        rig.fs.node(&old).is_none(),
        "an old partial of the account stays"
    );
    assert!(rig.fs.node(&fresh).is_some(), "a young partial was removed");
    assert!(
        rig.fs.node(&theirs).is_some(),
        "another account's file was removed"
    );
    assert!(rig.fs.node(&link).is_some(), "a link was removed");
    assert!(
        rig.fs.node(&other).is_some(),
        "a file with another name was removed"
    );
    // After the record, never before.
    let log = rig.log.lock().unwrap().clone();
    let begin = log.iter().position(|e| e == "record:begin").unwrap();
    let sweep = log
        .iter()
        .position(|e| e == &format!("fs:sweep {old}"))
        .unwrap();
    assert!(begin < sweep, "{log:?}");
}

#[tokio::test]
async fn nothing_is_swept_without_a_consent_record() {
    use super::fake_host::NOW;
    let rig = rig();
    trusted_dirs(&rig);
    rig.fs.set(
        &helper_dir(),
        Node::Dir {
            mode: 0o700,
            uid: UID,
        },
    );
    let old = format!("{}/tauminus-guard.partial-aaaaaaaaaaaaaaaa", helper_dir());
    rig.fs.set(
        &old,
        Node::File {
            bytes: b"x".to_vec(),
            mode: 0o700,
            uid: UID,
        },
    );
    rig.fs.set_mtime(&old, NOW - 7200);
    let asked = request(&offer(&rig).await);
    *rig.records.fail.lock().unwrap() = true;
    assert_eq!(
        rig.installer.install(asked, Origin::User).await,
        InstallOutcome::Failed(FailedAt::Record)
    );
    assert!(rig.fs.node(&old).is_some(), "swept before the consent");
    // A status read sweeps nothing either.
    *rig.records.fail.lock().unwrap() = false;
    let _ = rig.installer.status(&host()).await;
    assert!(rig.fs.node(&old).is_some());
}

#[tokio::test]
async fn a_corrupt_upload_whose_removal_failed_is_reported_with_where_it_may_remain() {
    let rig = rig();
    rig.fs.state().faults.insert(Fault::CorruptRead);
    rig.fs.state().faults.insert(Fault::Discard);
    let outcome = install(&rig).await;
    let InstallOutcome::Left { path, cause } = &outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(**cause, InstallOutcome::Corrupted);
    assert!(path.contains(".partial-"));
    let message = outcome.message();
    assert!(message.contains("may remain"), "{message}");
    assert!(message.contains(path.as_str()), "{message}");
    assert!(!message.contains("It was removed"), "{message}");
    assert_eq!(rig.fs.partials().len(), 1);
    // When the removal works the report says it was removed.
    assert!(
        InstallOutcome::Corrupted
            .message()
            .contains("It was removed")
    );
    // The same for a failed check, and a failure the final guard meets.
    let rig = self::rig();
    *rig.commands.says.lock().unwrap() = Some("tauminus-guard 9.9.9 protocol 1\n".to_owned());
    rig.fs.state().faults.insert(Fault::Discard);
    assert!(matches!(
        install(&rig).await,
        InstallOutcome::Left {
            cause,
            ..
        } if *cause == InstallOutcome::CheckFailed
    ));
}

/// Sets up a fault on a rig.
type Setup = fn(&Rig);

/// The ways an install ends once the partial is on the host: a name, the
/// fault, and the outcome the install ends with when the partial is removed.
fn ends_after_the_upload() -> [(&'static str, Setup, InstallOutcome); 7] {
    // The first look at the target is when the install starts; the second is
    // the publish's, the last one before the link.
    let bump: Setup = |rig| {
        let guard = Arc::clone(&rig.guard);
        rig.fs.on_nth_lstat(
            &helper_path(),
            2,
            Box::new(move || guard.0.lock().unwrap().revision += 1),
        );
    };
    // While the partial runs: the publish's confirmation sees it.
    let retarget: Setup = |rig| {
        let bindings = Arc::clone(&rig.bindings);
        *rig.commands.on_partial_run.lock().unwrap() = Some(Box::new(move || {
            *bindings.0.lock().unwrap() = "login-b".to_owned();
        }));
    };
    [
        (
            "the link drops during the upload's write",
            |rig| {
                rig.fs.state().faults.insert(Fault::Write);
            },
            InstallOutcome::Failed(FailedAt::Upload),
        ),
        (
            "the read-back differs",
            |rig| {
                rig.fs.state().faults.insert(Fault::CorruptRead);
            },
            InstallOutcome::Corrupted,
        ),
        (
            "the staged file says another version",
            |rig| {
                *rig.commands.says.lock().unwrap() =
                    Some("tauminus-guard 9.9.9 protocol 1\n".to_owned());
            },
            InstallOutcome::CheckFailed,
        ),
        (
            "the link drops while the staged file runs",
            |rig| {
                *rig.commands.refuse.lock().unwrap() =
                    Some((255, "ssh: the connection closed".to_owned()));
            },
            InstallOutcome::CheckFailed,
        ),
        (
            "the home runs nothing",
            |rig| {
                *rig.commands.refuse.lock().unwrap() =
                    Some((126, "sh: Permission denied".to_owned()));
            },
            InstallOutcome::NoExec,
        ),
        (
            "the policy is saved during the publish's last look",
            bump,
            InstallOutcome::Rejected(Rejected::PolicyChanged),
        ),
        (
            "the host is retargeted before the publish",
            retarget,
            InstallOutcome::Rejected(Rejected::Differs),
        ),
    ]
}

/// Every way an install ends once the partial is on the host, with its
/// removal failing: the outcome names the partial and keeps why the install
/// ended. A step that consumed the stage (the upload's own write, the publish)
/// cannot hand it to the final removal, so it has to carry what its own
/// cleanup said.
#[tokio::test]
async fn every_end_after_the_upload_whose_removal_fails_names_the_partial() {
    for (name, setup, cause) in ends_after_the_upload() {
        let rig = rig();
        let asked = request(&offer(&rig).await);
        setup(&rig);
        rig.fs.state().faults.insert(Fault::Discard);
        let outcome = rig.installer.install(asked, Origin::User).await;
        let InstallOutcome::Left { path, cause: why } = &outcome else {
            panic!("{name}: {outcome:?}");
        };
        assert_eq!(**why, cause, "{name}");
        assert!(path.contains(".partial-"), "{name}: {path}");
        assert!(rig.fs.node(path).is_some(), "{name}: the partial is gone");
        assert_eq!(rig.fs.partials().len(), 1, "{name}");
        assert!(rig.fs.node(&helper_path()).is_none(), "{name}: published");
        let message = outcome.message();
        assert!(message.contains("may remain"), "{name}: {message}");
        assert!(message.contains(path.as_str()), "{name}: {message}");
        // The removal works: the same end, with nothing left.
        let rig = self::rig();
        let asked = request(&offer(&rig).await);
        setup(&rig);
        assert_eq!(
            rig.installer.install(asked, Origin::User).await,
            cause,
            "{name}, removed"
        );
        assert!(
            rig.fs.partials().is_empty(),
            "{name}: {:?}",
            rig.fs.partials()
        );
    }
}

#[tokio::test]
async fn an_install_whose_record_could_not_be_closed_says_so() {
    let rig = rig();
    *rig.records.fail_finish.lock().unwrap() = true;
    let outcome = install(&rig).await;
    assert!(matches!(
        outcome,
        InstallOutcome::Installed {
            recorded: false,
            ..
        }
    ));
    assert!(outcome.installed());
    assert!(outcome.message().contains("record could not be closed"));
    // The helper is there and the row is open, never marked as ended.
    assert!(rig.fs.node(&helper_path()).is_some());
    assert!(rig.records.finished.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_writer_is_closed_before_the_partial_is_run() {
    let rig = rig();
    assert!(install(&rig).await.installed());
    let log = rig.log.lock().unwrap().clone();
    let partial = rig
        .commands
        .ran
        .lock()
        .unwrap()
        .iter()
        .find(|argv| argv[0].contains(".partial-"))
        .unwrap()[0]
        .clone();
    let close = log.iter().position(|e| e == &format!("fs:close {partial}"));
    let exec = log.iter().position(|e| e == &format!("fs:exec {partial}"));
    assert!(close.unwrap() < exec.unwrap(), "{log:?}");
}

#[test]
fn a_file_still_open_for_writing_is_busy_and_not_a_noexec_home() {
    use crate::guard_broker::install::ExecVerdict;
    assert_eq!(
        exec_verdict(VERSION, Some(126), b"", b"sh: Text file busy"),
        ExecVerdict::Bad
    );
    assert_eq!(
        exec_verdict(VERSION, Some(126), b"", b"sh: Permission denied"),
        ExecVerdict::NoExec
    );
}

#[tokio::test]
async fn a_failed_rename_whose_cleanup_failed_too_names_the_partial() {
    let rig = rig();
    rig.fs.state().faults.insert(Fault::Publish);
    rig.fs.state().faults.insert(Fault::Discard);
    let outcome = install(&rig).await;
    let InstallOutcome::Left { path, cause } = &outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(**cause, InstallOutcome::Failed(FailedAt::Publish));
    assert!(path.contains(".partial-"));
    let message = outcome.message();
    assert!(message.contains("may remain"), "{message}");
    assert!(message.contains(path.as_str()), "{message}");
    assert!(!message.contains("was removed"), "{message}");
    assert_eq!(rig.fs.partials().len(), 1);
    // Without the cleanup failure the same rename failure says it was removed.
    let rig = self::rig();
    rig.fs.state().faults.insert(Fault::Publish);
    let outcome = install(&rig).await;
    assert_eq!(outcome, InstallOutcome::Failed(FailedAt::Publish));
    assert!(outcome.message().contains("was removed"));
    assert!(
        rig.fs.partials().is_empty(),
        "a partial remained: {:?}",
        rig.fs.partials()
    );
}

#[tokio::test]
async fn a_noexec_home_stays_unsupported_on_the_next_status_until_a_retry_works() {
    let rig = rig();
    *rig.commands.refuse.lock().unwrap() = Some((126, "sh: Permission denied".to_owned()));
    assert_eq!(install(&rig).await, InstallOutcome::NoExec);
    // The next read says the same, not "not installed", and still offers the
    // install: running it again is the user's retry.
    let HelperStatus::Unavailable { why, offer, .. } = rig.installer.status(&host()).await else {
        panic!("installed");
    };
    assert_eq!(why, Unavailable::NoExec);
    assert!(why.message().contains("noexec"));
    let offer = offer.expect("a retry is offered");
    // The retry fails the same way and keeps the mark.
    assert_eq!(
        rig.installer.install(request(&offer), Origin::User).await,
        InstallOutcome::NoExec
    );
    assert!(matches!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable {
            why: Unavailable::NoExec,
            ..
        }
    ));
    // The home allows running programs now: the retry installs and clears it.
    *rig.commands.refuse.lock().unwrap() = None;
    assert!(
        rig.installer
            .install(request(&offer), Origin::User)
            .await
            .installed()
    );
    assert!(
        rig.records.unsupported.lock().unwrap().is_empty(),
        "the mark stayed"
    );
    // A mark is about the account, the version and the path it was tested with.
    let rig = self::rig();
    *rig.commands.refuse.lock().unwrap() = Some((126, "sh: Permission denied".to_owned()));
    install(&rig).await;
    *rig.commands.uid.lock().unwrap() = 1001;
    rig.fs.set(
        HOME,
        Node::Dir {
            mode: 0o755,
            uid: 1001,
        },
    );
    let HelperStatus::Unavailable { why, .. } = rig.installer.status(&host()).await else {
        panic!("installed");
    };
    assert_ne!(
        why,
        Unavailable::NoExec,
        "a mark of another account applied"
    );
}

#[tokio::test]
async fn a_host_retargeted_after_the_offer_is_refused_before_anything_is_written() {
    let rig = rig();
    let asked = request(&offer(&rig).await);
    // The saved address was changed: the same uid, home and platform answer from
    // another server, and the login the host resolves to is another one.
    *rig.bindings.0.lock().unwrap() = "login-b".to_owned();
    assert_eq!(
        rig.installer.install(asked, Origin::User).await,
        InstallOutcome::Rejected(Rejected::Differs)
    );
    assert!(rig.fs.writes().is_empty(), "something was written");
    assert!(
        rig.records.begun.lock().unwrap().is_empty(),
        "a consent was recorded"
    );
    assert!(rig.records.finished.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_host_retargeted_after_the_consent_stops_the_install_and_is_not_recorded_as_installed() {
    let rig = rig();
    let asked = request(&offer(&rig).await);
    // The login changes right after the consent is stored, before the first write.
    let bindings = Arc::clone(&rig.bindings);
    *rig.records.on_begin.lock().unwrap() = Some(Box::new(move || {
        *bindings.0.lock().unwrap() = "login-b".to_owned();
    }));
    assert_eq!(
        rig.installer.install(asked, Origin::User).await,
        InstallOutcome::Rejected(Rejected::Differs)
    );
    assert!(rig.fs.writes().is_empty(), "something was written");
    assert!(rig.fs.node(&helper_path()).is_none());
    let finished = rig.records.finished.lock().unwrap().clone();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].1, RunOutcome::Failed, "recorded as installed");
}

/// Holds the consent record of an install of the rig's host while `change`
/// runs, then lets it be stored: what the install ended with.
async fn with_consent_held(
    rig: &Rig,
    asked: InstallRequest,
    change: impl FnOnce(),
) -> InstallOutcome {
    let gate = Arc::new(Notify::new());
    *rig.records.gate.lock().unwrap() = Some(Arc::clone(&gate));
    let installer = Arc::clone(&rig.installer);
    let task = tokio::spawn(async move { installer.install(asked, Origin::User).await });
    tokio::time::timeout(
        std::time::Duration::from_secs(5),
        rig.records.reached.notified(),
    )
    .await
    .expect("the install reached its consent record");
    change();
    gate.notify_one();
    task.await.unwrap()
}

#[tokio::test]
async fn a_policy_saved_while_the_consent_is_stored_stops_the_install_before_any_write() {
    // The guard is off when the user confirms, and turned on (a new revision
    // that asks for the typed host name) while the consent record is stored.
    let rig = rig();
    let asked = request(&offer(&rig).await);
    let outcome = with_consent_held(&rig, asked, || {
        let mut guard = rig.guard.0.lock().unwrap();
        guard.revision += 1;
        guard.confirm_name = Some("web".to_owned());
    })
    .await;
    assert_eq!(outcome, InstallOutcome::Rejected(Rejected::PolicyChanged));
    assert!(
        outcome.message().contains("policy"),
        "{}",
        outcome.message()
    );
    // The consent was stored, and no folder, upload or command reached the host.
    assert_eq!(rig.records.begun.lock().unwrap().len(), 1);
    assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
    assert!(
        rig.log
            .lock()
            .unwrap()
            .iter()
            .all(|line| line == "record:begin"),
        "{:?}",
        rig.log.lock().unwrap()
    );
    let finished = rig.records.finished.lock().unwrap().clone();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].1, RunOutcome::Failed, "recorded as installed");

    // The same revision, now asking for a typed name the confirmation did
    // not carry (a guard whose name is read apart from its revision): refused
    // as well, with nothing written.
    let rig = self::rig();
    let asked = request(&offer(&rig).await);
    let outcome = with_consent_held(&rig, asked, || {
        rig.guard.0.lock().unwrap().confirm_name = Some("web".to_owned());
    })
    .await;
    assert_eq!(outcome, InstallOutcome::Rejected(Rejected::Name));
    assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
}

#[tokio::test]
async fn a_policy_saved_during_the_install_stops_it_before_the_next_write() {
    // The upload is done; the guard changes while the folder is looked at
    // again before the publish: the partial is removed and nothing is renamed.
    let rig = rig();
    let asked = request(&offer(&rig).await);
    let guard = Arc::clone(&rig.guard);
    // The second look: the first is before the digest is compared.
    rig.fs.on_nth_lstat(
        &helper_path(),
        2,
        Box::new(move || guard.0.lock().unwrap().revision += 1),
    );
    let outcome = rig.installer.install(asked, Origin::User).await;
    assert_eq!(outcome, InstallOutcome::Rejected(Rejected::PolicyChanged));
    assert!(rig.fs.node(&helper_path()).is_none(), "published");
    assert!(rig.fs.partials().is_empty(), "{:?}", rig.fs.partials());
    assert!(
        !rig.fs
            .writes()
            .iter()
            .any(|write| write.starts_with("link")),
        "{:?}",
        rig.fs.writes()
    );
}

/// The commands that changed the host or ran a file the install put there.
fn changing_commands(rig: &Rig) -> Vec<Vec<String>> {
    rig.commands
        .ran
        .lock()
        .unwrap()
        .iter()
        .filter(|argv| {
            argv.first().is_some_and(|word| word == "rm") || argv.len() == 2 && argv[1] == "version"
        })
        .cloned()
        .collect()
}

#[tokio::test]
async fn a_policy_saved_while_the_folder_is_looked_up_sends_no_mkdir() {
    // The guard is turned on (a new revision that asks for the typed host
    // name) while the first folder is looked up, after the check before the
    // step: the folder's mkdir is withheld, and nothing else reaches the host.
    let rig = rig();
    let asked = request(&offer(&rig).await);
    let guard = Arc::clone(&rig.guard);
    rig.fs.state().on_lstat = Some((
        dir(".local"),
        Box::new(move || {
            let mut guard = guard.0.lock().unwrap();
            guard.revision += 1;
            guard.confirm_name = Some("web".to_owned());
        }),
    ));
    let outcome = rig.installer.install(asked, Origin::User).await;
    assert_eq!(outcome, InstallOutcome::Rejected(Rejected::PolicyChanged));
    assert!(rig.fs.node(&dir(".local")).is_none(), "the folder was made");
    assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
    assert!(
        changing_commands(&rig).is_empty(),
        "{:?}",
        changing_commands(&rig)
    );
    let finished = rig.records.finished.lock().unwrap().clone();
    assert_eq!(finished.len(), 1);
    assert_eq!(finished[0].1, RunOutcome::Failed, "recorded as installed");
}

#[tokio::test]
async fn a_policy_saved_while_the_publish_looks_at_the_target_renames_nothing() {
    // The step before the publish passed its check; the policy is saved while
    // the publish looks at the target, the read the adapter makes right before
    // its rename. The rename is withheld, the partial is taken back, and the
    // helper is not published.
    let rig = rig();
    let asked = request(&offer(&rig).await);
    let guard = Arc::clone(&rig.guard);
    // The first look at the target is when the install starts, the second
    // is the publish's.
    rig.fs.on_nth_lstat(
        &helper_path(),
        2,
        Box::new(move || guard.0.lock().unwrap().revision += 1),
    );
    let outcome = rig.installer.install(asked, Origin::User).await;
    assert_eq!(outcome, InstallOutcome::Rejected(Rejected::PolicyChanged));
    assert!(rig.fs.node(&helper_path()).is_none(), "published");
    assert!(rig.fs.partials().is_empty(), "{:?}", rig.fs.partials());
    assert!(
        !rig.fs
            .writes()
            .iter()
            .any(|write| write.starts_with("link") || write.starts_with("move")),
        "{:?}",
        rig.fs.writes()
    );
    // The staged file ran once, under the consent; the published path never did.
    let ran = changing_commands(&rig);
    assert_eq!(ran.len(), 1, "{ran:?}");
    assert!(ran[0][0].contains(".partial-"), "{ran:?}");
}

#[tokio::test]
async fn a_host_retargeted_while_the_sweep_looks_at_a_partial_removes_nothing_on_the_new_one() {
    use super::fake_host::NOW;
    let old = format!("{}/tauminus-guard.partial-aaaaaaaaaaaaaaaa", helper_dir());
    // Both servers have the account's folders and an old partial at one path.
    let seed = |fs: &FakeFs| {
        for path in [
            dir(".local"),
            dir(".local/share"),
            dir(".local/share/tauminus"),
            dir(".local/share/tauminus/guard"),
            helper_dir(),
        ] {
            fs.set(
                &path,
                Node::Dir {
                    mode: 0o700,
                    uid: UID,
                },
            );
        }
        fs.set(
            &old,
            Node::File {
                bytes: b"x".to_vec(),
                mode: 0o700,
                uid: UID,
            },
        );
        fs.set_mtime(&old, NOW - 7200);
    };
    let rig = rig();
    seed(&rig.fs);
    let other = FakeFs::with_home();
    seed(&other);
    let asked = request(&offer(&rig).await);
    // While the sweep looks at the old partial, the saved address is changed
    // and the host reconnects to another server.
    let replacement = server(&other, "login-b");
    let commands = Arc::clone(&replacement.commands);
    let links = Arc::clone(&rig.links);
    let bindings = Arc::clone(&rig.bindings);
    rig.fs.state().on_lstat = Some((
        old.clone(),
        Box::new(move || {
            *bindings.0.lock().unwrap() = "login-b".to_owned();
            links.reach(replacement);
        }),
    ));
    let given = *rig.links.given.lock().unwrap();
    assert_eq!(
        rig.installer.install(asked, Origin::User).await,
        InstallOutcome::Rejected(Rejected::Differs)
    );
    // The install held one connection throughout.
    assert_eq!(*rig.links.given.lock().unwrap(), given + 1);
    // Nothing reached the replacement server.
    assert!(
        commands.ran.lock().unwrap().is_empty(),
        "{:?}",
        commands.ran.lock().unwrap()
    );
    assert!(other.writes().is_empty(), "{:?}", other.writes());
    assert!(other.node(&old).is_some());
    // And nothing more was done on the first one once the host resolved
    // elsewhere: the partial looked at stays, and no helper was written.
    assert!(rig.fs.node(&old).is_some(), "removed after the retarget");
    assert!(rig.fs.node(&helper_path()).is_none());
    assert!(
        !rig.fs
            .writes()
            .iter()
            .any(|write| write.starts_with("write")),
        "{:?}",
        rig.fs.writes()
    );
}

/// Makes `HOME/.local` open to others: a folder nothing under it can trust.
fn unsafe_folder(rig: &Rig) {
    rig.fs.set(
        &dir(".local"),
        Node::Dir {
            mode: 0o777,
            uid: UID,
        },
    );
}

#[tokio::test]
async fn a_folder_made_unsafe_after_a_noexec_install_is_said_and_offers_nothing() {
    let rig = rig();
    *rig.commands.refuse.lock().unwrap() = Some((126, "sh: Permission denied".to_owned()));
    assert_eq!(install(&rig).await, InstallOutcome::NoExec);
    unsafe_folder(&rig);
    // What the host shows now wins over the kept mark: the user has a folder
    // to fix, and an install would be refused.
    assert_eq!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable {
            why: Unavailable::UnsafeFolder,
            offer: None,
            remove: None,
        }
    );
    assert_eq!(
        rig.installer.expected(&host()).await.unwrap_err(),
        Unavailable::UnsafeFolder
    );
}

#[tokio::test]
async fn a_noexec_mark_of_another_login_is_not_applied_to_a_retargeted_host() {
    let rig = rig();
    *rig.commands.refuse.lock().unwrap() = Some((126, "sh: Permission denied".to_owned()));
    assert_eq!(install(&rig).await, InstallOutcome::NoExec);
    assert_eq!(
        rig.records
            .unsupported
            .lock()
            .unwrap()
            .get(&host())
            .map(|mark| mark.binding.clone()),
        Some("login-a".to_owned())
    );
    // The saved address now resolves to another server with the same uid, home
    // and version: the mark was observed on the other one.
    rig.retarget(server(&rig.fs, "login-b"));
    let HelperStatus::Unavailable { why, offer, .. } = rig.installer.status(&host()).await else {
        panic!("installed");
    };
    assert_eq!(why, Unavailable::NotInstalled);
    assert!(offer.is_some());
    assert_eq!(
        rig.installer.expected(&host()).await.unwrap_err(),
        Unavailable::NotInstalled
    );
}

#[tokio::test]
async fn a_removed_host_drops_its_noexec_mark() {
    let rig = rig();
    *rig.commands.refuse.lock().unwrap() = Some((126, "sh: Permission denied".to_owned()));
    assert_eq!(install(&rig).await, InstallOutcome::NoExec);
    assert!(!rig.records.unsupported.lock().unwrap().is_empty());
    rig.installer.host_removed(&host()).await;
    assert!(
        rig.records.unsupported.lock().unwrap().is_empty(),
        "the mark outlived its host"
    );
}

struct OneLink;

impl LinkIncarnations for OneLink {
    fn incarnation(&self, _host: &tauminus_domain::HostId) -> Option<u64> {
        Some(1)
    }
}

/// A guarded launch of the rig's host through the launch gate, with the rig's
/// installer as the broker's helper: the reason it is refused with, and how
/// many channels the broker opened.
async fn launch_gate(rig: &Rig) -> (Result<(), String>, usize) {
    let channels = Channels::new();
    // A channel that opens says the gate let the launch through to it.
    channels.add_error(OpenError::NoLink);
    let broker = GuardBroker::new(
        GuardDeps {
            audit: Arc::new(super::super::audit::MemoryAudit),
            transport: Arc::clone(&channels) as _,
            policy: Policy::at(1) as _,
            helper: Arc::clone(&rig.installer) as _,
            jitter: Arc::new(|| 0.5),
            stable: std::time::Duration::from_secs(10),
        },
        0,
    );
    let guard = LaunchGuard::new(Arc::clone(&broker), Arc::new(OneLink), |_| true);
    let admitted = guard
        .admit(&host(), tauminus_domain::agent_launch::AgentCli::ClaudeCode)
        .await
        .map(drop);
    assert_eq!(
        broker.state(&host()),
        None,
        "a refused launch kept a broker"
    );
    (admitted, channels.opens.load(Ordering::SeqCst))
}

#[tokio::test(start_paused = true)]
async fn the_launch_gate_says_what_the_status_says() {
    // Not installed.
    let rig = rig();
    let (admitted, opens) = launch_gate(&rig).await;
    assert_eq!(admitted, Err(Unavailable::NotInstalled.message()));
    assert_eq!(opens, 0);

    // Only an older version.
    let rig = self::rig();
    trusted_dirs(&rig);
    rig.fs.set(
        &dir(".local/share/tauminus/guard/1.2.2"),
        Node::Dir {
            mode: 0o700,
            uid: UID,
        },
    );
    let older = Unavailable::TooOld {
        have: "1.2.2".into(),
        need: VERSION.into(),
    };
    assert!(matches!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable { why, .. } if why == older
    ));
    let (admitted, opens) = launch_gate(&rig).await;
    assert_eq!(admitted, Err(older.message()));
    assert_eq!(opens, 0);

    // A home an install found noexec.
    let rig = self::rig();
    *rig.commands.refuse.lock().unwrap() = Some((126, "sh: Permission denied".to_owned()));
    assert_eq!(install(&rig).await, InstallOutcome::NoExec);
    let (admitted, opens) = launch_gate(&rig).await;
    assert_eq!(admitted, Err(Unavailable::NoExec.message()));
    assert_eq!(opens, 0);

    // A Windows host.
    let rig = self::rig();
    *rig.hosts.family.lock().unwrap() = OsFamily::Windows;
    let (admitted, opens) = launch_gate(&rig).await;
    assert_eq!(admitted, Err(Unavailable::WindowsHost.message()));
    assert_eq!(opens, 0);

    // A verified helper: the gate lets the launch through to the channel.
    let rig = self::rig();
    assert!(install(&rig).await.installed());
    let (admitted, opens) = launch_gate(&rig).await;
    assert!(admitted.is_err(), "the fake channel never opens");
    assert_eq!(opens, 1);
}

#[tokio::test]
async fn a_look_at_the_host_that_failed_is_unchecked_and_offers_nothing() {
    // Each look the diagnosis makes: the home, a folder on the way, the helper
    // file and the list of installed versions.
    let guard = dir(".local/share/tauminus/guard");
    for (at, version_folder) in [
        (HOME.to_owned(), false),
        (dir(".local/share"), false),
        (helper_path(), true),
        (guard, false),
    ] {
        let rig = rig();
        trusted_dirs(&rig);
        if version_folder {
            rig.fs.set(
                &helper_dir(),
                Node::Dir {
                    mode: 0o700,
                    uid: UID,
                },
            );
        }
        // The link drops or times out on that look: nothing is known, so the
        // host is neither "not installed" nor "cannot be used".
        rig.fs.drop_looks(&at, 1);
        assert_eq!(
            rig.installer.status(&host()).await,
            HelperStatus::Unavailable {
                why: Unavailable::Unchecked,
                offer: None,
                remove: None,
            },
            "{at}"
        );
        rig.fs.drop_looks(&at, 1);
        assert_eq!(
            rig.installer.expected(&host()).await.unwrap_err(),
            Unavailable::Unchecked,
            "{at}"
        );
        rig.fs.drop_looks(&at, 1);
        let (admitted, opens) = launch_gate(&rig).await;
        // The gate refuses the launch and says the helper could not be checked.
        let refused = admitted.expect_err("a launch went through");
        assert!(refused.contains("could not be checked"), "{at}: {refused}");
        assert_eq!(opens, 0);
        // The next look answers: the server says what is there.
        let HelperStatus::Unavailable { why, offer, .. } = rig.installer.status(&host()).await
        else {
            panic!("installed");
        };
        assert_eq!(why, Unavailable::NotInstalled, "{at}");
        assert!(offer.is_some(), "{at}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_noexec_retry_over_a_trusted_helper_file_says_noexec_in_status_and_launch() {
    let rig = rig();
    assert!(install(&rig).await.installed());
    // The home is remounted noexec: the file no longer verifies. A file at the
    // path is never replaced, so status shows the step that removes it.
    *rig.commands.refuse.lock().unwrap() = Some((126, "sh: Permission denied".to_owned()));
    let HelperStatus::Unavailable { why, offer, remove } = rig.installer.status(&host()).await
    else {
        panic!("installed");
    };
    assert_eq!(why, Unavailable::CheckFailed);
    assert!(offer.is_none(), "an install is offered over a file");
    assert_eq!(remove, Some(helper_path()));
    // The user removed it; the retry finds the home noexec.
    rig.fs.state().remove(&helper_path());
    assert_eq!(install(&rig).await, InstallOutcome::NoExec);
    let HelperStatus::Unavailable { why, offer, .. } = rig.installer.status(&host()).await else {
        panic!("installed");
    };
    assert_eq!(why, Unavailable::NoExec);
    assert!(offer.is_some(), "the retry stays offered");
    assert_eq!(
        rig.installer.expected(&host()).await.unwrap_err(),
        Unavailable::NoExec
    );
    let (admitted, opens) = launch_gate(&rig).await;
    assert_eq!(admitted, Err(Unavailable::NoExec.message()));
    assert_eq!(opens, 0);
    // The account's own private file at the path, on that home: the mount is
    // the cause, so status says noexec and offers neither step.
    let private = |mode| Node::File {
        mode,
        uid: UID,
        bytes: rig.bytes.clone(),
    };
    rig.fs.set(&helper_path(), private(0o700));
    assert_eq!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable {
            why: Unavailable::NoExec,
            offer: None,
            remove: None,
        }
    );
    // A file the account does not keep private is said first: the mark does
    // not hide it.
    rig.fs.set(&helper_path(), private(0o722));
    assert_eq!(
        rig.installer.expected(&host()).await.unwrap_err(),
        Unavailable::CheckFailed
    );
}

/// The first install succeeds and the locator keeps its verdict; the home is
/// then remounted noexec, the user removes the file, and the retry finds it.
/// The verdict kept from before does not outrank what the install recorded:
/// status and the launch both say noexec.
#[tokio::test]
async fn a_noexec_found_after_a_kept_verified_helper_says_noexec_in_status_and_launch() {
    let rig = rig();
    rig.locator.keeps.store(true, Ordering::SeqCst);
    assert!(install(&rig).await.installed());
    *rig.commands.refuse.lock().unwrap() = Some((126, "sh: Permission denied".to_owned()));
    rig.fs.state().remove(&helper_path());
    let retry = offer(&rig).await;
    // The locator verified the helper before and keeps that verdict; status
    // never asks it.
    *rig.locator.path.lock().unwrap() = Some(helper_path());
    assert_eq!(
        rig.installer.install(request(&retry), Origin::User).await,
        InstallOutcome::NoExec
    );
    let HelperStatus::Unavailable { why, offer, .. } = rig.installer.status(&host()).await else {
        panic!("the verified helper kept from before the noexec run won");
    };
    assert_eq!(why, Unavailable::NoExec);
    assert!(offer.is_some(), "the retry stays offered");
    assert_eq!(
        rig.installer.expected(&host()).await.unwrap_err(),
        Unavailable::NoExec
    );
    let (admitted, opens) = launch_gate(&rig).await;
    assert_eq!(admitted, Err(Unavailable::NoExec.message()));
    assert_eq!(opens, 0);
}

/// The status's run of a trusted helper file did not finish (an exec timeout,
/// a refused channel): nothing is known, so status and the expected helper say
/// it could not be checked and nothing parks. The next run that finishes
/// decides.
#[tokio::test]
async fn a_failed_run_of_a_trusted_file_is_unchecked_and_never_check_failed() {
    let rig = rig();
    assert!(install(&rig).await.installed());
    *rig.commands.unreachable.lock().unwrap() = Some(helper_path());
    let HelperStatus::Unavailable { why, offer, remove } = rig.installer.status(&host()).await
    else {
        panic!("installed");
    };
    assert_eq!(why, Unavailable::Unchecked);
    assert!(
        offer.is_none(),
        "an install is offered over a run that failed"
    );
    assert_eq!(remove, None);
    assert_eq!(
        rig.installer.expected(&host()).await.unwrap_err(),
        Unavailable::Unchecked
    );
    // The run finishes: the file is the helper.
    *rig.commands.unreachable.lock().unwrap() = None;
    assert!(rig.installer.expected(&host()).await.is_ok());
    // It says another version: that is a verdict.
    *rig.commands.says.lock().unwrap() = Some("tauminus-guard 0.0.1 protocol 1\n".to_owned());
    let HelperStatus::Unavailable { why, offer, .. } = rig.installer.status(&host()).await else {
        panic!("installed");
    };
    assert_eq!(why, Unavailable::CheckFailed);
    assert!(offer.is_none(), "an install is offered over a file");
}

/// A probe of the host (`uname -sm`, `id -u`) that times out or is refused
/// on a live connection says nothing about the link: the status is Unchecked
/// with Check again, never "not connected", and the next check over the same
/// connection offers the install.
#[tokio::test]
async fn a_probe_that_fails_on_a_live_link_is_unchecked_and_the_next_check_offers_the_install() {
    for (program, error) in [
        ("uname", ExecError::TimedOut),
        ("id", ExecError::TimedOut),
        ("uname", ExecError::Cancelled),
        ("id", ExecError::Spawn("channel refused".to_owned())),
        (
            "uname",
            ExecError::Unreachable("too many active exec channels on this connection".to_owned()),
        ),
    ] {
        let rig = rig();
        *rig.commands.probe_fails.lock().unwrap() = Some((program, error.clone()));
        let HelperStatus::Unavailable {
            why,
            offer: offered,
            remove,
        } = rig.installer.status(&host()).await
        else {
            panic!("installed");
        };
        assert_eq!(why, Unavailable::Unchecked, "{program}: {error:?}");
        assert!(
            offered.is_none(),
            "{program}: an install is offered over a failed probe"
        );
        assert_eq!(remove, None);
        let again = offer(&rig).await;
        assert_eq!(again.host, host(), "{program}: {error:?}");
    }
}

/// A link that could not be taken although its connection is up (the family
/// read over SFTP failed) is Unchecked, and the next check offers the install;
/// a host with no open connection says no link.
#[tokio::test]
async fn a_link_refused_on_a_live_connection_is_unchecked_and_the_next_check_offers_the_install() {
    let rig = rig();
    *rig.links.refuse.lock().unwrap() = Some(Unavailable::Unchecked);
    let HelperStatus::Unavailable {
        why,
        offer: offered,
        remove,
    } = rig.installer.status(&host()).await
    else {
        panic!("installed");
    };
    assert_eq!(why, Unavailable::Unchecked);
    assert!(offered.is_none());
    assert_eq!(remove, None);
    assert_eq!(offer(&rig).await.host, host());
    *rig.links.refuse.lock().unwrap() = Some(Unavailable::NoLink);
    let HelperStatus::Unavailable { why, .. } = rig.installer.status(&host()).await else {
        panic!("installed");
    };
    assert_eq!(why, Unavailable::NoLink);
}

/// A probe that failed after the SSH connection ended is the one failure that
/// says the link is down.
#[tokio::test]
async fn a_probe_that_fails_on_a_closed_connection_says_no_link() {
    for program in ["uname", "id"] {
        let rig = rig();
        rig.hosts.closed.store(true, Ordering::SeqCst);
        *rig.commands.probe_fails.lock().unwrap() = Some((
            program,
            ExecError::Unreachable("connection closed".to_owned()),
        ));
        let HelperStatus::Unavailable { why, offer, .. } = rig.installer.status(&host()).await
        else {
            panic!("installed");
        };
        assert_eq!(why, Unavailable::NoLink, "{program}");
        assert!(offer.is_none());
    }
}

/// A home read or a file session that fails on an open connection (a stalled
/// or refused SFTP channel, an SFTP error) is Unchecked, and the next check
/// over the same connection offers the install. The same failure after the
/// connection ended says no link.
#[tokio::test]
async fn a_file_read_that_fails_on_a_live_link_is_unchecked_and_retries() {
    for home in [true, false] {
        for error in [
            FsError::Disconnected("sftp channel open refused".to_owned()),
            FsError::Io("timed out".to_owned()),
        ] {
            let rig = rig();
            let hosts = &rig.hosts;
            let set = |error: FsError| {
                let slot = if home {
                    &hosts.home_fails
                } else {
                    &hosts.files_fail
                };
                *slot.lock().unwrap() = Some(error);
            };
            set(error.clone());
            let HelperStatus::Unavailable {
                why,
                offer: offered,
                remove,
            } = rig.installer.status(&host()).await
            else {
                panic!("installed");
            };
            assert_eq!(why, Unavailable::Unchecked, "home={home}: {error:?}");
            assert!(offered.is_none());
            assert_eq!(remove, None);
            assert_eq!(offer(&rig).await.host, host(), "home={home}: {error:?}");
            hosts.closed.store(true, Ordering::SeqCst);
            set(error.clone());
            let HelperStatus::Unavailable { why, .. } = rig.installer.status(&host()).await else {
                panic!("installed");
            };
            assert_eq!(why, Unavailable::NoLink, "home={home}: {error:?}");
        }
    }
}

/// `id -u` that answers with something other than a number is an odd answer
/// on a live link: Unchecked, never "not connected".
#[tokio::test]
async fn an_odd_account_answer_is_unchecked() {
    let rig = rig();
    *rig.commands.id_says.lock().unwrap() = Some("nobody\n".to_owned());
    let HelperStatus::Unavailable { why, offer, .. } = rig.installer.status(&host()).await else {
        panic!("installed");
    };
    assert_eq!(why, Unavailable::Unchecked);
    assert!(offer.is_none());
}

/// A policy saved after the helper is published does not undo the install:
/// the final run writes nothing, so the install reports the helper it put in
/// place, closes its record as done and forgets the "none" kept for the host.
#[tokio::test]
async fn a_policy_saved_after_the_publish_still_reports_the_installed_helper() {
    let rig = rig();
    let asked = request(&offer(&rig).await);
    let guard = Arc::clone(&rig.guard);
    rig.fs.state().on_publish = Some(Box::new(move || guard.0.lock().unwrap().revision += 1));
    let outcome = rig.installer.install(asked, Origin::User).await;
    assert!(outcome.installed(), "{outcome:?}");
    assert!(rig.fs.node(&helper_path()).is_some());
    assert_eq!(*rig.locator.forgot.lock().unwrap(), 1);
}
