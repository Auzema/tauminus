// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The session path's side of the producer (issue #1046, ADR 0051): what a
//! local session tells the observer, and how it gets there without slowing
//! the session.
//!
//! [`Feed`] is set on the [`SessionManager`](crate::SessionManager) once.
//! Each local session claims its pane in the attach path, before its handle
//! reaches the view ([`Feed::attach`]), and a pane the observer owns gets a
//! [`PaneFeed`]. The session calls it with what the view is shown, the
//! same batches the taps hear, and with each write it accepts. It is not a
//! reader of its own and keeps no text: two scanners whose state is a mode
//! and a few bytes find OSC 133 marks ([`MarkScanner`]) and interactive
//! mode switches ([`ModeScanner`]), and a write is only looked at for a
//! line end.
//!
//! OSC 7501 status reports come from the session's one scanner of them
//! ([`PaneStatus`]), and the feed puts them into the session's records in
//! output order with the marks: a return to the prompt, each OSC 133 `D` or
//! primary `A`, ends the reports of the command that ran. No question text
//! is kept. [`Observed::Status`] only says that a change waits in the
//! records; the observer drains them once the pane's run is found, so
//! reports that came before are kept and shown then (ADR 0051, #1181). The
//! feed says whether a batch asked the status query; the session answers it.
//! Notifications and BEL are not evidence of an observed run's activity and
//! go nowhere.
//!
//! What it finds goes out as [`Observed`] items on one bounded queue
//! ([`EVIDENCE_QUEUE`]), with `try_send`: the pump and the writers never
//! wait for the observer. A full queue loses the item and every later one
//! until a [`Observed::Resync`] fits, which tells the observer to drop the
//! pane's evidence and start again from the modes the output set, so no
//! window opens on half the evidence. Claims and session ends go on a
//! queue of their own that is never full: one item at each end of a
//! session, so it holds at most two per session alive.
//!
//! Each line a write ends outside a bracketed paste is one submit, a CRLF
//! once, up to [`MAX_SUBMITS`] for one write. A prompt return is sent once per return:
//! at the first `D` or primary `A` after a submit or a command start, and
//! not again until the next one, so the `D` and the `A` of one return are
//! one event, with or without `C` ([`Evidence::PromptReturn`] has the
//! contract and its limits). In a shell that never sends `C` the `D` is
//! kept, not dropped: dropping it would count each return no better and
//! would lose every return of a shell that sends `D` without `A`. Counting
//! each primary `A` instead would make a prompt redrawn in place (Ctrl+L,
//! a resize, an asynchronous prompt) a return. What such a shell does not
//! show is a line typed ahead starting: nothing takes the pane off the
//! prompt, so that command's own return is not sent.
//!
//! A mode switched on by a command the shell runs is fresh: one that came
//! after a submit or a command start (OSC 133 `C`), with no prompt return
//! (`D`, or a primary `A`) since. One the shell switched on at its prompt,
//! or before its first command, is inherited, and counts for nothing (a
//! line editor turns bracketed paste on at each prompt). A shell without
//! marks never returns to its prompt here, so after its first command
//! every switch is fresh; the tracker's reads tell its prompt from a CLI.
//!
//! The modes the running command switched on are kept apart from those on
//! at all: a mode one command left on (a CLI killed hard) gives the next
//! command an edge when it switches the mode on again. A program that
//! switches a mode on again while it is on, as a TUI redrawing does, gives
//! none. The set is cleared at each command start and prompt return, so a
//! shell without marks that a CLI left a mode on in gives the next CLI no
//! edge for that mode. A resync reports this set, never the shell's own
//! modes.
//!
//! A lost item is made up for by the next item the session has: a pane
//! whose only evidence was lost waits for its next line, mark or switch.
//!
//! The scanning runs on the session's pump, as the outputs tap's does: it
//! reads each byte once, and copying the output to another task would cost
//! more than reading it. Process reads, matching and IPC stay with the
//! observer's task.

use std::sync::{Arc, Mutex, PoisonError};

use tauminus_domain::interactive_modes::{ModeScanner, Modes, Switch};
use tauminus_domain::osc_status::{OscSignal, StatusReport};
use tauminus_domain::shell_marks::{Mark, MarkScanner, ScanEvent};
use tauminus_domain::{HostRef, SessionId, SessionKind, SessionMeta};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::engine::Evidence;
use super::{DetectorClaim, ObservationHub, PaneAttach};
use crate::pane_status::PaneStatus;
use crate::ports::{ConnectionInstance, PaneBinding, ProbeRoot, RunGeneration};

/// Evidence items queued for the observer, across every session.
pub const EVIDENCE_QUEUE: usize = 1024;

/// A session's claim and end, for the observer's task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lifecycle {
    /// The observer owns the pane from `generation`. Its session started
    /// `at`, with every interactive mode off.
    Track {
        session: SessionId,
        root: ProbeRoot,
        generation: RunGeneration,
        at: Instant,
        /// The session's OSC 7501 records.
        status: Arc<PaneStatus>,
    },
    /// The session ended. Its claim, whatever it was, is the observer's to
    /// release.
    Ended { session: SessionId },
}

/// What a session's output or input showed, for the observer's task.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observed {
    Evidence {
        session: SessionId,
        evidence: Evidence,
        at: Instant,
    },
    /// Evidence for the session was lost to a full queue: drop what the
    /// pane gathered and start again. `interactive` is whether the running
    /// command switched a mode on: the shell's own modes never count.
    Resync {
        session: SessionId,
        interactive: bool,
        at: Instant,
    },
    /// The session's OSC 7501 records have a change to drain.
    Status { session: SessionId, at: Instant },
}

impl Observed {
    pub const fn session(&self) -> SessionId {
        match self {
            Self::Evidence { session, .. }
            | Self::Resync { session, .. }
            | Self::Status { session, .. } => *session,
        }
    }
}

/// The observer task's ends of the queues.
#[derive(Debug)]
pub struct FeedQueues {
    pub lifecycle: mpsc::UnboundedReceiver<Lifecycle>,
    pub evidence: mpsc::Receiver<Observed>,
}

/// Claims local panes as they attach and makes their feeds.
#[derive(Debug)]
pub struct Feed {
    hub: Arc<ObservationHub>,
    lifecycle: mpsc::UnboundedSender<Lifecycle>,
    evidence: mpsc::Sender<Observed>,
}

impl Feed {
    pub fn new(hub: Arc<ObservationHub>) -> (Self, FeedQueues) {
        Self::with_capacity(hub, EVIDENCE_QUEUE)
    }

    pub fn with_capacity(hub: Arc<ObservationHub>, capacity: usize) -> (Self, FeedQueues) {
        let (lifecycle, lifecycle_rx) = mpsc::unbounded_channel();
        let (evidence, evidence_rx) = mpsc::channel(capacity);
        (
            Self {
                hub,
                lifecycle,
                evidence,
            },
            FeedQueues {
                lifecycle: lifecycle_rx,
                evidence: evidence_rx,
            },
        )
    }

    /// Claims the pane of a session attaching now. Only a local session is
    /// claimed: another transport's pane keeps the original path and has no
    /// claim. `None` unless the observer owns the pane; a claimed session
    /// is then reported through [`Self::ended`] all the same.
    pub fn attach(
        &self,
        session: SessionId,
        meta: &SessionMeta,
        root: Option<ProbeRoot>,
    ) -> Option<Arc<PaneFeed>> {
        if meta.kind != SessionKind::Local {
            return None;
        }
        let claim = self.hub.claim(PaneAttach {
            binding: PaneBinding {
                host: HostRef::Local,
                instance: ConnectionInstance::LOCAL,
                session,
                pane: None,
            },
            root,
            managed: meta.agent,
        });
        let (DetectorClaim::Observer { generation }, Some(root)) = (claim, root) else {
            return None;
        };
        let status = Arc::<PaneStatus>::default();
        let _ = self.lifecycle.send(Lifecycle::Track {
            session,
            root,
            generation,
            at: Instant::now(),
            status: Arc::clone(&status),
        });
        Some(Arc::new(PaneFeed {
            session,
            status,
            evidence: self.evidence.clone(),
            state: Mutex::new(PaneState::default()),
            paste: Mutex::new(Paste::default()),
        }))
    }

    /// A session attached while the feed was set ended.
    pub fn ended(&self, session: SessionId, kind: SessionKind) {
        if kind == SessionKind::Local {
            let _ = self.lifecycle.send(Lifecycle::Ended { session });
        }
    }
}

/// The most [`Evidence::Submit`] one write sends: more lines than this typed
/// ahead in one write are counted as this many.
pub const MAX_SUBMITS: usize = 8;

/// Where the input stands in a bracketed paste, across writes: the
/// terminal brackets a paste only when the line editor turned bracketed
/// paste on, and that editor inserts a pasted line end rather than running
/// the line. A large paste reaches the PTY in several writes.
#[derive(Debug, Default)]
struct Paste {
    /// Inside `ESC [ 200 ~` ... `ESC [ 201 ~`.
    inside: bool,
    /// How much of a bracket the last write ended in.
    matched: usize,
    /// The last byte outside a paste was a CR, so an LF after it, in this
    /// write or the next, ends the same line.
    after_cr: bool,
}

impl Paste {
    /// `ESC [ 2 0`, then `0` or `1`, then `~`.
    const PREFIX: &'static [u8] = b"\x1b[20";

    /// How many lines `bytes` end outside a paste: each CR or LF, with a
    /// CRLF counted once, also across two writes.
    fn submits(&mut self, bytes: &[u8]) -> usize {
        let mut lines = 0;
        for &byte in bytes {
            self.bracket(byte);
            if self.inside {
                self.after_cr = false;
                continue;
            }
            match byte {
                b'\r' => lines += 1,
                b'\n' if !self.after_cr => lines += 1,
                _ => {}
            }
            self.after_cr = byte == b'\r';
        }
        lines
    }

    fn bracket(&mut self, byte: u8) {
        let prefix = Self::PREFIX.len();
        self.matched = match (self.matched, byte) {
            (at, _) if at < prefix && byte == Self::PREFIX[at] => at + 1,
            (at, b'0' | b'1') if at == prefix => {
                // The digit picks the bracket; `~` confirms it below.
                prefix + 1 + usize::from(byte == b'1')
            }
            (at, b'~') if at > prefix => {
                self.inside = at == prefix + 1;
                0
            }
            (_, 0x1b) => 1,
            _ => 0,
        };
    }
}

/// What one scanner found in a batch, before it is merged in output order.
enum Found {
    Mark(Mark),
    Switch(Switch),
    Report(StatusReport),
}

/// What a batch gives, in output order: evidence for the observer, before
/// each kind is collapsed to its last, and reports for the records.
enum Pending {
    Evidence(Evidence),
    Report(StatusReport),
    /// A return to the prompt ends the reports of the command that ran.
    Returned,
}

/// A shell integration mark's evidence, as it moves the pane between its
/// prompt and a command.
fn mark_evidence(state: &mut PaneState, mark: Mark, batch: &mut Vec<Pending>) {
    match mark {
        Mark::Output => {
            state.at_prompt = false;
            state.fresh = Modes::default();
            batch.push(Pending::Evidence(Evidence::CommandStart));
        }
        Mark::Done { .. } | Mark::Prompt { secondary: false } => {
            batch.push(Pending::Returned);
            // `D` and the `A` after it are one return.
            if !state.at_prompt {
                state.at_prompt = true;
                state.fresh = Modes::default();
                batch.push(Pending::Evidence(Evidence::PromptReturn));
            }
        }
        Mark::Prompt { secondary: true } | Mark::Input | Mark::Unreadable => {}
    }
}

/// A mode switch's evidence: an edge the running command made fresh, or
/// one at the prompt.
fn switch_evidence(state: &mut PaneState, switch: Switch, batch: &mut Vec<Pending>) {
    let turned_on = state.modes.apply(switch);
    if !switch.on {
        state.fresh.apply(switch);
    } else if !state.at_prompt {
        // The first time the running command switches it on.
        if state.fresh.apply(switch) {
            batch.push(Pending::Evidence(Evidence::ModeEdge { fresh: true }));
        }
    } else if turned_on {
        batch.push(Pending::Evidence(Evidence::ModeEdge { fresh: false }));
    }
}

/// One observed session's scanners and its end of the evidence queue.
#[derive(Debug)]
pub struct PaneFeed {
    session: SessionId,
    status: Arc<PaneStatus>,
    evidence: mpsc::Sender<Observed>,
    state: Mutex<PaneState>,
    /// Kept apart from `state`: input never waits for an output scan.
    paste: Mutex<Paste>,
}

#[derive(Debug)]
struct PaneState {
    marks: MarkScanner,
    switches: ModeScanner,
    /// Every mode on, as the output set them.
    modes: Modes,
    /// The modes switched on since the running command started; none at
    /// the prompt.
    fresh: Modes,
    /// No submit or command start since the last prompt return, or since
    /// the session started: a mode switched on now is the shell's own.
    at_prompt: bool,
    /// An item was lost; a resync goes before the next.
    lost: bool,
    /// The latest status notice that found no room. The records keep the
    /// changes, so losing it owes no resync: it is sent again once there is
    /// room, unless a newer one replaced it.
    held: Option<Observed>,
    found_marks: Vec<ScanEvent>,
    found_switches: Vec<(usize, Switch)>,
    found_reports: Vec<(usize, OscSignal)>,
}

impl Default for PaneState {
    fn default() -> Self {
        Self {
            marks: MarkScanner::new(),
            switches: ModeScanner::new(),
            modes: Modes::default(),
            fresh: Modes::default(),
            at_prompt: true,
            held: None,
            lost: false,
            found_marks: Vec::new(),
            found_switches: Vec::new(),
            found_reports: Vec::new(),
        }
    }
}

/// The most a scan buffer keeps between batches: a batch dense with
/// escapes may grow one far past what ordinary output needs.
const KEPT_CAPACITY: usize = 256;

impl PaneState {
    fn shrink(&mut self) {
        self.found_marks.clear();
        self.found_switches.clear();
        self.found_reports.clear();
        self.found_marks.shrink_to(KEPT_CAPACITY);
        self.found_switches.shrink_to(KEPT_CAPACITY);
        self.found_reports.shrink_to(KEPT_CAPACITY);
    }
}

impl PaneFeed {
    /// The session's OSC 7501 scanner and records.
    pub fn status(&self) -> &Arc<PaneStatus> {
        &self.status
    }

    /// The view is shown `bytes`. Called on the session's pump. Returns
    /// whether they asked the status query.
    pub fn output(&self, bytes: &[u8]) -> bool {
        let mut state = self.lock();
        let state = &mut *state;
        // A notice held for room goes first: it is older than this chunk.
        self.flush(state);
        state.found_marks.clear();
        state.found_switches.clear();
        let _ = state.marks.scan(bytes, &mut state.found_marks);
        state.switches.scan(bytes, &mut state.found_switches);
        self.status.scan(bytes, &mut state.found_reports);
        if state.found_marks.is_empty()
            && state.found_switches.is_empty()
            && state.found_reports.is_empty()
        {
            return false;
        }
        let at = Instant::now();
        // In output order: no two of them end at the same byte.
        let mut found: Vec<(usize, Found)> = Vec::new();
        found.extend(state.found_marks.iter().filter_map(|event| match *event {
            ScanEvent::Mark { mark, end, .. } => Some((end, Found::Mark(mark))),
            // The mode scanner is the one that reads modes: it also knows
            // the 47 and 1047 forms, C1 CSI, CAN/SUB and RIS.
            ScanEvent::AltScreen { .. } => None,
        }));
        found.extend(
            state
                .found_switches
                .iter()
                .map(|&(end, switch)| (end, Found::Switch(switch))),
        );
        let mut asked = false;
        found.extend(
            state
                .found_reports
                .drain(..)
                .filter_map(|(end, signal)| match signal {
                    OscSignal::StatusQuery => {
                        asked = true;
                        None
                    }
                    OscSignal::Status(report) => Some((end, Found::Report(report))),
                    OscSignal::Notification(_) | OscSignal::Bell => None,
                }),
        );
        found.sort_by_key(|&(end, _)| end);
        let mut batch = Vec::new();
        for (_, item) in found {
            match item {
                Found::Mark(mark) => mark_evidence(state, mark, &mut batch),
                Found::Switch(switch) => switch_evidence(state, switch, &mut batch),
                Found::Report(mut report) => {
                    // No text is kept.
                    report.question = None;
                    batch.push(Pending::Report(report));
                }
            }
        }
        // Of each kind of evidence only the last counts: a flood of marks in
        // one batch is one item each, and the reports one notice, so no
        // pane fills the shared queue.
        let mut changed = false;
        let mut kept: Vec<Evidence> = Vec::new();
        for item in batch {
            match item {
                Pending::Evidence(evidence) => {
                    kept.retain(|&earlier| earlier != evidence);
                    kept.push(evidence);
                }
                Pending::Report(report) => changed |= self.status.report(report),
                Pending::Returned => {
                    self.status.records().reset();
                    changed = false;
                }
            }
        }
        for evidence in kept {
            self.send(state, evidence, at);
        }
        if changed {
            let item = Observed::Status {
                session: self.session,
                at,
            };
            self.queue(state, item, at);
        }
        state.shrink();
        asked
    }

    /// The session's records changed by other than its output: its holder
    /// painted them. No output may follow, so with no room the notice waits
    /// for it in a task of its own. Called on the session's pump.
    pub fn reported(&self) {
        let item = Observed::Status {
            session: self.session,
            at: Instant::now(),
        };
        if let Some(item) = self.try_offer(item) {
            let queue = self.evidence.clone();
            tokio::spawn(async move {
                // A gone observer reads nothing.
                let _ = queue.send(item).await;
            });
        }
    }

    /// How many lines input the session is about to write submits: each CR
    /// or LF outside a bracketed paste, a CRLF once ([`Evidence::Submit`]).
    /// A secret is never passed here. Called with the input, before
    /// [`Self::submitted_lines`].
    pub fn submits(&self, bytes: &[u8]) -> usize {
        self.paste
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .submits(bytes)
    }

    /// The session accepted a write that [`Self::submits`]: typed, sent as
    /// bytes or pasted.
    pub fn submitted(&self) {
        self.submitted_lines(1);
    }

    /// The session accepted a write that submits `lines` lines: one
    /// [`Evidence::Submit`] each, at most [`MAX_SUBMITS`], so a long paste
    /// without brackets cannot fill the queue.
    pub fn submitted_lines(&self, lines: usize) {
        let mut state = self.lock();
        state.at_prompt = false;
        let at = Instant::now();
        for _ in 0..lines.min(MAX_SUBMITS) {
            self.send(&mut state, Evidence::Submit, at);
        }
    }

    fn send(&self, state: &mut PaneState, evidence: Evidence, at: Instant) {
        // The resync stands for the evidence it replaced, this item
        // included: the running command's modes are what it reports.
        let edge = matches!(evidence, Evidence::ModeEdge { .. });
        let item = Observed::Evidence {
            session: self.session,
            evidence,
            at,
        };
        if self.resynced(state, at) && edge {
            return;
        }
        if !state.lost && !self.offer(item) {
            state.lost = true;
        }
    }

    /// A status notice: the latest one waits for room, the others are
    /// replaced by it.
    fn queue(&self, state: &mut PaneState, item: Observed, at: Instant) {
        self.resynced(state, at);
        state.held = Some(item);
        self.flush(state);
    }

    /// Sends the held notice, after any resync owed, when there is room.
    fn flush(&self, state: &mut PaneState) {
        if state.lost {
            return;
        }
        if let Some(held) = state.held.take() {
            state.held = self.try_offer(held);
        }
    }

    /// Sends the resync a lost item owes, when there is room. Whether it
    /// was sent now; `state.lost` stays set when it could not be.
    fn resynced(&self, state: &mut PaneState, at: Instant) -> bool {
        if state.lost {
            let resync = Observed::Resync {
                session: self.session,
                interactive: state.fresh.any(),
                at,
            };
            if !self.offer(resync) {
                return false;
            }
            state.lost = false;
            return true;
        }
        false
    }

    /// Whether the item was queued, or needs no queue: an observer that is
    /// gone reads nothing.
    fn offer(&self, item: Observed) -> bool {
        self.try_offer(item).is_none()
    }

    /// Queues the item, or gives it back when there is no room.
    fn try_offer(&self, item: Observed) -> Option<Observed> {
        match self.evidence.try_send(item) {
            Ok(()) | Err(mpsc::error::TrySendError::Closed(_)) => None,
            Err(mpsc::error::TrySendError::Full(item)) => Some(item),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PaneState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests;
