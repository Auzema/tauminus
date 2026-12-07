// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Every way an install ends drops the locator's kept verdict of the host:
//! one test per return of `HelperInstaller::install`. A verdict kept from
//! before the install (no helper, before another desktop put one there) must
//! not decide the status that follows.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use tauminus_domain::OsFamily;
use tokio::sync::Notify;

use super::fake_host::{Fault, NOW, Node, Rig, UID, helper_path, host, rig};
use crate::guard_broker::Unavailable;
use crate::guard_broker::install::{
    FailedAt, HelperStatus, InstallOffer, InstallOutcome, InstallRequest, Origin, Rejected,
};

/// An offer made while the locator keeps its "no helper" verdict, from a
/// look of its own (a broker's): status never asks the locator.
async fn kept_offer(rig: &Rig) -> InstallOffer {
    rig.locator.keeps.store(true, Ordering::SeqCst);
    let offer = match rig.installer.status(&host()).await {
        HelperStatus::Unavailable {
            offer: Some(offer), ..
        } => *offer,
        other => panic!("no offer: {other:?}"),
    };
    let _ = crate::ports::HelperLocator::locate(
        rig.locator.as_ref(),
        &tauminus_domain::HostRef::Saved(host()),
    )
    .await;
    assert!(rig.locator.keeps_a_verdict());
    offer
}

fn request(offer: &InstallOffer) -> InstallRequest {
    InstallRequest {
        host: offer.host.clone(),
        digest: offer.digest.clone(),
        confirm_name: None,
    }
}

/// Makes the offer, sets the fault, installs: the outcome must be `ends` and
/// the kept verdict gone, forgotten once by the install.
async fn ends_and_forgets(setup: fn(&Rig), edit: fn(&mut InstallRequest), ends: InstallOutcome) {
    let rig = rig();
    let mut asked = request(&kept_offer(&rig).await);
    edit(&mut asked);
    setup(&rig);
    let before = *rig.locator.forgot.lock().unwrap();
    let outcome = rig.installer.install(asked, Origin::User).await;
    assert_eq!(outcome, ends);
    assert_eq!(*rig.locator.forgot.lock().unwrap(), before + 1);
    assert!(!rig.locator.keeps_a_verdict(), "the kept verdict stayed");
}

fn same(_: &mut InstallRequest) {}

fn nothing(_: &Rig) {}

fn a_file_at_the_path(rig: &Rig) {
    rig.fs.set(
        &helper_path(),
        Node::File {
            bytes: rig.bytes.clone(),
            mode: 0o700,
            uid: UID,
        },
    );
    rig.fs.set_mtime(&helper_path(), NOW - 5);
}

#[tokio::test]
async fn an_install_that_cannot_see_the_host_forgets() {
    ends_and_forgets(
        |rig| *rig.hosts.family.lock().unwrap() = OsFamily::Windows,
        same,
        InstallOutcome::Rejected(Rejected::Unavailable(Unavailable::WindowsHost)),
    )
    .await;
}

#[tokio::test]
async fn an_install_that_finds_a_file_at_the_path_forgets() {
    ends_and_forgets(
        a_file_at_the_path,
        same,
        InstallOutcome::Rejected(Rejected::TargetChanged),
    )
    .await;
}

#[tokio::test]
async fn an_install_whose_look_at_the_path_fails_forgets() {
    ends_and_forgets(
        |rig| rig.fs.drop_looks(&helper_path(), 1),
        same,
        InstallOutcome::Rejected(Rejected::Unavailable(Unavailable::Unchecked)),
    )
    .await;
}

#[tokio::test]
async fn an_install_that_cannot_read_the_guard_forgets() {
    ends_and_forgets(
        |rig| rig.guard.1.store(true, Ordering::SeqCst),
        same,
        InstallOutcome::Rejected(Rejected::Unavailable(Unavailable::NoPolicy)),
    )
    .await;
}

#[tokio::test]
async fn an_install_whose_digest_differs_forgets() {
    ends_and_forgets(
        nothing,
        |asked| asked.digest = "0".repeat(64),
        InstallOutcome::Rejected(Rejected::Differs),
    )
    .await;
}

#[tokio::test]
async fn an_install_without_the_typed_name_forgets() {
    ends_and_forgets(
        |rig| rig.guard.0.lock().unwrap().confirm_name = Some("web".to_owned()),
        same,
        InstallOutcome::Rejected(Rejected::Name),
    )
    .await;
}

#[tokio::test]
async fn an_install_of_a_host_retargeted_before_the_consent_forgets() {
    ends_and_forgets(
        |rig| *rig.bindings.0.lock().unwrap() = "login-b".to_owned(),
        same,
        InstallOutcome::Rejected(Rejected::Differs),
    )
    .await;
}

#[tokio::test]
async fn an_install_of_a_host_retargeted_after_the_consent_forgets() {
    ends_and_forgets(
        |rig| {
            let bindings = Arc::clone(&rig.bindings);
            *rig.records.on_begin.lock().unwrap() = Some(Box::new(move || {
                *bindings.0.lock().unwrap() = "login-b".to_owned();
            }));
        },
        same,
        InstallOutcome::Rejected(Rejected::Differs),
    )
    .await;
}

#[tokio::test]
async fn an_install_stopped_by_a_policy_save_forgets() {
    ends_and_forgets(
        |rig| {
            let guard = Arc::clone(&rig.guard);
            // The second look at the path is the publish's, under the fence.
            rig.fs.on_nth_lstat(
                &helper_path(),
                2,
                Box::new(move || guard.0.lock().unwrap().revision += 1),
            );
        },
        same,
        InstallOutcome::Rejected(Rejected::PolicyChanged),
    )
    .await;
}

#[tokio::test]
async fn an_install_whose_upload_drops_forgets() {
    ends_and_forgets(
        |rig| {
            rig.fs.state().faults.insert(Fault::Write);
        },
        same,
        InstallOutcome::Failed(FailedAt::Upload),
    )
    .await;
}

#[tokio::test]
async fn an_install_whose_upload_is_corrupted_forgets() {
    ends_and_forgets(
        |rig| {
            rig.fs.state().faults.insert(Fault::CorruptRead);
        },
        same,
        InstallOutcome::Corrupted,
    )
    .await;
}

#[tokio::test]
async fn an_install_whose_partial_fails_its_check_forgets() {
    ends_and_forgets(
        |rig| {
            *rig.commands.says.lock().unwrap() =
                Some("tauminus-guard 9.9.9 protocol 1\n".to_owned());
        },
        same,
        InstallOutcome::CheckFailed,
    )
    .await;
}

#[tokio::test]
async fn an_install_on_a_noexec_home_forgets() {
    ends_and_forgets(
        |rig| {
            *rig.commands.refuse.lock().unwrap() = Some((126, "sh: Permission denied".to_owned()));
        },
        same,
        InstallOutcome::NoExec,
    )
    .await;
}

#[tokio::test]
async fn an_install_on_a_server_without_hardlink_forgets() {
    ends_and_forgets(
        |rig| {
            rig.fs.state().faults.insert(Fault::NoHardlink);
        },
        same,
        InstallOutcome::PublishUnsupported {
            extension: "hardlink@openssh.com",
        },
    )
    .await;
}

#[tokio::test]
async fn an_install_whose_link_finds_a_file_forgets() {
    ends_and_forgets(
        |rig| {
            let fs = rig.fs.clone();
            let bytes = rig.bytes.clone();
            rig.fs.on_nth_lstat(
                &helper_path(),
                2,
                Box::new(move || {
                    fs.set(
                        &helper_path(),
                        Node::File {
                            bytes,
                            mode: 0o700,
                            uid: UID,
                        },
                    );
                }),
            );
        },
        same,
        InstallOutcome::Rejected(Rejected::TargetChanged),
    )
    .await;
}

#[tokio::test]
async fn an_install_whose_link_fails_forgets() {
    ends_and_forgets(
        |rig| {
            rig.fs.state().faults.insert(Fault::Publish);
        },
        same,
        InstallOutcome::Failed(FailedAt::Publish),
    )
    .await;
}

#[tokio::test]
async fn an_install_whose_cleanup_fails_forgets() {
    let rig = rig();
    let asked = request(&kept_offer(&rig).await);
    rig.fs.state().faults.insert(Fault::CorruptRead);
    rig.fs.state().faults.insert(Fault::Discard);
    let outcome = rig.installer.install(asked, Origin::User).await;
    assert!(
        matches!(&outcome, InstallOutcome::Left { cause, .. } if **cause == InstallOutcome::Corrupted),
        "{outcome:?}"
    );
    assert_eq!(*rig.locator.forgot.lock().unwrap(), 1);
    assert!(!rig.locator.keeps_a_verdict());
}

#[tokio::test]
async fn an_install_that_succeeds_forgets() {
    let rig = rig();
    let asked = request(&kept_offer(&rig).await);
    let outcome = rig.installer.install(asked, Origin::User).await;
    assert!(outcome.installed(), "{outcome:?}");
    assert_eq!(*rig.locator.forgot.lock().unwrap(), 1);
    assert!(!rig.locator.keeps_a_verdict());
}

#[tokio::test]
async fn an_install_refused_while_another_runs_forgets() {
    let rig = rig();
    let asked = request(&kept_offer(&rig).await);
    let gate = Arc::new(Notify::new());
    *rig.records.gate.lock().unwrap() = Some(Arc::clone(&gate));
    let first = {
        let installer = Arc::clone(&rig.installer);
        let asked = asked.clone();
        tokio::spawn(async move { installer.install(asked, Origin::User).await })
    };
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
    assert_eq!(*rig.locator.forgot.lock().unwrap(), 1);
    gate.notify_one();
    assert!(first.await.unwrap().installed());
    assert_eq!(*rig.locator.forgot.lock().unwrap(), 2);
}

/// An install dropped by its caller mid-way (the dialog closed, the app
/// shutting down) forgets too: the guard runs on drop.
#[tokio::test]
async fn an_install_dropped_mid_way_forgets() {
    let rig = rig();
    let asked = request(&kept_offer(&rig).await);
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
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(*rig.locator.forgot.lock().unwrap(), 1);
    assert!(!rig.locator.keeps_a_verdict());
}
