// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Every ordering, up to depth 5, of the events of one broker run, through
//! `Core::step` with the invariants of `core.rs` checked after each step. In the
//! style of the owner-epoch and restore lifecycle models of the agent sessions.

use std::collections::{BTreeMap, BTreeSet};

use super::support::{
    AGENT, applied, bound, call_record, cancelled, held, hello, key, registered, snapshot,
};
use crate::guard_broker::core::{Core, In, Out, ReplyRefusal};
use crate::guard_broker::wire::{Choice, ToBroker};

// -- the run of one channel --

#[derive(Debug, Clone, Copy)]
enum Sym {
    Hello,
    Bound,
    Applied,
    Register,
    Registered,
    Held,
    HeldStale,
    PolicyUp,
    PolicyUpNamed,
    Unregister,
    Reply,
    ReplyNamed,
    ReplyBadRevision,
    Cancel,
    CallDenied,
    Tick,
    Lost,
    Stop,
}

const SYMS: [Sym; 18] = [
    Sym::Hello,
    Sym::Bound,
    Sym::Applied,
    Sym::Register,
    Sym::Registered,
    Sym::Held,
    Sym::HeldStale,
    Sym::PolicyUp,
    Sym::PolicyUpNamed,
    Sym::Unregister,
    Sym::Reply,
    Sym::ReplyNamed,
    Sym::ReplyBadRevision,
    Sym::Cancel,
    Sym::CallDenied,
    Sym::Tick,
    Sym::Lost,
    Sym::Stop,
];

#[derive(Clone, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "a shadow of what the run saw"
)]
struct Shadow {
    /// Calls shown and not ended: id to revision.
    held: BTreeMap<u64, u64>,
    delivered: BTreeSet<u64>,
    /// Calls answered whose outcome is not known yet.
    answered: BTreeSet<u64>,
    last_delivered: u64,
    next_id: u64,
    written: u64,
    closed: bool,
    hello: bool,
    bound: bool,
    applied: bool,
    now: u64,
    /// The policy last written asks for the typed name before an Allow.
    name_required: bool,
    /// The name the reply of this step typed.
    given: Option<String>,
}

fn input(sym: Sym, core: &Core, shadow: &mut Shadow) -> In {
    let revision = core.revision();
    shadow.given = None;
    let last = shadow.last_delivered.max(1);
    let last_revision = shadow.held.get(&last).copied().unwrap_or(revision);
    match sym {
        Sym::Hello => {
            shadow.hello = true;
            hello()
        }
        Sym::Bound => {
            shadow.bound = true;
            bound()
        }
        Sym::Applied => {
            shadow.applied = true;
            applied(revision)
        }
        Sym::Register => In::Register {
            agent: key(AGENT),
            session: None,
            name: "a".to_owned(),
        },
        Sym::Registered => registered(AGENT),
        Sym::Held => {
            shadow.next_id += 1;
            held(shadow.next_id, revision, AGENT)
        }
        Sym::HeldStale => {
            shadow.next_id += 1;
            held(shadow.next_id, revision.saturating_sub(1).max(1), AGENT)
        }
        Sym::PolicyUp => {
            shadow.name_required = false;
            In::Policy(snapshot(revision + 1))
        }
        Sym::PolicyUpNamed => {
            shadow.name_required = true;
            let mut named = snapshot(revision + 1);
            named.confirm_name = Some("n".to_owned());
            In::Policy(named)
        }
        Sym::Unregister => In::Unregister { agent: key(AGENT) },
        Sym::Reply => In::Reply {
            id: last,
            revision: last_revision,
            choice: Choice::Allow,
            confirm: None,
            wait_until: u64::MAX,
        },
        Sym::ReplyNamed => {
            shadow.given = Some("n".to_owned());
            In::Reply {
                id: last,
                revision: last_revision,
                choice: Choice::Allow,
                confirm: Some("n".to_owned()),
                wait_until: u64::MAX,
            }
        }
        Sym::ReplyBadRevision => In::Reply {
            id: last,
            revision: last_revision + 1,
            choice: Choice::Allow,
            confirm: None,
            wait_until: u64::MAX,
        },
        Sym::Cancel => cancelled(last, "policy-changed"),
        Sym::CallDenied => call_record(last, revision, "denied", "no-answer"),
        Sym::Tick => {
            shadow.now += 6_000;
            In::Tick
        }
        Sym::Lost => In::Lost,
        Sym::Stop => In::Stop,
    }
}

/// An answer written to the broker: for a call held under the current
/// policy, once, and named where the host asks for it.
fn check_answer(
    core: &Core,
    shadow: &mut Shadow,
    (id, revision, decision): (u64, u64, Choice),
    path: &[Sym],
) {
    assert!(!shadow.closed, "answer after close {path:?}");
    assert!(core.live(), "answer while not live {path:?}");
    assert_eq!(
        shadow.held.remove(&id),
        Some(revision),
        "answer for a call not held under that revision {path:?}"
    );
    assert_eq!(
        revision,
        core.revision(),
        "answer under an old policy {path:?}"
    );
    // An Allow where the host asks for its name carries the name.
    if shadow.name_required && decision == Choice::Allow {
        assert_eq!(shadow.given.as_deref(), Some("n"), "unnamed Allow {path:?}");
    }
    assert!(shadow.answered.insert(id), "answered twice {path:?}");
}

fn check(core: &Core, shadow: &mut Shadow, outs: &[Out], was_closed: bool, path: &[Sym]) {
    let mut answers = 0;
    let mut replied_ok = 0;
    for out in outs {
        match out {
            Out::Approval(approval) => {
                assert!(
                    !was_closed && !shadow.closed,
                    "approval after close {path:?}"
                );
                assert!(core.live(), "approval while not live {path:?}");
                assert!(approval.id.id > shadow.last_delivered, "id reused {path:?}");
                assert!(shadow.delivered.insert(approval.id.id), "twice {path:?}");
                assert_eq!(approval.revision, core.revision(), "old policy {path:?}");
                assert_eq!(approval.confirm_required, shadow.name_required, "{path:?}");
                shadow.last_delivered = approval.id.id;
                shadow.held.insert(approval.id.id, approval.revision);
            }
            Out::Withdrawn { id, .. } => {
                assert!(
                    shadow.held.remove(&id.id).is_some(),
                    "withdrew a call never shown {path:?}"
                );
            }
            Out::Write(ToBroker::Policy { revision, .. }) => {
                assert!(!was_closed, "write after close {path:?}");
                assert!(
                    shadow.held.is_empty(),
                    "policy written with calls still held {path:?}"
                );
                assert!(*revision > shadow.written, "revision went back {path:?}");
                shadow.written = *revision;
            }
            Out::Write(ToBroker::Answer {
                id,
                revision,
                decision,
            }) => {
                assert!(!was_closed, "answer after close {path:?}");
                check_answer(core, shadow, (*id, *revision, *decision), path);
                answers += 1;
            }
            Out::Write(_) => assert!(!was_closed && !shadow.closed, "write after close {path:?}"),
            Out::Replied(result) => replied_ok += usize::from(result.is_ok()),
            Out::Ready(_) => {
                assert!(!was_closed, "ready after close {path:?}");
                assert!(
                    shadow.hello && shadow.bound && shadow.applied,
                    "live before hello, bound and applied {path:?}"
                );
                // Live on the policy last written, never an older one.
                assert_eq!(core.applied_revision(), core.revision(), "{path:?}");
            }
            // An answer ends once: confirmed, or refused to its replier.
            Out::Delivered(id) | Out::Undelivered { id, .. } => {
                assert!(
                    shadow.answered.remove(id),
                    "an outcome for a call not answered {path:?}"
                );
            }
            Out::Close(_) => {
                shadow.closed = true;
                shadow.answered.clear();
            }
            Out::RecordFinished { .. }
            | Out::RecordCall { .. }
            | Out::RecordSpool { .. }
            | Out::Registered(_)
            | Out::RegisterRefused(_)
            | Out::Probe(_) => {}
        }
    }
    assert_eq!(
        answers, replied_ok,
        "a reply and its answer are one {path:?}"
    );
    assert!(answers <= 1);
    assert_eq!(
        core.held(),
        shadow.held.len(),
        "table and shadow differ {path:?}"
    );
    if shadow.closed {
        assert!(
            core.closed() && !core.live() && core.held() == 0,
            "{path:?}"
        );
        assert!(shadow.held.is_empty(), "expected nothing");
        assert_eq!(core.next_deadline(), None);
    }
    if core.live() {
        assert!(!core.closed());
    }
    if core.current() {
        assert!(
            core.live() && core.applied_revision() == core.revision(),
            "{path:?}"
        );
    }
}

fn walk(core: &Core, shadow: &Shadow, path: &mut Vec<Sym>, depth: usize, count: &mut u64) {
    *count += 1;
    if depth == 0 {
        return;
    }
    for sym in SYMS {
        let mut core = core.clone();
        let mut shadow = shadow.clone();
        path.push(sym);
        shadow.now += 1;
        let was_closed = core.closed();
        let event = input(sym, &core, &mut shadow);
        let outs = core.step(event, shadow.now);
        check(&core, &mut shadow, &outs, was_closed, path);
        walk(&core, &shadow, path, depth - 1, count);
        path.pop();
    }
}

/// 17^0 + ... + 17^5 sequences.
fn expected_count() -> u64 {
    (0..=5).map(|k| (SYMS.len() as u64).pow(k)).sum()
}

#[test]
fn every_ordering_of_a_run_up_to_depth_5_keeps_its_invariants() {
    let (core, _) = Core::start(1, super::support::expected(), snapshot(1), 0);
    let shadow = Shadow {
        written: 1,
        ..Shadow::default()
    };
    let mut count = 0;
    walk(&core, &shadow, &mut Vec::new(), 5, &mut count);
    // 15^0 + ... + 15^5.
    assert_eq!(count, expected_count());
}

/// The same walk from a live run, where calls, replies and policy changes are
/// reachable within the depth.
#[test]
fn every_ordering_from_a_live_run_up_to_depth_5_keeps_its_invariants() {
    let (core, now) = super::support::live_core(1);
    let shadow = Shadow {
        written: 1,
        now,
        hello: true,
        bound: true,
        applied: true,
        ..Shadow::default()
    };
    let mut count = 0;
    walk(&core, &shadow, &mut Vec::new(), 5, &mut count);
    assert_eq!(count, expected_count());
}

/// A reply is refused whenever no call of the table matches it, in every
/// state the walk reaches: the refusal is never an `Ok`, never a write.
#[test]
fn a_reply_for_an_id_never_shown_is_refused_in_every_state() {
    fn go(core: &Core, shadow: &Shadow, depth: usize) {
        let mut probe = core.clone();
        let outs = probe.step(
            In::Reply {
                id: 4_000_000,
                revision: core.revision(),
                choice: Choice::Allow,
                confirm: None,
                wait_until: u64::MAX,
            },
            shadow.now + 1,
        );
        assert!(outs.iter().all(|out| !matches!(out, Out::Write(_))));
        assert!(outs.iter().any(|out| matches!(
            out,
            Out::Replied(Err(ReplyRefusal::Unknown | ReplyRefusal::NotLive))
        )));
        if depth == 0 {
            return;
        }
        for sym in SYMS {
            let mut core = core.clone();
            let mut shadow = shadow.clone();
            shadow.now += 1;
            let event = input(sym, &core, &mut shadow);
            core.step(event, shadow.now);
            go(&core, &shadow, depth - 1);
        }
    }
    let (core, _) = super::support::live_core(1);
    let shadow = Shadow {
        written: 1,
        ..Shadow::default()
    };
    go(&core, &shadow, 4);
}
