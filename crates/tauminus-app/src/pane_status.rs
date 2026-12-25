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
//!
//! A terminal's holder keeps records too and ends its picture of the session
//! with them, after a root `clear`. That picture replaces these records: it
//! is read apart from them, and only a difference becomes a change. A picture
//! with no `clear`, from a holder that keeps none, leaves them as they are.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use tauminus_domain::agent_status::HostTime;
use tauminus_domain::osc_status::{
    OscScanner, OscSignal, StatusRecords, StatusReport, StatusState,
};
use tokio::sync::Notify;

/// The scanner and records of one session.
#[derive(Debug, Default)]
pub struct PaneStatus {
    scanner: Mutex<OscScanner>,
    records: Mutex<StatusRecords>,
    changed: Notify,
    /// The holder's records in the picture being painted.
    painted: Mutex<Option<Painted>>,
}

#[derive(Debug, Default)]
struct Painted {
    records: StatusRecords,
    /// The picture said what the holder has.
    cleared: bool,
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
        let changed = lock(&self.records).apply(report, now());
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

    /// A holder starts to paint the session: whatever was half read is gone.
    pub(crate) fn repaint_start(&self) {
        *lock(&self.scanner) = OscScanner::new();
        *lock(&self.painted) = Some(Painted::default());
    }

    /// Reads a piece of the picture. A query in it is not answered, and its
    /// reports touch no record yet. A question's text is kept only with
    /// `text`. O(n).
    pub(crate) fn repaint(&self, bytes: &[u8], text: bool) {
        let mut found = Vec::new();
        self.scan(bytes, &mut found);
        let mut painted = lock(&self.painted);
        let Some(painted) = painted.as_mut() else {
            return;
        };
        for (_, signal) in found {
            let OscSignal::Status(mut report) = signal else {
                continue;
            };
            painted.cleared |= report.state == StatusState::Clear && report.id.is_none();
            if !text {
                report.question = None;
            }
            painted.records.apply(report, HostTime(0));
        }
    }

    /// The picture is whole: its records replace these. Returns whether a
    /// change now waits that did not before.
    pub(crate) fn repaint_end(&self) -> bool {
        let Some(painted) = lock(&self.painted).take().filter(|one| one.cleared) else {
            return false;
        };
        let changed = lock(&self.records).replace(painted.records, now());
        if changed {
            self.changed.notify_one();
        }
        changed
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

/// The wall clock in milliseconds, as a change is stamped.
fn now() -> HostTime {
    HostTime(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|since| u64::try_from(since.as_millis()).ok())
            .unwrap_or(0),
    )
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
