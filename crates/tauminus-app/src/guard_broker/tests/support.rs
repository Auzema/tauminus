// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Frames, snapshots and a live core for the tests.

use crate::guard_broker::core::{Core, Expected, In, Out, Snapshot};
use crate::guard_broker::wire::{self, FromBroker, Key};

pub(super) const AGENT: &str = "0123456789abcdef0123456789abcdef";
pub(super) const OTHER: &str = "fedcba9876543210fedcba9876543210";
pub(super) const SPOOL: &str = "/home/a/.local/state/tauminus/agents/spool";
pub(super) const SOCKET: &str =
    "/run/user/1000/tauminus/guard/aaaaaaaaaaaaaaaa-bbbbbbbbbbbbbbbb.sock";
pub(super) const SHA: &str = "ab00000000000000000000000000000000000000000000000000000000000000";

pub(super) fn key(text: &str) -> Key {
    Key::new(text).unwrap()
}

pub(super) fn expected() -> Expected {
    Expected {
        version: tauminus_domain::agent_journal::HELPER_VERSION.to_owned(),
        protocol: tauminus_domain::agent_journal::HELPER_PROTOCOL,
        sha256: SHA.to_owned(),
        os: "linux".to_owned(),
        arch: "x86_64".to_owned(),
        socket: SOCKET.to_owned(),
    }
}

pub(super) fn snapshot(revision: u64) -> Snapshot {
    Snapshot {
        revision,
        active: true,
        allow: vec!["ls *".to_owned()],
        deny: Vec::new(),
        confirm_name: None,
    }
}

pub(super) fn frame(json: &str) -> In {
    In::Frame(parse(json))
}

pub(super) fn parse(json: &str) -> FromBroker {
    wire::parse(json.as_bytes()).unwrap()
}

pub(super) fn hello_json(sha: &str) -> String {
    format!(
        r#"{{"type":"hello","protocol":{},"version":"{}","os":"linux","arch":"x86_64","spool":"{SPOOL}","helper":{{"inode":"1","mtime":"2","sha256":"{sha}"}}}}"#,
        tauminus_domain::agent_journal::HELPER_PROTOCOL,
        tauminus_domain::agent_journal::HELPER_VERSION,
    )
}

pub(super) fn hello() -> In {
    frame(&hello_json(SHA))
}

pub(super) fn bound() -> In {
    frame(&format!(r#"{{"type":"bound","socket":"{SOCKET}"}}"#))
}

pub(super) fn applied(revision: u64) -> In {
    frame(&format!(r#"{{"type":"applied","revision":{revision}}}"#))
}

pub(super) fn registered(agent: &str) -> In {
    frame(&format!(r#"{{"type":"registered","agent":"{agent}"}}"#))
}

pub(super) fn held_json(id: u64, revision: u64, agent: &str) -> String {
    format!(
        r#"{{"type":"held","id":{id},"request":"{id:032x}","revision":{revision},"agent":"{agent}","session":null,"cwd":"/srv","command":"rm -rf build","findings":[{{"rule":"recursive-delete","command":"rm -rf build"}}]}}"#
    )
}

pub(super) fn held(id: u64, revision: u64, agent: &str) -> In {
    frame(&held_json(id, revision, agent))
}

pub(super) fn cancelled(id: u64, reason: &str) -> In {
    frame(&format!(
        r#"{{"type":"cancelled","id":{id},"reason":"{reason}"}}"#
    ))
}

/// The helper's record of the finished call `id`.
pub(super) fn call_record(id: u64, revision: u64, outcome: &str, reason: &str) -> In {
    frame(&call_json(id, revision, outcome, reason))
}

pub(super) fn call_json(id: u64, revision: u64, outcome: &str, reason: &str) -> String {
    format!(
        r#"{{"type":"call","id":{id},"request":"{id:032x}","revision":{revision},"agent":"{AGENT}","session":null,"cwd":"/srv","command":"rm -rf build","findings":[],"outcome":"{outcome}","reason":"{reason}"}}"#
    )
}

pub(super) fn heartbeat(seq: u64) -> In {
    frame(&format!(r#"{{"type":"heartbeat","seq":{seq}}}"#))
}

/// A core of run `run` that is live at revision 1 with `AGENT` registered,
/// and the time it is at. Every output on the way is dropped.
pub(super) fn live_core(run: u64) -> (Core, u64) {
    let (mut core, _) = Core::start(run, expected(), snapshot(1), 0);
    for input in [hello(), bound(), applied(1)] {
        core.step(input, 1);
    }
    core.step(
        In::Register {
            agent: key(AGENT),
            session: None,
            name: "Claude Code".to_owned(),
        },
        2,
    );
    core.step(registered(AGENT), 3);
    assert!(core.live());
    assert!(core.is_registered(&key(AGENT)));
    (core, 3)
}

/// The approvals among `outs`.
pub(super) fn approvals(outs: &[Out]) -> Vec<crate::guard_broker::core::Approval> {
    outs.iter()
        .filter_map(|out| match out {
            Out::Approval(approval) => Some(approval.clone()),
            _ => None,
        })
        .collect()
}

pub(super) fn writes(outs: &[Out]) -> Vec<wire::ToBroker> {
    outs.iter()
        .filter_map(|out| match out {
            Out::Write(frame) => Some(frame.clone()),
            _ => None,
        })
        .collect()
}
