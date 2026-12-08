// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The launch side of the guard (ADR 0038, ADR 0045; spec 27-R4, 27-R6): what
//! a launch on a guarded host asks of the broker, and how the broker's life is
//! tied to the sessions that use it.
//!
//! # State of one host
//!
//! ```text
//! no broker --admit--> starting --> live (hook in the plan) --launched--> in use
//!                         |            \--> refused (hook not in the plan yet)
//!                         |--> refused with the broker's reason
//!                         \--> still starting: refused, and the broker is kept
//! kept --live--> kept until its deadline, for the next launch
//! kept --deadline, or another reason, and no other user--> no broker
//! in use --session ended, others remain--> in use (the agent is unregistered)
//! in use --last session ended--> no broker (the channel closes)
//! any --host removed--> no broker
//! refused, nothing else holds the broker --> no broker
//! ```
//!
//! # Invariants
//!
//! 1. A guarded launch is admitted only when the broker of the host is
//!    [`Availability::Live`] on the current policy and the launch plan routes
//!    shell tools through the broker's fail-closed check. Anything else refuses
//!    with the broker's own reason or the CLI's limitation.
//! 2. The broker is started by a launch the user asked for and by nothing else.
//!    A refused launch that nothing else holds the broker for stops it again,
//!    except a broker still starting: one keep per host holds it until it
//!    leaves `Starting` for a reason, or until [`KEEP_STARTING`] after the
//!    launch, the broker's own open and ready deadlines. A slow helper is then
//!    live for the next launch, and a broker that never comes up is stopped.
//! 3. A broker stops when the last session that used it ends or the host is
//!    removed. A start in flight (`pending`) counts as a user of the broker, so
//!    the end of an older session does not close the channel under it.
//! 4. The ledger is bounded by [`MAX_TRACKED`]: past it a launch is refused.
//!
//! O(1) per admit and per end, plus an O([`MAX_TRACKED`]) scan of the ledger
//! to count a host's users.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tauminus_domain::agent_launch::AgentCli;
use tauminus_domain::{HostId, SessionKey};

use super::Unavailable;
use super::hub::{Availability, LiveInfo};
use super::run::{GuardBroker, RegisterError};
use crate::agents::{AgentChange, AgentList, ListEvent};
use crate::ports::{AgentRuntimeError, AgentStarted};

/// Guarded sessions tracked at once, over every host.
pub const MAX_TRACKED: usize = 256;

/// How long an admit waits for a broker that is starting.
pub const START_WAIT: Duration = Duration::from_secs(3);

/// How long a broker still starting when its launch gave up on it is kept:
/// the broker's own deadlines to open the channel and to hear the helper
/// (20 s each).
pub const KEEP_STARTING: Duration = Duration::from_secs(40);

const POLL: Duration = Duration::from_millis(50);

/// ADR 0045 requires all three guarantees before a guarded Claude start or resume.
pub const CLAUDE_GUARD_UNAVAILABLE: &str = "Claude Code is unavailable on guarded hosts. A signal can interrupt its check, managed settings can disable its hooks, and an installed mod can override a denial.";

/// The broker is live but this CLI's launch plan does not carry a guard hook.
const NO_HOOK: &str = "The guard is running on this host, but the launch cannot carry its pre-tool hook yet, so agents stay unavailable here.";

const TOO_MANY: &str = "Too many guarded agent sessions are open. End one to start another.";

/// The link incarnation of a saved host, as `HostLinks` numbers it.
pub trait LinkIncarnations: Send + Sync + 'static {
    /// `None` for a host without a link entry.
    fn incarnation(&self, host: &HostId) -> Option<u64>;
}

struct Tracked {
    host: HostId,
    incarnation: u64,
    agent: String,
    /// Only set after the helper acknowledges this launch on its admitted run.
    registered_run: Option<u64>,
    /// The list of sessions has shown this one. A rebuilt list drops only a
    /// session it showed before: one that `launched` tracked a moment before
    /// the use case recorded it is not in the list yet.
    seen: bool,
}

#[derive(Default)]
struct Ledger {
    sessions: HashMap<SessionKey, Tracked>,
    /// Admitted launches that have not finished, by host.
    pending: HashMap<HostId, usize>,
    /// Hosts whose broker is kept while it starts: its incarnation and the
    /// ticket of the keep, so a keep that ended never ends a later one.
    kept: HashMap<HostId, (u64, u64)>,
    tickets: u64,
}

impl Ledger {
    fn users(&self, host: &HostId) -> usize {
        self.sessions.values().filter(|s| &s.host == host).count()
            + self.pending.get(host).copied().unwrap_or(0)
            + usize::from(self.kept.contains_key(host))
    }

    /// An admitted launch of `host` has finished or failed.
    fn give_back(&mut self, host: &HostId) {
        if let Some(count) = self.pending.get_mut(host) {
            *count -= 1;
            if *count == 0 {
                self.pending.remove(host);
            }
        }
    }

    fn total(&self) -> usize {
        self.sessions.len() + self.pending.values().sum::<usize>()
    }
}

/// What a guarded launch asks, and ends, on the broker of its host.
pub struct LaunchGuard {
    broker: Arc<GuardBroker>,
    links: Arc<dyn LinkIncarnations>,
    admits: fn(AgentCli) -> bool,
    ledger: Mutex<Ledger>,
}

impl std::fmt::Debug for LaunchGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LaunchGuard").finish_non_exhaustive()
    }
}

/// A launch the broker admitted. Dropping it unfinished (the start failed)
/// gives its place back, and stops the broker if nothing else holds it.
pub struct Admission {
    guard: Arc<LaunchGuard>,
    host: HostId,
    incarnation: u64,
    info: LiveInfo,
    open: bool,
}

impl std::fmt::Debug for Admission {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Admission")
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}

impl Admission {
    /// The run, socket and spool the hook is written with.
    #[must_use]
    pub fn info(&self) -> &LiveInfo {
        &self.info
    }
}

impl Drop for Admission {
    fn drop(&mut self) {
        if self.open {
            self.guard
                .release(&self.host, self.incarnation, /* ended */ None);
        }
    }
}

impl LaunchGuard {
    /// `admits` reports which CLIs have a guarded launch plan. Claude Code
    /// stays unavailable even with a pre-tool hook (ADR 0045).
    #[must_use]
    pub fn new(
        broker: Arc<GuardBroker>,
        links: Arc<dyn LinkIncarnations>,
        admits: fn(AgentCli) -> bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            broker,
            links,
            admits,
            ledger: Mutex::default(),
        })
    }

    fn ledger(&self) -> std::sync::MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks for the broker of `host`: starts it, waits up to [`START_WAIT`] for
    /// it to leave `Starting`, and admits the launch only on the terms of
    /// invariant 1.
    ///
    /// # Errors
    /// The sentence to show the user.
    pub async fn admit(
        self: &Arc<Self>,
        host: &HostId,
        cli: AgentCli,
    ) -> Result<Admission, String> {
        let Some(incarnation) = self.links.incarnation(host) else {
            return Err(Unavailable::NoLink.message());
        };
        {
            let mut ledger = self.ledger();
            if ledger.total() >= MAX_TRACKED {
                return Err(TOO_MANY.to_owned());
            }
            *ledger.pending.entry(host.clone()).or_insert(0) += 1;
            // A keep made under an older link now holds the broker this
            // launch starts: when it is the last user, it stops that one.
            if let Some((kept, _)) = ledger.kept.get_mut(host) {
                *kept = (*kept).max(incarnation);
            }
        }
        // From here the place is held: a refusal below gives it back.
        let mut admission = Admission {
            guard: Arc::clone(self),
            host: host.clone(),
            incarnation,
            info: LiveInfo {
                run: 0,
                socket: String::new(),
                spool: String::new(),
            },
            open: true,
        };
        let _ = self.broker.start(host, incarnation);
        let mut waited = Duration::ZERO;
        let verdict = loop {
            match self.broker.availability(host) {
                Availability::Unavailable(Unavailable::Starting) if waited < START_WAIT => {
                    tokio::time::sleep(POLL).await;
                    waited += POLL;
                }
                other => break other,
            }
        };
        match verdict {
            Availability::Live(_) if cli == AgentCli::ClaudeCode => {
                Err(CLAUDE_GUARD_UNAVAILABLE.to_owned())
            }
            Availability::Live(info) if (self.admits)(cli) => {
                admission.info = info;
                Ok(admission)
            }
            Availability::Live(_) => Err(NO_HOOK.to_owned()),
            // A helper slower than the wait: stopping its broker now would
            // refuse every launch after this one too.
            Availability::Unavailable(Unavailable::Starting) => {
                self.keep_starting(&mut admission);
                Err(Unavailable::Starting.message())
            }
            // The broker is stopped with this refusal, so "starting it again"
            // would be untrue: the launch says what to do instead.
            Availability::Unavailable(Unavailable::BrokerLost(why)) => Err(format!(
                "The guard on this host could not start ({why}). Start the agent again when the host is connected."
            )),
            Availability::Unavailable(why) => Err(why.message()),
        }
    }

    /// Turns the place of a launch refused while its broker starts into the
    /// host's keep, so the broker has a user throughout.
    fn keep_starting(self: &Arc<Self>, admission: &mut Admission) {
        let host = admission.host.clone();
        let incarnation = admission.incarnation;
        let ticket = {
            let mut ledger = self.ledger();
            ledger.give_back(&host);
            if ledger.kept.contains_key(&host) {
                None
            } else {
                ledger.tickets += 1;
                let ticket = ledger.tickets;
                ledger.kept.insert(host.clone(), (incarnation, ticket));
                Some(ticket)
            }
        };
        admission.open = false;
        if let Some(ticket) = ticket {
            let guard = Arc::clone(self);
            tokio::spawn(async move { guard.kept(host, ticket).await });
        }
    }

    /// Holds the keep of `host` while its broker starts, or while it is live,
    /// until [`KEEP_STARTING`] has passed; then gives it back, which stops the
    /// broker of the keep's newest incarnation when nothing else uses it. O(1)
    /// per poll of [`POLL`].
    async fn kept(self: Arc<Self>, host: HostId, ticket: u64) {
        let deadline = tokio::time::Instant::now() + KEEP_STARTING - START_WAIT;
        while tokio::time::Instant::now() < deadline
            && matches!(
                self.broker.availability(&host),
                Availability::Unavailable(Unavailable::Starting) | Availability::Live(_)
            )
        {
            tokio::time::sleep(POLL).await;
        }
        let mut ledger = self.ledger();
        // The host was removed meanwhile, or this keep was replaced.
        let Some(&(incarnation, kept)) = ledger.kept.get(&host) else {
            return;
        };
        if kept != ticket {
            return;
        }
        ledger.kept.remove(&host);
        if ledger.users(&host) == 0 {
            // Under the ledger's lock, as in `release`.
            let _ = self.broker.stop(&host, Some(incarnation));
        }
    }

    /// Runs a launch on a guarded host: admits it, runs `start`, and gives the
    /// session to the broker. A start that fails gives its place back. A
    /// registration the broker refuses after a good start is not an error of
    /// the launch: the session exists and cannot be hidden, and the broker
    /// denies what an agent it does not know holds.
    ///
    /// # Errors
    /// [`AgentRuntimeError::Unavailable`] with the refusal text, or the error
    /// `start` gave.
    pub async fn start_guarded<F>(
        self: &Arc<Self>,
        host: &HostId,
        project: Option<&tauminus_domain::ProjectId>,
        cli: AgentCli,
        start: impl FnOnce(&LiveInfo) -> F,
    ) -> Result<AgentStarted, AgentRuntimeError>
    where
        F: Future<Output = Result<AgentStarted, AgentRuntimeError>>,
    {
        let admission = self
            .admit(host, cli)
            .await
            .map_err(AgentRuntimeError::Unavailable)?;
        let started = start(admission.info()).await?;
        let _ = self
            .launched_scoped(
                admission,
                started.key.clone(),
                (
                    started.agent.as_str(),
                    started
                        .session
                        .as_ref()
                        .map(tauminus_domain::agent_launch::LaunchToken::as_str),
                ),
                cli.name(),
                project,
            )
            .await;
        Ok(started)
    }

    /// The start succeeded: the session belongs to the broker now, and its
    /// agent is registered with it. A refused registration leaves the session
    /// tracked (it exists), and the broker denies what an unregistered agent
    /// holds.
    ///
    /// # Errors
    /// [`RegisterError`] when the broker did not take the agent.
    pub async fn launched(
        &self,
        admission: Admission,
        session: SessionKey,
        agent: &str,
        name: &str,
    ) -> Result<(), RegisterError> {
        self.launched_scoped(admission, session, (agent, None), name, None)
            .await
    }

    async fn launched_scoped(
        &self,
        mut admission: Admission,
        session: SessionKey,
        (agent, token): (&str, Option<&str>),
        name: &str,
        project: Option<&tauminus_domain::ProjectId>,
    ) -> Result<(), RegisterError> {
        let scope = super::run::Scope {
            token: None,
            session: format!(
                "{}/{}/{}",
                admission.host.as_str(),
                session.instance.as_str(),
                session.runtime_id.as_str()
            ),
            project: project.map(ToString::to_string),
        };
        {
            let mut ledger = self.ledger();
            ledger.give_back(&admission.host);
            ledger.sessions.insert(
                session.clone(),
                Tracked {
                    host: admission.host.clone(),
                    incarnation: admission.incarnation,
                    agent: agent.to_owned(),
                    registered_run: None,
                    seen: false,
                },
            );
        }
        admission.open = false;
        let registered_run = self
            .broker
            .register_scoped(&admission.host, agent, token, name, Some(scope))
            .await?;
        if registered_run == admission.info.run
            && let Some(tracked) = self.ledger().sessions.get_mut(&session)
            && tracked.agent == agent
            && tracked.incarnation == admission.incarnation
        {
            tracked.registered_run = Some(registered_run);
        }
        Ok(())
    }

    /// Whether the current broker acknowledged this exact process on its
    /// original link. A pending/refused registration or reused session key
    /// cannot supply evidence for the replacement process.
    #[must_use]
    pub fn registration_confirmed(&self, session: &SessionKey, agent: &str) -> bool {
        let ledger = self.ledger();
        let Some(tracked) = ledger.sessions.get(session) else {
            return false;
        };
        tracked.agent == agent
            && self.links.incarnation(&tracked.host) == Some(tracked.incarnation)
            && tracked.registered_run.is_some_and(|run| {
                self.broker
                    .hub
                    .live_run(&tracked.host, tracked.incarnation, run)
            })
    }

    /// Invalidate displayed registration evidence when a broker run goes away.
    #[must_use]
    fn run_changes(&self) -> tokio::sync::watch::Receiver<()> {
        self.broker.hub.run_changes()
    }

    /// The runtime confirmed `session` is gone.
    pub fn session_ended(&self, session: &SessionKey) {
        self.end(|key| key == session);
    }

    /// The list was rebuilt and names `keep`: a tracked session that the list
    /// showed before and does not name is gone, and one it names is now seen.
    pub fn reconcile(&self, keep: &HashSet<SessionKey>) {
        let gone: Vec<SessionKey> = {
            let mut ledger = self.ledger();
            ledger
                .sessions
                .iter_mut()
                .filter_map(|(key, tracked)| {
                    if keep.contains(key) {
                        tracked.seen = true;
                        None
                    } else {
                        tracked.seen.then(|| key.clone())
                    }
                })
                .collect()
        };
        self.end(|key| gone.contains(key));
    }

    /// The list shows `session`.
    pub fn shown(&self, session: &SessionKey) {
        if let Some(tracked) = self.ledger().sessions.get_mut(session) {
            tracked.seen = true;
        }
    }

    /// A link of `host` was removed: the broker of the incarnation its tracked
    /// sessions used stops, and those sessions are forgotten. A broker a newer
    /// link started stays (`stop` ignores an entry of a later incarnation), and
    /// a host with no tracked session has none to stop here: a refused launch
    /// stops its own.
    pub fn host_removed(&self, host: &HostId) {
        let mut ledger = self.ledger();
        let newest = ledger
            .sessions
            .values()
            .filter(|tracked| &tracked.host == host)
            .map(|tracked| tracked.incarnation)
            .max();
        ledger.sessions.retain(|_, tracked| &tracked.host != host);
        let kept = ledger.kept.remove(host).map(|(incarnation, _)| incarnation);
        // Under the ledger's lock, as in `release`.
        if let Some(incarnation) = newest.max(kept) {
            let _ = self.broker.stop(host, Some(incarnation));
        }
    }

    fn end(&self, gone: impl Fn(&SessionKey) -> bool) {
        let removed: Vec<Tracked> = {
            let mut ledger = self.ledger();
            let keys: Vec<SessionKey> = ledger
                .sessions
                .keys()
                .filter(|key| gone(key))
                .cloned()
                .collect();
            keys.iter()
                .filter_map(|key| ledger.sessions.remove(key))
                .collect()
        };
        for tracked in removed {
            self.release(&tracked.host, tracked.incarnation, Some(&tracked.agent));
        }
    }

    /// Gives a user of the broker back: the last one stops it, another one
    /// keeps it and takes the agent off it.
    fn release(&self, host: &HostId, incarnation: u64, ended: Option<&str>) {
        let mut ledger = self.ledger();
        if ended.is_none() {
            ledger.give_back(host);
        }
        if ledger.users(host) == 0 {
            // Stopped under the ledger's lock, so an admit cannot count itself
            // a user between this decision and the stop, and then find its
            // broker gone. `GuardBroker::stop` is synchronous and takes only the
            // hub's lock; the hub and the host's task never call into the
            // ledger, so the two locks are always taken in this order.
            let _ = self.broker.stop(host, Some(incarnation));
        } else if let Some(agent) = ended {
            drop(ledger);
            self.broker.unregister(host, agent);
        }
    }

    /// Follows the list of agent sessions until it ends: a removed row ends its
    /// session, and a list that was rebuilt ends the sessions it showed and no longer names.
    pub async fn follow(
        self: Arc<Self>,
        mut list: AgentList,
        sessions: std::sync::Weak<crate::agents::AgentSessions>,
    ) {
        let mut runs = self.run_changes();
        runs.mark_changed();
        loop {
            let event = tokio::select! {
                event = list.next() => {
                    let Some(event) = event else { break };
                    event
                }
                change = runs.changed() => {
                    let Some(sessions) = sessions.upgrade() else { break };
                    if change.is_err() { break; }
                    let expired: Vec<_> = self.ledger().sessions.iter_mut().filter_map(|(key, tracked)| {
                        let run = tracked.registered_run?;
                        if self.broker.hub.live_run(&tracked.host, tracked.incarnation, run) {
                            return None;
                        }
                        tracked.registered_run = None;
                        Some(key.clone())
                    }).collect();
                    sessions.guard_registrations_changed(&expired);
                    continue;
                }
            };
            match event {
                ListEvent::Rows(rows) => {
                    let keep: HashSet<SessionKey> = rows.into_iter().map(|row| row.key).collect();
                    self.reconcile(&keep);
                }
                ListEvent::Change(AgentChange::Removed(key)) => self.session_ended(&key),
                ListEvent::Change(AgentChange::Row(row, _)) => self.shown(&row.key),
            }
        }
    }
}
