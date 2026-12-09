// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sealed guard events. All host runs share a FIFO so pending writes have a
//! single byte budget and accepted records survive the end of their run.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use super::wire::{Key, Outcome, RecordStatus};
use crate::ports::BoxFuture;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GuardEventPhase {
    /// Older sealed rows did not distinguish a proposal from delivery.
    #[default]
    Legacy,
    Proposal,
    Authorization,
    /// The helper durably released the verdict. Hook delivery is still unknown.
    Release,
    Final,
}

/// Fields whose values are unknown to an offline guard are absent. Command
/// text is passed exclusively to the sealed writer.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuardEvent {
    #[serde(default)]
    pub call_id: Option<String>,
    #[serde(default)]
    pub phase: GuardEventPhase,
    pub time_ms: u64,
    pub host: String,
    pub project: Option<String>,
    pub session: Option<String>,
    pub agent: Option<String>,
    /// Rule IDs from the guard's findings. Empty when no rule flagged the
    /// command or an offline denial carried only its digest.
    pub command_class: Vec<String>,
    pub decision: String,
    pub policy_revision: Option<u64>,
    pub decided_by: String,
    pub reason: String,
    pub command: Option<String>,
    pub command_sha256: Option<String>,
}

impl std::fmt::Debug for GuardEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GuardEvent").finish_non_exhaustive()
    }
}

#[derive(Debug, Serialize)]
pub enum GuardBatch {
    Call(GuardEvent),
    ForgetHost(String),
    RegisterScope {
        host: String,
        agent: String,
        token: Option<String>,
        session: String,
        project: Option<String>,
    },
    Spool {
        host: String,
        epoch: String,
        records: Vec<(u64, GuardEvent)>,
        dropped: Option<u64>,
        time_ms: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditError {
    Failed,
}

pub trait GuardAudit: Send + Sync + 'static {
    /// Returns success only when the batch and its replay cursor are durable.
    fn append(&self, batch: GuardBatch) -> BoxFuture<'_, Result<(), AuditError>>;
}

pub const MAX_PENDING_BYTES: usize = 16 << 20;

pub(super) enum Receipt {
    Finished(super::wire::FinishedCall),
    Registration {
        agent: Key,
        ticket: u64,
    },
    Forget,
    Call {
        id: u64,
        revision: u64,
        outcome: Outcome,
    },
    Spool {
        epoch: Key,
        upto: u64,
    },
}

pub(super) type Completion = (Receipt, RecordStatus);
struct Job {
    batch: GuardBatch,
    authorization: Option<GuardBatch>,
    bytes: usize,
    receipt: Receipt,
    completion: mpsc::UnboundedSender<Completion>,
}

#[derive(Default)]
struct Pending {
    bytes: usize,
    running: bool,
    queue: VecDeque<Job>,
}

#[derive(Default)]
pub(super) struct Writer {
    pending: Mutex<Pending>,
}

impl Writer {
    /// Charge the encoded size, including escaping and fixed metadata. No
    /// plaintext staging buffer is needed to measure it.
    pub(super) fn enqueue(
        self: &Arc<Self>,
        store: &Arc<dyn GuardAudit>,
        batch: GuardBatch,
        receipt: Receipt,
        completion: &mpsc::UnboundedSender<Completion>,
        is_current: impl FnOnce() -> bool,
    ) -> Option<Completion> {
        struct Count(usize);
        impl std::io::Write for Count {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0 = self.0.saturating_add(buf.len());
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        // Both records must fit the shared budget before either is accepted.
        let authorization = match (&receipt, &batch) {
            (Receipt::Call { outcome, .. }, GuardBatch::Call(proposal)) => {
                let mut authorization = proposal.clone();
                authorization.phase = GuardEventPhase::Authorization;
                match outcome {
                    Outcome::Allowed => "authorized-allow",
                    Outcome::Denied => "authorized-deny",
                }
                .clone_into(&mut authorization.decision);
                Some(GuardBatch::Call(authorization))
            }
            _ => None,
        };
        let mut count = Count(0);
        if serde_json::to_writer(&mut count, &batch).is_err()
            || authorization
                .as_ref()
                .is_some_and(|record| serde_json::to_writer(&mut count, record).is_err())
        {
            return Some((receipt, RecordStatus::RecordingFailed));
        }
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        // A removed run cannot repopulate a cursor after its host's cleanup:
        // check ownership while holding the lock that orders queue insertion.
        if !is_current() {
            return Some((receipt, RecordStatus::RecordingFailed));
        }
        if matches!(batch, GuardBatch::ForgetHost(_)) {
            count.0 = 0;
        }
        if count.0 > MAX_PENDING_BYTES - pending.bytes {
            return Some((receipt, RecordStatus::RecordingBacklog));
        }
        pending.bytes += count.0;
        pending.queue.push_back(Job {
            batch,
            authorization,
            bytes: count.0,
            receipt,
            completion: completion.clone(),
        });
        if !pending.running {
            pending.running = true;
            drop(pending);
            tokio::spawn(Arc::clone(self).drain(Arc::clone(store)));
        }
        None
    }
    async fn drain(self: Arc<Self>, store: Arc<dyn GuardAudit>) {
        loop {
            let job = {
                let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
                let Some(job) = pending.queue.pop_front() else {
                    pending.running = false;
                    return;
                };
                job
            };
            let written = match store.append(job.batch).await {
                Ok(()) => match job.authorization {
                    Some(batch) => store.append(batch).await,
                    None => Ok(()),
                },
                Err(error) => Err(error),
            };
            let status = match written {
                Ok(()) => RecordStatus::Recorded,
                Err(_) => RecordStatus::RecordingFailed,
            };
            self.pending
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .bytes -= job.bytes;
            let _ = job.completion.send((job.receipt, status));
        }
    }
}

#[cfg(test)]
pub(super) struct MemoryAudit;
#[cfg(test)]
impl GuardAudit for MemoryAudit {
    fn append(&self, _: GuardBatch) -> BoxFuture<'_, Result<(), AuditError>> {
        Box::pin(async { Ok(()) })
    }
}
