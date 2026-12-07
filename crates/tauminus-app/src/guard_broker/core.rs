// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One broker run, with no I/O: the decisions of the desktop side of ADR 0045.
//!
//! A [`Core`] is the whole state of one exec channel to one helper. The driver
//! of the run feeds it [`In`] events with the time and writes the [`Out`] it
//! returns, so every ordering of events is a plain function call and the model
//! test in `tests/model.rs` runs all of them.
//!
//! ```text
//! Starting --hello ok, bound, applied(first policy)--> Live
//! Starting | Live --lost, deadline, protocol error, broker error, stop--> Closed
//! Closed is terminal: nothing is written, delivered or answered after it.
//! ```
//!
//! Invariants, each held by the code below and checked by the model:
//!
//! 1. A reply is written only for a call in the held table, only while the
//!    run is `Live`, and only when its revision is the one the call was held
//!    under, the last policy written and the last one the broker applied.
//! 2. Writing a policy (a revision above the last one) empties the table
//!    before anything else is written, so no approval of an older policy is
//!    honoured. A `held` frame of an older revision is dropped.
//! 3. `Closed` empties the table and ends every wait. No frame is written
//!    after it, and nothing a run held is carried to another run.
//! 4. A request id is delivered once, ids only grow, and an id used before
//!    is a protocol error.
//! 5. Revisions only grow: a policy at or below the last written is ignored.
//! 6. Nothing from the host is trusted for more than what it says about
//!    itself: a frame out of order, a revision the desktop never wrote or an
//!    unknown agent ends the run or is dropped, and never widens an approval.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use super::held::{Entry, Found, HeldTable, Refused};
use super::wire::{
    CallFields, Choice, FinishedCall, FromBroker, Key, Line, Outcome, RecordStatus, SpoolRecord,
    ToBroker, hello,
};
use tauminus_domain::agent_journal::HELPER_PROTOCOL;
use tauminus_domain::agent_launch::is_plain_path;
use tauminus_domain::invisible;

/// From the exec to `bound`, `applied` and the first answer (ADR 0045, "Deadlines").
pub const READY: u64 = 20_000;
/// The desktop writes a heartbeat this often.
pub const HEARTBEAT_EVERY: u64 = 5_000;
/// No frame from the broker for this long ends the run.
pub const LOSS: u64 = 15_000;
/// A policy frame waits this long for `applied`.
pub const APPLIED: u64 = 5_000;
/// A held call is dropped from the table this long after its frame arrived:
/// the broker's 300 s hold and a margin for its `cancelled`.
pub const HOLD: u64 = 305_000;
/// A `register` waits this long for its answer.
pub const REGISTER: u64 = 5_000;
/// Answers kept while their finished records are awaited, at most.
const MAX_ANSWERED: usize = 256;
/// The reason of the helper's record of a call the user denied.
const DENIED_BY_USER: &str = "denied-by-user";
/// How long a written answer waits for the helper's record of the call at
/// most. A reply that took longer to reach the write waits only until its
/// replier's deadline ([`In::Reply`]), so the user is told what came of it.
pub const DELIVERY: u64 = 4_000;
/// The broker's limit of registered agents.
pub const MAX_AGENTS: usize = 256;

/// What the broker must report about its helper, from the bundled one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Expected {
    pub version: String,
    pub protocol: u64,
    /// Lower-case hex SHA-256 of the bundled helper for the host's target.
    pub sha256: String,
    /// `std::env::consts::OS` and `ARCH` of the helper's target.
    pub os: String,
    pub arch: String,
    /// The socket path the desktop asked the broker to bind: `bound` must name
    /// this one.
    pub socket: String,
}

/// The policy as one `policy` frame carries it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub revision: u64,
    pub active: bool,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    /// The host name to type to allow a held call, when the host is tagged
    /// `prod` (ADR 0006: every finding there is high impact). Not on the wire:
    /// the desktop checks it on the reply.
    pub confirm_name: Option<String>,
}

impl Snapshot {
    /// The snapshot of a host's policy: the allow patterns first, then the deny
    /// patterns, at most [`MAX_WIRE_PATTERNS`](super::wire::MAX_WIRE_PATTERNS) in
    /// all. A host with more than 400 patterns flags every line unread, so the
    /// patterns past the 401st change no verdict (ADR 0045, "Wire framing"). O(p).
    #[must_use]
    pub fn from_policy(policy: &tauminus_domain::Policy) -> Self {
        let room = super::wire::MAX_WIRE_PATTERNS;
        let allow: Vec<String> = policy
            .allow
            .iter()
            .take(room)
            .map(|pattern| pattern.as_str().to_owned())
            .collect();
        let deny = policy
            .deny
            .iter()
            .take(room - allow.len())
            .map(|pattern| pattern.as_str().to_owned())
            .collect();
        Self {
            revision: policy.revision.get(),
            active: policy.active,
            allow,
            deny,
            confirm_name: None,
        }
    }
}

/// The identity of a held call, for a reply: the run it was held in and the
/// broker's request id. A run number is never reused in a process, so an id
/// of a closed run names nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ApprovalId {
    pub run: u64,
    pub id: u64,
}

/// A call that waits for the user, once.
///
/// What a view must do with it: the text fields come from a host the agent
/// controls, so they are shown as [`visible`] makes them (control characters as
/// their pictures, bidirectional and zero-width marks as `⟨U+XXXX⟩`), which is
/// all the core does to them: render each as plain text, never as markup, keep
/// every line break out of a one-line label, and show the whole command. A view
/// that shows a command another way shows something the user did not approve.
/// `confirm_required` says an Allow needs the typed host name, which a reply
/// carries and the backend checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    pub id: ApprovalId,
    /// The policy revision the call was held under: a reply carries it back.
    pub revision: u64,
    pub agent: Key,
    pub session: Option<Key>,
    pub cwd: String,
    pub command: String,
    pub findings: Vec<(String, String)>,
    pub confirm_required: bool,
}

/// `text` with every character that could hide or fake what a command says made
/// visible: a control character becomes its control picture (`U+2400` block),
/// a C1 control, an invisible character or a non-ASCII space becomes
/// `⟨U+XXXX⟩`. Literal control pictures and the
/// opening escape delimiter are themselves encoded as code points, so the
/// display distinguishes a real control character from its literal marker. O(n).
#[must_use]
pub fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let code = u32::from(c);
        match code {
            0..=0x1f => out.push(char::from_u32(0x2400 + code).unwrap_or('?')),
            0x7f => out.push('\u{2421}'),
            _ if c.is_control()
                || invisible(c)
                || (c != ' ' && c.is_whitespace())
                || matches!(code, 0x2400..=0x241f | 0x2421 | 0x27e8) =>
            {
                let _ = write!(out, "⟨U+{code:04X}⟩");
            }
            _ => out.push(c),
        }
    }
    out
}

/// Why a held call left the table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    PolicyChanged,
    GuardLinkLost,
    NoAnswer,
    AgentEnded,
    /// Another window answered it.
    Answered,
    /// The agent's check went away before the call was answered.
    ClientGone,
    /// The broker cancelled it for another reason.
    Cancelled,
    RecordingFailed,
    RecordingBacklog,
    /// An answer was written and the helper did not say what it did with it.
    Unconfirmed,
}

impl Why {
    /// The sentence the dialog shows, fixed: nothing the host said is in it.
    #[must_use]
    pub const fn text(&self) -> &'static str {
        match self {
            Self::PolicyChanged => "policy changed, ask again",
            Self::GuardLinkLost => "guard link lost",
            Self::NoAnswer => "no answer in 5 minutes",
            Self::AgentEnded => "the agent ended",
            Self::Answered => "answered",
            Self::ClientGone => "the agent stopped waiting",
            Self::Cancelled => "the call ended before an answer",
            Self::RecordingFailed => "recording failed",
            Self::RecordingBacklog => "recording backlog",
            Self::Unconfirmed => "the guard did not confirm the answer",
        }
    }

    /// The reason a broker `cancelled` frame names; an id this build does not
    /// know is [`Self::Cancelled`], and its text is never kept.
    fn from_broker(reason: &str) -> Self {
        match reason {
            "policy-changed" => Self::PolicyChanged,
            "no-answer" => Self::NoAnswer,
            "agent-ended" => Self::AgentEnded,
            "recording-failed" => Self::RecordingFailed,
            "recording-backlog" => Self::RecordingBacklog,
            "client-gone" => Self::ClientGone,
            _ => Self::Cancelled,
        }
    }
}

/// Why a reply was not written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyRefusal {
    /// No such call: it ended, never existed or belongs to another run.
    Unknown,
    /// The revision is not the one the call was held under.
    Revision,
    /// The run is not live.
    NotLive,
    /// An Allow on this host needs its typed name, and it was absent or wrong.
    Confirm,
    /// The answer was written and the call ended otherwise: the helper's
    /// record names another outcome, or it cancelled the call, for `Why`.
    Ended(Why),
    /// The answer was written and the helper's record of the call did not
    /// come within [`DELIVERY`].
    Unconfirmed,
    /// Nothing was written: the host's policy could not be read in time.
    Busy,
}

/// Why a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Close {
    /// `hello` named another version, protocol, target or binary than the bundled one.
    HelperMismatch(&'static str),
    /// A frame out of order, over a limit, unparsable or inconsistent.
    Protocol(&'static str),
    StartTimeout,
    PolicyNotApplied,
    HeartbeatLost,
    /// The broker's own `error` frame, by a code the desktop knows.
    Broker(&'static str),
    /// The channel ended or a write failed.
    ChannelLost,
    /// The host's policy could not be read or sent.
    PolicyUnavailable,
    RecordingFailed,
    RecordingBacklog,
    /// The desktop ended it: the last agent ended, the host was removed.
    Stopped,
}

impl Close {
    /// A fixed code for the reason, for a status line: no host text.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::HelperMismatch(what) => what,
            Self::Protocol(_) => "protocol error",
            Self::StartTimeout => "did not start in time",
            Self::PolicyNotApplied => "policy not applied",
            Self::HeartbeatLost => "no answer from the broker",
            Self::Broker(code) => code,
            Self::ChannelLost => "link lost",
            Self::PolicyUnavailable => "policy unavailable",
            Self::RecordingFailed => "recording failed",
            Self::RecordingBacklog => "recording backlog",
            Self::Stopped => "stopped",
        }
    }

    /// A reason a retry cannot cure (ADR 0045, "When a broker runs"): the
    /// host shows Needs attention until the user retries.
    #[must_use]
    pub fn fatal(&self) -> bool {
        match self {
            Self::HelperMismatch(_) => true,
            Self::Broker(code) => matches!(*code, "folder-unsafe" | "socket-path-too-long"),
            _ => false,
        }
    }
}

/// What the run learned when it went live: where the hook points.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ready {
    pub socket: String,
    pub spool: String,
}

/// An event for the core.
#[derive(Debug, Clone)]
pub enum In {
    /// A frame the decoder accepted.
    Frame(FromBroker),
    /// A frame the decoder refused.
    Violation,
    /// The host's policy as it is now. The first one is written by
    /// [`Core::start`]; a later one with a higher revision replaces it.
    Policy(Snapshot),
    Reply {
        id: u64,
        revision: u64,
        choice: Choice,
        /// The host name the user typed, for an Allow where one is required.
        confirm: Option<String>,
        /// When the replier stops waiting for the outcome: the answer is
        /// settled by then, at [`DELIVERY`] after the write at the latest.
        wait_until: u64,
    },
    Register {
        agent: Key,
        session: Option<Key>,
        name: String,
    },
    Unregister {
        agent: Key,
    },
    Recorded {
        id: u64,
        revision: u64,
        outcome: Outcome,
        status: RecordStatus,
    },
    Finalized {
        finished: FinishedCall,
        status: RecordStatus,
    },
    RecordingError(RecordStatus),
    SpoolRecorded {
        epoch: Key,
        upto: u64,
        status: RecordStatus,
    },
    /// Time passed: deadlines are checked against `now`.
    Tick,
    /// The channel ended or a write failed.
    Lost,
    /// The desktop ends the run.
    Stop,
    /// The host's policy could not be read or does not fit one frame: no
    /// snapshot, no run.
    PolicyUnavailable,
}

/// What the driver does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Out {
    Write(ToBroker),
    RecordCall {
        call: CallFields,
        outcome: Outcome,
        reason: Line<64>,
        user: bool,
    },
    RecordFinished {
        finished: FinishedCall,
        user: bool,
    },
    RecordSpool {
        epoch: Key,
        upto: u64,
        dropped: Option<u64>,
        records: Vec<SpoolRecord>,
    },
    /// A new call for the view.
    Approval(Approval),
    /// A call the view showed is over.
    Withdrawn {
        id: ApprovalId,
        why: Why,
    },
    /// The answer to the [`In::Reply`] of this step.
    Replied(Result<(), ReplyRefusal>),
    /// The run went live.
    Ready(Ready),
    Registered(Key),
    RegisterRefused(Key),
    /// The agent's `SessionStart` hook reached the broker.
    Probe(Key),
    /// The helper finished the call `id` it was answered: the first sign, after
    /// the answer was written, that it acted on it.
    Delivered(u64),
    /// The answer to `id` was written and the call did not end as answered:
    /// the replier gets `refusal`, and the call leaves the view for `why`.
    Undelivered {
        id: u64,
        refusal: ReplyRefusal,
        why: Why,
    },
    /// The run is over: nothing follows.
    Close(Close),
}

#[derive(Debug, Clone)]
enum Phase {
    Starting {
        /// The spool path `hello` reported.
        hello: Option<String>,
        bound: Option<String>,
    },
    Live,
    Closed,
}

/// One run, from the exec to the end of the channel.
#[derive(Debug, Clone)]
pub struct Core {
    run: u64,
    expected: Expected,
    phase: Phase,
    started: u64,
    /// The last policy revision written, 0 before the first.
    sent: u64,
    /// The last revision the broker applied.
    applied: u64,
    /// When the oldest unapplied policy frame was written.
    pending_since: Option<u64>,
    last_heard: u64,
    next_beat: u64,
    beat_seq: u64,
    held: HeldTable,
    /// Calls answered whose finished record has not come back: the choice
    /// written and the time the record is due by.
    answered: BTreeMap<u64, (Choice, u64, u64)>,
    // The revision and outcome of a durably recorded user answer, until its confirmation.
    committed: BTreeMap<u64, (u64, Outcome)>,
    answer_keys: BTreeMap<u64, Key>,
    /// The typed name an Allow needs under the policy last written.
    confirm: Option<String>,
    registered: BTreeSet<Key>,
    /// Agents asked for and not answered, with the time of the ask.
    registering: Vec<(Key, u64)>,
}

impl Core {
    /// Run number `run`, begun at `now`, with the first outputs: `hello` and
    /// the first policy. O(p) for p patterns.
    #[must_use]
    pub fn start(run: u64, expected: Expected, first: Snapshot, now: u64) -> (Self, Vec<Out>) {
        let sent = first.revision;
        let core = Self {
            run,
            expected,
            phase: Phase::Starting {
                hello: None,
                bound: None,
            },
            started: now,
            sent,
            applied: 0,
            pending_since: Some(now),
            last_heard: now,
            next_beat: now + HEARTBEAT_EVERY,
            beat_seq: 0,
            held: HeldTable::new(),
            answered: BTreeMap::new(),
            committed: BTreeMap::new(),
            answer_keys: BTreeMap::new(),
            confirm: first.confirm_name.clone(),
            registered: BTreeSet::new(),
            registering: Vec::new(),
        };
        let out = vec![
            Out::Write(hello()),
            Out::Write(ToBroker::Policy {
                revision: first.revision,
                active: first.active,
                allow: first.allow,
                deny: first.deny,
            }),
        ];
        (core, out)
    }

    /// Whether the broker answers checks under the policy last written:
    /// `hello`, `bound` and the first `applied` came, and the run is not over.
    #[must_use]
    pub const fn live(&self) -> bool {
        matches!(self.phase, Phase::Live)
    }

    #[must_use]
    pub const fn closed(&self) -> bool {
        matches!(self.phase, Phase::Closed)
    }

    /// The last policy revision written.
    #[must_use]
    pub const fn revision(&self) -> u64 {
        self.sent
    }

    /// The last revision the broker applied, 0 before the first.
    #[must_use]
    pub const fn applied_revision(&self) -> u64 {
        self.applied
    }

    /// Whether the run is live and the broker holds the policy last written:
    /// what a launch may rely on.
    #[must_use]
    pub const fn current(&self) -> bool {
        self.live() && self.applied == self.sent
    }

    #[must_use]
    pub fn held(&self) -> usize {
        self.held.len()
    }

    /// Whether `agent` is registered with the broker.
    #[must_use]
    pub fn is_registered(&self, agent: &Key) -> bool {
        self.registered.contains(agent)
    }

    /// The earliest time a [`In::Tick`] changes anything, `None` once closed.
    #[must_use]
    pub fn next_deadline(&self) -> Option<u64> {
        if self.closed() {
            return None;
        }
        let mut next = self.next_beat.min(self.last_heard + LOSS);
        if matches!(self.phase, Phase::Starting { .. }) {
            next = next.min(self.started + READY);
        }
        if let Some(since) = self.pending_since {
            next = next.min(since + APPLIED);
        }
        if let Some(held) = self.held.next_deadline() {
            next = next.min(held);
        }
        if let Some((_, at)) = self.registering.iter().min_by_key(|(_, at)| *at) {
            next = next.min(at + REGISTER);
        }
        // O(a) for at most MAX_ANSWERED answers.
        if let Some(due) = self.answered.values().map(|(_, due, _)| *due).min() {
            next = next.min(due);
        }
        Some(next)
    }

    /// Applies one event at `now`. O(f + h) for the frame's findings and the
    /// held calls.
    pub fn step(&mut self, input: In, now: u64) -> Vec<Out> {
        let mut out = Vec::new();
        if self.closed() {
            // Nothing is written, delivered or answered after the end. A reply
            // and a register still get their answer.
            match input {
                In::Reply { .. } => out.push(Out::Replied(Err(ReplyRefusal::NotLive))),
                In::Register { agent, .. } => out.push(Out::RegisterRefused(agent)),
                _ => {}
            }
            return out;
        }
        match input {
            In::Frame(frame) => {
                self.last_heard = now;
                self.frame(frame, now, &mut out);
            }
            In::Violation => {
                self.close(Close::Protocol("a frame the desktop cannot read"), &mut out);
            }
            In::Policy(snapshot) => self.policy(snapshot, now, &mut out),
            In::Reply {
                id,
                revision,
                choice,
                confirm,
                wait_until,
            } => {
                let due = (now + DELIVERY).min(wait_until);
                self.reply(id, revision, choice, confirm.as_deref(), due, &mut out);
            }
            In::Register {
                agent,
                session,
                name,
            } => self.register(agent, session, name, now, &mut out),
            In::Unregister { agent } => self.unregister(agent, &mut out),
            In::Tick => self.tick(now, &mut out),
            In::Lost => self.close(Close::ChannelLost, &mut out),
            In::Stop => self.close(Close::Stopped, &mut out),
            In::PolicyUnavailable => self.close(Close::PolicyUnavailable, &mut out),
            In::Recorded {
                id,
                revision,
                outcome,
                status,
            } => {
                if self.answered.contains_key(&id) && status == RecordStatus::Recorded {
                    self.committed.insert(id, (revision, outcome));
                }
                out.push(Out::Write(ToBroker::CallAck {
                    id,
                    revision,
                    outcome,
                    status,
                }));
            }
            In::Finalized { finished, status } => {
                if status != RecordStatus::Recorded {
                    self.close(
                        if status == RecordStatus::RecordingBacklog {
                            Close::RecordingBacklog
                        } else {
                            Close::RecordingFailed
                        },
                        &mut out,
                    );
                    return out;
                }
                let same_request = self
                    .answer_keys
                    .remove(&finished.id.0)
                    .is_some_and(|key| key == finished.request);
                let committed = self.committed.remove(&finished.id.0)
                    == Some((finished.revision.0, finished.outcome));
                if let Some((choice, _, answered_revision)) = self.answered.remove(&finished.id.0) {
                    let acted = same_request
                        && committed
                        && finished.revision.0 == answered_revision
                        && match (choice, finished.outcome) {
                            (Choice::Allow, Outcome::Allowed) => true,
                            (Choice::Deny, Outcome::Denied) => {
                                finished.reason.as_str() == DENIED_BY_USER
                            }
                            _ => false,
                        };
                    if acted {
                        out.push(Out::Delivered(finished.id.0));
                    } else {
                        let why = Why::from_broker(finished.reason.as_str());
                        out.push(Out::Undelivered {
                            id: finished.id.0,
                            refusal: ReplyRefusal::Ended(why),
                            why,
                        });
                    }
                }
            }
            In::RecordingError(status) => self.close(
                if status == RecordStatus::RecordingBacklog {
                    Close::RecordingBacklog
                } else {
                    Close::RecordingFailed
                },
                &mut out,
            ),
            In::SpoolRecorded {
                epoch,
                upto,
                status,
            } => match status {
                RecordStatus::Recorded => out.push(Out::Write(ToBroker::SpoolAck { epoch, upto })),
                RecordStatus::RecordingFailed => self.close(Close::RecordingFailed, &mut out),
                RecordStatus::RecordingBacklog => self.close(Close::RecordingBacklog, &mut out),
            },
        }
        out
    }

    fn withdrawn(&self, id: u64, why: Why) -> Out {
        Out::Withdrawn {
            id: ApprovalId { run: self.run, id },
            why,
        }
    }

    fn close(&mut self, why: Close, out: &mut Vec<Out>) {
        self.phase = Phase::Closed;
        for id in self.held.drain() {
            out.push(self.withdrawn(id, Why::GuardLinkLost));
        }
        for (agent, _) in std::mem::take(&mut self.registering) {
            out.push(Out::RegisterRefused(agent));
        }
        self.registered.clear();
        self.answered.clear();
        self.committed.clear();
        self.answer_keys.clear();
        self.pending_since = None;
        out.push(Out::Close(why));
    }

    fn tick(&mut self, now: u64, out: &mut Vec<Out>) {
        if matches!(self.phase, Phase::Starting { .. }) && now >= self.started + READY {
            return self.close(Close::StartTimeout, out);
        }
        if now >= self.last_heard + LOSS {
            return self.close(Close::HeartbeatLost, out);
        }
        if self
            .pending_since
            .is_some_and(|since| now >= since + APPLIED)
        {
            return self.close(Close::PolicyNotApplied, out);
        }
        for id in self.held.expire(now) {
            out.push(self.withdrawn(id, Why::NoAnswer));
        }
        let late: Vec<u64> = self
            .answered
            .iter()
            .filter(|(_, (_, due, _))| now >= *due)
            .map(|(id, _)| *id)
            .collect();
        for id in late {
            self.answered.remove(&id);
            self.committed.remove(&id);
            self.answer_keys.remove(&id);
            out.push(Out::Undelivered {
                id,
                refusal: ReplyRefusal::Unconfirmed,
                why: Why::Unconfirmed,
            });
        }
        let (late, waiting): (Vec<_>, Vec<_>) = std::mem::take(&mut self.registering)
            .into_iter()
            .partition(|(_, at)| now >= at + REGISTER);
        self.registering = waiting;
        for (agent, _) in late {
            // The broker may still add it: take it back.
            out.push(Out::Write(ToBroker::Unregister {
                agent: agent.clone(),
            }));
            out.push(Out::RegisterRefused(agent));
        }
        if now >= self.next_beat {
            self.beat_seq += 1;
            self.next_beat = now + HEARTBEAT_EVERY;
            out.push(Out::Write(ToBroker::Heartbeat {
                seq: self.beat_seq,
                revision: self.sent,
            }));
        }
    }

    fn policy(&mut self, snapshot: Snapshot, now: u64, out: &mut Vec<Out>) {
        // Revisions only grow (invariant 5). The first policy was written by
        // `start`.
        if snapshot.revision <= self.sent {
            return;
        }
        // Invariant 2: the table is empty before the frame that changes the
        // policy is written.
        for id in self.held.drain() {
            out.push(self.withdrawn(id, Why::PolicyChanged));
        }
        self.sent = snapshot.revision;
        self.confirm.clone_from(&snapshot.confirm_name);
        self.pending_since.get_or_insert(now);
        out.push(Out::Write(ToBroker::Policy {
            revision: snapshot.revision,
            active: snapshot.active,
            allow: snapshot.allow,
            deny: snapshot.deny,
        }));
    }

    fn reply(
        &mut self,
        id: u64,
        revision: u64,
        choice: Choice,
        confirm: Option<&str>,
        due: u64,
        out: &mut Vec<Out>,
    ) {
        if !self.live() || self.sent != self.applied {
            out.push(Out::Replied(Err(ReplyRefusal::NotLive)));
            return;
        }
        let Found::Held(entry) = self.held.get(id) else {
            out.push(Out::Replied(Err(ReplyRefusal::Unknown)));
            return;
        };
        // The revision names the policy the user answered under: the call's,
        // the last one written and the last one applied, which are one.
        if entry.revision != revision || revision != self.sent {
            out.push(Out::Replied(Err(ReplyRefusal::Revision)));
            return;
        }
        // An Allow on a host that asks for its typed name needs it; a Deny never
        // does. The call stays held when the name is wrong, so the user can try
        // again.
        if choice == Choice::Allow
            && let Some(name) = &self.confirm
            && confirm != Some(name.as_str())
        {
            out.push(Out::Replied(Err(ReplyRefusal::Confirm)));
            return;
        }
        self.held.remove(id);
        self.answer_keys.insert(id, entry.request);
        self.answered.insert(id, (choice, due, revision));
        if self.answered.len() > MAX_ANSWERED
            && let Some((oldest, _)) = self.answered.pop_first()
        {
            self.committed.remove(&oldest);
            self.answer_keys.remove(&oldest);
            out.push(Out::Undelivered {
                id: oldest,
                refusal: ReplyRefusal::Unconfirmed,
                why: Why::Unconfirmed,
            });
        }
        out.push(Out::Write(ToBroker::Answer {
            id,
            revision,
            decision: choice,
        }));
        out.push(Out::Replied(Ok(())));
    }

    fn register(
        &mut self,
        agent: Key,
        session: Option<Key>,
        name: String,
        now: u64,
        out: &mut Vec<Out>,
    ) {
        if !self.live() {
            out.push(Out::RegisterRefused(agent));
            return;
        }
        if self.registered.contains(&agent) {
            out.push(Out::Registered(agent));
            return;
        }
        let waiting = self.registering.iter().any(|(key, _)| key == &agent);
        if waiting || self.registered.len() + self.registering.len() >= MAX_AGENTS {
            out.push(Out::RegisterRefused(agent));
            return;
        }
        self.registering.push((agent.clone(), now));
        out.push(Out::Write(ToBroker::Register {
            agent,
            session,
            name,
        }));
    }

    fn unregister(&mut self, agent: Key, out: &mut Vec<Out>) {
        let known = self.registered.remove(&agent);
        let waiting = self.registering.iter().any(|(key, _)| key == &agent);
        self.registering.retain(|(key, _)| key != &agent);
        if !known && !waiting {
            return;
        }
        if waiting {
            // Whoever waits for the answer is told it will not come, so the
            // same agent can be registered again.
            out.push(Out::RegisterRefused(agent.clone()));
        }
        for id in self.held.remove_agent(&agent) {
            out.push(self.withdrawn(id, Why::AgentEnded));
        }
        out.push(Out::Write(ToBroker::Unregister { agent }));
    }

    fn frame(&mut self, frame: FromBroker, now: u64, out: &mut Vec<Out>) {
        if let Phase::Starting { hello: None, .. } = self.phase {
            // The first frame is `hello`, and `hello` comes once.
            let FromBroker::Hello {
                protocol,
                version,
                os,
                arch,
                spool,
                helper,
            } = frame
            else {
                return self.close(Close::Protocol("the first frame is not hello"), out);
            };
            if protocol.0 != self.expected.protocol || protocol.0 != HELPER_PROTOCOL {
                return self.close(Close::HelperMismatch("helper protocol differs"), out);
            }
            if version.as_str() != self.expected.version {
                return self.close(Close::HelperMismatch("helper version differs"), out);
            }
            if os.as_str() != self.expected.os || arch.as_str() != self.expected.arch {
                return self.close(Close::HelperMismatch("helper target differs"), out);
            }
            if helper.sha256.as_str() != self.expected.sha256 {
                return self.close(Close::HelperMismatch("helper binary differs"), out);
            }
            if !is_plain_path(spool.as_str()) {
                return self.close(Close::Protocol("a spool path a hook cannot take"), out);
            }
            self.phase = Phase::Starting {
                hello: Some(spool.as_str().to_owned()),
                bound: None,
            };
            return;
        }
        match frame {
            FromBroker::Hello { .. } => self.close(Close::Protocol("a second hello"), out),
            FromBroker::Bound { socket } => self.bound(socket.as_str(), out),
            FromBroker::Applied { revision } => self.applied(revision.0, now, out),
            FromBroker::Heartbeat { seq } => {
                if seq.0 == 0 || seq.0 > self.beat_seq {
                    self.close(Close::Protocol("a heartbeat the desktop never sent"), out);
                }
            }
            FromBroker::Held(call) => self.held_call(call, now, out),
            FromBroker::Cancelled { id, reason } => {
                let why = Why::from_broker(reason.as_str());
                if self.held.remove(id.0).is_some() {
                    out.push(self.withdrawn(id.0, why));
                } else if let Some((choice, _, _)) = self.answered.get(&id.0).copied() {
                    // The helper writes `cancelled` and then its record for
                    // every held call it denies, the user's Deny included. That
                    // one is the answer acted on: its record, or the delivery
                    // deadline, settles it. Any other reason ended the call
                    // before the helper read the answer.
                    if !(choice == Choice::Deny && reason.as_str() == DENIED_BY_USER) {
                        self.answered.remove(&id.0);
                        self.committed.remove(&id.0);
                        self.answer_keys.remove(&id.0);
                        out.push(Out::Undelivered {
                            id: id.0,
                            refusal: ReplyRefusal::Ended(why),
                            why,
                        });
                    }
                }
            }
            FromBroker::Registered { agent } => self.registered_ack(agent, out),
            FromBroker::RegisterRefused { agent, .. } => {
                let before = self.registering.len();
                self.registering.retain(|(key, _)| key != &agent);
                if self.registering.len() != before {
                    out.push(Out::RegisterRefused(agent));
                }
            }
            FromBroker::Probe { agent } => {
                if self.registered.contains(&agent) {
                    out.push(Out::Probe(agent));
                }
            }
            FromBroker::Error { code } => self.close(Close::Broker(known_code(&code)), out),
            FromBroker::Call {
                call,
                outcome,
                reason,
            } => {
                let user = self
                    .answered
                    .get(&call.id.0)
                    .filter(|_| self.answer_keys.get(&call.id.0) == Some(&call.request))
                    .filter(|(_, _, rev)| *rev == call.revision.0)
                    .is_some_and(|(choice, _, _)| match (choice, outcome) {
                        (Choice::Allow, Outcome::Allowed) => true,
                        (Choice::Deny, Outcome::Denied) => reason.as_str() == DENIED_BY_USER,
                        _ => false,
                    });
                out.push(Out::RecordCall {
                    call,
                    outcome,
                    reason,
                    user,
                });
            }
            FromBroker::CallFinished(finished) => {
                let user =
                    self.answered
                        .get(&finished.id.0)
                        .is_some_and(|(choice, _, revision)| {
                            self.answer_keys.get(&finished.id.0) == Some(&finished.request)
                                && *revision == finished.revision.0
                                && match (choice, finished.outcome) {
                                    (Choice::Allow, Outcome::Allowed) => true,
                                    (Choice::Deny, Outcome::Denied) => {
                                        finished.reason.as_str() == DENIED_BY_USER
                                    }
                                    _ => false,
                                }
                        });
                out.push(Out::RecordFinished { finished, user });
            }
            FromBroker::Spooled {
                epoch,
                upto,
                dropped,
                records,
            } => {
                out.push(Out::RecordSpool {
                    epoch,
                    upto: upto.0,
                    dropped: dropped.map(|n| n.0),
                    records,
                });
            }
        }
    }

    fn bound(&mut self, socket: &str, out: &mut Vec<Out>) {
        // The broker binds the socket it was asked to bind, and a hook can take
        // the path as one word.
        if socket != self.expected.socket || !is_plain_path(socket) {
            return self.close(
                Close::Protocol("bound names a socket nobody asked for"),
                out,
            );
        }
        let Phase::Starting { bound, .. } = &mut self.phase else {
            return self.close(Close::Protocol("bound after the run was live"), out);
        };
        if bound.is_some() {
            return self.close(Close::Protocol("a second bound"), out);
        }
        *bound = Some(socket.to_owned());
        self.try_ready(out);
    }

    fn applied(&mut self, revision: u64, now: u64, out: &mut Vec<Out>) {
        // The broker applies frames in order: it may report a revision the
        // desktop wrote and has not seen applied, and no other.
        if revision <= self.applied || revision > self.sent {
            return self.close(
                Close::Protocol("applied names a revision never written"),
                out,
            );
        }
        self.applied = revision;
        self.pending_since = (self.applied < self.sent).then_some(now);
        self.try_ready(out);
    }

    fn try_ready(&mut self, out: &mut Vec<Out>) {
        let Phase::Starting {
            hello: Some(spool),
            bound: Some(socket),
        } = &self.phase
        else {
            return;
        };
        // Live on the policy the desktop wrote last, never on an older one.
        if self.applied == 0 || self.applied < self.sent {
            return;
        }
        let ready = Ready {
            socket: socket.clone(),
            spool: spool.clone(),
        };
        self.phase = Phase::Live;
        out.push(Out::Ready(ready));
    }

    fn held_call(&mut self, call: CallFields, now: u64, out: &mut Vec<Out>) {
        if !self.live() {
            return self.close(Close::Protocol("a held call before the run was live"), out);
        }
        let id = call.id.0;
        let revision = call.revision.0;
        if revision > self.sent {
            return self.close(
                Close::Protocol("a held call under a revision never written"),
                out,
            );
        }
        // Dropped, not shown: the call was held under a policy that is not the
        // one in force (invariant 2), or its agent is not one this run
        // registered. The broker denies both itself; the id is spent.
        if revision != self.sent
            || self.sent != self.applied
            || !self.registered.contains(&call.agent)
        {
            if self.held.skip(id).is_err() {
                self.close(Close::Protocol("a request id used twice"), out);
            }
            return;
        }
        let entry = Entry {
            revision,
            request: call.request.clone(),
            agent: call.agent.clone(),
            deadline: now + HOLD,
        };
        match self.held.insert(id, entry) {
            Ok(()) => {}
            Err(Refused::NotNew) => {
                return self.close(Close::Protocol("a request id used twice"), out);
            }
            Err(Refused::Full) => {
                return self.close(
                    Close::Protocol("more calls held than the broker allows"),
                    out,
                );
            }
        }
        out.push(Out::Approval(Approval {
            id: ApprovalId { run: self.run, id },
            revision,
            agent: call.agent,
            session: call.session,
            cwd: visible(call.cwd.as_str()),
            command: visible(call.command.as_str()),
            findings: call
                .findings
                .into_iter()
                .map(|f| (visible(f.rule.as_str()), visible(f.command.as_str())))
                .collect(),
            confirm_required: self.confirm.is_some(),
        }));
    }

    fn registered_ack(&mut self, agent: Key, out: &mut Vec<Out>) {
        let before = self.registering.len();
        self.registering.retain(|(key, _)| key != &agent);
        if self.registering.len() == before {
            // Nothing asked for it: the broker's word adds nobody.
            return;
        }
        self.registered.insert(agent.clone());
        out.push(Out::Registered(agent));
    }
}

/// The reason text of a `Line`, for a log that must hold no host text: only a
/// code the desktop knows is kept.
#[must_use]
pub fn known_code(line: &Line<64>) -> &'static str {
    match line.as_str() {
        "folder-unsafe" => "folder-unsafe",
        "socket-path-too-long" => "socket-path-too-long",
        "broker-busy" => "broker-busy",
        "protocol-error" => "protocol-error",
        "heartbeat-lost" => "heartbeat-lost",
        "queue-full" => "queue-full",
        "helper-changed" => "helper-changed",
        _ => "unknown",
    }
}
