// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The steps an install offer shows are the ones the install takes: what the
//! in-memory host saw run, in order, matches the offer's list step for step.

use super::fake_host::{
    HOME, NOW, Node, Rig, UID, VERSION, dir, helper_dir, helper_path, host, rig,
};
use crate::guard_broker::install::{
    HelperStatus, InstallOffer, InstallRequest, Origin, Plan, offer_digest,
};
use crate::guard_broker::ports::hex;
use crate::ports::{HostAction, Transport};
use sha2::{Digest, Sha256};

async fn offer(rig: &Rig) -> InstallOffer {
    match rig.installer.status(&host()).await {
        HelperStatus::Unavailable {
            offer: Some(offer), ..
        } => *offer,
        other => panic!("no offer: {other:?}"),
    }
}

/// The partial file's name with its digits as the steps shown spell them.
fn shown(path: &str, digits: &str) -> String {
    match path.rsplit_once(".partial-") {
        Some((stem, _)) => format!("{stem}.partial-{digits}"),
        None => path.to_owned(),
    }
}

/// What the host saw from the consent on, in the words of the steps shown:
/// the in-memory host logs each request and command as it runs it.
fn executed(rig: &Rig) -> Vec<HostAction> {
    let log = rig.log.lock().unwrap().clone();
    let start = log
        .iter()
        .position(|line| line == "record:begin")
        .expect("no consent record");
    let sha = hex(&Sha256::digest(&rig.bytes));
    let new = |path: &str| shown(path, "<16 random hex>");
    let mut done = Vec::new();
    for line in &log[start + 1..] {
        let Some(line) = line.strip_prefix("fs:") else {
            panic!("an action the steps do not name: {line}");
        };
        let (verb, rest) = line.split_once(' ').unwrap();
        let sftp = |action: String| HostAction::new(Transport::Sftp, action);
        let exec = |action: String| HostAction::new(Transport::Exec, action);
        match verb {
            "mkdir" => done.push(sftp(format!("mkdir {rest}, mode 0700"))),
            "exec" if rest.starts_with("rm ") => done.push(exec(shown(rest, "<16 hex>"))),
            "exec" if rest.starts_with("check ") => done.push(exec(rest.to_owned())),
            "exec" => done.push(exec(format!("{} version", new(rest)))),
            "write" => {
                let (path, size) = rest.rsplit_once(' ').unwrap();
                done.push(sftp(format!("create {}, exclusive, mode 0600", new(path))));
                done.push(sftp(format!("write {size} bytes to {}", new(path))));
            }
            "chmod" => done.push(sftp(format!(
                "chmod 0700 {}, through its open handle",
                new(rest)
            ))),
            "close" => done.push(sftp(format!("close {}", new(rest)))),
            "read" => done.push(sftp(format!(
                "read {} back and compare its SHA-256 with sha256:{sha}",
                new(rest)
            ))),
            "link" => {
                let (from, to) = rest.split_once(' ').unwrap();
                done.push(sftp(format!("hardlink@openssh.com {} {to}", new(from))));
            }
            "unlink" | "discard" => done.push(sftp(format!("remove {}", new(rest)))),
            // The `rm` above, said again by the host as the file it removed.
            "sweep" => {}
            _ => panic!("an action the steps do not name: {line}"),
        }
    }
    done
}

/// How many times each step ran, when `done` is `steps` in order: a step
/// with no case runs once, a step with a case any number of times. Panics
/// with both lists otherwise. O(steps + done).
fn runs(steps: &[HostAction], done: &[HostAction]) -> Vec<usize> {
    let mut at = 0;
    let mut counts = Vec::with_capacity(steps.len());
    for step in steps {
        let mut count = 0;
        // What ran has no case: the transport and the action are compared.
        while done
            .get(at)
            .is_some_and(|ran| ran.transport == step.transport && ran.action == step.action)
            && (step.when.is_some() || count == 0)
        {
            at += 1;
            count += 1;
        }
        assert!(
            count > 0 || step.when.is_some(),
            "step {} did not run where the offer put it:\nshown {steps:#?}\nran {done:#?}",
            step.line()
        );
        counts.push(count);
    }
    assert_eq!(
        at,
        done.len(),
        "the install ran what the offer did not show:\nshown {steps:#?}\nran {done:#?}"
    );
    counts
}

/// Installs with what the user saw and returns how many times each step ran.
async fn install(rig: &Rig) -> (InstallOffer, Vec<usize>) {
    let offer = offer(rig).await;
    let outcome = rig
        .installer
        .install(
            InstallRequest {
                host: offer.host.clone(),
                digest: offer.digest.clone(),
                confirm_name: None,
            },
            Origin::User,
        )
        .await;
    assert!(outcome.installed(), "{outcome:?}");
    // The record keeps the steps the dialog showed.
    let begun = rig.records.begun.lock().unwrap().clone();
    let lines: Vec<String> = offer.steps.iter().map(HostAction::line).collect();
    assert_eq!(begun[0].steps, lines);
    let counts = runs(&offer.steps, &executed(rig));
    (offer, counts)
}

/// The count of each step whose action starts with `verb`, in order.
fn counts_of(offer: &InstallOffer, counts: &[usize], verb: &str) -> Vec<usize> {
    offer
        .steps
        .iter()
        .zip(counts)
        .filter(|(step, _)| step.action.starts_with(verb))
        .map(|(_, count)| *count)
        .collect()
}

fn trusted_dirs(rig: &Rig, paths: &[&str]) {
    for path in paths {
        rig.fs.set(
            &dir(path),
            Node::Dir {
                mode: 0o700,
                uid: UID,
            },
        );
    }
}

const ABOVE: [&str; 4] = [
    ".local",
    ".local/share",
    ".local/share/tauminus",
    ".local/share/tauminus/guard",
];

#[test]
fn the_steps_are_named_with_their_transport_and_their_case() {
    let step = HostAction::new(Transport::Exec, "rm -f -- /a").when("only if old");
    assert_eq!(step.line(), "SSH exec: rm -f -- /a (only if old)");
    let step = HostAction::new(Transport::Sftp, "close /a");
    assert_eq!(step.line(), "SFTP: close /a");
}

#[tokio::test]
async fn a_first_install_runs_the_steps_its_offer_showed() {
    let rig = rig();
    let (offer, counts) = install(&rig).await;
    assert!(!offer.update);
    // Every folder made, nothing swept, the file linked into a free place
    // and its staged name removed.
    assert_eq!(counts_of(&offer, &counts, "mkdir "), [1, 1, 1, 1, 1]);
    assert_eq!(counts_of(&offer, &counts, "rm "), [0]);
    assert_eq!(counts_of(&offer, &counts, "hardlink@openssh.com "), [1]);
    // The helper's path is only ever created: no step renames onto it.
    assert_eq!(counts_of(&offer, &counts, "posix-rename"), [0; 0]);
    assert_eq!(counts_of(&offer, &counts, "rename "), [0; 0]);
    assert_eq!(counts_of(&offer, &counts, "remove "), [1, 0]);
    // Both runs of the helper are SSH exec steps of the list, the partial's
    // before the rename and the published file's after it.
    let partial = format!("{}/tauminus-guard.partial-<16 random hex>", helper_dir());
    let runs: Vec<&str> = offer
        .steps
        .iter()
        .filter(|step| step.transport == Transport::Exec && step.action.ends_with(" version"))
        .map(|step| step.action.as_str())
        .collect();
    assert_eq!(
        runs,
        [
            format!("{partial} version"),
            format!("{} version", helper_path())
        ]
    );
}

#[tokio::test]
async fn an_update_runs_the_steps_its_offer_showed() {
    let rig = rig();
    trusted_dirs(&rig, &ABOVE);
    trusted_dirs(&rig, &[".local/share/tauminus/guard/1.2.2"]);
    rig.fs.set(
        &dir(".local/share/tauminus/guard/1.2.2/tauminus-guard"),
        Node::File {
            bytes: b"old helper".to_vec(),
            mode: 0o700,
            uid: UID,
        },
    );
    let (offer, counts) = install(&rig).await;
    assert!(offer.update);
    // Only the new version's folder is made: an update creates its helper in
    // a folder of its own, and the older one stays as it was.
    assert_eq!(counts_of(&offer, &counts, "mkdir "), [0, 0, 0, 0, 1]);
    assert_eq!(counts_of(&offer, &counts, "rm "), [0]);
    assert_eq!(counts_of(&offer, &counts, "hardlink@openssh.com "), [1]);
    assert_eq!(counts_of(&offer, &counts, "posix-rename"), [0; 0]);
    assert!(matches!(
        rig.fs.node(&dir(".local/share/tauminus/guard/1.2.2/tauminus-guard")),
        Some(Node::File { bytes, .. }) if bytes == b"old helper"
    ));
}

#[tokio::test]
async fn an_install_over_a_stale_partial_runs_the_rm_its_offer_showed() {
    let rig = rig();
    trusted_dirs(&rig, &ABOVE);
    trusted_dirs(&rig, &[&format!(".local/share/tauminus/guard/{VERSION}")]);
    let stale = format!("{}/tauminus-guard.partial-aaaaaaaaaaaaaaaa", helper_dir());
    rig.fs.set(
        &stale,
        Node::File {
            bytes: b"x".to_vec(),
            mode: 0o700,
            uid: UID,
        },
    );
    rig.fs.set_mtime(&stale, NOW - 7200);
    let (offer, counts) = install(&rig).await;
    assert!(rig.fs.node(&stale).is_none(), "the stale partial stays");
    assert_eq!(counts_of(&offer, &counts, "mkdir "), [0, 0, 0, 0, 0]);
    // The removals are SSH exec steps, shown with the case they run in.
    let rm: Vec<&HostAction> = offer
        .steps
        .iter()
        .filter(|step| step.action.starts_with("rm "))
        .collect();
    assert_eq!(rm.len(), 1);
    assert_eq!(rm[0].transport, Transport::Exec);
    assert_eq!(
        rm[0].action,
        format!("rm -f -- {}/tauminus-guard.partial-<16 hex>", helper_dir())
    );
    assert!(rm[0].when.as_deref().unwrap().contains("earlier install"));
    assert_eq!(counts_of(&offer, &counts, "rm "), [1]);
}

#[tokio::test]
async fn the_lookups_name_what_is_read_and_change_nothing() {
    let rig = rig();
    let offer = offer(&rig).await;
    let lookups: Vec<String> = offer.lookups.iter().map(HostAction::line).collect();
    assert!(
        lookups
            .iter()
            .any(|line| line.starts_with("SSH exec: uname -sm ("))
    );
    assert!(
        lookups
            .iter()
            .any(|line| line.starts_with("SSH exec: id -u ("))
    );
    assert!(
        lookups
            .iter()
            .any(|line| line.starts_with(&format!("SSH exec: {} version (", helper_path())))
    );
    assert!(rig.fs.writes().is_empty(), "{:?}", rig.fs.writes());
}

#[test]
fn the_offer_digest_holds_the_steps() {
    let plan = Plan {
        host: host(),
        account: UID.to_string(),
        version: VERSION.to_owned(),
        sha256: "ab".repeat(32),
        size: 4096,
        home: HOME.to_owned(),
        folders: vec![helper_dir()],
        path: helper_path(),
        partial: format!("{}/tauminus-guard.partial-0000000000000000", helper_dir()),
        binding: "login-a".to_owned(),
    };
    let steps = vec![HostAction::new(Transport::Sftp, "close /a")];
    let digest = offer_digest(&plan, 4, &steps);
    assert_eq!(digest, offer_digest(&plan, 4, &steps));
    let mut other = steps.clone();
    other[0].transport = Transport::Exec;
    assert_ne!(digest, offer_digest(&plan, 4, &other));
    let other = vec![HostAction::new(Transport::Sftp, "close /a").when("only if")];
    assert_ne!(digest, offer_digest(&plan, 4, &other));
    assert_ne!(digest, offer_digest(&plan, 4, &[]));
}
