// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The durable record of a run (ADR 0042 amendment, ADR 0043 "The app stops mid-install").
//!
//! A row is written before the first command: host, the plan's argv and digest, the binding the
//! run was claimed under, whether it ran as root, the start time and the phase. It is updated
//! when the run is held (a stop that is not yet known to be complete) and when it ends. The row
//! holds no log text and never syncs.
//!
//! At the next start [`HostInstalls::recover`] reads every row that is not ended. Each becomes an
//! interrupted run in the slot of its host, with its original start time, and keeps that host's
//! install locked until a fresh check reads idle on the recorded binding. Until then the host
//! shows the interrupted run, not the cached state from before it. A record that cannot be read
//! locks every install, because one of them may still be running.

use super::run::Held;
use super::*;
use crate::preflight::CheckObserver;
use std::sync::Weak;

/// The facts of a run that a restart needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRecord {
    pub id: String,
    pub host: HostRef,
    pub runtime: InstallRuntime,
    /// The effective user, as the dialog shows it.
    pub account: String,
    /// The ordered commands as the dialog shows them.
    pub argv: Vec<String>,
    pub digest: String,
    /// The endpoint identity the run was claimed under.
    pub binding: Binding,
    /// The installer ran as root or through `sudo`.
    pub root: bool,
    pub started_ms: u64,
    /// When the interruption this run inherited started: set when the run began while an earlier
    /// interrupted run still awaited a check of its host. The host is unknown since this time
    /// until a check that read the runtimes ends it, whichever row carries it.
    pub inherits_since_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPhase {
    Running,
    /// Interrupted, the installer not yet known to be gone.
    Held,
    /// Interrupted, the installer gone, and no successful check of the host since: what is
    /// installed there is unknown. The row stays open, so a restart still says so, until a check
    /// that reads the runtimes succeeds.
    AwaitingCheck,
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoredOutcome {
    Succeeded,
    Failed,
    Interrupted,
}

/// A run as the store keeps it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRun {
    pub record: RunRecord,
    pub phase: RunPhase,
    pub outcome: Option<StoredOutcome>,
    /// When the run ended, or, for a run awaiting a check, when its installer was gone.
    pub ended_ms: Option<u64>,
    /// Why a run awaiting a check was interrupted.
    pub why: Option<Interruption>,
}

/// Where runs are kept. A write that fails is an `Err`: a run whose first write fails never starts.
pub trait InstallRuns: Send + Sync + 'static {
    /// Adds or replaces a run by id.
    fn put(&self, run: StoredRun) -> BoxFuture<'_, Result<(), ()>>;
    /// Adds or replaces several runs in one step: all of them or none. A new run's first write
    /// and the close of the interrupted run it supersedes go through here together.
    fn put_all(&self, runs: Vec<StoredRun>) -> BoxFuture<'_, Result<(), ()>>;
    /// Every run that is not ended, oldest first. `Err` when the store cannot say.
    fn open(&self) -> BoxFuture<'_, Result<Vec<StoredRun>, ()>>;
}

/// What the store keeps of an outcome.
pub(super) fn stored_outcome(outcome: &Outcome) -> StoredOutcome {
    match outcome {
        Outcome::Succeeded { .. } | Outcome::TooOld { .. } => StoredOutcome::Succeeded,
        Outcome::Interrupted(_) => StoredOutcome::Interrupted,
        Outcome::CheckFailed | Outcome::Failed { .. } | Outcome::Rejected(_) => {
            StoredOutcome::Failed
        }
    }
}

impl HostInstalls {
    /// Writes the run before its first command. `false` when the store would not take it: the
    /// run then does not start.
    pub(super) async fn begin_record(&self, host: &HostRef, plan: &InstallPlan) -> bool {
        let record = RunRecord {
            id: plan.id.as_str().to_owned(),
            host: host.clone(),
            runtime: plan.runtime,
            account: format!("{} (uid {})", plan.user, plan.uid),
            argv: plan.steps.iter().map(display).collect(),
            digest: plan.digest.clone(),
            binding: plan.binding.clone(),
            // Every install runs as root or through `sudo`: the stop check must see root.
            root: true,
            started_ms: self.clock.unix_ms(),
            inherits_since_ms: None,
        };
        // A run that begins while its host awaits a check inherits that interruption: the new row
        // carries the original time, so whatever this run does next, the host stays unknown since
        // then until a check that read the runtimes ends it.
        let pending = {
            let slots = locked(&self.slots);
            slots.get(host).and_then(|slot| {
                slot.awaiting
                    .and(slot.record.as_ref())
                    .map(|old| old.inherits_since_ms.unwrap_or(old.started_ms))
            })
        };
        let record = RunRecord {
            inherits_since_ms: pending,
            ..record
        };
        let mut rows = vec![StoredRun {
            record: record.clone(),
            phase: RunPhase::Running,
            outcome: None,
            ended_ms: None,
            why: None,
        }];
        // The run that awaits a check, if any, is superseded by this one: its row is closed in
        // the same write that opens this run's, so a stop between the two cannot lose the older
        // interruption (this run's row is open) or bring back one that was closed (the older row
        // is closed only together with the new one). A write that fails leaves both as they were.
        let superseded = {
            let slots = locked(&self.slots);
            slots
                .get(host)
                .and_then(|slot| slot.awaiting.and(slot.record.clone()))
        };
        if let Some(old) = &superseded {
            rows.push(StoredRun {
                record: old.clone(),
                phase: RunPhase::Ended,
                outcome: Some(StoredOutcome::Interrupted),
                ended_ms: Some(self.clock.unix_ms()),
                why: None,
            });
        }
        if self.runs.put_all(rows).await.is_err() {
            return false;
        }
        if let Some(slot) = locked(&self.slots).get_mut(host) {
            // The pending state stays with the slot, now carried by this run's row; so does the
            // confirmation sequence, because the installer of the earlier run is still gone.
            slot.record = Some(record);
            slot.sent = false;
        }
        true
    }

    /// Updates the row of the run `run` to `phase`. `outcome` and `why` go with the phases that
    /// carry them. A failed write leaves the older row, which a restart reads as an interrupted
    /// run: the safer way to be wrong.
    ///
    /// Only the run's own row is written. The record a slot keeps may be an earlier run's, held
    /// for a pending check while a later plan never wrote one (it expired, was rejected or was
    /// cancelled before its first write): such a plan finishes without touching any row.
    pub(super) async fn record(
        &self,
        host: &HostRef,
        run: &PlanId,
        phase: RunPhase,
        outcome: Option<StoredOutcome>,
        why: Option<Interruption>,
    ) {
        let Some(record) = self.own_record(host, run) else {
            return;
        };
        let ended_ms = matches!(phase, RunPhase::Ended | RunPhase::AwaitingCheck)
            .then(|| self.clock.unix_ms());
        let _ = self
            .runs
            .put(StoredRun {
                record,
                phase,
                outcome,
                ended_ms,
                why,
            })
            .await;
    }

    /// The record the slot keeps, when it is the one of the run `run`.
    fn own_record(&self, host: &HostRef, run: &PlanId) -> Option<RunRecord> {
        locked(&self.slots)
            .get(host)
            .and_then(|slot| slot.record.clone())
            .filter(|record| record.id == run.as_str())
    }

    /// The run `run` was interrupted and its installer is gone, but the host has not been checked:
    /// the row stays open and the slot remembers why, so the view says the host is unknown until a
    /// check. A run that wrote no record leaves the pending state of the run before it alone.
    pub(super) async fn record_awaiting(&self, host: &HostRef, run: &PlanId, why: Interruption) {
        // The installer is confirmed gone now: a check that began sampling before this number may
        // have read tmux while it still ran, so only a later one ends the unknown state. A run
        // that dispatched nothing changed nothing: the earlier confirmation stands.
        let confirmed_at = self.preflight.sampled();
        {
            let mut slots = locked(&self.slots);
            let Some(slot) = slots.get_mut(host) else {
                return;
            };
            if slot.record.as_ref().is_none_or(|r| r.id != run.as_str()) {
                return;
            }
            let inherited = slot.awaiting.is_some() && !slot.sent;
            slot.awaiting = Some(why);
            if !inherited {
                slot.confirmed_at = confirmed_at;
            }
        }
        self.record(
            host,
            run,
            RunPhase::AwaitingCheck,
            Some(StoredOutcome::Interrupted),
            Some(why),
        )
        .await;
    }

    /// Ends the unknown state, once. The row that carries it is the slot's record: an interrupted
    /// run that awaits (it closes), or a retry that inherited it and is still running or held (it
    /// stays open without the inheritance).
    async fn close_awaiting(&self, host: &HostRef) {
        let closing = {
            let mut slots = locked(&self.slots);
            let Some(slot) = slots.get_mut(host) else {
                return;
            };
            if slot.awaiting.take().is_none() {
                return;
            }
            let phase = match slot.phase {
                Phase::Running { .. } => RunPhase::Running,
                Phase::Stopping { .. } | Phase::Unconfirmed { .. } => RunPhase::Held,
                _ => RunPhase::Ended,
            };
            slot.record.as_mut().map(|record| {
                record.inherits_since_ms = None;
                (record.clone(), phase)
            })
        };
        let Some((record, phase)) = closing else {
            return;
        };
        let ended = phase == RunPhase::Ended;
        let _ = self
            .runs
            .put(StoredRun {
                record,
                phase,
                outcome: ended.then_some(StoredOutcome::Interrupted),
                ended_ms: ended.then(|| self.clock.unix_ms()),
                why: None,
            })
            .await;
    }

    /// Reads the runs a stop left open and holds each host's slot for them. Call it once at
    /// start, before any plan. A run found `running` is written back as `held`.
    ///
    /// An unreadable record locks every install ([`Refusal::RecordUnavailable`]): a run may still
    /// be going and Tauminus cannot say where. O(open runs) reads and writes.
    pub async fn recover(self: &Arc<Self>) {
        let Ok(open) = self.runs.open().await else {
            self.recovery_failed
                .store(true, std::sync::atomic::Ordering::SeqCst);
            return;
        };
        for stored in open {
            let record = stored.record;
            let host = record.host.clone();
            let plan = PlanId::new(record.id.clone());
            if stored.phase == RunPhase::AwaitingCheck {
                // The installer was gone before the last stop and no check has read the host
                // since: the slot is free, and the host still shows the interrupted run with its
                // original time until a check succeeds.
                let why = stored.why.unwrap_or(Interruption::AppClosed);
                let mut slots = locked(&self.slots);
                let slot = slots.entry(host).or_insert_with(Slot::new);
                slot.phase = Phase::Ended {
                    plan,
                    outcome: Outcome::Interrupted(why),
                };
                slot.plan = None;
                slot.record = Some(record);
                slot.awaiting = Some(why);
                slot.step = None;
                slot.stop = None;
                slot.committing = false;
                continue;
            }
            let held = Held {
                binding: record.binding.clone(),
                root: record.root,
            };
            {
                let mut slots = locked(&self.slots);
                let slot = slots.entry(host.clone()).or_insert_with(Slot::new);
                // One run per host: a later one replaces an earlier one's slot.
                slot.phase = Phase::Unconfirmed {
                    plan: plan.clone(),
                    binding: record.binding.clone(),
                    why: Interruption::AppClosed,
                };
                slot.plan = None;
                slot.record = Some(record.clone());
                slot.awaiting = None;
                slot.step = None;
                slot.stop = None;
                slot.committing = false;
            }
            if stored.phase == RunPhase::Running {
                self.record(&host, &plan, RunPhase::Held, None, None).await;
            }
            let installs = Arc::clone(self);
            tokio::spawn(async move { installs.watch_held(&host, &plan, held).await });
        }
    }

    /// Makes this the observer of the checks of the host: a successful check of the runtimes
    /// closes the row of a run that awaited one.
    pub fn observe_checks(self: &Arc<Self>) {
        self.preflight
            .observe(Arc::downgrade(self) as Weak<dyn CheckObserver>);
    }
}

impl CheckObserver for HostInstalls {
    /// A check stored `inventory` for `host`. It ends the unknown state of an interrupted run
    /// when it read the runtimes on the endpoint the run was claimed under AND began sampling
    /// after the installer was confirmed gone. A failed or partial check, another endpoint, a
    /// check that began earlier and one that sampled while the installer still ran do not.
    fn checked<'a>(
        &'a self,
        host: &'a HostRef,
        inventory: &'a HostInventory,
        started: u64,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let read = inventory
                .probe("runtimes")
                .is_some_and(|p| matches!(p.status, CheckStatus::Found | CheckStatus::NotFound));
            let due = read
                && locked(&self.slots).get(host).is_some_and(|slot| {
                    slot.awaiting.is_some()
                        // Sampled after the installer was confirmed gone, not before.
                        && started > slot.confirmed_at
                        && slot.record.as_ref().map(|r| &r.binding) == Some(&inventory.host_binding)
                });
            if due {
                self.close_awaiting(host).await;
            }
        })
    }
}
