// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Ports between the use cases and the outside world.
//!
//! A terminal stream is two bounded channels plus a terminator, not an async
//! trait object. Writing to a PTY or an SSH channel can block, so each adapter
//! owns its I/O on its own thread or task, and the use case talks to it by
//! message. Bounded channels carry backpressure in both directions.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use tauminus_domain::agent_product::AgentProduct;
use tauminus_domain::agent_status::Evidence;
use tauminus_domain::command_output::OutputId;
use tauminus_domain::{
    BindAddress, Destination, Forward, HostRef, LocalShell, ProcessName, SessionOptions, SshTarget,
    TerminalSize,
};
use thiserror::Error;
use tokio::sync::{mpsc, watch};
use zeroize::Zeroizing;

use crate::preview::PreviewStarter;

pub use crate::vault::Credentials;

/// Messages from the use case to a terminal stream, applied in order.
#[derive(Clone, PartialEq, Eq)]
pub enum TerminalInput {
    /// Text the user typed or pasted. A stream whose shell speaks another
    /// character set converts it; the rest send it as UTF-8.
    Text(String),
    /// Bytes as they are, such as legacy mouse reports.
    Data(Vec<u8>),
    /// A password from the vault, typed as text is; wiped once sent.
    Secret(Secret),
    /// Already encoded sensitive bytes, including any transport framing.
    SecretBytes(Zeroizing<Vec<u8>>),
    /// One line of tmux's control protocol, wiped once sent. A conditional
    /// one is handed off whole or not at all: tmux acts on a line only once
    /// its end arrives, so a prefix sent on one decision would run on a
    /// later prompt.
    ControlLine(Secret),
    Resize(TerminalSize),
    /// Kept through every adapter queue until the transport starts this write.
    Pending(Box<TerminalInput>, InputDelivery),
}

/// Shows a secret as `Secret(..)`, so no log or panic prints it.
impl fmt::Debug for TerminalInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(text) => f.debug_tuple("Text").field(text).finish(),
            Self::Data(bytes) => f.debug_tuple("Data").field(bytes).finish(),
            Self::Secret(_) | Self::SecretBytes(_) => f.write_str("Secret(..)"),
            Self::ControlLine(_) => f.write_str("ControlLine(..)"),
            Self::Resize(size) => f.debug_tuple("Resize").field(size).finish(),
            Self::Pending(_, _) => f.write_str("Pending(..)"),
        }
    }
}

/// Counts a managed write until its last byte leaves the native writer. A
/// conditional write additionally makes a single prompt decision at handoff,
/// and reports whether its first write reached the transport. It never
/// waits for the transport: either the first write is taken at once, or the
/// write is refused as busy and the caller, which knows its target, decides
/// again before it retries.
#[derive(Clone)]
pub struct InputDelivery(Arc<DeliveryState>, Option<usize>);

/// The check runs once under the agent record lock. The first write
/// returns Pending when busy, or Ready with whether it sent anything.
/// The check answers refusals and returns true for an admitted delivery.
pub(crate) type BeginWrite =
    Box<dyn FnOnce(&mut dyn FnMut() -> std::task::Poll<bool>) -> bool + Send>;

/// Receives whether the first write of an allowed delivery reached the
/// transport. Called at most once; a delivery dropped undecided reports false.
pub(crate) type ReportWrite = Box<dyn FnOnce(bool) + Send>;

/// Receives whether the entire explicit send reached its transport.
pub(crate) type ReportComplete = Box<dyn FnOnce(bool) + Send>;

/// Runs a synchronous, nonblocking effect while the device and its view still
/// hold authority. A transport that returns Pending has performed no effect.
pub(crate) type ControllerCheck = Box<dyn Fn(&mut dyn FnMut()) -> bool + Send + Sync>;

pub(crate) struct ControllerWrite {
    pub authorize: ControllerCheck,
    pub admitted: Box<dyn Fn() + Send + Sync>,
    /// Trusted desktop reservations already participate in the handover fence.
    pub counted_at_enqueue: bool,
}

enum WriteCheck {
    Prompt {
        check: std::sync::Mutex<Option<BeginWrite>>,
        report: std::sync::Mutex<Option<ReportWrite>>,
    },
    Controller(ControllerWrite),
}

pub(crate) struct WriteDecision {
    check: WriteCheck,
    first_attempt: std::sync::Mutex<()>,
    allowed: std::sync::OnceLock<bool>,
    refusal: tokio::sync::Notify,
}

impl WriteDecision {
    fn decide(&self, allowed: bool) {
        if self.allowed.set(allowed).is_ok() && !allowed {
            self.refusal.notify_one();
        }
    }

    pub(crate) async fn wait_for_refusal(&self) {
        self.refusal.notified().await;
    }

    pub(crate) fn refused(&self) -> bool {
        self.allowed.get() == Some(&false)
    }

    fn report(&self, sent: bool) {
        // The gate already reported the reason for a refused handoff.
        if self.refused() {
            return;
        }
        let WriteCheck::Prompt { report, .. } = &self.check else {
            return;
        };
        let report = report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(report) = report {
            report(sent);
        }
    }
}

impl Drop for WriteDecision {
    fn drop(&mut self) {
        // Never handed off: nothing reached the transport.
        self.report(false);
    }
}

struct DeliveryState {
    pending: Arc<std::sync::atomic::AtomicUsize>,
    /// The count in `pending` was given back: when an explicit send is
    /// complete, else when the last clone of the delivery drops.
    released: std::sync::atomic::AtomicBool,
    /// An interrupt: also skipped behind a reply a shared writer awaits.
    nonblocking: bool,
    decision: Option<Arc<WriteDecision>>,
    // tmux may queue several native writes for one logical send.
    completion: std::sync::Mutex<Option<(usize, ReportComplete)>>,
}

impl DeliveryState {
    /// Whether the write holds a count in `pending`: a controller write that
    /// was not counted when queued takes one only once it is admitted.
    fn counted(&self) -> bool {
        self.decision.as_ref().is_none_or(|d| match &d.check {
            WriteCheck::Controller(peer) => {
                peer.counted_at_enqueue || d.allowed.get() == Some(&true)
            }
            WriteCheck::Prompt { .. } => true,
        })
    }

    /// Gives the write's count in `pending` back, once.
    fn release(&self) {
        use std::sync::atomic::Ordering;
        if self.counted() && !self.released.swap(true, Ordering::AcqRel) {
            self.pending.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for DeliveryState {
    fn drop(&mut self) {
        self.release();
        // A writer that started the write and saw no failure.
        if let Some(decision) = &self.decision
            && decision.allowed.get() == Some(&true)
        {
            decision.report(true);
        }
        // A native writer may be cancelled while waiting to send the tail.
        let completion = self
            .completion
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((_, report)) = completion.take() {
            report(false);
        }
    }
}

impl fmt::Debug for InputDelivery {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputDelivery")
            .field("conditional", &self.is_conditional())
            .field("nonblocking", &self.0.nonblocking)
            .finish_non_exhaustive()
    }
}

impl PartialEq for InputDelivery {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}
impl Eq for InputDelivery {}

impl InputDelivery {
    pub(crate) fn queued(
        pending: &Arc<std::sync::atomic::AtomicUsize>,
        controller: Option<ControllerWrite>,
    ) -> Self {
        if controller
            .as_ref()
            .is_none_or(|peer| peer.counted_at_enqueue)
        {
            pending.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
        Self::new(pending, false, controller.map(WriteCheck::Controller), None)
    }

    pub(crate) fn reserve_with_completion(
        pending: &Arc<std::sync::atomic::AtomicUsize>,
        nonblocking: bool,
        check: Option<(BeginWrite, ReportWrite)>,
        complete: Option<ReportComplete>,
    ) -> Option<Self> {
        use std::sync::atomic::Ordering;
        // A conditional write never queues behind another write of its
        // session: it is refused as busy instead.
        if check.is_some() {
            pending
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .ok()?;
        } else {
            pending.fetch_add(1, Ordering::AcqRel);
        }
        let check = check.map(|(check, report)| WriteCheck::Prompt {
            check: std::sync::Mutex::new(Some(check)),
            report: std::sync::Mutex::new(Some(report)),
        });
        Some(Self::new(pending, nonblocking, check, complete))
    }

    fn new(
        pending: &Arc<std::sync::atomic::AtomicUsize>,
        nonblocking: bool,
        check: Option<WriteCheck>,
        complete: Option<ReportComplete>,
    ) -> Self {
        Self(
            Arc::new(DeliveryState {
                pending: Arc::clone(pending),
                released: std::sync::atomic::AtomicBool::new(false),
                nonblocking,
                completion: std::sync::Mutex::new(complete.map(|report| (1, report))),
                decision: check.map(|check| {
                    Arc::new(WriteDecision {
                        check,
                        first_attempt: std::sync::Mutex::new(()),
                        allowed: std::sync::OnceLock::new(),
                        refusal: tokio::sync::Notify::new(),
                    })
                }),
            }),
            None,
        )
    }

    /// A framed viewer admits the first complete protocol frame in its prompt decision.
    /// A header alone cannot deliver input to the remote terminal.
    #[must_use]
    pub fn with_first_frame(mut self, len: usize) -> Self {
        self.1 = Some(len);
        self
    }

    /// Size of the first complete frame required at handoff, if the input is framed.
    pub fn first_frame(&self) -> Option<usize> {
        self.1
    }

    /// Whether the first transport handoff needs a fresh prompt decision.
    pub fn is_conditional(&self) -> bool {
        self.0
            .decision
            .as_ref()
            .is_some_and(|decision| matches!(decision.check, WriteCheck::Prompt { .. }))
    }

    /// Includes a live session or device grant that a queued operation can lose.
    pub fn is_controller(&self) -> bool {
        self.0
            .decision
            .as_ref()
            .is_some_and(|d| matches!(d.check, WriteCheck::Controller(_)))
    }

    /// Applies an intermediate effect, such as a viewer display query, under
    /// the current grant. The terminal writer still checks its own handoff.
    pub fn with_controller(&self, mut effect: impl FnMut()) -> bool {
        if let Some(decision) = &self.0.decision
            && let WriteCheck::Controller(peer) = &decision.check
        {
            return (peer.authorize)(&mut effect);
        }
        effect();
        true
    }

    /// Rechecks an intermediate effect on every poll without admitting
    /// the eventual terminal write.
    pub async fn effect_when_ready<T>(
        &self,
        mut effect: impl FnMut(&mut std::task::Context<'_>) -> std::task::Poll<T>,
    ) -> Option<T> {
        Self::wait_for_writer(|cx| {
            let mut result = std::task::Poll::Pending;
            if self.with_controller(|| result = effect(cx)) {
                result.map(Some)
            } else {
                std::task::Poll::Ready(None)
            }
        })
        .await
    }

    /// Fence the first real transport poll. Once a byte leaves, its tail stays ordered.
    pub async fn start_when_ready<T>(
        &self,
        mut attempt: impl FnMut(&mut std::task::Context<'_>) -> std::task::Poll<T>,
        sent: impl Fn(&T) -> bool,
    ) -> Option<T> {
        let poll = |cx: &mut std::task::Context<'_>| self.poll_start(|| attempt(cx), &sent);
        if self.is_controller() {
            Self::wait_for_writer(poll).await
        } else {
            std::future::poll_fn(poll).await
        }
    }

    async fn wait_for_writer<T>(
        mut attempt: impl FnMut(&mut std::task::Context<'_>) -> std::task::Poll<T>,
    ) -> T {
        loop {
            tokio::select! {
                biased;
                result = std::future::poll_fn(&mut attempt) => return result,
                // The device or its view can disappear while a transport stays full.
                () = tokio::time::sleep(std::time::Duration::from_millis(25)) => {}
            }
        }
    }

    /// An interrupt: a writer shared by several targets skips it behind any
    /// line still waiting for its answer.
    pub fn is_nonblocking(&self) -> bool {
        self.0.nonblocking && self.is_conditional()
    }

    pub(crate) fn decision(&self) -> Option<Arc<WriteDecision>> {
        self.0.decision.clone()
    }

    /// Try the real writer once. A pending first write is a busy refusal.
    /// After the first handoff, all chunks share its decision. `sent` says
    /// whether a ready first write delivered anything: an error or a
    /// zero-byte write is reported as a failed target.
    ///
    /// # Panics
    /// If the check calls `start` twice. The check is taken when the
    /// decision is set, under the same lock, so it is there while undecided.
    pub fn poll_start<T>(
        &self,
        write: impl FnOnce() -> std::task::Poll<T>,
        sent: impl FnOnce(&T) -> bool,
    ) -> std::task::Poll<Option<T>> {
        use std::task::Poll;
        let Some(decision) = &self.0.decision else {
            return write().map(Some);
        };
        let WriteCheck::Prompt { check, .. } = &decision.check else {
            let WriteCheck::Controller(peer) = &decision.check else {
                unreachable!()
            };
            let _first = decision
                .first_attempt
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(&allowed) = decision.allowed.get() {
                return if allowed {
                    write().map(Some)
                } else {
                    Poll::Ready(None)
                };
            }
            let mut step = Some((write, sent));
            let mut outcome = Poll::Pending;
            let authorized = (peer.authorize)(&mut || {
                let (write, sent) = step.take().expect("one writer poll");
                if let Poll::Ready(value) = write() {
                    let accepted = sent(&value);
                    if accepted && !peer.counted_at_enqueue {
                        self.0
                            .pending
                            .fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                    }
                    decision.decide(accepted);
                    outcome = Poll::Ready(Some(value));
                }
            });
            if !authorized {
                decision.decide(false);
                return Poll::Ready(None);
            }
            if decision.allowed.get() == Some(&true) {
                (peer.admitted)();
            }
            return outcome;
        };
        let mut check = check
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(allowed) = decision.allowed.get() {
            return if *allowed {
                write().map(Some)
            } else {
                Poll::Ready(None)
            };
        }
        let mut attempt = Some((write, sent));
        let mut result = Poll::Pending;
        let allowed = check.take().expect("pending write check")(&mut || {
            let (write, sent) = attempt.take().expect("one writer poll");
            write().map(|first| {
                let delivered = sent(&first);
                result = Poll::Ready(Some(first));
                delivered
            })
        });
        decision.decide(allowed);
        drop(check);
        if !allowed {
            // Preserve a ready error or zero-byte result for the adapter.
            // A refused delivery cannot start another chunk.
            return if result.is_ready() {
                result
            } else {
                Poll::Ready(None)
            };
        }
        decision.report(true);
        result
    }

    /// A blocking writer has reached its first write call. The outcome is
    /// reported when the delivery is dropped, unless [`Self::failed`] said
    /// otherwise first.
    ///
    /// # Panics
    /// Never: the check is taken only when the decision is set, under the
    /// same lock, so it is there while undecided.
    pub fn begin(&self) -> bool {
        self.begin_if(true)
    }

    /// As [`Self::begin`], for a writer that knows before it writes whether
    /// its transport takes the first write now. `ready` false is a busy
    /// refusal for a conditional write. Returns whether to write.
    ///
    /// # Panics
    /// Never, as for [`Self::begin`].
    pub fn begin_if(&self, ready: bool) -> bool {
        let Some(decision) = &self.0.decision else {
            return true;
        };
        if let Some(allowed) = decision.allowed.get() {
            return *allowed;
        }
        let WriteCheck::Prompt { check, .. } = &decision.check else {
            return matches!(
                self.poll_start(
                    || if ready {
                        std::task::Poll::Ready(true)
                    } else {
                        std::task::Poll::Pending
                    },
                    |sent| *sent
                ),
                std::task::Poll::Ready(Some(true))
            );
        };
        let mut check = check
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(allowed) = decision.allowed.get() {
            return *allowed;
        }
        let allowed = check.take().expect("pending write check")(&mut || {
            if ready {
                std::task::Poll::Ready(true)
            } else {
                std::task::Poll::Pending
            }
        });
        decision.decide(allowed);
        allowed
    }

    /// The first write of this delivery failed: the target is reported as
    /// not sent.
    pub fn failed(&self) {
        if let Some(decision) = &self.0.decision {
            decision.report(false);
        }
        self.failed_tail();
    }

    /// Report that a delivery could not send its remaining bytes.
    pub fn failed_tail(&self) {
        let completion = self
            .0
            .completion
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some((_, report)) = completion {
            report(false);
        }
    }

    /// A framed resize must reach the writer before its view changes geometry.
    /// Dropping an unfinished delivery returns false, including on disconnect.
    pub fn completion(&self) -> tokio::sync::oneshot::Receiver<bool> {
        let (send, receive) = tokio::sync::oneshot::channel();
        let mut completion = self
            .0
            .completion
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (remaining, previous) = completion
            .take()
            .map_or((1, None), |(n, report)| (n, Some(report)));
        *completion = Some((
            remaining,
            Box::new(move |accepted| {
                if let Some(report) = previous {
                    report(accepted);
                }
                let _ = send.send(accepted);
            }),
        ));
        receive
    }

    /// Report one complete native write. Tmux may require several. After the
    /// last one the write no longer counts as pending, before the caller is
    /// told: the writer and the reader of the replies may still hold clones
    /// for a moment, and a caller that writes again on the report must not
    /// find its session busy with the send it was told is complete.
    pub fn finished(&self) {
        if self
            .0
            .decision
            .as_ref()
            .is_some_and(|decision| decision.allowed.get() != Some(&true))
        {
            return;
        }
        let report = {
            let mut completion = self
                .0
                .completion
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some((remaining, _)) = completion.as_mut() else {
                return;
            };
            *remaining -= 1;
            if *remaining == 0 {
                completion.take().map(|(_, report)| report)
            } else {
                None
            }
        };
        if let Some(report) = report {
            self.0.release();
            report(true);
        }
    }

    /// Count the native writes and tmux replies of an explicit send.
    /// Automatic input only waits for the first transport handoff.
    pub(crate) fn expect_writes(&self, count: usize) -> bool {
        if let Some((remaining, _)) = self
            .0
            .completion
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_mut()
        {
            *remaining = count;
            return true;
        }
        false
    }

    /// Refuse a write that would have to wait for a queue or a transport.
    /// Checks the prompt first, so the reason is the current one.
    pub fn skip_busy(&self) {
        debug_assert!(self.is_conditional());
        let _ = self.poll_start(|| std::task::Poll::<()>::Pending, |()| false);
    }
}

/// What a test delivery's check and report saw, for adapter tests.
#[cfg(feature = "testing")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestOutcome {
    /// The first write reached the transport.
    Sent,
    /// The first write failed or wrote nothing.
    Failed,
    /// The check refused at handoff.
    Refused,
    /// The transport could not take the first write at once.
    Busy,
}

#[cfg(feature = "testing")]
impl InputDelivery {
    /// A conditional delivery whose prompt check is `allow`, as the agent gate
    /// builds one, for adapter tests.
    ///
    /// # Panics
    /// Never: the counter is new, so the reservation succeeds.
    pub fn for_test(
        nonblocking: bool,
        allow: impl Fn() -> bool + Send + 'static,
    ) -> (Self, std::sync::mpsc::Receiver<TestOutcome>) {
        let (tell, outcome) = std::sync::mpsc::channel();
        let refused = tell.clone();
        let check: BeginWrite = Box::new(move |start| {
            if !allow() {
                let _ = refused.send(TestOutcome::Refused);
                return false;
            }
            let outcome = match start() {
                std::task::Poll::Ready(true) => return true,
                std::task::Poll::Ready(false) => TestOutcome::Failed,
                std::task::Poll::Pending => TestOutcome::Busy,
            };
            let _ = refused.send(outcome);
            false
        });
        let report: ReportWrite = Box::new(move |sent| {
            let _ = tell.send(if sent {
                TestOutcome::Sent
            } else {
                TestOutcome::Failed
            });
        });
        let pending = Arc::default();
        let delivery =
            Self::reserve_with_completion(&pending, nonblocking, Some((check, report)), None)
                .expect("a fresh counter is idle");
        (delivery, outcome)
    }
}

#[cfg(any(test, feature = "testing"))]
impl InputDelivery {
    /// A device delivery using the normal writer fence, for transport tests.
    pub fn controller_for_test(
        authorize: impl Fn(&mut dyn FnMut()) -> bool + Send + Sync + 'static,
    ) -> Self {
        Self::queued(
            &Arc::default(),
            Some(ControllerWrite {
                authorize: Box::new(authorize),
                admitted: Box::new(|| {}),
                counted_at_enqueue: false,
            }),
        )
    }
}

impl TerminalInput {
    /// Forward through another queue without making the writer's decision.
    pub fn split_delivery(self) -> (Self, Option<InputDelivery>) {
        match self {
            Self::Pending(input, delivery) => (*input, Some(delivery)),
            input => (input, None),
        }
    }

    pub(crate) fn with_delivery(self, delivery: Option<InputDelivery>) -> Self {
        match delivery {
            Some(delivery) => Self::Pending(Box::new(self), delivery),
            None => self,
        }
    }

    /// Keep the returned lease until the native write completes. Report its
    /// outcome with [`InputDelivery::finished`] or [`InputDelivery::failed`]. A writer
    /// that can still block must split the delivery and use [`InputDelivery::poll_start`].
    pub fn at_writer(self) -> Option<(Self, Option<InputDelivery>)> {
        let (input, delivery) = self.split_delivery();
        if delivery.as_ref().is_some_and(|d| !d.begin()) {
            return None;
        }
        Some((input, delivery))
    }
}

/// Messages from a terminal stream to the use case.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TerminalEvent {
    /// The native writer accepted these dimensions. This boundary is ordered
    /// with output from the same stream.
    Resized(TerminalSize),
    Output(Vec<u8>),
    /// The screen the session starts from is complete in the output before
    /// this; what follows is new output. A stream that draws a screen when it
    /// attaches (a tmux pane) sends it once, right after that screen, so the
    /// view can tell its first screen from what a program prints next.
    Drawn,
    /// The remote side reported that the program ended. `code` is `None` when the platform
    /// reports no exit status, for example after a signal. A stream that carries a remote
    /// exit report (an SSH channel) sends this only for a report the server made.
    Exited {
        code: Option<u32>,
    },
    /// The stream ended with no exit report from the remote side: this side closed the
    /// channel, or the server closed it without an exit status or signal. The program may
    /// still be running there, so this never confirms that anything stopped.
    Closed,
    /// The connection was lost before the remote side ended: the shell
    /// may still be running there, and a new connection can reach it.
    Lost,
}

/// What the view needs to show an agent badge and decide whether to poll again.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Foreground {
    #[default]
    Idle,
    Running,
    Agent(ForegroundAgent),
}

/// Agent programs recognized by the local PTY. Process names and arguments stay in the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForegroundAgent {
    ClaudeCode,
    Codex,
    OpenCode,
    GeminiCli,
    Hermes,
    Omp,
    Pi,
    Cursor,
}

impl ForegroundAgent {
    pub const ALL: [Self; 8] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::OpenCode,
        Self::GeminiCli,
        Self::Hermes,
        Self::Omp,
        Self::Pi,
        Self::Cursor,
    ];

    /// The catalog product this badge suggests. The PTY names it from a
    /// command name or a package entry point, so it is a candidate, not an
    /// identity: never select a launch adapter, a permit or a grant from it.
    /// A launch adapter comes only from what Tauminus itself launched.
    #[must_use]
    pub const fn candidate(self) -> AgentProduct {
        match self {
            Self::ClaudeCode => AgentProduct::ClaudeCode,
            Self::Codex => AgentProduct::Codex,
            Self::OpenCode => AgentProduct::OpenCode,
            Self::GeminiCli => AgentProduct::GeminiCli,
            Self::Hermes => AgentProduct::HermesAgent,
            Self::Omp => AgentProduct::OhMyPi,
            Self::Pi => AgentProduct::Pi,
            Self::Cursor => AgentProduct::CursorCli,
        }
    }
}

/// Ends a terminal stream from outside its input queue.
///
/// Termination cannot wait behind queued input: when the remote process stops
/// reading, the writer blocks and the queue stops moving. Implementations act
/// on the process or channel directly, and both methods must be idempotent and
/// safe to call after the stream has ended.
pub trait Terminator: Send + Sync + 'static {
    /// Asks the remote side to end, as closing a terminal window does.
    fn terminate(&self);

    /// Ends the remote side forcibly, for when `terminate` was ignored.
    fn kill(&self) {
        self.terminate();
    }

    /// Reads the local foreground state off the async runtime's workers.
    /// Streams without a foreground probe, including remote ones, report idle.
    fn foreground(&self) -> Foreground {
        Foreground::Idle
    }

    /// The root the passive observer's probe reads for this session
    /// (ADR 0051): minted by the stream's adapter when the session starts.
    /// `None` for streams whose adapter has no [`ForegroundProbe`], and for
    /// a local PTY whose shell's processes are not this machine's to read
    /// (`wsl.exe`, an SSH client): an agent is never inferred from those.
    fn probe_root(&self) -> Option<ProbeRoot> {
        None
    }
}

// Passive agent observation (ADR 0051, issue #1044). The observer finds agent
// CLIs started by hand in ordinary shells. The adapter below reads process
// state; `crate::observer` turns its reads into runs and publishes them.
//
// Who owns each part of a run's binding:
//
// | Part | Owner | Lives for |
// |---|---|---|
// | Host ([`HostRef`]) | The session's connection layer | The session |
// | Connection or server instance ([`ConnectionInstance`]) | The connection layer, or the server that holds the panes | One connection or server process |
// | Session ([`tauminus_domain::SessionId`]) | `SessionManager` | The session; never reused |
// | Stable pane ([`StablePane`]), where the transport has one | The transport's adapter | The pane, across reattaches |
// | Root ([`ProbeRoot`]: the shell the PTY started) | The stream's adapter mints it ([`Terminator::probe_root`]); only its probe resolves it | The session |
// | Verified start identity (a [`ProcessIdentity`]) | The [`ForegroundProbe`] adapter, which checks lineage, start time and executable | One run |
// | Run generation ([`RunGeneration`]) | The observer (`ObservationHub`) | One epoch of a pane binding |
//
// A run is never joined by label, title, working folder or process id alone.

/// An agent CLI's identifier as the observer reports it, such as
/// `claude-code` or `codex`. Opaque here: the product catalog (#1056) owns
/// the list and its meaning. An adapter makes one only from the catalog id
/// of the product it verified, never from a process name, an argument or
/// anything else it read; until the catalog exists, the ids the PTY already
/// recognizes (`ForegroundAgent`). The shape check is a second line, not
/// the rule: 1 to [`CliId::MAX_LEN`] bytes of lowercase ASCII letters,
/// digits and single inner hyphens, starting with a letter, which keeps out
/// paths, command lines, `KEY=value` pairs and text, but not every short
/// lowercase word.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CliId(Box<str>);

impl CliId {
    pub const MAX_LEN: usize = 32;

    /// The id, or `None` when `id` does not have an id's shape. O(n).
    pub fn new(id: &str) -> Option<Self> {
        let bytes = id.as_bytes();
        let shaped = (1..=Self::MAX_LEN).contains(&bytes.len())
            && bytes[0].is_ascii_lowercase()
            && bytes[bytes.len() - 1] != b'-'
            && bytes
                .iter()
                .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !id.contains("--");
        shaped.then(|| Self(id.into()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A process as the adapter verified it: its id and its start time, which
/// together survive process-id reuse. It stays inside the observer and its
/// adapter: it has no serializer, and its `Debug` shows neither number, so no
/// log, IPC message or telemetry event carries a PID.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProcessIdentity {
    pid: u32,
    started: u64,
}

impl ProcessIdentity {
    /// `started` is the adapter's start time for the process, in whatever
    /// unit its platform reports (a Windows creation `FILETIME`, Linux
    /// start ticks): only equality matters.
    pub const fn new(pid: u32, started: u64) -> Self {
        Self { pid, started }
    }

    /// For the adapter that verified it.
    pub const fn pid(self) -> u32 {
        self.pid
    }

    /// For the adapter that verified it.
    pub const fn started(self) -> u64 {
        self.started
    }
}

impl fmt::Debug for ProcessIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProcessIdentity(..)")
    }
}

/// The observer's epoch for one pane binding. The observer allocates a new
/// one, above every earlier one, on reset, rebind, run replacement and end.
/// Every read, timer, exit callback and activity report carries the
/// generation it was issued under, and the observer drops it once the pane
/// has a newer one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RunGeneration(u64);

impl RunGeneration {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// The connection or server process a session belongs to. A reconnect that
/// reaches a new server gets a new one, so a process id or pane number from
/// the old server never matches the new.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConnectionInstance(u64);

impl ConnectionInstance {
    /// The local machine's PTYs, for the life of this app process.
    pub const LOCAL: Self = Self(0);

    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// A pane identity that survives a reattach, where the transport has one (a
/// transport's own pane id). Plain PTY sessions have none, so a run never
/// survives a rebind between two of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StablePane(u64);

impl StablePane {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// An adapter's handle to the root of one session's process tree, the shell
/// its PTY started. The stream's adapter mints it when the session starts
/// ([`Terminator::probe_root`]) and only the same adapter's
/// [`ForegroundProbe`] resolves it, to whatever its platform needs: a
/// verified shell identity and its descendants on Windows, the PTY's
/// foreground process group on Linux. A registry key, not a process id: the
/// number means nothing outside the adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ProbeRoot(u64);

impl ProbeRoot {
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Where one pane is observed: the key of a run's binding, without the
/// generation, which the observer adds.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PaneBinding {
    pub host: HostRef,
    pub instance: ConnectionInstance,
    pub session: tauminus_domain::SessionId,
    pub pane: Option<StablePane>,
}

/// Whether a backend can observe agent runs at all. Constant for a probe's
/// life, and separate from any read: a transient
/// [`ForegroundRead::Unavailable`] or [`ForegroundRead::Failed`] never makes
/// a backend unsupported, and an unsupported backend never yields a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ObserverCapability {
    Supported,
    Unsupported(UnsupportedReason),
}

/// Why a backend cannot observe runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum UnsupportedReason {
    /// The composition switch selects the legacy foreground path. Only the
    /// observer reports this; an adapter reports `Platform` or `Remote`.
    Disabled,
    /// This operating system has no native adapter yet.
    Platform,
    /// The session's processes are not this machine's process tree to read:
    /// its transport offers no trustworthy process identity (SSH, Telnet,
    /// serial, Mosh, a WSL shell, until a host-bound capability exists), so
    /// its stream has no probe root. Also for a local serial line or a WSL
    /// shell: "remote" from this machine's process tree, not a remote host.
    Remote,
}

/// One read of one root, in five states the observer treats differently.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForegroundRead {
    /// Nothing runs in front of the root and no job in the root's session is
    /// stopped: the shell waits at its prompt. A verified end of the run the
    /// pane had, if any. A prompt with a stopped job is
    /// [`Unavailable::Suspended`] instead, since the stopped process lives.
    NoForeground,
    /// Something runs in front of the root that is no agent CLI the adapter
    /// verified: another program, a helper, a one-shot command, a generic
    /// interpreter, an ambiguous background job or a same-name executable.
    /// Never ends a run: an agent's own tools run in front of it. Only
    /// `NoForeground`, a verified exit or a candidate with another identity
    /// does.
    OtherProcess,
    /// An agent CLI runs in front of the root with a verified identity. Only
    /// a candidate: the observer binds a run under its own confirmation rule.
    Candidate(Candidate),
    /// The adapter could not look this time, for an expected reason.
    /// Transient: the observer keeps the run it had, marked stale, and
    /// retries. Never an exit.
    Unavailable(Unavailable),
    /// The adapter's system call failed. Transient as well, handled as
    /// `Unavailable`, and counted as an error.
    Failed(ReadFailure),
}

/// A verified agent CLI in front of a root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub cli: CliId,
    pub process: ProcessIdentity,
}

/// Why a read could not look. Carries no system text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Unavailable {
    /// The system refused access to a process in the root's tree.
    AccessDenied,
    /// The adapter does not know the root: the shell is still starting, or
    /// its session ended.
    RootUnknown,
    /// The connection to the host is down. Not an exit.
    Disconnected,
    /// The host or session is suspended, or a job in the root's session is
    /// stopped: on Linux or macOS, Ctrl+Z returns the shell to its prompt
    /// while the agent process stays alive. Not an exit: the run stays,
    /// stale, and keeps its observation id when `fg` brings the same process
    /// back. Its exit wait still reports a real exit.
    Suspended,
}

/// Which system call failed. Carries no system text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReadFailure {
    /// The process list could not be taken.
    Snapshot,
    /// A process's identity could not be queried.
    Identity,
}

/// Runs once when a verified process exits, on a thread of the adapter's.
/// It must not block or take a lock: it only signals the observer without
/// waiting, and the observer then applies the exit in its own task. Anything
/// more can deadlock against [`ExitWatch`]'s drop. The signal is never lost,
/// since the wait fires once and nothing polls an idle prompt: the callback
/// sets its watch's own flag and wakes the observer (an atomic and a
/// `Notify`), and the observer collects every set flag. A bounded queue
/// whose `try_send` can fail is not enough.
pub type ExitCallback = Box<dyn FnOnce() + Send + 'static>;

/// A registered exit wait. Dropping it unregisters the wait and returns only
/// once no callback can run any more, a callback already running included
/// (Windows `UnregisterWaitEx` with `INVALID_HANDLE_VALUE`). The observer
/// drops it on reset, rebind, run replacement and end, and the adapter closes
/// the process handle only after that.
///
/// So the drop can wait, the observer never drops a watch inside an
/// `ObservationHub::batch`, while holding a lock a callback could need, or
/// from inside its own callback.
pub trait ExitWatch: Send + 'static {}

/// Why an exit wait could not be registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ExitWatchError {
    /// The process is no longer the verified one: it exited, or its id now
    /// names another process. A verified end of the run.
    Gone,
    /// As [`ForegroundRead::Unavailable`]: the run stays, marked stale.
    Unavailable(Unavailable),
    /// As [`ForegroundRead::Failed`]: the run stays, marked stale.
    Failed(ReadFailure),
}

/// Reads which agent CLI runs in front of PTY roots, and waits for verified
/// exits. One per backend (the local machine; later a host-bound helper).
/// Implementations: the native adapters in `tauminus-pty` (#1045 and
/// #1051 to #1055), and the fake in `crate::observer::fake`.
pub trait ForegroundProbe: Send + Sync + 'static {
    /// Constant for the probe's life.
    fn capability(&self) -> ObserverCapability;

    /// Reads every root in one pass: one process list for the whole batch
    /// (one Toolhelp snapshot and parent index on Windows). Returns exactly
    /// one read per root, in the order of `roots`; a root this adapter did
    /// not mint, or whose session ended, reads as
    /// [`Unavailable::RootUnknown`]. Blocking: the observer calls it off the
    /// async workers and never from the terminal pump.
    ///
    /// The observer merges the probes of every pane that fall due close
    /// together into one call per backend, with at most one call in flight,
    /// and applies reads in the order it issued them. So panes that get
    /// evidence together cost one pass, and within one generation no read
    /// is ever older than the last one applied.
    fn read(&self, roots: &[ProbeRoot]) -> Vec<ForegroundRead>;

    /// Calls `exited` once when `process` exits, from any thread, unless the
    /// returned watch is dropped first. Registering for a process that is
    /// already gone returns [`ExitWatchError::Gone`] and never calls `exited`.
    ///
    /// # Errors
    /// [`ExitWatchError`] when no wait could be registered.
    fn watch_exit(
        &self,
        process: ProcessIdentity,
        exited: ExitCallback,
    ) -> Result<Box<dyn ExitWatch>, ExitWatchError>;
}

/// One interactive byte stream: a local shell on a PTY, or a shell channel on
/// an SSH connection.
pub struct TerminalStream {
    pub input: mpsc::Sender<TerminalInput>,
    pub events: mpsc::Receiver<TerminalEvent>,
    pub terminator: Box<dyn Terminator>,
}

impl fmt::Debug for TerminalStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TerminalStream")
            .field("input", &self.input)
            .field("events", &self.events)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Error)]
pub enum LaunchError {
    #[error("could not open shell folder {}: {source}", path.display())]
    FolderUnavailable {
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to start {program}: {source}")]
    Spawn {
        program: String,
        #[source]
        source: std::io::Error,
    },
    #[error(transparent)]
    Io(#[from] std::io::Error),
}

/// Starts local shells.
pub trait PtyLauncher: Send + Sync + 'static {
    fn launch(&self, shell: &LocalShell, size: TerminalSize)
    -> Result<TerminalStream, LaunchError>;
}

/// A shell This computer offers a new terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundShell {
    /// Where it is, absolute.
    pub path: String,
    /// The name a user knows it by, such as `zsh` or `pwsh`.
    pub name: String,
    /// The shell a terminal starts when none is picked.
    pub default: bool,
    /// What it is started with, to start as the default shell does (a
    /// login shell on Unix).
    pub args: Vec<String>,
}

/// Finds the shells This computer has. Nothing is run to find them.
pub trait ShellFinder: Send + Sync + 'static {
    /// The default shell first, then the others, each once.
    fn shells(&self) -> Vec<FoundShell>;

    /// Reports each verified shell as it becomes available, the default first.
    fn visit_shells(&self, found: &mut dyn FnMut(FoundShell)) {
        self.shells().into_iter().for_each(found);
    }
}

/// The view closed its end of the output stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("output sink closed")]
pub struct SinkClosed;

/// Where a session's output goes, usually an IPC channel to the terminal view.
pub trait OutputSink: Send + Sync + 'static {
    fn send_output(&self, batch: Vec<u8>) -> Result<(), SinkClosed>;
    fn send_exit(&self, code: Option<u32>);
    /// The connection was lost; the view may connect again.
    fn send_lost(&self) {
        self.send_exit(None);
    }
    /// The session's first screen is complete in the output sent before
    /// this. A view that does not tell screens apart ignores it.
    fn send_drawn(&self) {}
    /// Apply only after parsing preceding bytes, before the following bytes.
    fn send_grid(&self, _size: TerminalSize) {}
    /// The view has missed screen changes. The underlying process is still live.
    fn send_screen(&self, _snapshot: crate::ScreenSnapshot) -> bool {
        false
    }
    fn send_gap(&self) {
        self.send_lost();
    }
}

/// A future the adapter returns from an object-safe trait. SSH connects and
/// prompts happen once per session, so the box costs nothing that matters.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The newest published release of a package, read from its public registry
/// (spec 22.3). Asked only when the user checks a host's dependencies, for every
/// agent CLI at once, so the request does not tell which ones the host has.
/// `Err` is a short reason for the user, without a URL.
pub trait ReleaseRegistry: Send + Sync {
    fn latest<'a>(
        &'a self,
        package: &'a tauminus_domain::agent_release::CliPackage,
    ) -> BoxFuture<'a, Result<String, String>>;
}

/// A string that is wiped from memory when dropped: passwords, passphrases,
/// one-time codes.
pub type Secret = Zeroizing<String>;

/// One field of a keyboard-interactive challenge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChallengeField {
    pub text: String,
    /// False for secrets such as passwords and one-time codes.
    pub echo: bool,
}

/// Something only the user can decide or supply during a connect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Prompt {
    /// Nothing about the server's key is on record. `certificate_expected`
    /// warns that a `@cert-authority` covers the host but it presented no
    /// certificate that checks out, as an interceptor would.
    UnknownHostKey {
        host: String,
        port: u16,
        algorithm: String,
        fingerprint: String,
        certificate_expected: bool,
    },
    Password {
        endpoint: String,
    },
    Passphrase {
        key_path: String,
    },
    /// The PIN of the FIDO2 security key the key file names.
    SecurityKeyPin {
        key_path: String,
    },
    /// Touch the FIDO2 security key: the key, not the user, ends this one,
    /// so it is withdrawn once the key answers; the user can only cancel.
    SecurityKeyTouch {
        key_path: String,
    },
    KeyboardInteractive {
        endpoint: String,
        name: String,
        instructions: String,
        fields: Vec<ChallengeField>,
    },
}

#[derive(Debug)]
pub enum Answer {
    /// Trust the host key; `remember` records it in Tauminus's `known_hosts`.
    TrustHostKey {
        remember: bool,
    },
    Secret(Secret),
    Responses(Vec<Secret>),
    /// The user declined, closed the dialog, or did not answer in time.
    Cancel,
}

/// Asks the user. Implementations must answer `Cancel` rather than wait
/// forever. Dropping the future withdraws the question: the user no
/// longer sees it.
pub trait Prompter: Send + Sync + 'static {
    fn ask(&self, prompt: Prompt) -> BoxFuture<'_, Answer>;

    /// Whether an operation that requires a user action, such as a
    /// security-key touch, can start alongside its prompt.
    fn allows_interaction(&self) -> bool {
        true
    }
}

/// The methods an `AuthFailed` tried, or that none could be.
fn tried_text(tried: &[String]) -> String {
    if tried.is_empty() {
        "with nothing to offer: no key, agent key or password the server takes".to_owned()
    } else {
        format!("after trying {}", tried.join(", "))
    }
}

/// Why an SSH session could not start. Each variant says enough for the UI
/// to explain the cause and suggest a fix.
#[derive(Debug, Error)]
pub enum ConnectError {
    #[error("could not resolve {host}")]
    Resolve { host: String },
    #[error("{host}:{port} refused the connection")]
    Refused { host: String, port: u16 },
    #[error("{host}:{port} did not answer within {seconds} s")]
    Timeout {
        host: String,
        port: u16,
        seconds: u64,
    },
    #[error("proxy failed: {0}")]
    Proxy(String),
    #[error("the saved host is disabled")]
    HostDisabled,
    #[error("the saved login changed during sign-in")]
    LoginChanged,
    #[error(
        "the host key for {host}:{port} has changed: the server presented {fingerprint}, \
         which does not match {recorded}; this can mean someone is intercepting the connection"
    )]
    HostKeyChanged {
        host: String,
        port: u16,
        /// The presented key's SHA256 fingerprint.
        fingerprint: String,
        /// The saved line it does not match, as `file:line`.
        recorded: String,
        /// What the user compares before deciding.
        detail: Box<ChangedKey>,
    },
    #[error("the host key for {host}:{port} is revoked ({recorded})")]
    HostKeyRevoked {
        host: String,
        port: u16,
        recorded: String,
    },
    #[error("the host key for {host}:{port} was not trusted")]
    HostKeyRejected { host: String, port: u16 },
    #[error("authentication to {endpoint} failed {}", tried_text(tried))]
    AuthFailed {
        endpoint: String,
        tried: Vec<String>,
    },
    #[error("cancelled")]
    Cancelled,
    #[error("The saved working directory {0}.")]
    FolderUnavailable(&'static str),
    #[error("SSH protocol error: {0}")]
    Protocol(String),
    /// Signed in, and the server cannot do what was asked: OpenSSH for
    /// Windows has no POSIX `sh` to run a script. Trying again does the
    /// same, so the view offers no retry for that host.
    #[error("{0}")]
    Unsupported(&'static str),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A password manager held a secret this sign-in needed, and did
    /// not give it.
    #[error(transparent)]
    Secret(#[from] crate::vault::SecretError),
}

/// How a script run with [`SshConnector::run_script`] ended.
#[derive(Clone, PartialEq, Eq)]
pub struct ScriptOutcome {
    /// `None` when the server sent no exit status.
    pub status: Option<u32>,
    /// Standard output and error, at most 64 KiB.
    pub output: String,
    /// The address the host was reached at, when straight over TCP.
    pub peer: Option<std::net::IpAddr>,
}

impl fmt::Debug for ScriptOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The output may hold a secret, as Mosh's session key.
        f.debug_struct("ScriptOutcome")
            .field("status", &self.status)
            .field("output_bytes", &self.output.len())
            .field("peer", &self.peer)
            .finish()
    }
}

/// How a running forward is doing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ForwardStatus {
    /// Connections it carries now.
    pub open: usize,
    /// Connections it has carried since it started.
    pub total: u64,
    /// Of those, how many were reset because their client fell too far
    /// behind or stopped reading.
    pub resets: u64,
    /// Why it stopped on its own, such as the connection dropping. `None`
    /// while it runs.
    pub ended: Option<String>,
}

/// One attempt to reach the service behind a local rule, over the rule's
/// own connection: it opens a channel to the destination and closes it,
/// sending no byte. The use case bounds it with a time limit.
#[derive(Clone)]
pub struct ServiceProbe(Arc<dyn Fn() -> BoxFuture<'static, Result<(), String>> + Send + Sync>);

impl ServiceProbe {
    pub fn new(
        probe: impl Fn() -> BoxFuture<'static, Result<(), String>> + Send + Sync + 'static,
    ) -> Self {
        Self(Arc::new(probe))
    }

    /// Runs one attempt. `Err` carries why the service did not answer.
    pub fn run(&self) -> BoxFuture<'static, Result<(), String>> {
        (self.0)()
    }
}

impl fmt::Debug for ServiceProbe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ServiceProbe")
    }
}

/// A running forward. Dropping it stops the listener and closes every
/// connection it carries.
#[derive(Debug)]
pub struct ForwardHandle {
    port: u16,
    status: watch::Receiver<ForwardStatus>,
    stop: watch::Sender<()>,
    finished: watch::Receiver<()>,
    probe: Option<ServiceProbe>,
    preview: Option<PreviewStarter>,
}

impl ForwardHandle {
    /// `stop` is dropped with the handle, which the adapter's tasks watch.
    /// The senders of `finished` live in the tasks that hold the listener
    /// (or, for a remote rule, until the server cancelled it), so it closes
    /// once the port is free again.
    pub fn new(
        port: u16,
        status: watch::Receiver<ForwardStatus>,
        stop: watch::Sender<()>,
        finished: watch::Receiver<()>,
    ) -> Self {
        Self {
            port,
            status,
            stop,
            finished,
            probe: None,
            preview: None,
        }
    }

    /// Adds the way to ask whether the rule's destination answers, for a
    /// local rule. Other kinds have none from the connection: a remote
    /// rule is probed from this machine, a dynamic one has no destination.
    #[must_use]
    pub fn with_probe(mut self, probe: ServiceProbe) -> Self {
        self.probe = Some(probe);
        self
    }

    pub fn probe(&self) -> Option<ServiceProbe> {
        self.probe.clone()
    }

    /// Adds the way to open a preview listener for the rule's destination
    /// over its connection, for a local rule (ADR 0046).
    #[must_use]
    pub fn with_preview(mut self, preview: PreviewStarter) -> Self {
        self.preview = Some(preview);
        self
    }

    pub fn preview(&self) -> Option<PreviewStarter> {
        self.preview.clone()
    }

    /// Stops the forward and waits, at most `limit`, until its port is
    /// free, so the same rule can listen there again at once.
    pub async fn stop(self, limit: std::time::Duration) {
        let Self {
            stop, mut finished, ..
        } = self;
        drop(stop);
        let _ =
            tokio::time::timeout(limit, async { while finished.changed().await.is_ok() {} }).await;
    }

    /// The port listening: the rule's, or the one the OS or the server
    /// picked when the rule asked for 0.
    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn status(&self) -> ForwardStatus {
        self.status.borrow().clone()
    }

    /// A receiver that sees every change, for the view.
    pub fn watch(&self) -> watch::Receiver<ForwardStatus> {
        self.status.clone()
    }
}

#[derive(Debug, Error)]
pub enum TunnelError {
    #[error("could not listen on {address}: {source}")]
    Bind {
        address: String,
        #[source]
        source: std::io::Error,
    },
    /// Another listener holds the port, still after the adapter's retries.
    #[error("port {port} on {address} is in use")]
    PortInUse { address: String, port: u16 },
    /// This account may not listen there, as on a port below 1024.
    #[error("no permission to listen on {address}")]
    BindPermission { address: String },
    /// The server's refusal of a remote rule.
    #[error("the server refused to listen on {0}")]
    Denied(String),
    #[error("the connection is closed")]
    Closed,
}

/// What this machine's network stack and process table can tell about the
/// ports a rule listens on, and the one connect a remote rule's probe makes.
pub trait LocalPorts: Send + Sync {
    /// The process that listens on `address` and `port` here, once per
    /// conflict. A listener on another address of the same port is not an
    /// owner, but a wildcard listener of the address's family is. `None`
    /// when the OS does not say, as for a process of another user. The
    /// adapter bounds the lookup at 2 s and cleans the name.
    fn owner(&self, address: std::net::IpAddr, port: u16) -> BoxFuture<'_, Option<ProcessName>>;

    /// Whether `port` can be bound on `address` now: a bind that is closed
    /// at once. Not a reservation.
    fn is_free(&self, address: BindAddress, port: u16) -> bool;

    /// One TCP connect to `to` from this machine, closed at once with no
    /// byte sent. The use case bounds it with a time limit.
    fn connect<'a>(&'a self, to: &'a Destination) -> BoxFuture<'a, Result<(), String>>;
}

/// Wall-clock time, so a test controls what a state says it happened at.
pub trait Clock: Send + Sync {
    /// Unix milliseconds.
    fn unix_ms(&self) -> u64;
}

/// The system clock.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn unix_ms(&self) -> u64 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }
}

/// The raw output and exit of a non-interactive command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecEvent {
    Stdout(Vec<u8>),
    Stderr(Vec<u8>),
    Exited { code: Option<u32> },
    Lost,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecCloseState {
    Open,
    CloseRequested,
    PeerClosed,
    /// The channel closed after complete atomic stdin may have been admitted.
    PeerClosedAfterInput,
    Unresolved,
}

impl ExecCloseState {
    #[must_use]
    pub const fn is_peer_closed(self) -> bool {
        matches!(self, Self::PeerClosed | Self::PeerClosedAfterInput)
    }
}

pub struct ExecChannelStream {
    pub events: mpsc::Receiver<ExecEvent>,
    pub closed: watch::Receiver<ExecCloseState>,
    pub terminator: Box<dyn Terminator>,
}

impl fmt::Debug for ExecChannelStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecChannelStream")
            .field("events", &self.events)
            .finish_non_exhaustive()
    }
}

impl ExecChannelStream {
    #[must_use]
    pub fn from_terminal(stream: TerminalStream, stdin: Option<Vec<u8>>) -> Self {
        struct Closing {
            inner: Box<dyn Terminator>,
            state: watch::Sender<ExecCloseState>,
        }
        impl Terminator for Closing {
            fn terminate(&self) {
                self.request_close();
                self.inner.terminate();
            }

            fn kill(&self) {
                self.request_close();
                self.inner.kill();
            }
        }
        impl Closing {
            fn request_close(&self) {
                self.state.send_if_modified(|state| {
                    if *state != ExecCloseState::Open {
                        return false;
                    }
                    *state = ExecCloseState::CloseRequested;
                    true
                });
            }
        }
        let TerminalStream {
            input,
            mut events,
            terminator,
        } = stream;
        let (tx, rx) = mpsc::channel(4);
        let (closed_tx, closed) = watch::channel(ExecCloseState::Open);
        let terminator = Box::new(Closing {
            inner: terminator,
            state: closed_tx.clone(),
        });
        tokio::spawn(async move {
            if let Some(bytes) = stdin
                && input.send(TerminalInput::Data(bytes)).await.is_err()
            {
                closed_tx.send_replace(ExecCloseState::Unresolved);
                let _ = tx.send(ExecEvent::Lost).await;
            }
            drop(input);
            let mut ended = false;
            while let Some(event) = events.recv().await {
                let event = match event {
                    TerminalEvent::Output(bytes) => ExecEvent::Stdout(bytes),
                    TerminalEvent::Exited { code } => ExecEvent::Exited { code },
                    TerminalEvent::Closed => break,
                    TerminalEvent::Lost => ExecEvent::Lost,
                    TerminalEvent::Drawn | TerminalEvent::Resized(_) => continue,
                };
                ended |= matches!(event, ExecEvent::Exited { .. } | ExecEvent::Lost);
                let _ = tx.send(event).await;
            }
            closed_tx.send_replace(if ended {
                ExecCloseState::PeerClosed
            } else {
                ExecCloseState::Unresolved
            });
        });
        Self {
            events: rx,
            terminator,
            closed,
        }
    }
}

/// A session channel the server confirmed, with no command sent yet.
pub trait ControlChannel: Send + 'static {
    /// Queues `command` on the channel. This can wait (the connection's send
    /// queue may be full), and dropping the future before it finishes sends
    /// nothing; the channel stays the caller's to [`close`](Self::close).
    fn exec(&self, command: String) -> BoxFuture<'_, Result<(), ConnectError>>;

    /// After `exec` succeeded: the stream of the command's output.
    fn stream(self: Box<Self>) -> TerminalStream;

    /// Adapters with native exec channels override this to preserve raw
    /// bytes, separate stderr, and send an explicit EOF after stdin.
    fn exec_stream(
        self: Box<Self>,
        stdin: Option<Vec<u8>>,
        _atomic_stdin: bool,
    ) -> ExecChannelStream {
        ExecChannelStream::from_terminal(self.stream(), stdin)
    }

    /// Ends the channel.
    fn close(self: Box<Self>) -> BoxFuture<'static, ()>;
}

/// Transport controls used by the saved-host link. Closing this transport
/// invalidates every lease of it without affecting separate shell logins.
pub trait SshLink: Send + Sync {
    fn idle_for(&self) -> std::time::Duration;
    fn ping(&self) -> BoxFuture<'_, bool>;
    fn disconnect(&self);
}

/// Converts only terminal payloads. An output decoder retains incomplete
/// characters between chunks and flushes them when `last` is true.
pub trait TerminalCodec: Send + 'static {
    fn decode(&mut self, bytes: &[u8], last: bool) -> Vec<u8>;
    fn encode(&self, text: &str) -> Vec<u8>;
}

/// One login to a host, shared by the shell, SFTP, and forwards that use
/// it. It closes when the last of them drops it.
pub trait SshConnection: Send + Sync + 'static {
    /// An independent codec for one direction of a framed terminal.
    fn terminal_codec(
        &self,
        _encoding: tauminus_domain::Encoding,
    ) -> Result<Box<dyn TerminalCodec>, ConnectError> {
        Err(ConnectError::Protocol(
            "framed terminal conversion unavailable".into(),
        ))
    }

    fn link(&self) -> Option<&dyn SshLink> {
        None
    }

    /// Opens a shell with a PTY. Agent forwarding is decided when the
    /// connection is made, not here.
    fn open_shell<'a>(
        &'a self,
        size: TerminalSize,
        options: &'a SessionOptions,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>>;

    /// Opens a PTY and admits its agent exec under the current host policy.
    /// No agent forwarding or saved shell environment is requested.
    fn open_agent_pty<'a>(
        &'a self,
        _size: TerminalSize,
        _command: &'a str,
        _fence: &'a AdmissionFence,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
        Box::pin(async { Err(ConnectError::Protocol("agent PTYs are unavailable".into())) })
    }

    fn start_forward<'a>(
        &'a self,
        forward: &'a Forward,
    ) -> BoxFuture<'a, Result<ForwardHandle, TunnelError>>;

    /// Runs `command` on a channel with no PTY, its bytes passed as they
    /// are: a tmux control client (`tauminus_domain::TmuxCommand`).
    fn open_control<'a>(
        &'a self,
        command: &'a str,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>>;

    /// Opens a machine-readable command channel. Drains SSH extended data without
    /// mixing server diagnostics into stdout.
    fn open_stdout_control<'a>(
        &'a self,
        _command: &'a str,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
        Box::pin(async {
            Err(ConnectError::Protocol(
                "stdout-only SSH channels unavailable".into(),
            ))
        })
    }

    /// Opens a session channel and runs nothing on it. The caller then
    /// queues a command with [`ControlChannel::exec`] or ends the channel with [`ControlChannel::close`]: the
    /// split lets a caller that gave up while the server was confirming the
    /// channel end it without a command ever starting. A connection that
    /// cannot split the two answers [`ConnectError::Cancelled`].
    fn open_session(&self) -> BoxFuture<'_, Result<Box<dyn ControlChannel>, ConnectError>> {
        Box::pin(async { Err(ConnectError::Cancelled) })
    }

    /// Like `open_session`, but a detached worker may retry only while the caller waits.
    fn open_session_while<'a>(
        &'a self,
        _waiting: &'a (dyn Fn() -> bool + Sync),
    ) -> BoxFuture<'a, Result<Box<dyn ControlChannel>, ConnectError>> {
        self.open_session()
    }

    /// Opens a byte stream to an existing Unix socket on the SSH server.
    fn open_streamlocal<'a>(
        &'a self,
        _path: &'a str,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
        Box::pin(async {
            Err(ConnectError::Protocol(
                "SSH Unix socket forwarding is unavailable".into(),
            ))
        })
    }

    /// Starts the SFTP subsystem on a channel of its own.
    fn open_sftp(&self) -> BoxFuture<'_, Result<Arc<dyn SftpPort>, ConnectError>>;

    /// Like `open_sftp`, with the original caller's interest in another attempt.
    fn open_sftp_while<'a>(
        &'a self,
        _waiting: &'a (dyn Fn() -> bool + Sync),
    ) -> BoxFuture<'a, Result<Arc<dyn SftpPort>, ConnectError>> {
        self.open_sftp()
    }

    /// Starts an SFTP session for project file browsing and editing (ADR 0010, ADR 0041).
    fn open_project_fs(&self) -> BoxFuture<'_, Result<Arc<dyn ProjectFs>, ConnectError>> {
        Box::pin(async {
            Err(ConnectError::Protocol(
                "project files are not supported on this connection".into(),
            ))
        })
    }

    /// As [`Self::open_project_fs`], with every request of the session that
    /// changes the host (a folder or file made, a write, a mode set, a rename, a
    /// removal) sent under `fence` ([`submit`]). Removing the session's own
    /// staged file after a failure is not fenced: it takes back what the session
    /// wrote.
    fn open_fenced_project_fs(
        &self,
        _fence: Arc<dyn QueueFence>,
    ) -> BoxFuture<'_, Result<Arc<dyn ProjectFs>, ConnectError>> {
        Box::pin(async {
            Err(ConnectError::Protocol(
                "fenced project files are not supported on this connection".into(),
            ))
        })
    }

    /// False once the session has ended.
    fn is_open(&self) -> bool;

    /// Resolves when the session ends, at once if it already has.
    fn closed(&self) -> BoxFuture<'_, ()>;
}

/// Opens SSH shell sessions.
pub trait SshConnector: Send + Sync + 'static {
    /// Signs in on every hop and returns the connection, with agent
    /// forwarding served on it when `forward_agent` is set.
    fn connection<'a>(
        &'a self,
        target: &'a SshTarget,
        prompter: Arc<dyn Prompter>,
        credentials: Arc<Credentials>,
        forward_agent: bool,
    ) -> BoxFuture<'a, Result<Arc<dyn SshConnection>, ConnectError>>;

    /// Connects with `credentials` from a vault identity, used on the last
    /// hop before any key file or prompt, and opens a shell on a connection
    /// of its own.
    fn connect_with<'a>(
        &'a self,
        target: &'a SshTarget,
        size: TerminalSize,
        prompter: Arc<dyn Prompter>,
        credentials: Arc<Credentials>,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
        Box::pin(async move {
            let connection = self
                .connection(target, prompter, credentials, target.session.forward_agent)
                .await?;
            connection.open_shell(size, &target.session).await
        })
    }

    /// Runs `script` with `sh -s` on the target, without a PTY or agent
    /// forwarding, signing in as a connect would. A target known to have
    /// no POSIX `sh`, as OpenSSH for Windows, is refused before it runs.
    fn run_script<'a>(
        &'a self,
        target: &'a SshTarget,
        prompter: Arc<dyn Prompter>,
        credentials: Arc<Credentials>,
        script: &'a str,
    ) -> BoxFuture<'a, Result<ScriptOutcome, ConnectError>>;

    /// Signs in once and closes the connection, for a host the user is
    /// adding (spec 4.1-R5). A changed host key fails as in any connect,
    /// unless `replace` names that host and the exact key presented: then
    /// the saved key is replaced, when it is
    /// [`replaceable`](ConnectError::HostKeyChanged), and the sign-in goes on.
    /// A connector that cannot replace keys refuses a `replace`.
    fn probe<'a>(
        &'a self,
        target: &'a SshTarget,
        prompter: Arc<dyn Prompter>,
        credentials: Arc<Credentials>,
        replace: Option<&'a KeyReplacement>,
    ) -> BoxFuture<'a, Result<(), ConnectError>> {
        Box::pin(async move {
            if replace.is_some() {
                return Err(ConnectError::Cancelled);
            }
            self.connection(target, prompter, credentials, false)
                .await
                .map(drop)
        })
    }

    /// Connects with no identity.
    fn connect<'a>(
        &'a self,
        target: &'a SshTarget,
        size: TerminalSize,
        prompter: Arc<dyn Prompter>,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>> {
        self.connect_with(target, size, prompter, Arc::default())
    }
}

/// The two keys of a changed host key, for the user to compare (spec
/// 4.2-R5).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangedKey {
    /// The presented key's type.
    pub algorithm: String,
    /// The saved key's type and SHA256 fingerprint.
    pub saved_algorithm: String,
    pub saved_fingerprint: String,
    /// Every saved line for the host is one Tauminus wrote for it alone, so
    /// [`SshConnector::probe`] may replace them. A line in `~/.ssh`, or one
    /// shared with other hosts, is never edited (ADR 0004).
    pub replaceable: bool,
    /// A line for the host in the file that holds the saved key also names
    /// other hosts, or is a pattern: removing the host's lines there, as
    /// `ssh-keygen -R` does, would unpin those hosts too.
    pub shared: bool,
}

/// The user's choice, after comparing the saved and the presented host key,
/// to replace the saved one: it holds only for this key on this host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyReplacement {
    pub host: String,
    pub port: u16,
    /// The SHA256 fingerprint the user was shown, as `SHA256:…`.
    pub fingerprint: String,
}

/// Why a saved file (hosts, snippets, settings) could not be read or written.
#[derive(Debug, Error)]
pub enum StoreError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// The file exists but is not one this version understands; the text
    /// names the file.
    #[error("the saved file is unreadable: {0}")]
    Corrupt(String),
    /// Someone else, such as another Tauminus window, changed the file since
    /// it was read. Nothing was written.
    #[error("the saved data changed in another window and was reloaded; try again")]
    Conflict,
}

/// The system's serial ports: what is attached, and a session on one.
pub trait SerialPorts: Send + Sync + 'static {
    /// Ports the system lists now. Blocking; at most a few hundred.
    fn list(&self) -> Vec<tauminus_domain::SerialPortInfo>;
    /// Opens a port with its line settings. Blocking.
    fn open(
        &self,
        settings: &tauminus_domain::SerialSettings,
    ) -> Result<TerminalStream, LaunchError>;
}

/// Opens Telnet sessions: a TCP connection and the Telnet protocol over
/// it, converting the host's character set.
pub trait TelnetConnector: Send + Sync + 'static {
    fn connect<'a>(
        &'a self,
        target: &'a tauminus_domain::TelnetTarget,
        size: TerminalSize,
    ) -> BoxFuture<'a, Result<TerminalStream, ConnectError>>;
}

/// Hears a session's output as the view gets it, and its size changes; for
/// recording. Called on the session's pump: it must never wait.
pub trait OutputTap: Send + Sync + 'static {
    fn output(&self, bytes: &[u8]);
    fn resize(&self, size: TerminalSize);
    /// The session ended, or the tap was taken off.
    fn end(&self);
    /// The agent CLI the pane runs (its id) became known, or changed, while
    /// the tap is on: a screen model reads the pane with that agent's rules
    /// from now on and keeps what it has seen. Never waits. Taps that do not
    /// read an agent ignore it.
    fn set_agent(&self, _agent: &str) {}
}

/// A command's full output being written, sealed (ADR 0048). Every call
/// is on the outputs writer thread.
pub trait OutputFileSink: Send + 'static {
    /// Appends encoded records.
    fn write(&mut self, records: &[u8]) -> Result<(), String>;
    /// Makes what was written so far survive a crash.
    fn flush(&mut self) -> Result<(), String>;
    /// Seals the end. Dropped without it, the file reads as cut short.
    fn finish(self: Box<Self>) -> Result<(), String>;
}

/// One kept output on disk, as listed: no more than its name, size and
/// age, which are not secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutputFile {
    pub id: OutputId,
    pub bytes: u64,
    /// When it was last written, in milliseconds since the Unix epoch.
    pub modified_ms: i64,
}

/// Where commands' full outputs are kept, each sealed to the vault's
/// recordings key, so keeping works with the vault locked and reading
/// needs it open. Calls block on the disk: callers run them off the async
/// workers.
pub trait OutputFileStore: Send + Sync + 'static {
    /// A new, random id.
    fn new_id(&self) -> OutputId;
    /// Starts the file for `id`, sealed to `public`; refuses one that is
    /// there already.
    fn create(&self, id: &OutputId, public: &[u8; 32]) -> Result<Box<dyn OutputFileSink>, String>;
    /// Hands the records to `each`, piece by piece, until it returns
    /// `false`. `Ok(Some(false))`: the file ends early, as after a crash;
    /// `Ok(None)`: there is no file of `id`.
    fn read(
        &self,
        id: &OutputId,
        secret: &[u8; 32],
        each: &mut dyn FnMut(&[u8]) -> bool,
    ) -> Result<Option<bool>, String>;
    /// Removes the files of `ids` that are there; how many were. Tries
    /// them all before it reports a failure.
    fn delete(&self, ids: &[OutputId]) -> Result<usize, String>;
    /// Every file of an output in the folder. O(files).
    fn list(&self) -> Result<Vec<OutputFile>, String>;
    /// Which of `ids` have a file. O(ids), not O(files).
    fn present(&self, ids: &[OutputId]) -> Result<Vec<OutputId>, String>;
}

/// Keeps a headless screen per agent pane and turns what the pane shows
/// into evidence (ADR 0037): screen rules, and OSC 7501, OSC 9, OSC 777 and
/// BEL from the same bytes.
pub trait ScreenModel: Send + Sync + 'static {
    /// Starts watching one pane of `agent` on `host`, `size` large. The tap
    /// goes on the pane's session as [`crate::TapKind::Agent`]. Signals
    /// arrive on `signals` until the tap ends, the last handle to the tap
    /// is dropped, or the receiver is dropped.
    /// The tap never waits: when the model falls behind it drops output and
    /// sends [`PaneSignal::Gap`].
    fn watch(
        &self,
        host: &HostRef,
        agent: &str,
        size: TerminalSize,
        signals: mpsc::Sender<PaneSignal>,
    ) -> Arc<dyn OutputTap>;
}

/// What the screen model of one pane reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaneSignal {
    /// `rule` names the screen rule behind [`Evidence::Screen`], for
    /// Explain status; it is `None` for the other evidence.
    Evidence {
        evidence: Evidence,
        rule: Option<RuleRef>,
    },
    /// A blocked OSC 7501 report accompanied by the user's question. Its
    /// evidence is applied with the same precedence as a report without text.
    Question {
        evidence: Evidence,
        question: tauminus_domain::osc_status::AgentQuestion,
    },
    /// Output was dropped before the model read it. Screen evidence stops
    /// until the program redraws its whole screen; the state should be
    /// marked with a gap in the screen source.
    Gap,
}

/// The screen rule that matched, and the set it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleRef {
    pub agent: String,
    pub version: u32,
    pub rule: String,
    /// Only the matched text, with controls removed and at most 512 characters.
    pub evidence: String,
    /// The set is the host's override, not the built-in or updated one.
    pub overridden: bool,
}

/// Starts the local `mosh-client` toward a server the bootstrap started
/// on `host`, on a PTY of its own.
pub trait MoshClient: Send + Sync + 'static {
    /// Fails when no client can run here, before any sign-in.
    fn ready(&self) -> Result<(), LaunchError> {
        Ok(())
    }

    /// `address` is where SSH reached the host, which `mosh-server -s`
    /// listens on; a second lookup of the name could answer otherwise.
    fn launch<'a>(
        &'a self,
        address: std::net::IpAddr,
        connect: &'a tauminus_domain::MoshConnect,
        size: TerminalSize,
    ) -> BoxFuture<'a, Result<TerminalStream, LaunchError>>;
}

/// Only this timeout guarantees that the import cannot publish.
#[derive(Debug, thiserror::Error)]
#[error("the import deadline expired before publication")]
pub struct ImportExpired;

impl ImportExpired {
    pub fn error() -> std::io::Error {
        std::io::Error::new(std::io::ErrorKind::TimedOut, Self)
    }

    pub fn matches(error: &std::io::Error) -> bool {
        error
            .get_ref()
            .is_some_and(<dyn std::error::Error + Send + Sync>::is::<Self>)
    }
}

/// A failure at the host-file rename or its durability flush. Reading the
/// saved list is necessary to determine whether the requested change landed.
#[derive(Debug, thiserror::Error)]
#[error("{cause}")]
pub struct ImportPublicationUncertain {
    #[source]
    cause: std::io::Error,
    published: Option<StoreVersion>,
}

impl ImportPublicationUncertain {
    pub fn error(cause: std::io::Error) -> std::io::Error {
        std::io::Error::new(
            cause.kind(),
            Self {
                cause,
                published: None,
            },
        )
    }

    /// The rename completed before syncing the parent directory failed.
    pub fn after_rename(cause: std::io::Error, version: StoreVersion) -> std::io::Error {
        std::io::Error::new(
            cause.kind(),
            Self {
                cause,
                published: Some(version),
            },
        )
    }

    pub fn published_version(error: &std::io::Error) -> Option<StoreVersion> {
        error
            .get_ref()
            .and_then(|cause| cause.downcast_ref::<Self>())
            .and_then(|failure| failure.published)
    }

    pub fn matches(error: &std::io::Error) -> bool {
        error
            .get_ref()
            .is_some_and(<dyn std::error::Error + Send + Sync>::is::<Self>)
    }
}

/// The last time a host import may start its file rename. An admitted
/// rename still running at that instant signals its caller to stop waiting.
#[derive(Clone, Debug)]
pub struct ImportDeadline {
    pub at: tokio::time::Instant,
    pub finalizing: Arc<tokio::sync::Notify>,
    pub(crate) identities: Arc<[crate::connections::SignInSource]>,
}

impl ImportDeadline {
    /// Hold the reviewed vault revisions only while publishing the staged inventory.
    /// Acquire these after the writer lock and release them before the durability flush.
    pub fn identity_guards(&self) -> std::io::Result<Vec<watch::Ref<'_, u64>>> {
        crate::connections::sign_in_guards(&self.identities).map_err(std::io::Error::other)
    }
}

impl From<tokio::time::Instant> for ImportDeadline {
    fn from(at: tokio::time::Instant) -> Self {
        Self {
            at,
            finalizing: Arc::default(),
            identities: Arc::default(),
        }
    }
}

/// Keeps the saved hosts. `save` replaces everything at once, so a crash
/// leaves either the old list or the new one, never a mix.
///
/// The caller keeps the version a load or save gives with the list it
/// holds, and saves against it: the store keeps no baseline of its own, so
/// a load the caller read but did not take in cannot let its next save
/// replace what that load found.
pub trait HostStore: Send + Sync + 'static {
    /// Excludes every writer of this store, including other processes, until dropped.
    fn hold_writers(&self) -> BoxFuture<'_, Result<StoreLock, StoreError>> {
        unsupported_store_lock()
    }
    /// An empty inventory when nothing was saved yet, and the version read.
    fn load(&self)
    -> BoxFuture<'_, Result<(tauminus_domain::Inventory, StoreVersion), StoreError>>;
    /// Saves `inventory` if the store still holds version `read`, and
    /// returns the version written; [`StoreError::Conflict`] when another
    /// window saved since. A failed save leaves `read` current for the
    /// caller.
    fn save<'a>(
        &'a self,
        inventory: &'a tauminus_domain::Inventory,
        read: StoreVersion,
    ) -> BoxFuture<'a, Result<StoreVersion, StoreError>>;
    /// A timed save may expire only before publication. Stores whose writes
    /// outlive the future must hold the deadline's identity guards at commit and await
    /// any admitted rename. The default guards each poll of a cancellation-safe save.
    fn save_by<'a>(
        &'a self,
        inventory: &'a tauminus_domain::Inventory,
        read: StoreVersion,
        deadline: ImportDeadline,
    ) -> BoxFuture<'a, Result<StoreVersion, StoreError>> {
        Box::pin(async move {
            let mut save = std::pin::pin!(async { self.save(inventory, read).await });
            let guarded = std::future::poll_fn(|cx| {
                let _reviewed = deadline.identity_guards()?;
                save.as_mut().poll(cx)
            });
            tokio::time::timeout_at(deadline.at, guarded)
                .await
                .map_err(|_| ImportExpired::error())?
        })
    }
    /// A fresh, unguessable id for a new host or group.
    fn new_id(&self) -> String;
}

/// Inventory records included in sync. Their preference keys are persisted individually.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct SyncRecordSelection {
    pub hosts: bool,
    pub snippets: bool,
    pub projects: bool,
}

impl Default for SyncRecordSelection {
    fn default() -> Self {
        Self {
            hosts: true,
            snippets: true,
            projects: true,
        }
    }
}

/// Device-local sync scope and schedule. Credentials still require per-identity opt-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct SyncPreferences {
    #[serde(flatten)]
    pub records: SyncRecordSelection,
    pub settings: bool,
    pub credentials: bool,
    pub automatic: bool,
}

impl Default for SyncPreferences {
    fn default() -> Self {
        Self {
            records: SyncRecordSelection::default(),
            settings: true,
            credentials: true,
            automatic: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncChoice {
    pub id: String,
    pub record: String,
    pub field: String,
    pub local: String,
    pub remote: String,
    pub device: String,
    pub held: bool,
}

/// Local review state, read even when the target is offline.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncHistory {
    pub device: Option<String>,
    pub last_success: Option<u64>,
    pub pending: bool,
    pub conflicts: Vec<SyncChoice>,
}

/// The lists a sync merges. Local projects are included for list validation
/// and never leave this device.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SyncData {
    pub preferences: SyncPreferences,
    pub hosts: tauminus_domain::Inventory,
    pub projects: tauminus_domain::ProjectList,
    /// An unreadable project store leaves this part of the base untouched.
    pub projects_unavailable: bool,
    /// Only shared setting values. None leaves the sealed base untouched.
    pub settings: Option<tauminus_domain::settings::SettingsDoc>,
    pub snippets: tauminus_domain::Library,
    pub identities: Vec<SyncedIdentity>,
}

/// A vault identity as sync carries it: all but its public key, which
/// each device derives from the private key it got. Wiped when dropped;
/// `Debug` shows no secret.
#[derive(Clone, PartialEq, Eq)]
pub struct SyncedIdentity {
    pub certificate: Option<String>,
    pub id: String,
    pub name: String,
    pub user: Option<String>,
    pub password: Option<Secret>,
    pub private_key: Option<Secret>,
    pub passphrase: Option<Secret>,
}

impl fmt::Debug for SyncedIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncedIdentity")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("user", &self.user)
            .finish_non_exhaustive()
    }
}

/// Derives an OpenSSH private key's public half, `authorized_keys` form.
pub trait KeyDeriver: Send + Sync + 'static {
    /// Validates a user certificate against a locally derived public key.
    fn check_certificate(&self, _public: &str, _certificate: &str) -> Result<(), String> {
        Err("This key provider cannot validate certificates".into())
    }
    /// # Errors
    /// Not a key, or the passphrase does not open it.
    fn public_key(&self, private_key: &str, passphrase: Option<&str>) -> Result<String, String>;
}

/// A field this device and another both changed, to different values:
/// the value kept and the one that lost, as text. A record deleted on one
/// device and edited on the other clashes on field `(deleted)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncClash {
    /// The record's name: a host's label, a group's or a snippet's name.
    pub record: String,
    pub field: String,
    pub kept: String,
    pub lost: String,
}

/// What a merge with the other devices gave.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merged {
    /// Review choices whose exact field was adopted by this merge.
    pub resolved: Vec<String>,
    pub data: SyncData,
    /// What was moved to make the merged lists valid.
    pub repairs: Vec<tauminus_domain::Repair>,
    pub clashes: Vec<SyncClash>,
    /// What the target did that the user should know: an object that was
    /// not read, a device whose objects went back or away.
    pub notices: Vec<String>,
}

/// Why a sync did not happen.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SyncError {
    #[error("the sync target is offline: {0}")]
    Offline(String),
    /// The target could not be read or written.
    #[error("the sync target: {0}")]
    Target(String),
    /// An object, or the key file, is not this sync key's.
    #[error("{0}")]
    Sealed(String),
    /// A device wrote with a newer Tauminus; syncing stops until this one
    /// is updated, so nothing it cannot read is lost.
    #[error("another device syncs with a newer Tauminus ({0}); update this one to sync")]
    Newer(String),
    /// The merged lists are not valid, and cannot be made so.
    #[error("the merged lists are not valid: {0}")]
    Invalid(String),
}

/// Where sync reads and writes: a folder another tool shares, a git
/// remote, or an S3-compatible bucket. A remote's address may hold a
/// token, and a bucket's key is a secret, so `Debug` hides them.
#[derive(Clone, PartialEq, Eq)]
pub enum SyncTarget {
    Folder(String),
    Git(Secret),
    S3(S3Target),
}

/// A bucket, or a folder in one, and the key that may write it.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Target {
    /// `https://host[:port]`.
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    /// Folders inside the bucket, `a/b`; empty for its top.
    pub prefix: String,
    pub key_id: String,
    pub secret: Secret,
}

impl fmt::Debug for S3Target {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Target")
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for SyncTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Folder(path) => f.debug_tuple("Folder").field(path).finish(),
            Self::Git(_) => f.write_str("Git(..)"),
            Self::S3(s3) => f.debug_tuple("S3").field(s3).finish(),
        }
    }
}

/// A sync key, as the vault keeps it. Wiped when dropped.
pub type SyncKeyBytes = Zeroizing<[u8; 32]>;

/// Reaches sync targets and runs their slow setup. Keeps the target last
/// opened, so what it learns, such as a git tip it refused, lasts from one
/// sync to the next; `close` drops it, with any token its address holds.
pub trait SyncConnector: Send + Sync + 'static {
    /// Starts sync on an empty `target`: a new key, wrapped there under
    /// `passphrase`. Runs Argon2id.
    fn create<'a>(
        &'a self,
        target: &'a SyncTarget,
        passphrase: &'a Secret,
    ) -> BoxFuture<'a, Result<SyncKeyBytes, SyncError>>;
    /// The key `target` holds, unwrapped with `passphrase`. Runs Argon2id.
    fn join<'a>(
        &'a self,
        target: &'a SyncTarget,
        passphrase: &'a Secret,
    ) -> BoxFuture<'a, Result<SyncKeyBytes, SyncError>>;
    /// The local encrypted history can be read when the target is unreachable.
    fn history(
        &self,
        _key: &SyncKeyBytes,
        _local: SyncData,
    ) -> BoxFuture<'_, Result<SyncHistory, SyncError>> {
        Box::pin(async { Ok(SyncHistory::default()) })
    }
    /// The other devices, through `target`, sealed with `key`.
    fn open(
        &self,
        target: &SyncTarget,
        key: &SyncKeyBytes,
    ) -> Result<Arc<dyn SyncRemote>, SyncError>;
    fn close(&self);
    /// Removes what this device kept about the last target: the next sync
    /// starts as a first one.
    fn wipe(&self) -> BoxFuture<'_, Result<(), SyncError>>;
}

/// Keeps the hosts a sync changed and what this device approved for each
/// ([`crate::trust`]). Written durably: a note lost in a crash lets a
/// change through unseen.
pub trait TrustStore: Send + Sync + 'static {
    /// None noted when nothing was saved yet, and the version read. Read
    /// at every use of a saved host: an adapter may keep what it parsed
    /// while the file holds the same bytes.
    fn load(
        &self,
    ) -> BoxFuture<'_, Result<(Arc<crate::trust::Approvals>, StoreVersion), StoreError>>;
    /// Saves `approvals` if the store still holds version `read`;
    /// [`StoreError::Conflict`] when another window saved since.
    fn save<'a>(
        &'a self,
        approvals: &'a crate::trust::Approvals,
        read: StoreVersion,
    ) -> BoxFuture<'a, Result<(), StoreError>>;
}

/// Which saved contents a load read, for a save to compare against: a hash
/// of the bytes, or `None` when nothing was saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreVersion(pub Option<u64>);

/// An owned writer lock on a backing store. Its lifetime can span a vault commit.
pub type StoreLock = Box<dyn Send + Sync>;

pub(crate) fn unsupported_store_lock<'a>() -> BoxFuture<'a, Result<StoreLock, StoreError>> {
    Box::pin(async {
        Err(StoreError::Io(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "the backing store cannot exclude other writers",
        )))
    })
}

/// One of the lists a sync saves on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncPart {
    Hosts,
    Projects,
    Settings,
    Snippets,
    Identities,
}

/// The other devices' state, through a sync target. `merge` reads and
/// merges; `adopt` records that a part of what it gave was saved here,
/// so the next sync compares against it; `publish` writes this device's
/// state for the others. They block on files and the network.
pub trait SyncRemote: Send + Sync + 'static {
    fn history(&self) -> BoxFuture<'_, Result<SyncHistory, SyncError>> {
        Box::pin(async { Ok(SyncHistory::default()) })
    }
    /// Select one version of the exact conflict shown. The next merge rechecks its stamp.
    fn resolve(&self, _id: String, _use_remote: bool) -> BoxFuture<'_, Result<(), SyncError>> {
        Box::pin(async {
            Err(SyncError::Invalid(
                "this conflict is no longer pending".into(),
            ))
        })
    }
    fn merge(&self, local: SyncData) -> BoxFuture<'_, Result<Merged, SyncError>>;
    /// Called once `part` of the last merge is saved here.
    fn adopt(&self, part: SyncPart) -> BoxFuture<'_, Result<(), SyncError>>;
    /// Before the identities are adopted: these, by id, were not taken
    /// here, so the base keeps what it held for them, and the next sync
    /// does not send this device's own copy as an edit. Theirs comes
    /// again with their next object.
    fn decline(&self, identities: Vec<String>) -> BoxFuture<'_, Result<(), SyncError>> {
        let _ = identities;
        Box::pin(async { Ok(()) })
    }
    /// Writes the state adopted, if the target lacks it.
    fn publish(&self) -> BoxFuture<'_, Result<(), SyncError>>;
}

/// Keeps the saved snippets, replacing everything at once as
/// [`HostStore`] does.
pub trait SnippetStore: Send + Sync + 'static {
    /// An empty library when nothing was saved yet.
    fn load(&self) -> BoxFuture<'_, Result<tauminus_domain::Library, StoreError>>;
    fn save<'a>(
        &'a self,
        library: &'a tauminus_domain::Library,
    ) -> BoxFuture<'a, Result<(), StoreError>>;
    /// For split on-disk libraries, read the current legacy file afresh so a
    /// legacy startup choice never resolves to a different upgraded command.
    fn legacy_library(
        &self,
    ) -> BoxFuture<'_, Result<Option<tauminus_domain::Library>, StoreError>> {
        Box::pin(async { Ok(None) })
    }
    /// A fresh, unguessable id for a new snippet.
    fn new_id(&self) -> String;
}

/// Keeps the highlight and trigger sets, replacing everything at once as
/// [`SnippetStore`] does.
pub trait TriggerStore: Send + Sync + 'static {
    /// An empty library when nothing was saved yet.
    fn load(&self) -> BoxFuture<'_, Result<tauminus_domain::TriggerLibrary, StoreError>>;
    fn save<'a>(
        &'a self,
        library: &'a tauminus_domain::TriggerLibrary,
    ) -> BoxFuture<'a, Result<(), StoreError>>;
    /// A fresh, unguessable id for a new set.
    fn new_id(&self) -> String;
}

/// A host as `~/.ssh/config` describes it, before validation.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "main's imported options are independent flags read from each client"
)]
pub struct ConfigHost {
    /// The `Host` alias, which becomes the label.
    pub alias: String,
    /// `HostName`, or the alias when none is set.
    pub hostname: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    /// `ProxyJump`, as written.
    pub proxy_jump: Option<String>,
    pub proxy_command: Option<String>,
    pub identity_files: Vec<std::path::PathBuf>,
    /// A file import discarded an unsupported private key format.
    pub key_omitted: bool,
    /// A local PuTTY session had a configured proxy password. Only its presence is imported.
    pub proxy_password_omitted: bool,
    pub identities_only: bool,
    /// `ForwardAgent`; a socket path counts as yes.
    pub forward_agent: Option<bool>,
    /// `IdentityAgent` as written: `none`, `SSH_AUTH_SOCK`, a path, or a
    /// `$NAME` read when connecting, as ssh reads it, so a path that moves
    /// each login is never saved stale.
    pub identity_agent: Option<String>,
    /// `SetEnv`, as `NAME=value` pairs in order.
    pub set_env: Vec<(String, String)>,
    /// Why this alias could not be read, for example OpenSSH rejecting the
    /// config. Such an entry is reported, not imported.
    pub problem: Option<String>,
    /// The folder the other client kept it in, outermost first: it becomes
    /// groups inside the import's group.
    pub folder: Vec<String>,
    /// A file importer kept only part of the source folder.
    pub folder_truncated: bool,
    /// What the config resolved, for showing. [`Self::user`] and
    /// [`Self::identity_files`] leave out what equals a default, so the
    /// saved host inherits it; this keeps it.
    pub resolved: Resolved,
}

/// The `User` and `IdentityFile` list a config resolved for a host, defaults
/// included: the local user when it names none, and the keys OpenSSH tries
/// when it names none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resolved {
    pub user: Option<String>,
    pub identity_files: Vec<std::path::PathBuf>,
}

/// A source's hosts, with how many it names in all: a source that lists
/// only the first ones counts the rest here.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigListing {
    pub hosts: Vec<ConfigHost>,
    pub total: usize,
}

/// Reads the hosts another client keeps: an OpenSSH config, or a file
/// another SSH client wrote.
pub trait SshConfigSource: Send + Sync + 'static {
    fn hosts(&self) -> BoxFuture<'_, Result<Vec<ConfigHost>, std::io::Error>>;

    /// The hosts, read by `deadline`, and how many the source names in all.
    /// A source that reads only files it was given ignores the deadline and
    /// lists every host.
    fn listing(
        &self,
        deadline: std::time::Instant,
    ) -> BoxFuture<'_, Result<ConfigListing, std::io::Error>> {
        let _ = deadline;
        Box::pin(async move {
            let hosts = self.hosts().await?;
            Ok(ConfigListing {
                total: hosts.len(),
                hosts,
            })
        })
    }

    /// The group its hosts go into.
    #[expect(
        clippy::unnecessary_literal_bound,
        reason = "a source may name itself from what it read"
    )]
    fn group(&self) -> &str {
        "SSH config"
    }

    /// What it reads, as an error names it.
    #[expect(
        clippy::unnecessary_literal_bound,
        reason = "a source may name itself from what it read"
    )]
    fn what(&self) -> &str {
        "~/.ssh/config"
    }
}

/// What a directory entry on a host is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Link,
    Other,
    /// The entry exists in a listing but its metadata could not be read due
    /// to missing permissions (ADR 0041, spec 11-R2).
    NoAccess,
    /// The server left the type out: its attributes carry no permissions.
    /// Kept apart from [`Self::Other`], which is a type the server reported,
    /// so a check never reads a missing type as "not a directory" or "not a
    /// file".
    Unknown,
}

/// One entry of a directory, as the host describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteEntry {
    /// As the host sent it: check it with `tauminus_domain::local_name`
    /// before it names anything on this machine, and sanitize before display.
    pub name: String,
    pub kind: EntryKind,
    /// The size to list, 0 when the server left it out. A check reads
    /// [`FsStat::known_size`], which keeps the absence.
    pub size: u64,
    /// Seconds since the epoch.
    pub modified: Option<u64>,
    /// Permission bits, as `chmod` takes them.
    pub mode: Option<u32>,
    /// Numeric owner user id when the host provides it (ADR 0041).
    pub uid: Option<u32>,
    /// Numeric owner group id when the host provides it (ADR 0041).
    pub gid: Option<u32>,
    /// Owner user name when the host's listing provides it.
    pub owner: Option<String>,
    /// Owner group name when the host's listing provides it.
    pub group: Option<String>,
}

/// File attributes as reported by SFTP, including absent fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoteMetadata {
    pub kind: EntryKind,
    pub mode: Option<u32>,
    pub owner: Option<u32>,
    pub len: Option<u64>,
    /// Seconds since the epoch: when the file's content last changed. SFTP
    /// v3 carries no inode, so this and the size are what tell a file that was
    /// replaced from the one that was looked at.
    pub mtime: Option<u64>,
}

#[derive(Debug, Error)]
pub enum SftpError {
    /// The destination was exclusively created. Recovery paths must survive cancellation.
    #[error("{0}")]
    PublicationIncomplete(String),
    /// The destination is occupied; an unconfirmed close left the staged file for recovery.
    #[error("{0}")]
    ConflictWithStage(String),
    /// The server refused, with its own words.
    #[error("the server said: {0}")]
    Server(String),
    #[error("the directory has more than {0} entries")]
    TooMany(usize),
    #[error("{0}")]
    Local(#[from] std::io::Error),
    /// The source changed size while it was copied.
    #[error("the file changed while it was copied")]
    Changed,
    /// The local upload source changed and its staged file still needs deletion.
    #[error("the file changed while it was copied; partial upload cleanup is pending: {0}")]
    UploadSourceChangedWithStage(String),
    #[error("{0} already exists")]
    Exists(String),
    #[error("{0} is larger than allowed here")]
    TooLarge(String),
    #[error("cancelled")]
    Cancelled,
    #[error("the connection is closed")]
    Closed,
}

/// How far a transfer has come.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransferProgress {
    /// Bytes in place at the destination, counting a resumed start.
    pub done: u64,
    pub total: u64,
    /// Where it resumed, or 0 when it started from the beginning.
    pub resumed_from: u64,
}

/// Result after a download has reached its local destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DownloadReceipt {
    pub bytes: u64,
    /// Outstanding durability or cleanup work after publication.
    pub warning: Option<String>,
}

/// A file to copy from the server. `local` is the final path; a partial
/// copy waits beside it until it is complete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    /// App-private directory for reporting an interrupted approved replacement.
    pub recovery: Option<std::path::PathBuf>,
    pub remote: String,
    pub local: TransferLocalPath,
    /// The saved host, recorded with a partial copy so it only resumes
    /// against the same file.
    pub host: String,
    pub overwrite: bool,
    /// Continue a partial copy of the same file; off, it always starts over.
    pub resume: bool,
    /// Refuse a file larger than this.
    pub max: Option<u64>,
    /// Who owns the partial copy. A run records it beside the part file, and
    /// a discard leaves a part file that another owner took over since.
    /// 0 means no owner: it discards whatever the record names.
    pub owner: u64,
}

/// A file to copy to the server. It is written beside `remote` under a
/// temporary name and renamed over it once complete; `state` is a local
/// directory that keeps what a resume needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    pub local: TransferLocalPath,
    pub remote: String,
    pub host: String,
    /// The destination login fingerprint for recovery of an interactive replacement.
    pub destination_login: Option<String>,
    pub overwrite: bool,
    pub state: std::path::PathBuf,
    /// Continue a partial upload of the same file; off, it starts over.
    pub resume: bool,
    /// Who owns the partial upload; see [`Download::owner`].
    pub owner: u64,
}

/// A new explicit run selects its source again. Automatic attempts share the
/// open file and the one-time invalidation of the previous writable receipt.
#[derive(Debug, Default)]
pub struct UploadAttempt {
    /// Owned by the SFTP adapter. The queue retains this token for the run.
    pub source: Option<Box<dyn std::any::Any + Send + Sync>>,
    pub retire_previous: Arc<std::sync::atomic::AtomicBool>,
    pub interactive: bool,
    pub approval: Option<crate::FileVersion>,
}

/// Low bits of an owner token that hold the queue item id; the bits above
/// them name the run of the program that made it. A part file recorded for
/// an owner of an earlier run belongs to no live item.
pub const OWNER_ID_BITS: u32 = 24;

/// A file to copy from one server to another through this machine. The
/// copy is written beside `to` under a temporary name on the destination
/// and renamed over it once complete; `state` is a local directory that
/// keeps what a resume needs (a small record, never file data).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostCopy {
    pub from: String,
    pub from_host: String,
    pub to: String,
    pub to_host: String,
    /// What each side's login resolves to (endpoint, jump hosts, proxy,
    /// authentication, identity): a saved host repointed elsewhere is
    /// another source, whatever its id. The record of a partial copy keeps
    /// them, and a copy only continues one made with the same.
    pub from_login: String,
    pub to_login: String,
    pub overwrite: bool,
    pub state: std::path::PathBuf,
    /// Continue a partial copy of the same file; off, it starts over.
    pub resume: bool,
    /// The queue item that owns the part file; see [`Download::owner`].
    pub owner: u64,
}

/// A queue pathname and its native authority. The display name remains stable
/// across restarts. Filesystem operations use the held parent until job cleanup.
#[derive(Clone)]
pub struct TransferLocalPath {
    name: std::path::PathBuf,
    io: std::path::PathBuf,
    lease: Option<Arc<dyn Send + Sync>>,
    pub selected_file: Option<DirIdentity>,
}

impl TransferLocalPath {
    #[must_use]
    pub fn held(
        name: std::path::PathBuf,
        io: std::path::PathBuf,
        lease: Arc<dyn Send + Sync>,
        selected_file: Option<DirIdentity>,
    ) -> Self {
        Self {
            name,
            io,
            lease: Some(lease),
            selected_file,
        }
    }

    #[must_use]
    pub fn held_by_selection(&self) -> bool {
        self.lease.is_some()
    }

    #[must_use]
    pub fn named(&self) -> &std::path::Path {
        &self.name
    }

    #[must_use]
    pub fn display(&self) -> std::path::Display<'_> {
        self.name.display()
    }

    #[must_use]
    pub fn child(&self, name: &str) -> Self {
        Self {
            name: self.name.join(name),
            io: self.io.join(name),
            lease: self.lease.clone(),
            selected_file: None,
        }
    }

    pub fn set_file_name(&mut self, name: &str) {
        self.name.set_file_name(name);
        self.io.set_file_name(name);
    }
}

impl fmt::Debug for TransferLocalPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.name.fmt(f)
    }
}
impl PartialEq for TransferLocalPath {
    fn eq(&self, other: &Self) -> bool {
        self.name == other.name && self.io == other.io && self.selected_file == other.selected_file
    }
}
impl Eq for TransferLocalPath {}
impl<T: Into<std::path::PathBuf>> From<T> for TransferLocalPath {
    fn from(path: T) -> Self {
        let path = path.into();
        Self {
            name: path.clone(),
            io: path,
            lease: None,
            selected_file: None,
        }
    }
}
impl AsRef<std::path::Path> for TransferLocalPath {
    fn as_ref(&self) -> &std::path::Path {
        &self.io
    }
}
impl std::ops::Deref for TransferLocalPath {
    type Target = std::path::Path;
    fn deref(&self) -> &Self::Target {
        &self.io
    }
}

/// A transfer as the queue keeps it, to plan, run or discard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferJob {
    Download(Download),
    Upload(Upload),
    Copy(HostCopy),
}

/// An open file on a server, read at any offset. Several reads may be in
/// flight at once.
pub trait RemoteRead: Send + Sync + 'static {
    /// The file as the server described it when it was opened.
    fn entry(&self) -> &RemoteEntry;
    /// The most bytes one read should ask for.
    fn chunk(&self) -> u32;
    /// Exactly `len` bytes at `offset`. A file that ends sooner changed
    /// while it was copied: [`SftpError::Changed`].
    fn read(&self, offset: u64, len: u32) -> BoxFuture<'_, Result<Vec<u8>, SftpError>>;
    /// The open file as the server describes it now.
    fn fstat(&self) -> BoxFuture<'_, Result<RemoteEntry, SftpError>>;

    /// Attributes of this open file, from the handle rather than its path.
    fn snapshot_metadata(&self) -> BoxFuture<'_, Result<RemoteMetadata, SftpError>> {
        Box::pin(async {
            Err(SftpError::Server(
                "open file attributes are unavailable".into(),
            ))
        })
    }

    fn close(&self) -> BoxFuture<'_, ()>;
}

/// What a finished copy gives the file it made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CopyMeta {
    /// The source's permission bits, when it has them. The file never gets
    /// more than these, nor more than the file it replaces had.
    pub mode: Option<u32>,
    /// The source's modification time, in seconds since the epoch.
    pub modified: Option<u64>,
}

/// The partial copy on the destination of a [`HostCopy`], written at any
/// offset. Several writes may be in flight at once.
pub trait RemoteWrite: Send + Sync + 'static {
    /// Where writing starts: 0, or the end of the partial copy it continues.
    fn offset(&self) -> u64;
    /// The most bytes one write should carry.
    fn chunk(&self) -> u32;
    /// `[from, to)` of the partial copy, or `None` when it cannot be read.
    fn tail(&self, from: u64, to: u64) -> BoxFuture<'_, Option<Vec<u8>>>;
    /// Drops the partial copy and starts over at offset 0.
    fn restart(&self) -> BoxFuture<'_, Result<(), SftpError>>;
    /// Shows the writer the bytes the next [`RemoteWrite::write`] at `at`
    /// carries. Called in order of offset, before the write is sent, so a
    /// writer sees the file's bytes in sequence (a digest of them, say)
    /// although the writes land in any order.
    fn feed(&self, at: u64, data: &[u8]);
    fn write(&self, offset: u64, data: Vec<u8>) -> BoxFuture<'_, Result<(), SftpError>>;
    /// Every byte before `upto` is written, in order.
    fn acked(&self, upto: u64);
    /// Saves the acknowledged prefix, so a crash loses little. Called every
    /// 32 MiB.
    fn checkpoint(&self) -> BoxFuture<'_, ()>;
    /// Sets mode and time, closes the file and puts it in place. It ends the
    /// copy: a later [`RemoteWrite::abort`] does nothing.
    fn finish(&self, meta: CopyMeta) -> BoxFuture<'_, Result<(), SftpError>>;
    /// Long free-name fallback copies may stop between writes. Atomic swaps finish once started.
    fn finish_until(
        &self,
        meta: CopyMeta,
        _stop: Option<watch::Receiver<()>>,
    ) -> BoxFuture<'_, Result<(), SftpError>> {
        self.finish(meta)
    }
    /// Closes the file. `keep` leaves the partial copy and its record for a
    /// resume; otherwise both go.
    fn abort(&self, keep: bool) -> BoxFuture<'_, ()>;
}

/// A newly created directory held by its handle while its children transfer.
pub trait CopyDirectory: Send + Sync + 'static {
    fn finish(&self, stop: watch::Receiver<()>) -> BoxFuture<'_, Result<(), SftpError>>;
    /// Publish a completed stage under a different component in the same parent.
    fn finish_as(
        &self,
        _name: String,
        _stop: watch::Receiver<()>,
    ) -> BoxFuture<'_, Result<(), SftpError>> {
        Box::pin(async { Err(SftpError::Server("This directory cannot be renamed".into())) })
    }
    /// Names already present beside the intended destination.
    fn sibling_names(&self) -> BoxFuture<'_, Result<Vec<String>, SftpError>> {
        Box::pin(async {
            Err(SftpError::Server(
                "The destination folder cannot be read".into(),
            ))
        })
    }
    /// Check a name using the destination filesystem's lookup rules.
    fn sibling_exists<'a>(&'a self, name: &'a str) -> BoxFuture<'a, Result<bool, SftpError>> {
        Box::pin(async move {
            Ok(self
                .sibling_names()
                .await?
                .iter()
                .any(|entry| entry == name))
        })
    }
    /// Rebind interactive authentication when a new view retries a remote directory.
    fn with_prompter(&self, _prompter: Arc<dyn Prompter>) -> Option<Arc<dyn CopyDirectory>> {
        None
    }
    /// The original publication target, even after its browsing session closes.
    fn destination_host(&self) -> Option<&tauminus_domain::HostId> {
        None
    }
    /// The unpublished location, when an interrupted copy can be recovered.
    fn unpublished(&self) -> Option<&str> {
        None
    }
    fn discard_empty(&self) -> BoxFuture<'_, Result<(), SftpError>> {
        Box::pin(async { Ok(()) })
    }
}

/// A private server-side directory and its publication receipt. These are
/// retained by the queue independently of the SSH session that created them.
#[derive(Clone, Debug)]
pub enum DirectoryIdentity {
    Native(String),
    Sftp {
        uid: u32,
        nonce: String,
        proof: Arc<SftpDirectoryProof>,
    },
}

/// The queue retains this receipt when a request loses its SSH connection.
pub struct SftpDirectoryProof {
    /// Unpredictable entry name, visible only inside an owner-private directory.
    pub marker: String,
    pub phase: tokio::sync::Mutex<SftpDirectoryPhase>,
}

impl fmt::Debug for SftpDirectoryProof {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SftpDirectoryProof").finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SftpDirectoryPhase {
    Preparing,
    Publishing,
    /// The staged metadata was verified. This server cannot identify a marker-free rename after its reply is lost.
    PublishingWithoutProof,
    RetiringProof,
    MetadataApplied,
    Complete,
}

#[derive(Clone, Debug)]
pub struct RemoteCopyDirectory {
    /// The conflict chooser requires exclusive publication even at an empty name.
    pub interactive: bool,
    pub destination: String,
    pub work_path: String,
    pub identity: DirectoryIdentity,
    pub mode: u32,
    pub modified: Option<u64>,
}

/// The publication rule selected by the caller of a host-to-host copy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyPublication {
    Standard,
    Interactive(Option<crate::FileVersion>),
}

/// Files on one server, over the SFTP subsystem of a connection.
pub trait SftpPort: Send + Sync + 'static {
    /// Whether this destination directory supports the capture and restore used for Replace.
    fn replacement_supported<'a>(&'a self, _parent: &'a str) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }

    /// At most 100 000 entries, without `.` and `..`.
    fn list<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<RemoteEntry>, SftpError>>;
    /// As [`Self::list`], but a folder with more entries than the cap gives
    /// the entries read up to it and `false`, in place of
    /// [`SftpError::TooMany`].
    fn list_partial<'a>(
        &'a self,
        dir: &'a str,
    ) -> BoxFuture<'a, Result<(Vec<RemoteEntry>, bool), SftpError>> {
        Box::pin(async move {
            match self.list(dir).await {
                Ok(entries) => Ok((entries, true)),
                Err(SftpError::TooMany(_)) => Ok((Vec::new(), false)),
                Err(e) => Err(e),
            }
        })
    }
    /// Opens `dir` for listing and closes it, reading no entry: the
    /// server refuses a folder its account cannot read. The default lists
    /// the folder; an adapter overrides it with one open and one close.
    fn open_dir<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<(), SftpError>> {
        Box::pin(async move { self.list_partial(dir).await.map(drop) })
    }
    /// Follows links; `name` is the last component.
    fn stat<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<RemoteEntry, SftpError>>;

    /// Attributes without following the final path component. Only a
    /// server's explicit missing-file status returns `None`.
    fn snapshot_metadata<'a>(
        &'a self,
        _path: &'a str,
    ) -> BoxFuture<'a, Result<Option<RemoteMetadata>, SftpError>> {
        Box::pin(async { Err(SftpError::Server("path attributes are unavailable".into())) })
    }

    /// The absolute form of `path`; `.` is the login directory.
    fn canonicalize<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<String, SftpError>>;
    fn mkdir<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(), SftpError>>;
    /// Creates a transfer directory with restrictive permissions in the mkdir request itself.
    fn mkdir_mode<'a>(
        &'a self,
        _path: &'a str,
        _mode: u32,
    ) -> BoxFuture<'a, Result<(), SftpError>> {
        Box::pin(async {
            Err(SftpError::Server(
                "Creating a directory with permissions is unavailable".into(),
            ))
        })
    }
    /// Creates a protected directory on the destination filesystem for its children.
    fn copy_directory<'a>(
        &'a self,
        _path: &'a str,
        _mode: u32,
        _modified: Option<u64>,
    ) -> BoxFuture<'a, Result<RemoteCopyDirectory, SftpError>> {
        Box::pin(async {
            Err(SftpError::Server(
                "Directory handles are unavailable".into(),
            ))
        })
    }
    /// Stages a folder and checks the publication rule before its children start.
    fn copy_directory_for_choice<'a>(
        &'a self,
        path: &'a str,
        mode: u32,
        modified: Option<u64>,
        interactive: bool,
    ) -> BoxFuture<'a, Result<RemoteCopyDirectory, SftpError>> {
        Box::pin(async move {
            let mut dir = self.copy_directory(path, mode, modified).await?;
            dir.interactive = interactive;
            Ok(dir)
        })
    }
    /// Applies the metadata to the staged directory and publishes without replacing a name.
    fn publish_directory<'a>(
        &'a self,
        dir: &'a RemoteCopyDirectory,
    ) -> BoxFuture<'a, Result<(), SftpError>> {
        self.publish_directory_until(dir, None)
    }
    /// Check the stop signal immediately before the remote publication request.
    /// After dispatch, observe the server result even if the sender drops.
    fn publish_directory_until<'a>(
        &'a self,
        _dir: &'a RemoteCopyDirectory,
        _stop: Option<&'a watch::Receiver<()>>,
    ) -> BoxFuture<'a, Result<(), SftpError>> {
        Box::pin(async {
            Err(SftpError::Server(
                "Directory publication is unavailable".into(),
            ))
        })
    }
    fn discard_empty_directory<'a>(
        &'a self,
        _dir: &'a RemoteCopyDirectory,
    ) -> BoxFuture<'a, Result<(), SftpError>> {
        Box::pin(async {
            Err(SftpError::Server(
                "Cannot discard the staged directory".into(),
            ))
        })
    }
    fn remove_file<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(), SftpError>>;
    fn remove_dir<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(), SftpError>>;
    /// Fails when `to` exists: renaming never replaces a file.
    fn rename<'a>(&'a self, from: &'a str, to: &'a str) -> BoxFuture<'a, Result<(), SftpError>>;
    fn chmod<'a>(&'a self, path: &'a str, mode: u32) -> BoxFuture<'a, Result<(), SftpError>>;
    /// Copies a file here, resuming a partial copy of the same file.
    /// Returns the bytes moved this time.
    fn download<'a>(
        &'a self,
        job: &'a Download,
        progress: watch::Sender<TransferProgress>,
        cancel: watch::Receiver<()>,
    ) -> BoxFuture<'a, Result<u64, SftpError>>;
    /// Copies a file there, resuming a partial upload of the same file.
    fn upload<'a>(
        &'a self,
        job: &'a Upload,
        progress: watch::Sender<TransferProgress>,
        cancel: watch::Receiver<()>,
    ) -> BoxFuture<'a, Result<u64, SftpError>>;
    /// A download whose destination is managed by the conflict queue.
    fn download_interactive<'a>(
        &'a self,
        job: &'a Download,
        progress: watch::Sender<TransferProgress>,
        cancel: watch::Receiver<()>,
        _approval: Option<crate::FileVersion>,
    ) -> BoxFuture<'a, Result<DownloadReceipt, SftpError>> {
        Box::pin(async move {
            let bytes = self.download(job, progress, cancel).await?;
            Ok(DownloadReceipt {
                bytes,
                warning: None,
            })
        })
    }

    /// An upload whose destination is managed by the conflict queue.
    fn upload_interactive<'a>(
        &'a self,
        job: &'a Upload,
        progress: watch::Sender<TransferProgress>,
        cancel: watch::Receiver<()>,
        _approval: Option<crate::FileVersion>,
    ) -> BoxFuture<'a, Result<u64, SftpError>> {
        self.upload(job, progress, cancel)
    }

    /// Run one attempt with the state retained by the queue across reconnects.
    fn upload_attempt<'a>(
        &'a self,
        job: &'a Upload,
        progress: watch::Sender<TransferProgress>,
        cancel: watch::Receiver<()>,
        attempt: &'a mut UploadAttempt,
    ) -> BoxFuture<'a, Result<u64, SftpError>> {
        if attempt.interactive {
            self.upload_interactive(job, progress, cancel, attempt.approval)
        } else {
            self.upload(job, progress, cancel)
        }
    }

    /// What running `job` now would do, without moving a byte: continue
    /// the partial copy it left (`Resume`) or start over (`Fresh`). The
    /// check of the last bytes before the resume point runs when the
    /// transfer starts, and may still turn a `Resume` into a fresh start.
    fn resume_plan<'a>(
        &'a self,
        job: &'a TransferJob,
    ) -> BoxFuture<'a, Result<tauminus_domain::Start, SftpError>>;
    /// Opens a regular file for reading, for a copy to another server.
    fn open_read<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Arc<dyn RemoteRead>, SftpError>>;
    /// Opens the destination of `job`: continues the partial copy its
    /// record names when it may, else starts a new one. `source` is the
    /// file as the source server described it.
    fn open_write<'a>(
        &'a self,
        job: &'a HostCopy,
        source: &'a RemoteEntry,
    ) -> BoxFuture<'a, Result<Arc<dyn RemoteWrite>, SftpError>>;
    /// Open a conflict-aware copy. An empty name requires exclusive publication.
    /// Replacing a file requires the version the user reviewed.
    fn open_write_interactive<'a>(
        &'a self,
        job: &'a HostCopy,
        source: &'a RemoteEntry,
        _approval: Option<crate::FileVersion>,
    ) -> BoxFuture<'a, Result<Arc<dyn RemoteWrite>, SftpError>> {
        self.open_write(job, source)
    }

    /// Removes the partial copy of `job` and its record, for a cancel.
    /// Never touches a finished file. Nothing to remove is not an error.
    fn discard<'a>(&'a self, job: &'a TransferJob) -> BoxFuture<'a, Result<(), SftpError>>;
}

/// Where a session's file transfers ask the user and keep files (ADRs
/// 0025, 0026).
pub trait TransferHost: Send + Sync + fmt::Debug + 'static {
    /// The host behind session `id` offers a transfer, its offer number
    /// `offer`: to send files (`sz`) or to take them (`rz`). The answer
    /// comes back through `SessionManager::answer_transfer` with that
    /// number; until then the session shows nothing more and takes no
    /// keys.
    fn offered(
        &self,
        id: tauminus_domain::SessionId,
        offer: u64,
        wants: tauminus_domain::Wants,
        kind: TransferKind,
    );
    fn event(&self, id: tauminus_domain::SessionId, event: TransferEvent);
}

/// The protocol an offer came in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferKind {
    Zmodem,
    /// trzsz (ADR 0031).
    Trzsz,
}

/// A folder the user chose to receive into. Only names a host sent,
/// checked, are joined to it.
pub trait ReceiveFolder: Send + fmt::Debug + 'static {
    /// A new file for `name`, never over one there: a taken name gets a
    /// number. The name it is saved as, and the file, written beside it
    /// under a temporary name until [`PartFile::finish`].
    fn create(&mut self, name: &str) -> std::io::Result<(String, Box<dyn PartFile>)>;
    /// The folder, as the user knows it.
    fn shown(&self) -> String;
}

/// A file being received.
pub trait PartFile: Send + 'static {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<()>;
    /// Moves it to its name, never over a file there.
    fn finish(self: Box<Self>) -> std::io::Result<()>;
    /// Removes what was written.
    fn discard(self: Box<Self>);
}

/// A local file the user chose to send, opened: what it is was checked
/// on the open handle, and it is read through that handle only.
pub trait OutgoingFile: Send + fmt::Debug + 'static {
    /// One path component, as the host is to see it.
    fn name(&self) -> &str;
    fn size(&self) -> u64;
    /// Up to `buf.len()` bytes from `offset`; 0 only past the end.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> std::io::Result<usize>;
}

/// The user's answer to an offer.
#[derive(Debug)]
pub enum TransferAnswer {
    /// To `sz`: receive into this folder.
    Receive(Box<dyn ReceiveFolder>),
    /// To `rz`: send these files.
    Send(Vec<Box<dyn OutgoingFile>>),
    Decline,
}

/// What a transfer tells the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferEvent {
    /// Files come into `folder`, or, with none, go to the host.
    Started {
        folder: Option<String>,
    },
    File {
        name: String,
        size: Option<u64>,
    },
    Progress {
        bytes: u64,
        size: Option<u64>,
    },
    /// The first 100 names of what came (or went) and what was skipped,
    /// and how many more.
    Finished {
        folder: Option<String>,
        files: Vec<String>,
        more_files: u64,
        skipped: Vec<String>,
        more_skipped: u64,
    },
    Failed {
        reason: String,
    },
    /// The offer was declined, or came too soon after one was.
    Declined,
}

/// Keeps the projects, replacing everything at once as [`HostStore`] does.
/// A file with a newer version, or one that does not parse, is
/// [`StoreError::Corrupt`] and is never overwritten.
pub trait ProjectStore: Send + Sync + 'static {
    /// Read the saved project and exclude list writers until the guard drops.
    /// A guarded read must leave any pending list-edit baseline intact.
    fn hold_project<'a>(
        &'a self,
        _id: &'a tauminus_domain::ProjectId,
    ) -> BoxFuture<'a, Result<(StoreLock, Option<tauminus_domain::Project>), StoreError>> {
        Box::pin(async { unsupported_store_lock().await.map(|guard| (guard, None)) })
    }

    /// Keep the same writer exclusion for callers that only need membership.
    fn hold_membership<'a>(
        &'a self,
        id: &'a tauminus_domain::ProjectId,
    ) -> BoxFuture<'a, Result<(StoreLock, bool), StoreError>> {
        Box::pin(async move {
            let (guard, project) = self.hold_project(id).await?;
            Ok((guard, project.is_some()))
        })
    }
    /// An empty list when nothing was saved yet.
    fn load(&self) -> BoxFuture<'_, Result<tauminus_domain::ProjectList, StoreError>>;
    /// Reads the last committed list without changing the version used by a pending save.
    fn read_committed(&self) -> BoxFuture<'_, Result<tauminus_domain::ProjectList, StoreError>>;
    fn save<'a>(
        &'a self,
        projects: &'a tauminus_domain::ProjectList,
    ) -> BoxFuture<'a, Result<(), StoreError>>;
    /// A fresh, unguessable id for a new project.
    fn new_id(&self) -> String;
}

/// Output cap of a [`HostExec`] call unless the caller sets one.
pub const EXEC_OUTPUT: usize = 1024 * 1024;
/// Deadline of a [`HostExec`] call unless the caller sets one.
pub const EXEC_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputLimit {
    #[default]
    Stop,
    Drain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirIdentity {
    pub device: u64,
    pub inode: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathPin {
    Dir {
        path: String,
        id: DirIdentity,
    },
    Absent {
        path: String,
    },
    FileSnapshot {
        path: String,
        id: DirIdentity,
        sha256: String,
    },
    /// Full config digest computed on the selected SSH connection.
    RemoteGitConfig {
        path: String,
        id: DirIdentity,
        sha256: String,
    },
}

/// Identity and contents obtained from a bounded regular-file read.
#[derive(Debug)]
pub struct PinnedFile {
    pub id: DirIdentity,
    /// Local file creation time (or modification time when birth time is unavailable).
    /// Distinguishes a recreated Git link when the filesystem recycles an inode.
    pub generation: Option<std::time::SystemTime>,
    pub bytes: Vec<u8>,
}

pub const MAX_PINNED_FILE_BYTES: usize = 64 * 1024;
pub const MAX_GIT_INDEX_SNAPSHOT_BYTES: u64 = 128 * 1024 * 1024;

#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    use std::fmt::Write as _;
    let mut hex = String::with_capacity(64);
    for byte in sha2::Sha256::digest(bytes) {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

/// Git policy files to copy into a private directory before a read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitReadSnapshot {
    pub git_dir: String,
    pub common_dir: String,
    pub config: PathPin,
    pub worktree_config: PathPin,
    pub info_attributes: PathPin,
    pub excludes_file: Option<PathPin>,
    pub attributes_file: Option<PathPin>,
    /// Compare one HEAD blob against the worktree using a private index.
    pub blob_comparison: Option<GitBlobComparison>,
    /// Seed a private index with intent-to-add entries for a bounded numstat comparison.
    pub untracked_comparison: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitBlobComparison {
    pub head_object: String,
    pub head_executable: bool,
    pub worktree_file: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitIndexFingerprint {
    pub id: DirIdentity,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitIndexTransaction {
    pub reviewed_index: Option<GitIndexFingerprint>,
    pub git_dir: String,
    pub common_dir: String,
    pub symbolic_ref: Option<String>,
    pub selection: Option<GitIndexSelection>,
}

/// A reviewed index transaction runs its optional working-tree stage after index-info.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitIndexSelection {
    pub before: String,
    /// Absent while preparing the review. A preview never publishes its private index.
    pub after: Option<String>,
    pub stage_paths: Vec<u8>,
    pub stage_removals: bool,
}

impl GitIndexSelection {
    /// All reviewed updates start with the same index-info operation on the private index.
    pub const INDEX_INFO: [&'static str; 3] = ["update-index", "-z", "--index-info"];

    /// Preserve the exact executable, Git options and repository arguments for every step.
    #[must_use]
    pub fn git_prefix_len(argv: &[String]) -> Option<usize> {
        let end = argv.len().checked_sub(Self::INDEX_INFO.len())?;
        (argv[end..] == Self::INDEX_INFO).then_some(end)
    }
}

impl GitReadSnapshot {
    /// Configuration queries do not read the index. Comparisons build their own.
    #[must_use]
    pub fn copies_source_index(&self, argv: &[String]) -> bool {
        self.blob_comparison.is_none()
            && !self.untracked_comparison
            && argv
                .iter()
                .position(|word| word == "-C")
                .and_then(|at| argv.get(at + 2))
                .is_none_or(|command| command != "config")
    }

    #[must_use]
    pub fn untracked_setup(argv: &[String]) -> Option<(usize, usize)> {
        let command = argv.iter().position(|arg| arg == "-C")? + 2;
        let separator = argv[command..].iter().position(|arg| arg == "--")? + command;
        if argv.get(command)? != "diff"
            || !argv[command..separator].iter().any(|a| a == "--numstat")
            || separator + 1 == argv.len()
        {
            return None;
        }
        Some((command, separator))
    }

    /// The argument to replace when the private Git directory is ready.
    #[must_use]
    pub fn git_dir_argument(&self, argv: &[String]) -> Option<usize> {
        argv.windows(2)
            .position(|pair| pair[0] == "--git-dir" && pair[1] == self.git_dir)
            .map(|option| option + 1)
    }

    #[must_use]
    pub fn excludes_file_argument(&self, argv: &[String]) -> Option<usize> {
        self.excludes_file.as_ref()?;
        argv.windows(2)
            .position(|pair| pair[0] == "-c" && pair[1] == "core.excludesFile=")
            .map(|option| option + 1)
    }

    #[must_use]
    pub fn attributes_file_argument(&self, argv: &[String]) -> Option<usize> {
        self.attributes_file.as_ref()?;
        argv.windows(2)
            .position(|pair| pair[0] == "-c" && pair[1] == "core.attributesFile=")
            .map(|option| option + 1)
    }
}

impl GitBlobComparison {
    /// Git subcommand and the single record to seed the comparison index.
    /// The adapter appends a NUL when feeding this record to Git.
    #[must_use]
    pub fn index_info(&self, argv: &[String]) -> Option<(usize, String)> {
        let command = argv.iter().position(|arg| arg == "-C")? + 2;
        let [.., separator, operand] = argv else {
            return None;
        };
        if argv.get(command)? != "diff"
            || separator != "--"
            || operand.is_empty()
            || operand.contains('\0')
            || !matches!(self.head_object.len(), 40 | 64)
            || !self
                .head_object
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return None;
        }
        let mode = if self.head_executable {
            "100755"
        } else {
            "100644"
        };
        Some((command, format!("{mode} {}\t{operand}", self.head_object)))
    }
}

/// A command to run on a host: an argv, never a shell line, so nothing in an
/// argument is interpreted. The adapter quotes per the host's OS family.
///
/// `Debug` prints the names of the variables and the size of stdin, never
/// their values: either may carry a token for the command. Dropping a request
/// wipes both, in every clone of it; an adapter that takes stdin out of a
/// request owns the wiping of what it took.
#[derive(Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "atomic input, live connection, trusted launch and PATH forwarding are independent request options"
)]
pub struct ExecRequest {
    pub argv: Vec<String>,
    /// Filesystem conditions that must hold immediately before dispatch.
    pub pins: Vec<PathPin>,
    /// Dispatch conditions that the command itself may change.
    pub dispatch_pins: Vec<PathPin>,
    /// Bytes of output kept; more is dropped and reported as truncated.
    pub max_output: usize,
    pub stdout_limit: OutputLimit,
    /// Bytes of stderr kept. Excess is drained without stopping the command.
    pub max_stderr: usize,
    /// Optional raw bytes to write before sending EOF.
    pub stdin: Option<Vec<u8>>,
    /// A cancelled or truncated transfer must not deliver a shorter stdin.
    pub atomic_stdin: bool,
    /// Verified Git policy for a read-only command.
    pub git_snapshot: Option<GitReadSnapshot>,
    /// Run an index-only Git update against a temporary sibling of this index.
    /// The adapter owns the live index lock while checking the dispatch pins
    /// and publishes the temporary index only if the pins still hold.
    pub git_index_transaction: Option<GitIndexTransaction>,
    /// A worktree file, as (checkout root, path relative to it), that the SSH adapter
    /// checks inside the index transaction's shell each time it checks the pins: every
    /// parent below the root is a real directory, and the file stays inside the root.
    /// The local adapter opens files relative to a directory handle instead.
    pub contained_file: Option<(String, String)>,
    /// The call is stopped and reported [`ExecError::TimedOut`] after this.
    pub timeout: std::time::Duration,
    /// Variables set for the command.
    pub env: Vec<(String, String)>,
    /// Inherited variables the command must not see: a name, or a prefix
    /// ending in `*`. A host adapter that cannot remove variables (an SSH
    /// exec channel) must refuse a request that needs it or say so.
    pub env_remove: Vec<String>,
    /// Run only over a connection that is already open: a saved host is
    /// never logged in to for this request, and fails `Unreachable` instead.
    /// For lookups nobody asked for, such as a tree row's avatar, so nothing
    /// happens on a host by itself.
    pub live_only: bool,
    /// The install path's launchers: a remote command goes through the absolute `/bin/sh` and
    /// `/usr/bin/env`, not the names an account's `PATH` resolves. Every other request keeps the
    /// wrapper it always had, so a host that finds them through `PATH` is served as before.
    pub trusted_launch: bool,
    /// The account's own `PATH` is handed to the command as the plain data word
    /// [`FORWARD_PATH_WORD`] stands for, never as the command's `PATH`.
    pub forward_path: bool,
}

impl ExecRequest {
    /// Zeroes the variables' values and stdin in place, then empties them.
    /// O(n) in their bytes.
    fn wipe_secrets(&mut self) {
        use zeroize::Zeroize as _;
        for (_, value) in &mut self.env {
            value.zeroize();
        }
        if let Some(stdin) = &mut self.stdin {
            stdin.zeroize();
        }
    }
}

impl Drop for ExecRequest {
    fn drop(&mut self) {
        self.wipe_secrets();
    }
}

impl fmt::Debug for ExecRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExecRequest")
            .field("argv", &self.argv)
            .field("pins", &self.pins)
            .field("dispatch_pins", &self.dispatch_pins)
            .field("max_output", &self.max_output)
            .field("stdout_limit", &self.stdout_limit)
            .field("max_stderr", &self.max_stderr)
            .field("stdin_bytes", &self.stdin.as_ref().map(Vec::len))
            .field("atomic_stdin", &self.atomic_stdin)
            .field("git_snapshot", &self.git_snapshot)
            .field("git_index_transaction", &self.git_index_transaction)
            .field("contained_file", &self.contained_file)
            .field("timeout", &self.timeout)
            .field(
                "env",
                &self.env.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            )
            .field("env_remove", &self.env_remove)
            .field("live_only", &self.live_only)
            .field("trusted_launch", &self.trusted_launch)
            .field("forward_path", &self.forward_path)
            .finish()
    }
}

/// The argv word of a request with `forward_path`: the adapter replaces it with
/// `TAUMINUS_OLDPATH=<the account's PATH>`, one word, quoted so that spaces and glob characters
/// survive.
pub const FORWARD_PATH_WORD: &str = "TAUMINUS_OLDPATH=<the account's PATH>";

/// The word [`FORWARD_PATH_WORD`] stands for, with `path` as the account's `PATH`.
#[must_use]
pub fn forwarded_path_word(path: &std::ffi::OsStr) -> String {
    format!("TAUMINUS_OLDPATH={}", path.to_string_lossy())
}

impl ExecRequest {
    /// With the default cap ([`EXEC_OUTPUT`]) and deadline ([`EXEC_TIMEOUT`]).
    #[must_use]
    pub fn new(argv: Vec<String>) -> Self {
        Self {
            argv,
            pins: Vec::new(),
            dispatch_pins: Vec::new(),
            max_output: EXEC_OUTPUT,
            stdout_limit: OutputLimit::Stop,
            max_stderr: 0,
            stdin: None,
            atomic_stdin: false,
            git_snapshot: None,
            git_index_transaction: None,
            contained_file: None,
            timeout: EXEC_TIMEOUT,
            env: Vec::new(),
            env_remove: Vec::new(),
            live_only: false,
            trusted_launch: false,
            forward_path: false,
        }
    }

    /// For a mixed unstage, split the exact removals from the restorations.
    /// The producer writes all removal records first, across all path batches.
    #[must_use]
    pub fn mixed_index_removal_bytes(&self) -> Option<usize> {
        let input = self.stdin.as_deref()?;
        let removed: usize = input
            .split_inclusive(|b| *b == 0)
            .take_while(|record| record.starts_with(b"0 "))
            .map(<[u8]>::len)
            .sum();
        (removed > 0 && removed < input.len()).then_some(removed)
    }

    #[must_use]
    pub fn limited(mut self, max_output: usize, timeout: std::time::Duration) -> Self {
        self.max_output = max_output;
        self.timeout = timeout;
        self
    }
    #[must_use]
    pub fn drain_stdout(mut self) -> Self {
        self.stdout_limit = OutputLimit::Drain;
        self
    }

    #[must_use]
    pub fn with_stderr(mut self, max_stderr: usize) -> Self {
        self.max_stderr = max_stderr;
        self
    }

    #[must_use]
    pub fn with_stdin(mut self, stdin: Vec<u8>) -> Self {
        self.stdin = Some(stdin);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    /// `None` when the command ended without a status, such as by a signal.
    pub code: Option<i32>,
    /// Repository pin verification after the command finished.
    pub post_pin_error: Option<ExecError>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// Output past the cap was dropped.
    pub truncated: bool,
    /// The adapter interrupted the running command to enforce the cap.
    pub stopped_at_cap: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ExecError {
    #[error("{0}")]
    ScopeChanged(String),
    #[error("{0}")]
    Unresolved(String),
    #[error("the host could not be reached: {0}")]
    Unreachable(String),
    /// The program is not installed, or could not start.
    #[error("could not start the command: {0}")]
    Spawn(String),
    #[error("the command did not finish in time")]
    TimedOut,
    #[error("the command was cancelled")]
    Cancelled,
}

/// An SSH connection refused a command because all of its exec channels are in use.
pub const EXEC_CHANNELS_BUSY: &str = "too many active exec channels on this connection";
/// An SSH connection refused a command because too many channel opens are waiting.
pub const EXEC_OPENS_BUSY: &str = "too many channel opens are waiting on this host";

impl ExecError {
    /// The connection refused the command before opening its channel, so the host ran nothing.
    #[must_use]
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Unreachable(text) if text == EXEC_CHANNELS_BUSY || text == EXEC_OPENS_BUSY)
    }
}

/// Recheck the durable project at launch admission. Keep its guard until the native child
/// starts or the authenticated SSH channel queues the command.
pub type LocalSetupDispatch =
    Box<dyn FnOnce() -> BoxFuture<'static, Result<StoreLock, ExecError>> + Send>;

/// An execution lease pinned to the same machine or SSH connection.
pub trait BoundHostExec: Send + Sync + 'static {
    /// Identifies one authenticated SSH connection across bindings in this app process.
    fn ssh_connection_generation(&self) -> Option<u64> {
        None
    }

    /// Run an approved setup command inside the identified checkout on this binding.
    /// Adapters without a pinned working directory cannot dispatch it.
    fn run_worktree_setup_guarded(
        &self,
        _request: ExecRequest,
        _directory: String,
        _identity: DirIdentity,
        _dispatch: LocalSetupDispatch,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async {
            Err(ExecError::Unreachable(
                "Worktree setup is unavailable on this host.".into(),
            ))
        })
    }

    /// Connection whose filesystem supplied this binding's directory and file identities.
    fn ssh_connection(&self) -> Option<Arc<dyn SshConnection>> {
        None
    }

    /// Effective SSH login and route used to open this filesystem lease.
    fn ssh_binding(&self) -> Option<&str> {
        None
    }

    /// Host environment fallback for Git versions without the global config path query.
    fn default_git_ignore(&self) -> BoxFuture<'_, Result<Option<String>, ExecError>> {
        Box::pin(async { Ok(None) })
    }

    /// A receiver that becomes true after the peer closes an unresolved exec
    /// channel or its connection ends.
    fn pending_resolution(&self) -> Option<watch::Receiver<bool>> {
        None
    }

    fn dir_identity<'a>(
        &'a self,
        _path: &'a str,
    ) -> BoxFuture<'a, Result<Option<DirIdentity>, ExecError>> {
        Box::pin(async { Ok(None) })
    }

    /// Fingerprint the selected local Git index for the reviewed operation.
    fn fingerprint_git_index<'a>(
        &'a self,
        _path: &'a str,
    ) -> BoxFuture<'a, Result<GitIndexFingerprint, ExecError>> {
        Box::pin(async {
            Err(ExecError::Unreachable(
                "Git index fingerprinting is unavailable.".into(),
            ))
        })
    }

    /// Fingerprint a Git configuration file without transferring its contents.
    fn git_config_pin<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<PathPin, ExecError>> {
        Box::pin(async {
            Err(ExecError::ScopeChanged(
                "Git configuration cannot be verified on this host.".into(),
            ))
        })
    }

    fn inspect_file<'a>(
        &'a self,
        _path: &'a str,
    ) -> BoxFuture<'a, Result<Option<PinnedFile>, ExecError>> {
        Box::pin(async { Ok(None) })
    }

    fn path_absent<'a>(&'a self, _path: &'a str) -> BoxFuture<'a, Result<bool, ExecError>> {
        Box::pin(async { Ok(false) })
    }

    fn run_cancellable(
        &self,
        request: ExecRequest,
        cancel: Option<watch::Receiver<bool>>,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>>;

    /// As [`Self::run_cancellable`], for a caller that does not hold the project: `dispatch`
    /// takes it after the channel opens and keeps it until the command is queued, so a project
    /// removed or moved since the caller's review runs nothing.
    fn run_cancellable_guarded(
        &self,
        _request: ExecRequest,
        _cancel: Option<watch::Receiver<bool>>,
        _dispatch: LocalSetupDispatch,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async {
            Err(ExecError::Unreachable(
                "A guarded write is unavailable on this host.".into(),
            ))
        })
    }

    /// Reserve the integration branch with Git while applying its approved compare-and-swap.
    fn run_git_branch_merge(
        &self,
        _request: ExecRequest,
        _common: String,
        _destination: String,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async {
            Err(ExecError::Unreachable(
                "Reviewed merge is unavailable.".into(),
            ))
        })
    }

    /// As [`Self::run_git_branch_merge`], for a caller that does not hold the project:
    /// `dispatch` takes it after the channel opens and keeps it until the update is queued.
    fn run_git_branch_merge_guarded(
        &self,
        _request: ExecRequest,
        _common: String,
        _destination: String,
        _dispatch: LocalSetupDispatch,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async {
            Err(ExecError::Unreachable(
                "Reviewed merge is unavailable.".into(),
            ))
        })
    }

    /// Run a Git network operation with a private bare Git directory. Only the selected
    /// source's object database is available; repository transport configuration is excluded.
    fn run_git_transport(
        &self,
        _request: ExecRequest,
        _common: String,
        _sha256: bool,
        _dispatch: Option<LocalSetupDispatch>,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async {
            Err(ExecError::Unreachable(
                "Reviewed Git transport is unavailable on this host.".into(),
            ))
        })
    }

    /// Hold this local checkout's Git index and HEAD locks through dispatch
    /// pin verification, relocation and child exit.
    fn run_worktree_move(
        &self,
        _request: ExecRequest,
        _git_dir: String,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async {
            Err(ExecError::Unresolved(
                "guarded Git worktree move unavailable".into(),
            ))
        })
    }

    /// Run one reviewed argv in a pinned directory on the same admitted SSH lease.
    fn run_worktree_setup(
        &self,
        _request: ExecRequest,
        _directory: String,
        _identity: DirIdentity,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async {
            Err(ExecError::ScopeChanged(
                "Cannot verify the setup checkout.".into(),
            ))
        })
    }

    /// Dispatches a checkout mutation only while its parent run retains its grant.
    fn run_orchestrated(
        &self,
        _request: ExecRequest,
        _permit: crate::agents::OrchestrationPermit,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async {
            Err(ExecError::ScopeChanged(
                "This host cannot verify the run at Git dispatch.".into(),
            ))
        })
    }

    fn run(&self, request: ExecRequest) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        self.run_cancellable(request, None)
    }
}

/// Resolves on a cancellation signal or when its owner disappears.
pub async fn exec_cancelled(cancel: Option<watch::Receiver<bool>>) {
    if let Some(mut cancel) = cancel {
        let _ = cancel.wait_for(|value| *value).await;
    } else {
        std::future::pending::<()>().await;
    }
}

/// Runs an argv on a host with bounded output: a local process for This
/// computer, an SSH exec channel for a saved host (ADR 0043). This is the
/// narrow form the Projects use case needs; later users extend it.
/// Where a streaming call hands its output.
pub type ExecSink<'a> = &'a (dyn Fn(&[u8]) + Send + Sync);

/// Asks a running call to stop: the value turns `true` once. A dropped sender never stops it.
pub type StopSignal = watch::Receiver<bool>;

/// The caller's last word before a command is sent. The adapter awaits it once the program can
/// start (an SSH channel is open, a local permit is held) and sends the command in the very next
/// statement, with nothing awaited in between. `false` means send nothing and release the
/// channel or permit: the call ends as [`Run::NotSent`]. Whatever the caller decided on is read
/// inside this future, so a stop or a policy change that came while the adapter waited for a
/// channel or a permit is seen here.
pub type Dispatch = Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>;

/// A [`Dispatch`] that always allows the send, for a caller that has nothing to re-check.
#[must_use]
pub fn dispatch_always() -> Dispatch {
    Arc::new(|| Box::pin(async { true }))
}

/// How a stoppable call ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    Finished(ExecOutput),
    /// The [`Dispatch`] check said no at the last moment. Nothing was sent or started.
    NotSent,
    /// The call was stopped on request. `confirmed` is true only when the adapter knows the
    /// program and everything it started are gone. A caller that needs certainty checks again.
    Stopped {
        confirmed: bool,
    },
}

pub trait HostExec: Send + Sync + 'static {
    /// Bind a registered run's mutations to the admitted checkout and original SSH connection.
    fn bind_orchestrated<'a>(
        &'a self,
        _host: &'a HostRef,
        _checkout: &'a CheckedAgentCheckout,
        _permit: crate::agents::OrchestrationPermit,
    ) -> BoxFuture<'a, Result<Arc<dyn BoundHostExec>, ExecError>> {
        Box::pin(async {
            Err(ExecError::ScopeChanged(
                "Cannot verify the parent at SSH dispatch.".into(),
            ))
        })
    }

    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>>;

    fn bind<'a>(
        &'a self,
        _host: &'a HostRef,
        _live_only: bool,
    ) -> BoxFuture<'a, Result<Arc<dyn BoundHostExec>, ExecError>> {
        Box::pin(async { Err(ExecError::Spawn("host execution cannot be pinned".into())) })
    }

    fn is_live<'a>(&'a self, _host: &'a HostRef) -> BoxFuture<'a, Result<bool, ExecError>> {
        Box::pin(async { Ok(true) })
    }

    /// As [`HostExec::run_streaming`], and it ends early when `stop` turns `true`. The adapter
    /// then asks the program to end gracefully (the signal a terminal sends, so a `sudo` in front
    /// forwards it), waits a bound for it, and escalates to a kill only when `escalate` is set,
    /// which a caller never sets for a program started through `sudo`. An adapter that cannot
    /// do that drops the call and reports the stop unconfirmed. `dispatch` is awaited at the
    /// last moment before the command is sent (see [`Dispatch`]).
    fn run_stoppable<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
        sink: ExecSink<'a>,
        stop: StopSignal,
        escalate: bool,
        dispatch: Dispatch,
    ) -> BoxFuture<'a, Result<Run, ExecError>> {
        let _ = escalate;
        Box::pin(async move {
            // This default cannot split the open from the send, so it checks once before the call.
            if !dispatch().await {
                return Ok(Run::NotSent);
            }
            let mut stop = stop;
            let stopped = async {
                if stop.wait_for(|asked| *asked).await.is_err() {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                biased;
                () = stopped => Ok(Run::Stopped { confirmed: false }),
                done = self.run_streaming(host, request, sink) => done.map(Run::Finished),
            }
        })
    }

    /// As [`HostExec::run`], handing the output to `sink` as it arrives. The sink gets every
    /// byte and the result keeps none (`stdout` is empty): `max_output` does not apply, so
    /// the sink bounds what it holds, and the deadline still ends the call. An adapter that
    /// cannot stream runs the call whole, with the cap it has, and gives the sink its output
    /// once at the end.
    fn run_streaming<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
        sink: ExecSink<'a>,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            let mut output = self.run(host, request).await?;
            sink(&output.stdout);
            output.stdout.clear();
            Ok(output)
        })
    }
}

/// Why a folder cannot be used as a project, with the cause the view shows.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FolderProblem {
    #[error("the folder does not exist")]
    Missing,
    #[error("the path is not a folder")]
    NotADirectory,
    #[error("the folder cannot be read: {0}")]
    Unreadable(String),
    #[error("the host could not be asked: {0}")]
    Unreachable(String),
    /// The host, or a slow file system, did not answer in time. Asking
    /// again may work; the host may well be connected.
    #[error("the host did not answer in time")]
    TimedOut,
}

/// Looks at folders on a host. Read-only: nothing is created or changed.
pub trait HostFolders: Send + Sync + 'static {
    /// Discovers the family without authenticating or dialing a saved host.
    /// Adapters without a live-lease implementation refuse saved hosts.
    fn family_live<'a>(
        &'a self,
        host: &'a HostRef,
    ) -> BoxFuture<'a, Result<tauminus_domain::OsFamily, FolderProblem>> {
        match host {
            HostRef::Local => self.family(host),
            HostRef::Saved(_) => {
                Box::pin(async { Err(FolderProblem::Unreachable("not connected".to_owned())) })
            }
        }
    }

    /// How the host writes paths.
    fn family<'a>(
        &'a self,
        host: &'a HostRef,
    ) -> BoxFuture<'a, Result<tauminus_domain::OsFamily, FolderProblem>>;
    /// `Ok` when `path` is a folder the account can list.
    fn probe<'a>(
        &'a self,
        host: &'a HostRef,
        path: &'a tauminus_domain::HostPath,
    ) -> BoxFuture<'a, Result<(), FolderProblem>>;
    /// The account's home folder, where browsing starts.
    fn home<'a>(
        &'a self,
        host: &'a HostRef,
    ) -> BoxFuture<'a, Result<tauminus_domain::HostPath, FolderProblem>>;
    /// The folders directly inside `path`, one call per opened folder. At
    /// most [`MAX_SCAN`] entries are read; files are left out.
    fn list<'a>(
        &'a self,
        host: &'a HostRef,
        path: &'a tauminus_domain::HostPath,
    ) -> BoxFuture<'a, Result<FolderScan, FolderProblem>>;
}

/// Entries one [`HostFolders::list`] call reads at most, files included. A
/// folder with more is reported incomplete. Bounds memory and host time (E5).
pub const MAX_SCAN: usize = 100_000;

/// The folders found inside one folder, unsorted, as the host named them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FolderScan {
    pub folders: Vec<SubFolder>,
    /// `false` when the host held more than [`MAX_SCAN`] entries, so
    /// folders may be missing.
    pub complete: bool,
    /// Symbolic links left unfollowed past the adapter's cap: some of them
    /// may lead to folders that are not listed.
    pub links_skipped: usize,
}

/// One folder inside a listed folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SubFolder {
    /// The name as text. Host-written: hostile input (X7).
    pub name: String,
    /// `false` when the host's bytes were not valid text and `name` holds a
    /// replacement character, so joining it would name a different folder.
    pub exact_name: bool,
    /// A symbolic link that resolves to a folder.
    pub link: bool,
    /// Why the account cannot open it, when the host's own answer says so up
    /// front (the operating system on This computer). Such a folder is shown
    /// locked and is not picked or opened.
    pub denied: Option<String>,
    /// Why it probably cannot be opened, from the mode bits alone. A hint:
    /// an ACL or a group the account has that was not read can grant what the
    /// bits do not, so the row stays usable and the live check decides.
    pub likely_denied: Option<String>,
}

impl SubFolder {
    #[must_use]
    pub fn named(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            exact_name: true,
            link: false,
            denied: None,
            likely_denied: None,
        }
    }
}

/// An agent CLI preflight found on a host (4.5-R3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundAgent {
    /// The executable as the host names it, such as `/usr/local/bin/claude`.
    pub executable: String,
    pub version: Option<String>,
}

/// Why the host's agent CLIs could not be read.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("the agent CLIs of this host could not be checked: {0}")]
pub struct InventoryError(pub String);

/// The agent CLIs found on each host, from preflight (4.5-R3, 9.1-R2).
/// `None` means checked and not installed.
pub trait AgentInventory: Send + Sync + 'static {
    /// What the last check found. O(1), no host round trip.
    fn find<'a>(
        &'a self,
        host: &'a HostRef,
        cli: tauminus_domain::agent_launch::AgentCli,
    ) -> BoxFuture<'a, Result<Option<FoundAgent>, InventoryError>>;
    /// Revalidate the exact installed CLI and device grant at launch time.
    fn yolo_allowed<'a>(
        &'a self,
        _cli: tauminus_domain::agent_launch::AgentCli,
        _found: &'a FoundAgent,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async { false })
    }
    /// Checks this one agent on the host again and stores the result.
    fn refresh<'a>(
        &'a self,
        host: &'a HostRef,
        cli: tauminus_domain::agent_launch::AgentCli,
    ) -> BoxFuture<'a, Result<Option<FoundAgent>, InventoryError>>;
}

/// Metadata for a single path, returned by [`ProjectFs::stat`] and [`ProjectFs::lstat`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsStat {
    pub entry: RemoteEntry,
    /// File length when the filesystem actually reported it.
    pub known_size: Option<u64>,
    /// Hard-link count when reported by the OS (Unix local FS); a target with
    /// more than one hard link returns [`FsError::CannotReplace`] on replace.
    pub hard_links: Option<u64>,
}

/// What a failed publish or save says when its own cleanup failed too: the
/// staged file stays on the host. A caller that must tell the user whether the
/// file was removed looks for it in the error text, since that is all the port
/// carries; the adapters build the text with this prefix.
pub const STAGE_MAY_REMAIN: &str = "staged file may remain at";

/// Distinct errors returned by [`ProjectFs`] and [`HostFs`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum FsError {
    #[error("path escapes the project root")]
    EscapesRoot,
    #[error("not found: {0}")]
    NotFound(String),
    #[error("permission denied: {0}")]
    PermissionDenied(String),
    #[error("already exists: {0}")]
    AlreadyExists(String),
    #[error("not a directory: {0}")]
    NotADirectory(String),
    #[error("not a regular file: {0}")]
    NotAFile(String),
    /// The transport or filesystem cannot replace the destination atomically
    /// without removing it first or changing ownership, access restrictions,
    /// or hard links.
    #[error("cannot replace {path}: {reason}")]
    CannotReplace { path: String, reason: String },
    #[error("the directory has more than {0} entries")]
    TooManyEntries(usize),
    #[error("the host is not connected: {0}")]
    Disconnected(String),
    #[error("cross-device rename required")]
    CrossDevice,
    #[error("{0}")]
    Unsupported(String),
    /// Extra detail for a filesystem error whose variant has no message field.
    #[error("{primary}{detail}")]
    WithContext {
        #[source]
        primary: Box<Self>,
        detail: String,
    },
    #[error("{0}")]
    Io(String),
    /// The save's last check, made by the stage as it was about to rename,
    /// refused: the reason the host no longer allows it. The stage has
    /// removed its file and replaced nothing.
    #[error("{0}")]
    NotAdmitted(String),
}

/// The last check of an automatic save: the stage asks it right before it
/// sends the rename, with nothing awaited between. `Err` carries the reason
/// the host no longer allows the save.
pub type Admission = Box<dyn FnOnce() -> Result<(), String> + Send>;

/// Destination metadata used to select the staged file's permissions.
#[derive(Debug, Clone, Copy)]
pub struct PublishTarget {
    pub kind: EntryKind,
    /// Ordinary Unix permission bits for a regular file, when available.
    pub mode: Option<u32>,
}

/// How an action reaches a host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Transport {
    /// A request on the SFTP channel.
    Sftp,
    /// A command on an SSH exec channel, which the account's login shell reads.
    Exec,
}

impl Transport {
    /// How the action is named to a person and in a record.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Sftp => "SFTP",
            Self::Exec => "SSH exec",
        }
    }
}

/// One action on a host, said before it runs: how it gets there, the request
/// or the command with its path, and when it runs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HostAction {
    pub transport: Transport,
    /// The request or the command, with its path.
    pub action: String,
    /// The case it runs in, in words; `None` when it always runs.
    pub when: Option<String>,
}

impl HostAction {
    #[must_use]
    pub fn new(transport: Transport, action: impl Into<String>) -> Self {
        Self {
            transport,
            action: action.into(),
            when: None,
        }
    }

    /// The same action, run only in the case `when` says.
    #[must_use]
    pub fn when(mut self, when: impl Into<String>) -> Self {
        self.when = Some(when.into());
        self
    }

    /// One line: the transport, the action and the case. O(length).
    #[must_use]
    pub fn line(&self) -> String {
        match &self.when {
            Some(when) => format!("{}: {} ({when})", self.transport.label(), self.action),
            None => format!("{}: {}", self.transport.label(), self.action),
        }
    }
}

/// Unified host filesystem port implemented by the local filesystem adapter
/// (`tauminus-pty`) and the SFTP adapter (`tauminus-ssh`).
///
/// One shared contract test suite runs against both implementations (ADR 0041,
/// ADR 0010). Cleanup is available only through an owned staged file.
pub trait ProjectFs: Send + Sync + 'static {
    /// Whether this filesystem session can still be reused.
    fn is_open(&self) -> bool {
        true
    }
    /// Resolves when a filesystem session can no longer be reused.
    fn closed(&self) -> BoxFuture<'static, ()> {
        Box::pin(std::future::pending())
    }

    /// Opens a project root for one operation. Local adapters hold a directory
    /// handle; remote adapters enforce confinement to the resolved root per call.
    fn bind_root(self: Arc<Self>, root: &str)
    -> BoxFuture<'_, Result<Arc<dyn ProjectFs>, FsError>>;
    /// How this host spells and compares paths.
    fn family(&self) -> tauminus_domain::OsFamily;
    /// Resolves `path` to its canonical absolute path (`canonicalize` locally,
    /// `realpath` on SFTP).
    fn canonicalize<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<String, FsError>>;
    /// Follows symbolic links.
    fn stat<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<FsStat, FsError>>;
    /// Does not follow symbolic links.
    fn lstat<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<FsStat, FsError>>;
    /// Lists a directory without `.` and `..`, capped at 100 000 entries and
    /// 32 MiB of names (ADR 0010). Entries whose metadata cannot be read due
    /// to missing permissions are returned as [`EntryKind::NoAccess`].
    fn list<'a>(&'a self, dir: &'a str) -> BoxFuture<'a, Result<Vec<RemoteEntry>, FsError>>;
    /// Opens a regular file for handle-relative metadata and reads.
    fn open_read<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Box<dyn ProjectReadHandle>, FsError>>;
    /// Checks write permission on an existing file by opening it for write
    /// without truncation and closing it (ADR 0041 step 2).
    fn probe_writable<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(), FsError>>;
    /// What a [`ProjectFs::write_staged`] of `size` bytes to `staged_path`
    /// with `mode` does on the host, in order: every request and command up to
    /// the last byte written, for a caller that shows it before asking.
    /// `staged_path` may hold a placeholder for a name not picked yet: it is
    /// only formatted. Runs nothing.
    fn staged_write_actions(
        &self,
        staged_path: &str,
        size: u64,
        mode: Option<u32>,
    ) -> Vec<HostAction>;
    /// Exclusively creates a private stage, writes and flushes its contents,
    /// applies the requested permissions, and returns the owned stage.
    fn write_staged<'a>(
        &'a self,
        staged_path: &'a str,
        data: &'a [u8],
        mode: Option<u32>,
    ) -> BoxFuture<'a, Result<Box<dyn ProjectStage>, FsError>>;
    /// Stops an upload before further writes. Native adapters retain the stage through cleanup.
    fn write_staged_until<'a>(
        &'a self,
        staged_path: &'a str,
        data: &'a [u8],
        mode: Option<u32>,
        mut stop: watch::Receiver<()>,
    ) -> BoxFuture<'a, Result<Box<dyn ProjectStage>, FsError>> {
        Box::pin(async move {
            tokio::select! {
                biased;
                _ = stop.changed() => Err(FsError::NotAdmitted("Upload stopped".into())),
                result = self.write_staged(staged_path, data, mode) => result,
            }
        })
    }
    /// Streams the source into an exclusively created private stage and
    /// returns its owned handle after flushing and applying permissions.
    fn copy_to_staged<'a>(
        &'a self,
        from: &'a str,
        staged_to: &'a str,
        mode: Option<u32>,
    ) -> BoxFuture<'a, Result<Box<dyn ProjectStage>, FsError>>;
    /// Renames `from` to `to`, failing with [`FsError::AlreadyExists`] if `to`
    /// already exists.
    fn rename_no_replace<'a>(
        &'a self,
        from: &'a str,
        to: &'a str,
    ) -> BoxFuture<'a, Result<(), FsError>>;
    /// Atomically renames `from` onto `to`, replacing an existing file only
    /// when the transport supports atomic replace without deleting `to` first
    /// (`posix-rename@openssh.com` on SFTP, `rename` locally), owner/group ids
    /// match, and a local regular-file target has at most one hard link.
    /// Otherwise returns [`FsError::CannotReplace`] with `to` untouched.
    fn rename_replace<'a>(
        &'a self,
        from: &'a str,
        to: &'a str,
    ) -> BoxFuture<'a, Result<(), FsError>>;
    /// Creates a single new directory, failing with [`FsError::AlreadyExists`]
    /// if it already exists.
    fn mkdir<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(), FsError>>;
    /// As [`Self::mkdir`], with permissions: the folder is created with `mode`
    /// (the server's umask may remove bits, never add them). A filesystem that
    /// cannot say so, so the caller does not get a folder of the host's default
    /// mode by surprise.
    fn mkdir_with_mode<'a>(
        &'a self,
        _path: &'a str,
        _mode: u32,
    ) -> BoxFuture<'a, Result<(), FsError>> {
        Box::pin(async {
            Err(FsError::Unsupported(
                "this filesystem cannot create a folder with a mode".into(),
            ))
        })
    }
    /// Creates a single new empty regular file with `O_CREAT | O_EXCL`,
    /// failing with [`FsError::AlreadyExists`] if it already exists.
    fn create_empty_file<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<(), FsError>>;
    /// Whether a stage of this filesystem can be published by
    /// [`ProjectStage::publish_linked`]: the transport has the request
    /// (`hardlink@openssh.com` on SFTP, as the server advertised it). O(1),
    /// sends nothing.
    fn publishes_linked(&self) -> bool {
        false
    }
}

/// An owned stage that verifies its identity before publication or cleanup.
/// Dropping an unpublished stage attempts to clean it up.
pub trait ProjectStage: Send + Sync + 'static {
    fn stat(&self) -> &FsStat;
    /// Replace an existing destination if it still meets the publication policy.
    fn publish_replace(
        self: Box<Self>,
        to: &str,
        expected: PublishTarget,
    ) -> BoxFuture<'static, Result<(), FsError>> {
        self.publish_replace_if(to, expected, None)
    }
    /// [`Self::publish_replace`], asking `admit` after every other check and
    /// right before the rename is sent. A refusal removes the staged file and
    /// fails with [`FsError::NotAdmitted`].
    fn publish_replace_if(
        self: Box<Self>,
        to: &str,
        expected: PublishTarget,
        admit: Option<Admission>,
    ) -> BoxFuture<'static, Result<(), FsError>>;
    /// Publish only if the destination is absent.
    fn publish_no_replace(self: Box<Self>, to: &str) -> BoxFuture<'static, Result<(), FsError>>;
    /// Publish only if nothing is at `to`, by one `link(2)` from the staged
    /// file to `to` (`hardlink@openssh.com` on SFTP), which the server carries
    /// out or refuses whole: anything at `to` refuses it with
    /// [`FsError::AlreadyExists`], and nothing is ever replaced, on every
    /// filesystem. The staged name is removed afterwards. `Ok(false)`: published,
    /// and the staged name could not be removed, so it stays a second name of
    /// the published file. A failure removes the staged file as the other
    /// publishes do. [`FsError::Unsupported`] where the transport has no such
    /// request ([`ProjectFs::publishes_linked`]), still that variant when the
    /// removal of the staged file failed too.
    fn publish_linked(self: Box<Self>, _to: &str) -> BoxFuture<'static, Result<bool, FsError>> {
        Box::pin(async move {
            let unsupported = "this stage cannot be published by a hard link";
            Err(FsError::Unsupported(match self.discard().await {
                Ok(()) => unsupported.to_owned(),
                Err(error) => {
                    format!("{unsupported}; {STAGE_MAY_REMAIN} the staged path: {error}")
                }
            }))
        })
    }
    /// Gives the staged file the permissions `write_staged` was asked for now,
    /// rather than at publication, so the file can be run before it is
    /// published. A stage that cannot says so and stays private. Applying them
    /// twice is the same as once, and a discard afterwards still removes the file.
    fn apply_permissions(&mut self) -> BoxFuture<'_, Result<(), FsError>> {
        Box::pin(async {
            Err(FsError::Unsupported(
                "this stage applies its permissions at publication".into(),
            ))
        })
    }
    /// Flushes and closes the write handle now, rather than at publication. A
    /// file that is open for writing cannot be run on Linux (`ETXTBSY`), so a
    /// staged program is run only after this. The stage can still be published
    /// and discarded by its path afterwards. Applying permissions needs the
    /// handle, so it comes first. A filesystem with no such handle has nothing to do.
    fn finish_writing(&mut self) -> BoxFuture<'_, Result<(), FsError>> {
        Box::pin(async { Ok(()) })
    }
    fn discard(self: Box<Self>) -> BoxFuture<'static, Result<(), FsError>>;
}

/// One open file, used for both policy checks and the resulting content.
pub trait ProjectReadHandle: Send + Sync + 'static {
    fn stat(&self) -> BoxFuture<'_, Result<FsStat, FsError>>;
    fn read_at(&self, offset: u64, len: u64) -> BoxFuture<'_, Result<Vec<u8>, FsError>>;
    fn close(self: Box<Self>) -> BoxFuture<'static, Result<(), FsError>> {
        Box::pin(async move {
            drop(self);
            Ok(())
        })
    }
}

/// Resolves a [`HostRef`] to its [`ProjectFs`] handle (local filesystem for
/// This computer, cached SFTP session on the shared connection for saved hosts).
pub trait HostFs: Send + Sync + 'static {
    fn open<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<Arc<dyn ProjectFs>, FsError>>;

    /// A view may reuse an authenticated lease, never create one silently.
    fn open_live<'a>(
        &'a self,
        host: &'a HostRef,
    ) -> BoxFuture<'a, Result<Arc<dyn ProjectFs>, FsError>> {
        match host {
            HostRef::Local => self.open(host),
            HostRef::Saved(_) => Box::pin(async {
                Err(FsError::Disconnected(
                    "Listing needs a connection. Reconnect to continue.".into(),
                ))
            }),
        }
    }
}

/// Decoded editor text returned by [`FileCodec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFileText {
    pub text: String,
    pub encoding: tauminus_domain::project_files::FileEncoding,
    pub bom: bool,
}

/// Strict file encoding/decoding port backed by `tauminus-charset` so
/// `encoding_rs` stays confined to that adapter crate (`deny.toml`).
pub trait FileCodec: Send + Sync + 'static {
    fn decode(
        &self,
        bytes: &[u8],
        forced: Option<tauminus_domain::project_files::FileEncoding>,
    ) -> Result<DecodedFileText, String>;

    fn encode(
        &self,
        text: &str,
        encoding: tauminus_domain::project_files::FileEncoding,
        bom: bool,
    ) -> Result<Vec<u8>, String>;
}

/// Why the hook journal of a host could not be read (ADR 0037).
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EventSourceError {
    #[error("the host is not connected")]
    NotConnected,
    /// `journal.lock` stayed held on the host past its wait; a later try
    /// can succeed.
    #[error("the journal on the host is busy")]
    Busy,
    /// A journal file or folder is a link, another user's, or open to
    /// others, or the helper is missing.
    #[error("the journal on the host was refused: {0}")]
    Refused(String),
    #[error("the journal stream failed: {0}")]
    Failed(String),
}

/// The bytes of a host's hook journal as `tauminus-guard journal` prints
/// them: a start line, then the journal from the position asked for.
pub trait JournalStream: Send + 'static {
    /// The next bytes, `Ok(None)` once the stream ended (the link dropped).
    /// The reader asks only when its channel has room, so a slow consumer
    /// holds this stream back and never a hook on the host.
    fn next(&mut self) -> BoxFuture<'_, Result<Option<Vec<u8>>, EventSourceError>>;
}

/// The hook journal of each host (ADR 0037, D47): one stream per host over
/// one exec channel, from the reader's stored position.
pub trait AgentEventSource: Send + Sync + 'static {
    /// `from` is the stored position, `None` to read from the start.
    fn open<'a>(
        &'a self,
        host: &'a HostRef,
        from: Option<tauminus_domain::agent_journal::Position>,
    ) -> BoxFuture<'a, Result<Box<dyn JournalStream>, EventSourceError>>;
}

/// Where the guard helper (`tauminus-guard`) is on a host, when the app
/// knows. The helper writes the hook journal and streams it, so the launch
/// plans a status hook and a journal reader starts only where this answers.
/// What a look for the helper of a host found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Located {
    /// The verified helper's absolute path.
    Verified(String),
    /// Confirmed absence: the server said no such file for the helper's file
    /// or a folder on the way to it. Nothing else is `None`.
    None,
    /// Something is at the helper's path and is definitively not a helper this
    /// app runs: its `version` run ended with a wrong line or a non-zero exit,
    /// or the server reported attributes that rule it out (not a regular file,
    /// another owner, a group or other write bit, no execute bit, empty), on the
    /// file or a folder on the way. Never a kept verdict: each is from a look
    /// made for this call.
    Unusable,
    /// Something is at the helper's path and could not be verified: the server
    /// left out an attribute the check needs, or the path cannot be run as a
    /// plain word. No verdict on the file, and it is tried again.
    Inconclusive,
    /// The look failed (a dropped channel, an error, the timeout): nothing is
    /// known, and it is tried again.
    Unknown,
}

pub trait HelperLocator: Send + Sync + 'static {
    /// The absolute path of the helper on `host`, `None` when none is known to
    /// be installed there.
    fn path<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Option<String>>;

    /// As [`Self::path`], telling confirmed absence, an unusable file and an
    /// unverifiable one from a look that failed. The default reads
    /// [`Self::path`], which cannot tell them apart, so it never says
    /// [`Located::None`] or [`Located::Unusable`]: no path is
    /// [`Located::Inconclusive`].
    fn locate<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Located> {
        Box::pin(async move {
            match self.path(host).await {
                Some(path) => Located::Verified(path),
                None => Located::Inconclusive,
            }
        })
    }

    /// Forgets what is kept of `host`, so the next [`Self::path`] looks at the
    /// host again: an install ended there, and what it saw (a helper put there,
    /// a home that runs nothing) must not lose to a verdict from before it. A
    /// look that began before the forget does not keep its verdict.
    fn forget(&self, _host: &HostRef) {}
}

/// An agent's pane, as a process check names it: the session and the pane
/// with the pid its process had at launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessTarget {
    pub key: tauminus_domain::SessionKey,
    pub pane: tauminus_domain::LaunchPane,
}

/// What a process check found for one pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessVerdict {
    /// The pane is there and runs the process it had at launch.
    Running,
    /// The process is gone: the pane or its session ended, a new process runs
    /// in the pane (`respawn-pane`), or the host's server restarted. `code`
    /// and `signal` are what the host kept of its end, which is something only
    /// where dead panes are kept (`remain-on-exit`, never set by the app).
    Ended {
        code: Option<i32>,
        signal: Option<i32>,
    },
}

/// Whether the processes of agents still run, one answer per target, from the
/// host itself over a verified link. An error is a host that could not be
/// asked, which is no evidence.
pub trait ProcessCheck: Send + Sync + 'static {
    /// One check of every `targets` of `host`, which are all on that host.
    fn check<'a>(
        &'a self,
        host: &'a HostRef,
        targets: &'a [ProcessTarget],
    ) -> BoxFuture<'a, Result<Vec<(tauminus_domain::SessionKey, ProcessVerdict)>, AgentRuntimeError>>;
}

/// What the journal reader passes on, in journal order, through a channel
/// bounded at [`tauminus_domain::agent_journal::EVIDENCE_CAPACITY`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum JournalItem {
    /// A named tool from a validated `PreToolUse` hook. Its host report is advisory.
    ToolCall {
        agent: tauminus_domain::agent_launch::LaunchToken,
        name: String,
        observed: std::time::Instant,
        restart: u64,
    },
    /// A hook event of a watched agent, and the position after its line.
    Evidence {
        agent: tauminus_domain::agent_launch::LaunchToken,
        evidence: Evidence,
        position: tauminus_domain::agent_journal::Position,
        /// How many verified restarts of the journal the reader had passed when
        /// it decoded this line: a row that applied it is past those restarts.
        restart: u64,
    },
    /// Numbers were skipped before this agent's next line: evidence was
    /// lost. The session is stale, with the gap named, until that next line
    /// arrives as the following [`JournalItem::Evidence`].
    Gap {
        agent: tauminus_domain::agent_launch::LaunchToken,
        last: u64,
        next: u64,
    },
    /// The journal is read again from the start: per-agent numbers may
    /// restart, and the host's sessions are stale until their next event. `restart`
    /// is the count of verified restarts this one made, which a row compares with
    /// the restarts its applied lines were decoded after: a row whose lines
    /// followed this restart is already past it.
    Restarted { restart: u64 },
    /// Every line since the stored position is read, and with it each
    /// session's last state (4.6-R11): what follows is new.
    CaughtUp {
        position: tauminus_domain::agent_journal::Position,
    },
}

/// What the journal reader passed for one launch before the launch was watched,
/// kept in order and given to the row when it exists
/// ([`crate::agents::AgentSessions::replay`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Replay {
    /// A line, and how many restarts of the journal had been passed when it was
    /// decoded.
    Evidence(Evidence, u64),
    /// The verified restart of the journal that is number `.0`: the numbers of
    /// what followed are a new baseline.
    Restarted(u64),
    /// Events of this launch were dropped to a cap before this point.
    Gap,
}

/// Why the runtime could not start or reach an agent session.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AgentRuntimeError {
    /// No runtime can start agent sessions in this build or on this host.
    #[error("agent sessions cannot be started here: {0}")]
    Unavailable(String),
    /// The runtime holds no session with this key any more.
    #[error("the runtime holds no such session")]
    NotFound,
    #[error("the agent session could not be started: {0}")]
    Failed(String),
    /// The request reached the host and what came of it is not known: the
    /// session may exist. Not [`AgentRuntimeError::Unavailable`], which says
    /// nothing was done.
    #[error("the agent session may exist on the host: {0}")]
    MayExist(String),
    /// The host has as many unconfirmed starts as the runtime keeps, so no
    /// start is sent: nothing was done. Not [`AgentRuntimeError::MayExist`],
    /// which is about this start.
    #[error("too many agent starts on this host are unconfirmed: {reason}")]
    Full {
        reason: String,
        /// Capacity recovery and the ensuing retry belong to this login.
        host_binding: Option<String>,
    },
}

/// A session an unconfirmed start made, found by its own token: what the use
/// case needs to list it as a row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reconciled {
    pub cli: tauminus_domain::agent_launch::AgentCli,
    pub folder: Option<String>,
    /// The project of the start that made the session, as that start gave it.
    pub project: Option<tauminus_domain::ProjectId>,
    pub started: AgentStarted,
}

/// A saved host link for an agent launch. Reconnects keep the channel;
/// removing and restoring the host creates a different one, even for the same ID.
#[derive(Debug, Clone)]
pub struct AgentLink(pub watch::Receiver<()>, pub Option<TaskAgentPin>);

/// Native identity verified for the checkout where a user chose to start an agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskAgentPin {
    /// Git selected on the bound POSIX host before the task process enters its checkout.
    pub posix_git: Option<String>,
    pub symbolic_head: String,
    pub directory: DirIdentity,
    pub git_link: DirIdentity,
    pub git_dir: DirIdentity,
    pub common_dir: DirIdentity,
    pub connection: Option<u64>,
    /// The selected worktree's registration and symbolic HEAD, captured from the bound host.
    pub registration: Vec<PathPin>,
}

impl TaskAgentPin {
    pub(crate) fn valid_posix_git(path: &str) -> bool {
        path.strip_prefix('/').is_some_and(|absolute| {
            absolute
                .split('/')
                .all(|part| !matches!(part, "" | "." | ".."))
                && !absolute.chars().any(char::is_control)
        })
    }

    /// Native identities in the order checked by both platform launchers.
    #[must_use]
    pub fn file_ids(&self) -> [String; 4] {
        [self.directory, self.git_link, self.git_dir, self.common_dir]
            .map(|id| format!("{}:{}", id.device, id.inode))
    }

    /// Recheck the actual cwd and registration in the foreground or tmux pane process.
    /// Paths, expectations and the user's argv remain separate shell arguments.
    #[must_use]
    pub fn posix_argv(&self, argv: &[String]) -> Vec<String> {
        const CHECK: &str = concat!(
            r#"git=$1; shift; "#,
            r#"stat=/usr/bin/stat; test -x "$stat" || stat=/bin/stat; "#,
            r#"ident() { "$stat" -Lc '%d:%i' -- "$1" 2>/dev/null || "$stat" -Lf '%d:%i' "$1"; }; "#,
            r#"n=$1; shift; "#,
            r#"while test "$n" -gt 0; do k=$1; p=$2; id=$3; sum=$4; shift 4; "#,
            r#"test "$(ident "$p")" = "$id" || exit 97; "#,
            r#"if test "$k" = f; then test -f "$p" && ! test -L "$p" || exit 97; "#,
            r#"v=$(/usr/bin/head -c 65537 <"$p" | { if test -x /usr/bin/sha256sum; then /usr/bin/sha256sum; else /usr/bin/shasum -a 256; fi; }) && test "${v%% *}" = "$sum" && test "$(ident "$p")" = "$id" || exit 97; "#,
            r#"else test "$k" = d && test -d "$p" || exit 97; fi; n=$((n-1)); done; "#,
            r#"test "$(ident .)" = "$1" && test -f .git && test ! -L .git && test "$(ident .git)" = "$2" || exit 97; "#,
            r#"m=$("$git" rev-parse --path-format=absolute --show-toplevel --absolute-git-dir --git-common-dir --symbolic-full-name HEAD 2>/dev/null) || exit 97; "#,
            r#"printf '%s\n' "$m" | { IFS= read -r w && IFS= read -r a && IFS= read -r c && IFS= read -r b && test "$b" = "$5" && test "$(ident "$w")" = "$1" && test "$(ident "$a")" = "$3" && test "$(ident "$c")" = "$4"; } || exit 97; "#,
            r#"shift 5; exec "$@""#,
        );
        let Some(git) = self
            .posix_git
            .as_deref()
            .filter(|p| Self::valid_posix_git(p))
        else {
            return vec!["/bin/sh".into(), "-c".into(), "exit 97".into()];
        };
        let identity = |id: &DirIdentity| format!("{}:{}", id.device, id.inode);
        let mut result = vec![
            "/bin/sh".into(),
            "-c".into(),
            format!(
                "unset {} || exit 97; {CHECK}",
                crate::project_git::REPOSITORY_SELECTORS.join(" ")
            ),
            "tauminus-worktree".into(),
            git.into(),
            self.registration.len().to_string(),
        ];
        for pin in &self.registration {
            let words = match pin {
                PathPin::Dir { path, id } => ["d".into(), path.clone(), identity(id), "-".into()],
                PathPin::FileSnapshot { path, id, sha256 } => {
                    ["f".into(), path.clone(), identity(id), sha256.clone()]
                }
                PathPin::Absent { .. } | PathPin::RemoteGitConfig { .. } => {
                    return vec!["/bin/sh".into(), "-c".into(), "exit 97".into()];
                }
            };
            result.extend(words);
        }
        result.extend(self.file_ids());
        result.push(self.symbolic_head.clone());
        result.extend_from_slice(argv);
        result
    }
}

impl AgentLink {
    #[must_use]
    pub fn retired(&self) -> bool {
        self.0.has_changed().is_err()
    }
}

impl PartialEq for AgentLink {
    fn eq(&self, other: &Self) -> bool {
        self.0.same_channel(&other.0) && self.1 == other.1
    }
}

impl Eq for AgentLink {}

/// The authority attached to the original launch, also used when settling a lost reply.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentOrchestration {
    Parent(crate::agents::OrchestrationStart),
    Worker(tauminus_domain::SessionKey),
}

/// The receiver uses the same SSH connection that supplied these filesystem identities.
#[derive(Clone)]
pub struct CheckedAgentCheckout {
    pub(crate) run_capture: Option<Arc<crate::agents::run_requests::RunCapture>>,
    pub pins: Vec<PathPin>,
    pub(crate) project: Option<Arc<crate::projects::SavedProjectBinding>>,
    pub(crate) root_directories: Vec<tauminus_domain::agent_orchestration::OrchestrationDirectory>,
    host_binding: Option<String>,
    connection: Option<Arc<dyn SshConnection>>,
}

impl CheckedAgentCheckout {
    pub(crate) fn new(
        pins: Vec<PathPin>,
        connection: Option<Arc<dyn SshConnection>>,
        host_binding: Option<String>,
        project: Arc<crate::projects::SavedProjectBinding>,
        root_directories: Vec<tauminus_domain::agent_orchestration::OrchestrationDirectory>,
    ) -> Self {
        Self {
            run_capture: None,
            pins,
            connection,
            host_binding,
            project: Some(project),
            root_directories,
        }
    }

    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn for_test_directory(path: &str) -> Self {
        Self {
            run_capture: None,
            pins: vec![PathPin::Dir {
                path: path.to_owned(),
                id: DirIdentity {
                    device: 1,
                    inode: 1,
                },
            }],
            connection: None,
            host_binding: None,
            project: None,
            root_directories: vec![
                tauminus_domain::agent_orchestration::OrchestrationDirectory {
                    path: path.to_owned(),
                    device: 1,
                    inode: 1,
                },
            ],
        }
    }

    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn with_test_binding(mut self, binding: &str) -> Self {
        self.host_binding = Some(binding.to_owned());
        self
    }

    /// Stable across reconnects to the same saved login.
    #[must_use]
    pub fn host_binding(&self) -> Option<&str> {
        self.host_binding.as_deref()
    }

    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn for_test_connection(
        mut self,
        connection: Arc<dyn SshConnection>,
        binding: &str,
    ) -> Self {
        self.connection = Some(connection);
        self.host_binding = Some(binding.to_owned());
        self
    }

    pub(crate) fn uses_connection(&self, actual: &Arc<dyn SshConnection>) -> bool {
        self.connection
            .as_ref()
            .is_some_and(|validated| Arc::ptr_eq(validated, actual))
    }
}

impl fmt::Debug for CheckedAgentCheckout {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CheckedAgentCheckout")
            .field("pins", &self.pins)
            .finish_non_exhaustive()
    }
}

impl PartialEq for CheckedAgentCheckout {
    fn eq(&self, other: &Self) -> bool {
        self.pins == other.pins
            && self.project == other.project
            && self.root_directories == other.root_directories
            && self.host_binding == other.host_binding
            && match (&self.connection, &other.connection) {
                (Some(left), Some(right)) => Arc::ptr_eq(left, right),
                (None, None) => true,
                _ => false,
            }
    }
}

impl Eq for CheckedAgentCheckout {}

/// What to start: one agent CLI in a new runtime session (spec 9.1-R1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentStart {
    pub host: HostRef,
    /// The login of the first dispatch when retrying after capacity recovery.
    pub retry_binding: Option<String>,
    /// The saved link this request was made on, when managed by the host monitor.
    pub link: Option<AgentLink>,
    pub cli: tauminus_domain::agent_launch::AgentCli,
    /// How the agent handles tool approvals (spec 27-R1, 27-R2, 27-R3).
    pub mode: tauminus_domain::agent_launch::AgentMode,
    /// The user's arguments, as words. The adapter plans the launch and
    /// refuses arguments that turn approvals off (27-R7).
    pub args: Vec<String>,
    /// The folder the agent starts in, in the host's spelling.
    pub folder: Option<String>,
    /// The executable of a custom command; ignored for the others.
    pub executable: Option<String>,
    /// The conversation to resume (1-R15), `None` for a new one.
    pub resume: Option<tauminus_domain::AgentRef>,
    /// A recovered process belongs to its original project and grant decision.
    pub project: Option<tauminus_domain::ProjectId>,
    pub orchestration: Option<AgentOrchestration>,
    pub worker_dispatch: Option<crate::agents::WorkerDispatch>,
    /// Project and working-directory identities checked when the worker actually runs.
    pub checked_checkout: Option<CheckedAgentCheckout>,
}

/// A started agent session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentStarted {
    /// The runtime found this process after an earlier start lost its reply.
    /// Recovery preserves its identity and cannot authorize a new receiver.
    pub recovered: bool,
    /// The approval mode carried by the launched process's arguments.
    pub mode: Option<tauminus_domain::agent_launch::AgentMode>,
    /// The runtime launch token exported as `TAUMINUS_SESSION`.
    pub session: Option<tauminus_domain::agent_launch::LaunchToken>,
    /// The new runtime session: the record's identity.
    pub key: tauminus_domain::SessionKey,
    /// The launch's key, as `TAUMINUS_AGENT`: the journal names the launch
    /// by it.
    pub agent: tauminus_domain::agent_launch::LaunchToken,
    /// The agent's conversation reference, when the launch gave the
    /// conversation an id of its own (Claude Code, `--session-id`): what a
    /// resume names. `None` for an agent whose reference cannot be known at
    /// launch.
    pub conversation: Option<tauminus_domain::AgentRef>,
    /// The pane the agent runs in and the pid of its process, `None` when the
    /// host could not say or could not verify the pane. A cancel goes to this
    /// pane and no other, and only while the pane's process is that pid: the
    /// session's active pane may
    /// be another window's.
    pub pane: Option<tauminus_domain::LaunchPane>,
    /// The creation second the host's own runtime reported for the session
    /// (`#{session_created}` of tmux), `0` when it could not be had: what the
    /// record's start order is timed by.
    pub witness: u64,
    /// Milliseconds observed on the creating host before returning the tmux reply.
    /// Zero when only the server's creation second is known.
    pub created_millis: u32,
}

/// Starts agent CLIs in runtime sessions and reaches them by key (ADR 0044).
/// It has no way to end a session on purpose: a start that is in doubt is
/// listed or retried, never ended, since the user may have attached the
/// session it may have made.
/// The adapter plans the launch (`tauminus-agents`), makes the session on an
/// exec channel, which never asks for agent forwarding, and puts no vault
/// secret in the environment (27-R8). A session that attaches later does so
/// flagged as an agent's ([`crate::AttachRequest::agent`]).
pub trait AgentRuntime: Send + Sync + 'static {
    fn start<'a>(
        &'a self,
        start: &'a AgentStart,
    ) -> BoxFuture<'a, Result<AgentStarted, AgentRuntimeError>>;

    /// Sends the agent CLI's own cancel key to the session: the user asked
    /// to stop the turn. Not a send the gate checks: the user gave it for
    /// this session. `cli` is the agent the record names, `None` for a
    /// session found without a launch of Tauminus. `launch` is the record's
    /// launch key: the key goes only to a pane that carries it, with the id
    /// and pid `pane` holds, so a record without one sends nothing.
    fn cancel<'a>(
        &'a self,
        key: &'a tauminus_domain::SessionKey,
        cli: Option<tauminus_domain::agent_launch::AgentCli>,
        pane: Option<tauminus_domain::LaunchPane>,
        launch: Option<&'a tauminus_domain::agent_launch::LaunchToken>,
    ) -> BoxFuture<'a, Result<(), AgentRuntimeError>>;

    /// Settles the oldest unconfirmed start of `host` by its own token, for
    /// a start that found the host full ([`AgentRuntimeError::Full`]).
    /// `Ok(Some)` is a session such a start made and nothing lists: the caller
    /// records it as a row. It is never ended, since the user may have found
    /// it through the host's sessions and attached it. A start that made no
    /// session is dropped and the next is tried. `Ok(None)` is none left, and
    /// an error is a host that cannot be asked, with the entry kept.
    fn reconcile_one<'a>(
        &'a self,
        host: &'a HostRef,
        host_binding: Option<&'a str>,
    ) -> BoxFuture<'a, Result<Option<Reconciled>, AgentRuntimeError>>;

    /// A link of the host was removed. Forget its pending attempts while
    /// preserving attempts on a live replacement link with the same host ID.
    fn host_removed(&self, host: &HostRef);

    /// The pane the session's agent runs in, asked of the host when a start
    /// could not say: the one pane of the session that carries `launch`, the
    /// launch key the start tagged its pane with, with the pid of the process
    /// in it. `None` when no pane does (the agent's pane ended and a shell is
    /// what is left) or when `launch` is `None`. The binding of a cancel is the
    /// server's identity, the pane's id and the pane's pid; the tag defends
    /// against mistakes only, since the launch key is in the session's
    /// environment. A cancel is never sent to "the active pane" or to "the
    /// only pane".
    fn locate_pane<'a>(
        &'a self,
        key: &'a tauminus_domain::SessionKey,
        launch: Option<&'a tauminus_domain::agent_launch::LaunchToken>,
    ) -> BoxFuture<'a, Result<Option<tauminus_domain::LaunchPane>, AgentRuntimeError>>;
}

/// A key an agent CLI stops its turn on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancelKey {
    Escape,
    CtrlC,
}

impl CancelKey {
    /// The name tmux's `send-keys` knows the key by.
    #[must_use]
    pub const fn tmux_name(self) -> &'static str {
        match self {
            Self::Escape => "Escape",
            Self::CtrlC => "C-c",
        }
    }
}

/// One agent launch for tmux on a saved host. The planner already checked
/// the arguments, and the host side checks the shape again before it sends
/// anything: it is the one that puts the words on a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentTmuxStart {
    /// The name of the new tmux session. Never a way to find it again.
    pub name: tauminus_domain::SessionName,
    /// The folder the session starts in, in the host's spelling.
    pub folder: Option<String>,
    /// `TAUMINUS_SESSION`: the session's own token, also how a lost reply is
    /// found again.
    pub session: tauminus_domain::agent_launch::LaunchToken,
    /// `TAUMINUS_AGENT`: the launch's key in the journal.
    pub agent: tauminus_domain::agent_launch::LaunchToken,
    /// `TAUMINUS_AGENT_CLI`: which agent CLI the session runs, by its closed id,
    /// so a later run of the app that finds the session after a restart knows
    /// it. Never text the user wrote.
    pub cli: tauminus_domain::agent_launch::AgentCli,
    /// The executable first, then its arguments, as words.
    pub argv: Vec<String>,
    /// Authority and checkout evidence for a project worker.
    pub worker_dispatch: Option<crate::agents::WorkerDispatch>,
    pub checked_checkout: Option<CheckedAgentCheckout>,
}

/// A tmux session the host made for an agent: the key and the creation
/// second the host's own server reported.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentTmuxCreated {
    pub key: tauminus_domain::SessionKey,
    pub witness: u64,
    /// Milliseconds observed on the creating host before returning the tmux reply.
    /// Zero when only the server's creation second is known.
    pub created_millis: u32,
    /// The pane the new session's program runs in, with the pid of its
    /// process, once the host tagged it and read the tag back. `None` when it
    /// could not.
    pub pane: Option<tauminus_domain::LaunchPane>,
}

/// What decides whether an agent may start on a saved host, and for how long
/// that decision holds. The decision is made again for every start, at the
/// start, and a start that has not been sent when it goes stale is not sent.
pub trait AgentAdmission: Send + Sync + 'static {
    /// Decides now. `Ok` carries the fence of the decision. `Err` is the
    /// reason the host takes no agent now, such as a host that was removed; a
    /// host whose state cannot be read is refused too.
    fn admit<'a>(
        &'a self,
        host: &'a tauminus_domain::HostId,
    ) -> BoxFuture<'a, Result<AdmissionFence, AgentRuntimeError>>;
}

/// Why a command was not queued under a fence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withheld {
    /// The saved hosts changed after the decision was read.
    Stale,
    /// The transport could not take the command at once: its send queue is
    /// full. Nothing was queued.
    Busy,
}

/// The mark of one decision of an [`AgentAdmission`].
///
/// The invariant: a command goes to the host only if no change of the saved
/// hosts came before it was queued, and the check and the queueing are one
/// step relative to every change. The list publishes a change (it becomes the
/// list in force and the revision moves) while holding `order`; a start holds
/// `order` from its check of the revision to the end of the single poll that
/// queues its command, a poll that never waits. So a host removed or changed
/// is either published before the check, and the command is not queued, or
/// after the command was queued, which is a start that was admitted. No lock is held
/// across an await, and none across any I/O.
#[derive(Debug, Clone)]
pub struct AdmissionFence {
    revision: watch::Receiver<u64>,
    order: Arc<std::sync::Mutex<()>>,
    pub(crate) orchestration: Option<crate::agents::OrchestrationPermit>,
}

impl AdmissionFence {
    /// A fence over `revision`, read with the decision it marks, and the
    /// `order` lock the list publishes its changes under.
    #[must_use]
    pub const fn new(revision: watch::Receiver<u64>, order: Arc<std::sync::Mutex<()>>) -> Self {
        Self {
            revision,
            order,
            orchestration: None,
        }
    }

    /// Resolves when the decision may no longer hold.
    pub async fn stale(mut self) {
        // A sender that is gone leaves nothing to decide against: stale too.
        let _ = self.revision.changed().await;
    }

    /// Queues the command `queue` builds, if the decision still holds: the
    /// check of the revision and one poll of `queue` happen under the order
    /// lock. `queue` must queue its command on that first poll and may not
    /// wait; a future that does not finish in one poll is dropped, which
    /// sends nothing (the exec future's contract), and is [`Withheld::Busy`].
    ///
    /// # Errors
    /// [`Withheld`], with nothing queued.
    pub fn enqueue<T>(&self, queue: impl std::future::Future<Output = T>) -> Result<T, Withheld> {
        enqueue(self, queue)
    }
}

impl QueueFence for AdmissionFence {
    fn hold(&self, queue: &mut dyn FnMut()) -> Result<(), Withheld> {
        let _order = self
            .order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.revision.has_changed().unwrap_or(true) {
            return Err(Withheld::Stale);
        }
        if let Some(permit) = &self.orchestration {
            return permit.dispatch(queue);
        }
        queue();
        Ok(())
    }
}

/// A decision remote requests go out under, and the lock its source publishes
/// a change under. A request is queued only while the decision holds, and the
/// check and the queueing are one step relative to every change: a change is
/// published either before the check, and nothing is queued, or after the
/// request was queued.
pub trait QueueFence: Send + Sync {
    /// Runs `queue` under the lock, if the decision still holds. `queue` must
    /// not wait: it only puts a request on the transport's send queue.
    ///
    /// # Errors
    /// [`Withheld::Stale`] when the decision no longer holds: `queue` did not run.
    fn hold(&self, queue: &mut dyn FnMut()) -> Result<(), Withheld>;
}

/// Polls `queue` once under `fence`, a poll that never waits, and returns what
/// it gave. A future still pending after it is [`Withheld::Busy`] and dropped,
/// which sends nothing: for a future that queues its request whole on the
/// first poll and is ready then (the exec future's contract).
///
/// # Errors
/// [`Withheld`], with nothing queued.
pub fn enqueue<T>(
    fence: &(impl QueueFence + ?Sized),
    queue: impl std::future::Future<Output = T>,
) -> Result<T, Withheld> {
    let mut queue = std::pin::pin!(queue);
    let mut first = None;
    fence.hold(&mut || {
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        first = Some(queue.as_mut().poll(&mut context));
    })?;
    match first {
        Some(std::task::Poll::Ready(done)) => Ok(done),
        Some(std::task::Poll::Pending) | None => Err(Withheld::Busy),
    }
}

/// Sends a request under `fence` and waits for its reply outside it: the
/// first poll of `request` queues the request and runs under the fence's lock,
/// and every later poll, the wait for the reply, runs after the lock is let
/// go. `request` must put its request on the send queue in its first poll
/// without waiting (an SFTP request does). No fence sends as it is.
///
/// # Errors
/// [`Withheld::Stale`] when the decision no longer holds: nothing was sent.
pub async fn submit<F: std::future::Future>(
    fence: Option<&dyn QueueFence>,
    request: F,
) -> Result<F::Output, Withheld> {
    let mut request = std::pin::pin!(request);
    if let Some(fence) = fence {
        let mut first = None;
        fence.hold(&mut || {
            let mut context = std::task::Context::from_waker(std::task::Waker::noop());
            first = Some(request.as_mut().poll(&mut context));
        })?;
        if let Some(std::task::Poll::Ready(done)) = first {
            return Ok(done);
        }
    }
    Ok(request.await)
}

/// The tmux of a host, as far as agent sessions need it: start one running
/// an agent, and send a key to one by its verified key. Never attaches and
/// never opens a shell channel, so no agent forwarding is asked for.
pub trait AgentTmux: Send + Sync + 'static {
    /// Resolves the SSH route, account and identity used by this saved host.
    fn login_binding<'a>(
        &'a self,
        host: &'a tauminus_domain::HostId,
    ) -> BoxFuture<'a, Result<String, AgentRuntimeError>>;

    /// Makes a detached session that runs `start.argv`. A saved-host lease must
    /// match `host_binding` before the create is queued.
    fn start<'a>(
        &'a self,
        host: &'a HostRef,
        link: Option<&'a AgentLink>,
        host_binding: Option<&'a str>,
        start: &'a AgentTmuxStart,
    ) -> BoxFuture<'a, Result<AgentTmuxCreated, AgentRuntimeError>>;

    /// Sends `key` to `pane` of the session `session` names, after the host's
    /// server confirmed its instance and id and that the pane is still in it.
    /// [`AgentRuntimeError::NotFound`] when the session or the pane is gone or
    /// another server holds that id: nothing is sent. Without a pane nothing is
    /// sent either, since the session's active pane may be another's, and the
    /// server sends only to a pane with that id and pid that carries the
    /// `launch` key the start tagged it with.
    fn send_key<'a>(
        &'a self,
        session: &'a tauminus_domain::SessionKey,
        pane: Option<tauminus_domain::LaunchPane>,
        key: CancelKey,
        launch: &'a tauminus_domain::agent_launch::LaunchToken,
    ) -> BoxFuture<'a, Result<(), AgentRuntimeError>>;

    /// Looks, on the verified path, for the session a start made with
    /// `session` as its `TAUMINUS_SESSION`, whatever its name is now. `Some`
    /// is that session, alive; `None` is a host that listed its sessions and
    /// none carries the token; an error is a host that could not be asked,
    /// which settles nothing. The pane of a session found is the one that
    /// carries `agent`, the start's launch key. A saved-host lookup must use the
    /// original login. Only a checked launch also requires proof of its final exec.
    fn find<'a>(
        &'a self,
        host: &'a HostRef,
        link: Option<&'a AgentLink>,
        host_binding: Option<&'a str>,
        checked_exec: bool,
        session: &'a tauminus_domain::agent_launch::LaunchToken,
        agent: &'a tauminus_domain::agent_launch::LaunchToken,
    ) -> BoxFuture<'a, Result<Option<AgentTmuxCreated>, AgentRuntimeError>>;

    /// The launch pane of the session `session` names, after the host's server
    /// confirmed its instance and id: the one pane that carries `launch`.
    /// `None` when none does.
    fn pane_of<'a>(
        &'a self,
        session: &'a tauminus_domain::SessionKey,
        launch: &'a tauminus_domain::agent_launch::LaunchToken,
    ) -> BoxFuture<'a, Result<Option<tauminus_domain::LaunchPane>, AgentRuntimeError>>;
}

#[cfg(test)]
mod exec_request_tests {
    use super::ExecRequest;

    #[test]
    fn debug_names_the_variables_and_never_prints_their_values_or_stdin() {
        const SECRET: &str = "fixture-exec-secret-1";
        let mut request = ExecRequest::new(vec!["gh".into()]).with_stdin(SECRET.into());
        request.env.push(("GH_TOKEN".into(), SECRET.into()));
        let printed = format!("{request:?}");
        assert!(printed.contains("GH_TOKEN"), "{printed}");
        assert!(printed.contains("stdin_bytes: Some(21)"), "{printed}");
        assert!(!printed.contains(SECRET));
    }

    #[test]
    fn a_dropped_request_wipes_its_variables_and_stdin() {
        const SECRET: &str = "fixture-exec-secret-2";
        let mut request = ExecRequest::new(vec!["gh".into()]).with_stdin(SECRET.into());
        request.env.push(("GH_TOKEN".into(), SECRET.into()));
        // The wipe Drop runs, on a request still in hand.
        request.wipe_secrets();
        assert_eq!(request.env, [("GH_TOKEN".to_owned(), String::new())]);
        assert_eq!(request.stdin.as_deref(), Some(&[][..]));
        assert_eq!(request.argv, ["gh"], "only the secrets are wiped");
    }
}

#[cfg(test)]
mod delivery_tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::Poll;

    use super::{BeginWrite, InputDelivery, ReportWrite};

    fn check() -> (BeginWrite, ReportWrite) {
        (
            Box::new(|start| matches!(start(), Poll::Ready(true))),
            Box::new(|_| {}),
        )
    }

    /// The writer and the reader of tmux's replies still hold the delivery
    /// for a moment after its last reply: the caller told of the complete send
    /// can write again at once, and the count is given back only once.
    #[test]
    fn a_complete_send_frees_its_session_before_the_caller_hears() {
        let pending = Arc::new(AtomicUsize::new(0));
        let heard = Arc::new(Mutex::new(None));
        let next = Arc::new(Mutex::new(None));
        let delivery = InputDelivery::reserve_with_completion(
            &pending,
            false,
            Some(check()),
            Some(Box::new({
                let pending = Arc::clone(&pending);
                let heard = Arc::clone(&heard);
                let next = Arc::clone(&next);
                move |ok| {
                    let again = InputDelivery::reserve_with_completion(
                        &pending,
                        false,
                        Some(check()),
                        None,
                    );
                    *heard.lock().unwrap() = Some((ok, again.is_some()));
                    *next.lock().unwrap() = again;
                }
            })),
        )
        .unwrap();
        let held = delivery.clone();
        assert!(delivery.expect_writes(2));
        assert_eq!(
            delivery.poll_start(|| Poll::Ready(()), |()| true),
            Poll::Ready(Some(()))
        );
        assert!(
            InputDelivery::reserve_with_completion(&pending, false, Some(check()), None).is_none()
        );
        delivery.finished();
        assert_eq!(*heard.lock().unwrap(), None);
        delivery.finished();
        assert_eq!(*heard.lock().unwrap(), Some((true, true)));
        // The write the caller made on the report has its count; the complete
        // one gave its own back, and its clones dropping change nothing.
        assert_eq!(pending.load(Ordering::Acquire), 1);
        drop(delivery);
        drop(held);
        assert_eq!(pending.load(Ordering::Acquire), 1);
        drop(next.lock().unwrap().take());
        assert_eq!(pending.load(Ordering::Acquire), 0);
    }
}

#[cfg(test)]
mod foreground_agent_tests {
    use tauminus_domain::agent_product::{AgentProduct, Key};

    use super::ForegroundAgent;

    /// The badge ids the desktop already sends stay what they were, and
    /// each names one catalog product.
    #[test]
    fn each_badge_is_one_product_with_its_saved_foreground_id() {
        let ids = ForegroundAgent::ALL.map(|agent| agent.candidate().key(Key::Foreground));
        assert_eq!(
            ids,
            [
                "claude-code",
                "codex",
                "opencode",
                "gemini-cli",
                "hermes",
                "omp",
                "pi",
                "cursor",
            ]
            .map(Some)
        );
        let products = AgentProduct::ALL
            .into_iter()
            .filter(|product| product.key(Key::Foreground).is_some())
            .count();
        assert_eq!(products, ForegroundAgent::ALL.len());
        for agent in ForegroundAgent::ALL {
            let id = agent.candidate().key(Key::Foreground).unwrap();
            assert_eq!(
                AgentProduct::from_key(Key::Foreground, id),
                Some(agent.candidate())
            );
        }
    }
}
