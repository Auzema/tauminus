// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a host has of the agent CLIs, checked on the user's action.
//!
//! A check runs over a link that is already open and changes nothing on the host.

pub mod dependencies;
mod facts;
#[cfg(test)]
mod tests;

use crate::ports::{BoxFuture, Clock, HostExec};
use crate::preflight::Preflight;
use facts::HostFacts;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauminus_domain::host_install::{Binding, Refusal};
use tauminus_domain::{HostRef, OsFamily};

/// The read-only probe of the host.
const FACTS_TIMEOUT: Duration = Duration::from_secs(15);

/// A live link to a host, taken for one explicit action. It never logs in and never prompts.
#[derive(Clone)]
pub struct InstallLease {
    pub exec: Arc<dyn HostExec>,
    pub family: OsFamily,
    /// The binding of the login the link was made for; `None` for This computer.
    pub binding: Binding,
}

impl std::fmt::Debug for InstallLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstallLease")
            .field("family", &self.family)
            .finish_non_exhaustive()
    }
}

pub trait InstallLeases: Send + Sync + 'static {
    /// `NoLiveLink` when the host is not Connected.
    fn lease<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<InstallLease, Refusal>>;
}

pub struct HostInstalls {
    /// Where a check reads the newest agent CLI releases; none in tests that do not ask.
    releases: Option<Arc<dyn crate::ports::ReleaseRegistry>>,
    leases: Arc<dyn InstallLeases>,
    preflight: Arc<Preflight>,
    clock: Arc<dyn Clock>,
    checking: dependencies::Checking,
}

impl std::fmt::Debug for HostInstalls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostInstalls").finish_non_exhaustive()
    }
}

/// A fresh word that frames one read: 32 hex digits from the process's random hash seeds.
fn frame_token() -> String {
    use std::hash::{BuildHasher, RandomState};
    let half = || RandomState::new().hash_one(0);
    format!("{:016x}{:016x}", half(), half())
}

impl HostInstalls {
    pub fn new(
        leases: Arc<dyn InstallLeases>,
        preflight: Arc<Preflight>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            releases: None,
            leases,
            preflight,
            clock,
            checking: Mutex::default(),
        }
    }

    #[must_use]
    pub fn with_release_registry(
        mut self,
        releases: Arc<dyn crate::ports::ReleaseRegistry>,
    ) -> Self {
        self.releases = Some(releases);
        self
    }

    /// What the host said about its agent CLIs, or `None` when it could not be read.
    async fn read_facts(&self, host: &HostRef, lease: &InstallLease) -> Option<HostFacts> {
        // The lease puts the script on the wire as one plain word, as for a preflight.
        let token = frame_token();
        let mut probe = facts::probe_request(&token);
        probe.timeout = FACTS_TIMEOUT;
        let output = tokio::time::timeout(FACTS_TIMEOUT, lease.exec.run(host, probe))
            .await
            .ok()?
            .ok()?;
        if output.truncated
            || output.stopped_at_cap
            || output.post_pin_error.is_some()
            || output.code != Some(0)
        {
            return None;
        }
        facts::parse(&output.stdout, &token)
    }
}

/// The request of the read-only probe of the host.
#[cfg(test)]
pub(crate) fn facts_request() -> crate::ports::ExecRequest {
    crate::ports::ExecRequest::new(vec![
        "sh".to_owned(),
        "-c".to_owned(),
        facts::script(),
        "tauminus".to_owned(),
        "t0".to_owned(),
    ])
}
