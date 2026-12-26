// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The producer's decisions (issue #1046, ADR 0051): when to read a pane's
//! root, what a read means for its run, and when to stop.
//!
//! [`RunTracker`] does no I/O and reads no clock. Its caller, the
//! observer's task, feeds it evidence from the session path with the time
//! in milliseconds, asks it which reads fall [`due`](RunTracker::due),
//! runs them through [`ForegroundProbe::read`] off the async workers, and
//! hands the results back to [`apply`](RunTracker::apply) inside one
//! [`ObservationHub::batch`](super::ObservationHub::batch). Exit waits are the caller's too: the tracker
//! says when to register or drop one ([`Action`]) and takes their
//! outcomes through [`exited`](RunTracker::exited) and
//! [`watch_failed`](RunTracker::watch_failed).
//!
//! # Reads
//!
//! Evidence opens a window of probes at [`PROBES_MS`] after it. A window
//! still planning probes is kept: an Enter in a TUI, or a burst of them,
//! never restarts it. With no fresh run, the latest submit or command
//! start made during the window is remembered, and a prompt return moves
//! it to its own time. The pane also counts the lines entered with no
//! fresh run whose command has not returned: a prompt return with lines
//! still waiting starts the next one at that time, even when its own Enter
//! opened the window that is planning, and a command start with none
//! waiting is a new command. A window that closes clears the count only
//! when the latest prompt return came after the latest submit or command
//! start, and no read since that return found a process: the shell is idle
//! at its prompt. A remembered command always gets a window from its
//! time: when the window's last planned probe leaves, skipping probes
//! already past, or at the latest once nothing more is due, with one read
//! now for the probes already past. A pane with a fresh run never opens a
//! window for a submit: it makes one check read [`CHECK_MS`] later, at
//! most once per [`CHECK_SPACING_MS`], so a read failure, a stopped job or
//! a missed exit shows at the next Enter without polling the TUI. A fresh
//! mode edge asks for a read within [`MODE_EDGE_MS`]. Reads due within
//! [`COALESCE_MS`] of each other leave together, one process list for the
//! batch. The first idle read is inconclusive; the window stops at a bound
//! run, a verified prompt return, or its last probe. Nothing reads an idle
//! shell outside a window, except a pane with a badge: it has no exit
//! wait, so it is read again every [`BADGE_RECHECK_MS`], on a grid all such
//! panes share, until a read takes the badge away or a read fails.
//!
//! Each pane has a read budget, so no stream of evidence reads without a
//! limit. A boundary on a fresh run, and any evidence for a run whose exit
//! wait is missing, open at most one window per [`CHECK_SPACING_MS`]; an
//! early one keeps its own time but its reads wait for the spacing. At most
//! [`EDGE_READS`] mode edges per [`CHECK_SPACING_MS`] get their own read;
//! later ones share one read when the spacing passes. After a window's last
//! planned probe, one more confirmation is allowed until new evidence.
//!
//! # Binding
//!
//! A run binds when the same verified identity is read twice, the second
//! read issued at least [`MIN_APART_MS`] after the first was applied (a
//! confirming read [`CONFIRM_MS`] after the first sample, when the window
//! has none), and the run has interactive evidence of its own: a fresh
//! mode edge after the evidence that opened the window, or, on attach, the
//! PTY's trusted mode state. That evidence ends at a prompt return, at an
//! idle read that follows a read of a process (a shell without marks), or
//! when a window closes with no command waiting. A submit or a window
//! restart discards nothing. A new identity, at its first sample, keeps
//! only evidence from at or after the latest submit or command start; an
//! Enter after that sample changes nothing. A read only clears evidence
//! that came before it was issued. Modes the shell inherited count for
//! nothing.
//!
//! Without marks some sequences look alike, and the tracker then binds
//! nothing until a fresh mode edge: an Enter between a CLI's evidence and
//! its first sample, and an edge the next CLI made before an idle read that
//! followed an earlier command's read. In the other direction, one line
//! that runs two commands (`vim; claude -p`) gives the second the first's
//! edges, and trusted attach state with no command since then goes to the
//! next CLI read: each looks like a wrapper read before its own CLI. A
//! late exit notification also drops evidence the next CLI showed before
//! it, because an exit, unlike a verified prompt return, has no issue time.
//!
//! Counting lines has these accepted limits. Two come from a shell
//! without `C` marks:
//!
//! - A silent command typed ahead, such as `wait`, can read as idle for its
//!   whole window, and that window's close clears the count. If the window
//!   of a line typed after it is still planning when it returns, a CLI that
//!   starts slowly from that line stays hidden until a fresh mode edge.
//! - A line entered before attach or rebind was never counted, so a prompt
//!   return inside the attach or reconnect window starts no new window for
//!   it.
//!
//! In any shell, an Enter read by a pager looks like a line typed ahead,
//! and costs at most one extra window at a prompt return; so does each
//! line of an unbracketed paste a program reads rather than the shell. More
//! lines than `feed::MAX_SUBMITS` in one write count as that many.
//!
//! # Status reports
//!
//! The pane's OSC 7501 records live with its session ([`PaneStatus`]). A
//! change in them for a pane with no bound run opens a window, as a mode
//! edge does, and the changes wait there. A record that names the product a
//! read found in front counts as interactive evidence for it, so a CLI that
//! asks before it turns any mode on, such as at a trust question, is found.
//! Binding applies the waiting changes in the same batch, and no report ever
//! makes a row without a confirmed process. The reports go when the prompt
//! returns (the feed), the process exits, another product replaces it or a
//! new generation starts. A read that finds nothing in front drops the ones
//! that came before it was issued, and only those: their program is gone,
//! and what came since is the next one's.
//!
//! # Generations and failures
//!
//! Each read carries the generation it was issued under. A read, an exit or
//! a watch failure from an older one changes nothing. A failed or
//! unavailable read marks the run stale and retries at [`RETRIES_MS`], then
//! waits for fresh evidence. An exit wait that could not be registered does
//! the same on a counter of its own, and the read that verifies the run
//! again asks for the wait again. A read of another process in front of a
//! stale run goes on with the same retries. Disconnect and suspension, a
//! stopped job included (#1086), are never an exit: a dropped link marks
//! the run stale and stops reading until [`rebind`](RunTracker::rebind).
//!
//! [`ForegroundProbe::read`]: crate::ports::ForegroundProbe::read

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use tauminus_domain::SessionId;
use tauminus_domain::agent_status::Stamp;
use tauminus_domain::osc_status::StatusChange;

use super::{Batch, Rebound, Rejected, RunStatus};
use crate::pane_status::PaneStatus;
use crate::ports::{
    Candidate, CliId, ExitWatchError, ForegroundRead, ProbeRoot, ProcessIdentity, RunGeneration,
};

/// How often a pane with a badge is read again, in milliseconds.
pub const BADGE_RECHECK_MS: u64 = 2000;
/// Probes after evidence, in milliseconds.
pub const PROBES_MS: [u64; 4] = [150, 550, 1300, 2000];
/// A confirming read after a first sample, when the window has none sooner.
pub const CONFIRM_MS: u64 = 350;
/// The least time between the two samples of one identity.
pub const MIN_APART_MS: u64 = 300;
/// How soon a fresh mode edge is read.
pub const MODE_EDGE_MS: u64 = 50;
/// Retries after a failed or unavailable read, then fresh evidence only.
pub const RETRIES_MS: [u64; 3] = [250, 1000, 3000];
/// Reads due this close together leave in one batch.
pub const COALESCE_MS: u64 = 50;
/// The check read after a submit to a pane with a fresh run.
pub const CHECK_MS: u64 = 150;
/// The least time between two submits that each make a check read, and
/// the period of a pane's read budget.
pub const CHECK_SPACING_MS: u64 = 2000;
/// Mode edges per [`CHECK_SPACING_MS`] that each get their own read.
pub const EDGE_READS: usize = 3;

/// What the session path saw. The time comes with the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// A session attached to the pane. `interactive` is the PTY's trusted
    /// mode state: the shell is in an interactive program's modes now.
    Attach { interactive: bool },
    /// A dropped connection's session was rebound to the pane.
    Reconnect,
    /// The shell accepted a line: CR or LF, typed bytes or a paste.
    ///
    /// Send one per line the session accepts, as the feed does: each CR or
    /// LF outside a bracketed paste, with a CRLF counted once even across
    /// two writes, so an unbracketed paste of three lines is three submits.
    /// One write sends at most `feed::MAX_SUBMITS`; more lines than that
    /// typed ahead at once count as that many. A bracketed paste submits
    /// nothing, since the line editor inserts its lines rather than running
    /// them; the Enter after it does.
    Submit,
    /// The shell returned to its prompt: OSC 133 `D`, or a primary `A`.
    /// The command that ran has ended.
    ///
    /// Send one per return: each takes one line off the count. The feed
    /// sends it at the first `D` or primary `A` after a submit or a command
    /// start and none until the next, so a shell that sends both counts
    /// each return once, with or without `C`. It can still be off by one:
    /// a submit that lands between a `D` and its `A` makes two events of
    /// one return, and returns that land in one output batch make one.
    /// Without `C`, nothing takes the feed off the prompt when a line typed
    /// ahead runs, so that command's own return is not sent. A count left
    /// too high costs an extra window at a prompt return until a window
    /// closes at an idle prompt. In a shell that sends `C`, one left too
    /// low is made up by the next `C`, which then counts as a new command.
    PromptReturn,
    /// A command started: OSC 133 `C`.
    CommandStart,
    /// An interactive mode changed: the alternate screen, bracketed paste
    /// or a keyboard protocol. `fresh` is false for a mode the shell
    /// inherited, which proves nothing about this run.
    ModeEdge { fresh: bool },
}

/// One read to make. Hand it back with its result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    pub session: SessionId,
    pub root: ProbeRoot,
    pub generation: RunGeneration,
    ticket: u64,
    /// When the read was issued: the time passed to [`RunTracker::due`].
    issued: u64,
    /// The number of the pane's last status report then.
    reports: u64,
}

/// What the caller does about exit waits after a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Register a wait for this process. Its outcome comes back through
    /// [`RunTracker::exited`] or [`RunTracker::watch_failed`] with the same
    /// session and generation.
    WatchExit {
        session: SessionId,
        generation: RunGeneration,
        process: ProcessIdentity,
    },
    /// Drop the session's wait, outside any hub batch.
    DropWatch { session: SessionId },
}

#[derive(Debug)]
struct Pane {
    root: ProbeRoot,
    /// The session's OSC 7501 records.
    status: Option<Arc<PaneStatus>>,
    generation: RunGeneration,
    /// The product recognized in front with no interactive evidence: the
    /// pane shows its badge, not a run, until a read finds it gone or its
    /// run is found.
    badge: Option<CliId>,
    /// When reads fall due, earliest first.
    due: Vec<u64>,
    /// The ticket of the read in flight, if any.
    in_flight: Option<u64>,
    /// The open window; `None` when closed.
    window: Option<Window>,
    /// When the latest interactive evidence for the run being looked for
    /// came.
    interactive: Option<u64>,
    /// A verified identity read once, and when that read was applied.
    pending: Option<(Candidate, u64)>,
    /// The bound run's process, and whether it is stale. Its status lives
    /// in the hub alone: another producer may have changed it since.
    bound: Option<(ProcessIdentity, bool)>,
    /// When the bound run was found, or rebound to this pane: a status
    /// report from before then is not the run's.
    found: u64,
    /// Failed reads in a row.
    failures: usize,
    /// The bound run has no exit wait: its registration failed.
    watch_missing: bool,
    /// Failed exit registrations under this generation.
    watch_failures: usize,
    /// When a submit to a fresh run last made a check read.
    last_check: Option<u64>,
    /// When the last fresh mode edge came, even while a run was in front:
    /// a run that replaces it may have caused it.
    last_edge: Option<u64>,
    /// The latest submit or command start made, with no fresh run, while a
    /// window was still planning probes: the next window starts from it.
    restart: Option<u64>,
    /// When the latest read that found a process in front was issued. It
    /// outlives a window restart, and ends with the evidence.
    seen: Option<u64>,
    /// When the latest submit or command start came.
    last_command: Option<u64>,
    /// Lines entered with no fresh run whose command has not returned yet.
    /// A prompt return takes one off. A window that closes clears them only
    /// when the latest prompt return came after the latest submit or
    /// command start and no read since found a process: the shell is idle.
    waiting: usize,
    /// When the latest prompt return came.
    returned: Option<u64>,
    /// When the latest spaced window's reads began.
    spaced: Option<u64>,
    /// The current period of edge reads: its start and reads made in it.
    edges: Option<(u64, usize)>,
    /// The link dropped: nothing is read until a rebind.
    dropped: bool,
}

#[derive(Debug, Clone, Copy)]
struct Window {
    /// When the evidence that opened it came.
    opened: u64,
    /// When its last planned probe falls due.
    last: u64,
    /// The last planned probe has been issued.
    done: bool,
    /// The one confirmation allowed after the last planned probe was asked.
    late_confirm: bool,
}

impl Pane {
    const fn new(root: ProbeRoot, generation: RunGeneration) -> Self {
        Self {
            root,
            status: None,
            generation,
            badge: None,
            due: Vec::new(),
            in_flight: None,
            window: None,
            interactive: None,
            pending: None,
            bound: None,
            found: 0,
            failures: 0,
            watch_missing: false,
            watch_failures: 0,
            last_check: None,
            last_edge: None,
            restart: None,
            seen: None,
            last_command: None,
            waiting: 0,
            returned: None,
            spaced: None,
            edges: None,
            dropped: false,
        }
    }

    /// Whether the records name `cli` and show a state.
    fn reported(&self, cli: &CliId) -> bool {
        self.status.as_ref().is_some_and(|status| {
            let records = status.records();
            records.app() == Some(cli.as_str()) && records.effective().is_some()
        })
    }

    fn forget_reports(&self) {
        if let Some(status) = &self.status {
            status.records().reset();
        }
    }

    fn shows_reports(&self) -> bool {
        self.status
            .as_ref()
            .is_some_and(|status| status.records().effective().is_some())
    }

    /// Asks for a read at `time`. One due within [`COALESCE_MS`] of it
    /// already serves both, at the earlier of the two times. Returns whether
    /// this added a read.
    fn at(&mut self, time: u64) -> bool {
        if self.dropped {
            return false;
        }
        if let Some(t) = self
            .due
            .iter_mut()
            .find(|t| t.abs_diff(time) <= COALESCE_MS)
        {
            // The first match is the earliest within reach, so every
            // earlier time is more than COALESCE_MS before `time`.
            *t = (*t).min(time);
            return false;
        }
        let i = self.due.partition_point(|&t| t < time);
        self.due.insert(i, time);
        true
    }

    /// Whether the open window still has planned probes to issue.
    fn planning(&self) -> bool {
        self.window.is_some_and(|w| !w.done)
    }

    /// Starts a window for evidence that came at `from`. Its probes fall no
    /// earlier than `floor`. One already past `now` is dropped when
    /// `covered`, because a read issued at `now` serves it, and otherwise
    /// read at `now`. A window whose probes are all covered that way has
    /// nothing left to plan, so the next evidence opens a full one.
    fn start(&mut self, from: u64, now: u64, floor: u64, covered: bool) {
        let mut last = from;
        for offset in PROBES_MS {
            let time = (from + offset).max(floor);
            last = time;
            if time > now {
                self.at(time);
            } else if !covered {
                self.at(now);
            }
        }
        self.window = Some(Window {
            opened: from,
            last,
            done: covered && last <= now,
            late_confirm: false,
        });
    }

    /// Opens a window for evidence at `now`, unless one is still planning
    /// probes. A run with no exit wait asks for it again at each read that
    /// verifies it, so its windows are spaced whatever the evidence.
    fn open(&mut self, now: u64) {
        if self.watch_missing {
            self.open_spaced(now);
        } else if !self.planning() {
            self.start(now, now, now, true);
        }
    }

    /// As [`open`](Self::open), at most once per [`CHECK_SPACING_MS`]: an
    /// early window keeps its time, and its reads wait for the spacing.
    fn open_spaced(&mut self, now: u64) {
        if !self.planning() {
            let floor = self.spacing(now);
            self.start(now, now, floor, true);
        }
    }

    /// When a spaced window opened at `now` may begin reading.
    fn spacing(&mut self, now: u64) -> u64 {
        let floor = self.spaced.map_or(now, |at| now.max(at + CHECK_SPACING_MS));
        self.spaced = Some(floor);
        floor
    }

    /// A submit or command start at `now` with no fresh run in front. A
    /// window still planning probes is never restarted: the command waits
    /// for it to end and then gets a window of its own.
    fn submit(&mut self, now: u64) {
        if self.planning() {
            self.restart = Some(now);
        } else {
            self.open(now);
        }
    }

    /// A fresh mode edge at `now` asks for a read, within the budget. A
    /// run with no exit wait gets none: its spaced window reads for it.
    /// Only an edge that adds a read uses the budget; one that merges into
    /// a read already due costs nothing.
    fn edge_read(&mut self, now: u64) {
        if self.watch_missing {
            return;
        }
        let (start, count) = match self.edges {
            Some((start, count)) if now < start + CHECK_SPACING_MS => (start, count),
            _ => (now, 0),
        };
        if count < EDGE_READS {
            let added = self.at(now + MODE_EDGE_MS);
            self.edges = Some((start, count + usize::from(added)));
        } else {
            self.edges = Some((start, count));
            self.at(start + CHECK_SPACING_MS);
        }
    }

    /// A read left at `now`. Once it carries the window's last planned
    /// probe, a command remembered during the window starts the next one
    /// from its own time. The evidence stays: a submit is not the end of a
    /// command, and the CLI it started may already have shown its own.
    fn issued(&mut self, now: u64) {
        let Some(window) = &mut self.window else {
            return;
        };
        // The last planned probe may have left early, pulled forward by an
        // edge and taken with another pane's batch: once nothing due is at
        // or before it, every planned probe has left.
        let last = window.last;
        if window.done || (last > now + COALESCE_MS && self.due.iter().any(|&t| t <= last)) {
            return;
        }
        window.done = true;
        if let Some(from) = self.restart.take() {
            let floor = self.floor(now);
            self.start(from, now, floor, true);
        }
    }

    /// When a remembered command's window may begin reading at `now`: at
    /// once, or after the spacing for a run with no exit wait.
    fn floor(&mut self, now: u64) -> u64 {
        if self.watch_missing {
            self.spacing(now)
        } else {
            now
        }
    }

    /// Schedules the next retry of a stale run on the active counter: the
    /// exit wait's when it is missing, the reads' otherwise.
    fn retry(&mut self, watch: bool, now: u64) {
        let counter = if watch {
            &mut self.watch_failures
        } else {
            &mut self.failures
        };
        let delay = RETRIES_MS.get(*counter).copied();
        *counter += 1;
        if let Some(delay) = delay {
            self.at(now + delay);
        }
    }

    /// A read issued at `issued` saw the command end: the evidence that
    /// came before it goes, and later evidence stays for the next command.
    fn forget_before(&mut self, issued: u64) {
        self.interactive = self.interactive.filter(|&at| at >= issued);
        self.last_edge = self.last_edge.filter(|&at| at >= issued);
        self.pending = None;
        self.seen = None;
    }

    /// A read issued at `issued` verified a prompt return, and the pane
    /// moved to `generation`. Evidence that came after the read left
    /// belongs to the next command and opens its window.
    fn prompt_returned(&mut self, generation: RunGeneration, issued: u64, now: u64) {
        let after = |at: &u64| *at >= issued;
        let edge = self.last_edge.filter(after);
        let interactive = self.interactive.filter(after).max(edge);
        let command = self.last_command.filter(after);
        self.advance(generation);
        self.last_edge = edge;
        self.interactive = interactive;
        if let Some(from) = [interactive, command].into_iter().flatten().min() {
            self.start(from, now, now, false);
            if let Some(edge) = edge {
                self.at((edge + MODE_EDGE_MS).max(now));
            }
        }
        // What the next program reported while the read was out waits for it.
        if self.window.is_none() && self.shows_reports() {
            self.open(now);
        }
    }

    /// A new generation: everything looked for under the old one goes.
    fn advance(&mut self, generation: RunGeneration) {
        self.generation = generation;
        // The hub drops the badge with the generation.
        self.badge = None;
        self.due.clear();
        self.in_flight = None;
        self.window = None;
        self.interactive = None;
        self.pending = None;
        self.seen = None;
        self.bound = None;
        self.failures = 0;
        self.watch_missing = false;
        self.watch_failures = 0;
        self.restart = None;
    }

    fn fresh_run(&self) -> bool {
        self.bound.is_some_and(|(_, stale)| !stale)
    }

    fn stale_run(&self) -> bool {
        self.bound.is_some_and(|(_, stale)| stale)
    }

    /// Once nothing more is due, a command remembered during the window
    /// gets its window now. [`issued`](Self::issued) normally starts it
    /// first; this is the latest point, so a remembered command is never
    /// lost. Its probes already past share one read now, so the window
    /// never stays open with nothing due.
    /// Otherwise the window closes: a first sample that was never
    /// confirmed, and the window's evidence, are forgotten with it, and the
    /// next evidence opens a new window.
    fn settle(&mut self, now: u64) {
        if !self.due.is_empty() || self.in_flight.is_some() {
            return;
        }
        if let Some(from) = self.restart.take() {
            let floor = self.floor(now);
            self.start(from, now, floor, false);
            return;
        }
        if self.seen.is_none()
            && self
                .returned
                .is_some_and(|at| self.last_command.is_none_or(|command| at > command))
        {
            // Nothing was in front since the shell came back to its
            // prompt: it is idle, and lines a pager read count against no
            // later command. A command whose reads found no process, a
            // builtin or one that could not be read, has not returned.
            self.waiting = 0;
        }
        self.window = None;
        self.pending = None;
        self.interactive = None;
        self.last_edge = None;
        self.seen = None;
        if self.badge.is_some() && self.failures == 0 {
            // A badge has no exit wait, and a shell without marks says
            // nothing when its program ends: read again until it is gone.
            // On a grid, so the badged panes are read in one batch. A read
            // that fails retries as usual and then waits for evidence.
            self.at((now / BADGE_RECHECK_MS + 1) * BADGE_RECHECK_MS);
        }
    }
}

/// The producer's per-pane decisions (see the module documentation).
#[derive(Debug, Default)]
pub struct RunTracker {
    panes: HashMap<SessionId, Pane>,
    last_ticket: u64,
    /// The last status report's number.
    reports: u64,
}

impl RunTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// The attach path claimed `session` for the observer at `generation`.
    pub fn track(&mut self, session: SessionId, root: ProbeRoot, generation: RunGeneration) {
        self.panes.insert(session, Pane::new(root, generation));
    }

    /// The records of the session of a tracked pane.
    pub fn keep(&mut self, session: SessionId, status: Arc<PaneStatus>) {
        if let Some(pane) = self.panes.get_mut(&session) {
            pane.status = Some(status);
        }
    }

    /// The pane's records have a change. For a bound run, the changes to
    /// [`apply_report`](Self::apply_report), one batch each. Otherwise they
    /// stay in the records, and a window opens at `now` to find the run.
    pub fn reported(&mut self, session: SessionId, now: u64) -> Vec<StatusChange> {
        let Some(pane) = self.panes.get_mut(&session) else {
            return Vec::new();
        };
        let Some(status) = pane.status.clone() else {
            return Vec::new();
        };
        if pane.bound.is_some() {
            return status.records().drain();
        }
        let shows = status.records().effective().is_some();
        if shows && !pane.dropped {
            pane.open(now);
        }
        Vec::new()
    }

    /// Applies one change of the pane's records to its bound run. A report
    /// of another product is refused and changes nothing.
    pub fn apply_report(
        &mut self,
        batch: &mut Batch<'_>,
        session: SessionId,
        change: StatusChange,
    ) {
        let Some(pane) = self.panes.get(&session) else {
            return;
        };
        let Some((process, _)) = pane.bound else {
            return;
        };
        let generation = pane.generation;
        let _ = match change {
            StatusChange::Report { report, at } => {
                self.reports += 1;
                let stamp = Stamp {
                    seq: self.reports,
                    at,
                };
                batch
                    .status_report(session, generation, process, &report, stamp)
                    .map(|_| ())
            }
            StatusChange::Gap => batch.status_gap(session, generation, process),
            // An observed run has no hook whose question it would answer.
            StatusChange::StillWorking { .. } => Ok(()),
        };
    }

    /// Applies what waits in the records of a pane with a bound run: what
    /// was queued at this moment, so output never holds a bind or an exit.
    fn apply_kept(&mut self, batch: &mut Batch<'_>, session: SessionId) {
        let Some(status) = self
            .panes
            .get(&session)
            .filter(|pane| pane.bound.is_some())
            .and_then(|pane| pane.status.clone())
        else {
            return;
        };
        let changes = status.records().drain();
        for change in changes {
            self.apply_report(batch, session, change);
        }
    }

    /// The attach path rebound `from` to `to` with [`Batch::rebind`], which
    /// returned `rebound`. A run the hub kept stays bound, stale, until a
    /// read verifies it again; the reconnect opens a window for that read.
    ///
    /// Call it in the same [`ObservationHub::batch`](super::ObservationHub::batch)
    /// as [`Batch::rebind`], with no other call for `from` between them. The
    /// hub already refuses `from` there: an exit or a read handled in between
    /// is rejected, and the tracker forgets the pane or drops the call, so it
    /// would lose a run the hub kept.
    pub fn rebind(
        &mut self,
        from: SessionId,
        to: SessionId,
        root: ProbeRoot,
        rebound: Rebound,
        now: u64,
    ) -> Vec<Action> {
        let Rebound { generation, kept } = rebound;
        let old = self.panes.remove(&from);
        let mut pane = Pane::new(root, generation);
        let mut actions = vec![Action::DropWatch { session: from }];
        if kept && let Some((process, _)) = old.and_then(|p| p.bound) {
            pane.bound = Some((process, true));
            pane.found = now;
            actions.push(Action::WatchExit {
                session: to,
                generation,
                process,
            });
        }
        self.panes.insert(to, pane);
        self.evidence(to, Evidence::Reconnect, now);
        actions
    }

    /// A reset of the pane, in the hub and here at once: its run goes, a new
    /// generation starts, and nothing is looked for until new evidence.
    pub fn reset(&mut self, batch: &mut Batch<'_>, session: SessionId) -> Vec<Action> {
        let Some(pane) = self.panes.get_mut(&session) else {
            return Vec::new();
        };
        match batch.advance(session, pane.generation) {
            Ok(next) => {
                pane.forget_reports();
                pane.advance(next);
                vec![Action::DropWatch { session }]
            }
            Err(rejected) => self.lost(session, rejected),
        }
    }

    /// The session's link dropped. Its run turns stale here and in the hub
    /// and keeps its identity for [`rebind`](Self::rebind); nothing is read,
    /// and a read in flight changes nothing. Disconnect is not an exit, so
    /// the wait stays.
    pub fn disconnected(&mut self, batch: &mut Batch<'_>, session: SessionId) -> Vec<Action> {
        let Some(pane) = self.panes.get_mut(&session) else {
            return Vec::new();
        };
        if let Err(rejected) = batch.mark_stale(session, pane.generation) {
            return self.lost(session, rejected);
        }
        if let Some((_, stale)) = &mut pane.bound {
            *stale = true;
        }
        pane.dropped = true;
        pane.due.clear();
        pane.in_flight = None;
        pane.window = None;
        pane.interactive = None;
        pane.pending = None;
        pane.seen = None;
        pane.restart = None;
        Vec::new()
    }

    /// The session ended, or the managed path took it over. Drop its wait.
    /// For a dropped link this comes after its reconnect window, never at
    /// the drop: a later [`rebind`](Self::rebind) needs the run kept here.
    pub fn forget(&mut self, session: SessionId) -> Vec<Action> {
        if self.panes.remove(&session).is_some() {
            vec![Action::DropWatch { session }]
        } else {
            Vec::new()
        }
    }

    /// The switch went off: every wait goes and no work is left.
    pub fn shutdown(&mut self) -> Vec<Action> {
        self.panes
            .drain()
            .map(|(session, _)| Action::DropWatch { session })
            .collect()
    }

    /// Evidence from the session path at `now`.
    pub fn evidence(&mut self, session: SessionId, evidence: Evidence, now: u64) {
        let Some(pane) = self.panes.get_mut(&session) else {
            return;
        };
        if pane.dropped {
            return;
        }
        match evidence {
            Evidence::Attach { interactive } => {
                if interactive {
                    pane.interactive = pane.interactive.max(Some(now));
                }
                pane.open(now);
            }
            Evidence::Reconnect => pane.open(now),
            Evidence::CommandStart => {
                let earlier = pane.last_command.replace(now);
                if pane.fresh_run() {
                    pane.open_spaced(now);
                } else if pane.restart.is_some()
                    || pane.waiting == 0
                    || pane
                        .window
                        .is_none_or(|w| earlier.is_none_or(|at| at < w.opened))
                {
                    // Like a submit: a window still planning keeps it for
                    // the next one. The `C` of the submit that opened this
                    // window, or came during it with nothing waiting, is
                    // that command's own and starts nothing new. With no
                    // entered line left, no earlier submit can own it.
                    pane.submit(now);
                }
            }
            Evidence::PromptReturn => {
                // The command ended: its evidence binds nothing after it.
                // A command typed ahead and waiting starts now, when the
                // shell runs it: Bash before 4.4 sends no `C` mark for it.
                // Lines still waiting mean one was typed ahead: it starts
                // now even when its own Enter already opened the window
                // that is planning. One event is one return (see
                // `Evidence::PromptReturn`); when two reach here for one,
                // the count reaches zero early, and in a shell that sends
                // `C` the next `C` still counts as a new command.
                pane.last_edge = None;
                pane.seen = None;
                pane.waiting = pane.waiting.saturating_sub(1);
                pane.returned = Some(now);
                pane.restart = pane.restart.map(|_| now);
                if pane.waiting > 0 && !pane.fresh_run() && pane.planning() {
                    pane.restart = Some(now);
                }
                if pane.bound.is_none() {
                    pane.interactive = None;
                    pane.pending = None;
                }
                if pane.fresh_run() {
                    pane.open_spaced(now);
                } else {
                    pane.open(now);
                }
            }
            // A fresh run in front owns its Enter and its modes: a TUI's
            // input opens no window. A stale one is checked again, so `fg`
            // after Ctrl+Z verifies the stopped run.
            Evidence::Submit if !pane.fresh_run() => {
                pane.last_command = Some(now);
                pane.waiting += 1;
                pane.submit(now);
            }
            Evidence::Submit => {
                pane.last_command = Some(now);
                if pane
                    .last_check
                    .is_none_or(|at| now >= at + CHECK_SPACING_MS)
                {
                    pane.last_check = Some(now);
                    pane.at(now + CHECK_MS);
                }
            }
            Evidence::ModeEdge { fresh: true } if !pane.fresh_run() => {
                pane.last_edge = Some(now);
                pane.interactive = Some(now);
                pane.open(now);
                pane.edge_read(now);
            }
            Evidence::ModeEdge { fresh: true } => pane.last_edge = Some(now),
            Evidence::ModeEdge { fresh: false } => {}
        }
    }

    /// The pane's bound run, stale or not, the generation it is bound
    /// under, and when it was found: what a status report from the pane's
    /// output is checked against. A report from before it was found is
    /// not the run's (ADR 0051).
    pub fn bound(&self, session: SessionId) -> Option<(RunGeneration, ProcessIdentity, u64)> {
        let pane = self.panes.get(&session)?;
        pane.bound
            .map(|(process, _)| (pane.generation, process, pane.found))
    }

    /// When the next read falls due, for the caller's timer.
    pub fn next_due(&self) -> Option<u64> {
        self.panes
            .values()
            .filter(|pane| pane.in_flight.is_none())
            .filter_map(|pane| pane.due.first().copied())
            .min()
    }

    /// The reads due at `now`, with every other read due within
    /// [`COALESCE_MS`]: one batch, one process list. A pane with a read in
    /// flight waits for it.
    pub fn due(&mut self, now: u64) -> Vec<Probe> {
        let mut probes = BTreeMap::new();
        for (&session, pane) in &mut self.panes {
            if pane.in_flight.is_some() {
                continue;
            }
            let ready = pane.due.partition_point(|&t| t <= now + COALESCE_MS);
            if ready == 0 {
                continue;
            }
            pane.due.drain(..ready);
            pane.issued(now);
            self.last_ticket += 1;
            pane.in_flight = Some(self.last_ticket);
            probes.insert(
                session,
                Probe {
                    session,
                    root: pane.root,
                    generation: pane.generation,
                    ticket: self.last_ticket,
                    issued: now,
                    reports: pane
                        .status
                        .as_ref()
                        .map_or(0, |status| status.records().mark()),
                },
            );
        }
        probes.into_values().collect()
    }

    /// Applies one read made for `probe` at `now`. A read for an older
    /// generation, or one no longer awaited, changes nothing.
    pub fn apply(
        &mut self,
        batch: &mut Batch<'_>,
        probe: Probe,
        read: ForegroundRead,
        now: u64,
    ) -> Vec<Action> {
        let session = probe.session;
        let Some(pane) = self.panes.get_mut(&session) else {
            return Vec::new();
        };
        if pane.generation != probe.generation || pane.in_flight != Some(probe.ticket) {
            return Vec::new();
        }
        pane.in_flight = None;
        let mut actions = Vec::new();
        match read {
            ForegroundRead::NoForeground => {
                if let Some(status) = &pane.status {
                    status.records().forget_until(probe.reports);
                }
                pane.failures = 0;
                pane.pending = None;
                if pane.badge.take().is_some()
                    && let Err(rejected) = batch.recognize(session, pane.generation, None)
                {
                    return self.lost(session, rejected);
                }
                if pane.bound.is_some() {
                    // A verified prompt return ends the run.
                    match batch.advance(session, pane.generation) {
                        Ok(next) => pane.prompt_returned(next, probe.issued, now),
                        Err(rejected) => return self.lost(session, rejected),
                    }
                    actions.push(Action::DropWatch { session });
                } else if pane.seen.is_some() {
                    // A shell without marks: idle after a process in front
                    // means that command ended.
                    pane.forget_before(probe.issued);
                }
                // Otherwise the first idle is inconclusive: the window goes on.
            }
            ForegroundRead::OtherProcess | ForegroundRead::OneShot(_) => {
                pane.seen = Some(probe.issued);
                let badge = match read {
                    ForegroundRead::OneShot(one_shot) => Some(one_shot.cli),
                    _ => None,
                };
                if pane.bound.is_none()
                    && pane.badge != badge
                    && let Err(rejected) = batch.recognize(session, pane.generation, badge.clone())
                {
                    return self.lost(session, rejected);
                }
                if pane.bound.is_none() {
                    pane.badge = badge;
                }
                if pane.stale_run() {
                    // Perhaps the run's own tool in front: keep retrying.
                    let watch = pane.watch_missing;
                    pane.retry(watch, now);
                } else {
                    pane.failures = 0;
                }
            }
            ForegroundRead::Candidate(candidate) => {
                pane.failures = 0;
                match self.candidate(batch, session, candidate, probe.issued, now) {
                    Ok(more) => actions.extend(more),
                    Err(rejected) => return self.lost(session, rejected),
                }
                if let Some(pane) = self.panes.get_mut(&session) {
                    pane.seen = Some(probe.issued);
                }
            }
            ForegroundRead::Unavailable(_) | ForegroundRead::Failed(_) => {
                if let Err(rejected) = self.failed(batch, session, now) {
                    return self.lost(session, rejected);
                }
            }
        }
        if let Some(pane) = self.panes.get_mut(&session) {
            pane.settle(now);
        }
        actions
    }

    fn candidate(
        &mut self,
        batch: &mut Batch<'_>,
        session: SessionId,
        candidate: Candidate,
        issued: u64,
        now: u64,
    ) -> Result<Vec<Action>, Rejected> {
        let Some(pane) = self.panes.get_mut(&session) else {
            return Ok(Vec::new());
        };
        let mut actions = Vec::new();
        if pane
            .badge
            .as_ref()
            .is_some_and(|badge| *badge != candidate.cli)
        {
            // Another product in front: the badge's CLI is gone. The new
            // one gets its own badge once confirmed.
            batch.recognize(session, pane.generation, None)?;
            pane.badge = None;
        }
        if let Some((process, stale)) = &mut pane.bound {
            if *process == candidate.process {
                // The run is still in front: freshen it and stop reading.
                // Only the stale flag changes: what another producer
                // reported since stays.
                if *stale {
                    *stale = false;
                    batch.mark_fresh(session, pane.generation, *process)?;
                }
                pane.due.clear();
                pane.restart = None;
                if pane.watch_missing {
                    pane.watch_missing = false;
                    actions.push(Action::WatchExit {
                        session,
                        generation: pane.generation,
                        process: *process,
                    });
                }
                return Ok(actions);
            }
            // Another identity ends the run; look for the new one with the
            // window's remaining probes. A fresh mode edge since it opened
            // is the new run's interactive evidence.
            let (window, restart) = (pane.window, pane.restart);
            let due = std::mem::take(&mut pane.due);
            let next = batch.advance(session, pane.generation)?;
            pane.forget_reports();
            pane.advance(next);
            (pane.window, pane.restart, pane.due) = (window, restart, due);
            pane.interactive = window.and_then(|w| pane.last_edge.filter(|&edge| edge >= w.opened));
            actions.push(Action::DropWatch { session });
        }
        // The second read must have sampled at least MIN_APART_MS after
        // the first was applied: a slow first read may have sampled late.
        let confirmed = pane
            .pending
            .as_ref()
            .is_some_and(|(first, at)| *first == candidate && issued >= *at + MIN_APART_MS);
        let interactive = pane.interactive.is_some() || pane.reported(&candidate.cli);
        if confirmed && interactive {
            let status = RunStatus::found(candidate.cli.clone());
            batch.report(session, pane.generation, candidate.process, status)?;
            // The run replaces the badge in the hub.
            pane.badge = None;
            pane.bound = Some((candidate.process, false));
            pane.found = now;
            pane.pending = None;
            pane.due.clear();
            pane.restart = None;
            actions.push(Action::WatchExit {
                session,
                generation: pane.generation,
                process: candidate.process,
            });
            // Bind first, then what the CLI reported meanwhile: the row
            // starts at it.
            if let Some(status) = &pane.status {
                status.records().expect(candidate.cli.as_str());
            }
            self.apply_kept(batch, session);
            return Ok(actions);
        }
        if confirmed && pane.badge.as_ref() != Some(&candidate.cli) {
            // A verified product in front with no interactive evidence: a
            // one-shot, or a first screen (a question, sign-in) that turns
            // no mode on. Its badge marks the pane and grants nothing; a
            // fresh mode edge later still finds the run, which replaces it.
            batch.recognize(session, pane.generation, Some(candidate.cli.clone()))?;
            pane.badge = Some(candidate.cli.clone());
        }
        let same = pane
            .pending
            .as_ref()
            .is_some_and(|(first, _)| *first == candidate);
        if !same {
            // A new identity: evidence from before the latest submit or
            // command start may be an earlier command's. With none
            // recorded, everything stays. A later Enter changes nothing,
            // because only a first sample filters.
            if let Some(command) = pane.last_command {
                pane.interactive = pane.interactive.filter(|&at| at >= command);
                pane.last_edge = pane.last_edge.filter(|&at| at >= command);
            }
            pane.pending = Some((candidate, now));
        }
        // Confirm unless the window reads again in time anyway. Without
        // interactive evidence, the window's own probes give it a chance
        // to arrive; a confirmation alone cannot supply it. After the last
        // planned probe only one confirmation is allowed, so an identity
        // that keeps changing cannot keep the window reading.
        let first = pane.pending.as_ref().map_or(now, |(_, at)| *at);
        let confirm = first + CONFIRM_MS;
        let soon = pane
            .due
            .iter()
            .any(|&t| t >= first + MIN_APART_MS && t <= confirm);
        if !confirmed && !soon && interactive {
            let allowed = match &mut pane.window {
                Some(window) if window.done => !std::mem::replace(&mut window.late_confirm, true),
                Some(_) => true,
                None => false,
            };
            if allowed {
                pane.at(confirm.max(now + 1));
            }
        }
        Ok(actions)
    }

    fn failed(
        &mut self,
        batch: &mut Batch<'_>,
        session: SessionId,
        now: u64,
    ) -> Result<(), Rejected> {
        let Some(pane) = self.panes.get_mut(&session) else {
            return Ok(());
        };
        if let Some((_, stale)) = &mut pane.bound
            && !*stale
        {
            *stale = true;
            batch.mark_stale(session, pane.generation)?;
        }
        pane.retry(false, now);
        Ok(())
    }

    /// A verified exit of `process`, issued under `generation`, from its
    /// wait. One from an older generation changes nothing.
    pub fn exited(
        &mut self,
        batch: &mut Batch<'_>,
        session: SessionId,
        generation: RunGeneration,
        process: ProcessIdentity,
    ) -> Vec<Action> {
        let Some(pane) = self.panes.get_mut(&session) else {
            return Vec::new();
        };
        if pane.generation != generation {
            return Vec::new();
        }
        match batch.exited(session, generation, process) {
            Ok(next) => {
                pane.forget_reports();
                pane.advance(next);
                vec![Action::DropWatch { session }]
            }
            Err(Rejected::IdentityChanged) => Vec::new(),
            Err(rejected) => self.lost(session, rejected),
        }
    }

    /// A wait could not be registered for the run bound under `generation`.
    pub fn watch_failed(
        &mut self,
        batch: &mut Batch<'_>,
        session: SessionId,
        generation: RunGeneration,
        process: ProcessIdentity,
        error: ExitWatchError,
        now: u64,
    ) -> Vec<Action> {
        match error {
            ExitWatchError::Gone => self.exited(batch, session, generation, process),
            ExitWatchError::Unavailable(_) | ExitWatchError::Failed(_) => {
                match self.watch_lost(batch, session, generation, process, now) {
                    Ok(()) => Vec::new(),
                    Err(rejected) => self.lost(session, rejected),
                }
            }
        }
    }

    /// The bound run has no exit wait. It is stale until a read verifies it
    /// again, and that read asks for the wait again. Retries run on their
    /// own counter: a good read resets `failures`, so sharing it would
    /// retry forever. When they run out, the run stays stale and the next
    /// submit makes one more attempt.
    fn watch_lost(
        &mut self,
        batch: &mut Batch<'_>,
        session: SessionId,
        generation: RunGeneration,
        process: ProcessIdentity,
        now: u64,
    ) -> Result<(), Rejected> {
        let Some(pane) = self.panes.get_mut(&session) else {
            return Ok(());
        };
        if pane.generation != generation {
            return Ok(());
        }
        let Some((bound, stale)) = &mut pane.bound else {
            return Ok(());
        };
        if *bound != process {
            return Ok(());
        }
        pane.watch_missing = true;
        if !*stale {
            *stale = true;
            batch.mark_stale(session, generation)?;
        }
        pane.retry(true, now);
        Ok(())
    }

    /// The hub no longer lets this pane change: stop work for it.
    fn lost(&mut self, session: SessionId, rejected: Rejected) -> Vec<Action> {
        match rejected {
            Rejected::StaleGeneration | Rejected::IdentityChanged => Vec::new(),
            _ => self.forget(session),
        }
    }

    #[cfg(test)]
    pub(super) fn generation(&self, session: SessionId) -> Option<RunGeneration> {
        self.panes.get(&session).map(|pane| pane.generation)
    }

    #[cfg(test)]
    pub(super) fn reading(&self, session: SessionId) -> bool {
        self.panes
            .get(&session)
            .is_some_and(|pane| pane.window.is_some() || !pane.due.is_empty())
    }
}

#[cfg(test)]
mod tests;
