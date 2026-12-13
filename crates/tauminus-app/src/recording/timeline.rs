// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Record only display markers for an observed native launch. The cast remains sealed
//! and the terminal-output path never sees tool input, command text, or a launch token.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use tauminus_domain::HostRef;
use tauminus_domain::agent_launch::LaunchToken;

use super::{MAX_BYTES, Recorder, Recordings, cast_marker, lock};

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

impl Recordings {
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
