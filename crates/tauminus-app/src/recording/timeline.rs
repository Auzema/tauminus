// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Record only display markers for an observed native launch. The cast remains sealed
//! and the terminal-output path never sees tool input, command text, or a launch token.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use tauminus_domain::HostRef;
use tauminus_domain::agent_launch::LaunchToken;

use super::{MAX_BYTES, Recorder, Recordings, cast_marker, lock};
use crate::guard_broker::audit::{AuditError, GuardAudit, GuardBatch, GuardEventPhase};
use crate::ports::BoxFuture;

#[derive(Debug, PartialEq, Eq)]
pub struct RecordingAgent {
    pub host: HostRef,
    pub launch: LaunchToken,
}

#[derive(Debug)]
pub struct RecordingOrigin {
    pub project: Option<String>,
    pub session: Option<String>,
    pub agent: Option<RecordingAgent>,
}

pub(super) type GuardStream =
    dyn Fn(&HostRef, &LaunchToken) -> Option<tauminus_domain::SessionId> + Send + Sync;

impl Recordings {
    /// Resolve guard events against the same native attachment book as the terminal.
    pub fn bind_guard_stream(
        &self,
        find: impl Fn(&HostRef, &LaunchToken) -> Option<tauminus_domain::SessionId>
        + Send
        + Sync
        + 'static,
    ) {
        let _ = self.guard_stream.set(Box::new(find));
    }

    fn marker_target(
        &self,
        stream: tauminus_domain::SessionId,
        host: &HostRef,
        launch: &LaunchToken,
    ) -> Option<Arc<Recorder>> {
        let recorder = self.active().get(&stream).cloned()?;
        recorder
            .agent
            .as_ref()
            .is_some_and(|agent| &agent.host == host && &agent.launch == launch)
            .then_some(recorder)
    }

    fn guard_target(
        &self,
        host: &HostRef,
        launch: &LaunchToken,
        time_ms: u64,
    ) -> Option<Arc<Recorder>> {
        let stream = self.guard_stream.get()?(host, launch)?;
        let recorder = self.marker_target(stream, host, launch)?;
        let started = lock(&recorder.meta).started_ms;
        (i64::try_from(time_ms).ok()? >= started).then_some(recorder)
    }

    /// Live hook observations use the desktop monotonic clock. A host clock may be skewed.
    pub fn tool_observed(
        &self,
        stream: tauminus_domain::SessionId,
        host: &HostRef,
        launch: &LaunchToken,
        observed: std::time::Instant,
        name: &str,
    ) {
        let Some(recorder) = self.marker_target(stream, host, launch) else {
            return;
        };
        if observed < recorder.started {
            return;
        }
        let tool = if !name.is_empty()
            && name.len() <= 128
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            name
        } else {
            "Unknown"
        };
        recorder.marker(&format!("tauminus:tool:{tool}"));
    }
}

impl Recorder {
    fn marker(&self, label: &str) {
        let mut state = lock(&self.state);
        if state.queue.is_none() {
            return;
        }
        let line = cast_marker(self.elapsed_us(), label);
        let size = line.len() as u64;
        if self
            .written
            .fetch_add(size, Ordering::Relaxed)
            .saturating_add(size)
            > MAX_BYTES
        {
            self.truncated.store(true, Ordering::Relaxed);
            self.close(&mut state);
            return;
        }
        self.queue(&mut state, line);
    }
}

/// Publishes only a broker decision accepted by its durable audit. A pending write captures
/// its destination before waiting, so it cannot add an old event to a subsequent recording.
pub struct RecordedGuard {
    durable: Arc<dyn GuardAudit>,
    recordings: Weak<Recordings>,
}

impl std::fmt::Debug for RecordedGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordedGuard").finish_non_exhaustive()
    }
}

impl RecordedGuard {
    pub fn new(durable: Arc<dyn GuardAudit>, recordings: &Arc<Recordings>) -> Self {
        Self {
            durable,
            recordings: Arc::downgrade(recordings),
        }
    }
}

impl GuardAudit for RecordedGuard {
    fn append(&self, batch: GuardBatch) -> BoxFuture<'_, Result<(), AuditError>> {
        Box::pin(async move {
            let marker = (|| {
                let GuardBatch::Call(event) = &batch else {
                    return None;
                };
                let label = match (event.phase, event.decision.as_str()) {
                    (GuardEventPhase::Proposal, _) => "tauminus:shell-call",
                    (GuardEventPhase::Authorization, "authorized-allow") => {
                        "tauminus:guard-approved"
                    }
                    (GuardEventPhase::Authorization, "authorized-deny") => "tauminus:guard-denied",
                    _ => return None,
                };
                let host =
                    HostRef::Saved(tauminus_domain::HostId::parse(event.host.as_str()).ok()?);
                let token = LaunchToken::parse(event.agent.as_deref()?).ok()?;
                let service = self.recordings.upgrade()?;
                let target = service.guard_target(&host, &token, event.time_ms)?;
                Some((service, target, host, token, event.time_ms, label))
            })();
            self.durable.append(batch).await?;
            if let Some((service, target, host, token, time_ms, label)) = marker
                && service
                    .guard_target(&host, &token, time_ms)
                    .is_some_and(|current| Arc::ptr_eq(&target, &current))
            {
                target.marker(label);
            }
            Ok(())
        })
    }
}
