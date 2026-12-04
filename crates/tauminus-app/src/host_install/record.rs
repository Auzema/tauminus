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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunPhase {
    Running,
    /// Interrupted, the installer not yet known to be gone.
    Held,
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
    pub ended_ms: Option<u64>,
}

/// Where runs are kept. A write that fails is an `Err`: a run whose first write fails never starts.
pub trait InstallRuns: Send + Sync + 'static {
    /// Adds or replaces a run by id.
    fn put(&self, run: StoredRun) -> BoxFuture<'_, Result<(), ()>>;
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
            root: plan.privilege != Privilege::Owner,
            started_ms: self.clock.unix_ms(),
        };
        let stored = StoredRun {
            record: record.clone(),
            phase: RunPhase::Running,
            outcome: None,
            ended_ms: None,
        };
        if self.runs.put(stored).await.is_err() {
            return false;
        }
        if let Some(slot) = locked(&self.slots).get_mut(host) {
            slot.record = Some(record);
        }
        true
    }

    /// Updates the run of a host: held, or ended with `outcome`. A failed write leaves the older
    /// row, which a restart reads as an interrupted run: the safer way to be wrong.
    pub(super) async fn record(
        &self,
        host: &HostRef,
        phase: RunPhase,
        outcome: Option<StoredOutcome>,
    ) {
        let Some(record) = locked(&self.slots)
            .get(host)
            .and_then(|slot| slot.record.clone())
        else {
            return;
        };
        let ended_ms = (phase == RunPhase::Ended).then(|| self.clock.unix_ms());
        let _ = self
            .runs
            .put(StoredRun {
                record,
                phase,
                outcome,
                ended_ms,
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
                slot.step = None;
                slot.stop = None;
                slot.committing = false;
            }
            if stored.phase == RunPhase::Running {
                self.record(&host, RunPhase::Held, None).await;
            }
            let installs = Arc::clone(self);
            tokio::spawn(async move { installs.watch_held(&host, &plan, held).await });
        }
    }
}
