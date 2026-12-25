// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What one session's program said about itself with OSC 7501: the one
//! scanner of the session's live output and its [`StatusRecords`].
//!
//! The session's pump scans each batch once: through the observer's feed
//! when the observer owns the pane, so a prompt return ends the reports in
//! output order, and with [`PaneStatus::output`] otherwise. Whoever follows
//! the pane, the observer or a managed agent's record, drains the ordered
//! changes from [`PaneStatus::records`] and keeps none of its own.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use tauminus_domain::agent_status::HostTime;
use tauminus_domain::osc_status::{OscScanner, OscSignal, StatusRecords, StatusReport};
use tokio::sync::Notify;

/// The scanner and records of one session.
#[derive(Debug, Default)]
pub struct PaneStatus {
    scanner: Mutex<OscScanner>,
    records: Mutex<StatusRecords>,
    changed: Notify,
}

/// One session's status equals only itself.
impl PartialEq for PaneStatus {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self, other)
    }
}

impl Eq for PaneStatus {}

impl PaneStatus {
    /// Appends the signals that end in `bytes`, with their offsets. O(n).
    pub(crate) fn scan(&self, bytes: &[u8], found: &mut Vec<(usize, OscSignal)>) {
        lock(&self.scanner).scan(bytes, found);
    }

    /// Takes one report into the records and wakes their reader when a
    /// change now waits. Returns whether one does.
    pub(crate) fn report(&self, report: StatusReport) -> bool {
        let at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|since| u64::try_from(since.as_millis()).ok())
            .unwrap_or(0);
        let changed = lock(&self.records).apply(report, HostTime(at));
        if changed {
            self.changed.notify_one();
        }
        changed
    }

    /// Scans a batch of a pane the observer does not own and takes its
    /// reports. Returns whether the batch asked the status query.
    pub fn output(&self, bytes: &[u8]) -> bool {
        let mut found = Vec::new();
        self.scan(bytes, &mut found);
        let mut asked = false;
        for (_, signal) in found {
            match signal {
                OscSignal::StatusQuery => asked = true,
                OscSignal::Status(report) => {
                    self.report(report);
                }
                OscSignal::Notification(_) | OscSignal::Bell => {}
            }
        }
        asked
    }

    /// The records. Hold the guard only to read or change them.
    pub fn records(&self) -> MutexGuard<'_, StatusRecords> {
        lock(&self.records)
    }

    /// Waits until a change waits to be drained. One reader at a time; a
    /// change that came with nobody waiting wakes the next wait at once.
    pub async fn changed(&self) {
        self.changed.notified().await;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
