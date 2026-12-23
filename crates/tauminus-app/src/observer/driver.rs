// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The producer's task (issue #1046, ADR 0051): it owns the
//! [`RunTracker`], takes what the session path saw from the [`Feed`]'s
//! queues, makes the reads that fall due through the backend's
//! [`ForegroundProbe`], and keeps the exit waits the tracker asks for.
//!
//! One task per backend, so per probe: at most one read is in flight, and
//! reads are applied in the order they were issued. A read runs on a
//! blocking thread, never on the async workers or a session's pump. Its
//! results, a claim's end, an exit and a resync each go to the hub in one
//! [`ObservationHub::batch`]. Exit waits are registered and dropped
//! outside any batch, since a drop may wait for a running callback.
//!
//! An exit callback only sets its wait's flag and wakes the task: the task
//! then collects every flag that is set, so no exit is lost to a full
//! queue. A session's claim is released at its end, after its wait is
//! dropped. When the feed is gone (the switch is off, or the app is
//! closing) the task drops every wait and ends; a read still running is
//! left to finish and its result is ignored.
//!
//! Times are milliseconds since the task started, as the tracker takes
//! them; evidence keeps the time the session path saw it.
//!
//! An OSC 7501 report goes to the pane's bound run, under the generation
//! and process the tracker bound it with, numbered in the order the task
//! takes them and stamped on the host's clock. A report with no bound run,
//! or from before the run was found, is dropped: a run's activity starts
//! from the first report after it was found (ADR 0051), even when the read
//! that found it was applied first.
//!
//! [`Feed`]: super::feed::Feed

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauminus_domain::SessionId;
use tauminus_domain::agent_status::{HostTime, Stamp};
use tokio::sync::Notify;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use super::ObservationHub;
use super::engine::{Action, Evidence, Probe, RunTracker};
use super::feed::{FeedQueues, Lifecycle, Observed};
use crate::ports::{
    ExitWatch, ForegroundProbe, ForegroundRead, ProcessIdentity, ReadFailure, RunGeneration,
};

/// The producer's task for one backend. [`run`](Self::run) it on the
/// runtime.
pub struct Driver {
    hub: Arc<ObservationHub>,
    probe: Arc<dyn ForegroundProbe>,
    queues: FeedQueues,
    tracker: RunTracker,
    epoch: Instant,
    /// The host's clock at `epoch`, in milliseconds since the Unix epoch:
    /// a report's stamp is on the host's clock, as [`HostTime`] is.
    wall_epoch: u64,
    watches: HashMap<SessionId, Watch>,
    exits: Arc<Notify>,
    /// The last status report's number.
    reports: u64,
}

/// The run a status report seen at `at` belongs to: the pane's bound run,
/// unless the report came before the run was found. Such a report is not
/// the run's (ADR 0051), even when the read that found the run was
/// applied before the report was taken off the queue.
fn report_target(
    bound: Option<(RunGeneration, ProcessIdentity, u64)>,
    at: u64,
) -> Option<(RunGeneration, ProcessIdentity)> {
    bound
        .filter(|&(_, _, found)| at >= found)
        .map(|(generation, process, _)| (generation, process))
}

impl std::fmt::Debug for Driver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Driver")
            .field("watches", &self.watches.len())
            .finish_non_exhaustive()
    }
}

/// A registered exit wait and the flag its callback sets.
struct Watch {
    generation: RunGeneration,
    process: ProcessIdentity,
    fired: Arc<AtomicBool>,
    /// Dropping it unregisters the wait.
    _wait: Box<dyn ExitWatch>,
}

/// A batch of reads on its blocking thread.
type Reading = JoinHandle<Vec<ForegroundRead>>;

impl Driver {
    pub fn new(
        hub: Arc<ObservationHub>,
        probe: Arc<dyn ForegroundProbe>,
        queues: FeedQueues,
    ) -> Self {
        Self {
            hub,
            probe,
            queues,
            tracker: RunTracker::new(),
            epoch: Instant::now(),
            wall_epoch: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .ok()
                .and_then(|since| u64::try_from(since.as_millis()).ok())
                .unwrap_or(0),
            watches: HashMap::new(),
            exits: Arc::new(Notify::new()),
            reports: 0,
        }
    }

    /// Runs until the feed is gone.
    pub async fn run(mut self) {
        let timer = tokio::time::sleep_until(self.epoch);
        tokio::pin!(timer);
        let mut reading: Option<(Vec<Probe>, Reading)> = None;
        let mut evidence_open = true;
        loop {
            let due = if reading.is_none() {
                self.tracker.next_due()
            } else {
                None
            };
            if let Some(due) = due {
                timer
                    .as_mut()
                    .reset(self.epoch + Duration::from_millis(due));
            }
            tokio::select! {
                biased;
                item = self.queues.lifecycle.recv() => match item {
                    Some(item) => self.lifecycle(item),
                    None => break,
                },
                () = self.exits.notified() => self.collect_exits(),
                reads = async {
                    match reading.as_mut() {
                        Some((_, handle)) => handle.await,
                        None => std::future::pending().await,
                    }
                }, if reading.is_some() => {
                    if let Some((probes, _)) = reading.take() {
                        self.applied(probes, reads.ok());
                    }
                }
                // Before evidence: a busy queue must not hold reads back.
                // The timer is off while a read is in flight, so it cannot
                // starve the queue in turn.
                () = &mut timer, if due.is_some() => {
                    reading = self.issue();
                }
                item = self.queues.evidence.recv(), if evidence_open => match item {
                    Some(item) => self.observed(item),
                    None => evidence_open = false,
                },
            }
        }
        self.shutdown();
    }

    fn now(&self) -> u64 {
        self.ms(Instant::now())
    }

    /// `ms`, milliseconds since the task started, on the host's clock.
    fn wall(&self, ms: u64) -> u64 {
        self.wall_epoch.saturating_add(ms)
    }

    fn ms(&self, at: Instant) -> u64 {
        u64::try_from(at.saturating_duration_since(self.epoch).as_millis()).unwrap_or(u64::MAX)
    }

    fn lifecycle(&mut self, item: Lifecycle) {
        match item {
            Lifecycle::Track {
                session,
                root,
                generation,
                at,
            } => {
                self.tracker.track(session, root, generation);
                // A new local session starts with every mode off.
                let at = self.ms(at);
                self.tracker
                    .evidence(session, Evidence::Attach { interactive: false }, at);
            }
            Lifecycle::Ended { session } => {
                let actions = self.tracker.forget(session);
                self.perform(actions);
                // The wait is gone first; the claim, whatever it was, goes.
                self.hub.release(session);
            }
        }
    }

    fn observed(&mut self, item: Observed) {
        match item {
            Observed::Evidence {
                session,
                evidence,
                at,
            } => {
                let at = self.ms(at);
                self.tracker.evidence(session, evidence, at);
            }
            Observed::Resync {
                session,
                interactive,
                at,
            } => {
                // A bound run is checked by a read, as at attach: the same
                // process keeps it, the prompt or another process ends it.
                // Without one, what was lost may have left the tracker's
                // own state wrong, so it starts over.
                if self.tracker.bound(session).is_none() {
                    let actions = {
                        let tracker = &mut self.tracker;
                        self.hub.batch(|batch| tracker.reset(batch, session))
                    };
                    self.perform(actions);
                }
                let at = self.ms(at);
                self.tracker
                    .evidence(session, Evidence::Attach { interactive }, at);
            }
            Observed::Status {
                session,
                report,
                at,
            } => {
                let at = self.ms(at);
                let Some((generation, process)) = report_target(self.tracker.bound(session), at)
                else {
                    return;
                };
                self.reports += 1;
                let stamp = Stamp {
                    seq: self.reports,
                    at: HostTime(self.wall(at)),
                };
                // A refused report changes nothing.
                let _ = self.hub.batch(|batch| {
                    batch.status_report(session, generation, process, &report, stamp)
                });
            }
        }
    }

    /// Issues the reads due now as one batch on a blocking thread.
    fn issue(&mut self) -> Option<(Vec<Probe>, Reading)> {
        let probes = self.tracker.due(self.now());
        if probes.is_empty() {
            return None;
        }
        let roots: Vec<_> = probes.iter().map(|probe| probe.root).collect();
        let probe = Arc::clone(&self.probe);
        let handle = tokio::task::spawn_blocking(move || probe.read(&roots));
        Some((probes, handle))
    }

    /// Applies a batch's reads in one hub batch. A read that did not come
    /// back (the thread panicked, or the adapter returned too few) failed.
    fn applied(&mut self, probes: Vec<Probe>, reads: Option<Vec<ForegroundRead>>) {
        let now = self.now();
        let mut reads = reads.unwrap_or_default().into_iter();
        let actions = {
            let tracker = &mut self.tracker;
            self.hub.batch(|batch| {
                let mut actions = Vec::new();
                for probe in probes {
                    let read = reads
                        .next()
                        .unwrap_or(ForegroundRead::Failed(ReadFailure::Snapshot));
                    actions.extend(tracker.apply(batch, probe, read, now));
                }
                actions
            })
        };
        self.perform(actions);
    }

    /// Takes every wait whose process exited and applies the exits.
    fn collect_exits(&mut self) {
        let fired: Vec<SessionId> = self
            .watches
            .iter()
            .filter(|(_, watch)| watch.fired.load(Ordering::Acquire))
            .map(|(session, _)| *session)
            .collect();
        for session in fired {
            let Some(watch) = self.watches.remove(&session) else {
                continue;
            };
            let Watch {
                generation,
                process,
                ..
            } = watch;
            // The wait fired: dropping it returns at once.
            drop(watch);
            let actions = {
                let tracker = &mut self.tracker;
                self.hub
                    .batch(|batch| tracker.exited(batch, session, generation, process))
            };
            self.perform(actions);
        }
    }

    /// Registers and drops exit waits, outside any hub batch. A failed
    /// registration goes back to the tracker, which may ask for more.
    fn perform(&mut self, actions: Vec<Action>) {
        let mut work = VecDeque::from(actions);
        while let Some(action) = work.pop_front() {
            match action {
                Action::DropWatch { session } => {
                    self.watches.remove(&session);
                }
                Action::WatchExit {
                    session,
                    generation,
                    process,
                } => {
                    self.watches.remove(&session);
                    let fired = Arc::new(AtomicBool::new(false));
                    let callback = {
                        let fired = Arc::clone(&fired);
                        let exits = Arc::clone(&self.exits);
                        Box::new(move || {
                            fired.store(true, Ordering::Release);
                            exits.notify_one();
                        })
                    };
                    match self.probe.watch_exit(process, callback) {
                        Ok(wait) => {
                            self.watches.insert(
                                session,
                                Watch {
                                    generation,
                                    process,
                                    fired,
                                    _wait: wait,
                                },
                            );
                        }
                        Err(error) => {
                            let now = self.now();
                            let tracker = &mut self.tracker;
                            let more = self.hub.batch(|batch| {
                                tracker
                                    .watch_failed(batch, session, generation, process, error, now)
                            });
                            // Before the rest, in the order the tracker
                            // gave them.
                            for action in more.into_iter().rev() {
                                work.push_front(action);
                            }
                        }
                    }
                }
            }
        }
    }

    /// The feed is gone: every wait goes, and every pane it tracked is
    /// released, so no claim outlives the task.
    fn shutdown(&mut self) {
        let actions = self.tracker.shutdown();
        let sessions: Vec<SessionId> = actions
            .iter()
            .filter_map(|action| match action {
                Action::DropWatch { session } => Some(*session),
                Action::WatchExit { .. } => None,
            })
            .collect();
        self.perform(actions);
        self.watches.clear();
        for session in sessions {
            self.hub.release(session);
        }
    }
}

#[cfg(test)]
mod tests;
