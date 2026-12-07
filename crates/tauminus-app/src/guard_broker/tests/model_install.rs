// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Every ordering of the results of an install, through the real `Install`:
//! nothing is written before the consent, a mismatch never publishes, a
//! background run never writes, nothing is published unless the partial was
//! verified and ran, and the partial file never outlives the install unless
//! the outcome names it.

use std::collections::BTreeSet;

use crate::guard_broker::install::{
    Event, ExecVerdict, Install, InstallOutcome, Origin, Plan, Published, Rejected, Step,
};
use tauminus_domain::HostId;

// -- the install --

fn plan() -> Plan {
    Plan {
        host: HostId::parse("web").unwrap(),
        account: "1000".to_owned(),
        version: "1.2.3".to_owned(),
        sha256: "ab".repeat(32),
        size: 10,
        home: "/home/a".to_owned(),
        folders: vec![
            "/home/a/.local".to_owned(),
            "/home/a/.local/share".to_owned(),
            "/home/a/.local/share/tauminus".to_owned(),
            "/home/a/.local/share/tauminus/guard".to_owned(),
            "/home/a/.local/share/tauminus/guard/1.2.3".to_owned(),
        ],
        path: "/home/a/.local/share/tauminus/guard/1.2.3/tauminus-guard".to_owned(),
        partial: "/home/a/.local/share/tauminus/guard/1.2.3/tauminus-guard.partial-0".to_owned(),
        binding: "login-a".to_owned(),
    }
}

fn events() -> Vec<Event> {
    let good = "ab".repeat(32);
    vec![
        Event::Consented(true),
        Event::Consented(false),
        Event::FolderOk,
        Event::FolderUnsafe,
        Event::FolderFailed,
        Event::Uploaded(good.clone()),
        Event::Uploaded("cd".repeat(32)),
        Event::UploadFailed { left: false },
        Event::UploadFailed { left: true },
        Event::Exec(ExecVerdict::Ok),
        Event::Exec(ExecVerdict::NoExec),
        Event::Exec(ExecVerdict::Bad),
        Event::Published(Published::Done),
        Event::Published(Published::Taken { left: false }),
        Event::Published(Published::Taken { left: true }),
        Event::Published(Published::Unsupported { left: false }),
        Event::Published(Published::Unsupported { left: true }),
        Event::Published(Published::Failed { left: false }),
        Event::Published(Published::Failed { left: true }),
        Event::Swept,
        Event::Discarded(true),
        Event::Discarded(false),
        Event::Final(ExecVerdict::Ok),
        Event::Final(ExecVerdict::Bad),
    ]
}

/// What the steps of one install have added up to, for the invariants.
#[derive(Clone, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "what the steps have added up to"
)]
struct Trace {
    consented: bool,
    uploaded: bool,
    partial_exists: bool,
    digest_ok: bool,
    exec_ok: bool,
    publishing: bool,
}

fn observe(step: &Step, event_before: &Event, trace: &mut Trace, origin: Origin) {
    // The event that led to `step` decides what it may be.
    match step {
        Step::Consent => assert_eq!(origin, Origin::User),
        Step::Folder(_) => assert!(trace.consented, "a folder before the consent"),
        Step::Sweep => assert!(trace.consented, "a removal before the consent"),
        Step::Upload => {
            assert!(trace.consented, "an upload before the consent");
            trace.partial_exists = true;
        }
        Step::Exec => {
            assert!(
                trace.partial_exists && trace.digest_ok,
                "ran an unverified file"
            );
        }
        Step::Publish => {
            assert!(trace.consented && trace.digest_ok && trace.exec_ok);
            assert_eq!(origin, Origin::User, "published by a background run");
            trace.publishing = true;
            trace.partial_exists = false;
        }
        Step::Discard => {
            assert!(trace.partial_exists, "discarded a file never written");
            trace.partial_exists = false;
        }
        Step::Final => assert!(trace.publishing),
        Step::Done(outcome) => {
            assert!(
                !trace.partial_exists
                    || matches!(event_before, Event::UploadFailed { left: false })
                    || matches!(outcome, InstallOutcome::Left { .. }),
                "ended with the partial file left: {outcome:?}"
            );
            if outcome.installed() {
                assert!(trace.consented && trace.digest_ok && trace.exec_ok && trace.publishing);
            }
            if origin == Origin::Background {
                assert!(!trace.consented && !trace.uploaded);
            }
        }
    }
}

fn learn(event: &Event, trace: &mut Trace) {
    match event {
        Event::Consented(ok) => trace.consented = trace.consented || *ok,
        Event::Uploaded(digest) => {
            trace.uploaded = true;
            trace.digest_ok = *digest == "ab".repeat(32);
        }
        Event::Exec(verdict) => trace.exec_ok = *verdict == ExecVerdict::Ok,
        _ => {}
    }
}

/// Every order of results the host may give, whatever step is in flight, up
/// to depth 5: an out-of-order result never yields a write.
#[test]
fn every_ordering_of_install_events_up_to_depth_5_keeps_its_invariants() {
    fn go(machine: &Install, trace: &Trace, origin: Origin, events: &[Event], depth: usize) {
        if depth == 0 {
            return;
        }
        for event in events {
            let mut machine = machine_clone(machine);
            let mut trace = trace.clone();
            learn(event, &mut trace);
            let step = machine.next(event.clone());
            observe(&step, event, &mut trace, origin);
            if !matches!(step, Step::Done(_)) {
                go(&machine, &trace, origin, events, depth - 1);
            }
        }
    }
    let events = events();
    for origin in [Origin::User, Origin::Background] {
        let mut trace = Trace::default();
        let mut machine = Install::new(plan(), origin);
        let step = machine.next(Event::Start);
        observe(&step, &Event::Start, &mut trace, origin);
        if matches!(step, Step::Done(_)) {
            assert_eq!(origin, Origin::Background);
            assert_eq!(
                step,
                Step::Done(InstallOutcome::Rejected(Rejected::NotAsked))
            );
            continue;
        }
        go(&machine, &trace, origin, &events, 5);
    }
}

fn machine_clone(machine: &Install) -> Install {
    machine.clone()
}

/// The host answering each step as it may, all the way to the end: every
/// path of an install, with the outcome each one comes to.
#[test]
fn every_complete_install_ends_with_a_known_outcome_and_no_partial_file() {
    fn answers(step: &Step) -> Vec<Event> {
        let good = "ab".repeat(32);
        match step {
            Step::Consent => vec![Event::Consented(true), Event::Consented(false)],
            Step::Folder(_) => vec![Event::FolderOk, Event::FolderUnsafe, Event::FolderFailed],
            Step::Upload => vec![
                Event::Uploaded(good),
                Event::Uploaded("cd".repeat(32)),
                Event::UploadFailed { left: false },
                Event::UploadFailed { left: true },
            ],
            Step::Exec => vec![
                Event::Exec(ExecVerdict::Ok),
                Event::Exec(ExecVerdict::NoExec),
                Event::Exec(ExecVerdict::Bad),
            ],
            Step::Publish => vec![
                Event::Published(Published::Done),
                Event::Published(Published::Taken { left: false }),
                Event::Published(Published::Taken { left: true }),
                Event::Published(Published::Unsupported { left: false }),
                Event::Published(Published::Unsupported { left: true }),
                Event::Published(Published::Failed { left: false }),
                Event::Published(Published::Failed { left: true }),
            ],
            Step::Sweep => vec![Event::Swept],
            Step::Discard => vec![Event::Discarded(true), Event::Discarded(false)],
            Step::Final => vec![
                Event::Final(ExecVerdict::Ok),
                Event::Final(ExecVerdict::Bad),
            ],
            Step::Done(_) => Vec::new(),
        }
    }
    fn go(
        machine: &Install,
        step: &Step,
        trace: &Trace,
        last: &Event,
        ends: &mut BTreeSet<String>,
    ) {
        if let Step::Done(outcome) = step {
            ends.insert(format!("{outcome:?}"));
            return;
        }
        for event in answers(step) {
            let mut machine = machine.clone();
            let mut trace = trace.clone();
            learn(&event, &mut trace);
            let next = machine.next(event.clone());
            observe(&next, &event, &mut trace, Origin::User);
            go(&machine, &next, &trace, &event, ends);
        }
        let _ = last;
    }
    let mut ends = BTreeSet::new();
    let mut trace = Trace::default();
    let mut machine = Install::new(plan(), Origin::User);
    let step = machine.next(Event::Start);
    observe(&step, &Event::Start, &mut trace, Origin::User);
    go(&machine, &step, &trace, &Event::Start, &mut ends);
    for outcome in [
        "Installed",
        "Rejected(TargetChanged)",
        "Left",
        "PublishUnsupported { extension: \"hardlink@openssh.com\" }",
        "Corrupted",
        "NoExec",
        "CheckFailed",
        "Unsafe",
        "Failed(Record)",
        "Failed(Folder)",
        "Failed(Upload)",
        "Failed(Publish)",
    ] {
        assert!(
            ends.iter().any(|end| end.starts_with(outcome)),
            "{outcome} is never reached: {ends:?}"
        );
    }
}
