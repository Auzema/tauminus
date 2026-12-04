// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sequences of events against the slot and its rows, checked against a model that knows only
//! what the host does, never how the slot decides.
//!
//! Events: a claim (plan and start a run that waits on a gate), a retry (the same after
//! dismissing the old result), a cancel, a withdraw (a claim the host no longer allows), a finish
//! (the installer exits and the run checks the host), the start and the completion of a check
//! that is sampling the host, the installer confirmed gone, a tick of the watcher, a restart
//! (a new process over the same rows) and a host that is edited to point at another endpoint.
//!
//! Every sequence up to length 3 runs, and thousands of seeded random ones up to length 6. After
//! each event, with the store drained:
//!
//! - I1 a host whose installer may still run holds its slot, and one that does not, does not;
//! - I2 an interruption that a qualifying check resolved never comes back, in memory or in the
//!   rows, so a restart does not bring it back;
//! - I3 an interruption stays, in the status and in an open row on its own binding, until a
//!   check of that binding that began after its installer was gone resolves it;
//! - I4 at most one row is open per binding;
//! - I5 at the end every slot can settle: after the installers exit and the host points at the
//!   run's endpoint, nothing stays held;
//! - I6 the rows alone give back what memory holds: a process started over a copy of them shows
//!   the same held slot and the same interruptions.

use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ev {
    Claim,
    Retry,
    Cancel,
    Withdraw,
    Finish,
    CheckStart,
    CheckComplete,
    ConfirmStop,
    WatcherTick,
    Restart,
    Repoint,
    RepointChecked,
    /// The store refuses the next write.
    StoreFailsNext,
    /// The store refuses the write after the next one.
    StoreFailsSecond,
    /// The store refuses the next write that closes an interruption.
    CloseFailsOnce,
    /// The store refuses the next two writes that close an interruption.
    CloseFailsTwice,
    /// A plan with no run: an offer waits.
    OfferOnly,
    /// The result in the slot is closed.
    Dismiss,
    /// The installer's command exits with a failure.
    FailedFinish,
    /// The link drops while the installer's command runs.
    LostLink,
    /// A claim whose channel is still opening when the person cancels.
    CancelWhileOpening,
    /// A claim whose first write is slow: a check in flight completes while it is pending.
    ClaimSlow,
}

const EVENTS: [Ev; 22] = [
    Ev::Claim,
    Ev::Retry,
    Ev::Cancel,
    Ev::Withdraw,
    Ev::Finish,
    Ev::CheckStart,
    Ev::CheckComplete,
    Ev::ConfirmStop,
    Ev::WatcherTick,
    Ev::Restart,
    Ev::Repoint,
    Ev::RepointChecked,
    Ev::StoreFailsNext,
    Ev::StoreFailsSecond,
    Ev::ClaimSlow,
    Ev::OfferOnly,
    Ev::Dismiss,
    Ev::FailedFinish,
    Ev::LostLink,
    Ev::CancelWhileOpening,
    Ev::CloseFailsOnce,
    Ev::CloseFailsTwice,
];

async fn settle() {
    for _ in 0..64 {
        tokio::task::yield_now().await;
    }
}

const SUDO_ASKS: &str =
    "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nmanager\tapt-get\t/usr/bin/apt-get\nsudo\tno\t\n";
const ENDPOINTS: [&str; 2] = ["b1", "b2"];

/// An interruption whose installer is gone and that no check has resolved.
#[derive(Debug, Clone)]
struct Open {
    binding: &'static str,
    /// The event number at which the installer was confirmed gone; zero for one found at start.
    gone_at: usize,
    /// Carried by a run found at start whose installer may still go: no check resolves it yet.
    blocked: bool,
}

#[derive(Debug, Clone)]
struct Hold {
    binding: &'static str,
    /// A cancel was asked, or the process restarted: only a confirmation frees the slot.
    stopped: bool,
}

#[derive(Debug, Clone)]
struct Check {
    binding: &'static str,
    started_at: usize,
}

#[derive(Debug)]
struct Model {
    now: &'static str,
    /// The one inventory the store keeps for the host: its binding and whether it lists tmux.
    inventory: Option<(&'static str, bool)>,
    hold: Option<Hold>,
    open: Vec<Open>,
    check: Option<Check>,
    /// The installer of the last claimed run is still alive on the host.
    alive: bool,
    /// The endpoints the result in the slot may belong to: the last run claimed, or the runs
    /// found at start.
    results: Vec<&'static str>,
    /// An offer is on the slot: a plan was made and no run claimed it.
    offered: bool,
}

/// What the panel and the dialog derive from a status: whether they say the host is unknown, and
/// which buttons they offer.
struct View {
    /// The Unknown warning, from the pending-check state or from an interrupted result.
    unknown: bool,
    /// Retry, offered with a result that can be retried.
    retry: bool,
    /// Cancel, offered while an install runs or stops.
    cancel: bool,
}

fn view(status: &StatusView) -> View {
    let ended = status.phase == PhaseName::Ended;
    View {
        unknown: status.unknown_since_ms.is_some()
            || (ended
                && status
                    .outcome
                    .as_ref()
                    .is_some_and(|o| matches!(o.outcome, Outcome::Interrupted(_)))),
        retry: ended && status.outcome.as_ref().is_some_and(|o| o.retry),
        cancel: matches!(status.phase, PhaseName::Running | PhaseName::Stopping),
    }
}

struct Sim {
    r: Rig,
    installs: Arc<HostInstalls>,
    leases: Arc<Leases>,
    gate: Arc<Notify>,
    run: Option<tokio::task::JoinHandle<()>>,
    check: Option<(tokio::task::JoinHandle<()>, Arc<Notify>)>,
    model: Model,
    n: usize,
    log: Vec<Ev>,
    /// Bindings with a row that a refused write left behind the memory: their rows may lag.
    ghost: Vec<&'static str>,
    /// The interruptions the last event resolved: put back if the store refused the close.
    removed: Vec<Open>,
    /// The endpoints whose interruption the last event closed for good.
    closed: Vec<&'static str>,
    /// How many refused writes have been looked at.
    failures_seen: usize,
    /// A refused write left rows that a restart reads differently from the model: the sequence
    /// ends there.
    diverged: bool,
}

impl Sim {
    async fn new() -> Self {
        let r = rig(FACTS_APT_USER);
        r.rescan().await;
        r.host.answer_idle(&vec!["idle"; 20_000]);
        let installs = Arc::clone(&r.installs);
        let leases = Arc::clone(&r.leases);
        Self {
            installs,
            leases,
            gate: Arc::new(Notify::new()),
            run: None,
            check: None,
            model: Model {
                now: "b1",
                inventory: Some(("b1", false)),
                hold: None,
                open: Vec::new(),
                check: None,
                alive: false,
                results: Vec::new(),
                offered: false,
            },
            n: 0,
            log: Vec::new(),
            ghost: Vec::new(),
            removed: Vec::new(),
            closed: Vec::new(),
            failures_seen: 0,
            diverged: false,
            r,
        }
    }

    /// What the idle check of the confirmation reads from now on.
    fn answers(&self, word: &'static str) {
        self.r.host.answer_idle(&vec![word; 20_000]);
    }

    async fn drain(&self) {
        // Every queued write has landed once an empty write queued behind them is acknowledged.
        let ack = self.installs.queue(Vec::new());
        let _ = machine::written(ack).await;
        settle().await;
    }

    fn plannable(&self) -> bool {
        self.model.hold.is_none() && self.model.inventory == Some((self.model.now, false))
    }

    /// The idle check of the confirmation reads this host: confirm what the model says is
    /// confirmable.
    fn confirm(&mut self) {
        let Some(hold) = self.model.hold.clone() else {
            return;
        };
        if hold.stopped && !self.model.alive && self.model.now == hold.binding {
            self.model.hold = None;
            self.model.open.retain(|o| o.binding != hold.binding);
            self.model.open.push(Open {
                binding: hold.binding,
                gone_at: self.n,
                blocked: false,
            });
        }
    }

    async fn tick(&mut self) {
        tokio::time::advance(Duration::from_secs(11)).await;
        settle().await;
        self.confirm();
    }

    async fn step(&mut self, ev: Ev) {
        self.n += 1;
        self.log.push(ev);
        match ev {
            Ev::Claim | Ev::Retry => self.claim(ev, false).await,
            Ev::ClaimSlow => self.claim(ev, true).await,
            Ev::CancelWhileOpening => self.cancel_while_opening().await,
            Ev::OfferOnly => {
                let planned = self.installs.plan(&self.r.web, InstallRuntime::Tmux).await;
                assert_eq!(planned.is_ok(), self.plannable(), "{:?}", self.log);
                self.model.offered = planned.is_ok();
            }
            Ev::Dismiss => {
                let _ = self.installs.dismiss(&self.r.web);
            }
            Ev::FailedFinish | Ev::LostLink => self.end_running(ev).await,
            Ev::CloseFailsOnce => self.r.runs.fail_closes.store(1, Ordering::SeqCst),
            Ev::CloseFailsTwice => self.r.runs.fail_closes.store(2, Ordering::SeqCst),
            Ev::StoreFailsNext | Ev::StoreFailsSecond => {
                let ahead = if ev == Ev::StoreFailsNext { 1 } else { 2 };
                *locked(&self.r.runs.fail_at) =
                    Some(self.r.runs.calls.load(Ordering::SeqCst) + ahead);
            }
            Ev::Cancel => {
                let result = self.installs.cancel(&self.r.web);
                let running = self.model.hold.as_ref().is_some_and(|h| !h.stopped);
                // A cancel withdraws an offer or stops a run.
                let expected = running || self.model.offered;
                assert_eq!(result.is_ok(), expected, "{:?}: {result:?}", self.log);
                self.model.offered = false;
                if let Some(hold) = self.model.hold.as_mut() {
                    hold.stopped = true;
                }
                settle().await;
                // The confirmation reads the host at once, before any time passes.
                self.confirm();
            }
            Ev::Withdraw => {
                if self.plannable() {
                    self.model.offered = false;
                    self.model.results = vec![self.model.now];
                    let plan = self
                        .installs
                        .plan(&self.r.web, InstallRuntime::Tmux)
                        .await
                        .unwrap();
                    self.r.host.set_facts(SUDO_ASKS);
                    let refused = self
                        .installs
                        .run(&self.r.web, &plan.id, None, &*self.r.events)
                        .await;
                    self.r.host.set_facts(FACTS_APT_USER);
                    assert!(refused.is_err(), "{:?}", self.log);
                }
            }
            Ev::Finish => {
                let running = self.model.hold.as_ref().is_some_and(|h| !h.stopped);
                if running && self.model.check.is_none() {
                    self.finish().await;
                }
            }
            Ev::CheckStart => self.check_start().await,
            Ev::CheckComplete => {
                if let Some(check) = self.model.check.take() {
                    self.complete_check().await;
                    self.apply_check(&check);
                }
            }
            Ev::ConfirmStop => {
                // The installer of a stopped run exits. One whose run still waits for it does not
                // exit by itself: that is a finish.
                if self.model.hold.as_ref().is_none_or(|h| h.stopped) {
                    self.answers("idle");
                    self.model.alive = false;
                }
                self.tick().await;
            }
            Ev::WatcherTick => self.tick().await,
            Ev::Restart => self.restart().await,
            Ev::Repoint | Ev::RepointChecked => self.repoint(ev == Ev::RepointChecked).await,
        }
        self.drain().await;
        self.absorb_failures();
        self.closed = self.removed.iter().map(|o| o.binding).collect();
    }

    /// An interruption of the endpoint the host points at is still pending.
    fn pending_now(&self) -> bool {
        self.model.open.iter().any(|o| o.binding == self.model.now)
            || self
                .model
                .hold
                .as_ref()
                .is_some_and(|h| h.binding == self.model.now && h.stopped)
    }

    /// Looks at the writes the store refused since the last look. A refused first write of a run
    /// means the run never began, and leaves nothing behind. A refused later write leaves its row
    /// behind the memory. Returns whether a first write was refused.
    fn absorb_failures(&mut self) -> bool {
        let failed = locked(&self.r.runs.failed).clone();
        let mut created = false;
        for failure in &failed[self.failures_seen..] {
            let ids = &failure.ids;
            if failure.creates {
                created = true;
                continue;
            }
            if failure.closes {
                // A refused close leaves the interruption pending, in memory and in its row.
                self.model.open.append(&mut self.removed);
                continue;
            }
            let rows = self.r.runs.rows();
            for id in ids {
                let binding = rows
                    .iter()
                    .find(|row| row.record.id == *id)
                    .and_then(|row| row.record.binding.clone());
                if let Some(binding) = binding
                    && let Some(known) = ENDPOINTS.iter().find(|e| **e == binding)
                    && !self.ghost.contains(known)
                {
                    self.ghost.push(known);
                }
            }
        }
        self.failures_seen = failed.len();
        created
    }

    /// A plan and a run that waits on the gate, after dismissing the old result for a retry.
    async fn claim(&mut self, ev: Ev, slow: bool) {
        if ev == Ev::Retry {
            let _ = self.installs.dismiss(&self.r.web);
        }
        // The clock moves backward from one run to the next.
        self.r
            .clock
            .0
            .store(1_000_000 - 1_000 * self.n as u64, Ordering::SeqCst);
        let planned = self.installs.plan(&self.r.web, InstallRuntime::Tmux).await;
        assert_eq!(
            planned.is_ok(),
            self.plannable(),
            "{:?}: {planned:?}",
            self.log
        );
        if let Ok(plan) = planned {
            self.model.offered = false;
            self.model.results = vec![self.model.now];
            let gate = Arc::clone(&self.gate);
            self.r.host.on_step(move |_| Reply::Gate(Arc::clone(&gate)));
            self.answers("busy");
            if slow {
                self.r.runs.hold_batches.store(true, Ordering::SeqCst);
            }
            let installs = Arc::clone(&self.installs);
            let events = Arc::clone(&self.r.events);
            let web = self.r.web.clone();
            self.run = Some(tokio::spawn(async move {
                let _ = installs.run(&web, &plan.id, None, &*events).await;
            }));
            settle().await;
            if slow {
                self.release_first_write().await;
            }
            // A refused first write means the run never began: nothing was sent.
            if self.absorb_failures() {
                self.answers("idle");
            } else {
                self.model.hold = Some(Hold {
                    binding: self.model.now,
                    stopped: false,
                });
                self.model.alive = true;
            }
        }
    }

    /// The first write of the run is in flight. A check that is in the middle of sampling the host
    /// completes now, behind it in the queue, and then the write is judged.
    async fn release_first_write(&mut self) {
        let check = self.model.check.take();
        if check.is_some()
            && let Some((task, gate)) = self.check.take()
        {
            *locked(&self.r.host.probe_gate) = None;
            gate.notify_waiters();
            settle().await;
            self.r.runs.hold_batches.store(false, Ordering::SeqCst);
            self.r.runs.release_batch.notify_one();
            settle().await;
            task.await.unwrap();
        } else {
            self.r.runs.hold_batches.store(false, Ordering::SeqCst);
            self.r.runs.release_batch.notify_one();
            settle().await;
        }
        if let Some(check) = check {
            self.apply_check(&check);
        }
    }

    /// What a check that completed does to the model.
    fn apply_check(&mut self, check: &Check) {
        if self.model.now == check.binding {
            self.model.inventory = Some((check.binding, false));
            self.resolve_model(check.binding, check.started_at);
        }
    }

    /// A check of `binding` that began at event `started` resolves what it may.
    fn resolve_model(&mut self, binding: &'static str, started: usize) {
        let (due, kept): (Vec<_>, Vec<_>) = self
            .model
            .open
            .drain(..)
            .partition(|o| o.binding == binding && !o.blocked && o.gone_at < started);
        self.model.open = kept;
        self.removed.extend(due);
    }

    /// A claim whose channel is still opening when the person cancels: nothing is sent, so the
    /// run ends with nothing changed and the host is not unknown.
    async fn cancel_while_opening(&mut self) {
        if !self.plannable() {
            return;
        }
        let gate = Arc::new(Notify::new());
        *locked(&self.r.host.open_gate) = Some(Arc::clone(&gate));
        let planned = self.installs.plan(&self.r.web, InstallRuntime::Tmux).await;
        let plan = planned.expect("plannable");
        self.model.offered = false;
        self.model.results = vec![self.model.now];
        let running = Arc::clone(&self.gate);
        self.r
            .host
            .on_step(move |_| Reply::Gate(Arc::clone(&running)));
        let installs = Arc::clone(&self.installs);
        let events = Arc::clone(&self.r.events);
        let web = self.r.web.clone();
        self.run = Some(tokio::spawn(async move {
            let _ = installs.run(&web, &plan.id, None, &*events).await;
        }));
        settle().await;
        // The run is at the channel. If its first write was refused it never got there, and the
        // cancel finds nothing to cancel.
        let _ = self.installs.cancel(&self.r.web);
        *locked(&self.r.host.open_gate) = None;
        gate.notify_waiters();
        settle().await;
        self.absorb_failures();
        // Nothing was dispatched: the installer never existed.
        self.answers("idle");
    }

    /// The installer's command ends on its own, with a failure or a dropped link.
    async fn end_running(&mut self, ev: Ev) {
        let Some(hold) = self.model.hold.clone() else {
            return;
        };
        if hold.stopped || self.model.check.is_some() || self.model.now != hold.binding {
            return;
        }
        if ev == Ev::LostLink {
            self.r.host.gate_lost.store(true, Ordering::SeqCst);
        } else {
            self.r.host.gate_exit.store(1, Ordering::SeqCst);
        }
        for _ in 0..6 {
            self.gate.notify_waiters();
            settle().await;
            if self
                .run
                .as_ref()
                .is_none_or(tokio::task::JoinHandle::is_finished)
            {
                break;
            }
        }
        self.r.host.gate_lost.store(false, Ordering::SeqCst);
        self.r.host.gate_exit.store(0, Ordering::SeqCst);
        if ev == Ev::LostLink {
            // The link dropped: the installer may still run, and only a confirmation frees it.
            if let Some(held) = self.model.hold.as_mut() {
                held.stopped = true;
            }
            self.confirm();
        } else {
            // The command failed and ended: the installer is gone, nothing stored, and the
            // interruption an earlier run left on this endpoint is still there.
            self.model.hold = None;
            self.model.alive = false;
            self.answers("idle");
        }
    }

    /// A check that is in the middle of sampling the host, held on its gate.
    async fn check_start(&mut self) {
        if self.model.check.is_none() {
            let gate = Arc::new(Notify::new());
            *locked(&self.r.host.probe_gate) = Some(Arc::clone(&gate));
            let preflight = Arc::clone(&self.r.preflight);
            let host = Arc::clone(&self.r.host);
            let web = self.r.web.clone();
            let binding = self.model.now;
            let task = tokio::spawn(async move {
                let _ = preflight
                    .run_with(&web, OsFamily::Posix, 9, Some(binding.into()), &*host)
                    .await;
            });
            // The check is in the middle of sampling the host.
            let _ = tokio::time::timeout(Duration::from_millis(1), self.r.host.probing.notified())
                .await;
            self.check = Some((task, gate));
            self.model.check = Some(Check {
                binding,
                started_at: self.n,
            });
        }
    }

    /// The saved host is edited to point at the other endpoint, and optionally checked there.
    async fn repoint(&mut self, checked: bool) {
        let to = if self.model.now == "b1" { "b2" } else { "b1" };
        *locked(&self.leases.binding) = Some(to.into());
        *locked(&self.r.bind.0) = Some(to.into());
        self.model.now = to;
        // The person checks the host at its new endpoint (a check in flight would hold
        // this one on its gate, so then there is none).
        if checked && self.model.check.is_none() {
            self.r
                .preflight
                .run_with(
                    &self.r.web,
                    OsFamily::Posix,
                    9,
                    Some(to.into()),
                    &*self.r.host,
                )
                .await
                .unwrap();
            self.model.inventory = Some((to, false));
            self.resolve_model(to, self.n);
        }
    }

    /// The installer exits: the run checks the host and ends.
    async fn finish(&mut self) {
        let hold = self.model.hold.take().expect("a running hold");
        self.r.host.set_runtimes(Ok(TMUX_34));
        for _ in 0..6 {
            self.gate.notify_waiters();
            settle().await;
            if self
                .run
                .as_ref()
                .is_none_or(tokio::task::JoinHandle::is_finished)
            {
                break;
            }
        }
        self.r.host.set_runtimes(Ok(""));
        self.answers("idle");
        self.model.alive = false;
        if self.model.now == hold.binding {
            // The run's own check read the host after the installer was gone.
            self.model.inventory = Some((hold.binding, true));
            self.resolve_model(hold.binding, self.n);
        } else {
            // The host points elsewhere: the check cannot be stored and the run ends interrupted.
            self.model.open.retain(|o| o.binding != hold.binding);
            self.model.open.push(Open {
                binding: hold.binding,
                gone_at: self.n,
                blocked: false,
            });
        }
    }

    async fn complete_check(&mut self) {
        if let Some((task, gate)) = self.check.take() {
            *locked(&self.r.host.probe_gate) = None;
            gate.notify_waiters();
            settle().await;
            task.await.unwrap();
        }
    }

    async fn restart(&mut self) {
        if let Some(task) = self.run.take() {
            task.abort();
        }
        if let Some((task, _)) = self.check.take() {
            task.abort();
            *locked(&self.r.host.probe_gate) = None;
        }
        self.model.check = None;
        // The old process is gone: its watchers find no link.
        self.leases.live.store(false, Ordering::SeqCst);
        self.leases = Arc::new(Leases {
            host: Arc::clone(&self.r.host),
            binding: Mutex::new(Some(self.model.now.into())),
            live: AtomicBool::new(true),
            family: Mutex::new(OsFamily::Posix),
            taken: AtomicUsize::new(0),
        });
        self.installs = Arc::new(HostInstalls::new(
            Arc::clone(&self.leases) as Arc<dyn InstallLeases>,
            Arc::clone(&self.r.guard) as Arc<dyn InstallGuard>,
            Arc::clone(&self.r.preflight),
            Arc::clone(&self.r.clock) as Arc<dyn Clock>,
            Arc::clone(&self.r.runs) as Arc<dyn InstallRuns>,
        ));
        self.installs.observe_checks();
        // The rows come back in either order.
        self.r
            .runs
            .reverse_open
            .store(self.n % 2 == 1, Ordering::SeqCst);
        self.installs.recover().await;
        if !self.ghost.is_empty() {
            self.diverged = true;
        }
        for open in &mut self.model.open {
            open.gone_at = 0;
        }
        self.model.offered = false;
        self.model.results = match &self.model.hold {
            Some(hold) => vec![hold.binding],
            None => self.model.open.iter().map(|o| o.binding).collect(),
        };
        if let Some(hold) = self.model.hold.as_mut() {
            hold.stopped = true;
            for open in &mut self.model.open {
                open.blocked = open.binding == hold.binding;
            }
        }
    }

    /// The events that change something in the model now: most of a random walk is chosen from
    /// these, so that the walks reach deep states, and the rest from every event.
    fn enabled(&self) -> Vec<Ev> {
        let hold = self.model.hold.as_ref();
        let mut events = vec![
            Ev::Restart,
            Ev::Repoint,
            Ev::RepointChecked,
            Ev::StoreFailsNext,
            Ev::StoreFailsSecond,
            Ev::CloseFailsOnce,
            Ev::CloseFailsTwice,
            Ev::Dismiss,
        ];
        if self.plannable() {
            events.extend([
                Ev::Claim,
                Ev::Retry,
                Ev::Withdraw,
                Ev::ClaimSlow,
                Ev::OfferOnly,
                Ev::CancelWhileOpening,
            ]);
        }
        if self.model.offered {
            events.push(Ev::Cancel);
        }
        if hold.is_some_and(|h| !h.stopped) {
            events.extend([Ev::FailedFinish, Ev::LostLink]);
            events.push(Ev::Cancel);
            if self.model.check.is_none() {
                events.push(Ev::Finish);
            }
        }
        if hold.is_some_and(|h| h.stopped) {
            events.extend([Ev::ConfirmStop, Ev::WatcherTick]);
        }
        if self.model.check.is_some() {
            events.push(Ev::CheckComplete);
        } else {
            events.push(Ev::CheckStart);
        }
        events
    }

    /// What the panel and the dialog derive from the status the host's endpoint gets.
    fn check_view(&self, log: &str, status: &StatusView) {
        let seen = view(status);
        let pending = self.pending_now();
        // V1: the Unknown warning is shown if and only if an interruption for the current
        // endpoint is pending, never from a result that was kept.
        assert_eq!(seen.unknown, pending, "V1 {log}: {status:?}");
        // V2: Cancel is offered only while the slot runs or stops for the current endpoint, and
        // always while a run of it is going.
        let hold = self.model.hold.as_ref();
        let here = hold.filter(|h| h.binding == self.model.now);
        assert!(!seen.cancel || here.is_some(), "V2 {log}: {status:?}");
        assert!(
            here.is_none_or(|h| h.stopped) || seen.cancel,
            "V2 running {log}: {status:?}"
        );
        // V3: a Retry belongs to a result of the current endpoint.
        assert!(
            !seen.retry || self.model.results.contains(&self.model.now),
            "V3 {log}: {status:?}"
        );
        // V4: once a check closed the interruption of an endpoint, no view of it says unknown.
        if self.closed.contains(&self.model.now) && !pending {
            assert!(!seen.unknown, "V4 {log}: {status:?}");
        }
    }

    /// The invariants that hold after every event.
    async fn check_invariants(&self) {
        let log = format!("{:?}", self.log);
        let status = self.installs.status_now(&self.r.web).await;
        // The slot itself, whichever endpoint the host points at.
        let slot = self.installs.status(&self.r.web);
        let holds = matches!(
            slot.phase,
            PhaseName::Running | PhaseName::Stopping | PhaseName::Held
        );
        // I1
        assert_eq!(
            holds,
            self.model.hold.is_some(),
            "I1 {log}: {:?}",
            slot.phase
        );
        // I7: a result is shown only for the endpoint it happened on.
        assert!(
            status.phase != PhaseName::Ended || self.model.results.contains(&self.model.now),
            "I7 {log}: {status:?} {:?}",
            self.model.results
        );
        self.check_view(&log, &status);
        let rows = self.r.runs.rows();
        let open_rows = |binding: &str| {
            rows.iter()
                .filter(|row| {
                    row.phase != RunPhase::Ended && row.record.binding.as_deref() == Some(binding)
                })
                .count()
        };
        let listed = |binding: &str| {
            status
                .interrupted
                .iter()
                .filter(|i| i.endpoint == format!("ops@{binding}.example:22"))
                .count()
        };
        for binding in ENDPOINTS {
            // A refused write left this binding's rows behind the memory: only its status counts.
            let lagging = self.ghost.contains(&binding);
            // I4
            assert!(
                lagging || open_rows(binding) <= 1,
                "I4 {log}: {binding} {rows:?}"
            );
            let interrupted = self.model.open.iter().any(|o| o.binding == binding)
                || self
                    .model
                    .hold
                    .as_ref()
                    .is_some_and(|h| h.binding == binding);
            // I2 and I3
            assert!(
                lagging || (open_rows(binding) == 1) == interrupted,
                "I2/I3 rows {log}: {binding} {rows:?}"
            );
            // A run that is merely running is not an interruption yet.
            let shown = self.model.open.iter().any(|o| o.binding == binding)
                || self
                    .model
                    .hold
                    .as_ref()
                    .is_some_and(|h| h.binding == binding && h.stopped);
            assert_eq!(
                listed(binding) >= 1,
                shown,
                "I2/I3 status {log}: {binding} {status:?}"
            );
        }
        self.replay_matches(&log, rows).await;
    }

    /// I6: a process over a copy of the rows, with no link, shows the same thing.
    async fn replay_matches(&self, log: &str, rows: Vec<StoredRun>) {
        let copy = Arc::new(Runs::default());
        *locked(&copy.rows) = rows;
        let dead = Arc::new(Leases {
            host: Arc::clone(&self.r.host),
            binding: Mutex::new(Some(self.model.now.into())),
            live: AtomicBool::new(false),
            family: Mutex::new(OsFamily::Posix),
            taken: AtomicUsize::new(0),
        });
        let replay = Arc::new(HostInstalls::new(
            dead as Arc<dyn InstallLeases>,
            Arc::clone(&self.r.guard) as Arc<dyn InstallGuard>,
            Arc::clone(&self.r.preflight),
            Arc::clone(&self.r.clock) as Arc<dyn Clock>,
            Arc::clone(&copy) as Arc<dyn InstallRuns>,
        ));
        copy.reverse_open
            .store(self.n.is_multiple_of(2), Ordering::SeqCst);
        replay.recover().await;
        if self.ghost.is_empty() {
            // V4 after a restart: the rows alone say the host is unknown exactly when an
            // interruption of this endpoint is pending, or a run on it was cut off.
            let seen = view(&replay.status_now(&self.r.web).await);
            let cut_off = self
                .model
                .hold
                .as_ref()
                .is_some_and(|h| h.binding == self.model.now);
            assert_eq!(
                seen.unknown,
                self.pending_now() || cut_off,
                "V4 replay {log}"
            );
        }
        let again = replay.status(&self.r.web);
        let mine = self.installs.status(&self.r.web);
        let held = |s: &StatusView| {
            matches!(
                s.phase,
                PhaseName::Running | PhaseName::Stopping | PhaseName::Held
            )
        };
        let bindings = |s: &StatusView| -> Vec<&'static str> {
            ENDPOINTS
                .iter()
                .copied()
                .filter(|b| {
                    s.interrupted
                        .iter()
                        .any(|i| i.endpoint == format!("ops@{b}.example:22"))
                })
                .collect()
        };
        let (mem, rep) = (bindings(&mine), bindings(&again));
        let running = (mine.phase == PhaseName::Running)
            .then(|| self.model.hold.as_ref().map(|h| h.binding))
            .flatten();
        let replayed_hold = locked(&replay.slots)
            .get(&self.r.web)
            .and_then(|slot| slot.record.as_ref().map(|r| r.binding.clone()))
            .filter(|_| held(&again));
        // An unresolved interruption never disappears, and nothing is invented: what the rows
        // show is what memory shows, but for a run still going (an interruption once its process
        // is gone) and for a binding whose row a refused write left behind.
        for binding in ENDPOINTS {
            let lagging = self.ghost.contains(&binding);
            assert!(
                !mem.contains(&binding) || rep.contains(&binding),
                "I3 replay {log}: {binding} {again:?}"
            );
            assert!(
                !rep.contains(&binding)
                    || mem.contains(&binding)
                    || running == Some(binding)
                    || lagging,
                "I2 replay {log}: {binding} {again:?}"
            );
        }
        // A host is held only for an installer that was dispatched and not known gone.
        assert!(
            !held(&mine) || held(&again),
            "I6 holds {log}: {mine:?} {again:?}"
        );
        if held(&again) && !held(&mine) {
            let ghost = replayed_hold
                .flatten()
                .is_some_and(|b| self.ghost.iter().any(|g| *g == b));
            assert!(
                ghost,
                "I1 replay holds a host nothing holds {log}: {again:?}"
            );
        }
        if self.ghost.is_empty() && mine.phase != PhaseName::Running {
            assert_eq!(again.interrupted, mine.interrupted, "I6 {log}");
        }
    }

    /// I5: with the installers gone and the host on the run's endpoint, nothing stays held.
    async fn settles(&mut self) {
        let log = format!("{:?}", self.log);
        if let Some((task, _)) = self.check.take() {
            *locked(&self.r.host.probe_gate) = None;
            task.abort();
        }
        if let Some(hold) = self.model.hold.clone() {
            self.answers("idle");
            *locked(&self.leases.binding) = Some(hold.binding.into());
            *locked(&self.r.bind.0) = Some(hold.binding.into());
            self.model.now = hold.binding;
            self.model.alive = false;
            if !hold.stopped {
                // A run still waiting for its installer: the installer exits.
                for _ in 0..6 {
                    self.gate.notify_waiters();
                    settle().await;
                }
            }
            for _ in 0..8 {
                tokio::time::advance(Duration::from_secs(70)).await;
                settle().await;
            }
        }
        let status = self.installs.status(&self.r.web);
        assert!(
            !matches!(
                status.phase,
                PhaseName::Running | PhaseName::Stopping | PhaseName::Held
            ),
            "I5 {log}: {:?}",
            status.phase
        );
    }
}

async fn sequence(events: &[Ev]) {
    let mut sim = Sim::new().await;
    for &ev in events {
        sim.step(ev).await;
        if sim.diverged {
            return;
        }
        sim.check_invariants().await;
    }
    sim.settles().await;
}

fn run_all(sequences: Vec<Vec<Ev>>) {
    for events in sequences {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        runtime.block_on(sequence(&events));
    }
}

#[test]
fn every_sequence_of_up_to_three_events_keeps_the_invariants() {
    let mut all: Vec<Vec<Ev>> = vec![Vec::new()];
    let mut layer: Vec<Vec<Ev>> = vec![Vec::new()];
    for _ in 0..3 {
        let mut next = Vec::new();
        for prefix in &layer {
            for ev in EVENTS {
                let mut extended = prefix.clone();
                extended.push(ev);
                next.push(extended);
            }
        }
        all.extend(next.iter().cloned());
        layer = next;
    }
    run_all(all);
}

#[test]
fn seeded_random_sequences_of_up_to_six_events_keep_the_invariants() {
    // xorshift64*: the same sequences on every run and every machine.
    let mut state: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next = move || {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        state.wrapping_mul(0x2545_F491_4F6C_DD1D)
    };
    for _ in 0..3000 {
        let length = 4 + usize::try_from(next() % 3).unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .start_paused(true)
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut sim = Sim::new().await;
            for _ in 0..length {
                let pool = if next() % 10 < 7 {
                    sim.enabled()
                } else {
                    EVENTS.to_vec()
                };
                let ev = pool[usize::try_from(next()).unwrap() % pool.len()];
                sim.step(ev).await;
                if sim.diverged {
                    return;
                }
                sim.check_invariants().await;
            }
            sim.settles().await;
        });
    }
}

/// Interruptions left on endpoint b1 by a cancelled run, then a retry whose first write is
/// refused while a check that began after the installer was gone completes. And the refused
/// write at each other place a write happens: the confirmation of a stop, the end of a run, a
/// run on another endpoint after a repoint, a withdrawn claim.
#[test]
fn a_refused_write_at_each_step_of_the_named_sequences_keeps_the_invariants() {
    use Ev::{
        Cancel, CheckComplete, CheckStart, Claim, ClaimSlow, ConfirmStop, Finish, Repoint,
        RepointChecked, Restart, Retry, StoreFailsNext, StoreFailsSecond, WatcherTick, Withdraw,
    };
    let named: Vec<Vec<Ev>> = vec![
        // The handoff refused while a check resolves the interruption, then a restart.
        vec![
            Claim,
            Cancel,
            ConfirmStop,
            CheckStart,
            StoreFailsNext,
            ClaimSlow,
            Restart,
        ],
        vec![
            Claim,
            Cancel,
            ConfirmStop,
            CheckStart,
            StoreFailsNext,
            ClaimSlow,
            CheckComplete,
        ],
        // The same without the check.
        vec![Claim, Cancel, ConfirmStop, StoreFailsNext, Retry, Restart],
        vec![
            Claim,
            Cancel,
            ConfirmStop,
            StoreFailsNext,
            ClaimSlow,
            Restart,
            Retry,
        ],
        // The second write refused instead of the first.
        vec![
            Claim,
            Cancel,
            ConfirmStop,
            CheckStart,
            StoreFailsSecond,
            ClaimSlow,
            Restart,
        ],
        // Cancel, withdraw, finish and repoint with a refused write before them.
        vec![Claim, StoreFailsNext, Cancel, ConfirmStop, Restart],
        vec![StoreFailsNext, Withdraw, Claim, Cancel, ConfirmStop],
        vec![Claim, StoreFailsNext, Finish, Claim, Restart],
        vec![
            Claim,
            Cancel,
            ConfirmStop,
            StoreFailsNext,
            RepointChecked,
            Claim,
            Restart,
        ],
        vec![
            Claim,
            Cancel,
            StoreFailsNext,
            Repoint,
            ConfirmStop,
            WatcherTick,
        ],
        vec![
            Claim,
            Cancel,
            ConfirmStop,
            StoreFailsNext,
            CheckStart,
            CheckComplete,
            Restart,
        ],
        // The result recovered for endpoint A is not B's after the host is pointed at B.
        vec![Claim, Cancel, ConfirmStop, Restart, RepointChecked],
        vec![Claim, Cancel, ConfirmStop, Restart, Repoint, Repoint],
        // A check that began while a retry's installer ran cannot end the interruption that the
        // retry's own stop renewed, when it completes after that stop was confirmed.
        vec![
            Claim,
            Cancel,
            ConfirmStop,
            Retry,
            CheckStart,
            Cancel,
            ConfirmStop,
            CheckComplete,
            Restart,
        ],
    ];
    run_all(named);
}

/// A close the store refused leaves the interruption pending, and the next qualifying check
/// closes it, with a restart between the refusals or not.
#[test]
fn a_refused_close_is_retried_by_the_next_qualifying_check_in_every_named_order() {
    use Ev::{
        Cancel, CheckComplete, CheckStart, Claim, CloseFailsOnce, CloseFailsTwice, ConfirmStop,
        Restart,
    };
    let named: Vec<Vec<Ev>> = vec![
        vec![
            Claim,
            Cancel,
            ConfirmStop,
            CloseFailsOnce,
            CheckStart,
            CheckComplete,
            CheckStart,
            CheckComplete,
            Restart,
        ],
        vec![
            Claim,
            Cancel,
            ConfirmStop,
            CloseFailsTwice,
            CheckStart,
            CheckComplete,
            Restart,
            CheckStart,
            CheckComplete,
            CheckStart,
            CheckComplete,
            Restart,
        ],
    ];
    run_all(named);
}

/// An interruption is waiting for a check and a check is sampling. The retry's first write (the
/// handoff), the close the check makes, the end of the retry and a restart, with a refusal at
/// each place the store can refuse, in every order up to four events: an unresolved interruption
/// is never lost through the restart, and a resolved one never returns.
#[test]
fn every_order_of_handoff_close_and_end_with_refusals_keeps_the_invariants() {
    use Ev::{
        CheckComplete, CheckStart, ClaimSlow, CloseFailsOnce, CloseFailsTwice, FailedFinish,
        Finish, Restart, StoreFailsNext, StoreFailsSecond,
    };
    let pool = [
        ClaimSlow,
        CheckComplete,
        FailedFinish,
        Finish,
        Restart,
        StoreFailsNext,
        StoreFailsSecond,
        CloseFailsOnce,
        CloseFailsTwice,
    ];
    let prefix = [Ev::Claim, Ev::Cancel, Ev::ConfirmStop, CheckStart];
    let mut all: Vec<Vec<Ev>> = Vec::new();
    let mut layer: Vec<Vec<Ev>> = vec![prefix.to_vec()];
    for _ in 0..4 {
        let mut next = Vec::new();
        for base in &layer {
            for ev in pool {
                let mut extended = base.clone();
                extended.push(ev);
                next.push(extended);
            }
        }
        all.extend(next.iter().cloned());
        layer = next;
    }
    run_all(all);
}

/// The handoff commits, the close the check makes is refused, and the retry then fails: the row
/// that carries the interruption is the retry's, and it must stay open through a restart.
#[test]
fn a_refused_close_after_the_handoff_keeps_the_interruption_on_the_retry_row() {
    use Ev::{
        Cancel, CheckStart, Claim, ClaimSlow, CloseFailsOnce, ConfirmStop, FailedFinish, Restart,
    };
    run_all(vec![vec![
        Claim,
        Cancel,
        ConfirmStop,
        CheckStart,
        CloseFailsOnce,
        ClaimSlow,
        FailedFinish,
        Restart,
    ]]);
}
