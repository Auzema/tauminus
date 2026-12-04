// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Persistent tmux sessions by verified key (ADR 0044, which replaces the
//! join-on-connect part of ADR 0024).
//!
//! A session is attached, created, renamed and ended by its
//! [`SessionKey`](tauminus_domain::SessionKey). Every action first asks the
//! host's server who it is and judges the answer against the key and the
//! witness, and the command that acts carries the same identity into the
//! server's own queue. Nothing here runs `new-session -A`: only an explicit
//! create makes a session.
//!
//! A session whose windows each hold one pane attaches through control mode
//! (path A): one channel with no PTY carries the control client. Each shown
//! pane is a session of its own in the [`SessionManager`], so output
//! batching, flow control, recording, triggers, and the prod guard work on
//! it unchanged. Any other session attaches with tmux's own client in a PTY
//! (path B) and keeps tmux's layout.
//!
//! One task reads the channel and hands each pane's output to that pane's
//! queue without waiting: a pane the view falls behind on never holds up
//! the others or the replies. A queue past [`HIGH`] pauses the pane in tmux
//! (`refresh-client -A %N:pause`: tmux drops its output for this client,
//! and its program goes on); once its view has taken the queue below
//! [`LOW`], it continues and its screen is read again. A pane no tab shows
//! is paused too, so it costs the link nothing. `%N:off`, which stops
//! tmux reading the pane, is never sent: it crashed tmux 3.4 under a flood.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError, Weak};
use std::time::Duration;

use tauminus_domain::{
    Acted, AttachPath, ControlEvent, ControlParser, Encoding, HostRef, MAX_NAME_CHARS, MAX_WINDOWS,
    PaneCursor, PaneId, SavedHost, SessionId, SessionKey, SessionKind, SessionMeta, SessionName,
    TerminalSize, TmuxCommand, TmuxVersion, WindowId, WindowInfo, choose_path, layout_panes,
    shown_text,
};
use thiserror::Error;
use tokio::sync::{Notify, mpsc, oneshot};
use zeroize::{Zeroize as _, Zeroizing};

use crate::connections::{DialPermit, Login};
use crate::host_access::{
    Attach, Guarded, SshHosts, attach_acknowledgement, attach_refusal, verified_tmux_attach,
};
use crate::host_links::TmuxSessionIdentity;
use crate::ports::{
    ConnectError, OutputSink, Prompter, SinkClosed, TerminalEvent, TerminalInput, TerminalStream,
    Terminator,
};
use crate::session::{SessionError, SessionManager};

/// A pane's queue stops taking output past this, and its screen is read
/// again below [`LOW`].
pub(crate) const HIGH: usize = 1 << 20;
pub(crate) const LOW: usize = 256 << 10;
/// How long a reply to the app's own commands may take.
const ANSWER: Duration = Duration::from_secs(15);
/// Replies awaited past this means tmux stopped answering: the client ends.
const MAX_PENDING: usize = 1 << 16;
/// How long the client stays with no pane shown while windows remain in
/// tmux. A tab that closes detaches at once; this bounds the rest.
const UNSEEN_GRACE: Duration = if cfg!(test) {
    Duration::from_millis(400)
} else {
    Duration::from_secs(10)
};

/// How long an attach of a pane waits for the session that still shows it to
/// close. A tab that switches window away and back swaps its panes one at a
/// time, the old one closing once the new one is up, so the pane is free a
/// moment after.
const PANE_RELEASE_WAIT: Duration = if cfg!(test) {
    Duration::from_millis(600)
} else {
    Duration::from_secs(5)
};

/// History lines drawn into a pane when it is first shown.
const HISTORY: u32 = 2000;

/// One control client, as the view names it.
pub type ControlId = u64;

/// Why a session on the host differs from the one the key names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// Another server answers: restarted, or its pid or start time differ.
    InstanceChanged,
    /// The same server holds another session under this id.
    WitnessChanged,
    /// The same server, and the session ended.
    Gone,
    /// No server runs on the default socket.
    NotRunning,
    /// The guard of a rename or an end failed in the server: nothing ran.
    Mismatch,
}

#[derive(Debug, Error)]
pub enum TmuxError {
    #[error(transparent)]
    Connect(#[from] ConnectError),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error("this session is not on this host")]
    WrongHost,
    #[error("this session is already open")]
    AlreadyOpen,
    #[error("the session on the host is not the one this tab holds")]
    Changed(Change),
    /// The check could not run or its answer cannot be trusted. The tab keeps
    /// its state and offers Retry.
    #[error("{0}")]
    CheckFailed(String),
    #[error("tmux is not installed, or not on the login shell's PATH")]
    NotInstalled,
    #[error("tmux {0} is too old to start sessions: 3.2 or later is needed")]
    TooOld(String),
    #[error("a tmux session named {0} exists")]
    NameTaken(String),
    #[error("the request was sent and its result is not known")]
    Unconfirmed,
    #[error("tmux {0} is too old to show its windows as tabs: 3.2 or later is needed")]
    Version(String),
    #[error("a window of this tmux session is split into panes, which tabs do not show")]
    Split,
    #[error("tmux said no: {0}")]
    Refused(String),
    #[error("the tmux session ended")]
    Ended,
    #[error("tmux did not start on the host: is it installed, and on the login shell's PATH?")]
    NotStarted,
    #[error("no such tmux pane")]
    NoSuchPane,
    #[error("{0}")]
    AttachUnavailable(String),
    /// A create made the session, and a later step failed: the probe, the
    /// attach or the link. The session keeps running, so the failure carries
    /// its identity and a retry attaches it.
    #[error("{cause}")]
    Created {
        key: SessionKey,
        witness: u64,
        cause: Box<TmuxError>,
    },
}

/// A window shown as a tab, and the pane it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabWindow {
    pub window: WindowId,
    pub pane: PaneId,
    pub name: String,
}

/// What changes in the tmux session while it is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TopologyEvent {
    /// A window to show, or one whose shown pane changed.
    Window(TabWindow),
    Renamed {
        window: WindowId,
        name: String,
    },
    Closed {
        window: WindowId,
    },
    /// The client ended: detached, the session gone, or the link lost.
    Ended {
        reason: Option<String>,
        lost: bool,
    },
}

/// Where a control client's topology changes go, usually an IPC channel.
pub trait TopologySink: Send + Sync + 'static {
    fn send(&self, event: TopologyEvent) -> Result<(), SinkClosed>;
}

/// A control client just started: its id and the windows it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Opened {
    pub control: ControlId,
    pub windows: Vec<TabWindow>,
}

/// Opens tmux sessions as tabs.
pub struct TmuxSessions {
    sessions: Arc<SessionManager>,
    controls: StdMutex<HashMap<ControlId, Arc<Control>>>,
    next: AtomicU64,
    /// The keys open now, each held by one client: [`attach::Slot`].
    open: StdMutex<HashMap<SessionKey, attach::Slot>>,
    claims: AtomicU64,
}

impl std::fmt::Debug for TmuxSessions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TmuxSessions").finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A reply to a command the app sent.
#[derive(Debug)]
struct Reply {
    ok: bool,
    lines: Vec<String>,
}

/// What a reply in the queue is for.
enum Pending {
    Ignore,
    Reply(oneshot::Sender<Reply>),
    /// The windows, again: after one was added, or after `replace`'s shown
    /// pane went from its layout.
    Windows {
        replace: Option<WindowId>,
    },
    Cursor(PaneId),
    Screen(PaneId),
}

enum Outgoing {
    Command(TmuxCommand, Option<oneshot::Sender<Reply>>),
    /// Read a pane's cursor and screen, with this much history, then go on
    /// with its output.
    Capture(PaneId, u32),
}

struct Control {
    outgoing: mpsc::Sender<Outgoing>,
    panes: StdMutex<HashMap<PaneId, Arc<Pane>>>,
    /// The pane each window shows.
    windows: StdMutex<HashMap<WindowId, PaneId>>,
    host: Option<SavedHost>,
    terminator: Box<dyn Terminator>,
    /// A pane was shown: once none is, the client detaches.
    shown: AtomicBool,
    /// The windows were listed at start: listings before that are its own.
    started: AtomicBool,
    /// A detach is waiting out its grace.
    grace: AtomicBool,
    /// The person detached it. The client ends when tmux says so, a round
    /// trip later, and until then its key is free for the next attach.
    closing: AtomicBool,
    /// Windows beyond [`MAX_WINDOWS`]: counted, not kept.
    omitted: AtomicUsize,
}

struct StartingControl<'a>(Option<&'a dyn Terminator>);

impl Drop for StartingControl<'_> {
    fn drop(&mut self) {
        if let Some(terminator) = self.0 {
            terminator.terminate();
        }
    }
}

#[derive(Default)]
struct Pane {
    state: StdMutex<PaneState>,
    ready: Notify,
    /// A session stopped showing the pane.
    released: Notify,
}

#[derive(Default)]
struct PaneState {
    queue: VecDeque<Vec<u8>>,
    bytes: usize,
    /// Behind: its output is not kept until the view catches up, and then
    /// its screen is read again.
    behind: bool,
    phase: Phase,
    /// How it ended, for its session.
    ended: Option<TerminalEvent>,
    /// Its cursor, read just before its screen.
    cursor: Option<PaneCursor>,
    /// Which showing this is: it changes each time a session starts or stops
    /// showing the pane, and a task that forwards for one showing ends when
    /// it no longer holds.
    epoch: u64,
}

#[derive(Default, PartialEq, Eq)]
enum Phase {
    /// No session shows it: its output is not kept.
    #[default]
    Hidden,
    /// Its screen is being read: output before the reply is in it.
    Capturing,
    Live,
}

impl Pane {
    fn end(&self, event: TerminalEvent) {
        let mut state = lock(&self.state);
        if state.ended.is_none() {
            state.ended = Some(event);
        }
        drop(state);
        self.ready.notify_one();
    }
}

impl TmuxSessions {
    pub fn new(sessions: Arc<SessionManager>) -> Self {
        Self {
            sessions,
            controls: StdMutex::default(),
            next: AtomicU64::new(1),
            open: StdMutex::default(),
            claims: AtomicU64::new(1),
        }
    }

    async fn open_client(
        &self,
        login: &Login,
        size: TerminalSize,
        topology: impl TopologySink,
        stream: TerminalStream,
        verify_attach: bool,
    ) -> Result<Opened, TmuxError> {
        let (outgoing, requests) = mpsc::channel(256);
        let control = Arc::new(Control {
            outgoing,
            panes: StdMutex::default(),
            windows: StdMutex::default(),
            host: Some(login.saved()),
            terminator: stream.terminator,
            shown: AtomicBool::new(false),
            started: AtomicBool::new(false),
            grace: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            omitted: AtomicUsize::new(0),
        });
        let mut cancellation = StartingControl(Some(control.terminator.as_ref()));
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (lines, mut to_write) = mpsc::unbounded_channel::<Zeroizing<String>>();
        let channel = stream.input;
        tokio::spawn(async move {
            // As a secret: the transport wipes it once sent.
            while let Some(line) = to_write.recv().await {
                if channel.send(TerminalInput::Secret(line)).await.is_err() {
                    return;
                }
            }
        });
        let mut fifo = VecDeque::from([Pending::Ignore]);
        // The conditional sends one reply before attach-session (or the
        // mismatch message). Account for both before asking for windows.
        let attached = verify_attach.then(|| {
            let (tx, rx) = oneshot::channel();
            fifo.push_back(Pending::Reply(tx));
            rx
        });
        tokio::spawn(
            Reader {
                input: lines,
                broken: None,
                parser: ControlParser::default(),
                fifo,
                control: Arc::downgrade(&control),
                topology: Box::new(topology),
                list_in_flight: false,
                list_again: false,
            }
            .run(stream.events, requests),
        );
        if let Some(attached) = attached {
            match tokio::time::timeout(ANSWER, attached).await {
                Ok(Ok(Reply { ok: true, lines })) if lines.is_empty() => {}
                // The guard failed in the server: another server or session
                // answers to this key now, and nothing attached.
                Ok(Ok(Reply { ok: true, lines })) if lines == ["MISMATCH"] => {
                    return Err(TmuxError::Changed(Change::Mismatch));
                }
                _ => {
                    return Err(TmuxError::AttachUnavailable(
                        "The tmux session changed or disappeared before attachment.".into(),
                    ));
                }
            }
        }
        let started = match self.start(&control, size).await {
            Err(TmuxError::Ended) => Err(TmuxError::NotStarted),
            other => other,
        };
        if started.is_err() {
            let _ = control
                .outgoing
                .send(Outgoing::Command(TmuxCommand::Detach, None))
                .await;
        }
        cancellation.0 = None;
        drop(cancellation);
        let windows = started?;
        lock(&self.controls).insert(id, control);
        Ok(Opened {
            control: id,
            windows,
        })
    }

    async fn start(
        &self,
        control: &Control,
        size: TerminalSize,
    ) -> Result<Vec<TabWindow>, TmuxError> {
        let version = control.ask(TmuxCommand::Version).await?;
        let text = version.first().cloned().unwrap_or_default();
        match TmuxVersion::parse(&text) {
            Some(found) if found >= TmuxVersion::MIN => {}
            _ => return Err(TmuxError::Version(shown_text(&text, 64))),
        }
        let listed: Vec<WindowInfo> = control
            .ask(TmuxCommand::ListWindows)
            .await?
            .iter()
            .filter_map(|line| WindowInfo::parse(line))
            .collect();
        if listed.iter().any(|w| w.panes > 1) {
            return Err(TmuxError::Split);
        }
        control.send(TmuxCommand::Size {
            cols: size.cols(),
            rows: size.rows(),
        });
        control
            .omitted
            .store(listed.len().saturating_sub(MAX_WINDOWS), Ordering::Relaxed);
        let windows: Vec<TabWindow> = listed
            .into_iter()
            .take(MAX_WINDOWS)
            .map(|w| TabWindow {
                window: w.window,
                pane: w.pane,
                name: w.name,
            })
            .collect();
        for window in &windows {
            control.add(window);
        }
        control.started.store(true, Ordering::Relaxed);
        Ok(windows)
    }

    /// A live control client; one whose reader ended is forgotten.
    fn control(&self, id: ControlId) -> Result<Arc<Control>, TmuxError> {
        let mut controls = lock(&self.controls);
        // O(C): the ended go whenever any is looked up.
        controls.retain(|_, c| !c.outgoing.is_closed());
        controls.get(&id).cloned().ok_or(TmuxError::Ended)
    }

    /// Shows `pane` in a session of its own, which streams to `sink`: its
    /// screen first, as tmux has it, then what it prints.
    pub async fn attach_pane(
        &self,
        id: ControlId,
        pane: PaneId,
        size: TerminalSize,
        sink: impl OutputSink,
    ) -> Result<SessionId, TmuxError> {
        let control = self.control(id)?;
        let shared = lock(&control.panes)
            .get(&pane)
            .cloned()
            .ok_or(TmuxError::NoSuchPane)?;
        // A pane another session still shows is free once that closes, a
        // moment after: wait for it, before taking a slot, so the wait holds
        // none.
        let deadline = tokio::time::Instant::now() + PANE_RELEASE_WAIT;
        loop {
            let released = shared.released.notified();
            tokio::pin!(released);
            released.as_mut().enable();
            {
                let state = lock(&shared.state);
                if state.ended.is_some() {
                    return Err(TmuxError::NoSuchPane);
                }
                if state.phase == Phase::Hidden {
                    break;
                }
            }
            if tokio::time::timeout_at(deadline, released).await.is_err() {
                return Err(TmuxError::NoSuchPane);
            }
        }
        // A slot first: a full table leaves the pane as it was.
        let slot = self.sessions.reserve()?;
        let epoch = {
            let mut state = lock(&shared.state);
            if state.phase != Phase::Hidden || state.ended.is_some() {
                return Err(TmuxError::NoSuchPane);
            }
            state.phase = Phase::Capturing;
            state.behind = false;
            state.epoch += 1;
            state.epoch
        };
        control.shown.store(true, Ordering::Relaxed);
        let (events_tx, events) = mpsc::channel(64);
        let (input, inputs) = mpsc::channel(64);
        tokio::spawn(forward(
            Arc::clone(&shared),
            events_tx,
            Arc::downgrade(&control),
            pane,
            epoch,
        ));
        tokio::spawn(keys(inputs, Arc::downgrade(&control), pane));
        let session = self.sessions.attach(
            slot,
            TerminalStream {
                input,
                events,
                terminator: Box::new(PaneTerminator {
                    id: pane,
                    pane: Arc::clone(&shared),
                    control: Arc::downgrade(&control),
                }),
            },
            sink,
            SessionMeta {
                kind: SessionKind::Ssh,
                host: control.host.clone(),
                transfers: false,
            },
        );
        control.send(TmuxCommand::Size {
            cols: size.cols(),
            rows: size.rows(),
        });
        // Its output again, then its screen as it is from there.
        let _ = control
            .outgoing
            .send(Outgoing::Command(TmuxCommand::Continue { pane }, None))
            .await;
        let _ = control
            .outgoing
            .send(Outgoing::Capture(pane, HISTORY))
            .await;
        Ok(session)
    }

    /// A new window in the session; it comes back as a topology event.
    pub fn new_window(&self, id: ControlId) -> Result<(), TmuxError> {
        self.control(id)?.send(TmuxCommand::NewWindow);
        Ok(())
    }

    /// How many windows of this client are not tracked, the client holding
    /// [`MAX_WINDOWS`] already.
    ///
    /// # Errors
    /// [`TmuxError::Ended`] when the client is gone.
    pub fn omitted_windows(&self, id: ControlId) -> Result<usize, TmuxError> {
        Ok(self.control(id)?.omitted.load(Ordering::Relaxed))
    }

    /// Closes a local control connection whose result never reached its view.
    pub fn retire(&self, id: ControlId) {
        if let Some(control) = lock(&self.controls).remove(&id) {
            control.terminator.terminate();
        }
    }

    pub fn retire_all(&self) {
        for (_, control) in std::mem::take(&mut *lock(&self.controls)) {
            control.terminator.terminate();
        }
        lock(&self.open).clear();
    }

    /// Leaves the session running and stops showing it.
    pub fn detach(&self, id: ControlId) -> Result<(), TmuxError> {
        let control = self.control(id)?;
        control.closing.store(true, Ordering::SeqCst);
        if control
            .outgoing
            .try_send(Outgoing::Command(TmuxCommand::Detach, None))
            .is_err()
        {
            self.retire(id);
        }
        Ok(())
    }
}

impl Control {
    /// Sends a command and waits for its reply.
    async fn ask(&self, command: TmuxCommand) -> Result<Vec<String>, TmuxError> {
        let (tx, rx) = oneshot::channel();
        self.outgoing
            .send(Outgoing::Command(command, Some(tx)))
            .await
            .map_err(|_| TmuxError::Ended)?;
        let reply = tokio::time::timeout(ANSWER, rx)
            .await
            .map_err(|_| TmuxError::Refused("tmux did not answer".into()))?
            .map_err(|_| TmuxError::Ended)?;
        if reply.ok {
            Ok(reply.lines)
        } else {
            Err(TmuxError::Refused(shown_text(
                &reply.lines.join(" "),
                MAX_NAME_CHARS,
            )))
        }
    }

    /// Sends a command whose reply does not matter; dropped if the queue is
    /// full, which only a stalled channel fills.
    fn send(&self, command: TmuxCommand) {
        let _ = self.outgoing.try_send(Outgoing::Command(command, None));
    }

    /// Starts tracking `window`'s pane, not shown yet: paused, so its
    /// output does not cross the link until a tab shows it.
    fn add(&self, window: &TabWindow) {
        lock(&self.windows).insert(window.window, window.pane);
        lock(&self.panes).entry(window.pane).or_default();
        self.send(TmuxCommand::Pause { pane: window.pane });
    }

    /// What to do once no pane is shown. With no window left in tmux there
    /// is nothing to show: the client detaches now. With windows left, a
    /// tab may be about to show another one (a window closed on the host, or
    /// a switch in progress), so the client stays for [`UNSEEN_GRACE`] and
    /// detaches then only if still nothing is shown. O(1).
    fn nothing_shown(self: &Arc<Self>) {
        if lock(&self.windows).is_empty() {
            self.send(TmuxCommand::Detach);
            return;
        }
        if self.grace.swap(true, Ordering::AcqRel) {
            return;
        }
        let control = Arc::downgrade(self);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            self.grace.store(false, Ordering::Release);
            self.send(TmuxCommand::Detach);
            return;
        };
        runtime.spawn(async move {
            tokio::time::sleep(UNSEEN_GRACE).await;
            if let Some(control) = control.upgrade() {
                control.grace.store(false, Ordering::Release);
                if !control.shows_any() {
                    control.send(TmuxCommand::Detach);
                }
            }
        });
    }

    /// Whether any pane is shown; the client detaches when the last is
    /// closed.
    fn shows_any(&self) -> bool {
        lock(&self.panes)
            .values()
            .any(|p| lock(&p.state).phase != Phase::Hidden)
    }
}

/// Reads the control channel and writes commands to it.
struct Reader {
    /// To the writer task, in order: the reader never waits on a write,
    /// which would wait on the reader. Bounded with the replies awaited, at
    /// [`MAX_PENDING`]. Lines are wiped once written: one may carry keys.
    input: mpsc::UnboundedSender<Zeroizing<String>>,
    /// Why the client must end, once it must.
    broken: Option<&'static str>,
    parser: ControlParser,
    fifo: VecDeque<Pending>,
    control: Weak<Control>,
    topology: Box<dyn TopologySink>,
    /// A listing asked for by a new window is on its way. A host that adds
    /// windows in a flood costs one listing at a time and one more after it,
    /// not one each: the queue of replies awaited stays short.
    list_in_flight: bool,
    /// A window came while that listing was in flight.
    list_again: bool,
}

impl Reader {
    async fn run(
        mut self,
        mut events: mpsc::Receiver<TerminalEvent>,
        mut requests: mpsc::Receiver<Outgoing>,
    ) {
        let (reason, lost) = 'run: loop {
            tokio::select! {
                event = events.recv() => match event {
                    Some(TerminalEvent::Output(bytes)) => {
                        let parsed = match self.parser.push(&bytes) {
                            Ok(parsed) => parsed,
                            Err(error) => {
                                tracing::warn!(%error, "tmux control stream unreadable");
                                break 'run (Some(error.to_string()), false);
                            }
                        };
                        for event in parsed {
                            if let Some(ended) = self.handle(event) {
                                break 'run ended;
                            }
                        }
                        if let Some(why) = self.broken {
                            break 'run (Some(why.to_owned()), false);
                        }
                    }
                    Some(TerminalEvent::Exited { .. }) | None => break (None, false),
                    Some(TerminalEvent::Lost) => break (None, true),
                },
                request = requests.recv() => match request {
                    Some(request) => {
                        self.write(request);
                        if let Some(why) = self.broken {
                            break 'run (Some(why.to_owned()), false);
                        }
                    }
                    None => break (None, false),
                },
            }
        };
        self.finish(reason, lost);
    }

    fn line(&mut self, line: String, pending: Pending) {
        let line = Zeroizing::new(line);
        if self.fifo.len() >= MAX_PENDING {
            self.broken = Some("tmux stopped answering");
            return;
        }
        self.fifo.push_back(pending);
        let _ = self.input.send(line);
    }

    fn write(&mut self, request: Outgoing) {
        match request {
            Outgoing::Command(mut command, mut reply) => {
                let encoded = command.encode();
                if let TmuxCommand::Keys { bytes, .. } = &mut command {
                    bytes.zeroize();
                }
                let mut lines = encoded.into_iter().peekable();
                while let Some(line) = lines.next() {
                    // One reply per line; the waiter takes the last one's.
                    let pending = match (lines.peek(), reply.take()) {
                        (None, Some(reply)) => Pending::Reply(reply),
                        (_, taken) => {
                            reply = taken;
                            Pending::Ignore
                        }
                    };
                    self.line(line, pending);
                }
            }
            // One line, two replies: the cursor's, then the screen's.
            Outgoing::Capture(pane, history) => {
                for line in (TmuxCommand::Snapshot { pane, history }).encode() {
                    self.line(line, Pending::Cursor(pane));
                    if self.broken.is_none() {
                        self.fifo.push_back(Pending::Screen(pane));
                    }
                }
            }
        }
    }

    /// `Some` when the client ended: why, and whether the link was lost.
    fn handle(&mut self, event: ControlEvent) -> Option<(Option<String>, bool)> {
        let control = self.control.upgrade()?;
        match event {
            ControlEvent::Reply { ok, lines, .. } => {
                let popped = self.fifo.pop_front();
                let relist = matches!(popped, Some(Pending::Windows { replace: None }))
                    && std::mem::take(&mut self.list_again);
                if matches!(popped, Some(Pending::Windows { replace: None })) {
                    self.list_in_flight = false;
                }
                match popped {
                    Some(Pending::Reply(tx)) => {
                        let _ = tx.send(Reply { ok, lines });
                    }
                    // Before start's own listing, a window tmux announced is in it.
                    Some(Pending::Windows { replace })
                        if ok && control.started.load(Ordering::Relaxed) =>
                    {
                        self.windows(&control, &lines, replace);
                    }
                    Some(Pending::Cursor(pane)) => {
                        if let Some(shared) = lock(&control.panes).get(&pane) {
                            lock(&shared.state).cursor =
                                lines.first().and_then(|l| PaneCursor::parse(l));
                        }
                    }
                    Some(Pending::Screen(pane)) => {
                        if let Some(shared) = lock(&control.panes).get(&pane).cloned() {
                            let mut state = lock(&shared.state);
                            let cursor = state.cursor.take();
                            // A failed read (the pane gone) is no screen.
                            if state.phase == Phase::Capturing && ok {
                                // Not counted against the pane: a screen with
                                // much history is no sign of a flood.
                                state.queue.push_back(redraw(&lines, cursor));
                                state.phase = Phase::Live;
                            }
                            drop(state);
                            shared.ready.notify_one();
                        }
                    }
                    Some(Pending::Ignore | Pending::Windows { .. }) | None => {}
                }
                if relist {
                    self.list_windows(None);
                }
            }
            ControlEvent::Output { pane, data } => {
                if let Some(shared) = lock(&control.panes).get(&pane).cloned() {
                    let mut state = lock(&shared.state);
                    // Behind: dropped; its screen is read again once caught up.
                    let mut pause = false;
                    if state.phase == Phase::Live && state.ended.is_none() && !state.behind {
                        if state.bytes + data.len() > HIGH {
                            state.behind = true;
                            pause = true;
                        } else {
                            state.bytes += data.len();
                            state.queue.push_back(data);
                        }
                    }
                    drop(state);
                    shared.ready.notify_one();
                    if pause {
                        self.command(TmuxCommand::Pause { pane });
                    }
                }
            }
            ControlEvent::WindowAdd { .. } => {
                if self.list_in_flight {
                    self.list_again = true;
                } else {
                    self.list_windows(None);
                }
            }
            ControlEvent::LayoutChange { window, layout } => {
                let shown = lock(&control.windows).get(&window).copied();
                if shown.is_some_and(|pane| !layout_panes(&layout).contains(&pane)) {
                    self.list_windows(Some(window));
                }
            }
            ControlEvent::WindowClose { window } => {
                if let Some(pane) = lock(&control.windows).remove(&window)
                    && let Some(shared) = lock(&control.panes).remove(&pane)
                {
                    shared.end(TerminalEvent::Exited { code: None });
                }
                let _ = self.topology.send(TopologyEvent::Closed { window });
                self.detach_if_unseen(&control);
            }
            ControlEvent::WindowRenamed { window, name } => {
                let _ = self.topology.send(TopologyEvent::Renamed { window, name });
            }
            ControlEvent::Exit { reason } => return Some((reason, false)),
            // tmux saying so of a pause the app asked for.
            ControlEvent::Pause { .. }
            | ControlEvent::Continue { .. }
            | ControlEvent::SessionChanged { .. } => {}
        }
        None
    }

    fn command(&mut self, command: TmuxCommand) {
        self.write(Outgoing::Command(command, None));
    }

    /// Once a pane was shown and none is now, the client goes: it would
    /// hold window sizes, and no tab is left to detach it from.
    fn detach_if_unseen(&mut self, control: &Control) {
        if control.shown.load(Ordering::Relaxed)
            && !control.shows_any()
            && let Some(arc) = self.control.upgrade()
        {
            arc.nothing_shown();
        }
    }

    fn list_windows(&mut self, replace: Option<WindowId>) {
        if replace.is_none() {
            self.list_in_flight = true;
        }
        for line in TmuxCommand::ListWindows.encode() {
            self.line(line, Pending::Windows { replace });
        }
    }

    /// The windows as listed now: new ones are shown, and `replace` shows
    /// the pane it has now, its old one having gone.
    fn windows(&mut self, control: &Control, lines: &[String], replace: Option<WindowId>) {
        for info in lines.iter().filter_map(|l| WindowInfo::parse(l)) {
            let known = lock(&control.windows).get(&info.window).copied();
            match known {
                None => {}
                Some(pane) if replace == Some(info.window) && pane != info.pane => {
                    if let Some(old) = lock(&control.panes).remove(&pane) {
                        old.end(TerminalEvent::Exited { code: None });
                    }
                }
                Some(_) => continue,
            }
            if known.is_none() && lock(&control.windows).len() >= MAX_WINDOWS {
                control.omitted.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let window = TabWindow {
                window: info.window,
                pane: info.pane,
                name: info.name,
            };
            control.add(&window);
            let _ = self.topology.send(TopologyEvent::Window(window));
        }
    }

    fn finish(self, reason: Option<String>, lost: bool) {
        if let Some(control) = self.control.upgrade() {
            for (_, pane) in lock(&control.panes).drain() {
                pane.end(if lost {
                    TerminalEvent::Lost
                } else {
                    TerminalEvent::Exited { code: None }
                });
            }
            control.terminator.terminate();
        }
        // Waiting askers learn of the end as their replies drop.
        let _ = self.topology.send(TopologyEvent::Ended { reason, lost });
    }
}

/// The screen tmux read for a pane, drawn on a fresh terminal: its rows
/// (history scrolls up as it goes), then the cursor where it was.
fn redraw(rows: &[String], cursor: Option<PaneCursor>) -> Vec<u8> {
    // The modes as tmux has them, whatever output was dropped: first all
    // off (normal screen, whole-screen scrolling, no mouse, normal keys),
    // then those the pane's program asked for.
    let mut out = b"\x1b[?1049l\x1b[r\x1b[?1l\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1006l".to_vec();
    if let Some(c) = cursor {
        for (on, set) in [
            (c.alternate, &b"\x1b[?1049h"[..]),
            (c.keypad, b"\x1b[?1h"),
            (c.mouse_standard, b"\x1b[?1000h"),
            (c.mouse_button, b"\x1b[?1002h"),
            (c.mouse_any, b"\x1b[?1003h"),
            (c.mouse_sgr, b"\x1b[?1006h"),
        ] {
            if on {
                out.extend_from_slice(set);
            }
        }
    }
    out.extend_from_slice(b"\x1b[H\x1b[2J");
    for (i, row) in rows.iter().enumerate() {
        if i > 0 {
            out.extend_from_slice(b"\x1b[0m\r\n");
        }
        out.extend_from_slice(row.as_bytes());
    }
    out.extend_from_slice(b"\x1b[0m");
    if let Some(cursor) = cursor {
        out.extend_from_slice(
            format!(
                "\x1b[{};{}H",
                u32::from(cursor.y) + 1,
                u32::from(cursor.x) + 1
            )
            .as_bytes(),
        );
    }
    out
}

/// Moves a pane's queue to its session, one chunk at a time, turning its
/// output on again once the queue is short.
async fn forward(
    pane: Arc<Pane>,
    events: mpsc::Sender<TerminalEvent>,
    control: Weak<Control>,
    id: PaneId,
    epoch: u64,
) {
    loop {
        let (chunk, resume, ended) = {
            let mut state = lock(&pane.state);
            // Its session closed: the stream ends with it. A later session
            // may show the pane already, and the queue is that one's: this
            // task must take nothing from it, and passes on the wake-up it
            // may have taken.
            if state.phase == Phase::Hidden || state.epoch != epoch {
                drop(state);
                pane.ready.notify_one();
                return;
            }
            let chunk = state.queue.pop_front();
            if let Some(chunk) = &chunk {
                state.bytes = state.bytes.saturating_sub(chunk.len());
            }
            // Caught up with what was kept: read the screen as tmux has it
            // now, and go on from there.
            let resume = state.behind && state.bytes < LOW;
            if resume {
                state.behind = false;
                state.phase = Phase::Capturing;
            }
            let ended = if chunk.is_none() {
                state.ended.clone()
            } else {
                None
            };
            (chunk, resume, ended)
        };
        if resume && let Some(control) = control.upgrade() {
            let _ = control
                .outgoing
                .send(Outgoing::Command(TmuxCommand::Continue { pane: id }, None))
                .await;
            let _ = control.outgoing.send(Outgoing::Capture(id, 0)).await;
        }
        if let Some(chunk) = chunk {
            if events.send(TerminalEvent::Output(chunk)).await.is_err() {
                return;
            }
            continue;
        }
        if let Some(ended) = ended {
            let _ = events.send(ended).await;
            return;
        }
        pane.ready.notified().await;
    }
}

/// Sends what is typed in a pane's session as keys to its tmux pane.
async fn keys(mut inputs: mpsc::Receiver<TerminalInput>, control: Weak<Control>, pane: PaneId) {
    while let Some(input) = inputs.recv().await {
        let Some(control) = control.upgrade() else {
            return;
        };
        let command = match input {
            TerminalInput::Text(text) => TmuxCommand::Keys {
                pane,
                bytes: text.into_bytes(),
            },
            TerminalInput::Data(bytes) => TmuxCommand::Keys { pane, bytes },
            // Hex on a command line, like any key: the bytes are wiped once
            // encoded, and the line once written.
            TerminalInput::Secret(secret) => TmuxCommand::Keys {
                pane,
                bytes: secret.as_bytes().to_vec(),
            },
            TerminalInput::Resize(size) => TmuxCommand::Size {
                cols: size.cols(),
                rows: size.rows(),
            },
        };
        let _ = control
            .outgoing
            .send(Outgoing::Command(command, None))
            .await;
    }
}

/// Closing a pane's session stops showing it; the window goes on in tmux.
/// The client detaches when no pane is shown.
struct PaneTerminator {
    id: PaneId,
    pane: Arc<Pane>,
    control: Weak<Control>,
}

impl Terminator for PaneTerminator {
    fn terminate(&self) {
        {
            let mut state = lock(&self.pane.state);
            state.phase = Phase::Hidden;
            state.queue.clear();
            state.bytes = 0;
            state.behind = false;
            state.epoch += 1;
        }
        self.pane.ready.notify_one();
        self.pane.released.notify_waiters();
        if let Some(control) = self.control.upgrade() {
            if control.shows_any() {
                control.send(TmuxCommand::Pause { pane: self.id });
            } else {
                control.send(TmuxCommand::Pause { pane: self.id });
                control.nothing_shown();
            }
        }
    }
}

mod attach;

pub use attach::{AttachRequest, Attached, AttachedHow, CreateProgress, EndOutcome};

#[cfg(test)]
mod key_tests;
#[cfg(test)]
mod tests;
