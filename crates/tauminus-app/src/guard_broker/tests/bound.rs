// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Every change an install makes to the host is bounded: the sweep removes
//! only files with the exact partial name, and nothing at the helper's path
//! is ever moved, replaced or removed. A file there refuses the install
//! before anything is written; one that arrives later stays, the same file,
//! since the publish is a link the host refuses while anything is at the
//! path.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use super::fake_host::{Fault, NOW, Node, Rig, UID, helper_dir, helper_path, host, rig};
use crate::guard_broker::install::{
    HARDLINK, HelperStatus, InstallOffer, InstallOutcome, InstallRequest, Origin, Rejected,
    is_partial_name, new_partial_name, remove_command,
};
use crate::guard_broker::{ExpectedHelper, Unavailable};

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

/// The folders down to the version's, private to the account.
fn folders(rig: &Rig) {
    let version = helper_dir();
    let mut at = super::fake_host::HOME.to_owned();
    for part in version
        .trim_start_matches(super::fake_host::HOME)
        .split('/')
        .filter(|part| !part.is_empty())
    {
        at = format!("{at}/{part}");
        rig.fs.set(
            &at,
            Node::Dir {
                mode: 0o700,
                uid: UID,
            },
        );
    }
}

fn file(bytes: &[u8]) -> Node {
    Node::File {
        bytes: bytes.to_vec(),
        mode: 0o700,
        uid: UID,
    }
}

/// The bytes at the helper's path, and when they last changed.
fn target(rig: &Rig) -> Option<(Vec<u8>, u64)> {
    let path = helper_path();
    let Node::File { bytes, .. } = rig.fs.node(&path)? else {
        panic!("not a file");
    };
    let modified = rig.fs.state().mtimes.get(&path).copied().unwrap_or(NOW);
    Some((bytes, modified))
}

/// The partial was linked to the helper's path.
fn published(rig: &Rig) -> bool {
    rig.fs
        .writes()
        .iter()
        .any(|write| write.starts_with("link ") && write.contains(".partial-"))
}

/// How many times the file at the helper's path was run.
fn runs_of_target(rig: &Rig) -> usize {
    let path = helper_path();
    rig.commands
        .ran
        .lock()
        .unwrap()
        .iter()
        .filter(|argv| argv.len() == 2 && argv[0] == path && argv[1] == "version")
        .count()
}

/// Another desktop installs a working helper at the path.
fn install_elsewhere(rig: &Rig) {
    rig.fs.set(&helper_path(), file(&rig.bytes));
    rig.fs.set_mtime(&helper_path(), NOW - 5);
}

/// The inode and modification time of the file at the helper's path: what a
/// broker running it compares at every heartbeat.
fn broker_id(rig: &Rig) -> Option<(u64, u64)> {
    let inode = rig.fs.inode(&helper_path())?;
    Some((inode, target(rig)?.1))
}

// -- the sweep --

#[test]
fn a_partial_name_is_the_prefix_and_exactly_16_lower_case_hex_digits() {
    for name in [
        "tauminus-guard.partial-0123456789abcdef",
        "tauminus-guard.partial-aaaaaaaaaaaaaaaa",
        "tauminus-guard.partial-0000000000000000",
    ] {
        assert!(is_partial_name(name), "{name}");
    }
    for name in [
        "tauminus-guard.partial-backup",
        "tauminus-guard.partial-",
        "tauminus-guard.partial-0123456789abcde",
        "tauminus-guard.partial-0123456789abcdef0",
        "tauminus-guard.partial-0123456789ABCDEF",
        "tauminus-guard.partial-0123456789abcdeF",
        "tauminus-guard.partial-0123456789abcdef.bak",
        "tauminus-guard.partial-0123456789abcdef~",
        "tauminus-guard.partial-0123456789abcdef/x",
        "tauminus-guard.partial-gggggggggggggggg",
        "tauminus-guard.partial- 123456789abcdef",
        "x-tauminus-guard.partial-0123456789abcdef",
        "tauminus-guard",
    ] {
        assert!(!is_partial_name(name), "{name}");
    }
}

#[test]
fn every_partial_name_an_install_makes_is_one_the_sweep_matches() {
    for nonce in [0, 1, u64::MAX / 2, u64::MAX] {
        let name = new_partial_name(nonce);
        assert!(is_partial_name(&name), "{name}");
    }
}

#[tokio::test]
async fn the_sweep_leaves_every_old_file_whose_name_is_not_exactly_a_partial_name() {
    let rig = rig();
    folders(&rig);
    let version = helper_dir();
    let stale = format!("{version}/tauminus-guard.partial-0123456789abcdef");
    let kept: Vec<String> = [
        "tauminus-guard.partial-backup",
        "tauminus-guard.partial-0123456789abcde",
        "tauminus-guard.partial-0123456789abcdef0",
        "tauminus-guard.partial-0123456789ABCDEF",
        "tauminus-guard.partial-0123456789abcdef.bak",
    ]
    .iter()
    .map(|name| format!("{version}/{name}"))
    .collect();
    for path in kept.iter().chain([&stale]) {
        rig.fs.set(path, file(b"x"));
        rig.fs.set_mtime(path, NOW - 7200);
    }
    let outcome = rig
        .installer
        .install(request(&offer(&rig).await), Origin::User)
        .await;
    assert!(outcome.installed(), "{outcome:?}");
    assert!(rig.fs.node(&stale).is_none(), "a stale partial stays");
    for path in &kept {
        assert!(rig.fs.node(path).is_some(), "{path} was removed");
    }
    // One `rm`, of the stale partial: nothing else was asked of the host.
    let removed: Vec<Vec<String>> = rig
        .commands
        .ran
        .lock()
        .unwrap()
        .iter()
        .filter(|argv| argv.first().is_some_and(|word| word == "rm"))
        .cloned()
        .collect();
    assert_eq!(
        removed,
        [vec![
            "rm".to_owned(),
            "-f".to_owned(),
            "--".to_owned(),
            stale.clone()
        ]]
    );
}

type Hook = Box<dyn FnOnce() + Send>;

/// A hook that runs a whole install from another desktop of the same host,
/// on its own thread and runtime, and keeps its outcome.
fn another_desktop(rig: &Rig, offer: &InstallOffer) -> (Hook, Arc<Mutex<Option<InstallOutcome>>>) {
    let installer = rig.another_installer();
    let asked = request(offer);
    let done = Arc::new(Mutex::new(None));
    let slot = Arc::clone(&done);
    let hook = Box::new(move || {
        let outcome = std::thread::spawn(move || {
            tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap()
                .block_on(installer.install(asked, Origin::User))
        })
        .join()
        .unwrap();
        *slot.lock().unwrap() = Some(outcome);
    });
    (hook, done)
}

// -- a file at the helper's path --

/// A damaged helper of this version at the path.
fn damaged(rig: &Rig) {
    folders(rig);
    rig.fs.set(&helper_path(), file(b"damaged"));
    rig.fs.set_mtime(&helper_path(), NOW - 600);
}

/// The commands that ran other than the probes of the platform and account.
fn commands_past_probes(rig: &Rig) -> Vec<Vec<String>> {
    rig.commands
        .ran
        .lock()
        .unwrap()
        .iter()
        .filter(|argv| argv[0] != "uname" && argv[0] != "id")
        .cloned()
        .collect()
}

/// Status names a file that fails its check, with the step that removes it
/// by hand, and offers no install: nothing an install does replaces it.
#[tokio::test]
async fn a_failed_file_at_the_path_shows_the_manual_step_and_no_install() {
    let rig = rig();
    damaged(&rig);
    match rig.installer.status(&host()).await {
        HelperStatus::Unavailable { why, offer, remove } => {
            assert_eq!(why, Unavailable::CheckFailed);
            assert_eq!(why.action(), None);
            assert!(offer.is_none(), "{offer:?}");
            assert_eq!(remove, Some(helper_path()));
        }
        other @ HelperStatus::Installed { .. } => panic!("{other:?}"),
    }
    // The verdict rests on one run of the file, over the status's lease.
    assert_eq!(runs_of_target(&rig), 1);
    assert_eq!(
        *rig.locator.forgot.lock().unwrap(),
        0,
        "status asked the locator"
    );
    assert_eq!(
        remove_command(&helper_path()),
        format!("rm '{}'", helper_path())
    );
}

/// The case the review raised: a file arrives at the path after the offer
/// (another desktop's install, or a damaged one). The install refuses before
/// anything is written, moved or run, and the file keeps its inode and time.
#[tokio::test]
async fn an_install_with_a_failed_file_at_the_path_refuses_and_changes_nothing() {
    let rig = rig();
    folders(&rig);
    let offer = offer(&rig).await;
    rig.fs.set(&helper_path(), file(b"damaged"));
    rig.fs.set_mtime(&helper_path(), NOW - 600);
    let before = broker_id(&rig);
    let ran = commands_past_probes(&rig).len();
    let outcome = rig.installer.install(request(&offer), Origin::User).await;
    assert_eq!(outcome, InstallOutcome::Rejected(Rejected::TargetChanged));
    assert!(
        outcome.message().contains("left as it is"),
        "{}",
        outcome.message()
    );
    assert_eq!(broker_id(&rig), before);
    assert_eq!(target(&rig).unwrap().0, b"damaged");
    assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
    assert_eq!(
        commands_past_probes(&rig).len(),
        ran,
        "the install ran a command"
    );
    assert!(
        rig.records.begun.lock().unwrap().is_empty(),
        "a consent was stored"
    );
}

/// The same with a request no offer gave: the look at the path comes before
/// the digest, so the refusal is the same.
#[tokio::test]
async fn any_request_with_a_file_at_the_path_refuses_before_its_digest() {
    let rig = rig();
    damaged(&rig);
    let before = broker_id(&rig);
    let outcome = rig
        .installer
        .install(
            InstallRequest {
                host: host(),
                digest: "0".repeat(64),
                confirm_name: None,
            },
            Origin::User,
        )
        .await;
    assert_eq!(outcome, InstallOutcome::Rejected(Rejected::TargetChanged));
    assert_eq!(broker_id(&rig), before);
    assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
}

/// Once the user removed the file, Install is the ordinary create.
#[tokio::test]
async fn once_the_path_is_empty_the_install_creates_the_helper() {
    let rig = rig();
    damaged(&rig);
    rig.fs.state().remove(&helper_path());
    let outcome = rig
        .installer
        .install(request(&offer(&rig).await), Origin::User)
        .await;
    assert!(outcome.installed(), "{outcome:?}");
    assert!(published(&rig), "{:?}", rig.fs.writes());
    assert_eq!(target(&rig).unwrap().0, rig.bytes);
}

/// A working helper installed by another desktop after the offer: the
/// confirmed offer leaves it, the verdict a broker uses stays, and status
/// shows it installed.
/// The case the review raised: desktop A keeps "no helper" from its offer,
/// desktop B installs a working one, and A confirms the stale offer. The
/// install leaves B's file, drops the kept verdict, and the refresh reports
/// the helper installed with no removal step.
#[tokio::test]
async fn a_stale_offer_confirmed_after_a_working_helper_was_installed_leaves_it() {
    let rig = rig();
    folders(&rig);
    rig.locator.keeps.store(true, Ordering::SeqCst);
    let offer = offer(&rig).await;
    // A's broker looked and keeps its absence.
    let _ = crate::ports::HelperLocator::locate(
        rig.locator.as_ref(),
        &tauminus_domain::HostRef::Saved(host()),
    )
    .await;
    assert!(rig.locator.keeps_a_verdict(), "A keeps its absence");
    install_elsewhere(&rig);
    *rig.locator.path.lock().unwrap() = Some(helper_path());
    let before = broker_id(&rig);
    let outcome = rig.installer.install(request(&offer), Origin::User).await;
    assert_eq!(outcome, InstallOutcome::Rejected(Rejected::TargetChanged));
    assert_eq!(broker_id(&rig), before, "the working helper changed");
    assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
    assert_eq!(runs_of_target(&rig), 0);
    assert!(!rig.locator.keeps_a_verdict(), "the kept absence stayed");
    assert_eq!(
        rig.installer.status(&host()).await,
        HelperStatus::Installed {
            path: helper_path(),
            version: super::fake_host::VERSION.to_owned(),
        }
    );
}

/// A kept "no helper" of the locator never reaches the status: it runs the
/// file at the path over its own lease, and reports the working helper
/// another desktop installed. No removal step.
#[tokio::test]
async fn a_kept_absence_contradicted_by_a_file_is_verified_again_and_never_told_to_remove() {
    let rig = rig();
    folders(&rig);
    rig.locator.keeps.store(true, Ordering::SeqCst);
    let _ = offer(&rig).await;
    install_elsewhere(&rig);
    *rig.locator.path.lock().unwrap() = Some(helper_path());
    let status = rig.installer.status(&host()).await;
    assert_eq!(
        status,
        HelperStatus::Installed {
            path: helper_path(),
            version: super::fake_host::VERSION.to_owned(),
        }
    );
    assert_eq!(*rig.locator.forgot.lock().unwrap(), 0);
    // The launch gate shares the diagnosis.
    assert!(rig.installer.expected(&host()).await.is_ok());
}

/// A verification of the file at the path that cannot finish (a timeout, an
/// exec or transport error) is no verdict: the status says unchecked, offers
/// Check again, and names no removal.
#[tokio::test]
async fn an_inconclusive_verification_of_a_file_is_unchecked_with_no_removal() {
    let rig = rig();
    damaged(&rig);
    // Its `version` run does not finish.
    *rig.commands.unreachable.lock().unwrap() = Some(helper_path());
    assert_eq!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable {
            why: Unavailable::Unchecked,
            offer: None,
            remove: None,
        }
    );
    // Nothing written.
    assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
}

/// A file that changes between the look and its verification was not the
/// file verified: unchecked, with no removal.
#[tokio::test]
async fn a_file_changed_while_it_was_verified_is_unchecked_with_no_removal() {
    let rig = rig();
    damaged(&rig);
    let fs = rig.fs.clone();
    // The status looks at the path, verifies, then looks again.
    rig.fs.on_nth_lstat(
        &helper_path(),
        2,
        Box::new(move || {
            fs.set(&helper_path(), file(b"another"));
            fs.set_mtime(&helper_path(), NOW - 1);
        }),
    );
    assert_eq!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable {
            why: Unavailable::Unchecked,
            offer: None,
            remove: None,
        }
    );
}

/// What a status shows for a file at the helper's path that no look ruled out.
fn unchecked() -> HelperStatus {
    HelperStatus::Unavailable {
        why: Unavailable::Unchecked,
        offer: None,
        remove: None,
    }
}

/// An intact helper at the path, of the bytes this app installs.
fn intact(rig: &Rig) {
    folders(rig);
    rig.fs.set(
        &helper_path(),
        Node::File {
            bytes: rig.bytes.clone(),
            mode: 0o700,
            uid: UID,
        },
    );
}

/// The review's case, as the status sees it: an intact helper on a server
/// that leaves the modification time out. The status runs `version` over its
/// lease and says installed. A run that does not finish is unchecked. A run
/// that fails is a removal only where both looks report the modification
/// time: without it the second look cannot tell the same file, so unchecked.
#[tokio::test]
async fn an_intact_helper_with_no_modification_time_is_installed_or_unchecked_never_removed() {
    let rig = rig();
    intact(&rig);
    rig.fs.state().unreported.insert((helper_path(), "mtime"));
    assert_eq!(
        rig.installer.status(&host()).await,
        HelperStatus::Installed {
            path: helper_path(),
            version: super::fake_host::VERSION.to_owned(),
        }
    );
    assert_eq!(runs_of_target(&rig), 1);
    *rig.commands.unreachable.lock().unwrap() = Some(helper_path());
    assert_eq!(rig.installer.status(&host()).await, unchecked());
    *rig.commands.unreachable.lock().unwrap() = None;
    *rig.commands.says.lock().unwrap() = Some("tauminus-guard 9.9.9 protocol 1\n".to_owned());
    assert_eq!(rig.installer.status(&host()).await, unchecked());
    // The same failing run where the server reports the time: removal.
    rig.fs.state().unreported.clear();
    assert_eq!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable {
            why: Unavailable::CheckFailed,
            offer: None,
            remove: Some(helper_path()),
        }
    );
}

/// The review's retarget: status starts on host A and the saved entry is
/// pointed at host B while the status looks at the helper's path. Every read
/// and run stays on A's lease, so B is asked nothing. The saved login is read
/// again before the status returns: it is no longer A's, so the verdict is
/// unchecked with no removal, whichever of the two has the broken file.
/// Advice about A's file, followed on B, would remove B's working helper.
#[tokio::test]
async fn a_host_retargeted_during_status_is_never_asked_and_gets_no_advice() {
    for broken_on_a in [false, true] {
        let rig = rig();
        if broken_on_a {
            damaged(&rig);
        } else {
            intact(&rig);
        }
        let other = super::fake_host::FakeFs::with_home();
        let mut at = super::fake_host::HOME.to_owned();
        for part in helper_dir()
            .trim_start_matches(super::fake_host::HOME)
            .split('/')
            .filter(|part| !part.is_empty())
        {
            at = format!("{at}/{part}");
            other.set(
                &at,
                Node::Dir {
                    mode: 0o700,
                    uid: UID,
                },
            );
        }
        let replacement = super::fake_host::server(&other, "login-b");
        if broken_on_a {
            other.set(&helper_path(), file(&rig.bytes));
        } else {
            other.set(&helper_path(), file(b"broken"));
        }
        *replacement.commands.working.lock().unwrap() = Some(rig.bytes.clone());
        let commands = Arc::clone(&replacement.commands);
        let links = Arc::clone(&rig.links);
        let bindings = Arc::clone(&rig.bindings);
        rig.fs.state().on_lstat = Some((
            helper_path(),
            Box::new(move || {
                *bindings.0.lock().unwrap() = "login-b".to_owned();
                links.reach(replacement);
            }),
        ));
        let checked = rig.installer.checked_status(&host()).await;
        assert_eq!(checked.status, unchecked(), "broken on A: {broken_on_a}");
        // The status names the login it read, A's, so a view that now shows
        // B drops it.
        let login = checked.login.expect("no login");
        assert_eq!(login.binding, "login-a");
        assert_eq!(login.endpoint, "dev@login-a.example:22");
        assert!(
            commands.ran.lock().unwrap().is_empty(),
            "B was asked: {:?}",
            commands.ran.lock().unwrap()
        );
        assert!(other.writes().is_empty(), "{:?}", other.writes());
        assert_eq!(runs_of_target(&rig), 1, "A's file was not run on A");
        assert_eq!(
            *rig.locator.forgot.lock().unwrap(),
            0,
            "status asked the locator"
        );
    }
}

/// The same retarget seen by the launch gate: no verdict about A is given
/// for a host that now resolves to B.
#[tokio::test]
async fn a_host_retargeted_during_the_launch_check_is_unchecked() {
    let rig = rig();
    intact(&rig);
    let replacement = super::fake_host::server(&rig.fs, "login-b");
    let links = Arc::clone(&rig.links);
    let bindings = Arc::clone(&rig.bindings);
    rig.fs.state().on_lstat = Some((
        helper_path(),
        Box::new(move || {
            *bindings.0.lock().unwrap() = "login-b".to_owned();
            links.reach(replacement);
        }),
    ));
    assert_eq!(
        rig.installer.expected(&host()).await.unwrap_err(),
        Unavailable::Unchecked
    );
}

/// A status on a host that keeps its login names that login and keeps its
/// advice: the removal of a broken file, with the endpoint it applies to.
#[tokio::test]
async fn a_status_names_the_login_it_read() {
    let rig = rig();
    damaged(&rig);
    let checked = rig.installer.checked_status(&host()).await;
    assert_eq!(
        checked.status,
        HelperStatus::Unavailable {
            why: Unavailable::CheckFailed,
            offer: None,
            remove: Some(helper_path()),
        }
    );
    assert_eq!(
        checked.login,
        Some(crate::guard_broker::CheckedLogin {
            binding: "login-a".to_owned(),
            endpoint: "dev@login-a.example:22".to_owned(),
            via: vec!["jump@login-a.bastion:22".to_owned()],
        })
    );
}

/// The host's current login is read without a link, and it is the one a
/// status read now names: after a retarget it is the new login.
#[tokio::test]
async fn the_current_login_is_the_one_a_status_reads_now() {
    let rig = rig();
    damaged(&rig);
    let given = *rig.links.given.lock().unwrap();
    let current = rig.installer.current_login(&host()).await;
    assert_eq!(*rig.links.given.lock().unwrap(), given, "a link was taken");
    let checked = rig.installer.checked_status(&host()).await;
    assert_eq!(current, checked.login);
    rig.links
        .reach(super::fake_host::server(&rig.fs, "login-b"));
    let moved = rig
        .installer
        .current_login(&host())
        .await
        .expect("no login");
    assert_eq!(moved.binding, "login-b");
    assert_eq!(moved.via, ["jump@login-b.bastion:22"]);
}

/// A login is named by its whole route: the same destination through
/// another jump host, as another user, or with another identity is another
/// binding, and the endpoint and route name what the login reaches.
#[test]
fn a_login_binding_covers_the_route_the_user_and_the_identity() {
    use tauminus_domain::{
        AuthOptions, Endpoint, HostId, HostName, IdentityId, Route, SshTarget, UserName,
    };
    let hop = |user: &str, host: &str| {
        Endpoint::new(
            UserName::parse(user).unwrap(),
            HostName::parse(host).unwrap(),
            22,
        )
        .unwrap()
    };
    let login = |user: &str, jump: &str, identity: Option<&str>| {
        crate::Login::new(
            HostId::parse("db").unwrap(),
            SshTarget::new(
                hop(user, "10.0.0.5"),
                vec![hop("jump", jump)],
                Route::Direct,
                AuthOptions::default(),
            )
            .unwrap(),
            identity.map(|id| IdentityId::parse(id).unwrap()),
            Arc::default(),
        )
    };
    let named = |l: &crate::Login| crate::guard_broker::CheckedLogin::of(l);
    let a = named(&login("ops", "bastion-a", None));
    assert_eq!(a.endpoint, "ops@10.0.0.5:22");
    assert_eq!(a.via, ["jump@bastion-a:22"]);
    assert_eq!(a, named(&login("ops", "bastion-a", None)), "not stable");
    let b = named(&login("ops", "bastion-b", None));
    assert_eq!(b.endpoint, a.endpoint);
    assert_ne!(b.binding, a.binding, "another jump host");
    let deploy = named(&login("deploy", "bastion-a", None));
    assert_eq!(deploy.endpoint, "deploy@10.0.0.5:22");
    assert_ne!(deploy.binding, a.binding, "another user");
    let keyed = named(&login("ops", "bastion-a", Some("ops-key")));
    assert_ne!(keyed.binding, a.binding, "another identity");
}

/// A folder on the way is unsafe only by what the server reported: owner,
/// mode or permissions (so the type too) left out of an otherwise fitting
/// folder is unchecked, with Check again and nothing to remove; a folder of
/// another owner is unsafe.
#[tokio::test]
async fn a_folder_attribute_left_out_is_unchecked_and_only_a_reported_one_is_unsafe() {
    let folder = super::fake_host::HOME.to_owned() + "/.local/share";
    for field in ["uid", "mode", "perms"] {
        let rig = rig();
        intact(&rig);
        rig.fs.state().unreported.insert((folder.clone(), field));
        assert_eq!(rig.installer.status(&host()).await, unchecked(), "{field}");
        assert_eq!(runs_of_target(&rig), 0, "{field}: the file was run");
        assert_eq!(
            rig.installer.expected(&host()).await.unwrap_err(),
            Unavailable::Unchecked,
            "{field}"
        );
    }
    // Left out of the home, which every check starts from.
    let rig = rig();
    intact(&rig);
    rig.fs
        .state()
        .unreported
        .insert((super::fake_host::HOME.to_owned(), "uid"));
    assert_eq!(rig.installer.status(&host()).await, unchecked());

    let rig = self::rig();
    intact(&rig);
    rig.fs.set(
        &folder,
        Node::Dir {
            mode: 0o700,
            uid: UID + 1,
        },
    );
    // Another owner is unsafe even with the mode left out.
    rig.fs.state().unreported.insert((folder.clone(), "mode"));
    assert_eq!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable {
            why: Unavailable::UnsafeFolder,
            offer: None,
            remove: None,
        }
    );
}

/// An install is refused as unsafe only by a reported attribute too: a
/// folder whose owner the server left out stops it as a failed step, which
/// the user retries.
#[tokio::test]
async fn an_install_over_a_folder_with_its_owner_left_out_fails_the_step_and_is_not_unsafe() {
    for field in ["uid", "perms"] {
        let rig = rig();
        folders(&rig);
        let asked = request(&offer(&rig).await);
        rig.fs
            .state()
            .unreported
            .insert((super::fake_host::HOME.to_owned() + "/.local", field));
        assert_eq!(
            rig.installer.install(asked, Origin::User).await,
            InstallOutcome::Failed(crate::guard_broker::install::FailedAt::Folder),
            "{field}"
        );
        assert!(rig.fs.writes().is_empty(), "{field}: {:?}", rig.fs.writes());
    }
}

/// The two looks at the path show the same file only when both report every
/// attribute that tells it: one left out by either look is unknown, never
/// equal, and the status is unchecked with no removal though the locator
/// ruled the file out.
#[tokio::test]
async fn a_file_attribute_left_out_by_either_look_is_unchecked_with_no_removal() {
    for field in ["mtime", "size", "mode", "uid", "perms"] {
        for nth in [1, 2] {
            let rig = rig();
            damaged(&rig);
            if nth == 1 {
                rig.fs.state().unreported.insert((helper_path(), field));
            } else {
                let fs = rig.fs.clone();
                rig.fs.on_nth_lstat(
                    &helper_path(),
                    2,
                    Box::new(move || {
                        fs.state().unreported.insert((helper_path(), field));
                    }),
                );
            }
            assert_eq!(
                rig.installer.status(&host()).await,
                unchecked(),
                "{field} left out by look {nth}"
            );
        }
    }
}

/// Two desktops create the helper where nothing is: both pass their last
/// look, and the host links only one. The other's file stays, the same one.
#[tokio::test]
async fn two_installs_on_an_empty_path_publish_exactly_one_helper() {
    let rig = rig();
    folders(&rig);
    let offer = offer(&rig).await;
    let (b, b_done) = another_desktop(&rig, &offer);
    let fs = rig.fs.clone();
    let after_b = Arc::new(Mutex::new(None));
    let seen = Arc::clone(&after_b);
    // Looks at the path: when the install starts, then the link's own look:
    // B runs between A's last look and A's link.
    rig.fs.on_nth_lstat(
        &helper_path(),
        2,
        Box::new(move || {
            b();
            *seen.lock().unwrap() = fs.inode(&helper_path());
        }),
    );
    let outcome = rig.installer.install(request(&offer), Origin::User).await;
    assert!(b_done.lock().unwrap().as_ref().unwrap().installed());
    assert_eq!(outcome, InstallOutcome::Rejected(Rejected::TargetChanged));
    let held = after_b.lock().unwrap().expect("B published nothing");
    assert_eq!(rig.fs.inode(&helper_path()), Some(held));
    assert_eq!(target(&rig).unwrap().0, rig.bytes);
    let writes = rig.fs.writes();
    assert_eq!(
        writes
            .iter()
            .filter(|write| write.starts_with("link ") && write.contains(".partial-"))
            .count(),
        1,
        "{writes:?}"
    );
    assert!(rig.fs.partials().is_empty(), "{:?}", rig.fs.partials());
}

// -- a server without hardlink@openssh.com --

/// Status names the missing extension and offers no install, as for a
/// noexec mount: checking again cannot offer the same doomed install.
#[tokio::test]
async fn a_server_without_hardlink_is_an_unsupported_host_with_no_offer() {
    let rig = rig();
    rig.fs.state().faults.insert(Fault::NoHardlink);
    match rig.installer.status(&host()).await {
        HelperStatus::Unavailable { why, offer, remove } => {
            assert_eq!(
                why,
                Unavailable::PublishUnsupported {
                    extension: HARDLINK
                }
            );
            assert_eq!(why.action(), None);
            assert!(offer.is_none() && remove.is_none());
            let message = why.message();
            assert!(
                message.contains(HARDLINK) && message.contains("OpenSSH 5.7"),
                "{message}"
            );
        }
        other @ HelperStatus::Installed { .. } => panic!("{other:?}"),
    }
}

/// The session changed between the offer and the install: the install names
/// the extension, removes its partial, publishes nothing, and the next look
/// reports the host as unsupported.
#[tokio::test]
async fn an_install_on_a_server_without_hardlink_names_it_and_removes_its_partial() {
    let rig = rig();
    folders(&rig);
    let offer = offer(&rig).await;
    rig.fs.state().faults.insert(Fault::NoHardlink);
    let outcome = rig.installer.install(request(&offer), Origin::User).await;
    assert_eq!(
        outcome,
        InstallOutcome::PublishUnsupported {
            extension: HARDLINK
        }
    );
    let message = outcome.message();
    assert!(
        message.contains(HARDLINK)
            && message.contains("OpenSSH 5.7")
            && message.contains("The partial file was removed"),
        "{message}"
    );
    assert!(target(&rig).is_none());
    assert!(!published(&rig), "{:?}", rig.fs.writes());
    assert!(rig.fs.partials().is_empty(), "{:?}", rig.fs.partials());
    assert!(matches!(
        rig.installer.status(&host()).await,
        HelperStatus::Unavailable {
            why: Unavailable::PublishUnsupported { .. },
            offer: None,
            ..
        }
    ));
}

/// When the partial cannot be removed either, the install names it and keeps
/// the cause.
#[tokio::test]
async fn a_partial_left_by_a_server_without_hardlink_is_named() {
    let rig = rig();
    folders(&rig);
    let offer = offer(&rig).await;
    {
        let mut state = rig.fs.state();
        state.faults.insert(Fault::NoHardlink);
        state.faults.insert(Fault::Discard);
    }
    let outcome = rig.installer.install(request(&offer), Origin::User).await;
    let InstallOutcome::Left { path, cause } = &outcome else {
        panic!("{outcome:?}");
    };
    assert_eq!(rig.fs.partials(), std::slice::from_ref(path));
    assert_eq!(
        **cause,
        InstallOutcome::PublishUnsupported {
            extension: HARDLINK
        }
    );
    assert!(target(&rig).is_none());
}

/// The offer saw nothing at the path; a working helper appears after the
/// consent. The install that would create the file leaves it.
#[tokio::test]
async fn a_file_that_appears_where_the_offer_saw_none_is_left_and_not_run() {
    let rig = rig();
    let offer = offer(&rig).await;
    assert!(
        !offer
            .steps
            .iter()
            .any(|step| step.action.starts_with("posix-rename")),
        "{:#?}",
        offer.steps
    );
    let fs = rig.fs.clone();
    let bytes = rig.bytes.clone();
    *rig.records.on_begin.lock().unwrap() = Some(Box::new(move || {
        fs.set(&helper_path(), file(&bytes));
        fs.set_mtime(&helper_path(), NOW - 5);
    }));
    let outcome = rig.installer.install(request(&offer), Origin::User).await;
    assert_eq!(outcome, InstallOutcome::Rejected(Rejected::TargetChanged));
    assert_eq!(target(&rig), Some((rig.bytes.clone(), NOW - 5)));
    assert!(!published(&rig), "{:?}", rig.fs.writes());
    assert_eq!(runs_of_target(&rig), 0);
}
