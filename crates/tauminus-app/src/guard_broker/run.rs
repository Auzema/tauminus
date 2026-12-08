// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! [`GuardBroker`]: the task of each guarded host, around [`Core`].
//!
//! One task per host owns one exec channel at a time. It reads the policy,
//! asks which helper to expect, opens the channel, runs a [`Core`] on it until
//! the core closes, and then waits (a doubling wait, 1 s to 60 s, with 25%
//! jitter) before it opens another. A reason a retry cannot cure parks the
//! task until [`GuardBroker::retry`]. Each channel is a new run with a number
//! no earlier run had, an empty table of held calls, the first policy again
//! and no registered agent: nothing a run decided is carried over.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tauminus_domain::HostId;
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep, sleep_until, timeout, timeout_at};

use super::Unavailable;
use super::audit::{
    AuditError, Completion, GuardAudit, GuardBatch, GuardEvent, GuardEventPhase, Receipt, Writer,
};
use super::core::{ApprovalId, Close, Core, Expected, In, Out, Ready, ReplyRefusal, Snapshot, Why};
use super::hub::{
    ApprovalStream, Availability, BrokerState, Claim, Cmd, Hub, LiveInfo, Reservation, TaskEnd,
};
use super::ports::{BrokerTransport, ExpectedHelper, OpenError, PolicyError, PolicySource};
use super::wire::{self, Choice, DESKTOP_FRAME, Decoder, Key};
use super::wire::{AllowReceipt, Outcome, RecordStatus};
use crate::ports::{TerminalEvent, TerminalInput, TerminalStream, Terminator};

/// How long the exec channel may take to open.
const OPEN: Duration = Duration::from_secs(20);
/// How long a caller waits for the task to answer a reply or a registration.
const ANSWER: Duration = Duration::from_secs(5);
/// How long the fence of a reply waits for the host's policy. The read may
/// wait on a save of the saved hosts; the run's heartbeats do not.
const FENCE: Duration = Duration::from_secs(2);
/// The longest wait between two runs.
const BACKOFF_CAP: Duration = Duration::from_secs(60);
/// A run that stayed live this long was a working one: the wait before the next
/// starts from 1 s again. One that dies sooner keeps doubling, so a broker that
/// goes live and falls over at once is not retried every second.
pub const STABLE_RUN: Duration = Duration::from_secs(60);

/// What the broker is built from.
pub struct GuardDeps {
    pub audit: Arc<dyn GuardAudit>,
    pub transport: Arc<dyn BrokerTransport>,
    pub policy: Arc<dyn PolicySource>,
    pub helper: Arc<dyn ExpectedHelper>,
    /// A number in `[0, 1)` for the retry jitter.
    pub jitter: Arc<dyn Fn() -> f64 + Send + Sync>,
    /// How long a run must stay live to reset the retry wait ([`STABLE_RUN`]).
    pub stable: Duration,
}

impl std::fmt::Debug for GuardDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuardDeps").finish_non_exhaustive()
    }
}

/// The wait before the retry after `attempt` failed runs in a row: 1 s doubling
/// to 60 s, then spread by 25% either way with `unit` in `[0, 1)`. O(1).
#[must_use]
pub fn backoff(attempt: u32, unit: f64) -> Duration {
    let base = Duration::from_secs(1)
        .saturating_mul(1_u32 << attempt.min(10))
        .min(BACKOFF_CAP);
    let spread = 0.75 + 0.5 * unit.clamp(0.0, 1.0);
    base.mul_f64(spread)
}

/// Why a reply was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyError {
    /// No such call: it ended, never existed, or belongs to another run.
    Unknown,
    /// The revision is not the one the call was held under.
    Revision,
    /// The broker is not live.
    NotLive,
    /// An Allow on this host needs the typed host name, absent or wrong.
    Confirm,
    /// The answer was written and the call ended otherwise, for this reason.
    Ended(Why),
    /// The answer was written and the helper has not confirmed it.
    Unconfirmed,
    /// Nothing was written: the host's task did not take or answer it.
    Busy,
}

impl From<ReplyRefusal> for ReplyError {
    fn from(refusal: ReplyRefusal) -> Self {
        match refusal {
            ReplyRefusal::Unknown => Self::Unknown,
            ReplyRefusal::Revision => Self::Revision,
            ReplyRefusal::NotLive => Self::NotLive,
            ReplyRefusal::Confirm => Self::Confirm,
            ReplyRefusal::Ended(why) => Self::Ended(why),
            ReplyRefusal::Unconfirmed => Self::Unconfirmed,
            ReplyRefusal::Busy => Self::Busy,
        }
    }
}

/// Why an agent was not registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegisterError {
    /// A key is not 32 lower-case hex digits.
    BadKey,
    /// The broker is not live, refused it (256 agents) or did not answer.
    Refused,
}

/// What the fence of a reply found.
enum Fence {
    /// The helper holds the host's policy as it is now.
    Current,
    /// A newer policy was written now: the reply was made under an older one.
    Stepped,
    /// The policy did not come within [`FENCE`]: nothing changed.
    Slow,
    /// The policy cannot be read or the host is gone: the run ends.
    Ended,
}

/// What `start` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartResult {
    Started,
    /// A task of this link incarnation holds the host's one channel.
    Running,
    /// A later incarnation is registered: nothing changed.
    Stale,
    TooMany,
}

pub struct GuardBroker {
    deps: GuardDeps,
    writer: Arc<Writer>,
    recent_scopes: std::sync::Mutex<RecentScopes>,
    pub(super) hub: Arc<Hub>,
    tasks: AtomicU64,
    runs: AtomicU64,
}

impl std::fmt::Debug for GuardBroker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuardBroker").finish_non_exhaustive()
    }
}

/// How a task's run ended.
enum Ended {
    /// The channel ran and ended.
    Run { stable: bool, close: Close },
    /// No channel could be opened, for a reason that waits for the user.
    Blocked(Unavailable),
    /// No channel could be opened now.
    Failed(&'static str),
    /// The host is gone: the task ends.
    Gone,
}

impl GuardBroker {
    /// A broker with no host. Run numbers start at `seed`, so a view that
    /// outlives a restart cannot name a run of the new process.
    #[must_use]
    pub fn new(deps: GuardDeps, seed: u64) -> Arc<Self> {
        Arc::new(Self {
            deps,
            writer: Arc::new(Writer::default()),
            recent_scopes: std::sync::Mutex::default(),
            hub: Arc::new(Hub::default()),
            tasks: AtomicU64::new(0),
            runs: AtomicU64::new(seed),
        })
    }

    /// Opens the one exec channel of `host` for the link of `incarnation`,
    /// unless an entry of a later incarnation exists (the caller is behind),
    /// or a task of this incarnation holds the channel. An entry of an earlier
    /// incarnation, or one that ended, is replaced. Must be called inside a
    /// tokio runtime. O(1).
    pub fn start(self: &Arc<Self>, host: &HostId, incarnation: u64) -> StartResult {
        let task = self.tasks.fetch_add(1, Ordering::Relaxed) + 1;
        let reserved = match self.hub.reserve(host, incarnation, task) {
            Reservation::Stale => return StartResult::Stale,
            Reservation::Running => return StartResult::Running,
            Reservation::TooMany => return StartResult::TooMany,
            Reservation::Made(reserved) => reserved,
        };
        if let Some(old) = reserved.replaced {
            old.abort();
        }
        // The guard is in the future before it is first polled, so a task
        // aborted before it ran ends its slot the same way.
        let end = TaskEnd {
            hub: Arc::downgrade(&self.hub),
            host: host.clone(),
            task,
        };
        let me = Arc::clone(self);
        let name = host.clone();
        let handle = tokio::spawn(async move {
            let _end = end;
            me.supervise(name, task, reserved.commands, reserved.retry)
                .await;
        });
        if !self.hub.attach(host, task, handle.abort_handle()) {
            handle.abort();
        }
        StartResult::Started
    }

    /// Ends the broker of `host` when `incarnation` is not older than the
    /// entry's: its channel closes, so every held call is denied. `None`
    /// ends whatever is there (the host was deleted). Whether an entry went.
    pub fn stop(&self, host: &HostId, incarnation: Option<u64>) -> bool {
        self.hub.remove(host, incarnation).is_some_and(|removed| {
            if let Some(abort) = removed.abort {
                abort.abort();
            }
            true
        })
    }

    /// Starts a parked or waiting task again now.
    pub fn retry(&self, host: &HostId) {
        if let Some(retry) = self.hub.retry_handle(host) {
            retry.notify_one();
        }
    }

    /// Whether the check on `host` can answer. Fail-closed: only a live
    /// channel is [`Availability::Live`]. O(1).
    #[must_use]
    pub fn availability(&self, host: &HostId) -> Availability {
        match self.hub.state_of(host) {
            Some(BrokerState::Live(info)) => Availability::Live(info),
            Some(BrokerState::Starting) => Availability::Unavailable(Unavailable::Starting),
            Some(BrokerState::Waiting(why)) => {
                Availability::Unavailable(Unavailable::BrokerLost(why))
            }
            Some(BrokerState::NeedsAttention(why)) => {
                Availability::Unavailable(Unavailable::NeedsAttention(why))
            }
            Some(BrokerState::Blocked(why)) => Availability::Unavailable(why),
            None => Availability::Unavailable(Unavailable::NoLink),
        }
    }

    /// Where the broker of `host` is, `None` when it has none.
    #[must_use]
    pub fn state(&self, host: &HostId) -> Option<BrokerState> {
        self.hub.state_of(host)
    }

    /// The sender of a host's commands, for a test that queues one by hand.
    #[cfg(test)]
    pub(super) fn hub_route_for_test(
        &self,
        host: &HostId,
        run: u64,
    ) -> Option<tokio::sync::mpsc::Sender<Cmd>> {
        self.hub.route(host, run)
    }

    /// The hosts that have a broker, live or not.
    #[must_use]
    pub fn hosts(&self) -> Vec<HostId> {
        self.hub.hosts()
    }

    /// The link incarnation `host`'s entry was made for.
    #[must_use]
    pub fn incarnation(&self, host: &HostId) -> Option<u64> {
        self.hub.incarnation_of(host)
    }

    /// The host's policy may have changed: its task reads it again and writes a
    /// new snapshot when the revision is higher. Never waits.
    pub fn policy_changed(&self, host: &HostId) {
        if let Some(tx) = self.hub.route(host, 0) {
            let _ = tx.try_send(Cmd::PolicyChanged);
        }
    }

    /// [`Self::policy_changed`] for every host with a broker.
    pub fn policy_changed_all(&self) {
        for host in self.hub.hosts() {
            self.policy_changed(&host);
        }
    }

    /// The approvals waiting now, then every later one once. Past 16
    /// subscribers the oldest is dropped: a view that reloads replaces its old
    /// subscription, so the newest is always served.
    #[must_use]
    pub fn subscribe(&self) -> ApprovalStream {
        self.hub.subscribe()
    }

    /// Publishes the broker's outstanding permissions to the agent list,
    /// including the device's notification subscriber. A sleeping consumer
    /// reads the current set on wake without replaying already-finished calls.
    pub fn follow_permissions(
        &self,
        sessions: &Arc<crate::agents::AgentSessions>,
    ) -> impl std::future::Future<Output = ()> + Send + 'static {
        let hub = Arc::downgrade(&self.hub);
        let sessions = Arc::downgrade(sessions);
        let mut changes = self.hub.permission_changes();
        async move {
            loop {
                changes.borrow_and_update();
                match (hub.upgrade(), sessions.upgrade()) {
                    (Some(hub), Some(sessions)) => {
                        sessions.set_guard_permissions(hub.permission_agents())
                    }
                    _ => break,
                }
                if changes.changed().await.is_err() {
                    break;
                }
            }
        }
    }

    /// Answers a held call: written to the broker only if `id` names a call of
    /// the run that is live now and `revision` is the one the call was held
    /// under, the last written and the last applied. An Allow on a host that
    /// asks for its typed name (`Snapshot::confirm_name`) needs `confirm` to be
    /// that name; a Deny never does. A reply this call gave up on before it
    /// was written (`Busy`) is never written later. `Ok` only once the helper
    /// reported the call finished as answered.
    ///
    /// # Errors
    /// [`ReplyError`]. Nothing was written, except for
    /// [`ReplyError::Ended`] and [`ReplyError::Unconfirmed`].
    pub async fn reply(
        &self,
        host: &HostId,
        id: ApprovalId,
        revision: u64,
        choice: Choice,
        confirm: Option<&str>,
    ) -> Result<(), ReplyError> {
        if id.run == 0 {
            return Err(ReplyError::Unknown);
        }
        let tx = self.hub.route(host, id.run).ok_or(ReplyError::Unknown)?;
        let (respond, mut answer) = oneshot::channel();
        let claim = Arc::new(Claim::default());
        let deadline = Instant::now() + ANSWER;
        tx.try_send(Cmd::Reply {
            run: id.run,
            id: id.id,
            revision,
            choice,
            confirm: confirm.map(str::to_owned),
            deadline,
            respond,
            claim: Arc::clone(&claim),
        })
        .map_err(|_| ReplyError::Busy)?;
        match timeout_at(deadline, &mut answer).await {
            Ok(Ok(result)) => return result.map_err(ReplyError::from),
            // The task ended without an answer: stopped, or replaced by
            // another. An answer it wrote went to the helper all the same.
            Ok(Err(_)) if claim.written() => return Err(ReplyError::Unconfirmed),
            Ok(Err(_)) => return Err(ReplyError::Busy),
            Err(_) => {}
        }
        // The wait ran out. Either this side takes the reply, and the task
        // will never write it, or the task holds it: its step has no await, so
        // it ends at once, with an answer or with the answer written.
        if claim.give_up() {
            return Err(ReplyError::Busy);
        }
        while claim.in_step() {
            tokio::task::yield_now().await;
        }
        match answer.try_recv() {
            Ok(result) => result.map_err(ReplyError::from),
            Err(_) if claim.written() => Err(ReplyError::Unconfirmed),
            Err(_) => Err(ReplyError::Busy),
        }
    }

    /// Registers an agent with the live broker of `host`, before its launch.
    ///
    /// # Errors
    /// [`RegisterError`].
    pub async fn register(
        &self,
        host: &HostId,
        agent: &str,
        session: Option<&str>,
        name: &str,
    ) -> Result<(), RegisterError> {
        self.register_scoped(host, agent, session, name, None)
            .await
            .map(|_| ())
    }

    pub(super) async fn register_scoped(
        &self,
        host: &HostId,
        agent: &str,
        session: Option<&str>,
        name: &str,
        scope: Option<Scope>,
    ) -> Result<u64, RegisterError> {
        let agent = Key::new(agent).ok_or(RegisterError::BadKey)?;
        let session = match session {
            Some(token) => Some(Key::new(token).ok_or(RegisterError::BadKey)?),
            None => None,
        };
        let name: String = name
            .chars()
            .filter(|c| !c.is_control())
            .take(wire::MAX_NAME)
            .collect();
        let Availability::Live(info) = self.availability(host) else {
            return Err(RegisterError::Refused);
        };
        let tx = self
            .hub
            .route(host, info.run)
            .ok_or(RegisterError::Refused)?;
        let (respond, answer) = oneshot::channel();
        tx.try_send(Cmd::Register {
            run: info.run,
            agent,
            session,
            name,
            scope,
            respond,
        })
        .map_err(|_| RegisterError::Refused)?;
        match timeout(ANSWER, answer).await {
            Ok(Ok(true)) => Ok(info.run),
            _ => Err(RegisterError::Refused),
        }
    }

    /// Queue cursor removal behind writes already accepted for this host.
    pub fn forget_recording_host(
        &self,
        host: &HostId,
    ) -> impl Future<Output = Result<(), AuditError>> + use<> {
        self.recent_scopes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .forget(host);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let batch = GuardBatch::ForgetHost(host.as_str().to_owned());
        let completed = self
            .writer
            .enqueue(&self.deps.audit, batch, Receipt::Forget, &tx, || true);
        async move {
            let result = match completed {
                Some(done) => Some(done),
                None => rx.recv().await,
            };
            match result {
                Some((Receipt::Forget, RecordStatus::Recorded)) => Ok(()),
                _ => Err(AuditError::Failed),
            }
        }
    }

    /// Takes an agent back from the live broker: its held calls are denied.
    pub fn unregister(&self, host: &HostId, agent: &str) {
        let Some(agent) = Key::new(agent) else {
            return;
        };
        if let Availability::Live(info) = self.availability(host)
            && let Some(tx) = self.hub.route(host, info.run)
        {
            let _ = tx.try_send(Cmd::Unregister {
                run: info.run,
                agent,
            });
        }
    }

    // -- the task of a host --

    async fn supervise(
        &self,
        host: HostId,
        task: u64,
        mut commands: tokio::sync::mpsc::Receiver<Cmd>,
        retry: Arc<tokio::sync::Notify>,
    ) {
        let mut attempt: u32 = 0;
        loop {
            let ended = self.one_run(&host, task, &mut commands).await;
            let wait = match ended {
                Ended::Gone => return,
                Ended::Run { stable, close } => {
                    if stable {
                        attempt = 0;
                    }
                    self.hub.run_ended(&host, task);
                    if close.fatal() {
                        self.hub.set_state(
                            &host,
                            task,
                            0,
                            BrokerState::NeedsAttention(close.code()),
                        );
                        None
                    } else {
                        self.hub
                            .set_state(&host, task, 0, BrokerState::Waiting(close.code()));
                        Some(backoff(attempt, (self.deps.jitter)()))
                    }
                }
                Ended::Blocked(why) => {
                    self.hub.run_ended(&host, task);
                    // A reason that may be gone at the next look waits and
                    // tries again; only a confirmed one parks the host.
                    let transient = match why {
                        Unavailable::NoLink => Some("no link"),
                        Unavailable::NoPolicy => Some("policy unavailable"),
                        Unavailable::Unchecked => Some("the helper could not be checked"),
                        _ => None,
                    };
                    if let Some(code) = transient {
                        self.hub
                            .set_state(&host, task, 0, BrokerState::Waiting(code));
                        Some(backoff(attempt, (self.deps.jitter)()))
                    } else {
                        self.hub
                            .set_state(&host, task, 0, BrokerState::Blocked(why));
                        None
                    }
                }
                Ended::Failed(why) => {
                    self.hub.run_ended(&host, task);
                    self.hub
                        .set_state(&host, task, 0, BrokerState::Waiting(why));
                    Some(backoff(attempt, (self.deps.jitter)()))
                }
            };
            attempt = attempt.saturating_add(1);
            // A retry asked for during the run left a permit: it must not cut
            // this wait short.
            let _ = timeout(Duration::ZERO, retry.notified()).await;
            // Parked or waiting: commands are refused meanwhile, and a retry
            // or the end of the wait starts the next run.
            let mut sleeper: Pin<Box<dyn Future<Output = ()> + Send>> = match wait {
                Some(wait) => Box::pin(sleep(wait)),
                None => Box::pin(std::future::pending()),
            };
            loop {
                tokio::select! {
                    biased;
                    () = &mut sleeper => break,
                    () = retry.notified() => {
                        attempt = 0;
                        break;
                    }
                    cmd = commands.recv() => match cmd {
                        // The saved hosts changed: a host that is gone ends
                        // its task and frees its slot.
                        Some(Cmd::PolicyChanged) => {
                            if matches!(
                                self.deps.policy.snapshot(&host).await,
                                Err(PolicyError::NoSuchHost)
                            ) {
                                return;
                            }
                        }
                        Some(cmd) => refuse(cmd),
                        None => return,
                    },
                }
            }
        }
    }

    async fn one_run(
        &self,
        host: &HostId,
        task: u64,
        commands: &mut tokio::sync::mpsc::Receiver<Cmd>,
    ) -> Ended {
        let run = self.runs.fetch_add(1, Ordering::Relaxed) + 1;
        self.hub.set_state(host, task, run, BrokerState::Starting);
        let mut expected = match self.deps.helper.expected(host).await {
            Ok(expected) => expected,
            Err(why) => return Ended::Blocked(why),
        };
        let opened = match timeout(OPEN, self.deps.transport.open(host)).await {
            Ok(Ok(opened)) => opened,
            Ok(Err(OpenError::NoLink)) => return Ended::Blocked(Unavailable::NoLink),
            Ok(Err(OpenError::NoHelper)) => return Ended::Blocked(Unavailable::NotInstalled),
            Ok(Err(OpenError::Unusable)) => return Ended::Blocked(Unavailable::CheckFailed),
            Ok(Err(OpenError::Failed(why))) => return Ended::Failed(why),
            Err(_) => return Ended::Failed("the channel did not open in time"),
        };
        expected.socket = opened.socket;
        // The channel is the driver's from here: it is ended however this
        // returns. The policy is read after the open, so one edited while the
        // helper was being looked at is the one written first.
        Driver::new(self, host, task, run, opened.stream)
            .drive(expected, commands)
            .await
    }
}

/// Answers a command nobody can serve now.
fn refuse(cmd: Cmd) {
    match cmd {
        Cmd::Reply { respond, .. } => {
            let _ = respond.send(Err(ReplyRefusal::NotLive));
        }
        Cmd::Register { respond, .. } => {
            let _ = respond.send(false);
        }
        Cmd::Unregister { .. } | Cmd::PolicyChanged => {}
    }
}

/// Ends the exec channel when dropped, so a run that is cancelled or ends by
/// any path closes the helper's stdin and the broker denies and exits.
struct ChannelEnd(Box<dyn Terminator>);

impl Drop for ChannelEnd {
    fn drop(&mut self) {
        self.0.terminate();
    }
}

fn unix_ms() -> u64 {
    let elapsed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

type PolicyRead = Pin<Box<dyn Future<Output = Result<Snapshot, PolicyError>> + Send>>;

/// A reply being carried out: whom to tell, the call it answers and the claim
/// that decides whether that call is still answered.
type HeldReply = (oneshot::Sender<Result<(), ReplyRefusal>>, u64, Arc<Claim>);

#[derive(Debug, Clone)]
pub(super) struct Scope {
    pub token: Option<Key>,
    pub session: String,
    pub project: Option<String>,
}

/// Attribution of recent launches survives a lost run and a late spool replay.
#[derive(Default)]
struct RecentScopes {
    scopes: HashMap<(HostId, Key), Scope>,
    order: VecDeque<(HostId, Key)>,
}

impl RecentScopes {
    fn remember(&mut self, host: &HostId, agent: &Key, scope: &Scope) {
        let key = (host.clone(), agent.clone());
        if self.scopes.insert(key.clone(), scope.clone()).is_none() {
            self.order.push_back(key);
        }
        if self.order.len() > 4096
            && let Some(oldest) = self.order.pop_front()
        {
            self.scopes.remove(&oldest);
        }
    }

    fn forget(&mut self, host: &HostId) {
        self.scopes.retain(|(id, _), _| id != host);
        self.order.retain(|(id, _)| id != host);
    }
}

struct Driver<'a> {
    completion: tokio::sync::mpsc::UnboundedSender<Completion>,
    completed: tokio::sync::mpsc::UnboundedReceiver<Completion>,
    scopes: HashMap<Key, Scope>,
    scope_writes: HashMap<Key, u64>,
    next_scope_write: u64,
    broker: &'a GuardBroker,
    host: &'a HostId,
    task: u64,
    run: u64,
    input: tokio::sync::mpsc::Sender<TerminalInput>,
    events: tokio::sync::mpsc::Receiver<TerminalEvent>,
    _end: ChannelEnd,
    started: Instant,
    decoder: Decoder,
    waiters: HashMap<Key, oneshot::Sender<bool>>,
    /// Repliers whose answer was written and is awaiting the helper's record.
    delivering: HashMap<u64, oneshot::Sender<Result<(), ReplyRefusal>>>,
    /// What the run learned when it went live, and since when.
    ready: Option<Ready>,
    live_since: Option<Instant>,
    /// Whether the slot shows the run as live on the policy last written.
    published: bool,
    closed: Option<Close>,
    gone: bool,
}

impl<'a> Driver<'a> {
    fn new(
        broker: &'a GuardBroker,
        host: &'a HostId,
        task: u64,
        run: u64,
        stream: TerminalStream,
    ) -> Self {
        let (completion, completed) = tokio::sync::mpsc::unbounded_channel();
        Self {
            completion,
            completed,
            scopes: HashMap::new(),
            scope_writes: HashMap::new(),
            next_scope_write: 0,
            broker,
            host,
            task,
            run,
            input: stream.input,
            events: stream.events,
            _end: ChannelEnd(stream.terminator),
            started: Instant::now(),
            decoder: Decoder::new(),
            waiters: HashMap::new(),
            delivering: HashMap::new(),
            ready: None,
            live_since: None,
            published: false,
            closed: None,
            gone: false,
        }
    }

    fn now(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    fn read_policy(&self) -> PolicyRead {
        let policy = Arc::clone(&self.broker.deps.policy);
        let host = self.host.clone();
        Box::pin(async move { policy.snapshot(&host).await })
    }

    async fn drive(
        mut self,
        expected: Expected,
        commands: &mut tokio::sync::mpsc::Receiver<Cmd>,
    ) -> Ended {
        let first = match self.broker.deps.policy.snapshot(self.host).await {
            Ok(snapshot) => snapshot,
            Err(PolicyError::NoSuchHost) => return Ended::Gone,
            Err(PolicyError::Unavailable) => return Ended::Blocked(Unavailable::NoPolicy),
        };
        let (mut core, start) = Core::start(self.run, expected, first, 0);
        self.apply(&mut core, start, None);
        let mut reading: Option<PolicyRead> = None;
        let mut again = false;
        while self.closed.is_none() {
            let deadline = core
                .next_deadline()
                .map(|ms| self.started + Duration::from_millis(ms));
            tokio::select! {
                biased;
                Some(done) = self.completed.recv() => {
                    // The last operation that can release a check is this receipt.
                    // A policy change during disk I/O must reach the helper first.
                    let input = if matches!(&done, (Receipt::Call { outcome: Outcome::Allowed, .. }, RecordStatus::Recorded))
                        && matches!(self.fence(&mut core).await, Fence::Slow | Fence::Ended)
                    {
                        Some(In::PolicyUnavailable)
                    } else {
                        self.result(done)
                    };
                    if let Some(input) = input {
                        let out = core.step(input, self.now());
                        self.apply(&mut core, out, None);
                    }
                }
                event = self.events.recv() => {
                    self.on_event(&mut core, event);
                }
                cmd = commands.recv() => match cmd {
                    Some(Cmd::PolicyChanged) => {
                        if reading.is_some() {
                            again = true;
                        } else {
                            reading = Some(self.read_policy());
                        }
                    }
                    Some(cmd) => self.on_command(&mut core, cmd).await,
                    None => {
                        let now = self.now();
                        let out = core.step(In::Stop, now);
                        self.apply(&mut core, out, None);
                        self.gone = true;
                    }
                },
                result = async { reading.as_mut().expect("guarded").await }, if reading.is_some() => {
                    reading = None;
                    let input = match result {
                        Ok(snapshot) => In::Policy(snapshot),
                        Err(PolicyError::NoSuchHost) => {
                            self.gone = true;
                            In::Stop
                        }
                        Err(PolicyError::Unavailable) => In::PolicyUnavailable,
                    };
                    let now = self.now();
                    let out = core.step(input, now);
                    self.apply(&mut core, out, None);
                    if again {
                        again = false;
                        reading = Some(self.read_policy());
                    }
                }
                () = async { sleep_until(deadline.expect("guarded")).await }, if deadline.is_some() => {
                    let now = self.now();
                    let out = core.step(In::Tick, now);
                    self.apply(&mut core, out, None);
                    // Heartbeats double as the poll for a policy change the
                    // nudge missed.
                    if reading.is_none() && !core.closed() {
                        reading = Some(self.read_policy());
                    }
                }
            }
        }
        if self.gone {
            return Ended::Gone;
        }
        let stable = self
            .live_since
            .is_some_and(|since| since.elapsed() >= self.broker.deps.stable);
        Ended::Run {
            stable,
            close: self.closed.take().unwrap_or(Close::ChannelLost),
        }
    }

    fn on_event(&mut self, core: &mut Core, event: Option<TerminalEvent>) {
        let now = self.now();
        match event {
            Some(TerminalEvent::Output(bytes)) => {
                self.decoder.push(&bytes);
                loop {
                    match self.decoder.frame() {
                        Ok(Some(frame)) => {
                            let out = core.step(In::Frame(frame), now);
                            self.apply(core, out, None);
                        }
                        Ok(None) => break,
                        Err(_) => {
                            let out = core.step(In::Violation, now);
                            self.apply(core, out, None);
                            break;
                        }
                    }
                    if core.closed() {
                        break;
                    }
                }
            }
            // A first-screen marker carries no bytes; the broker's channel
            // is an exec stream, so there is nothing to read from it.
            Some(TerminalEvent::Drawn) => {}
            Some(TerminalEvent::Exited { .. } | TerminalEvent::Closed | TerminalEvent::Lost)
            | None => {
                let out = core.step(In::Lost, now);
                self.apply(core, out, None);
            }
        }
    }

    async fn on_command(&mut self, core: &mut Core, cmd: Cmd) {
        match cmd {
            Cmd::Reply {
                run,
                id,
                revision,
                choice,
                confirm,
                deadline,
                respond,
                claim,
            } => {
                // The caller gave up (it told the user `Busy`): a reply the user
                // no longer stands behind is never written, so a later Deny is
                // not overtaken by the Allow that waited in the queue.
                if respond.is_closed() {
                    return;
                }
                if run != self.run {
                    let _ = respond.send(Err(ReplyRefusal::Unknown));
                    return;
                }
                // The fence: a reply is admitted against the host's policy as it
                // is now, not as the last notification said. A policy edit that
                // committed while the call was held is written first, which
                // withdraws every held call and asks the helper to apply it, so
                // the old Allow is refused as of another revision and the helper
                // gets the new Policy before any Answer.
                match self.fence(core).await {
                    Fence::Current => {}
                    Fence::Stepped => {
                        let _ = respond.send(Err(ReplyRefusal::Revision));
                        return;
                    }
                    Fence::Slow => {
                        let _ = respond.send(Err(ReplyRefusal::Busy));
                        return;
                    }
                    Fence::Ended => {
                        let _ = respond.send(Err(ReplyRefusal::NotLive));
                        return;
                    }
                }
                // From here to the answer there is no await: the caller sees
                // either nothing written or the answer written.
                if !claim.take() {
                    return;
                }
                let now = self.now();
                let wait_until =
                    u64::try_from(deadline.saturating_duration_since(self.started).as_millis())
                        .unwrap_or(u64::MAX);
                let out = core.step(
                    In::Reply {
                        id,
                        revision,
                        choice,
                        confirm,
                        wait_until,
                    },
                    now,
                );
                self.apply(core, out, Some((respond, id, claim)));
            }
            Cmd::Register {
                run,
                agent,
                session,
                name,
                scope,
                respond,
            } => {
                let now = self.now();
                if respond.is_closed() || run != self.run || self.waiters.contains_key(&agent) {
                    let _ = respond.send(false);
                    return;
                }
                if let Some(mut scope) = scope
                    && !core.is_registered(&agent)
                {
                    scope.token.clone_from(&session);
                    self.scopes.insert(agent.clone(), scope);
                }
                self.waiters.insert(agent.clone(), respond);
                let out = core.step(
                    In::Register {
                        agent,
                        session,
                        name,
                    },
                    now,
                );
                self.apply(core, out, None);
            }
            Cmd::Unregister { run, agent } => {
                let now = self.now();
                if run == self.run {
                    if core.is_registered(&agent) {
                        self.remember_scope(&agent);
                    }
                    self.scope_writes.remove(&agent);
                    if let Some(waiter) = self.waiters.remove(&agent) {
                        let _ = waiter.send(false);
                    }
                    self.scopes.remove(&agent);
                    let out = core.step(In::Unregister { agent }, now);
                    self.apply(core, out, None);
                }
            }
            Cmd::PolicyChanged => {}
        }
    }

    /// Reads the host's policy and, when it is newer than the one the helper
    /// was told, steps it into the core now. The read waits [`FENCE`] at most:
    /// the run's frames and heartbeats are not handled meanwhile, so a slow
    /// read refuses the reply and leaves the run as it was.
    async fn fence(&mut self, core: &mut Core) -> Fence {
        let Ok(read) = timeout(FENCE, self.broker.deps.policy.snapshot(self.host)).await else {
            return Fence::Slow;
        };
        let now = self.now();
        let (input, fence) = match read {
            Ok(snapshot) if snapshot.revision > core.revision() => {
                (In::Policy(snapshot), Fence::Stepped)
            }
            Ok(_) => return Fence::Current,
            Err(PolicyError::NoSuchHost) => {
                self.gone = true;
                (In::Stop, Fence::Ended)
            }
            Err(PolicyError::Unavailable) => (In::PolicyUnavailable, Fence::Ended),
        };
        let out = core.step(input, now);
        self.apply(core, out, None);
        fence
    }

    fn remember_scope(&self, agent: &Key) {
        if let Some(scope) = self.scopes.get(agent) {
            let mut recent = self
                .broker
                .recent_scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.broker.hub.is_current(self.host, self.task, self.run) {
                recent.remember(self.host, agent, scope);
            }
        }
    }

    fn audit_scope(&self, agent: &Key, token: Option<&Key>) -> Option<Scope> {
        let scope = self.scopes.get(agent).cloned().or_else(|| {
            self.broker
                .recent_scopes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .scopes
                .get(&(self.host.clone(), agent.clone()))
                .cloned()
        });
        scope.filter(|s| token.is_none_or(|token| s.token.as_ref() == Some(token)))
    }

    fn result(&mut self, done: Completion) -> Option<In> {
        let (receipt, status) = done;
        Some(match receipt {
            Receipt::Call {
                id,
                revision,
                outcome,
            } => In::Recorded {
                id,
                revision,
                outcome,
                status,
            },
            Receipt::Spool { epoch, upto } => In::SpoolRecorded {
                epoch,
                upto,
                status,
            },
            Receipt::Finished(finished) => In::Finalized { finished, status },
            Receipt::Forget => unreachable!("host deletion awaits its own completion"),
            Receipt::Registration { agent, ticket } => {
                if self.scope_writes.get(&agent) != Some(&ticket) {
                    return None;
                }
                self.scope_writes.remove(&agent);
                let durable = status == RecordStatus::Recorded;
                if durable {
                    self.remember_scope(&agent);
                }
                if let Some(waiter) = self.waiters.remove(&agent) {
                    let _ = waiter.send(durable);
                }
                return (!durable).then_some(In::RecordingError(status));
            }
        })
    }

    fn record(
        &mut self,
        batch: GuardBatch,
        receipt: Receipt,
        core: &mut Core,
        queue: &mut VecDeque<Out>,
    ) {
        if let Some(done) = self.broker.writer.enqueue(
            &self.broker.deps.audit,
            batch,
            receipt,
            &self.completion,
            || self.broker.hub.is_current(self.host, self.task, self.run),
        ) {
            if let Some(input) = self.result(done) {
                queue.extend(core.step(input, self.now()));
            }
        }
    }

    /// Carries out what the core asked for. A write that fails ends the run
    /// through the core, and what that returns is carried out too. Returns
    /// whether a reply was written, for the step that had one.
    fn apply(&mut self, core: &mut Core, out: Vec<Out>, mut reply: Option<HeldReply>) {
        let mut queue: VecDeque<Out> = out.into();
        let mut replied = None;
        while let Some(out) = queue.pop_front() {
            match out {
                Out::Write(frame) => {
                    if core.closed() {
                        continue;
                    }
                    let failed = match wire::encode(&frame, DESKTOP_FRAME) {
                        Err(_) => Some(In::PolicyUnavailable),
                        Ok(bytes) => self
                            .input
                            .try_send(TerminalInput::Data(bytes))
                            .is_err()
                            .then_some(In::Lost),
                    };
                    if let Some(input) = failed {
                        let now = self.now();
                        queue.extend(core.step(input, now));
                    }
                }
                Out::RecordCall {
                    call,
                    outcome,
                    reason,
                    user,
                } => {
                    let scope = self.audit_scope(&call.agent, call.session.as_ref());
                    let receipt = Receipt::Call {
                        id: call.id.0,
                        revision: call.revision.0,
                        outcome,
                    };
                    let event = GuardEvent {
                        call_id: Some(call.request.as_str().to_owned()),
                        phase: GuardEventPhase::Proposal,
                        time_ms: unix_ms(),
                        host: self.host.as_str().to_owned(),
                        project: scope.as_ref().and_then(|s| s.project.clone()),
                        session: scope
                            .map(|s| s.session.clone())
                            .or_else(|| call.session.map(|k| k.as_str().to_owned())),
                        agent: Some(call.agent.as_str().to_owned()),
                        command_class: call
                            .findings
                            .into_iter()
                            .map(|f| f.rule.into_string())
                            .collect(),
                        decision: match outcome {
                            Outcome::Allowed => "proposed-allow",
                            Outcome::Denied => "proposed-deny",
                        }
                        .to_owned(),
                        policy_revision: Some(call.revision.0),
                        decided_by: if user { "user" } else { "guard-helper" }.to_owned(),
                        reason: reason.into_string(),
                        command: Some(call.command.into_string()),
                        command_sha256: None,
                    };
                    self.record(GuardBatch::Call(event), receipt, core, &mut queue);
                }
                Out::RecordFinished { finished, user } => {
                    let scope = self.audit_scope(&finished.agent, finished.session.as_ref());
                    let event = GuardEvent {
                        call_id: Some(finished.request.as_str().to_owned()),
                        phase: GuardEventPhase::Final,
                        time_ms: unix_ms(),
                        host: self.host.as_str().to_owned(),
                        project: scope.as_ref().and_then(|s| s.project.clone()),
                        session: scope
                            .map(|s| s.session)
                            .or_else(|| finished.session.as_ref().map(|k| k.as_str().to_owned())),
                        agent: Some(finished.agent.as_str().to_owned()),
                        command_class: Vec::new(),
                        decision: match finished.outcome {
                            Outcome::Allowed => "allowed",
                            Outcome::Denied => "denied",
                        }
                        .to_owned(),
                        policy_revision: Some(finished.revision.0),
                        decided_by: if user { "user" } else { "guard-helper" }.to_owned(),
                        reason: finished.reason.as_str().to_owned(),
                        command: None,
                        command_sha256: None,
                    };
                    self.record(
                        GuardBatch::Call(event),
                        Receipt::Finished(finished),
                        core,
                        &mut queue,
                    );
                }
                Out::RecordSpool {
                    epoch,
                    records,
                    dropped,
                    upto,
                } => {
                    let host = self.host.as_str().to_owned();
                    let records = records
                        .into_iter()
                        .map(|r| {
                            let (phase, decision) = match r.allow_receipt() {
                                Some(AllowReceipt::Released) => {
                                    (GuardEventPhase::Release, "released-allow")
                                }
                                Some(AllowReceipt::Received) => (GuardEventPhase::Final, "allowed"),
                                None => (GuardEventPhase::Final, "denied"),
                            };
                            let scope =
                                r.a.as_ref()
                                    .and_then(|key| self.audit_scope(key, r.s.as_ref()));
                            (
                                r.n.0,
                                GuardEvent {
                                    call_id: r.q.map(|key| key.as_str().to_owned()),
                                    phase,
                                    time_ms: r.t.0,
                                    host: host.clone(),
                                    project: scope.as_ref().and_then(|s| s.project.clone()),
                                    session: scope
                                        .map(|s| s.session)
                                        .or_else(|| r.s.map(|key| key.as_str().to_owned())),
                                    agent: r.a.map(|k| k.as_str().to_owned()),
                                    command_class: Vec::new(),
                                    decision: decision.to_owned(),
                                    policy_revision: None,
                                    decided_by: "guard-helper".to_owned(),
                                    reason: r.r.into_string(),
                                    command: None,
                                    command_sha256: r.d.map(|digest| digest.into_string()),
                                },
                            )
                        })
                        .collect();
                    let batch = GuardBatch::Spool {
                        host,
                        records,
                        dropped,
                        epoch: epoch.as_str().to_owned(),
                        time_ms: unix_ms(),
                    };
                    self.record(batch, Receipt::Spool { epoch, upto }, core, &mut queue);
                }
                Out::Approval(approval) => {
                    self.broker.hub.deliver(self.host, self.task, approval);
                }
                Out::Withdrawn { id, why } => {
                    self.broker.hub.withdraw(self.host, self.task, id, why);
                }
                // Held until the whole batch is applied: the answer is a write,
                // and a write that failed closed the run.
                Out::Replied(result) => replied = Some(result),
                Out::Ready(ready) => {
                    self.live_since = Some(Instant::now());
                    self.ready = Some(ready);
                }
                Out::Registered(agent) => {
                    if let Some(scope) = self.scopes.get(&agent) {
                        self.next_scope_write += 1;
                        let ticket = self.next_scope_write;
                        self.scope_writes.insert(agent.clone(), ticket);
                        let mapping = GuardBatch::RegisterScope {
                            host: self.host.as_str().to_owned(),
                            agent: agent.as_str().to_owned(),
                            token: scope.token.as_ref().map(|key| key.as_str().to_owned()),
                            session: scope.session.clone(),
                            project: scope.project.clone(),
                        };
                        self.record(
                            mapping,
                            Receipt::Registration { agent, ticket },
                            core,
                            &mut queue,
                        );
                    } else if let Some(waiter) = self.waiters.remove(&agent) {
                        let _ = waiter.send(true);
                    }
                }
                Out::RegisterRefused(agent) => {
                    if !core.is_registered(&agent) {
                        self.scopes.remove(&agent);
                    }
                    if let Some(waiter) = self.waiters.remove(&agent) {
                        let _ = waiter.send(false);
                    }
                }
                // The helper acted on an answer: only now is the replier told, and
                // the call leaves the other windows as answered.
                Out::Delivered(id) => {
                    if let Some(tx) = self.delivering.remove(&id) {
                        let _ = tx.send(Ok(()));
                    }
                    self.broker.hub.withdraw(
                        self.host,
                        self.task,
                        ApprovalId { run: self.run, id },
                        Why::Answered,
                    );
                }
                // The answer was written and the call ended otherwise, or the
                // helper never said: the replier is told, and the call leaves
                // every window, so none shows a call that is over.
                Out::Undelivered { id, refusal, why } => {
                    if let Some(tx) = self.delivering.remove(&id) {
                        let _ = tx.send(Err(refusal));
                    }
                    self.broker.hub.withdraw(
                        self.host,
                        self.task,
                        ApprovalId { run: self.run, id },
                        why,
                    );
                }
                Out::Probe(_) => {}
                Out::Close(why) => {
                    // An answer written and not confirmed went with the link: the
                    // helper may have acted on it, so its replier is never told
                    // that nothing was written.
                    for (_, tx) in self.delivering.drain() {
                        let _ = tx.send(Err(ReplyRefusal::Unconfirmed));
                    }
                    self.closed = Some(why);
                }
            }
        }
        // Nothing reached the broker if the run closed in this batch: the
        // reply is refused and the call goes with the link, never as answered.
        let result = replied.map(|result| {
            if result.is_ok() && core.closed() {
                Err(ReplyRefusal::NotLive)
            } else {
                result
            }
        });
        if let Some((tx, id, claim)) = reply.take() {
            // A step that gave a reply no result wrote nothing for it.
            match result.unwrap_or(Err(ReplyRefusal::NotLive)) {
                // Written to the channel, not yet known to have reached the
                // helper: the replier waits for its record of the call.
                Ok(()) => {
                    self.delivering.insert(id, tx);
                    claim.set_written();
                }
                Err(refusal) => {
                    let _ = tx.send(Err(refusal));
                    claim.set_answered();
                }
            }
        }
        self.publish(core);
    }

    /// Shows the run to the launcher as live only while the broker holds the
    /// policy last written, and as starting while a newer one waits to be applied.
    fn publish(&mut self, core: &Core) {
        let current = core.current();
        if current == self.published {
            return;
        }
        self.published = current;
        let state = match (&self.ready, current) {
            (Some(ready), true) => BrokerState::Live(LiveInfo {
                run: self.run,
                socket: ready.socket.clone(),
                spool: ready.spool.clone(),
            }),
            _ => BrokerState::Starting,
        };
        self.broker
            .hub
            .set_state(self.host, self.task, self.run, state);
    }
}
