// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The agent sessions on every host and the send gate (spec 9.1, 9.2,
//! ADR 0037, ADR 0038).
//!
//! [`AgentSessions`] keeps one record per [`SessionKey`]: two sessions of one
//! agent in one project are two keys, so two records, and nothing merges
//! them (9.1-R3). A record holds the applied [`AgentState`], the launch key
//! the journal names it by, and the agent CLI's conversation reference
//! beside it, which is never used to find a record (1-R15).
//!
//! # Evidence
//!
//! The stream tap of the agent's own terminal ([`AgentSessions::pane`], by
//! stream) feeds the record through [`AgentState::apply`]. It runs while the
//! terminal is attached. Each row says by [`Tracking`] what reads for it now.
//!
//! OSC 7501 reaches the app through the terminal, where anything that prints
//! to it can write it, so status is advisory: it shows a row and may let the
//! user decide, and it must not by itself unlock an unattended send (ADR
//! 0038). A user may confirm a single operation for the exact stream and
//! current agent key.
//!
//! # Nothing disappears
//!
//! A lost connection leaves the record listed, detached and stale (9.2-R13).
//! Its process may still run on the host. A process that ended with its
//! terminal takes its record with it.
//!
//! # The send gate
//!
//! [`AgentSessions::gate`] is the one check every automatic sender makes
//! right before it sends (snippets, startup snippets, broadcast, trigger
//! send, completion and suggestion accept, a prompt from another device). It
//! reads each target's status under the lock at that moment and refuses what
//! [`agent_gate::check`] refuses, with the reason, in the skipped list. The
//! caller can supply the skipped stream's key to [`AgentSessions::gate_input`]
//! on the operation it confirms. No permission is stored for a later send.
//!
//! # Streams
//!
//! At most [`MAX_ATTACHED`] sessions are attached at once (plan D52): an
//! attach past it is refused with [`AgentError::Cap`] before any stream
//! opens. Detached records are not capped.
//!
//! A stream joins the record through [`AgentSessions::stream_started`]: the
//! row shows it attached and the pane's screen model feeds its status. The
//! end of the stream, through [`AgentSessions::sink`], leaves the row
//! detached and stale.
//!
//! The invariant of streams: whatever a stream does to its record (end,
//! exit, lost, a screen report, a gap) is checked and applied in one step
//! under the book's lock, and it changes the record only while that stream is
//! the one the record shows. A report that comes after the stream ended cannot
//! clear the staleness its loss set.
//!
//! # Cost
//!
//! Records are in maps keyed by session key, launch key and stream id, so
//! each update, gate check and attach is O(1) besides the key's own size.
//! The list streams as changes: a subscriber gets every row once, then one
//! change per update.

mod kept;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::hash::BuildHasher as _;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use tauminus_domain::agent_gate::{self, Refusal};
use tauminus_domain::agent_launch::{AgentCli, AgentMode, LaunchToken};
use tauminus_domain::agent_status::{AgentState, Evidence, HostTime, Source};
use tauminus_domain::notify_gate::Notice;
use tauminus_domain::{AgentRef, HostRef, ProjectId, SessionId, SessionKey, TerminalSize};
use thiserror::Error;
use tokio::sync::broadcast;
use tokio::time::Instant;

use crate::ports::{AgentRuntimeError, CancelKey, OutputSink, PaneSignal, ScreenModel, SinkClosed};
use crate::session::{SessionManager, TapKind};

/// Agent sessions attached at once (plan D52: 52 MiB in the worst case).
pub const MAX_ATTACHED: usize = 64;

/// Changes a subscriber may fall behind by before it gets every row again.
const CHANGES: usize = 1024;

/// How long an automatic write may take from admission to its transport.
/// Its caller checked the target just before; a write that waited longer is
/// refused as busy, and the caller checks again before it retries.
const HANDOFF: Duration = Duration::from_millis(100);

#[derive(Debug, Error)]
pub enum AgentError {
    #[error("at most {MAX_ATTACHED} agent sessions can be attached at once: detach one first")]
    Cap,
    #[error("no agent session has this key")]
    NotFound,
    #[error("a record for this session exists already")]
    Duplicate,
    #[error(transparent)]
    Runtime(#[from] AgentRuntimeError),
}

/// The key that stops a turn. Cancel is a key and not an End of the session:
/// the user asked to stop the turn the agent runs, and ending the session
/// would end the process and the conversation with it. Escape is what Claude
/// Code and Codex stop on (spike `M5-01`, ADR 0037) and is assumed the same
/// for the CLIs not measured yet; it never ends a process. A custom command
/// or an unknown agent has no known cancel key, and a key sent blind could
/// end it.
///
/// # Errors
/// An unavailable runtime when the CLI has no known interrupt.
pub fn cancel_key(cli: Option<AgentCli>) -> Result<CancelKey, AgentRuntimeError> {
    match cli {
        Some(AgentCli::ClaudeCode | AgentCli::Codex | AgentCli::OpenCode | AgentCli::GeminiCli) => {
            Ok(CancelKey::Escape)
        }
        Some(AgentCli::Custom) => Err(AgentRuntimeError::Unavailable(
            "this agent has no known cancel key".into(),
        )),
        None => Err(AgentRuntimeError::Unavailable(
            "the agent CLI of this session is not known (an earlier version started it and did not record it), so no cancel key is sent".into(),
        )),
    }
}

/// What reports agent status for a session, as the list says it (9.2-R12).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Tracking {
    /// The agent's terminal is attached and has a screen model.
    pub screens: bool,
}

impl Tracking {
    /// What is tracked, and what is not, as the list says it.
    #[must_use]
    pub fn describe(self) -> String {
        let screen = if self.screens {
            "The agent's terminal is read"
        } else {
            "Status is read only while the agent's terminal is open"
        };
        format!("{screen}; hook events and process exits are not read")
    }
}

/// One agent session as the list shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentRow {
    pub key: SessionKey,
    /// The launch token of the start.
    pub agent: Option<LaunchToken>,
    pub cli: Option<AgentCli>,
    /// The approval mode of the start.
    pub launch_mode: Option<AgentMode>,
    pub project: Option<ProjectId>,
    pub state: AgentState,
    pub confirmed_rule: Option<crate::ports::RuleRef>,
    pub outranked_rule: Option<crate::ports::RuleRef>,
    /// The current request's text and first observation, held only in memory.
    pub question: Option<(HostTime, tauminus_domain::osc_status::AgentQuestion)>,
    /// The stream that shows the session now, `None` while detached.
    pub attached: Option<SessionId>,
    /// The result is Completed or Failed and this device has not shown it.
    pub unseen: bool,
    /// The same result against the phone layout's seen mark.
    pub phone_unseen: bool,
    /// Changes on the first status confirmation after a cancel request on this device.
    pub cancel_report: u32,
    /// Stored beside the record to resume it, never its identity (1-R15).
    pub conversation: Option<AgentRef>,
    pub tracking: Tracking,
    /// The start as an order: its time over its place among the starts of this
    /// run, so the list sorts by it whatever order a snapshot of the rows comes
    /// in. Never changed for a record.
    pub order: String,
}

/// The last published input request and result for a session. Attention belongs
/// to a row change; a snapshot supplies current state without replaying it.
#[derive(Debug, PartialEq, Eq)]
struct AttentionObservation {
    activity: tauminus_domain::agent_status::Activity,
    serial: u64,
    input: Option<tauminus_domain::agent_status::InputKind>,
    question: Option<(HostTime, tauminus_domain::osc_status::AgentQuestion)>,
}

impl From<&AgentRow> for AttentionObservation {
    fn from(row: &AgentRow) -> Self {
        Self {
            activity: row.state.activity(),
            serial: row.state.result_serial(),
            input: row.state.input_kind(),
            question: row.question.clone(),
        }
    }
}

impl AttentionObservation {
    fn edge(&self, previous: Option<&Self>, row: &AgentRow) -> Option<Notice> {
        use tauminus_domain::agent_status::TurnResult;
        if row.state.is_stale() {
            return None;
        }
        if self.activity.needs_input()
            && previous.is_none_or(|old| {
                old.activity != self.activity
                    || old.input != self.input
                    || old.question != self.question
            })
        {
            return Some(Notice::NeedsInput);
        }
        if self.activity.is_working() || self.serial == previous.map_or(0, |old| old.serial) {
            return None;
        }
        match row.state.result()? {
            TurnResult::Failed if row.unseen || row.phone_unseen => Some(Notice::Failed),
            TurnResult::Completed if row.unseen || row.phone_unseen => Some(Notice::Completed),
            TurnResult::Interrupted => Some(Notice::Interrupted),
            _ => None,
        }
    }
}

/// A change to the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentChange {
    /// The row is new or changed.
    Row(Box<AgentRow>, Option<Notice>),
    /// The session is gone.
    Removed(SessionKey),
}

/// What a subscriber reads next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListEvent {
    /// Every row: first, and again after the subscriber fell behind.
    Rows(Vec<AgentRow>),
    Change(AgentChange),
}

/// The targets an automatic send may go to, and the rest with the reason.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gated {
    pub allowed: Vec<SessionId>,
    pub skipped: Vec<GateSkip>,
}

/// A target the gate refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateSkip {
    pub id: SessionId,
    /// The record's key; `None` for an agent pane with no record, whose
    /// status nothing reports.
    pub key: Option<SessionKey>,
    pub refusal: Refusal,
}

/// An in-memory offer for one confirmed input into one agent stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputConfirmation {
    pub key: SessionKey,
    pub stamp: String,
}

/// What the view decided an automatic write on, for one session. The
/// view counts an `epoch` per pane and raises it when the pane leaves or
/// joins a broadcast, or its sign-in state changes, and tells
/// [`AgentSessions::input_changed`]; `seen` is the output the view had
/// parsed, when the write belongs to the line it showed then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputGuard {
    pub session: SessionId,
    pub epoch: u64,
    pub seen: Option<u64>,
}

#[derive(Debug, Clone)]
struct PromptTicket {
    offer: InputConfirmation,
    revision: u64,
    changed_at: HostTime,
    kind: Option<tauminus_domain::agent_status::InputKind>,
    source: Source,
}

/// The reason and, only for a live Needs input prompt, a one-use confirmation.
#[derive(Debug, PartialEq, Eq)]
pub struct InputRefused {
    pub skip: GateSkip,
    pub confirmation: Option<InputConfirmation>,
}

#[derive(Clone, Copy)]
enum GateMode<'a> {
    Automatic(Option<&'a InputConfirmation>),
    UserSend,
    ContextSend,
    ConfirmedUserSend(&'a InputConfirmation),
}

impl GateMode<'_> {
    fn completion(
        self,
    ) -> Option<(
        crate::ports::ReportComplete,
        tokio::sync::oneshot::Receiver<bool>,
    )> {
        if matches!(self, Self::Automatic(_)) {
            return None;
        }
        let (reply, completed) = tokio::sync::oneshot::channel();
        Some((
            Box::new(move |sent| {
                let _ = reply.send(sent);
            }),
            completed,
        ))
    }
}

impl InputRefused {
    fn new(
        id: SessionId,
        key: Option<SessionKey>,
        refusal: Refusal,
        confirmation: Option<InputConfirmation>,
    ) -> Box<Self> {
        Box::new(Self {
            skip: GateSkip { id, key, refusal },
            confirmation,
        })
    }
}

struct PendingInput {
    id: SessionId,
    ticket: Option<PromptTicket>,
    handoff_mode: GateMode<'static>,
    guards: Vec<InputGuard>,
    source_echo: Option<Vec<u8>>,
    admitted: Instant,
}

impl PendingInput {
    fn begin(
        self,
        agents: &AgentSessions,
        start: &mut dyn FnMut() -> std::task::Poll<bool>,
        decide: impl FnOnce(Result<(), Box<InputRefused>>),
    ) -> bool {
        let Self {
            id,
            ticket,
            handoff_mode,
            guards,
            source_echo,
            admitted,
        } = self;
        let refused = move |key, refusal| InputRefused::new(id, key, refusal, None);
        let mut book = agents.book();
        let result = if let Some(ticket) = &ticket {
            agents
                .ticket_holds(&book, id, ticket)
                .then_some(())
                .ok_or_else(|| refused(Some(ticket.offer.key.clone()), Refusal::Changed))
        } else {
            agents.check_locked(&mut book, id, handoff_mode)
        };
        if let Err(refusal) = result {
            decide(Err(refusal));
            return false;
        }
        // The view's facts as the handoff finds them: a pane
        // that left the broadcast, or a prompt that moved on,
        // after the view asked.
        if let Err(refusal) = agents.accept_epochs(&mut book, &guards) {
            decide(Err(refused(None, refusal)));
            return false;
        }
        if let Err(reason) = agents.sessions.start_guarded_input(
            id,
            &guards,
            source_echo.as_deref().unwrap_or_default(),
            || {
                if admitted.elapsed() <= HANDOFF {
                    start()
                } else {
                    std::task::Poll::Pending
                }
            },
        ) {
            decide(Err(refused(None, reason)));
            return false;
        }
        // The confirmation is spent by the write it let out, and
        // stays for a retry when the write was busy.
        if ticket.is_some() {
            book.prompt_tickets.remove(&id);
        }
        true
    }
}

/// What to start: an agent CLI on a host, for a project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartRequest {
    pub host: HostRef,
    pub cli: AgentCli,
    pub mode: AgentMode,
    pub args: Vec<String>,
    pub project: Option<ProjectId>,
    pub folder: Option<String>,
    pub executable: Option<String>,
}

#[derive(Debug, Clone)]
struct Record {
    agent: Option<LaunchToken>,
    cli: Option<AgentCli>,
    launch_mode: Option<AgentMode>,
    project: Option<ProjectId>,
    state: AgentState,
    confirmed_rule: Option<(Evidence, crate::ports::RuleRef)>,
    outranked_rule: Option<(Evidence, crate::ports::RuleRef)>,
    attached: Option<SessionId>,
    seen_serial: [u64; 2],
    // Bind display text to the exact observed prompt; gaps, detach and status
    // transitions invalidate it even when another question has the same kind.
    question: Option<(u64, HostTime, tauminus_domain::osc_status::AgentQuestion)>,
    answered_revision: Option<u64>,
    report_after_cancel: bool,
    cancel_report: u32,
    /// The record's place in the start order (see `order_of`), set once when it
    /// is inserted and never changed.
    order: String,
    conversation: Option<AgentRef>,
}

impl Record {
    /// What a row says of the status, apart from when it was confirmed.
    fn shown(&self) -> impl PartialEq + use<> {
        let state = &self.state;
        (
            (state.activity(), state.input_kind(), state.source()),
            (state.result(), state.result_serial(), state.is_stale()),
            self.cancel_report,
        )
    }

    /// Publish one fresh confirmation to the requester even when it repeats the
    /// current status.
    fn accept_evidence(&mut self, state: AgentState) {
        if self.report_after_cancel
            && state.confirmation_revision() != self.state.confirmation_revision()
        {
            self.report_after_cancel = false;
            self.cancel_report = self.cancel_report.wrapping_add(1);
        }
        self.state = state;
    }
}

/// The start's time first, then its number among the starts of this run.
fn order_of(at: HostTime, made: u64) -> String {
    format!("{:016x}{:03x}l{made:016x}", at.0 / 1000, at.0 % 1000)
}

#[derive(Debug, Default)]
struct Book {
    records: HashMap<SessionKey, Record>,
    attention: HashMap<SessionKey, AttentionObservation>,
    by_agent: HashMap<LaunchToken, SessionKey>,
    by_stream: HashMap<SessionId, SessionKey>,
    prompt_tickets: HashMap<SessionId, PromptTicket>,
    next_ticket: u64,
    /// The newest input epoch the view told or a write carried, per
    /// session: a write decided at an older one is refused.
    input_epochs: HashMap<SessionId, u64>,
    /// How many records were made: it orders the starts of one millisecond (see
    /// `order_of`). Never decreases, also when records go.
    made: u64,
    /// Streams attached, and attaches under way.
    attached: usize,
    reserved: usize,
}

impl Book {
    fn offer_prompt(
        &mut self,
        id: SessionId,
        key: &SessionKey,
        state: AgentState,
        source: Source,
    ) -> InputConfirmation {
        self.next_ticket += 1;
        // A per-process salt prevents an offer surviving an app restart.
        let stamp = format!(
            "{:016x}-{}",
            self.by_stream.hasher().hash_one(0_u8),
            self.next_ticket
        );
        let offer = InputConfirmation {
            key: key.clone(),
            stamp,
        };
        self.prompt_tickets.insert(
            id,
            PromptTicket {
                offer: offer.clone(),
                revision: state.prompt_revision(),
                changed_at: state.changed_at(),
                kind: state.input_kind(),
                source,
            },
        );
        offer
    }

    fn cancellable_record(&mut self, key: &SessionKey) -> Result<&mut Record, AgentError> {
        let record = self.records.get(key).ok_or(AgentError::NotFound)?;
        if !record.state.can_cancel() {
            return Err(AgentRuntimeError::Unavailable(
                "the agent must have a current, active task to cancel".into(),
            )
            .into());
        }
        self.records.get_mut(key).ok_or(AgentError::NotFound)
    }

    /// The stream `session` ends, if its record shows it now: the record is
    /// detached and stale, in this one step, and its key is returned.
    fn detach_current(&mut self, session: SessionId) -> Option<SessionKey> {
        let key = self.by_stream.get(&session)?.clone();
        let record = self.records.get_mut(&key)?;
        if record.attached != Some(session) {
            return None;
        }
        record.attached = None;
        record.state = record.state.mark_stale();
        self.prompt_tickets.remove(&session);
        self.by_stream.remove(&session);
        self.attached -= 1;
        Some(key)
    }

    /// The key a report from stream `session` may change: the record shows
    /// that stream now. `None` for an older stream, one detached, or an
    /// unknown one.
    fn current_stream_key(&self, session: SessionId) -> Option<SessionKey> {
        let key = self.by_stream.get(&session)?;
        (self.records.get(key)?.attached == Some(session)).then(|| key.clone())
    }

    /// Derive attention from the last published row while the book is locked.
    fn publish_row(&mut self, key: &SessionKey, changes: &broadcast::Sender<AgentChange>) {
        if let Some(record) = self.records.get(key) {
            let row = Self::row(key, record);
            let current = AttentionObservation::from(&row);
            let edge = current.edge(self.attention.get(key), &row);
            self.attention.insert(key.clone(), current);
            let _ = changes.send(AgentChange::Row(Box::new(row), edge));
        }
    }

    fn row(key: &SessionKey, record: &Record) -> AgentRow {
        AgentRow {
            key: key.clone(),
            agent: record.agent.clone(),
            cli: record.cli,
            launch_mode: record.launch_mode,
            project: record.project.clone(),
            state: record.state,
            confirmed_rule: record
                .confirmed_rule
                .as_ref()
                .filter(|(report, _)| Some(*report) == record.state.confirmed_evidence())
                .map(|(_, rule)| rule.clone()),
            outranked_rule: record
                .outranked_rule
                .as_ref()
                .filter(|(report, _)| Some(*report) == record.state.outranked())
                .map(|(_, rule)| rule.clone()),
            question: record
                .question
                .as_ref()
                .and_then(|(revision, asked, text)| {
                    (record.state.prompt_revision() == *revision && !record.state.is_stale())
                        .then(|| (*asked, text.clone()))
                }),
            attached: record.attached,
            unseen: record.state.is_unseen(record.seen_serial[0]),
            phone_unseen: record.state.is_unseen(record.seen_serial[1]),
            cancel_report: record.cancel_report,
            conversation: record.conversation.clone(),
            tracking: Tracking {
                screens: record.attached.is_some(),
            },
            order: record.order.clone(),
        }
    }

    fn rows(&self) -> Vec<AgentRow> {
        self.records
            .iter()
            .map(|(key, record)| Self::row(key, record))
            .collect()
    }
}

/// The agent sessions on every host and the send gate. See the module.
pub struct AgentSessions {
    book: Arc<Mutex<Book>>,
    changes: broadcast::Sender<AgentChange>,
    sessions: Arc<SessionManager>,
    clock: Arc<dyn Fn() -> HostTime + Send + Sync>,
}

impl std::fmt::Debug for AgentSessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentSessions").finish_non_exhaustive()
    }
}

impl AgentSessions {
    /// `clock` gives the host time a record starts at; it never decides a
    /// status.
    pub fn new(
        sessions: Arc<SessionManager>,
        clock: impl Fn() -> HostTime + Send + Sync + 'static,
    ) -> Self {
        Self {
            book: Arc::default(),
            changes: broadcast::channel(CHANGES).0,
            sessions,
            clock: Arc::new(clock),
        }
    }

    fn book(&self) -> std::sync::MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Sends the row of `key` to subscribers, if it has a record. Called
    /// with the book locked, so changes go out in the order they happened.
    fn publish(&self, book: &mut Book, key: &SessionKey) {
        book.publish_row(key, &self.changes);
    }

    /// Changes `key`'s record with `change` and publishes it.
    fn update(&self, key: &SessionKey, change: impl FnOnce(&mut Record)) -> Result<(), AgentError> {
        let mut book = self.book();
        let record = book.records.get_mut(key).ok_or(AgentError::NotFound)?;
        change(record);
        self.publish(&mut book, key);
        Ok(())
    }

    /// The session is gone: its record goes.
    ///
    /// # Errors
    /// [`AgentError::NotFound`].
    pub fn remove(&self, key: &SessionKey) -> Result<(), AgentError> {
        let mut book = self.book();
        let record = book.records.remove(key).ok_or(AgentError::NotFound)?;
        if let Some(agent) = &record.agent {
            book.by_agent.remove(agent);
        }
        if let Some(id) = record.attached {
            book.prompt_tickets.remove(&id);
            book.by_stream.remove(&id);
            book.attached -= 1;
        }
        book.attention.remove(key);
        let _ = self.changes.send(AgentChange::Removed(key.clone()));
        Ok(())
    }

    /// Applies what the screen model of the pane that stream `session` shows
    /// reports.
    ///
    /// The invariant: a report from a stream changes its record only while
    /// that stream is the one the record shows, and the check and the change
    /// are one step under the book's lock. A report that was queued before its
    /// stream ended is dropped: it cannot clear the staleness a loss set.
    ///
    /// # Errors
    /// [`AgentError::NotFound`] when the stream is not the record's current
    /// one: the caller's reader ends.
    pub fn pane(&self, session: SessionId, signal: &PaneSignal) -> Result<(), AgentError> {
        let mut book = self.book();
        let key = book
            .current_stream_key(session)
            .ok_or(AgentError::NotFound)?;
        if let Some(record) = book.records.get_mut(&key) {
            if let PaneSignal::StillWorking(evidence) = signal {
                // It can open the send gate; the row is published only if it
                // says something new.
                let before = record.shown();
                record.accept_evidence(record.state.apply(*evidence));
                if record.shown() == before {
                    return Ok(());
                }
                self.publish(&mut book, &key);
                return Ok(());
            }
            let mut state = match signal {
                PaneSignal::Evidence { evidence, rule } => {
                    let state = record.state.apply(*evidence);
                    if state != record.state && matches!(evidence, Evidence::Screen(..)) {
                        if state.confirmed_evidence() == Some(*evidence)
                            || state.screen_prompt_evidence() == Some(*evidence)
                        {
                            record.confirmed_rule = rule.clone().map(|rule| (*evidence, rule));
                        }
                        if state.outranked() != record.state.outranked()
                            && state.outranked() == Some(*evidence)
                        {
                            record.outranked_rule = rule.clone().map(|rule| (*evidence, rule));
                        }
                    }
                    state
                }
                PaneSignal::Question { evidence, .. } => record.state.apply(*evidence),
                PaneSignal::Gap => record.state.mark_gap(Source::Screen),
                PaneSignal::ReportsLost => record.state.mark_gap(Source::Osc7501),
                // Taken above.
                PaneSignal::StillWorking(_) => record.state,
            };
            if record
                .question
                .as_ref()
                .is_some_and(|(revision, _, _)| *revision != state.prompt_revision())
            {
                record.question = None;
            }
            if state.confirmation_revision() != record.state.confirmation_revision()
                && state.source() == Some(Source::Osc7501)
            {
                let question = match signal {
                    PaneSignal::Question { question, .. }
                        if state.activity()
                            == tauminus_domain::agent_status::Activity::NeedsInput =>
                    {
                        Some(question)
                    }
                    _ => None,
                };
                let previous = record.question.as_ref().map(|(_, _, question)| question);
                if previous != question {
                    if state.prompt_revision() == record.state.prompt_revision() {
                        state = state.question_changed();
                    }
                    record.question = question
                        .map(|q| (state.prompt_revision(), state.confirmed_at(), q.clone()));
                }
            }
            record.accept_evidence(state);
        }
        self.publish(&mut book, &key);
        Ok(())
    }

    /// Reserves the row and stream capacity before the plain process is started.
    ///
    /// # Errors
    /// [`AgentError::Cap`] when every stream is taken.
    ///
    /// # Panics
    /// Never: `pty` is a valid runtime id.
    pub fn reserve_plain(
        &self,
        host: &HostRef,
        token: &LaunchToken,
    ) -> Result<(SessionKey, AttachSlot), AgentError> {
        let key = SessionKey::new(
            host.clone(),
            tauminus_domain::RuntimeInstance::plain_agent(token),
            tauminus_domain::RuntimeId::parse("pty").expect("fixed runtime id"),
        );
        let mut book = self.book();
        if book.attached + book.reserved >= MAX_ATTACHED {
            return Err(AgentError::Cap);
        }
        book.reserved += 1;
        let slot = AttachSlot {
            book: Arc::clone(&self.book),
            key: key.clone(),
            counted: true,
        };
        Ok((key, slot))
    }

    /// Records a plain process only after its actual PTY opened.
    ///
    /// # Errors
    /// [`AgentError::Duplicate`] when the key or the launch has a record.
    pub fn record_plain(
        &self,
        request: StartRequest,
        key: SessionKey,
        token: LaunchToken,
        conversation: Option<AgentRef>,
        launch_mode: Option<AgentMode>,
    ) -> Result<SessionKey, AgentError> {
        self.record(
            key,
            token,
            request.cli,
            AgentState::launched,
            launch_mode,
            request.project,
            conversation,
        )
    }

    #[expect(clippy::too_many_arguments, reason = "the parts of one new record")]
    fn record(
        &self,
        key: SessionKey,
        token: LaunchToken,
        cli: AgentCli,
        state: fn(HostTime) -> AgentState,
        launch_mode: Option<AgentMode>,
        project: Option<ProjectId>,
        conversation: Option<AgentRef>,
    ) -> Result<SessionKey, AgentError> {
        let mut book = self.book();
        if book.records.contains_key(&key) || book.by_agent.contains_key(&token) {
            return Err(AgentError::Duplicate);
        }
        let at = (self.clock)();
        book.by_agent.insert(token.clone(), key.clone());
        book.made += 1;
        let record = Record {
            agent: Some(token),
            cli: Some(cli),
            launch_mode,
            project,
            state: state(at),
            attached: None,
            seen_serial: [0; 2],
            question: None,
            answered_revision: None,
            report_after_cancel: false,
            cancel_report: 0,
            order: order_of(at, book.made),
            confirmed_rule: None,
            outranked_rule: None,
            conversation,
        };
        book.records.insert(key.clone(), record);
        self.publish(&mut book, &key);
        Ok(key)
    }

    /// The stream `id` shows the record of `slot` now.
    ///
    /// # Errors
    /// [`AgentError::NotFound`] when the record went meanwhile.
    fn attach(&self, mut slot: AttachSlot, id: SessionId) -> Result<(), AgentError> {
        let mut book = self.book();
        book.reserved -= 1;
        slot.counted = false;
        let key = slot.key.clone();
        let record = book.records.get_mut(&key).ok_or(AgentError::NotFound)?;
        record.attached = Some(id);
        book.attached += 1;
        book.by_stream.insert(id, key.clone());
        self.publish(&mut book, &key);
        Ok(())
    }

    /// Checks this live stream and its current agent under the record lock.
    /// A confirmation belongs only to this call and must match both identifiers.
    ///
    /// # Errors
    /// Returns the reason to show in the skipped list, and the key that a
    /// user can confirm when the stream still shows that agent.
    pub fn gate_input(
        &self,
        id: SessionId,
        confirmed: Option<&InputConfirmation>,
    ) -> Result<(), Box<InputRefused>> {
        self.check_locked(&mut self.book(), id, GateMode::Automatic(confirmed))
    }

    /// Checks whether a live agent can receive an explicit user send.
    ///
    /// # Errors
    /// The current refusal, without a confirmation offer.
    pub fn gate_user_send(&self, id: SessionId) -> Result<(), Box<InputRefused>> {
        self.check_locked(&mut self.book(), id, GateMode::UserSend)
    }

    /// Check an explicit context paste and offer the original prompt's ticket on refusal.
    /// # Errors
    /// The refusal and, for an identified current prompt, its one-use confirmation.
    pub fn gate_context_send(&self, id: SessionId) -> Result<(), Box<InputRefused>> {
        self.check_locked(&mut self.book(), id, GateMode::ContextSend)
    }

    /// The view's input epoch of `id` is now `epoch`: a write it decided at
    /// an older one is refused where its transport takes it. Kept as the
    /// newest seen, so a late call changes nothing. O(1), and O(n) over the
    /// sessions kept when `id` is new, which drops the closed ones.
    pub fn input_changed(&self, id: SessionId, epoch: u64) {
        let mut book = self.book();
        if !book.input_epochs.contains_key(&id) {
            book.input_epochs
                .retain(|session, _| self.sessions.meta(*session).is_ok());
            if self.sessions.meta(id).is_err() {
                return;
            }
        }
        let kept = book.input_epochs.entry(id).or_default();
        *kept = (*kept).max(epoch);
    }

    /// The newest input epoch known for `id`: where a view that takes the
    /// session over counts on from. O(1).
    pub fn input_epoch(&self, id: SessionId) -> u64 {
        self.book().input_epochs.get(&id).copied().unwrap_or(0)
    }

    /// Adopt a write's epoch for each live pane unless it already knows a
    /// newer one. Under the record lock.
    fn accept_epochs(&self, book: &mut Book, guards: &[InputGuard]) -> Result<(), Refusal> {
        for guard in guards {
            if self.sessions.meta(guard.session).is_err() {
                return Err(Refusal::Retargeted);
            }
            let kept = book.input_epochs.entry(guard.session).or_default();
            if *kept > guard.epoch {
                return Err(Refusal::Retargeted);
            }
            *kept = guard.epoch;
        }
        Ok(())
    }

    /// Reserves capacity without holding the record lock, then validates and
    /// enqueues before any other evidence or confirmation can intervene. The
    /// write is decided once more where its transport takes the first byte,
    /// under the record lock: it goes out only if the transport takes it at
    /// once, within [`HANDOFF`], the agent still allows it and its `guards`
    /// still hold. Otherwise it is refused, as busy when only the transport
    /// or the time stood in the way, and nothing of it is sent.
    pub async fn write_input(
        self: &Arc<Self>,
        id: SessionId,
        text: String,
        confirmed: Option<&InputConfirmation>,
        guards: Vec<InputGuard>,
    ) -> Result<Result<(), Box<InputRefused>>, crate::session::SessionError> {
        self.write_gated(id, text, GateMode::Automatic(confirmed), guards)
            .await
    }

    /// Sends text explicitly requested by the user, with the same handoff
    /// and pane guards as automatic input. Success waits for every write.
    ///
    /// # Errors
    /// A session error, or the current refusal without a confirmation offer.
    pub async fn write_user_send(
        self: &Arc<Self>,
        id: SessionId,
        text: String,
        guards: Vec<InputGuard>,
    ) -> Result<Result<(), Box<InputRefused>>, crate::session::SessionError> {
        self.write_gated(id, text, GateMode::UserSend, guards).await
    }

    /// Write explicit context, or return the offer for the prompt that refused the write.
    /// # Errors
    /// A session error, or the current gate refusal.
    pub async fn write_context_send(
        self: &Arc<Self>,
        id: SessionId,
        text: String,
        guards: Vec<InputGuard>,
    ) -> Result<Result<(), Box<InputRefused>>, crate::session::SessionError> {
        self.write_gated(id, text, GateMode::ContextSend, guards)
            .await
    }

    /// Send context after the user confirms this exact Needs input prompt.
    /// Admission rechecks its ticket at the transport, and success waits for
    /// the receiving transport to acknowledge the whole paste.
    pub async fn write_confirmed_user_send(
        self: &Arc<Self>,
        id: SessionId,
        text: String,
        confirmed: &InputConfirmation,
        guards: Vec<InputGuard>,
    ) -> Result<Result<(), Box<InputRefused>>, crate::session::SessionError> {
        self.write_gated(id, text, GateMode::ConfirmedUserSend(confirmed), guards)
            .await
    }

    async fn write_gated(
        self: &Arc<Self>,
        id: SessionId,
        text: String,
        mode: GateMode<'_>,
        guards: Vec<InputGuard>,
    ) -> Result<Result<(), Box<InputRefused>>, crate::session::SessionError> {
        let refused = move |key, refusal| InputRefused::new(id, key, refusal, None);
        let Some(permit) = self.sessions.try_reserve_input(id)? else {
            return Ok(Err(refused(None, Refusal::Busy)));
        };
        let admitted = Instant::now();
        let (reply, written) = tokio::sync::oneshot::channel();
        let (complete, completed) = mode.completion().unzip();
        // Held only by the check and the report: once both are gone without
        // answering, the wait below ends.
        let answer = {
            let reply = Arc::new(Mutex::new(Some(reply)));
            move |result| {
                if let Some(reply) = reply.lock().unwrap_or_else(PoisonError::into_inner).take() {
                    let _ = reply.send(result);
                }
            }
        };
        {
            let mut book = self.book();
            if let Err(refused) = self.check_locked(&mut book, id, mode) {
                return Ok(Err(refused));
            }
            if let Err(refusal) = self.accept_epochs(&mut book, &guards) {
                return Ok(Err(refused(None, refusal)));
            }
            for guard in &guards {
                if let Some(seen) = guard.seen
                    && self.sessions.moved_on(guard.session, seen).unwrap_or(true)
                {
                    return Ok(Err(refused(None, Refusal::PromptMoved)));
                }
            }
            let source_echo = guards
                .iter()
                .any(|g| g.session != id && g.seen.is_some())
                .then(|| text.as_bytes().to_vec());
            let (ticket, handoff_mode) = match mode {
                GateMode::Automatic(confirmed) => (
                    confirmed.and_then(|_| book.prompt_tickets.get(&id).cloned()),
                    GateMode::Automatic(None),
                ),
                GateMode::UserSend => (None, GateMode::UserSend),
                GateMode::ContextSend => (None, GateMode::ContextSend),
                GateMode::ConfirmedUserSend(_) => (
                    book.prompt_tickets.get(&id).cloned(),
                    GateMode::Automatic(None),
                ),
            };
            let check = PendingInput {
                id,
                ticket,
                handoff_mode,
                guards,
                source_echo,
                admitted,
            };
            let agents = Arc::downgrade(self);
            let decide = answer.clone();
            let check: crate::ports::BeginWrite = Box::new(move |start| {
                let Some(agents) = agents.upgrade() else {
                    return false;
                };
                check.begin(&agents, start, decide)
            });
            let report: crate::ports::ReportWrite = Box::new(move |sent: bool| {
                answer(if sent {
                    Ok(())
                } else {
                    Err(refused(None, Refusal::Failed))
                });
            });
            match self
                .sessions
                .admit_text(id, permit, text, (check, report), complete)
            {
                Ok(true) => {}
                Ok(false) => return Ok(Err(refused(None, Refusal::Busy))),
                Err(crate::session::SessionError::Transferring) => {
                    return Ok(Err(refused(None, Refusal::Transferring)));
                }
                Err(error) => return Err(error),
            }
        }
        let first = written
            .await
            .map_err(|_| crate::session::SessionError::NotFound(id))?;
        if first.is_ok()
            && let Some(completed) = completed
            && !completed.await.unwrap_or(false)
        {
            return Ok(Err(refused(None, Refusal::PartialWrite)));
        }
        Ok(first)
    }

    /// Whether the prompt a confirmation was offered for still stands: the
    /// stream shows the same agent, the offer is current, and the prompt's
    /// revision, time, kind and source are unchanged. Under the record lock.
    fn ticket_holds(&self, book: &Book, id: SessionId, ticket: &PromptTicket) -> bool {
        book.current_stream_key(id).as_ref() == Some(&ticket.offer.key)
            && book
                .prompt_tickets
                .get(&id)
                .is_some_and(|current| current.offer == ticket.offer)
            && self.sessions.meta(id).is_ok()
            && book.records.get(&ticket.offer.key).is_some_and(|record| {
                let state = record.state;
                !state.is_stale()
                    && agent_gate::check(&state) == Err(Refusal::NeedsInput)
                    && ticket.revision == state.prompt_revision()
                    && ticket.changed_at == state.changed_at()
                    && ticket.kind == state.input_kind()
                    && Some(ticket.source) == state.source()
            })
    }

    fn check_locked(
        &self,
        book: &mut Book,
        id: SessionId,
        mode: GateMode<'_>,
    ) -> Result<(), Box<InputRefused>> {
        let hard = |refusal| InputRefused::new(id, None, refusal, None);
        let meta = self.sessions.meta(id).map_err(|_| hard(Refusal::Gone))?;
        if meta.software_flow {
            return Err(hard(Refusal::SoftwareFlow));
        }
        let confirmed = match mode {
            GateMode::Automatic(confirmed) => confirmed,
            GateMode::UserSend | GateMode::ContextSend => None,
            GateMode::ConfirmedUserSend(confirmed) => Some(confirmed),
        };
        let key = book.current_stream_key(id);
        let Some(key) = key else {
            return if confirmed.is_some() {
                Err(hard(Refusal::Changed))
            } else if matches!(mode, GateMode::UserSend | GateMode::ContextSend) || meta.agent {
                Err(hard(Refusal::Unknown))
            } else {
                Ok(())
            };
        };
        let record = &book.records[&key];
        let state = record.state;

        let refused =
            |refusal, confirmation| InputRefused::new(id, Some(key.clone()), refusal, confirmation);
        if matches!(mode, GateMode::UserSend) {
            return agent_gate::check_user_send(&state).map_err(|reason| refused(reason, None));
        }
        let reason = if matches!(mode, GateMode::ContextSend) {
            agent_gate::check_user_send(&state)
        } else {
            agent_gate::check(&state)
        }
        .err();
        // A prompt to confirm is one the status shows, not one only the last
        // hook report still names.
        let prompt_source = state
            .source()
            .filter(|_| !state.is_stale() && agent_gate::check(&state) == Err(Refusal::NeedsInput));
        let Some(source) = prompt_source else {
            book.prompt_tickets.remove(&id);
            return if confirmed.is_some() {
                Err(refused(Refusal::Changed, None))
            } else if let Some(reason) = reason {
                Err(refused(reason, None))
            } else {
                Ok(())
            };
        };
        let same_prompt = book
            .prompt_tickets
            .get(&id)
            .filter(|ticket| {
                ticket.offer.key == key
                    && ticket.revision == state.prompt_revision()
                    && ticket.changed_at == state.changed_at()
                    && ticket.kind == state.input_kind()
                    && ticket.source == source
            })
            .map(|ticket| ticket.offer.clone());
        if let Some(offer) = &same_prompt
            && confirmed == Some(offer)
        {
            return Ok(());
        }
        let offer = same_prompt.unwrap_or_else(|| book.offer_prompt(id, &key, state, source));
        Err(refused(
            if confirmed.is_some() {
                Refusal::Changed
            } else {
                Refusal::NeedsInput
            },
            Some(offer),
        ))
    }

    /// Checks each target of an unattended send against its current stream.
    pub fn gate(&self, targets: &[SessionId]) -> Gated {
        let mut gated = Gated::default();
        for &id in targets {
            match self.gate_input(id, None) {
                Ok(()) => gated.allowed.push(id),
                Err(skipped) => gated.skipped.push(skipped.skip),
            }
        }
        gated
    }

    /// Sends the agent's cancel key and returns the launch that accepted it.
    ///
    /// # Errors
    /// [`AgentError::NotFound`], and [`AgentError::Runtime`] when the terminal
    /// is gone or busy.
    pub async fn cancel(&self, key: &SessionKey) -> Result<(), AgentError> {
        let unavailable = |why: &str| AgentRuntimeError::Unavailable(why.to_owned());
        let (id, interrupt) = {
            let book = self.book();
            let record = book.records.get(key).ok_or(AgentError::NotFound)?;
            let id = record
                .attached
                .ok_or_else(|| unavailable("the agent's terminal is no longer attached"))?;
            (id, cancel_key(record.cli)?)
        };
        let key = key.clone();
        let book = Arc::clone(&self.book);
        let admitted = Instant::now();
        let check: crate::ports::BeginWrite = Box::new(move |write| {
            let mut book = book.lock().unwrap_or_else(PoisonError::into_inner);
            let Ok(record) = book.cancellable_record(&key) else {
                return false;
            };
            if record.attached != Some(id) || admitted.elapsed() > HANDOFF {
                return false;
            }
            if write() == std::task::Poll::Ready(true) {
                record.report_after_cancel = true;
                return true;
            }
            false
        });
        let byte = match interrupt {
            CancelKey::Escape => '\u{1b}',
            CancelKey::CtrlC => '\u{3}',
        };
        self.write_agent_key(id, byte, check).await
    }

    /// Writes a source-supplied answer only while that exact question is current.
    ///
    /// # Errors
    /// Returns an error if the receiver, question or selected key changed before dispatch.
    pub async fn answer_question(
        &self,
        key: SessionKey,
        id: SessionId,
        revision: u64,
        hotkey: char,
    ) -> Result<(), AgentError> {
        let book = Arc::clone(&self.book);
        let admitted = Instant::now();
        let check: crate::ports::BeginWrite = Box::new(move |write| {
            let mut book = book.lock().unwrap_or_else(PoisonError::into_inner);
            if book.current_stream_key(id).as_ref() != Some(&key) {
                return false;
            }
            let Some(record) = book.records.get_mut(&key) else {
                return false;
            };
            let Some((observed, _, question)) = &record.question else {
                return false;
            };
            if record.answered_revision == Some(revision)
                || *observed != revision
                || record.state.prompt_revision() != revision
                || record.state.is_stale()
                || record.state.input_kind()
                    != Some(tauminus_domain::agent_status::InputKind::Question)
                || record.state.source() != Some(Source::Osc7501)
                || !question.keys.iter().any(|(choice, _)| *choice == hotkey)
                || admitted.elapsed() > HANDOFF
            {
                return false;
            }
            if write() != std::task::Poll::Ready(true) {
                return false;
            }
            // No second reader or delayed device may spend the same choice.
            record.answered_revision = Some(revision);
            true
        });
        self.write_agent_key(id, hotkey, check).await
    }

    async fn write_agent_key(
        &self,
        id: SessionId,
        byte: char,
        check: crate::ports::BeginWrite,
    ) -> Result<(), AgentError> {
        let unavailable = |why: &str| AgentRuntimeError::Unavailable(why.to_owned());
        let busy = || unavailable("the agent's terminal is busy or has changed");
        let failed = |error: crate::session::SessionError| unavailable(&error.to_string());
        let permit = self
            .sessions
            .try_reserve_input(id)
            .map_err(failed)?
            .ok_or_else(busy)?;
        let (report, written) = tokio::sync::oneshot::channel();
        let report = Box::new(move |sent| {
            let _ = report.send(sent);
        });
        if !self
            .sessions
            .admit_text(id, permit, byte.to_string(), (check, report), None)
            .map_err(failed)?
        {
            return Err(busy().into());
        }
        match tokio::time::timeout(HANDOFF, written).await {
            Ok(Ok(true)) => Ok(()),
            _ => Err(busy().into()),
        }
    }

    /// This device showed `key`'s result to the user.
    ///
    /// # Errors
    /// [`AgentError::NotFound`].
    pub fn seen(&self, key: &SessionKey) -> Result<(), AgentError> {
        self.seen_on(key, crate::state::DeviceClass::Desktop, None)
            .map(|_| ())
    }

    /// Marks only the observed result on the device class that displayed it.
    ///
    /// # Errors
    /// [`AgentError::NotFound`].
    pub fn seen_on(
        &self,
        key: &SessionKey,
        device: crate::state::DeviceClass,
        observed: Option<u64>,
    ) -> Result<bool, AgentError> {
        let mut matched = false;
        self.update(key, |record| {
            let serial = record.state.result_serial();
            if observed.is_none_or(|seen| seen == serial) {
                let index = match device {
                    crate::state::DeviceClass::Desktop => 0,
                    crate::state::DeviceClass::Phone => 1,
                };
                record.seen_serial[index] = serial;
                matched = true;
            }
        })?;
        Ok(matched)
    }

    /// Whether `key` is an agent session: it has a record. What attaches such
    /// a session flags it, so no password or agent forwarding goes to it.
    pub fn is_agent(&self, key: &SessionKey) -> bool {
        self.book().records.contains_key(key)
    }

    /// Current row for one exact identity, including whether its result has been seen.
    #[must_use]
    pub fn row(&self, key: &SessionKey) -> Option<AgentRow> {
        let book = self.book();
        book.records.get(key).map(|record| Book::row(key, record))
    }

    /// A stream of an agent session is attached: the record shows it
    /// attached, and the pane's screen model starts reporting on it. `slot`
    /// was reserved before the stream opened, so the cap held before any
    /// stream opened; `session` is the stream. The screen model's signals
    /// feed [`Self::pane`] until the stream ends.
    ///
    /// # Errors
    /// [`AgentError::NotFound`] when the record went or the session ended
    /// meanwhile; nothing stays attached then.
    pub fn stream_started(
        self: &Arc<Self>,
        slot: AttachSlot,
        session: SessionId,
        stream: &StreamHandle,
        screens: &dyn ScreenModel,
        size: TerminalSize,
    ) -> Result<(), AgentError> {
        let key = slot.key.clone();
        self.attach(slot, session)?;
        // A stream that ended before it was registered had no record to
        // detach: the flag is set before the end looks for the record and
        // read after the stream was registered, so one of the two sees the
        // other.
        if stream.has_ended() {
            self.stream_closed(session, stream.was_lost());
            return Err(AgentError::NotFound);
        }
        let agent = self
            .book()
            .records
            .get(&key)
            .and_then(|record| record.cli)
            .map_or("unknown", AgentCli::id);
        let (signals, mut heard) = tokio::sync::mpsc::channel(64);
        let Ok(status) = self.sessions.status(session) else {
            self.stream_ended(session);
            return Err(AgentError::NotFound);
        };
        let tap = screens.watch(&key.host, agent, size, signals, status);
        if self
            .sessions
            .set_tap(session, TapKind::Agent, Some(tap))
            .is_err()
        {
            self.stream_ended(session);
            return Err(AgentError::NotFound);
        }
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            while let Some(signal) = heard.recv().await {
                let Some(sessions) = weak.upgrade() else {
                    return;
                };
                if sessions.pane(session, &signal).is_err() {
                    return;
                }
            }
        });
        Ok(())
    }

    /// The stream `session` ended, and the agent's process with it, so its
    /// record goes.
    pub fn stream_ended(&self, session: SessionId) {
        self.stream_closed(session, false);
    }

    /// The connection of stream `session` was lost. The record stays, detached
    /// and stale with its last known state: its process may still run on the
    /// host, and a lost connection never makes a session disappear or look
    /// finished (9.4).
    pub fn stream_lost(&self, session: SessionId) {
        self.stream_closed(session, true);
    }

    fn stream_closed(&self, session: SessionId, lost: bool) {
        let mut book = self.book();
        if let Some(key) = book.detach_current(session) {
            if !lost {
                drop(book);
                let _ = self.remove(&key);
                return;
            }
            self.publish(&mut book, &key);
        }
    }

    /// `inner` as the sink of a stream the lifecycle follows: the output and
    /// the end pass through, and the end detaches the record. The handle is
    /// where the stream's id goes once the session is attached.
    pub fn sink<S: OutputSink>(self: &Arc<Self>, inner: S) -> (StreamSink<S>, Arc<StreamHandle>) {
        let (follower, handle) = self.follow();
        (StreamSink { inner, follower }, handle)
    }

    fn follow(self: &Arc<Self>) -> (Arc<StreamEnd>, Arc<StreamHandle>) {
        let handle = Arc::new(StreamHandle::default());
        let follower = Arc::new(StreamEnd {
            sessions: Arc::downgrade(self),
            handle: Arc::clone(&handle),
        });
        (follower, handle)
    }

    /// Every row now.
    pub fn rows(&self) -> Vec<AgentRow> {
        self.book().rows()
    }

    /// Streams the list: every row first, then each change.
    pub fn subscribe(&self) -> AgentList {
        let book = self.book();
        AgentList {
            first: Some(book.rows()),
            changes: self.changes.subscribe(),
            book: Arc::clone(&self.book),
        }
    }
}

/// A stream's sink that tells the use case when the stream ends. See
/// [`AgentSessions::sink`].
#[derive(Debug)]
pub struct StreamSink<S> {
    inner: S,
    follower: Arc<StreamEnd>,
}

/// Follows an agent's stream to its end, whichever view shows it by then.
#[derive(Debug)]
struct StreamEnd {
    sessions: Weak<AgentSessions>,
    handle: Arc<StreamHandle>,
}

/// What a [`StreamSink`] shares with the code that attaches its stream: the
/// stream's id once the session exists, and whether the stream ended already.
/// The end can come before the id is known, or before the record shows the
/// stream; the flag keeps it, and [`AgentSessions::stream_started`] reads it
/// after registering the stream.
#[derive(Debug, Default)]
pub struct StreamHandle {
    session: std::sync::OnceLock<SessionId>,
    ended: std::sync::atomic::AtomicBool,
    /// The end was a lost connection.
    lost: std::sync::atomic::AtomicBool,
}

impl StreamHandle {
    /// Records the id of the stream's session, once.
    ///
    /// # Errors
    /// The id given, when one was set already.
    pub fn set(&self, session: SessionId) -> Result<(), SessionId> {
        self.session.set(session)
    }

    /// Whether the stream ended already.
    pub fn has_ended(&self) -> bool {
        self.ended.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Whether the stream ended by losing its connection.
    fn was_lost(&self) -> bool {
        self.lost.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl crate::ports::StreamFollower for StreamEnd {
    fn ended(&self, lost: bool) {
        // The flags first: a stream that is registered after this point
        // reads them, and one registered before is found below.
        self.handle
            .lost
            .store(lost, std::sync::atomic::Ordering::SeqCst);
        self.handle
            .ended
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if let (Some(sessions), Some(session)) =
            (self.sessions.upgrade(), self.handle.session.get())
        {
            sessions.stream_closed(*session, lost);
        }
    }
}

impl<S: OutputSink> OutputSink for StreamSink<S> {
    fn send_screen(&self, at: u64, snapshot: crate::ScreenSnapshot) -> bool {
        self.inner.send_screen(at, snapshot)
    }

    fn send_answered(&self) {
        self.inner.send_answered();
    }

    fn send_away(&self, away: bool) {
        self.inner.send_away(away);
    }

    fn send_gap(&self) {
        self.inner.send_gap();
    }

    fn send_grid(&self, size: TerminalSize) {
        self.inner.send_grid(size);
    }

    fn send_output(&self, at: u64, batch: Vec<u8>) -> Result<(), SinkClosed> {
        self.inner.send_output(at, batch)
    }

    fn send_exit(&self, code: Option<u32>) {
        self.inner.send_exit(code);
    }

    fn send_lost(&self) {
        self.inner.send_lost();
    }

    fn page(&self) -> Option<u64> {
        self.inner.page()
    }

    fn follower(&self) -> Option<Arc<dyn crate::ports::StreamFollower>> {
        Some(Arc::clone(&self.follower) as Arc<dyn crate::ports::StreamFollower>)
    }
}

/// One of the [`MAX_ATTACHED`] streams, reserved for one attach. Dropped
/// before [`AgentSessions::attach`], it frees the stream.
#[derive(Debug)]
pub struct AttachSlot {
    book: Arc<Mutex<Book>>,
    key: SessionKey,
    counted: bool,
}

impl Drop for AttachSlot {
    fn drop(&mut self) {
        if self.counted {
            self.book
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .reserved -= 1;
        }
    }
}

/// A subscription to the list.
#[derive(Debug)]
pub struct AgentList {
    first: Option<Vec<AgentRow>>,
    changes: broadcast::Receiver<AgentChange>,
    book: Arc<Mutex<Book>>,
}

impl AgentList {
    /// The next event; `None` once the use case is gone. A subscriber that
    /// fell more than [`CHANGES`] behind gets every row again.
    pub async fn next(&mut self) -> Option<ListEvent> {
        if let Some(rows) = self.first.take() {
            return Some(ListEvent::Rows(rows));
        }
        match self.changes.recv().await {
            Ok(change) => Some(ListEvent::Change(change)),
            Err(broadcast::error::RecvError::Lagged(_)) => {
                let book = self.book.lock().unwrap_or_else(PoisonError::into_inner);
                // Changes queued before this read are in the rows.
                self.changes = self.changes.resubscribe();
                Some(ListEvent::Rows(book.rows()))
            }
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }
}
