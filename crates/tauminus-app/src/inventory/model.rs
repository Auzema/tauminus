// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a scan finds and what the inventory keeps of it (spec 6.1, ADR 0044).
//!
//! Invariants of [`HostSessions`], each tested in `tests.rs`:
//!
//! 1. A successful merge ([`HostSessions::apply_success`]) leaves exactly the
//!    sessions the scan listed. A session of the previous list that the scan
//!    lists again keeps its key and its place in the list and takes the new
//!    name, windows and panes (a rename updates in place). Keys the scan lists
//!    for the first time go last, in scan order. A key the scan no longer
//!    lists is dropped: the host said it is gone.
//! 2. A failed scan ([`HostSessions::apply_failure`]) changes the failure and
//!    nothing else: the sessions, the runtimes, the skipped count and the
//!    time of the last good scan stay as they were.
//! 3. A reason is one of [`Reason`], a closed set with fixed messages. Nothing
//!    a host printed becomes part of one.
//! 4. [`HostSessions::sessions`] never holds two records with one key.
//!
//! Cost: a merge is O(P + S) for P previous and S scanned sessions, with one
//! hash map keyed by [`SessionKey`].

use std::collections::HashMap;
use std::fmt;

use tauminus_domain::{DiscoveredSession, RuntimeKind, SessionKey};

/// Bytes of one scan's output, enforced while it is read (ADR 0044).
pub const MAX_OUTPUT: usize = 8 * 1024 * 1024;
/// Lines of one scan's output.
pub const MAX_LINES: usize = 20_000;
/// Characters of a session or window name that are kept.
pub const MAX_NAME_CHARS: usize = 128;
/// Panes kept for one window.
pub const MAX_PANES_PER_WINDOW: usize = 64;

/// Why a scan did not produce a list. The closed set: each code has one fixed
/// message and nothing a host or a program wrote is part of either.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Reason {
    Unreachable,
    NotConnected,
    ConnectFailed,
    TimedOut,
    NotStarted,
    /// More than [`MAX_OUTPUT`] bytes or [`MAX_LINES`] lines.
    Overflow,
    /// The output did not have the shape of a scan, or contradicted itself.
    BadOutput,
    /// The scan or tmux exited with an error that is not "no server".
    RuntimeFailed,
    Unsupported,
    /// The list was valid but does not fit in what is stored.
    TooLarge,
}

impl Reason {
    /// Every code, for the tests of the closed set.
    pub const ALL: [Self; 10] = [
        Self::Unreachable,
        Self::NotConnected,
        Self::ConnectFailed,
        Self::TimedOut,
        Self::NotStarted,
        Self::Overflow,
        Self::BadOutput,
        Self::RuntimeFailed,
        Self::Unsupported,
        Self::TooLarge,
    ];

    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Unreachable => "unreachable",
            Self::NotConnected => "not-connected",
            Self::ConnectFailed => "connect-failed",
            Self::TimedOut => "timed-out",
            Self::NotStarted => "not-started",
            Self::Overflow => "overflow",
            Self::BadOutput => "bad-output",
            Self::RuntimeFailed => "runtime-failed",
            Self::Unsupported => "unsupported",
            Self::TooLarge => "too-large",
        }
    }

    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|reason| reason.code() == code)
    }

    #[must_use]
    pub const fn message(self) -> &'static str {
        match self {
            Self::Unreachable => "The host could not be reached",
            Self::NotConnected => "Not connected",
            Self::ConnectFailed => "The connection could not be opened",
            Self::TimedOut => "The host did not answer within 15 s",
            Self::NotStarted => "The scan could not be started on the host",
            Self::Overflow => "The session list is larger than 8 MiB or 20 000 lines",
            Self::BadOutput => "The host answered in a form that could not be read",
            Self::RuntimeFailed => "tmux exited with an error",
            Self::Unsupported => "Scanning sessions is not supported on this host",
            Self::TooLarge => "The session list is too large to keep",
        }
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

/// What the scan saw of one runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeState {
    Running,
    /// Installed, no server. Not an error and not a failed scan.
    NotRunning,
    Absent,
}

impl RuntimeState {
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::NotRunning => "not-running",
            Self::Absent => "absent",
        }
    }

    #[must_use]
    pub fn from_code(code: &str) -> Option<Self> {
        [Self::Running, Self::NotRunning, Self::Absent]
            .into_iter()
            .find(|state| state.code() == code)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeFact {
    pub kind: RuntimeKind,
    pub state: RuntimeState,
    /// A version token such as `3.4`, after the shape filter of the adapter.
    pub version: Option<String>,
}

/// One pane, with the directory it started in and the one it is in now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaneRecord {
    /// Index of the window the pane is in.
    pub window: u32,
    /// The runtime's id of the pane, such as `%3`.
    pub id: String,
    pub pid: u32,
    pub dead: bool,
    pub start_dir: Option<String>,
    pub current_dir: Option<String>,
}

/// A session as the inventory keeps it: what placement needs
/// ([`DiscoveredSession`]) and what verification and display need.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub session: DiscoveredSession,
    /// `#{session_created}`, the second fact beside the key (ADR 0044).
    pub witness: u64,
    /// Clients attached to the session when it was scanned.
    pub attached: u32,
    pub panes: Vec<PaneRecord>,
}

/// What one scan produced.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ScanFacts {
    pub runtimes: Vec<RuntimeFact>,
    pub sessions: Vec<SessionRecord>,
    /// Lines or fields the parser could not read and left out.
    pub skipped: u32,
}

/// How the last scan failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    pub reason: Reason,
    pub at_ms: i64,
}

/// Everything the inventory knows of one host's sessions.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostSessions {
    /// The login the facts were observed under. Facts for another binding are
    /// never returned.
    pub binding: Option<String>,
    /// When the last successful scan ended.
    pub scanned_ms: Option<i64>,
    pub runtimes: Vec<RuntimeFact>,
    pub sessions: Vec<SessionRecord>,
    pub skipped: u32,
    pub failure: Option<Failure>,
}

impl HostSessions {
    #[must_use]
    pub fn empty(binding: Option<String>) -> Self {
        Self {
            binding,
            ..Self::default()
        }
    }

    /// Replaces the lists with the scan's, keeping the place of each key that
    /// was there before. Returns how many keys are new. Invariant 1.
    ///
    /// A key that `facts` lists twice keeps its last record, so invariant 4
    /// holds for any input; the adapter refuses such a listing before.
    pub fn apply_success(&mut self, facts: ScanFacts, now_ms: i64) -> u32 {
        let mut fresh: HashMap<SessionKey, SessionRecord> =
            HashMap::with_capacity(facts.sessions.len());
        let mut order: Vec<SessionKey> = Vec::with_capacity(facts.sessions.len());
        for record in facts.sessions {
            let key = record.session.key.clone();
            if fresh.insert(key.clone(), record).is_none() {
                order.push(key);
            }
        }
        let mut next = Vec::with_capacity(order.len());
        for old in &self.sessions {
            if let Some(record) = fresh.remove(&old.session.key) {
                next.push(record);
            }
        }
        let kept = next.len();
        for key in order {
            if let Some(record) = fresh.remove(&key) {
                next.push(record);
            }
        }
        let new = next.len() - kept;
        self.sessions = next;
        self.runtimes = facts.runtimes;
        self.skipped = facts.skipped;
        self.scanned_ms = Some(now_ms);
        self.failure = None;
        u32::try_from(new).unwrap_or(u32::MAX)
    }

    /// Records a failed scan and changes nothing else. Invariant 2.
    pub fn apply_failure(&mut self, reason: Reason, now_ms: i64) {
        self.failure = Some(Failure {
            reason,
            at_ms: now_ms,
        });
    }
}
