// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The transfer queue as a pure state machine (spec 2.5-R2, 13.2, ADR 0010
//! amendment of 2026-12-01).
//!
//! [`Machine`] decides which item runs, and which moves its state may make.
//! It does no I/O and keeps no clock: the caller passes the limit it read
//! from the settings at each step and the time of each progress sample.
//!
//! States: Queued, Transferring, Paused, Completed, Failed, Cancelled.
//!
//! | From | Event | To |
//! |---|---|---|
//! | Queued | slot frees ([`Machine::start_next`]) | Transferring |
//! | Queued | pause or cancel | Paused or Cancelled |
//! | Queued | login refused ([`Machine::fail_queued`]) | Failed |
//! | Transferring | pause or cancel | stays Transferring until the worker stops |
//! | Transferring | worker ends ([`Machine::finish`]) | Completed, Failed, Paused or Cancelled |
//! | Paused | resume | Queued, at its old place |
//! | Paused, Failed | cancel | Cancelled |
//! | Failed | retry | Queued, at its old place |
//!
//! A stop in flight keeps its slot until the worker ends, so the number of
//! running transfers never passes the limit while one winds down. A worker
//! that finished its bytes is Completed whatever stop was asked: the file
//! is already in place.
//!
//! Complexity, for q items in the queue (at most 1 000):
//!
//! - add, pause, cancel, finish, [`Machine::start_next`]: O(1) amortized.
//!   The order is a FIFO of ids. An id that left the Queued state stays in
//!   it and is skipped when popped, so no event scans the queue. When the
//!   FIFO passes `2 * MAX_LIVE` ids it is compacted in O(len), which at
//!   most one push in `MAX_LIVE` triggers.
//! - resume and retry: O(1) when the id is still in the FIFO, else O(q) to
//!   put it back at its place by sequence number.
//! - listing: O(n log n) for n items, sorted by sequence number.
//!
//! [`Meter`] keeps the samples of the last 5 s, at most 51 of them, and
//! answers in O(1): its speed is a moving average over that window.

use std::collections::{HashMap, HashSet, VecDeque};

use thiserror::Error;

use crate::settings::Value;

/// Seconds of samples the speed averages over, in milliseconds.
pub const SPEED_WINDOW_MS: u64 = 5_000;
/// Speed and time left appear only once samples span this long.
pub const SPEED_AFTER_MS: u64 = 3_000;
/// Samples closer than this to the last one are dropped, which bounds the
/// window to `SPEED_WINDOW_MS / SAMPLE_GAP_MS + 1` samples.
pub const SAMPLE_GAP_MS: u64 = 100;
/// Most items waiting, running or paused at once.
pub const MAX_LIVE: usize = 1_000;
/// Default of `files.concurrent`.
pub const DEFAULT_CONCURRENT: usize = 3;
/// Default and largest `files.historyKeep`.
pub const DEFAULT_HISTORY: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferStatus {
    Queued,
    Transferring,
    Paused,
    Conflict,
    Completed,
    Failed,
    Cancelled,
    Skipped,
}

impl TransferStatus {
    /// Completed, Failed and Cancelled: the item is history.
    #[must_use]
    pub fn is_finished(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Skipped
        )
    }
}

/// What the queue reads from the settings, as the settings page holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Transfers moving bytes at once, 1 to 8.
    pub concurrent: usize,
    /// Finished items listed, 0 to 200.
    pub history_keep: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            concurrent: DEFAULT_CONCURRENT,
            history_keep: DEFAULT_HISTORY,
        }
    }
}

impl Limits {
    /// The reader of `files.concurrent` and `files.historyKeep`. `get`
    /// answers with a setting's value. A number outside its range is
    /// clamped; a value that is not an integer reads as the default.
    #[must_use]
    pub fn from_settings(get: impl Fn(&str) -> Option<Value>) -> Self {
        let read = |id: &str, min: usize, max: usize, default: usize| match get(id) {
            Some(Value::Int(n)) => usize::try_from(n.max(0)).map_or(min, |n| n.clamp(min, max)),
            _ => default,
        };
        Self {
            concurrent: read("files.concurrent", 1, 8, DEFAULT_CONCURRENT),
            history_keep: read("files.historyKeep", 0, DEFAULT_HISTORY, DEFAULT_HISTORY),
        }
    }
}

/// What a running item was told to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopKind {
    Pause,
    Cancel,
}

/// What the caller must do after a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    /// The state changed and nothing else is needed.
    None,
    /// Tell the running worker to stop. It ends through [`Machine::finish`].
    Signal,
    /// The item will not run again: remove its part files.
    Discard,
}

/// How a worker ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// All bytes are in place and checked.
    Done,
    /// It stopped with this cause.
    Failed(String),
    /// The destination name is taken and the user must choose how to proceed.
    Conflict(String),
    /// It ended because it was told to stop.
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TransitionError {
    #[error("no such transfer")]
    Unknown,
    #[error("a transfer that is {from:?} cannot {action}")]
    Illegal {
        from: TransferStatus,
        action: &'static str,
    },
    #[error("at most {MAX_LIVE} transfers wait or run at once")]
    Full,
}

/// Speed over the last 5 s from byte counts sampled over time.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Meter {
    first: Option<u64>,
    samples: VecDeque<(u64, u64)>,
}

impl Meter {
    /// Notes that `done` bytes were in place at `at_ms` (a monotonic clock
    /// in milliseconds). A sample not later than the last by
    /// [`SAMPLE_GAP_MS`] is dropped. O(1) amortized.
    pub fn record(&mut self, at_ms: u64, done: u64) {
        if self
            .samples
            .back()
            .is_some_and(|(t, _)| at_ms < t.saturating_add(SAMPLE_GAP_MS))
        {
            return;
        }
        self.first.get_or_insert(at_ms);
        self.samples.push_back((at_ms, done));
        while self
            .samples
            .front()
            .is_some_and(|(t, _)| t.saturating_add(SPEED_WINDOW_MS) < at_ms)
        {
            self.samples.pop_front();
        }
    }

    /// Bytes a second over the window, or `None` before samples span
    /// [`SPEED_AFTER_MS`] or when the window holds one sample. O(1).
    #[must_use]
    pub fn speed(&self) -> Option<u64> {
        let (t1, d1) = *self.samples.back()?;
        if t1.saturating_sub(self.first?) < SPEED_AFTER_MS {
            return None;
        }
        let (t0, d0) = *self.samples.front()?;
        let span = t1.checked_sub(t0).filter(|s| *s > 0)?;
        let bytes = u128::from(d1.saturating_sub(d0));
        Some(u64::try_from(bytes * 1000 / u128::from(span)).unwrap_or(u64::MAX))
    }

    /// Whole seconds left for `remaining` bytes at the current speed,
    /// rounded up, or `None` when there is no speed or it is zero.
    #[must_use]
    pub fn seconds_left(&self, remaining: u64) -> Option<u64> {
        let speed = self.speed().filter(|s| *s > 0)?;
        Some(remaining.div_ceil(speed))
    }

    /// Forgets every sample, for a transfer that starts again.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

#[derive(Debug)]
struct Entry {
    status: TransferStatus,
    cause: Option<String>,
    /// Sits in `order` (it may be stale there; see [`Machine::start_next`]).
    in_order: bool,
    /// Held outside the FIFO until its descendants stop writing.
    deferred: bool,
    /// Holds one of the running slots.
    slot: bool,
    stop: Option<StopKind>,
    /// Which finish this is, so a stale record of an earlier one is skipped.
    finished_at: u64,
    /// A reader has been given this finished item since it finished.
    seen: bool,
    /// Changes whenever anything a reader shows of the item may have: a
    /// state change, the start or end of a cleanup, a note. A stale
    /// acknowledgement names an older one and does nothing.
    revision: u64,
    meter: Meter,
}

/// What the machine knows of one item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub id: u64,
    pub status: TransferStatus,
    /// Why it failed.
    pub cause: Option<String>,
    /// A pause or a cancel was asked and the worker has not ended yet.
    pub stopping: bool,
    pub speed: Option<u64>,
    /// See [`Machine::acknowledge`].
    pub revision: u64,
}

/// The queue. Ids are handed out in order and stand for the item's place.
#[derive(Debug, Default)]
pub struct Machine {
    items: HashMap<u64, Entry>,
    order: VecDeque<u64>,
    slots: usize,
    next: u64,
    finished: usize,
    history: VecDeque<(u64, u64)>,
    clock: u64,
}

impl Machine {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Items that are not history: waiting, running or paused. O(1).
    #[must_use]
    pub fn live(&self) -> usize {
        self.items.len() - self.finished
    }

    /// Items holding a running slot. O(1).
    #[must_use]
    pub fn running(&self) -> usize {
        self.slots
    }

    /// Adds an item at the back of the queue. O(1).
    ///
    /// # Errors
    /// [`TransitionError::Full`] at [`MAX_LIVE`] live items.
    pub fn add(&mut self) -> Result<u64, TransitionError> {
        self.insert(false)
    }

    /// Reserves a queued row without giving it a worker slot until it is released.
    pub fn add_deferred(&mut self) -> Result<u64, TransitionError> {
        self.insert(true)
    }

    fn insert(&mut self, deferred: bool) -> Result<u64, TransitionError> {
        if self.live() >= MAX_LIVE {
            return Err(TransitionError::Full);
        }
        self.next += 1;
        let id = self.next;
        self.items.insert(
            id,
            Entry {
                status: TransferStatus::Queued,
                cause: None,
                deferred,
                in_order: !deferred,
                slot: false,
                stop: None,
                finished_at: 0,
                seen: true,
                revision: 0,
                meter: Meter::default(),
            },
        );
        if !deferred {
            self.order.push_back(id);
        }
        self.compact();
        Ok(id)
    }

    /// Makes a deferred row eligible. A paused row enters the FIFO when resumed.
    pub fn release_deferred(&mut self, id: u64) {
        if let Some(entry) = self.items.get_mut(&id)
            && entry.deferred
        {
            entry.deferred = false;
            if entry.status == TransferStatus::Queued {
                entry.in_order = true;
                let at = self.order.partition_point(|other| *other < id);
                self.order.insert(at, id);
            }
        }
    }

    /// The transfer's status without copying its progress or error text.
    pub fn status(&self, id: u64) -> Option<TransferStatus> {
        self.items.get(&id).map(|entry| entry.status)
    }

    /// The revision a view must acknowledge for the current transfer state.
    pub fn revision(&self, id: u64) -> Option<u64> {
        self.items.get(&id).map(|entry| entry.revision)
    }

    /// Drops stale ids from the FIFO and stale records from the history
    /// once either has grown past a few times what can be live, so
    /// cancelling items behind a long transfer cannot grow them without
    /// bound. O(len), and at least `MAX_LIVE` pushes apart.
    fn compact(&mut self) {
        if self.order.len() > 2 * MAX_LIVE {
            let items = &mut self.items;
            self.order.retain(|id| match items.get_mut(id) {
                Some(entry) if entry.status == TransferStatus::Queued => true,
                Some(entry) => {
                    // It left the FIFO: a resume puts it back by its place.
                    entry.in_order = false;
                    false
                }
                None => false,
            });
        }
        if self.history.len() > 4 * MAX_LIVE {
            let items = &self.items;
            self.history.retain(|(id, at)| {
                items
                    .get(id)
                    .is_some_and(|e| e.status.is_finished() && e.finished_at == *at)
            });
        }
    }

    /// Starts the first Queued item when fewer than `limit` run, and
    /// returns it. The caller reads `limit` from the settings at each call,
    /// so a raised limit promotes items at once and a lowered one stops
    /// nothing. O(1) amortized: an id popped here is popped once.
    pub fn start_next(&mut self, limit: usize) -> Option<u64> {
        if self.slots >= limit {
            return None;
        }
        while let Some(id) = self.order.pop_front() {
            let Some(entry) = self.items.get_mut(&id) else {
                continue;
            };
            entry.in_order = false;
            if entry.status != TransferStatus::Queued {
                continue;
            }
            entry.revision += 1;
            entry.status = TransferStatus::Transferring;
            entry.slot = true;
            entry.stop = None;
            entry.cause = None;
            entry.meter.reset();
            self.slots += 1;
            return Some(id);
        }
        None
    }

    /// The item, for a change: its revision moves on.
    fn entry(&mut self, id: u64) -> Result<&mut Entry, TransitionError> {
        let entry = self.items.get_mut(&id).ok_or(TransitionError::Unknown)?;
        entry.revision += 1;
        Ok(entry)
    }

    /// Pauses an item. A Queued one is Paused at once; a Transferring one
    /// is told to stop and becomes Paused when its worker ends.
    ///
    /// # Errors
    /// [`TransitionError::Illegal`] from any other state.
    pub fn pause(&mut self, id: u64) -> Result<Effect, TransitionError> {
        let entry = self.entry(id)?;
        match entry.status {
            TransferStatus::Queued => {
                entry.status = TransferStatus::Paused;
                Ok(Effect::None)
            }
            TransferStatus::Transferring => {
                if entry.stop.is_none() {
                    entry.stop = Some(StopKind::Pause);
                    return Ok(Effect::Signal);
                }
                // A pause or a cancel is already on its way.
                Ok(Effect::None)
            }
            from => Err(TransitionError::Illegal {
                from,
                action: "pause",
            }),
        }
    }

    /// Cancels an item. Queued, Paused and Failed ones are Cancelled at
    /// once and their part files go ([`Effect::Discard`]); a Transferring
    /// one is told to stop, discards on its way out and becomes Cancelled
    /// when its worker ends. A cancel replaces a pause in flight.
    ///
    /// # Errors
    /// [`TransitionError::Illegal`] for a finished item.
    pub fn cancel(&mut self, id: u64) -> Result<Effect, TransitionError> {
        let entry = self.items.get_mut(&id).ok_or(TransitionError::Unknown)?;
        match entry.status {
            TransferStatus::Queued
            | TransferStatus::Paused
            | TransferStatus::Conflict
            | TransferStatus::Failed => {
                entry.revision += 1;
                let was_failed = entry.status == TransferStatus::Failed;
                entry.status = TransferStatus::Cancelled;
                entry.cause = None;
                entry.seen = false;
                if !was_failed {
                    self.mark_finished(id);
                }
                Ok(Effect::Discard)
            }
            TransferStatus::Transferring => {
                if entry.stop != Some(StopKind::Cancel) {
                    entry.revision += 1;
                }
                let signal = entry.stop.is_none();
                entry.stop = Some(StopKind::Cancel);
                Ok(if signal { Effect::Signal } else { Effect::None })
            }
            from => Err(TransitionError::Illegal {
                from,
                action: "cancel",
            }),
        }
    }

    /// Puts a Paused item back in the queue at its old place.
    ///
    /// # Errors
    /// [`TransitionError::Illegal`] unless the item is Paused.
    pub fn resume(&mut self, id: u64) -> Result<(), TransitionError> {
        self.requeue(id, TransferStatus::Paused, "resume")
    }

    /// Puts a Failed item back in the queue at its old place.
    ///
    /// # Errors
    /// [`TransitionError::Illegal`] unless the item is Failed.
    pub fn retry(&mut self, id: u64) -> Result<(), TransitionError> {
        self.requeue(id, TransferStatus::Failed, "retry")
    }

    /// Requeues a transfer once the user makes a choice for its name conflict.
    ///
    /// # Errors
    /// [`TransitionError::Illegal`] unless it is waiting for a choice.
    pub fn resolve_conflict(&mut self, id: u64) -> Result<(), TransitionError> {
        self.requeue(id, TransferStatus::Conflict, "resolve conflict")
    }

    /// Ends a conflicting transfer by leaving the destination as it is.
    ///
    /// # Errors
    /// [`TransitionError::Illegal`] unless it is waiting for a choice.
    pub fn skip_conflict(&mut self, id: u64) -> Result<(), TransitionError> {
        let entry = self.entry(id)?;
        if entry.status != TransferStatus::Conflict {
            return Err(TransitionError::Illegal {
                from: entry.status,
                action: "skip conflict",
            });
        }
        entry.status = TransferStatus::Skipped;
        entry.cause = None;
        self.mark_finished(id);
        Ok(())
    }

    fn requeue(
        &mut self,
        id: u64,
        from: TransferStatus,
        action: &'static str,
    ) -> Result<(), TransitionError> {
        let entry = self.entry(id)?;
        if entry.status != from {
            return Err(TransitionError::Illegal {
                from: entry.status,
                action,
            });
        }
        let was_failed = from == TransferStatus::Failed;
        if was_failed && self.items.len() - self.finished >= MAX_LIVE {
            return Err(TransitionError::Full);
        }
        let entry = self.entry(id)?;
        entry.status = TransferStatus::Queued;
        entry.cause = None;
        let place = !entry.in_order && !entry.deferred;
        entry.in_order = !entry.deferred;
        if was_failed {
            // History no longer holds it. Its stale record is skipped.
            entry.finished_at = 0;
            self.finished -= 1;
        }
        if place {
            let at = self.order.partition_point(|other| *other < id);
            self.order.insert(at, id);
        }
        self.compact();
        Ok(())
    }

    /// Fails a Queued item without running it, for a refused login.
    ///
    /// # Errors
    /// [`TransitionError::Illegal`] unless the item is Queued.
    pub fn fail_queued(&mut self, id: u64, cause: &str) -> Result<(), TransitionError> {
        let entry = self.entry(id)?;
        if entry.status != TransferStatus::Queued {
            return Err(TransitionError::Illegal {
                from: entry.status,
                action: "fail",
            });
        }
        entry.status = TransferStatus::Failed;
        entry.cause = Some(cause.to_owned());
        self.mark_finished(id);
        Ok(())
    }

    /// Records how a Transferring item's worker ended and frees its slot.
    /// Done is Completed even after a stop was asked. A stop that ended
    /// the worker gives Paused or Cancelled as asked.
    ///
    /// # Errors
    /// [`TransitionError::Illegal`] unless the item is Transferring.
    pub fn finish(&mut self, id: u64, outcome: Outcome) -> Result<TransferStatus, TransitionError> {
        let entry = self.entry(id)?;
        if entry.status != TransferStatus::Transferring {
            return Err(TransitionError::Illegal {
                from: entry.status,
                action: "finish",
            });
        }
        let stop = entry.stop.take();
        let (status, cause) = match (outcome, stop) {
            (Outcome::Done, _) => (TransferStatus::Completed, None),
            (Outcome::Failed(cause), _) => (TransferStatus::Failed, Some(cause)),
            (Outcome::Conflict(cause), None) => (TransferStatus::Conflict, Some(cause)),
            (Outcome::Conflict(_), Some(StopKind::Pause)) => (TransferStatus::Paused, None),
            (Outcome::Conflict(_), Some(StopKind::Cancel)) => (TransferStatus::Cancelled, None),
            (Outcome::Stopped, Some(StopKind::Pause)) => (TransferStatus::Paused, None),
            (Outcome::Stopped, Some(StopKind::Cancel)) => (TransferStatus::Cancelled, None),
            (Outcome::Stopped, None) => (TransferStatus::Failed, Some("interrupted".to_owned())),
        };
        entry.status = status;
        entry.cause = cause;
        if entry.slot {
            entry.slot = false;
            self.slots -= 1;
        }
        if status.is_finished() {
            self.mark_finished(id);
        }
        Ok(status)
    }

    fn mark_finished(&mut self, id: u64) {
        self.clock += 1;
        if let Some(entry) = self.items.get_mut(&id) {
            entry.finished_at = self.clock;
            entry.seen = false;
            entry.revision += 1;
            self.history.push_back((id, self.clock));
            self.finished += 1;
        }
        self.compact();
    }

    /// Notes progress for the speed. O(1) amortized.
    pub fn sample(&mut self, id: u64, at_ms: u64, done: u64) {
        if let Some(entry) = self.items.get_mut(&id)
            && entry.status == TransferStatus::Transferring
        {
            entry.meter.record(at_ms, done);
        }
    }

    /// Bytes a second and seconds left for `remaining` bytes, each absent
    /// before 3 s of samples. O(1).
    #[must_use]
    pub fn rate(&self, id: u64, remaining: u64) -> (Option<u64>, Option<u64>) {
        self.items
            .get(&id)
            .filter(|e| e.status == TransferStatus::Transferring)
            .map_or((None, None), |e| {
                (e.meter.speed(), e.meter.seconds_left(remaining))
            })
    }

    /// The stop a running item was told to make, if any. O(1).
    #[must_use]
    pub fn stop_of(&self, id: u64) -> Option<StopKind> {
        self.items.get(&id).and_then(|e| e.stop)
    }

    /// O(1).
    #[must_use]
    pub fn snapshot(&self, id: u64) -> Option<Snapshot> {
        self.items.get(&id).map(|e| Snapshot {
            id,
            status: e.status,
            cause: e.cause.clone(),
            stopping: e.stop.is_some(),
            speed: e.meter.speed(),
            revision: e.revision,
        })
    }

    /// Every item by place, oldest first. O(n log n).
    #[must_use]
    pub fn list(&self) -> Vec<Snapshot> {
        let mut ids: Vec<u64> = self.items.keys().copied().collect();
        ids.sort_unstable();
        ids.into_iter().filter_map(|id| self.snapshot(id)).collect()
    }

    /// Ids of the Queued items, in the order they would start. O(q).
    #[must_use]
    pub fn queued(&self) -> Vec<u64> {
        self.order
            .iter()
            .copied()
            .filter(|id| {
                self.items
                    .get(id)
                    .is_some_and(|e| e.status == TransferStatus::Queued)
            })
            .collect()
    }

    /// Drops every finished item and returns their ids: the history. No
    /// file is named here, so none can be deleted by it. O(n).
    pub fn clear_history(&mut self) -> Vec<u64> {
        self.clear_history_except(&HashSet::new())
    }

    /// Clears history while keeping outcomes that an unfinished transfer depends on.
    pub fn clear_history_except(&mut self, held: &HashSet<u64>) -> Vec<u64> {
        self.drop_finished_beyond(0, true, held)
    }

    /// Drops the oldest finished items past `keep` and returns their ids.
    /// Three kinds stay however many there are, because the view must see
    /// their outcome: an item no reader has been given since it finished
    /// (see [`Machine::acknowledge`]), a Failed item, whose cause and Retry the
    /// user still needs until it is retried, cancelled or cleared, and an
    /// item named in `held`. Together they are capped at [`MAX_LIVE`], the
    /// oldest going first. O(h) for h records in the history, at most
    /// `4 * MAX_LIVE`.
    pub fn prune_history(&mut self, keep: usize, held: &HashSet<u64>) -> Vec<u64> {
        self.drop_finished_beyond(keep, false, held)
    }

    /// Records that the view handled the outcome of each finished item named
    /// by `(id, revision)`, so the next [`Machine::prune_history`] may drop
    /// it. An acknowledgement counts only for the revision the view was
    /// given: if the item changed since (a cleanup began or ended, a note
    /// was set, it moved to another state), the view has not handled what it
    /// is now, and the acknowledgement does nothing. Ids that are unknown or
    /// not finished are ignored too, and repeats are harmless. O(k) for k
    /// pairs.
    pub fn acknowledge(&mut self, acks: &[(u64, u64)]) {
        for (id, revision) in acks {
            if let Some(entry) = self.items.get_mut(id)
                && entry.status.is_finished()
                && entry.revision == *revision
            {
                entry.seen = true;
            }
        }
    }

    /// Notes that something a reader shows of a finished or running item
    /// changed (a cleanup began or ended, a note was set): its revision
    /// moves on and a finished item counts as unread again. O(1).
    pub fn touch(&mut self, id: u64) {
        if let Some(entry) = self.items.get_mut(&id) {
            entry.revision += 1;
            if entry.status.is_finished() {
                entry.seen = false;
            }
        }
    }

    fn drop_finished_beyond(&mut self, keep: usize, all: bool, held: &HashSet<u64>) -> Vec<u64> {
        let mut dropped = Vec::new();
        let mut kept: Vec<(u64, u64)> = Vec::new();
        while self.finished - kept.len() > keep {
            let Some((id, at)) = self.history.pop_front() else {
                break;
            };
            let Some(entry) = self
                .items
                .get(&id)
                .filter(|e| e.status.is_finished() && e.finished_at == at)
            else {
                continue;
            };
            let stays = held.contains(&id)
                || (!all && (!entry.seen || entry.status == TransferStatus::Failed));
            if stays {
                kept.push((id, at));
                continue;
            }
            self.items.remove(&id);
            self.finished -= 1;
            dropped.push(id);
        }
        // What must stay is bounded too: the oldest go first.
        let mut excess = kept.len().saturating_sub(MAX_LIVE);
        kept.retain(|(id, _)| {
            if excess == 0 || held.contains(id) {
                return true;
            }
            excess -= 1;
            self.items.remove(id);
            self.finished -= 1;
            dropped.push(*id);
            false
        });
        for record in kept.into_iter().rev() {
            self.history.push_front(record);
        }
        dropped
    }
}

#[cfg(test)]
mod tests;
