// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Installing tmux on a host, only on the user's action (ADR 0043).
//!
//! Nothing here is reachable from preflight, a rescan, a reconnect or an agent: the only way in
//! is [`HostInstalls::plan`] followed by [`HostInstalls::run`], and both are called from the
//! two IPC commands a click starts. `plan` reads the host with one fixed read-only script and
//! offers a single-use approval. `run` claims it once, recomputes everything the approval
//! stood on, runs the commands one by one on a live link and checks the result with a fresh
//! probe. The installer's exit status alone never marks the runtime installed.
//!
//! Invariants, kept by [`tauminus_domain::host_install::Phase`] and the code below:
//!
//! 1. One install per host at a time. A slot has one phase, and a running slot refuses a plan.
//! 2. An approval is claimed once. A second claim, from any window, runs nothing.
//! 3. A result applies to its own run: an old plan, an old endpoint binding or a cancelled run
//!    leaves the slot as it is, and the inventory is written only through [`Preflight`], which
//!    refuses a binding the host no longer has.
//! 4. A failure, an interruption or a cancel never marks tmux installed, and no step erases the
//!    last known inventory: an inconclusive check keeps the old facts.
//! 5. Every reason shown is a closed code with a fixed message. The only free text is a
//!    sanitized, bounded tail of the log, shown collapsed.
//! 6. A guard that cannot be read denies. A host with the guard on asks for its typed name,
//!    checked here against the name the host book gives, never against the caller's claim.

mod commands;
mod facts;
mod log;
#[cfg(test)]
mod tests;

use crate::ports::{BoxFuture, Clock, ExecError, ExecOutput, HostExec};
use crate::preflight::Preflight;
use commands::{Step, StepRole, digest, display, request, tmux_steps};
use facts::{HostFacts, Privilege, decide};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tauminus_domain::host_install::{
    Binding, Difference, Event, FailCause, InstallRuntime, Interruption, MANUAL_GENERIC, Outcome,
    PackageManager, Phase, PlanId, Refusal,
};
use tauminus_domain::preflight::{CheckStatus, HostInventory};
use tauminus_domain::{HostRef, OsFamily, TmuxVersion};
use tokio::sync::watch;

pub use log::{LINE_CAP, LOG_CAP, VIEW_CAP};

/// The whole run, all commands together.
pub const RUN_DEADLINE: Duration = Duration::from_secs(600);
/// A plan older than this is never run.
pub const PLAN_TTL_MS: u64 = 5 * 60 * 1000;
/// The read of the host's guard.
pub const GUARD_TIMEOUT: Duration = Duration::from_secs(5);
/// The read-only probe of the host.
const FACTS_TIMEOUT: Duration = Duration::from_secs(15);

/// A live link to a host, taken for one explicit action. It never logs in and never prompts.
#[derive(Clone)]
pub struct InstallLease {
    pub exec: Arc<dyn HostExec>,
    pub family: OsFamily,
    /// The binding of the login the link was made for; `None` for This computer.
    pub binding: Binding,
}

impl std::fmt::Debug for InstallLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstallLease")
            .field("family", &self.family)
            .finish_non_exhaustive()
    }
}

pub trait InstallLeases: Send + Sync + 'static {
    /// `NoLiveLink` when the host is not Connected.
    fn lease<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<InstallLease, Refusal>>;
}

/// What the prod guard says of a host now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardRead {
    /// The name shown to the user.
    pub label: String,
    /// The host name to type, when the guard is on for the host.
    pub confirm_name: Option<String>,
    pub revision: u64,
}

pub trait InstallGuard: Send + Sync + 'static {
    /// `Err` when the policy cannot be read. The caller denies.
    fn read<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<GuardRead, ()>>;
}

/// Where a run reports progress. Calls are short and never block.
pub trait InstallEvents: Send + Sync {
    fn step(&self, index: usize, total: usize, command: &str);
    /// Sanitized text, one line without its newline.
    fn log(&self, line: &str);
}

/// A plan the dialog shows, and nothing else of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanView {
    pub id: String,
    pub host_label: String,
    pub runtime: InstallRuntime,
    /// The account the commands run as.
    pub account: String,
    pub permission: String,
    pub changes: String,
    /// The commands, verbatim, in order.
    pub commands: Vec<String>,
    /// The host name to type before the run, when the guard is on.
    pub confirm_name: Option<String>,
    pub expires_ms: u64,
}

/// Why a plan was not offered: a closed code and the instructions for a person to follow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    pub refusal: Refusal,
    pub manual: Option<String>,
}

impl From<Refusal> for Refused {
    fn from(refusal: Refusal) -> Self {
        Self {
            refusal,
            manual: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhaseName {
    Idle,
    Offered,
    Running,
    Ended,
}

/// How the last install of a host ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutcomeView {
    pub outcome: Outcome,
    pub message: String,
    pub retry: bool,
}

/// The slot of one host, for the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusView {
    pub phase: PhaseName,
    pub plan: Option<PlanView>,
    /// The step running or last started, 1-based, with the number of steps.
    pub step: Option<(usize, usize)>,
    pub outcome: Option<OutcomeView>,
    /// True only after a verified success: the one state the host reads as ready.
    pub ready: bool,
    pub log: String,
    pub log_cut: bool,
}

#[derive(Debug, Clone)]
struct InstallPlan {
    id: PlanId,
    label: String,
    runtime: InstallRuntime,
    manager: PackageManager,
    user: String,
    uid: u32,
    privilege: Privilege,
    steps: Vec<Step>,
    digest: String,
    guard: GuardRead,
    inventory_rev: String,
    binding: Binding,
    built_ms: u64,
}

/// What a read of the host and its settings gives, before an id and a time are added.
struct Assessment {
    manager: PackageManager,
    user: String,
    uid: u32,
    privilege: Privilege,
    steps: Vec<Step>,
    digest: String,
    guard: GuardRead,
    inventory_rev: String,
}

struct Slot {
    phase: Phase,
    plan: Option<Arc<InstallPlan>>,
    log: Arc<Mutex<log::LogRing>>,
    step: Option<(usize, usize)>,
    cancel: Option<watch::Sender<bool>>,
}

impl Slot {
    fn new() -> Self {
        Self {
            phase: Phase::Idle,
            plan: None,
            log: Arc::default(),
            step: None,
            cancel: None,
        }
    }
}

pub struct HostInstalls {
    leases: Arc<dyn InstallLeases>,
    guard: Arc<dyn InstallGuard>,
    preflight: Arc<Preflight>,
    clock: Arc<dyn Clock>,
    slots: Mutex<HashMap<HostRef, Slot>>,
    counter: std::sync::atomic::AtomicU64,
}

impl std::fmt::Debug for HostInstalls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostInstalls").finish_non_exhaustive()
    }
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut text, byte| {
            write!(text, "{byte:02x}").expect("formatting a String cannot fail");
            text
        })
}

/// What the check of the runtimes group last read, as one digest. A rescan changes it, so a
/// plan built on an older check is refused at the claim.
fn inventory_revision(inventory: &HostInventory) -> String {
    let mut text = String::new();
    if let Some(probe) = inventory.probe("runtimes") {
        let _ = write!(text, "{:?}:{}", probe.status, probe.checked_ms);
        for fact in &probe.data {
            let _ = write!(
                text,
                "|{}:{}:{}",
                fact.name,
                fact.path,
                fact.version.as_deref().unwrap_or("")
            );
        }
    }
    hex(&Sha256::digest(text.as_bytes()))
}

fn has_tmux(inventory: &HostInventory) -> bool {
    inventory
        .probe("runtimes")
        .is_some_and(|p| p.data.iter().any(|d| d.name == "tmux"))
}

/// The fresh check's verdict on tmux.
#[derive(Debug, PartialEq, Eq)]
enum Verified {
    Current(String),
    TooOld(String),
    Missing,
    Unknown,
}

fn verdict(inventory: &HostInventory) -> Verified {
    let Some(probe) = inventory.probe("runtimes") else {
        return Verified::Unknown;
    };
    if !matches!(probe.status, CheckStatus::Found | CheckStatus::NotFound) {
        return Verified::Unknown;
    }
    let Some(tmux) = probe.data.iter().find(|d| d.name == "tmux") else {
        return Verified::Missing;
    };
    let version = tmux.version.as_deref().unwrap_or("").trim();
    let version = version.strip_prefix("tmux ").unwrap_or(version);
    match TmuxVersion::parse(version) {
        Some(parsed) if parsed >= TmuxVersion::MIN => Verified::Current(version.to_owned()),
        Some(_) => Verified::TooOld(version.to_owned()),
        None => Verified::Unknown,
    }
}

fn outcome_message(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Succeeded { version } => format!("tmux {version} is installed and checked."),
        Outcome::TooOld { version } => format!(
            "tmux {version} was installed, which is older than 3.2. Tabs that use control mode stay off."
        ),
        Outcome::CheckFailed => {
            "The commands finished, but the check afterwards could not tell what the host has."
                .to_owned()
        }
        Outcome::Failed { cause, exit } => match exit {
            Some(code) => format!("{} Exit code {code}.", cause.message()),
            None => cause.message().to_owned(),
        },
        Outcome::Interrupted(why) => format!(
            "{} The host's state is unknown until the next check.",
            why.message()
        ),
        Outcome::Rejected(why) => format!("Nothing ran. {}", why.message()),
    }
}

impl HostInstalls {
    pub fn new(
        leases: Arc<dyn InstallLeases>,
        guard: Arc<dyn InstallGuard>,
        preflight: Arc<Preflight>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            leases,
            guard,
            preflight,
            clock,
            slots: Mutex::new(HashMap::new()),
            counter: std::sync::atomic::AtomicU64::new(0),
        }
    }

    /// A fresh, unguessable id: two `SipHash` outputs keyed by the process's random seed over a
    /// counter and the clock. The approval is single-use and local, so this is enough.
    fn new_id(&self) -> PlanId {
        use std::hash::{BuildHasher, Hasher};
        let n = self
            .counter
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut id = String::with_capacity(32);
        for half in 0..2u64 {
            let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
            hasher.write_u64(n);
            hasher.write_u64(half);
            hasher.write_u64(self.clock.unix_ms());
            let _ = write!(id, "{:016x}", hasher.finish());
        }
        PlanId::new(id)
    }

    /// Reads the host and its settings and chooses the commands. Changes nothing on the host.
    /// The same function builds a plan and checks it again at the claim.
    async fn assess(
        &self,
        host: &HostRef,
        runtime: InstallRuntime,
        lease: &InstallLease,
    ) -> Result<Assessment, Refused> {
        if runtime == InstallRuntime::HerdrCore {
            return Err(Refusal::HerdrUnsupported.into());
        }
        if lease.family == OsFamily::Windows {
            return Err(Refused {
                refusal: Refusal::NoMethod,
                manual: Some(MANUAL_GENERIC.to_owned()),
            });
        }
        // A guard that fails or does not answer in time denies.
        let guard = tokio::time::timeout(GUARD_TIMEOUT, self.guard.read(host))
            .await
            .map_err(|_| Refusal::GuardUnavailable)?
            .map_err(|()| Refusal::GuardUnavailable)?;
        let inventory = self
            .preflight
            .inventory_get(host)
            .await
            .map_err(|_| Refusal::ProbeFailed)?;
        if inventory.probe("runtimes").is_none() {
            return Err(Refusal::NeedsCheck.into());
        }
        let facts = self.read_facts(host, lease).await?;
        let (manager, program, privilege) = decide(&facts, runtime).map_err(|refusal| Refused {
            refusal,
            manual: refusal.shows_manual().then(|| {
                facts::manual_for(&facts).map_or_else(|| MANUAL_GENERIC.to_owned(), str::to_owned)
            }),
        })?;
        // The inventory lists a tmux the live read no longer finds: the check is out of date.
        if has_tmux(&inventory) {
            return Err(Refusal::NeedsCheck.into());
        }
        let steps = tmux_steps(manager, &program, privilege == Privilege::Sudo);
        Ok(Assessment {
            manager,
            user: facts.user,
            uid: facts.uid,
            privilege,
            digest: digest(&steps),
            steps,
            guard,
            inventory_rev: inventory_revision(&inventory),
        })
    }

    async fn read_facts(&self, host: &HostRef, lease: &InstallLease) -> Result<HostFacts, Refusal> {
        // The lease puts the script on the wire as one plain word, as for a preflight.
        let mut probe =
            crate::ports::ExecRequest::new(vec!["sh".to_owned(), "-c".to_owned(), facts::script()]);
        probe.max_output = facts::FACTS_CAP;
        probe.timeout = FACTS_TIMEOUT;
        probe.live_only = true;
        let output: ExecOutput =
            match tokio::time::timeout(FACTS_TIMEOUT, lease.exec.run(host, probe)).await {
                Ok(Ok(output)) => output,
                Ok(Err(ExecError::Unreachable(_))) | Err(_) => return Err(Refusal::NoLiveLink),
                Ok(Err(_)) => return Err(Refusal::ProbeFailed),
            };
        if output.truncated || output.code != Some(0) {
            return Err(Refusal::ProbeFailed);
        }
        let parsed = facts::parse(&output.stdout).ok_or(Refusal::ProbeFailed)?;
        Ok(parsed)
    }

    /// Reads the host and offers one approval that names the commands. Runs nothing that
    /// changes the host.
    pub async fn plan(&self, host: &HostRef, runtime: InstallRuntime) -> Result<PlanView, Refused> {
        if runtime == InstallRuntime::HerdrCore {
            return Err(Refusal::HerdrUnsupported.into());
        }
        if locked(&self.slots)
            .get(host)
            .is_some_and(|slot| slot.phase.is_running())
        {
            return Err(Refusal::InProgress.into());
        }
        let lease = self.leases.lease(host).await?;
        let assessed = self.assess(host, runtime, &lease).await?;
        let plan = InstallPlan {
            id: self.new_id(),
            label: assessed.guard.label.clone(),
            runtime,
            manager: assessed.manager,
            user: assessed.user,
            uid: assessed.uid,
            privilege: assessed.privilege,
            steps: assessed.steps,
            digest: assessed.digest,
            guard: assessed.guard,
            inventory_rev: assessed.inventory_rev,
            binding: lease.binding.clone(),
            built_ms: self.clock.unix_ms(),
        };
        let view = plan_view(&plan);
        let mut slots = locked(&self.slots);
        let slot = slots.entry(host.clone()).or_insert_with(Slot::new);
        slot.phase
            .apply(Event::Offer {
                plan: plan.id.clone(),
                binding: plan.binding.clone(),
            })
            .map_err(Refused::from)?;
        slot.plan = Some(Arc::new(plan));
        slot.log = Arc::default();
        slot.step = None;
        slot.cancel = None;
        Ok(view)
    }

    /// The slot of a host as the view shows it.
    #[must_use]
    pub fn status(&self, host: &HostRef) -> StatusView {
        let slots = locked(&self.slots);
        let Some(slot) = slots.get(host) else {
            return StatusView {
                phase: PhaseName::Idle,
                plan: None,
                step: None,
                outcome: None,
                ready: false,
                log: String::new(),
                log_cut: false,
            };
        };
        let (log, log_cut) = locked(&slot.log).tail(VIEW_CAP);
        let (phase, outcome) = match &slot.phase {
            Phase::Idle => (PhaseName::Idle, None),
            Phase::Offered { .. } => (PhaseName::Offered, None),
            Phase::Running { .. } => (PhaseName::Running, None),
            Phase::Ended { outcome, .. } => (
                PhaseName::Ended,
                Some(OutcomeView {
                    message: outcome_message(outcome),
                    retry: outcome.offers_retry(),
                    outcome: outcome.clone(),
                }),
            ),
        };
        StatusView {
            phase,
            plan: slot.plan.as_deref().map(plan_view),
            step: slot.step,
            outcome,
            ready: slot.phase.is_ready(),
            log,
            log_cut,
        }
    }

    /// Closes the result of an ended install.
    pub fn dismiss(&self, host: &HostRef) -> Result<(), Refusal> {
        let mut slots = locked(&self.slots);
        let slot = slots.get_mut(host).ok_or(Refusal::NotEnded)?;
        slot.phase.apply(Event::Dismiss)?;
        slot.plan = None;
        Ok(())
    }

    /// Withdraws an offer, or stops a running install. A running install ends interrupted: the
    /// package manager may have changed the host, so it is never reported as undone.
    pub fn cancel(&self, host: &HostRef) -> Result<(), Refusal> {
        let mut slots = locked(&self.slots);
        let slot = slots.get_mut(host).ok_or(Refusal::NothingToCancel)?;
        let was_running = slot.phase.is_running();
        slot.phase.apply(Event::Cancel)?;
        if was_running {
            if let Some(cancel) = slot.cancel.take() {
                cancel.send_replace(true);
            }
        } else {
            // A withdrawn offer leaves nothing to claim.
            slot.plan = None;
        }
        Ok(())
    }

    /// Takes the approval: typed name first (a wrong name burns nothing), then one atomic claim.
    fn claim(
        &self,
        host: &HostRef,
        plan_id: &str,
        typed: Option<&str>,
    ) -> Result<Claimed, Refusal> {
        let mut slots = locked(&self.slots);
        let slot = slots.get_mut(host).ok_or(Refusal::PlanGone)?;
        let plan = slot
            .plan
            .clone()
            .filter(|p| p.id.as_str() == plan_id)
            .ok_or(Refusal::PlanGone)?;
        if let Some(name) = &plan.guard.confirm_name
            && typed.map(str::trim) != Some(name.as_str())
        {
            return Err(Refusal::NameMismatch);
        }
        slot.phase.apply(Event::Claim {
            plan: plan.id.clone(),
            binding: plan.binding.clone(),
        })?;
        slot.log = Arc::default();
        slot.step = None;
        let (cancel, watcher) = watch::channel(false);
        slot.cancel = Some(cancel);
        Ok(Claimed {
            plan,
            cancelled: watcher,
            log: Arc::clone(&slot.log),
        })
    }

    /// Runs an approved plan: one claim, a recompute, the commands, a fresh check. Returns the
    /// slot as it stands afterwards. A refusal before the claim runs nothing and changes nothing.
    pub async fn run(
        &self,
        host: &HostRef,
        plan_id: &str,
        typed: Option<&str>,
        events: &dyn InstallEvents,
    ) -> Result<StatusView, Refusal> {
        let claimed = self.claim(host, plan_id, typed)?;
        let outcome = if self.clock.unix_ms() > claimed.plan.built_ms + PLAN_TTL_MS {
            Outcome::Rejected(Difference::Expired)
        } else {
            let mut cancelled = claimed.cancelled.clone();
            tokio::select! {
                biased;
                _ = cancelled.wait_for(|stop| *stop) => Outcome::Interrupted(Interruption::Cancelled),
                outcome = self.execute(host, &claimed.plan, &claimed.log, events) => outcome,
            }
        };
        // A result for a run that was cancelled in the meantime finds the slot ended and is ignored.
        let mut slots = locked(&self.slots);
        if let Some(slot) = slots.get_mut(host) {
            let _ = slot.phase.apply(Event::Finish {
                plan: claimed.plan.id.clone(),
                binding: claimed.plan.binding.clone(),
                outcome,
            });
            slot.cancel = None;
        }
        drop(slots);
        Ok(self.status(host))
    }

    async fn execute(
        &self,
        host: &HostRef,
        plan: &Arc<InstallPlan>,
        ring: &Arc<Mutex<log::LogRing>>,
        events: &dyn InstallEvents,
    ) -> Outcome {
        let Ok(lease) = self.leases.lease(host).await else {
            return Outcome::Rejected(Difference::Link);
        };
        if lease.binding != plan.binding {
            return Outcome::Rejected(Difference::Binding);
        }
        // Everything the approval stood on, read again. Any difference stops before a command.
        match self.assess(host, plan.runtime, &lease).await {
            Ok(now) => {
                if let Some(difference) = differs(plan, &now) {
                    return Outcome::Rejected(difference);
                }
            }
            Err(_) => return Outcome::Rejected(Difference::Host),
        }
        let deadline = tokio::time::Instant::now() + RUN_DEADLINE;
        let total = plan.steps.len();
        let sink = |bytes: &[u8]| {
            let lines = locked(ring).push(bytes);
            for line in lines {
                events.log(&line);
            }
        };
        let mut failure = None;
        for (index, step) in plan.steps.iter().enumerate() {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Outcome::Interrupted(Interruption::Deadline);
            }
            let text = display(step);
            self.set_step(host, index + 1, total);
            events.step(index + 1, total, &text);
            let header = locked(ring).note(&format!("$ {text}"));
            events.log(&header);
            let called = tokio::time::timeout_at(
                deadline,
                lease
                    .exec
                    .run_streaming(host, request(step, remaining), &sink),
            )
            .await;
            if let Some(line) = locked(ring).finish() {
                events.log(&line);
            }
            match called {
                Err(_) | Ok(Err(ExecError::TimedOut)) => {
                    return Outcome::Interrupted(Interruption::Deadline);
                }
                Ok(Err(ExecError::Unreachable(_))) => {
                    return Outcome::Interrupted(Interruption::LinkLost);
                }
                Ok(Err(ExecError::Spawn(_))) => {
                    failure = Some((FailCause::CommandFailed, None));
                    break;
                }
                Ok(Ok(output)) if output.code == Some(0) => {}
                Ok(Ok(output)) => {
                    let cause = if step.role == StepRole::SudoCheck {
                        FailCause::NeedsRoot
                    } else {
                        FailCause::CommandFailed
                    };
                    failure = Some((cause, output.code));
                    break;
                }
            }
        }
        self.conclude(host, plan, &lease, failure).await
    }

    fn set_step(&self, host: &HostRef, index: usize, total: usize) {
        if let Some(slot) = locked(&self.slots).get_mut(host) {
            slot.step = Some((index, total));
        }
    }

    /// The fresh check, and the outcome it decides. The check writes the inventory through
    /// the same path as a preflight; a failure of the install is still checked, so the
    /// inventory shows what the host has.
    async fn conclude(
        &self,
        host: &HostRef,
        plan: &InstallPlan,
        lease: &InstallLease,
        failure: Option<(FailCause, Option<i32>)>,
    ) -> Outcome {
        let checked = self
            .preflight
            .run_with(
                host,
                lease.family,
                i64::try_from(self.clock.unix_ms()).unwrap_or(i64::MAX),
                plan.binding.clone(),
                &*lease.exec,
            )
            .await;
        let inventory = match checked {
            Ok(inventory) => inventory,
            Err(_)
                if !self
                    .preflight
                    .binding_is_current(host, plan.binding.as_deref())
                    .await =>
            {
                return Outcome::Interrupted(Interruption::HostChanged);
            }
            Err(_) => {
                return failure.map_or(Outcome::CheckFailed, |(cause, exit)| Outcome::Failed {
                    cause,
                    exit,
                });
            }
        };
        if let Some((cause, exit)) = failure {
            return Outcome::Failed { cause, exit };
        }
        match verdict(&inventory) {
            Verified::Current(version) => Outcome::Succeeded { version },
            Verified::TooOld(version) => Outcome::TooOld { version },
            Verified::Missing => Outcome::Failed {
                cause: FailCause::NotFoundAfter,
                exit: Some(0),
            },
            Verified::Unknown => Outcome::CheckFailed,
        }
    }
}

/// The requests a plan for `manager` sends to a host, with the text the dialog shows for each,
/// for the tests of the layers between this module and the wire.
#[cfg(test)]
pub(crate) fn sample_requests(
    manager: PackageManager,
    program: &str,
    sudo: bool,
) -> Vec<(String, crate::ports::ExecRequest)> {
    tmux_steps(manager, program, sudo)
        .iter()
        .map(|step| (display(step), request(step, RUN_DEADLINE)))
        .collect()
}

/// The request of the read-only probe of the host.
#[cfg(test)]
pub(crate) fn facts_request() -> crate::ports::ExecRequest {
    crate::ports::ExecRequest::new(vec!["sh".to_owned(), "-c".to_owned(), facts::script()])
}

struct Claimed {
    plan: Arc<InstallPlan>,
    cancelled: watch::Receiver<bool>,
    log: Arc<Mutex<log::LogRing>>,
}

/// The first thing that differs between the approved plan and what the host is now.
fn differs(plan: &InstallPlan, now: &Assessment) -> Option<Difference> {
    if plan.uid != now.uid || plan.user != now.user || plan.privilege != now.privilege {
        Some(Difference::Account)
    } else if plan.guard != now.guard {
        Some(Difference::GuardPolicy)
    } else if plan.inventory_rev != now.inventory_rev {
        Some(Difference::Inventory)
    } else if plan.manager != now.manager {
        Some(Difference::Manager)
    } else if plan.digest != now.digest || plan.steps != now.steps {
        Some(Difference::Commands)
    } else {
        None
    }
}

fn plan_view(plan: &InstallPlan) -> PlanView {
    let (account, permission) = match plan.privilege {
        Privilege::Root => (
            format!("{} (uid {})", plan.user, plan.uid),
            "Runs as root, the account the host logged in as.".to_owned(),
        ),
        Privilege::Sudo => (
            format!("{} (uid {})", plan.user, plan.uid),
            "Runs through sudo -n, which needs no password for this account.".to_owned(),
        ),
    };
    PlanView {
        id: plan.id.to_string(),
        host_label: plan.label.clone(),
        runtime: plan.runtime,
        account,
        permission,
        changes: plan.manager.changes().to_owned(),
        commands: plan.steps.iter().map(display).collect(),
        confirm_name: plan.guard.confirm_name.clone(),
        expires_ms: plan.built_ms + PLAN_TTL_MS,
    }
}
