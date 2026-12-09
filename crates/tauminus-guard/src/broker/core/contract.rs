// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The desktop's guard broker core against this one, frame by frame: every
//! frame either side writes is encoded by its own wire module and read by the
//! other's, so a change to what the helper writes after an answer fails here
//! and not only in a fake.

use std::collections::VecDeque;
use std::io::Cursor;

use tauminus_app::guard_broker::core::{
    Core as Desktop, Expected, In, Out, ReplyRefusal, Snapshot, Why,
};
use tauminus_app::guard_broker::wire as desktop_wire;

use super::*;
use crate::wire::{self, HelperId, Num, Text};

const VERSION: &str = "0.0.0";
const SHA256: &str = "ab";
const SOCKET: &str = "/run/user/1000/tauminus/guard.sock";
const AGENT: &str = "01010101010101010101010101010101";
const FLAGGED: &str = "rm -rf /srv/app";
const RUN: u64 = 1;

fn sha256() -> String {
    SHA256.repeat(32)
}

/// Both cores on one clock, with a pipe each way that holds frames until a
/// side reads them.
struct Pair {
    start: Instant,
    /// Milliseconds since `start` on each side: a test can let one side run
    /// ahead to stage a race.
    helper_at: u64,
    desktop_at: u64,
    helper: Core,
    desktop: Desktop,
    to_helper: VecDeque<Vec<u8>>,
    to_desktop: VecDeque<Vec<u8>>,
    /// What the desktop core did besides writing frames.
    events: Vec<Out>,
    replies: Vec<(ConnId, Reply)>,
    next_conn: ConnId,
    record_status: desktop_wire::RecordStatus,
    final_status: desktop_wire::RecordStatus,
}

impl Pair {
    /// Both sides started, past `hello`, `bound` and the first `applied`,
    /// with the agent registered.
    fn live() -> Self {
        let start = Instant::now();
        let hello = ToDesktop::Hello {
            protocol: PROTOCOL,
            version: VERSION,
            os: "linux",
            arch: "x86_64",
            spool: "/s.jsonl".to_owned(),
            helper: HelperId {
                inode: "1".to_owned(),
                mtime: "2".to_owned(),
                sha256: sha256(),
            },
        };
        let expected = Expected {
            version: VERSION.to_owned(),
            protocol: PROTOCOL,
            sha256: sha256(),
            os: "linux".to_owned(),
            arch: "x86_64".to_owned(),
            socket: SOCKET.to_owned(),
        };
        let snapshot = Snapshot {
            revision: 1,
            active: true,
            allow: Vec::new(),
            deny: vec!["forbidden-tool*".to_owned()],
            confirm_name: None,
        };
        let (desktop, out) = Desktop::start(RUN, expected, snapshot, 0);
        let mut pair = Self {
            start,
            helper_at: 0,
            desktop_at: 0,
            helper: Core::new(start, hello),
            desktop,
            to_helper: VecDeque::new(),
            to_desktop: VecDeque::new(),
            events: Vec::new(),
            replies: Vec::new(),
            next_conn: 1,
            record_status: desktop_wire::RecordStatus::Recorded,
            final_status: desktop_wire::RecordStatus::Recorded,
        };
        pair.desktop_out(out);
        pair.pump();
        assert!(
            pair.desktop.current(),
            "the run went live: {:?}",
            pair.events
        );
        pair.desktop_in(In::Register {
            agent: desktop_wire::Key::new(AGENT).unwrap(),
            session: None,
            name: "agent".to_owned(),
        });
        pair.pump();
        assert!(
            pair.events.iter().any(|e| matches!(e, Out::Registered(_))),
            "{:?}",
            pair.events
        );
        pair.events.clear();
        pair
    }

    fn helper_now(&self) -> Instant {
        self.start + Duration::from_millis(self.helper_at)
    }

    fn desktop_in(&mut self, input: In) {
        let out = self.desktop.step(input, self.desktop_at);
        self.desktop_out(out);
    }

    /// Frames go through the desktop's encoder; the rest is kept.
    fn desktop_out(&mut self, out: Vec<Out>) {
        for o in out {
            match o {
                Out::Write(frame) => self
                    .to_helper
                    .push_back(desktop_wire::encode(&frame, desktop_wire::DESKTOP_FRAME).unwrap()),
                Out::RecordCall { call, outcome, .. } => {
                    self.desktop_in(In::Recorded {
                        id: call.id.0,
                        revision: call.revision.0,
                        outcome,
                        status: self.record_status,
                    });
                }
                Out::RecordFinished { finished, .. } => self.desktop_in(In::Finalized {
                    finished,
                    status: self.final_status,
                }),
                other => self.events.push(other),
            }
        }
    }

    /// Runs the helper's outputs as its threads would. Frames go through the
    /// helper's encoder.
    fn helper_out(&mut self) {
        let mut outputs = self.helper.take();
        while !outputs.is_empty() {
            for output in std::mem::take(&mut outputs) {
                let now = self.helper_now();
                match output {
                    Output::Desktop(frame) => self
                        .to_desktop
                        .push_back(wire::encode(&frame, wire::DESKTOP_FRAME).unwrap()),
                    Output::Reply(conn, reply) => {
                        self.replies.push((conn, reply));
                        self.helper.replied(conn, DeliveryReport::Received);
                    }
                    Output::Evaluate {
                        id,
                        policy,
                        command,
                    } => {
                        let verdict = policy.check(&command);
                        self.helper
                            .evaluated(now, id, policy.revision.get(), Ok(&verdict));
                    }
                    Output::StartLock => self.helper.bound(SOCKET.to_owned()),
                    Output::Drain => self.helper.drained(None),
                    Output::Acknowledge { .. } => self.helper.acknowledged(Some(false)),
                    Output::CheckHelper => self.helper.helper_checked(now),
                    Output::Exit(exit) => panic!("the helper exited: {exit:?}"),
                }
                outputs.extend(self.helper.take());
            }
        }
    }

    /// The helper reads every frame the desktop wrote, through its own frame
    /// reader.
    fn helper_reads(&mut self) {
        while let Some(bytes) = self.to_helper.pop_front() {
            let mut reader = Cursor::new(bytes);
            let body = wire::read_frame(&mut reader, wire::DESKTOP_FRAME).unwrap();
            let frame: FromDesktop = wire::parse(&body).unwrap();
            let now = self.helper_now();
            self.helper.desktop(now, frame);
            self.helper_out();
        }
    }

    /// The desktop reads every frame the helper wrote, through its decoder.
    fn desktop_reads(&mut self) {
        while let Some(bytes) = self.to_desktop.pop_front() {
            let mut decoder = desktop_wire::Decoder::new();
            decoder.push(&bytes);
            let frame = decoder.frame().unwrap().expect("one whole frame");
            assert_eq!(decoder.pending(), 0);
            self.desktop_in(In::Frame(frame));
        }
    }

    /// Both sides read until neither has a frame to read.
    fn pump(&mut self) {
        while !self.to_helper.is_empty() || !self.to_desktop.is_empty() {
            self.helper_reads();
            self.desktop_reads();
        }
    }

    /// Both clocks move on by `ms` in steps of one second, with heartbeats.
    fn advance(&mut self, ms: u64) {
        let end = self.desktop_at + ms;
        while self.desktop_at < end {
            let step = (end - self.desktop_at).min(1_000);
            self.desktop_at += step;
            self.helper_at += step;
            let now = self.helper_now();
            self.helper.tick(now);
            self.helper_out();
            self.desktop_in(In::Tick);
            self.pump();
        }
    }

    /// Sends command text through both protocol receivers, entirely in memory.
    fn check(&mut self, command: &str) -> ConnId {
        let conn = self.next_conn;
        self.next_conn += 1;
        let now = self.helper_now();
        let request = Request::Check {
            expected_revision: None,
            request: Key::new("00112233445566778899aabbccddeeff").unwrap(),
            protocol: Num(PROTOCOL),
            agent: Key::new(AGENT).unwrap(),
            session: None,
            cwd: Text::new("/srv".to_owned()).unwrap(),
            command: Text::new(command.to_owned()).unwrap(),
        };
        self.helper.request(now, now, conn, request);
        self.helper_out();
        self.pump();
        conn
    }

    /// A check of the flagged command by the agent, held. Returns its
    /// connection and the approval's id and revision.
    fn hold(&mut self) -> (ConnId, u64, u64) {
        let conn = self.check(FLAGGED);
        let approval = self
            .events
            .iter()
            .find_map(|e| match e {
                Out::Approval(approval) => Some(approval.clone()),
                _ => None,
            })
            .expect("the desktop shows the held call");
        self.events.clear();
        (conn, approval.id.id, approval.revision)
    }

    fn reply_of(&self, conn: ConnId) -> Option<Reply> {
        self.replies
            .iter()
            .find_map(|(c, reply)| (*c == conn).then(|| reply.clone()))
    }

    fn answer(&mut self, id: u64, revision: u64, choice: desktop_wire::Choice) {
        self.desktop_in(In::Reply {
            id,
            revision,
            choice,
            confirm: None,
            wait_until: u64::MAX,
        });
        assert!(
            !self
                .events
                .iter()
                .any(|e| matches!(e, Out::Replied(Err(_)))),
            "the desktop wrote the answer: {:?}",
            self.events
        );
    }

    fn settled(&self, id: u64) -> Vec<&Out> {
        self.events
            .iter()
            .filter(|e| match e {
                Out::Delivered(d) | Out::Undelivered { id: d, .. } => *d == id,
                Out::Withdrawn { id: d, .. } => d.id == id,
                _ => false,
            })
            .collect()
    }
}

#[test]
fn editor_git_and_program_inputs_reach_the_matching_policy_receiver() {
    let mut pair = Pair::live();
    for command in [
        "vim.basic -c 'set number' notes.txt",
        r#"vim -- vim "$NOTE""#,
        "git -c alias.st=status st --short",
        "gawk -f notes.awk notes.txt",
        "python3 --check-hash-based-pycs default notes.py <<< 'data'",
        "python3 -q notes.py <<< '0'",
    ] {
        let conn = pair.check(command);
        assert_eq!(pair.reply_of(conn), Some(Reply::allow()), "{command}");
        assert!(!pair.events.iter().any(|e| matches!(e, Out::Approval(_))));
    }
    for command in [
        "vim.basic -c AuditNotes notes.txt",
        "gvim -bg -fixture notes.txt",
        "git -c alias.review=fixture-action review",
        "GIT_EXTERNAL_DIFF=fixture-diff git status",
        "ex -s <<< 'set number'",
        "python3 \"$SOURCE/$NAME\" < notes.txt",
        "python3 --check-hash-based-pycs default <<< 'notes'",
        "python3 -qi notes.py <<< '0'",
    ] {
        let conn = pair.check(command);
        assert_eq!(pair.reply_of(conn), None, "{command}");
        let approval = pair
            .events
            .iter()
            .find_map(|event| match event {
                Out::Approval(approval) => Some(approval),
                _ => None,
            })
            .expect("the desktop receives a held request");
        assert_eq!(approval.command, command);
        assert_eq!(approval.revision, 1);
        pair.answer(
            approval.id.id,
            approval.revision,
            desktop_wire::Choice::Deny,
        );
        pair.pump();
        assert_eq!(pair.reply_of(conn), Some(Reply::deny(Reason::DeniedByUser)));
        pair.events.clear();
    }
}

#[test]
fn an_allow_the_helper_acts_on_is_delivered() {
    let mut pair = Pair::live();
    let (conn, id, revision) = pair.hold();

    pair.answer(id, revision, desktop_wire::Choice::Allow);
    pair.pump();

    assert_eq!(pair.reply_of(conn), Some(Reply::allow()));
    // The driver withdraws the approval as answered and returns `Ok` to
    // the replier on this output alone.
    assert_eq!(pair.settled(id), [&Out::Delivered(id)]);
}

#[test]
fn a_deny_the_helper_acts_on_is_delivered() {
    let mut pair = Pair::live();
    let (conn, id, revision) = pair.hold();

    pair.answer(id, revision, desktop_wire::Choice::Deny);
    pair.pump();

    assert_eq!(pair.reply_of(conn), Some(Reply::deny(Reason::DeniedByUser)));
    // The driver withdraws the approval as answered and returns `Ok` to
    // the replier on this output alone.
    assert_eq!(pair.settled(id), [&Out::Delivered(id)]);
}

#[test]
fn a_deny_that_crosses_the_helpers_own_timeout_is_not_delivered() {
    let mut pair = Pair::live();
    let (conn, id, revision) = pair.hold();
    // Heartbeats keep both sides up until just before the helper's hold
    // deadline.
    pair.advance(HOLD.as_secs() * 1_000 - 500);
    assert!(pair.settled(id).is_empty(), "{:?}", pair.events);

    // The user denies; before the helper reads the answer, its own deadline
    // ends the call.
    pair.answer(id, revision, desktop_wire::Choice::Deny);
    pair.helper_at += 1_000;
    let now = pair.helper_now();
    pair.helper.tick(now);
    pair.helper_out();
    pair.desktop_reads();
    pair.pump();

    assert_eq!(pair.reply_of(conn), Some(Reply::deny(Reason::NoAnswer)));
    let settled = pair.settled(id);
    assert!(
        !settled.iter().any(|e| matches!(e, Out::Delivered(_))),
        "{settled:?}"
    );
    assert!(
        settled.contains(&&Out::Undelivered {
            id,
            refusal: ReplyRefusal::Ended(Why::NoAnswer),
            why: Why::NoAnswer,
        }),
        "{settled:?}"
    );
}

#[test]
fn an_approval_whose_recording_failed_is_denied_and_never_reported_delivered() {
    for (status, reason) in [
        (
            desktop_wire::RecordStatus::RecordingFailed,
            Reason::RecordingFailed,
        ),
        (
            desktop_wire::RecordStatus::RecordingBacklog,
            Reason::RecordingBacklog,
        ),
    ] {
        let mut pair = Pair::live();
        pair.record_status = status;
        let (conn, id, revision) = pair.hold();
        pair.answer(id, revision, desktop_wire::Choice::Allow);
        pair.pump();
        assert_eq!(pair.reply_of(conn), Some(Reply::deny(reason)));
        assert!(matches!(
            pair.settled(id).as_slice(),
            [Out::Undelivered { .. }]
        ));
    }
}

#[test]
fn a_persistent_recording_failure_denies_the_hook_and_closes_delivery() {
    let mut pair = Pair::live();
    pair.record_status = desktop_wire::RecordStatus::RecordingFailed;
    pair.final_status = desktop_wire::RecordStatus::RecordingFailed;
    let (conn, id, revision) = pair.hold();
    pair.answer(id, revision, desktop_wire::Choice::Allow);
    pair.pump();
    assert_eq!(
        pair.reply_of(conn),
        Some(Reply::deny(Reason::RecordingFailed))
    );
    assert!(pair.settled(id).is_empty());
    assert!(pair.events.iter().any(|out| matches!(
        out,
        Out::Close(tauminus_app::guard_broker::core::Close::RecordingFailed)
    )));
}

#[test]
fn a_commit_ack_read_at_the_recording_deadline_cannot_deliver_an_approval() {
    let mut pair = Pair::live();
    let (conn, id, revision) = pair.hold();
    pair.answer(id, revision, desktop_wire::Choice::Allow);
    pair.helper_reads();
    pair.desktop_reads();
    pair.helper_at += u64::try_from(RECORD_WAIT.as_millis()).unwrap();
    pair.pump();
    assert_eq!(
        pair.reply_of(conn),
        Some(Reply::deny(Reason::RecordingFailed))
    );
    assert!(matches!(
        pair.settled(id).as_slice(),
        [Out::Undelivered { .. }]
    ));
}
