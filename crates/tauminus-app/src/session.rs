// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use tauminus_domain::agent_gate::Refusal;
use tauminus_domain::{
    FlowControl, FlowSignal, OutputBatcher, PROMPT_TAIL, SessionId, SessionMeta, TerminalSize,
    Wants, Watermarks, at_secret_prompt,
};
use thiserror::Error;
use tokio::sync::mpsc::error::TryRecvError;
use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore, broadcast, mpsc, oneshot, watch};
use tokio::time::Instant;
use tracing::{debug, warn};

use crate::ports::{
    Foreground, InputDelivery, LaunchError, OutputSink, OutputTap, Secret, TerminalEvent,
    TerminalInput, TerminalStream, Terminator, TransferAnswer, TransferHost,
};

mod chat_input;
pub(crate) use chat_input::PasteDelivery;
pub use chat_input::{CHAT_TURN_LIMIT, ChatInput, QUEUE_SETTLE, SubmittedPrompt};

/// Limits and timings for terminal sessions.
#[derive(Debug, Clone, Copy)]
pub struct SessionConfig {
    /// Open sessions allowed at once. Each one holds a pump task and the
    /// adapter's I/O threads or tasks, so the count must be bounded.
    pub max_sessions: usize,
    /// Batch size that is sent without waiting for the flush interval.
    pub flush_bytes: usize,
    /// Under sustained output, the longest time bytes wait in the batcher.
    /// Output after a quiet period is sent at once.
    pub flush_interval: Duration,
    pub watermarks: Watermarks,
    /// How long a closed session waits for its stream to report an exit.
    /// A process that ignores hang-up must not hold a session slot forever.
    pub close_grace: Duration,
}

impl Default for SessionConfig {
    fn default() -> Self {
        Self {
            max_sessions: 64,
            flush_bytes: 64 * 1024,
            flush_interval: Duration::from_millis(8),
            watermarks: Watermarks::default(),
            close_grace: Duration::from_secs(2),
        }
    }
}

#[derive(Debug, Error)]
pub enum SessionError {
    #[error("{0} does not exist or has ended")]
    NotFound(SessionId),
    #[error("cannot open more than {max} sessions")]
    LimitReached { max: usize },
    #[error("failed to start session")]
    Launch(#[source] LaunchError),
    #[error("a file transfer runs in this session: Ctrl+C cancels it")]
    Transferring,
    #[error("this device is watching the session")]
    Watching,
    #[error("the current controller still has input in flight")]
    ControlBusy,
    #[error("control of this session changed; check the current controller and try again")]
    ControlChanged,
    #[error("the live screen exceeds the checkpoint model's capacity")]
    ScreenCheckpointUnavailable,
}

/// Host-issued proof of one control grant. A relay retains this on the
/// authenticated connection. Taking control issues a new grant even when a
/// former controller returns, so its earlier grant cannot send again.
#[derive(Clone, Debug)]
pub struct SessionLease(Arc<Option<DeviceView>>);

#[derive(Debug)]
struct DeviceView {
    connection: u64,
    open: Arc<Mutex<bool>>,
}

#[derive(Clone, Copy)]
enum InputSource<'a> {
    Desktop,
    Peer(Option<&'a SessionLease>),
}

impl InputSource<'_> {
    /// A device's live view and transport grant stay locked through its effect.
    /// Acquire them before the session registry or controller, never across an await.
    fn with_access<T>(
        self,
        id: SessionId,
        authority: Option<&Arc<dyn DeviceAuthorizer>>,
        effect: impl FnOnce() -> T,
    ) -> Option<T> {
        let view = match self {
            Self::Desktop => None,
            Self::Peer(lease) => lease?.0.as_ref().as_ref(),
        };
        let Some(view) = view else {
            return Some(effect());
        };
        let open = lock(&view.open);
        if !*open {
            return None;
        }
        let mut effect = Some(effect);
        let mut result = None;
        authority?.with_access(view.connection, id, &mut |access| {
            if access == DeviceAccess::MayTakeControl
                && let Some(effect) = effect.take()
            {
                result = Some(effect());
            }
        });
        result
    }
}

/// The longest [`SessionManager::close_and_wait`] waits for a permit.
const RELEASE_WAIT: Duration = Duration::from_secs(10);

/// How long the pump of an agent's session holds its first output for the
/// screen model's tap, so the model sees the stream from its first byte, the
/// full redraw of an attach included. A session whose tap never comes shows
/// its output after this and the model starts mid-stream, as before.
pub(crate) const AGENT_TAP_WAIT: Duration = Duration::from_secs(5);

/// A reserved place for one session. Reserve before starting a process or a
/// connection, so a full session table never leaves a stray process behind.
/// Dropping the slot returns it; the pump holds it until the stream ends.
#[derive(Debug)]
pub struct SessionSlot {
    _permit: OwnedSemaphorePermit,
    size: TerminalSize,
}

impl SessionSlot {
    /// Records the dimensions used when starting this stream.
    #[must_use]
    pub fn with_size(mut self, size: TerminalSize) -> Self {
        self.size = size;
        self
    }
}

/// Runs terminal sessions: routes input and resizes to their streams, and
/// output to their sinks, with batching and flow control.
///
/// The manager does not know how a stream was started. Use cases such as
/// [`crate::LocalShells`] start a stream and [`attach`](Self::attach) it.
///
/// Shared state:
/// - `sessions` maps ids to live sessions under a `std` mutex. The lock is held
///   only to insert, look up, or remove an entry, never across an `.await`.
/// - `slots` bounds live sessions. A session's permit lives in its pump task,
///   so a slot frees only when the stream has actually ended.
/// - Each session's [`SessionControl`] is shared between the manager and the
///   pump through atomics and `Notify`.
///
/// Each pump task owns its batcher and flow control state, so they need no
/// lock.
#[derive(Debug)]
pub struct SessionManager {
    config: SessionConfig,
    next_id: AtomicU64,
    slots: Arc<Semaphore>,
    sessions: Arc<Mutex<HashMap<SessionId, SessionEntry>>>,
    /// Where file transfers ask and keep files; none, and output is shown
    /// as it is.
    transfers: std::sync::OnceLock<Arc<dyn TransferHost>>,
    /// Shared with each pump, which reports the end of its session.
    device_authorizer: Arc<std::sync::OnceLock<Arc<dyn DeviceAuthorizer>>>,
    /// Makes each session's [`TapKind::Outputs`] tap as it attaches.
    outputs: std::sync::OnceLock<Arc<dyn TapMaker>>,
}

/// Makes a tap for each session as it attaches, so the tap hears the
/// session from its first byte.
pub trait TapMaker: Send + Sync + std::fmt::Debug + 'static {
    /// The tap for `session`, or none. Called once, before its pump starts.
    fn tap(&self, session: SessionId, meta: &SessionMeta) -> Option<Arc<dyn OutputTap>>;
}

#[derive(Debug)]
struct SessionEntry {
    recover_screen: mpsc::Sender<oneshot::Sender<Result<(), SessionError>>>,
    control_revision: u32,
    local_generation: Arc<()>,
    input: mpsc::Sender<TerminalInput>,
    control: Arc<SessionControl>,
    meta: SessionMeta,
    /// The pump owns the terminator; this only reads what runs in front of
    /// the shell, and never keeps a session's stream from ending.
    terminator: Weak<dyn Terminator>,
}

/// A managed desktop send may wait for the agent gate after it reserves space.
/// A conditional write never waits behind a tracked key or resize: it
/// acquires admission before taking the agent book, just like queue capacity.
pub(crate) struct DesktopInputPermit {
    permit: mpsc::OwnedPermit<TerminalInput>,
    generation: Arc<()>,
    admission: Option<tokio::sync::OwnedMutexGuard<()>>,
}

#[derive(Debug, Default)]
struct ControllerState {
    holder: Option<SessionLease>,
    closed: bool,
}

impl ControllerState {
    fn allows(&self, source: InputSource<'_>) -> bool {
        !self.closed
            && match (&self.holder, source) {
                (None, InputSource::Desktop) => true,
                (Some(current), InputSource::Peer(Some(grant))) => {
                    Arc::ptr_eq(&current.0, &grant.0)
                }
                _ => false,
            }
    }
}

impl SessionEntry {
    fn check_controller(&self, source: InputSource<'_>) -> Result<(), SessionError> {
        if lock(&self.control.controller).allows(source) {
            Ok(())
        } else {
            Err(SessionError::Watching)
        }
    }
}

impl Drop for SessionEntry {
    fn drop(&mut self) {
        lock(&self.control.controller).closed = true;
    }
}

#[derive(Debug, Default)]
struct DesktopControl {
    grid: TerminalSize,
    observer: Option<watch::Sender<(bool, u32, TerminalSize)>>,
}

/// Signals from the manager to one session's pump.
#[derive(Debug, Default)]
struct SessionControl {
    chat_input: Option<Arc<ChatInput>>,
    controller: Mutex<ControllerState>,
    desktop: Mutex<DesktopControl>,
    screen: Mutex<screen::ScreenHistory>,
    /// Created on first device attach; existing desktop sessions need no output queue.
    device_output: std::sync::OnceLock<broadcast::Sender<Arc<[u8]>>>,
    /// Managed input queued or in flight at the physical writer.
    pending_writes: Arc<AtomicUsize>,
    /// The pump has ended and the session's permit is back.
    released: AtomicBool,
    released_wake: Notify,
    /// Acknowledged bytes not yet applied by the pump. A flood of small acks
    /// costs one wake-up.
    acked_bytes: AtomicUsize,
    acked: Notify,
    closed: Notify,
    /// The agent slot of the taps was set: the pump of an agent's session
    /// stops holding its output.
    agent_tap_set: Notify,
    /// A recording and an agent screen model listening to the output.
    tap: TapSlot,
    /// Bytes of output the session has shown.
    received: AtomicU64,
    /// The last of it: the prompt a password fill looks for.
    recent: Mutex<Recent>,
    /// `received` when a password was last filled. 0 at first, which no
    /// fill sees: a fill needs a prompt, so output.
    filled_at: AtomicU64,
    /// The user's answer to an offer, and the offer's number, for the pump.
    transfer_answer: Mutex<Option<(u64, TransferAnswer)>>,
    transfer_answered: Notify,
    /// The number of the offer waiting or being received, set by the
    /// pump; a cancel names the one it was asked for, so one asked as a
    /// transfer ends never stops the next.
    transfer_offer: AtomicU64,
    /// What the waiting offer asks, as `wants_code`; 0 when none waits.
    transfer_waiting: AtomicU8,
    transfer_cancel_offer: AtomicU64,
    transfer_cancel: Notify,
    /// The writer task took what was queued for the host: a send goes on.
    transfer_drained: Arc<Notify>,
    /// Writes that went to the stream: after a transfer stops, a key
    /// typed means what comes next is the shell's.
    inputs: Arc<AtomicU64>,
}

/// Output a session keeps, from its end.
pub const RECENT_OUTPUT: usize = 16 * 1024;

/// Screen changes can consume space without producing any terminal bytes.
const MAX_DESKTOP_MARKS: usize = 256;

/// The last [`RECENT_OUTPUT`] bytes of output, as a ring: a chunk costs
/// O(min(chunk, `RECENT_OUTPUT`)) and moves nothing already kept.
#[derive(Debug, Default)]
struct Recent {
    /// Held under the output lock so a transfer and the first automatic write
    /// cannot both take ownership of the terminal.
    transferring: bool,
    buf: Vec<u8>,
    /// Where the oldest byte is, once `buf` is full.
    start: usize,
}

impl Recent {
    fn push(&mut self, chunk: &[u8]) {
        if chunk.len() >= RECENT_OUTPUT {
            self.buf.clear();
            self.buf
                .extend_from_slice(&chunk[chunk.len() - RECENT_OUTPUT..]);
            self.start = 0;
            return;
        }
        if self.buf.capacity() == 0 {
            self.buf.reserve_exact(RECENT_OUTPUT);
        }
        let fill = (RECENT_OUTPUT - self.buf.len()).min(chunk.len());
        self.buf.extend_from_slice(&chunk[..fill]);
        let mut rest = &chunk[fill..];
        // At most twice: up to the end, then from the front.
        while !rest.is_empty() {
            let n = (RECENT_OUTPUT - self.start).min(rest.len());
            self.buf[self.start..self.start + n].copy_from_slice(&rest[..n]);
            self.start = (self.start + n) % RECENT_OUTPUT;
            rest = &rest[n..];
        }
    }

    fn moved_on(&self, received: u64, seen: u64) -> bool {
        const MARK: &[u8] = b"\x1b]133;A";
        let Some(gap) = received.checked_sub(seen).filter(|gap| *gap > 0) else {
            return false;
        };
        let Ok(gap) = usize::try_from(gap) else {
            return true;
        };
        if gap > RECENT_OUTPUT {
            return true;
        }
        // A mark that began before `seen` and ends after it counts too.
        let reach = usize::try_from(received)
            .unwrap_or(usize::MAX)
            .min(gap + MARK.len() - 1);
        let after = self.last(reach);
        after[after.len() - gap..].contains(&b'\n')
            || after.windows(MARK.len()).any(|window| window == MARK)
    }

    /// Since the view accepted a completion, only display modes may
    /// change. On a peer write the source may also have echoed all or a
    /// prefix of the suffix it already received.
    fn still_completing(&self, received: u64, seen: u64, mut echo: &[u8]) -> bool {
        let gap = received.saturating_sub(seen);
        if gap > self.buf.len() as u64 {
            return false;
        }
        let bytes = self.last(usize::try_from(gap).unwrap_or(self.buf.len()));
        let mut rest = bytes.as_slice();
        while let Some((&byte, next)) = rest.split_first() {
            if let Some(csi) = rest.strip_prefix(b"\x1b[") {
                let Some(end) = csi.iter().position(|b| (0x40..=0x7e).contains(b)) else {
                    return false;
                };
                let (params, command) = csi.split_at(end);
                let appearance = command[0] == b'm'
                    && params
                        .iter()
                        .all(|b| b.is_ascii_digit() || matches!(b, b';' | b':'));
                let mode = matches!(command[0], b'h' | b'l') && matches!(params, b"?25" | b"?2004");
                if !appearance && !mode {
                    return false;
                }
                rest = &command[1..];
            } else if !byte.is_ascii_control() && echo.first() == Some(&byte) {
                echo = &echo[1..];
                rest = next;
            } else {
                return false;
            }
        }
        true
    }

    /// The last `n` bytes, oldest first. O(n).
    fn last(&self, n: usize) -> Vec<u8> {
        let (newer, older) = self.buf.split_at(self.start);
        let skip = self.buf.len().saturating_sub(n);
        let mut out = Vec::with_capacity(self.buf.len() - skip);
        if skip < older.len() {
            out.extend_from_slice(&older[skip..]);
            out.extend_from_slice(newer);
        } else {
            out.extend_from_slice(&newer[skip - older.len()..]);
        }
        out
    }
}

/// Who listens to a session's output. Each kind has one slot, so a
/// recording, an agent pane's screen model and the keeping of commands'
/// output hear the same session without knowing of each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TapKind {
    Recording,
    /// The screen model of an agent pane (ADR 0037).
    Agent,
    /// Keeps each command's full output (ADR 0048).
    Outputs,
}

/// The taps, and whether the pump has ended: a tap put on after that would
/// never be ended, so none goes on.
#[derive(Default)]
struct TapSlot(Mutex<Taps>);

#[derive(Default)]
struct Taps {
    recording: Option<Arc<dyn OutputTap>>,
    agent: Option<Arc<dyn OutputTap>>,
    outputs: Option<Arc<dyn OutputTap>>,
    ended: bool,
}

impl Taps {
    fn slot(&mut self, kind: TapKind) -> &mut Option<Arc<dyn OutputTap>> {
        match kind {
            TapKind::Recording => &mut self.recording,
            TapKind::Agent => &mut self.agent,
            TapKind::Outputs => &mut self.outputs,
        }
    }

    /// Every tap, cloned so they are called outside the lock. O(1).
    fn all(&self) -> [Option<Arc<dyn OutputTap>>; 3] {
        [
            self.recording.clone(),
            self.agent.clone(),
            self.outputs.clone(),
        ]
    }
}

impl std::fmt::Debug for TapSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let taps = lock(&self.0);
        f.debug_struct("TapSlot")
            .field("recording", &taps.recording.is_some())
            .field("agent", &taps.agent.is_some())
            .field("outputs", &taps.outputs.is_some())
            .field("ended", &taps.ended)
            .finish()
    }
}

impl SessionManager {
    pub fn new(config: SessionConfig) -> Self {
        Self {
            config,
            next_id: AtomicU64::new(1),
            slots: Arc::new(Semaphore::new(config.max_sessions)),
            sessions: Arc::default(),
            transfers: std::sync::OnceLock::new(),
            device_authorizer: Arc::default(),
            outputs: std::sync::OnceLock::new(),
        }
    }

    /// Gives each session attached from now on the [`TapKind::Outputs`] tap
    /// `maker` makes. Set once; sessions attached before have none.
    pub fn set_outputs_tap_maker(&self, maker: Arc<dyn TapMaker>) {
        let _ = self.outputs.set(maker);
    }

    /// Lets sessions that can carry one take file transfers (ADR 0025),
    /// asking `host`. Sessions attached before are not changed.
    pub fn set_transfer_host(&self, host: Arc<dyn TransferHost>) {
        let _ = self.transfers.set(host);
    }

    /// The user's answer to offer `offer` of session `id`'s host: a
    /// folder to receive into, files to send, or no. An answer to any other
    /// offer (a second click, or one that came after the offer went) is
    /// ignored.
    pub fn answer_transfer(
        &self,
        id: SessionId,
        offer: u64,
        answer: TransferAnswer,
    ) -> Result<(), SessionError> {
        let control = self.control(id)?;
        // Only the offer waiting now: none is kept for one still to come.
        if !lock(&control.recent).transferring
            || control.transfer_offer.load(Ordering::Relaxed) != offer
        {
            return Ok(());
        }
        *lock(&control.transfer_answer) = Some((offer, answer));
        control.transfer_answered.notify_one();
        Ok(())
    }

    /// The offer session `id`'s host made that waits for the user: its
    /// number and what it asks.
    pub fn waiting_offer(&self, id: SessionId) -> Result<Option<(u64, Wants)>, SessionError> {
        let control = self.control(id)?;
        let wants = match control.transfer_waiting.load(Ordering::Acquire) {
            1 => Wants::Receive,
            2 => Wants::Send,
            _ => return Ok(None),
        };
        Ok(Some((
            control.transfer_offer.load(Ordering::Relaxed),
            wants,
        )))
    }

    /// Stops session `id`'s transfer, or declines its offer. Nothing when
    /// none runs.
    pub fn cancel_transfer(&self, id: SessionId) -> Result<(), SessionError> {
        let control = self.control(id)?;
        if lock(&control.recent).transferring {
            Self::cancel(&control);
        }
        Ok(())
    }

    fn cancel(control: &SessionControl) {
        control.transfer_cancel_offer.store(
            control.transfer_offer.load(Ordering::Relaxed),
            Ordering::Relaxed,
        );
        control.transfer_cancel.notify_one();
    }

    pub fn reserve(&self) -> Result<SessionSlot, SessionError> {
        Arc::clone(&self.slots)
            .try_acquire_owned()
            .map(|permit| SessionSlot {
                _permit: permit,
                size: TerminalSize::default(),
            })
            .map_err(|_| SessionError::LimitReached {
                max: self.config.max_sessions,
            })
    }

    /// Starts moving `stream`'s output to `sink` until the stream ends.
    ///
    /// Must be called inside a tokio runtime: it spawns the session's pump.
    pub fn attach(
        &self,
        slot: SessionSlot,
        stream: TerminalStream,
        sink: impl OutputSink,
        meta: SessionMeta,
    ) -> SessionId {
        self.attach_with_chat_input(slot, stream, sink, meta, None)
    }

    /// Attach the launch's input fence before the session ID is published.
    pub fn attach_with_chat_input(
        &self,
        slot: SessionSlot,
        stream: TerminalStream,
        sink: impl OutputSink,
        meta: SessionMeta,
        chat_input: Option<Arc<ChatInput>>,
    ) -> SessionId {
        let TerminalStream {
            input,
            events,
            terminator,
        } = stream;
        let id = SessionId::new(self.next_id.fetch_add(1, Ordering::Relaxed));
        let terminator: Arc<dyn Terminator> = Arc::from(terminator);
        let agent = meta.agent;
        let control = Arc::new(SessionControl {
            chat_input,
            screen: Mutex::new(screen::ScreenHistory::new(slot.size)),
            desktop: Mutex::new(DesktopControl {
                grid: slot.size,
                observer: None,
            }),
            ..SessionControl::default()
        });
        // In place before the pump starts: it hears the first byte.
        if let Some(maker) = self.outputs.get() {
            lock(&control.tap.0).outputs = maker.tap(id, &meta);
        }
        let transfer = match (meta.transfers, self.transfers.get()) {
            (true, Some(host)) => Some(transfer_wire(id, host, &input, &control)),
            _ => None,
        };
        let (recover_screen, recover_requests) = mpsc::channel(1);
        lock(&self.sessions).insert(
            id,
            SessionEntry {
                recover_screen,
                control_revision: 0,
                local_generation: Arc::new(()),
                input,
                control: Arc::clone(&control),
                meta,
                terminator: Arc::downgrade(&terminator),
            },
        );

        let pump = Pump {
            recover_requests,
            id,
            events,
            sink: Some(sink),
            desktop_pending: Vec::new(),
            desktop_gapped: false,
            desktop_marks: Vec::new(),
            control,
            terminator,
            batcher: OutputBatcher::new(self.config.flush_bytes),
            flow: FlowControl::new(self.config.watermarks),
            flush_interval: self.config.flush_interval,
            close_grace: self.config.close_grace,
            last_flush: None,
            closing: false,
            transfer,
            awaiting_tap: agent,
        };
        let registry = Arc::clone(&self.sessions);
        let ending = Arc::clone(&pump.control);
        let authorizer = Arc::clone(&self.device_authorizer);
        tokio::spawn(async move {
            pump.run().await;
            // Taken out first: `end` may take a while to write its last lines.
            let taps = {
                let mut taps = lock(&ending.tap.0);
                taps.ended = true;
                [
                    taps.recording.take(),
                    taps.agent.take(),
                    taps.outputs.take(),
                ]
            };
            for tap in taps.into_iter().flatten() {
                tap.end();
            }
            lock(&registry).remove(&id);
            // Reported after the removal. An issuer that records a grant and
            // then finds the session still listed is told here later.
            if let Some(authorizer) = authorizer.get() {
                authorizer.session_ended(id);
            }
            drop(slot);
            ending.released.store(true, Ordering::Release);
            ending.released_wake.notify_waiters();
            debug!(%id, "session ended");
        });
        debug!(%id, "session opened");
        id
    }

    /// Grants a paired connection control after its authorized Take control
    /// request. Callers keep the returned grant on that connection, never in
    /// client-supplied request data. Watching requires no grant.
    pub fn take_control(&self, id: SessionId) -> Result<SessionLease, SessionError> {
        let lease = SessionLease(Arc::new(None));
        self.set_controller(id, Some(lease.clone()))?;
        Ok(lease)
    }

    /// Takes control back for the local desktop. Its existing input and resize
    /// entry points have control by default until the first peer takes it.
    pub fn take_local_control(&self, id: SessionId) -> Result<(), SessionError> {
        self.set_controller(id, None)
    }

    /// Reclaims only the grant the desktop actually showed for this session.
    pub fn take_local_control_at(&self, id: SessionId, revision: u32) -> Result<(), SessionError> {
        self.set_controller_at(id, None, Some(revision))
    }

    /// The desktop's current right to write and its revision. Replacing a
    /// desktop subscription closes its old stream; closing the session ends it.
    pub fn watch_local_control(
        &self,
        id: SessionId,
    ) -> Result<watch::Receiver<(bool, u32, TerminalSize)>, SessionError> {
        let sessions = lock(&self.sessions);
        let entry = sessions.get(&id).ok_or(SessionError::NotFound(id))?;
        let controller = lock(&entry.control.controller);
        let mut desktop = lock(&entry.control.desktop);
        let (sender, receiver) = watch::channel((
            controller.holder.is_none(),
            entry.control_revision,
            desktop.grid,
        ));
        desktop.observer = Some(sender);
        Ok(receiver)
    }

    fn set_controller(
        &self,
        id: SessionId,
        next: Option<SessionLease>,
    ) -> Result<(), SessionError> {
        self.set_controller_at(id, next, None)
    }

    fn set_controller_at(
        &self,
        id: SessionId,
        next: Option<SessionLease>,
        observed: Option<u32>,
    ) -> Result<(), SessionError> {
        let mut sessions = lock(&self.sessions);
        let entry = sessions.get_mut(&id).ok_or(SessionError::NotFound(id))?;
        let mut controller = lock(&entry.control.controller);
        if observed.is_some_and(|revision| revision != entry.control_revision) {
            return Err(SessionError::ControlChanged);
        }
        if controller.holder.is_none() && next.is_none() {
            return Ok(());
        }
        // Keep admitted bytes and resizes ordered across the handoff, including
        // a writer already working on part of a paste.
        if entry.control.pending_writes.load(Ordering::Acquire) != 0 {
            return Err(SessionError::ControlBusy);
        }
        entry.control_revision = entry
            .control_revision
            .checked_add(1)
            .ok_or(SessionError::ControlChanged)?;
        if next.is_none() {
            entry.local_generation = Arc::new(());
        }
        controller.holder = next;
        let desktop = lock(&entry.control.desktop);
        if let Some(sender) = &desktop.observer {
            sender.send_replace((
                controller.holder.is_none(),
                entry.control_revision,
                desktop.grid,
            ));
        }
        Ok(())
    }

    /// Admits input from a peer. An attached watcher supplies no grant.
    pub async fn write_from_peer(
        &self,
        id: SessionId,
        lease: Option<&SessionLease>,
        data: Vec<u8>,
    ) -> Result<(), SessionError> {
        self.send(id, InputSource::Peer(lease), TerminalInput::Data(data))
            .await
    }

    /// Sends keystrokes or pasted bytes. Waits when the stream's input queue
    /// is full, so a stalled remote slows the caller instead of dropping input.
    pub async fn write(&self, id: SessionId, data: Vec<u8>) -> Result<(), SessionError> {
        self.send(id, InputSource::Desktop, TerminalInput::Data(data))
            .await
    }

    /// An automatic action belongs to the current prompt. If the PTY is busy,
    /// report it immediately instead of retaining bytes (especially Ctrl+C).
    pub(crate) fn try_reserve_input(
        &self,
        id: SessionId,
    ) -> Result<Option<DesktopInputPermit>, SessionError> {
        let (sender, generation, chat) = {
            let sessions = lock(&self.sessions);
            let entry = sessions.get(&id).ok_or(SessionError::NotFound(id))?;
            entry.check_controller(InputSource::Desktop)?;
            (
                entry.input.clone(),
                Arc::clone(&entry.local_generation),
                entry.control.chat_input.clone(),
            )
        };
        let Ok(admission) = chat
            .map(|chat| Arc::clone(&chat.admission).try_lock_owned())
            .transpose()
        else {
            return Ok(None);
        };
        match sender.try_reserve_owned() {
            Ok(permit) => Ok(Some(DesktopInputPermit {
                permit,
                generation,
                admission,
            })),
            Err(mpsc::error::TrySendError::Full(_)) => Ok(None),
            Err(mpsc::error::TrySendError::Closed(_)) => Err(SessionError::NotFound(id)),
        }
    }

    pub(crate) fn admit_text(
        &self,
        id: SessionId,
        permit: DesktopInputPermit,
        text: String,
        nonblocking: bool,
        check: (crate::ports::BeginWrite, crate::ports::ReportWrite),
        complete: Option<crate::ports::ReportComplete>,
    ) -> Result<bool, SessionError> {
        let (begin, report) = check;
        self.admit_guarded_text(id, permit, text, nonblocking, (|_| begin, report), complete)
    }

    pub(crate) fn admit_guarded_text(
        &self,
        id: SessionId,
        mut permit: DesktopInputPermit,
        text: String,
        nonblocking: bool,
        check: (
            impl FnOnce(Option<PasteDelivery>) -> crate::ports::BeginWrite,
            crate::ports::ReportWrite,
        ),
        mut complete: Option<crate::ports::ReportComplete>,
    ) -> Result<bool, SessionError> {
        let interrupt = text.contains(char::from(3));
        let sessions = lock(&self.sessions);
        let entry = sessions.get(&id).ok_or(SessionError::NotFound(id))?;
        entry.check_controller(InputSource::Desktop)?;
        if !Arc::ptr_eq(&permit.generation, &entry.local_generation) {
            return Err(SessionError::Watching);
        }
        if Self::gate(&entry.control, false)? {
            if entry.input.is_closed() {
                return Err(SessionError::NotFound(id));
            }
            let control = &entry.control;
            let paste = control.chat_input.as_ref().and_then(|_| {
                ChatInput::paste_completion(&text, &mut complete, &mut permit.admission)
            });
            let (begin, report) = check;
            let Some(delivery) = InputDelivery::reserve_with_completion(
                &control.pending_writes,
                nonblocking,
                Some((begin(paste.clone()), report)),
                complete,
            ) else {
                return Ok(false);
            };
            if !interrupt {
                control.inputs.fetch_add(1, Ordering::Relaxed);
            }
            let message = TerminalInput::Text(text);
            if let Some(chat) = &control.chat_input
                && !chat.record_delivery(&message, paste)
            {
                return Err(SessionError::NotFound(id));
            }
            permit.permit.send(message.with_delivery(Some(delivery)));
        }
        Ok(true)
    }

    /// Nothing may reach a session while a transfer runs: keys would go
    /// into the protocol. A write with Ctrl+C in it cancels the transfer
    /// instead, and is not sent.
    fn gate(control: &SessionControl, interrupt: bool) -> Result<bool, SessionError> {
        if !lock(&control.recent).transferring {
            return Ok(true);
        }
        if interrupt {
            Self::cancel(control);
            return Ok(false);
        }
        Err(SessionError::Transferring)
    }

    /// Sends typed or pasted text, which the stream converts to its
    /// shell's character set. Waits as [`Self::write`] does.
    pub async fn write_text(&self, id: SessionId, text: String) -> Result<(), SessionError> {
        self.send(id, InputSource::Desktop, TerminalInput::Text(text))
            .await
    }

    /// Sends a secret as typed text; the stream wipes it once sent.
    pub async fn write_secret(&self, id: SessionId, secret: Secret) -> Result<(), SessionError> {
        self.send(id, InputSource::Desktop, TerminalInput::Secret(secret))
            .await
    }

    /// Bytes of output the session has shown so far, counted as they come,
    /// before they are batched for the view: a view that has parsed fewer
    /// has not seen all of it.
    pub fn received(&self, id: SessionId) -> Result<u64, SessionError> {
        Ok(self.control(id)?.received.load(Ordering::Relaxed))
    }

    /// The last [`PROMPT_TAIL`] bytes of output, and how many came in all.
    /// O(`PROMPT_TAIL`).
    pub fn tail(&self, id: SessionId) -> Result<(Vec<u8>, u64), SessionError> {
        let control = self.control(id)?;
        let recent = lock(&control.recent);
        Ok((
            recent.last(PROMPT_TAIL),
            control.received.load(Ordering::Relaxed),
        ))
    }

    /// Whether the output after its first `seen` bytes holds a line feed
    /// or a prompt mark (OSC 133;A), or more of it came than is kept: the
    /// line the view had when it parsed `seen` bytes may be gone.
    /// O(`RECENT_OUTPUT`).
    pub fn moved_on(&self, id: SessionId, seen: u64) -> Result<bool, SessionError> {
        let control = self.control(id)?;
        let recent = lock(&control.recent);
        Ok(recent.moved_on(control.received.load(Ordering::Relaxed), seen))
    }

    /// Hold every participating pane's output at one point through the
    /// nonblocking first write. A source prompt can reach the pump before
    /// the renderer tells us its input epoch changed.
    pub(crate) fn start_guarded_input(
        &self,
        target: SessionId,
        guards: &[crate::agents::InputGuard],
        source_echo: &[u8],
        start: impl FnOnce() -> std::task::Poll<bool>,
    ) -> Result<(), Refusal> {
        let mut panes = Vec::with_capacity(guards.len() + 1);
        panes.push((target, None));
        panes.extend(guards.iter().map(|guard| (guard.session, guard.seen)));
        // Lock each ring once, in session order. The oldest seen offset
        // covers all line guards for the same pane.
        panes.sort_unstable_by_key(|&(id, seen)| (id, seen.unwrap_or(u64::MAX)));
        panes.dedup_by_key(|(id, _)| *id);

        let sessions = lock(&self.sessions);
        let mut outputs = Vec::with_capacity(panes.len());
        for (id, seen) in panes {
            let entry = sessions.get(&id).ok_or(Refusal::Retargeted)?;
            let recent = lock(&entry.control.recent);
            if recent.transferring {
                return Err(Refusal::Transferring);
            }
            let received = entry.control.received.load(Ordering::Relaxed);
            let echo = if id == target { &[][..] } else { source_echo };
            if seen.is_some_and(|seen| !recent.still_completing(received, seen, echo)) {
                return Err(Refusal::PromptMoved);
            }
            outputs.push(recent);
        }
        if outputs
            .iter()
            .any(|recent| at_secret_prompt(&recent.last(PROMPT_TAIL)))
        {
            return Err(Refusal::SecretPrompt);
        }
        let raw = guards.iter().find_map(|guard| guard.raw_turn.as_deref());
        let started = if let Some(turn) = raw {
            sessions
                .get(&target)
                .and_then(|entry| entry.control.chat_input.as_ref())
                .and_then(|input| input.with_raw_turn(turn.epoch, start))
                .ok_or(Refusal::Retargeted)?
        } else {
            start()
        };
        match started {
            std::task::Poll::Ready(true) => Ok(()),
            std::task::Poll::Ready(false) => Err(Refusal::Failed),
            std::task::Poll::Pending => Err(Refusal::Busy),
        }
    }

    /// The last [`RECENT_OUTPUT`] bytes of output, kept in memory only.
    /// O(`RECENT_OUTPUT`).
    pub fn recent(&self, id: SessionId) -> Result<Vec<u8>, SessionError> {
        Ok(lock(&self.control(id)?.recent).last(RECENT_OUTPUT))
    }

    /// Marks the output so far as filled at: `false` when it was already,
    /// with nothing shown since, so one prompt is filled once.
    pub fn mark_filled(&self, id: SessionId, at: u64) -> Result<bool, SessionError> {
        let control = self.control(id)?;
        Ok(control.filled_at.swap(at, Ordering::Relaxed) != at)
    }

    pub async fn resize(&self, id: SessionId, size: TerminalSize) -> Result<(), SessionError> {
        self.resize_from(id, InputSource::Desktop, size).await
    }

    /// Applies only the controlling peer's dimensions to the shared terminal.
    pub async fn resize_from_peer(
        &self,
        id: SessionId,
        lease: Option<&SessionLease>,
        size: TerminalSize,
    ) -> Result<(), SessionError> {
        self.resize_from(id, InputSource::Peer(lease), size).await
    }

    async fn resize_from(
        &self,
        id: SessionId,
        source: InputSource<'_>,
        size: TerminalSize,
    ) -> Result<(), SessionError> {
        self.send(id, source, TerminalInput::Resize(size)).await
    }

    /// The session's foreground activity (see [`Terminator::foreground`]).
    /// The local probe runs on a blocking thread.
    ///
    /// # Errors
    /// [`SessionError::NotFound`] for a session that has ended.
    pub async fn foreground(&self, id: SessionId) -> Result<Foreground, SessionError> {
        let terminator = lock(&self.sessions)
            .get(&id)
            .and_then(|entry| entry.terminator.upgrade())
            .ok_or(SessionError::NotFound(id))?;
        Ok(tokio::task::spawn_blocking(move || terminator.foreground())
            .await
            .unwrap_or_default())
    }

    /// Records that the view has processed `bytes` of output.
    pub fn acknowledge(&self, id: SessionId, bytes: usize) -> Result<(), SessionError> {
        let control = self.control(id)?;
        control.acked_bytes.fetch_add(bytes, Ordering::Relaxed);
        control.acked.notify_one();
        Ok(())
    }

    /// Puts `tap` in the session's `kind` slot, or takes it off with
    /// `None`, returning the one it replaces; that one hears nothing more
    /// but is not ended, which is the caller's to do, except an outputs
    /// tap, which is ended here. The other slots are left alone.
    pub fn set_tap(
        &self,
        id: SessionId,
        kind: TapKind,
        tap: Option<Arc<dyn OutputTap>>,
    ) -> Result<Option<Arc<dyn OutputTap>>, SessionError> {
        let control = self.control(id)?;
        let mut taps = lock(&control.tap.0);
        if taps.ended {
            return Err(SessionError::NotFound(id));
        }
        let replaced = std::mem::replace(taps.slot(kind), tap);
        if matches!(kind, TapKind::Agent) {
            // After the tap is in place, under the lock, so what the pump
            // reads next is tapped from its first byte.
            control.agent_tap_set.notify_one();
        }
        drop(taps);
        // An outputs tap hears nothing more: it ends, so what it holds for
        // the session is let go.
        if let (TapKind::Outputs, Some(replaced)) = (kind, &replaced) {
            replaced.end();
        }
        Ok(replaced)
    }

    /// Tells the session's agent tap which agent CLI its pane runs (see
    /// [`OutputTap::set_agent`]). The tap stays in its slot and the stream
    /// is untouched; nothing happens when the session has no agent tap or is
    /// gone. O(1): the tap is cloned under the lock and called outside it.
    pub fn set_agent_of_tap(&self, id: SessionId, agent: &str) {
        let Ok(control) = self.control(id) else {
            return;
        };
        let tap = lock(&control.tap.0).agent.clone();
        if let Some(tap) = tap {
            tap.set_agent(agent);
        }
    }

    /// Ends the session. The stream is terminated even while output is
    /// paused; output already in flight and the exit notification still
    /// reach the sink.
    pub fn close(&self, id: SessionId) -> Result<(), SessionError> {
        let entry = lock(&self.sessions)
            .remove(&id)
            .ok_or(SessionError::NotFound(id))?;
        entry.control.closed.notify_one();
        Ok(())
    }

    /// Ends the session and waits until its pump has ended and its permit is
    /// back, so a replacement that reserves next cannot meet the limit
    /// because the old session is still winding down. Waits at most
    /// [`RELEASE_WAIT`]; a session that does not end by then is left to its
    /// close grace and this returns.
    ///
    /// # Errors
    /// [`SessionError::NotFound`] when no such session is open.
    pub async fn close_and_wait(&self, id: SessionId) -> Result<(), SessionError> {
        let control = lock(&self.sessions)
            .get(&id)
            .map(|entry| Arc::clone(&entry.control))
            .ok_or(SessionError::NotFound(id))?;
        self.close(id)?;
        let released = async {
            loop {
                let woken = control.released_wake.notified();
                if control.released.load(Ordering::Acquire) {
                    return;
                }
                woken.await;
            }
        };
        let _ = tokio::time::timeout(RELEASE_WAIT, released).await;
        Ok(())
    }

    /// Ends every session, for example when the webview reloads and no view
    /// can attach to them again.
    pub fn close_all(&self) -> usize {
        let entries: Vec<SessionEntry> = lock(&self.sessions).drain().map(|(_, e)| e).collect();
        for entry in &entries {
            entry.control.closed.notify_one();
        }
        entries.len()
    }

    pub fn meta(&self, id: SessionId) -> Result<SessionMeta, SessionError> {
        lock(&self.sessions)
            .get(&id)
            .map(|entry| entry.meta.clone())
            .ok_or(SessionError::NotFound(id))
    }

    /// The adapter holds each lease until the managed transport write finishes.
    pub fn chat_pending_writes(&self, id: SessionId) -> Result<Arc<AtomicUsize>, SessionError> {
        Ok(Arc::clone(&self.control(id)?.pending_writes))
    }

    /// This PTY was enrolled for conversation verification at launch.
    pub fn tracks_chat_input(&self, id: SessionId) -> Result<bool, SessionError> {
        Ok(self.control(id)?.chat_input.is_some())
    }

    pub fn open_count(&self) -> usize {
        lock(&self.sessions).len()
    }

    fn control(&self, id: SessionId) -> Result<Arc<SessionControl>, SessionError> {
        lock(&self.sessions)
            .get(&id)
            .map(|entry| Arc::clone(&entry.control))
            .ok_or(SessionError::NotFound(id))
    }

    pub async fn write_reply(&self, id: SessionId, data: String) -> Result<(), SessionError> {
        self.send_recording(
            id,
            InputSource::Desktop,
            TerminalInput::Text(data),
            ChatInput::record_reply,
        )
        .await
    }

    async fn send(
        &self,
        id: SessionId,
        source: InputSource<'_>,
        message: TerminalInput,
    ) -> Result<(), SessionError> {
        self.send_recording(id, source, message, ChatInput::record)
            .await
    }

    /// `record` tracks desktop input for Chat when it is queued. Device input
    /// is tracked as typed input once the writer takes it.
    async fn send_recording(
        &self,
        id: SessionId,
        source: InputSource<'_>,
        message: TerminalInput,
        record: impl FnOnce(&ChatInput, &TerminalInput) -> bool,
    ) -> Result<(), SessionError> {
        // Keys typed together come in one write: a Ctrl+C among them counts.
        let interrupt = match &message {
            TerminalInput::Data(bytes) => bytes.contains(&0x03),
            TerminalInput::Text(text) => text.contains('\u{3}'),
            TerminalInput::Secret(_)
            | TerminalInput::SecretBytes(_)
            | TerminalInput::ControlLine(_)
            | TerminalInput::Resize(_) => false,
            TerminalInput::Pending(..) => unreachable!("tracking is attached below"),
        };
        let peer = matches!(source, InputSource::Peer(_));
        let prepare = || -> Result<_, SessionError> {
            let sessions = lock(&self.sessions);
            let entry = sessions.get(&id).ok_or(SessionError::NotFound(id))?;
            entry.check_controller(source)?;
            if !matches!(message, TerminalInput::Resize(_)) {
                if !Self::gate(&entry.control, interrupt)? {
                    return Ok(None);
                }
                if !interrupt && matches!(source, InputSource::Desktop) {
                    entry.control.inputs.fetch_add(1, Ordering::Relaxed);
                }
            }
            let size = match &message {
                TerminalInput::Resize(size) => Some(*size),
                _ => None,
            };
            let check = if size.is_some() || peer {
                let grant = match source {
                    InputSource::Peer(lease) => lease.cloned(),
                    InputSource::Desktop => None,
                };
                // The writer discards queued peer input after a takeover. It
                // counts as typed input only once the writer takes it.
                let accepted = entry
                    .control
                    .chat_input
                    .as_ref()
                    .filter(|_| peer)
                    .map(|chat| {
                        let chat = Arc::clone(chat);
                        let input = message.clone();
                        let commit: AcceptedRecord = Box::new(move || chat.record(&input));
                        commit
                    });
                Some(controller_write(
                    id,
                    grant,
                    &entry.control,
                    self.device_authorizer.get().cloned(),
                    peer,
                    peer && size.is_none() && !interrupt,
                    accepted,
                ))
            } else {
                None
            };
            Ok(Some((
                entry.input.clone(),
                Arc::clone(&entry.control),
                InputDelivery::queued(&entry.control.pending_writes, check),
            )))
        };
        // An interrupt can cancel a transfer during admission, before a writer
        // sees it. Order that effect with revocation just like the first byte.
        let prepared = if interrupt && matches!(source, InputSource::Peer(Some(_))) {
            source
                .with_access(id, self.device_authorizer.get(), prepare)
                .ok_or(SessionError::Watching)?
        } else {
            prepare()
        }?;
        let Some((input, control, delivery)) = prepared else {
            return Ok(());
        };
        // Fence handoff even while waiting for admission or channel capacity.
        // Peer input was already bound to its writer acceptance above.
        if let Some(chat) = &control.chat_input
            && !peer
        {
            let _admission = chat.admission.lock().await;
            let slot = input
                .reserve()
                .await
                .map_err(|_| SessionError::NotFound(id))?;
            // The session may have closed while we waited. Release the table
            // before recording, then send without yielding admission.
            let live = lock(&self.sessions).contains_key(&id);
            if !live || input.is_closed() || !record(chat, &message) {
                return Err(SessionError::NotFound(id));
            }
            slot.send(message.with_delivery(Some(delivery)));
            return Ok(());
        }
        input
            .send(message.with_delivery(Some(delivery)))
            .await
            .map_err(|_| SessionError::NotFound(id))
    }
}

/// Records device input in the Chat tracker once the writer takes it.
type AcceptedRecord = Box<dyn FnOnce() -> bool + Send>;

/// The writer's grant check for a device write or a resize. Device input
/// reaches the Chat tracker here, once, under the grant check and just before
/// the writer takes it. A PTY writer takes an authorized write at once.
fn controller_write(
    id: SessionId,
    grant: Option<SessionLease>,
    control: &Arc<SessionControl>,
    authority: Option<Arc<dyn DeviceAuthorizer>>,
    peer: bool,
    counted: bool,
    accepted: Option<AcceptedRecord>,
) -> crate::ports::ControllerWrite {
    let live = Arc::clone(control);
    let control = Arc::clone(control);
    let accepted = Mutex::new(accepted);
    crate::ports::ControllerWrite {
        authorize: Box::new(move |effect| {
            let source = grant
                .as_ref()
                .map_or(InputSource::Desktop, |lease| InputSource::Peer(Some(lease)));
            source
                .with_access(id, authority.as_ref(), || {
                    let controller = lock(&live.controller);
                    if !controller.allows(source) {
                        return false;
                    }
                    let commit = lock(&accepted).take();
                    if commit.is_some_and(|commit| !commit()) {
                        return false;
                    }
                    effect();
                    true
                })
                .unwrap_or(false)
        }),
        admitted: Box::new(move || {
            if counted {
                control.inputs.fetch_add(1, Ordering::Relaxed);
            }
        }),
        counted_at_enqueue: !peer,
    }
}

impl SessionControl {
    fn notify_resize(&self, size: TerminalSize) {
        let taps = lock(&self.tap.0).all();
        for tap in taps.into_iter().flatten() {
            tap.resize(size);
        }
    }
}

/// What a waiting offer asks, as `SessionControl::transfer_waiting` keeps
/// it.
fn wants_code(waiting: Option<(u64, Wants)>) -> u8 {
    match waiting {
        None => 0,
        Some((_, Wants::Receive)) => 1,
        Some((_, Wants::Send)) => 2,
    }
}

/// A poisoned lock only means another thread panicked while holding it. The
/// map holds no invariant that a panic can break halfway, so keep using it.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The file transfer of session `id`: the protocol's bytes reach the
/// terminal in order, without the pump waiting; `pending` counts what is
/// queued, which the transfer bounds, and items of an epoch before the
/// current one are dropped (see `transfer::Wire`).
fn transfer_wire(
    id: SessionId,
    host: &Arc<dyn TransferHost>,
    input: &mpsc::Sender<TerminalInput>,
    control: &SessionControl,
) -> transfer::Transfer {
    let (to_host, mut queued) = mpsc::unbounded_channel::<(u64, Vec<u8>)>();
    let pending = Arc::new(AtomicUsize::new(0));
    let epoch = Arc::new(AtomicU64::new(0));
    let input = input.clone();
    let (sent, current) = (Arc::clone(&pending), Arc::clone(&epoch));
    let drained = Arc::clone(&control.transfer_drained);
    tokio::spawn(async move {
        while let Some((of, bytes)) = queued.recv().await {
            let len = bytes.len();
            if of >= current.load(Ordering::Relaxed)
                && input.send(TerminalInput::Data(bytes)).await.is_err()
            {
                return;
            }
            if sent.fetch_sub(len, Ordering::Relaxed).saturating_sub(len) < transfer::LOW {
                drained.notify_one();
            }
        }
    });
    transfer::Transfer::new(
        id,
        Arc::clone(host),
        transfer::Wire {
            to_host,
            pending,
            epoch,
        },
        Arc::clone(&control.inputs),
    )
}

/// Moves one session's output from the stream to the sink.
struct Pump<S> {
    recover_requests: mpsc::Receiver<oneshot::Sender<Result<(), SessionError>>>,
    id: SessionId,
    events: mpsc::Receiver<TerminalEvent>,
    sink: Option<S>,
    desktop_pending: Vec<u8>,
    desktop_gapped: bool,
    desktop_marks: Vec<(usize, Option<TerminalSize>)>,
    control: Arc<SessionControl>,
    terminator: Arc<dyn Terminator>,
    batcher: OutputBatcher,
    flow: FlowControl,
    flush_interval: Duration,
    close_grace: Duration,
    last_flush: Option<Instant>,
    /// Set once the session is closed. A closing session drains its stream
    /// regardless of flow control, so the stream's reader can never block
    /// forever on a queue nobody reads.
    closing: bool,
    /// File transfers, where the session can carry one.
    transfer: Option<transfer::Transfer>,
    /// An agent's session holds its output until its screen model's tap is
    /// in, or [`AGENT_TAP_WAIT`] passed, or the session closed.
    awaiting_tap: bool,
}

enum Step {
    Continue,
    Stop,
}

impl<S: OutputSink> Pump<S> {
    /// The view acked what it parsed: output resumes below the low mark,
    /// the desktop's backlog first.
    fn acked(&mut self) -> Step {
        let acked = self.control.acked_bytes.swap(0, Ordering::Relaxed);
        if self.flow.record_ack(acked) != FlowSignal::Resume {
            return Step::Continue;
        }
        debug!(id = %self.id, "output resumed");
        let step = self.flush_desktop_backlog();
        if matches!(step, Step::Continue) && !self.flow.is_paused() {
            self.flush()
        } else {
            step
        }
    }

    async fn run(mut self) {
        // One timer, re-armed with `reset`, instead of a new future per loop.
        let timer = tokio::time::sleep(Duration::ZERO);
        tokio::pin!(timer);
        let mut timer_armed = false;
        let grace = tokio::time::sleep(Duration::ZERO);
        tokio::pin!(grace);
        // While files come: nothing from the host for a while.
        let idle = tokio::time::sleep(Duration::ZERO);
        tokio::pin!(idle);
        // An agent's session waits for its screen model's tap.
        let tap_wait = tokio::time::sleep(AGENT_TAP_WAIT);
        tokio::pin!(tap_wait);

        loop {
            let step = tokio::select! {
                biased;
                () = self.control.closed.notified(), if !self.closing => {
                    self.closing = true;
                    self.awaiting_tap = false;
                    self.terminator.terminate();
                    grace.as_mut().reset(Instant::now() + self.close_grace);
                    Step::Continue
                }
                () = self.control.agent_tap_set.notified(), if self.awaiting_tap => {
                    self.awaiting_tap = false;
                    Step::Continue
                }
                () = &mut tap_wait, if self.awaiting_tap => {
                    warn!(id = %self.id, "no screen model tap came; showing the output");
                    self.awaiting_tap = false;
                    Step::Continue
                }
                () = &mut grace, if self.closing => {
                    warn!(id = %self.id, "stream ignored termination; killing it and releasing the session");
                    self.terminator.kill();
                    self.finish(None);
                    Step::Stop
                }
                () = self.control.transfer_answered.notified(), if self.offered() => {
                    let answer = lock(&self.control.transfer_answer).take();
                    let shown = match (self.transfer.as_mut(), answer) {
                        (Some(transfer), Some((offer, answer))) => transfer.answer(offer, answer),
                        _ => Vec::new(),
                    };
                    self.rearm(idle.as_mut());
                    self.after_transfer(shown)
                }
                () = self.control.transfer_cancel.notified(), if self.transfer_busy() => {
                    let asked = self.control.transfer_cancel_offer.load(Ordering::Relaxed);
                    let shown = match self.transfer.as_mut() {
                        Some(transfer) if transfer.offer() == asked => transfer.cancel(),
                        _ => Vec::new(),
                    };
                    self.rearm(idle.as_mut());
                    self.after_transfer(shown)
                }
                () = self.control.transfer_drained.notified(), if self.transfer_sending() => {
                    let shown = self.transfer.as_mut().map(transfer::Transfer::drained).unwrap_or_default();
                    self.rearm(idle.as_mut());
                    self.after_transfer(shown)
                }
                () = &mut idle, if self.transfer_deadline().is_some() => {
                    let shown = self.transfer.as_mut().map(transfer::Transfer::timeout).unwrap_or_default();
                    self.rearm(idle.as_mut());
                    self.after_transfer(shown)
                }
                Some(reply) = self.recover_requests.recv() => {
                    let _ = reply.send(self.recover_desktop());
                    Step::Continue
                }
                () = self.control.acked.notified() => self.acked(),
                () = &mut timer, if timer_armed => {
                    timer_armed = false;
                    self.flush()
                }
                // While paused, events stay in the bounded channel. The adapter's
                // reader then blocks, and the remote process blocks on its
                // terminal write.
                event = self.events.recv(), if self.accepting() && !self.awaiting_tap => {
                    let step = self.absorb_burst(event);
                    self.rearm(idle.as_mut());
                    if matches!(step, Step::Continue) && !self.batcher.is_empty() {
                        match self.flush_deadline() {
                            None => self.flush(),
                            Some(deadline) => {
                                timer.as_mut().reset(deadline);
                                timer_armed = true;
                                Step::Continue
                            }
                        }
                    } else {
                        step
                    }
                }
            };
            if matches!(step, Step::Stop) {
                return;
            }
        }
    }

    fn accepting(&self) -> bool {
        self.closing
            || self.desktop_gapped
            || self.sink.is_none()
            || !self.flow.is_paused()
            || self.can_buffer_desktop()
    }

    fn can_buffer_desktop(&self) -> bool {
        self.has_devices() && lock(&self.control.screen).can_buffer_desktop()
    }

    fn has_devices(&self) -> bool {
        lock(&self.control.screen).has_listeners()
            || self
                .control
                .device_output
                .get()
                .is_some_and(|sender| sender.receiver_count() != 0)
    }

    fn offered(&self) -> bool {
        self.transfer
            .as_ref()
            .is_some_and(transfer::Transfer::offered)
    }

    fn transfer_deadline(&self) -> Option<Duration> {
        self.transfer
            .as_ref()
            .and_then(transfer::Transfer::deadline)
    }

    /// Restarts the transfer's timer from now, while it has one; a send's
    /// is fixed by when the host last moved it on.
    fn rearm(&self, idle: std::pin::Pin<&mut tokio::time::Sleep>) {
        if let Some(at) = self.transfer.as_ref().and_then(transfer::Transfer::due) {
            idle.reset(Instant::from_std(at));
        } else if let Some(after) = self.transfer_deadline() {
            idle.reset(Instant::now() + after);
        }
    }

    fn transfer_sending(&self) -> bool {
        self.transfer
            .as_ref()
            .is_some_and(transfer::Transfer::sending)
    }

    fn transfer_busy(&self) -> bool {
        self.transfer.as_ref().is_some_and(transfer::Transfer::busy)
    }

    /// Shows what a transfer gave back, and says whether keys may go in.
    fn after_transfer(&mut self, shown: Vec<u8>) -> Step {
        if let Some(transfer) = &mut self.transfer {
            self.control
                .transfer_offer
                .store(transfer.offer(), Ordering::Relaxed);
            self.control
                .transfer_waiting
                .store(wants_code(transfer.waiting()), Ordering::Release);
            lock(&self.control.recent).transferring = transfer.busy();
            transfer.announce();
        }
        if shown.is_empty() {
            return Step::Continue;
        }
        let step = self.show(shown);
        if matches!(step, Step::Continue) {
            self.flush()
        } else {
            step
        }
    }

    /// Handles `first` and every event already queued behind it, so a burst
    /// of small reads becomes one batch instead of one IPC message per read.
    fn absorb_burst(&mut self, first: Option<TerminalEvent>) -> Step {
        let mut next = first;
        loop {
            let step = match next {
                Some(TerminalEvent::Output(chunk)) => self.absorb_output(chunk),
                Some(TerminalEvent::Exited { code }) => {
                    self.finish(code);
                    Step::Stop
                }
                Some(TerminalEvent::Lost) => {
                    self.flush_output();
                    if let Some(sink) = &self.sink {
                        sink.send_lost();
                    }
                    Step::Stop
                }
                // In order with the output: the screen before it goes first.
                Some(TerminalEvent::Drawn) => self.screen_boundary(None),
                Some(TerminalEvent::Resized(size)) => self.screen_boundary(Some(size)),
                // No exit report (a close, or the stream is gone): the pane shows the session
                // as closed, as it did for an exit without a status.
                Some(TerminalEvent::Closed) | None => {
                    self.finish(None);
                    Step::Stop
                }
            };
            if matches!(step, Step::Stop) || !self.accepting() {
                return step;
            }
            next = match self.events.try_recv() {
                Ok(event) => Some(event),
                Err(TryRecvError::Empty) => return Step::Continue,
                Err(TryRecvError::Disconnected) => None,
            };
        }
    }

    fn absorb_output(&mut self, chunk: Vec<u8>) -> Step {
        // A closed session keeps draining so the reader never blocks forever,
        // but once the view is behind, the rest is discarded: a process that
        // ignores hang-up must not flood the webview during the grace period.
        if self.closing && self.flow.is_paused() {
            return Step::Continue;
        }
        // A transfer's bytes go to the files, not to the view, the
        // recording, or the recent ring.
        let chunk = match self.transfer.as_mut() {
            Some(transfer) if !self.closing => {
                let shown = transfer.absorb(chunk);
                self.control
                    .transfer_offer
                    .store(transfer.offer(), Ordering::Relaxed);
                self.control
                    .transfer_waiting
                    .store(wants_code(transfer.waiting()), Ordering::Release);
                lock(&self.control.recent).transferring = transfer.busy();
                transfer.announce();
                shown
            }
            // Closing mid-transfer: the rest of the files goes nowhere.
            Some(transfer) if !transfer.idle() => return Step::Continue,
            _ => chunk,
        };
        self.show(chunk)
    }

    /// Output the view is to show: counted, kept in the recent ring, and
    /// batched.
    fn show(&mut self, chunk: Vec<u8>) -> Step {
        if chunk.is_empty() {
            return Step::Continue;
        }
        {
            // Counted under the ring's lock, so a reader of both sees the
            // same output.
            let mut recent = lock(&self.control.recent);
            self.control
                .received
                .fetch_add(chunk.len() as u64, Ordering::Relaxed);
            recent.push(&chunk);
            // Subscribe and snapshot under this same lock to avoid either losing
            // or replaying output arriving during attachment.
            if let Some(devices) = self.control.device_output.get()
                && devices.receiver_count() != 0
            {
                for frame in chunk.chunks(RECENT_OUTPUT) {
                    let _ = devices.send(Arc::from(frame));
                }
            }
        }
        {
            let mut screen = lock(&self.control.screen);
            for bytes in chunk.chunks(RECENT_OUTPUT) {
                screen.output(bytes);
            }
        }
        if (!self.desktop_pending.is_empty() || !self.desktop_marks.is_empty())
            && !lock(&self.control.screen).available()
            && matches!(self.flush_desktop_backlog(), Step::Stop)
        {
            return Step::Stop;
        }
        if let Some(chat) = &self.control.chat_input {
            chat.output(&chunk);
        }
        for batch in self.batcher.push(chunk) {
            if matches!(self.deliver(batch), Step::Stop) {
                return Step::Stop;
            }
        }
        Step::Continue
    }

    /// `None` means flush now: the last flush was long enough ago that this
    /// output is likely interactive, such as a keystroke echo.
    fn flush_deadline(&self) -> Option<Instant> {
        let last = self.last_flush?;
        let deadline = last + self.flush_interval;
        (deadline > Instant::now()).then_some(deadline)
    }

    fn flush(&mut self) -> Step {
        match self.batcher.take() {
            Some(batch) => self.deliver(batch),
            None => Step::Continue,
        }
    }

    /// What the view is about to get, for a recording, an agent pane's
    /// screen model and the keeping of commands' output. O(1) under the
    /// lock; the taps run outside it.
    fn tap(&self, batch: &[u8]) {
        let taps = lock(&self.control.tap.0).all();
        for tap in taps.into_iter().flatten() {
            tap.output(batch);
        }
    }

    fn deliver(&mut self, batch: Vec<u8>) -> Step {
        self.tap(&batch);
        if self.desktop_gapped {
            return Step::Continue;
        }
        let len = batch.len();
        self.last_flush = Some(Instant::now());
        if self.flow.is_paused() && self.can_buffer_desktop() && self.sink.is_some() {
            // A delayed ACK must not disconnect a healthy desktop. Bound the extra
            // copy independently of the device stream.
            if len <= RECENT_OUTPUT.saturating_sub(self.desktop_pending.len()) {
                self.desktop_pending.extend_from_slice(&batch);
            } else {
                self.desktop_gap();
            }
            return Step::Continue;
        }
        self.send_desktop(batch)
    }

    fn screen_boundary(&mut self, grid: Option<TerminalSize>) -> Step {
        if matches!(self.flush(), Step::Stop) {
            return Step::Stop;
        }
        if let Some(size) = grid {
            // Flush before moving to packed storage, whose ability to recover
            // now depends on the contents of both screens.
            if !lock(&self.control.screen).fits_both_buffers(size) {
                if self.desktop_gapped {
                    let _ = self.recover_desktop();
                }
                if matches!(self.flush_desktop_backlog(), Step::Stop) {
                    return Step::Stop;
                }
            }
            lock(&self.control.screen).resize(size);
            {
                let mut desktop = lock(&self.control.desktop);
                desktop.grid = size;
                if let Some(sender) = &desktop.observer {
                    sender.send_modify(|state| state.2 = size);
                }
            }
            self.control.notify_resize(size);
        }
        if self.desktop_gapped || self.sink.is_none() {
            return Step::Continue;
        }
        if self.desktop_pending.is_empty()
            && self.desktop_marks.is_empty()
            && !(self.flow.is_paused() && self.can_buffer_desktop())
        {
            self.send_boundary(grid);
        } else if grid.is_some() || !self.desktop_marks.iter().any(|(_, mark)| mark.is_none()) {
            // A shrink can clamp the cursor even when the next frame grows the
            // screen before another byte arrives. Keep both at this byte offset.
            if self.desktop_marks.len() == MAX_DESKTOP_MARKS {
                self.desktop_gap();
            } else {
                self.desktop_marks.push((self.desktop_pending.len(), grid));
            }
        }
        Step::Continue
    }

    fn desktop_gap(&mut self) {
        self.desktop_gapped = true;
        if let Some(sink) = &self.sink {
            sink.send_gap();
        }
        self.desktop_pending.clear();
        self.desktop_marks.clear();
    }

    fn recover_desktop(&mut self) -> Result<(), SessionError> {
        let Ok(snapshot) = lock(&self.control.screen).snapshot() else {
            // A local view can explicitly resume with future output after a
            // refused checkpoint. A healthy desktop keeps its pending bytes.
            self.desktop_gapped = false;
            return Err(SessionError::ScreenCheckpointUnavailable);
        };
        // show() already included even an unflushed batch in this checkpoint.
        // Taps still see the batch once, while the gapped sink skips it.
        self.desktop_gapped = true;
        self.flush();
        self.desktop_pending.clear();
        self.desktop_marks.clear();
        if let Some(sink) = &self.sink {
            self.desktop_gapped = !sink.send_screen(snapshot);
        }
        if self.desktop_gapped {
            Err(SessionError::NotFound(self.id))
        } else {
            Ok(())
        }
    }

    fn send_boundary(&self, grid: Option<TerminalSize>) {
        if let Some(sink) = &self.sink {
            if let Some(size) = grid {
                sink.send_grid(size);
            } else {
                sink.send_drawn();
            }
        }
    }

    fn flush_desktop_backlog(&mut self) -> Step {
        if self.desktop_pending.is_empty() && self.desktop_marks.is_empty() {
            return Step::Continue;
        }
        let bytes = std::mem::take(&mut self.desktop_pending);
        if self.desktop_marks.is_empty() {
            return self.send_desktop(bytes);
        }
        let mut start = 0;
        for (at, grid) in std::mem::take(&mut self.desktop_marks) {
            if at != start && matches!(self.send_desktop(bytes[start..at].to_vec()), Step::Stop) {
                return Step::Stop;
            }
            self.send_boundary(grid);
            start = at;
        }
        if start == bytes.len() {
            Step::Continue
        } else {
            self.send_desktop(bytes[start..].to_vec())
        }
    }

    fn send_desktop(&mut self, batch: Vec<u8>) -> Step {
        let len = batch.len();
        let Some(sink) = &self.sink else {
            return Step::Continue;
        };
        if sink.send_output(batch).is_err() {
            if self.has_devices() {
                self.sink = None;
                return Step::Continue;
            }
            warn!(id = %self.id, "view closed; terminating session");
            self.terminator.terminate();
            return Step::Stop;
        }
        if self.flow.record_sent(len) == FlowSignal::Pause {
            debug!(id = %self.id, in_flight = self.flow.in_flight(), "output paused");
        }
        Step::Continue
    }

    fn finish(&mut self, code: Option<u32>) {
        self.flush_output();
        if let Some(sink) = &self.sink {
            sink.send_exit(code);
        }
    }

    fn flush_output(&mut self) {
        if self.desktop_gapped {
            self.flush();
            return;
        }
        self.flush_desktop_backlog();
        if let Some(batch) = self.batcher.take() {
            self.tap(&batch);
            if let Some(sink) = &self.sink {
                let _ = sink.send_output(batch);
            }
        }
    }
}

mod screen;
pub use screen::{ScreenFrame, ScreenSnapshot};

impl SessionManager {
    /// Requests a checkpoint on the already-open local output channel.
    pub async fn recover_local_screen(&self, id: SessionId) -> Result<(), SessionError> {
        let requests = lock(&self.sessions)
            .get(&id)
            .ok_or(SessionError::NotFound(id))?
            .recover_screen
            .clone();
        let (reply, result) = oneshot::channel();
        requests
            .send(reply)
            .await
            .map_err(|_| SessionError::NotFound(id))?;
        result.await.map_err(|_| SessionError::NotFound(id))?
    }

    pub(crate) fn subscribe_screen(
        &self,
        id: SessionId,
    ) -> Result<(ScreenSnapshot, broadcast::Receiver<ScreenFrame>), SessionError> {
        let control = self.control(id)?;
        let subscription = lock(&control.screen).subscribe()?;
        control.acked.notify_one();
        Ok(subscription)
    }
}

mod device;
pub use device::{DeviceAccess, DeviceAuthorizer, DeviceSession, DeviceSessionError};
mod transfer;

#[cfg(test)]
mod tests;
