// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The transitions of an install slot and its rows.
//!
//! A slot holds the phase of the run, the run's row and the interruptions that no check has
//! resolved. Every change to any of them is one function here that takes the slot under its
//! lock, decides from what the slot holds then, changes it and queues the rows that follow, all
//! in that one critical section. The rows go to the store through one queue, in the order the
//! transitions ran, so a write that was decided earlier can never land after one decided later.
//! A caller waits for its rows only after the lock is released.
//!
//! Nothing in a transition awaits. What needs the host (confirming the installer is gone) is read
//! before or after, and the transition that follows decides again from the slot.

use super::run::Held;
use super::{
    Arc, Claimed, Difference, Event, HostInstalls, HostRef, InstallRuns, Interruption, Mutex,
    Outcome, Pending, Phase, PlanId, Recovery, RunPhase, RunRecord, Slot, StoredOutcome, StoredRun,
    locked, record,
};
use tokio::sync::{mpsc, oneshot};

/// What recording a step before it is sent came to.
pub(super) enum Prepared {
    /// The slot no longer runs this plan (a cancel came in): nothing is recorded or sent.
    NotRunning,
    /// The row is queued; the step may be sent only when it is acknowledged.
    Writing(Ack),
}

/// The result of one queued write.
pub(super) type Ack = oneshot::Receiver<Result<(), ()>>;

struct Job {
    rows: Vec<StoredRun>,
    /// Written with `put_all` even when it holds one row: the first write of a run.
    atomic: bool,
    /// This job's number, so a later one can wait on how it ended.
    seq: u64,
    /// Written instead of `rows` when the job `.0` was acknowledged: the same row, the other way.
    unless: Option<(u64, StoredRun)>,
    ack: oneshot::Sender<Result<(), ()>>,
}

/// The single queue to the store: one task takes the jobs in the order they were queued.
#[derive(Default)]
pub(super) struct Writer {
    queue: Mutex<Option<mpsc::UnboundedSender<Job>>>,
    next: std::sync::atomic::AtomicU64,
}

impl Writer {
    /// Queues `rows` as one atomic write behind everything queued before. The task starts with
    /// the first write, which always comes from inside a runtime.
    pub(super) fn push(
        &self,
        runs: &Arc<dyn InstallRuns>,
        rows: Vec<StoredRun>,
        atomic: bool,
        unless: Option<(u64, StoredRun)>,
    ) -> (u64, Ack) {
        let seq = self.next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (ack, done) = oneshot::channel();
        let mut queue = locked(&self.queue);
        let sender = queue.get_or_insert_with(|| {
            let (sender, mut jobs) = mpsc::unbounded_channel::<Job>();
            let runs = Arc::clone(runs);
            tokio::spawn(async move {
                // The runs whose first write failed: no row of theirs exists, and none may be
                // created by a later write that was decided while the first was in flight.
                let mut never_written = std::collections::HashSet::<String>::new();
                // How the recent jobs ended, for a job that waits on one.
                let mut ended = std::collections::HashMap::<u64, bool>::new();
                while let Some(mut job) = jobs.recv().await {
                    // A barrier: everything queued before it has been written.
                    if job.rows.is_empty() {
                        let _ = job.ack.send(Ok(()));
                        continue;
                    }
                    // A row decided while a close was in flight is written as it must be once
                    // the close is known: the way for a close that landed, else as decided.
                    if let Some((on, closed)) = job.unless.take()
                        && ended.get(&on) == Some(&true)
                    {
                        job.rows = vec![closed];
                    }
                    let first = job
                        .atomic
                        .then(|| job.rows.first().map(|r| r.record.id.clone()));
                    if !job.atomic {
                        job.rows.retain(|r| !never_written.contains(&r.record.id));
                        if job.rows.is_empty() {
                            let _ = job.ack.send(Err(()));
                            continue;
                        }
                    }
                    let result = if job.rows.len() == 1 && !job.atomic {
                        match job.rows.into_iter().next() {
                            Some(row) => runs.put(row).await,
                            None => Ok(()),
                        }
                    } else {
                        runs.put_all(job.rows).await
                    };
                    if let (Err(()), Some(Some(id))) = (&result, first) {
                        never_written.insert(id);
                    }
                    ended.insert(job.seq, result.is_ok());
                    ended.retain(|seq, _| *seq + 256 > job.seq);
                    let _ = job.ack.send(result);
                }
            });
            sender
        });
        let _ = sender.send(Job {
            rows,
            atomic,
            seq,
            unless,
            ack,
        });
        (seq, done)
    }
}

/// Waits for a queued write. A queue that went away answers like a refused write.
pub(super) async fn written(ack: Ack) -> Result<(), ()> {
    ack.await.unwrap_or(Err(()))
}

#[cfg(test)]
thread_local! {
    /// Called where a caller has decided to withdraw and has not yet entered the transition: the
    /// place a cancel from another thread can land.
    pub(super) static BEFORE_WITHDRAW: std::cell::RefCell<Option<Box<dyn Fn()>>> =
        std::cell::RefCell::new(None);
}

/// A row for `record` in `phase`.
pub(super) fn row(
    record: RunRecord,
    phase: RunPhase,
    outcome: Option<StoredOutcome>,
    ended_ms: Option<u64>,
    why: Option<Interruption>,
) -> StoredRun {
    StoredRun {
        record,
        phase,
        outcome,
        ended_ms,
        why,
    }
}

/// The row that closes an interruption: the installer is gone and a check read the host.
pub(super) fn ended_row(record: RunRecord, now_ms: u64) -> StoredRun {
    row(
        record,
        RunPhase::Ended,
        Some(StoredOutcome::Interrupted),
        Some(now_ms),
        None,
    )
}

impl HostInstalls {
    /// Queues `rows` behind every write queued before.
    pub(super) fn queue(&self, rows: Vec<StoredRun>) -> Ack {
        self.writer.push(&self.runs, rows, false, None).1
    }

    /// The same, with the number of the job.
    pub(super) fn queue_numbered(&self, rows: Vec<StoredRun>) -> (u64, Ack) {
        self.writer.push(&self.runs, rows, false, None)
    }

    /// Queues the first write of a run, always as one atomic write.
    pub(super) fn queue_atomic(&self, rows: Vec<StoredRun>) -> Ack {
        self.writer.push(&self.runs, rows, true, None).1
    }

    /// Queues what a transition decided, while the slot lock is still held, and returns the
    /// receipt to wait on after it is released.
    fn queued(&self, rows: Vec<StoredRun>) -> Option<Ack> {
        let alternative = locked(&self.alternative).take();
        (!rows.is_empty()).then(|| self.writer.push(&self.runs, rows, false, alternative).1)
    }

    /// The row of the run `run` in `phase`, when the slot keeps that run's record.
    pub(super) fn own_row(
        &self,
        slot: &Slot,
        run: &PlanId,
        phase: RunPhase,
        outcome: Option<StoredOutcome>,
        why: Option<Interruption>,
    ) -> Option<StoredRun> {
        let record = slot.record.clone().filter(|r| r.id == run.as_str())?;
        let ended_ms = matches!(phase, RunPhase::Ended | RunPhase::AwaitingCheck)
            .then(|| self.clock.unix_ms());
        Some(row(record, phase, outcome, ended_ms, why))
    }

    /// The installer of `run` is confirmed gone but the host is not checked: the slot keeps the
    /// interruption as pending on the run's binding, and the row stays open. `None` for a run
    /// that wrote no record.
    pub(super) fn awaiting(
        &self,
        slot: &mut Slot,
        run: &PlanId,
        why: Interruption,
    ) -> Option<StoredRun> {
        // A check that began sampling before this number may have read tmux while the installer
        // still ran, so only a later one ends the unknown state. A run that dispatched nothing
        // changed nothing: the earlier confirmation stands.
        let confirmed_at = self.preflight.sampled();
        let own = slot.record.clone().filter(|r| r.id == run.as_str())?;
        // A run that sent nothing changed nothing: with no interruption of its own endpoint to
        // carry, it leaves nothing pending and its row ends. It does not make the host unknown.
        // The row that carries an interruption is the only one that may stay open for it, and the
        // entry says which that is. A run whose row is, or is about to be, that carrier while the
        // close of the interruption is in flight is written as carrying it, and as ended only if
        // that close lands: the writer decides when it knows how the close ended.
        // That holds only for a run that sent nothing. One that dispatched a command changed the
        // host, and its stop starts a NEW interruption, with its own confirmation, that the close
        // of the earlier one cannot end: it falls through to the unconditional path below.
        if !slot.sent
            && let Some(entry) = slot
                .pending
                .iter()
                .find(|p| p.carries(&own.id) && p.closing && p.closing_job.is_some())
        {
            let mut carrying = own.clone();
            carrying.inherits_since_ms = Some(entry.since_ms);
            let on = entry.closing_job.unwrap_or_default();
            *locked(&self.alternative) = Some((on, ended_row(own, self.clock.unix_ms())));
            return Some(row(
                carrying,
                RunPhase::AwaitingCheck,
                Some(StoredOutcome::Interrupted),
                Some(self.clock.unix_ms()),
                Some(why),
            ));
        }
        if !slot.sent
            && own.inherits_since_ms.is_none()
            && !slot.pending.iter().any(|p| p.carries(&own.id))
        {
            return Some(row(
                own,
                RunPhase::Ended,
                Some(StoredOutcome::Failed),
                Some(self.clock.unix_ms()),
                None,
            ));
        }
        // The new interruption shows the history of an earlier one whose close is in flight, and
        // is its own instance: the close of that one names that one.
        let mut own = own;
        let history = slot
            .pending
            .iter()
            .find(|p| p.carries(&own.id) && p.closing && p.run != own.id)
            .map(|p| p.since_ms);
        if let Some(since) = history {
            own.inherits_since_ms = Some(own.inherits_since_ms.map_or(since, |s| s.min(since)));
        }
        let kept = slot
            .pending
            .iter()
            .find(|p| p.run == own.id && !slot.sent)
            .map(|p| p.confirmed_at);
        slot.pending.retain(|p| p.run != own.id);
        slot.pending.push(Pending {
            run: own.id.clone(),
            binding: own.binding.clone(),
            since_ms: own.inherits_since_ms.unwrap_or(own.started_ms),
            why,
            confirmed_at: kept.unwrap_or(confirmed_at),
            record: own.clone(),
            handoff: None,
            closing: false,
            acked: None,
            closing_job: None,
        });
        Some(row(
            own,
            RunPhase::AwaitingCheck,
            Some(StoredOutcome::Interrupted),
            Some(self.clock.unix_ms()),
            Some(why),
        ))
    }

    /// Applies the confirmation of a stop to the slot and returns the row that follows: an
    /// installer gone leaves the interruption pending on its row, one not known gone holds it.
    fn settled_in(&self, slot: &mut Slot, plan: &PlanId, gone: bool) -> Option<StoredRun> {
        let _ = slot.phase.apply(Event::Settled {
            plan: plan.clone(),
            confirmed: gone,
        });
        if !slot.phase.holds_slot() {
            slot.stop = None;
            slot.committing = false;
        }
        if gone {
            // Nothing was sent and no earlier interruption rides on this run: the result says
            // so, and the host is not unknown.
            if !slot.sent
                && !slot.pending.iter().any(|p| p.run == plan.as_str())
                && matches!(
                    &slot.phase,
                    Phase::Ended { plan: ended, outcome: Outcome::Interrupted(_) } if ended == plan
                )
            {
                slot.phase = Phase::Ended {
                    plan: plan.clone(),
                    outcome: Outcome::Rejected(Difference::Stopped),
                };
            }
            let why = match &slot.phase {
                Phase::Ended {
                    plan: ended,
                    outcome: Outcome::Interrupted(why),
                } if ended == plan => *why,
                _ => Interruption::AppClosed,
            };
            self.awaiting(slot, plan, why)
        } else {
            self.own_row(slot, plan, RunPhase::Held, None, None)
        }
    }

    /// The stop of `plan` is confirmed (`gone`) or not, as read after the commands ended.
    pub(super) async fn settled(&self, host: &HostRef, plan: &PlanId, gone: bool) {
        let ack = {
            let mut slots = locked(&self.slots);
            let Some(slot) = slots.get_mut(host) else {
                return;
            };
            let rows = self.settled_in(slot, plan, gone);
            self.queued(rows.into_iter().collect())
        };
        if let Some(ack) = ack {
            let _ = written(ack).await;
        }
    }

    /// A watcher read the installer gone. Does nothing when the run no longer holds the slot as
    /// unconfirmed: whoever moved it on wrote its row.
    pub(super) async fn watched_gone(&self, host: &HostRef, plan: &PlanId) {
        let ack = {
            let mut slots = locked(&self.slots);
            let Some(slot) = slots.get_mut(host) else {
                return;
            };
            if !matches!(&slot.phase, Phase::Unconfirmed { plan: p, .. } if p == plan) {
                return;
            }
            let rows = self.settled_in(slot, plan, true);
            self.queued(rows.into_iter().collect())
        };
        if let Some(ack) = ack {
            let _ = written(ack).await;
        }
    }

    /// The step named by `token` was seen to start: its marker arrived, or the adapter took it. The
    /// row is rewritten with the time, behind everything queued, and nobody waits for it: the row
    /// already says the step may be running, and a restart looks for the token either way.
    pub(super) fn step_started(&self, host: &HostRef, token: &str) {
        let mut slots = locked(&self.slots);
        let Some(slot) = slots.get_mut(host) else {
            return;
        };
        let now = self.clock.unix_ms();
        let Some(record) = slot
            .record
            .as_mut()
            .filter(|r| r.step_token == token && r.dispatched_ms.is_none())
        else {
            return;
        };
        record.dispatched_ms = Some(now);
        if matches!(slot.phase, Phase::Running { .. }) {
            drop(self.queue_running(slot));
        }
    }

    /// Queues the running row of the slot's record. A row decided while the close of an
    /// interruption this run carries is in flight is written as still carrying it, and without it
    /// only if that close lands: the writer knows how the close ended when it gets to the row.
    fn queue_running(&self, slot: &Slot) -> Option<Ack> {
        let record = slot.record.clone()?;
        let closing = slot
            .pending
            .iter()
            .find(|p| p.carries(&record.id) && p.closing && p.closing_job.is_some());
        let plain = row(record.clone(), RunPhase::Running, None, None, None);
        Some(match closing {
            Some(entry) => {
                let mut carrying = record;
                carrying.inherits_since_ms = Some(entry.since_ms);
                let on = entry.closing_job.unwrap_or_default();
                let carried = row(carrying, RunPhase::Running, None, None, None);
                self.writer
                    .push(&self.runs, vec![carried], false, Some((on, plain)))
                    .1
            }
            None => self.queue(vec![plain]),
        })
    }

    /// Records the step that is about to be sent: its token, and that a command may be running
    /// from here. The caller waits for the acknowledgement of this very write before it sends.
    pub(super) fn prepare_step(&self, host: &HostRef, token: &str) -> Prepared {
        let mut slots = locked(&self.slots);
        let Some(slot) = slots.get_mut(host) else {
            return Prepared::NotRunning;
        };
        if !matches!(slot.phase, Phase::Running { .. }) {
            return Prepared::NotRunning;
        }
        let now = self.clock.unix_ms();
        let Some(record) = slot.record.as_mut() else {
            return Prepared::NotRunning;
        };
        token.clone_into(&mut record.step_token);
        record.step_sent_ms = Some(now);
        record.dispatched_ms = None;
        match self.queue_running(slot) {
            Some(ack) => Prepared::Writing(ack),
            None => Prepared::NotRunning,
        }
    }

    /// The installer of a run that lost the slot at start reads gone: the interruption it left
    /// is confirmed from now on, and its row awaits a check.
    pub(super) async fn displaced_gone(&self, host: &HostRef, run: &str) {
        let confirmed_at = self.preflight.sampled();
        let ack = {
            let mut slots = locked(&self.slots);
            let Some(slot) = slots.get_mut(host) else {
                return;
            };
            let Some(entry) = slot
                .pending
                .iter_mut()
                .find(|p| p.run == run && p.confirmed_at == u64::MAX && !p.closing)
            else {
                return;
            };
            entry.confirmed_at = confirmed_at;
            let row = row(
                entry.record.clone(),
                RunPhase::AwaitingCheck,
                Some(StoredOutcome::Interrupted),
                Some(self.clock.unix_ms()),
                Some(entry.why),
            );
            self.queue(vec![row])
        };
        let _ = written(ack).await;
    }

    /// A run whose commands ended asks the stop to hold: moves the phase and reads what the
    /// confirmation needs, in one step.
    pub(super) fn stopped(
        &self,
        host: &HostRef,
        plan: &PlanId,
        why: Option<Interruption>,
    ) -> Option<Held> {
        let mut slots = locked(&self.slots);
        let slot = slots.get_mut(host)?;
        if let Some(why) = why {
            let _ = slot.phase.apply(Event::Stop {
                plan: plan.clone(),
                why,
            });
        }
        let binding = match &slot.phase {
            Phase::Running { plan: p, binding }
            | Phase::Stopping {
                plan: p, binding, ..
            }
            | Phase::Unconfirmed {
                plan: p, binding, ..
            } if p == plan => binding.clone(),
            _ => return None,
        };
        // A run with no record is judged as root: the stricter view.
        let root = slot.record.as_ref().is_none_or(|r| r.root);
        Some(Held {
            binding,
            root,
            token: slot
                .record
                .as_ref()
                .map(|r| r.step_token.clone())
                .unwrap_or_default(),
            programs: slot
                .record
                .as_ref()
                .map(|r| r.programs.clone())
                .unwrap_or_default(),
            recovery: slot
                .record
                .as_ref()
                .and_then(|r| Recovery::decode(&r.recovery)),
        })
    }

    /// The commands of a claimed run all ended with `outcome` and nothing is alive. One step
    /// decides between the two things the slot can be in: running (the result is stored) or
    /// stopping because a cancel came in while the last check ran (nothing is alive, so the stop
    /// is settled as confirmed at once).
    pub(super) async fn finished(&self, host: &HostRef, claimed: &Claimed, outcome: Outcome) {
        let kind = record::stored_outcome(&outcome);
        let interrupted = match &outcome {
            Outcome::Interrupted(why) => Some(*why),
            _ => None,
        };
        let plan = &claimed.plan;
        let ack = {
            let mut slots = locked(&self.slots);
            let Some(slot) = slots.get_mut(host) else {
                return;
            };
            let stopping = matches!(&slot.phase, Phase::Stopping { plan: p, .. } if *p == plan.id);
            let rows = if stopping {
                self.settled_in(slot, &plan.id, true)
            } else {
                let result = slot.phase.apply(Event::Finish {
                    plan: plan.id.clone(),
                    binding: plan.binding.clone(),
                    outcome,
                });
                slot.stop = None;
                slot.committing = false;
                if result.is_ok() {
                    // A run that inherited an interruption and was not ended by a check that
                    // read the runtimes keeps the host unknown: its row awaits a check, with
                    // the original time. Only a qualifying check ends it, never this run's end.
                    let pending = slot
                        .pending
                        .iter()
                        .find(|p| p.carries(plan.id.as_str()))
                        .map(|p| p.why);
                    match interrupted.or(pending) {
                        Some(why) => self.awaiting(slot, &plan.id, why),
                        None => self.own_row(slot, &plan.id, RunPhase::Ended, Some(kind), None),
                    }
                } else {
                    None
                }
            };
            self.queued(rows.into_iter().collect())
        };
        if let Some(ack) = ack {
            let _ = written(ack).await;
        }
    }

    /// A claimed run that sent nothing is withdrawn: the slot is free for a new plan. One step
    /// decides from the phase it finds. A cancel that came in while the host was read again has
    /// moved the slot to stopping, where a run cannot finish: nothing was dispatched, so the
    /// stop is settled as confirmed and the slot ends cancelled. A slot still running is
    /// finished as rejected and its result dismissed.
    pub(super) async fn withdraw(&self, host: &HostRef, claimed: &Claimed) {
        #[cfg(test)]
        BEFORE_WITHDRAW.with(|hook| {
            if let Some(hook) = &*hook.borrow() {
                hook();
            }
        });
        let plan = &claimed.plan;
        let ack = {
            let mut slots = locked(&self.slots);
            let Some(slot) = slots.get_mut(host) else {
                return;
            };
            let rows = if matches!(&slot.phase, Phase::Stopping { plan: p, .. } if *p == plan.id) {
                self.settled_in(slot, &plan.id, true)
            } else {
                let _ = slot.phase.apply(Event::Finish {
                    plan: plan.id.clone(),
                    binding: plan.binding.clone(),
                    outcome: Outcome::Rejected(Difference::Host),
                });
                let _ = slot.phase.apply(Event::Dismiss);
                slot.plan = None;
                slot.stop = None;
                slot.committing = false;
                None
            };
            self.queued(rows.into_iter().collect())
        };
        if let Some(ack) = ack {
            let _ = written(ack).await;
        }
    }
}
