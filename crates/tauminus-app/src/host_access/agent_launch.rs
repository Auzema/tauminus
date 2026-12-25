// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Opening a coding agent on a saved host, over a link that is open and
//! authorized already.

use std::time::Duration;

use tauminus_domain::{HostRef, SavedHost, SessionId};

use crate::connections::LiveKey;
use crate::held_host::{HostAgent, HostShells, NotKept};
use crate::ports::{AdmissionFence, AgentRuntimeError, HeldNote};

use super::{Arc, ExecRequest, Future, HostId, OpenClass, SshConnection, SshHosts, watch};

/// Launch data delivered outside the exec request for a host whose shell
/// caps its command line (cmd.exe on Windows, 8,191 characters).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlainStaging {
    /// Stages complete stdin until the PTY reads it or the host-side wait expires.
    /// The transport appends the byte `1` to complete input only.
    pub write: String,
    /// The launch payload sent on stdin.
    pub data: Vec<u8>,
}

/// Output kept from a staging command, which prints nothing when it works.
const STAGE_OUTPUT: usize = 4 * 1024;
/// A staging command that has not finished by then is given up.
const STAGE_TIMEOUT: Duration = Duration::from_secs(30);

/// Runs the write of `staging` under the agent's admission `fence`. Errors
/// name the failure and its exit status, never the data.
async fn stage_plain(
    channels: &super::ExecChannels,
    connection: &Arc<dyn SshConnection>,
    staging: &PlainStaging,
    fence: &AdmissionFence,
) -> Result<(), AgentRuntimeError> {
    let permits = channels
        .admit(OpenClass::Regular)
        .map_err(|error| AgentRuntimeError::Unavailable(error.to_string()))?;
    let mut request = ExecRequest::new(Vec::new()).limited(STAGE_OUTPUT, STAGE_TIMEOUT);
    request.stdin = Some(staging.data.clone());
    request.atomic_stdin = true;
    let output = super::run_admitted_exec(
        &channels.opens,
        permits,
        connection,
        &staging.write,
        &mut request,
        None,
        super::ExecReceipt {
            admission: Some(fence),
            ..super::ExecReceipt::default()
        },
    )
    .await
    .map_err(|error| {
        AgentRuntimeError::Failed(format!(
            "the agent's launch data could not be sent to the host: {error}"
        ))
    })?;
    match output.code {
        Some(0) => Ok(()),
        code => Err(AgentRuntimeError::Failed(format!(
            "the host could not save the agent's launch data (exit status {})",
            code.map_or_else(|| "unknown".to_owned(), |code| code.to_string())
        ))),
    }
}

/// What keeps an agent on its host, and what it is there.
#[derive(Debug, Clone, Copy)]
pub struct KeptAgent<'a> {
    pub shells: &'a HostShells,
    pub id: SessionId,
    pub note: &'a HeldNote,
    pub agent: &'a HostAgent,
}

/// Why no open link to a host could be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LiveLinkMiss {
    /// The host is this computer, not a saved host.
    NotSaved,
    /// The login or its authorization refused, with the reason.
    Refused(String),
    /// No connection to the host is open.
    NotConnected,
}

impl LiveLinkMiss {
    /// The miss as a command that needed the link reports it.
    pub(crate) fn into_reason(self) -> String {
        match self {
            Self::NotSaved => "This computer is not a saved host".to_owned(),
            Self::Refused(reason) => reason,
            Self::NotConnected => "not connected".to_owned(),
        }
    }
}

/// A link to a saved host that is open and authorized already, with what an
/// action on it is raced against: the host being disabled or its sign-in
/// changing.
pub(crate) struct AgentLink {
    pub(super) task_checkout: Option<crate::ports::TaskAgentPin>,
    pub(crate) host: HostId,
    pub(crate) connection: Arc<dyn SshConnection>,
    /// The host's admission epoch.
    pub(crate) mode: watch::Receiver<u64>,
    pub(crate) sign_in: Option<LiveKey>,
}

impl AgentLink {
    /// The host as its sessions name it, if the account is known.
    fn saved(&self) -> Option<SavedHost> {
        let key = self.sign_in.as_ref()?;
        Some(SavedHost {
            id: key.host.clone(),
            identity: key.identity.clone(),
            login: key.target.destination.clone(),
        })
    }

    pub(super) fn revoked(&self) -> impl Future<Output = ()> + use<> {
        let mut mode = self.mode.clone();
        async move {
            let _ = mode.changed().await;
        }
    }

    pub(super) async fn sign_in_changed(&self) {
        match &self.sign_in {
            Some(key) => key.sign_in_changed().await,
            None => std::future::pending().await,
        }
    }
}

impl SshHosts {
    /// The link an agent action uses: one that is open and authorized
    /// already. It never logs in and never prompts, so starting an agent
    /// cannot open a connection of its own.
    pub(super) async fn agent_link(&self, host: &HostRef) -> Result<AgentLink, AgentRuntimeError> {
        self.live_link(host).await.map_err(|miss| {
            AgentRuntimeError::Unavailable(match miss {
                LiveLinkMiss::NotSaved => "This computer is not a saved host".into(),
                LiveLinkMiss::Refused(reason) => reason,
                LiveLinkMiss::NotConnected => {
                    "the host is not connected: connect to it first".into()
                }
            })
        })
    }

    /// The open, authorized link to a saved host, without logging in or
    /// prompting. Each caller words a miss for what it was asked to do.
    pub(super) async fn live_link(&self, host: &HostRef) -> Result<AgentLink, LiveLinkMiss> {
        let HostRef::Saved(id) = host else {
            return Err(LiveLinkMiss::NotSaved);
        };
        let mode = self.connections.gate(id).mode.subscribe();
        let admitted = *mode.borrow();
        let key = self
            .logins
            .live_key(id)
            .await
            .map_err(LiveLinkMiss::Refused)?;
        let (key, live) = self
            .connections
            .authorized_saved_target_by(&key, admitted)
            .map_err(|e| LiveLinkMiss::Refused(e.to_string()))?
            .ok_or(LiveLinkMiss::NotConnected)?;
        Ok(AgentLink {
            task_checkout: None,
            host: id.clone(),
            connection: live.connection,
            mode,
            sign_in: Some(key),
        })
    }

    /// Resolve the lease first, then verify the lifetime captured under the host
    /// book lock. Any lease obtained after replacement fails this check. After
    /// it succeeds, all I/O uses this particular connection.
    pub(super) async fn launch_lease(
        &self,
        host: &HostRef,
        expected: Option<&crate::ports::AgentLink>,
    ) -> Result<AgentLink, AgentRuntimeError> {
        let mut lease = self.agent_link(host).await?;
        if expected.is_some_and(crate::ports::AgentLink::retired) {
            return Err(AgentRuntimeError::Unavailable(
                "the saved host link was removed".into(),
            ));
        }
        if let Some(pin) = expected.and_then(|link| link.1.as_ref()) {
            if pin.connection
                != Some(
                    self.exec_channels(&lease.host, &lease.connection)
                        .generation,
                )
            {
                return Err(AgentRuntimeError::Unavailable(
                    "The selected SSH connection changed.".into(),
                ));
            }
            lease.task_checkout = Some(pin.clone());
        }
        Ok(lease)
    }

    /// Opens one agent on the already-authorized saved login. The transport
    /// checks the fence at exec, after the PTY request, and owns no mux client.
    /// With `staging`, the launch data reaches the host first, on the stdin
    /// of a channel with no PTY, so `command` stays the same size whatever
    /// the agent's arguments. The host expires unread data independently.
    pub async fn open_plain_agent(
        &self,
        host: &HostRef,
        expected: Option<&crate::ports::AgentLink>,
        size: tauminus_domain::TerminalSize,
        command: &str,
        staging: Option<&PlainStaging>,
    ) -> Result<crate::ports::TerminalStream, AgentRuntimeError> {
        self.open_agent_kept(host, expected, size, (command, staging), None)
            .await
    }

    /// As [`open_plain_agent`](Self::open_plain_agent), in a holder on the
    /// host where one can be had, so that the agent goes on without the app.
    pub async fn open_agent_kept(
        &self,
        host: &HostRef,
        expected: Option<&crate::ports::AgentLink>,
        size: tauminus_domain::TerminalSize,
        (command, staging): (&str, Option<&PlainStaging>),
        kept: Option<KeptAgent<'_>>,
    ) -> Result<crate::ports::TerminalStream, AgentRuntimeError> {
        let link = self.launch_lease(host, expected).await?;
        let admission = self
            .agent_admission
            .get()
            .ok_or_else(|| AgentRuntimeError::Unavailable("host policy unavailable".into()))?;
        let fence = admission.admit(&link.host).await?;
        let channels = self.exec_channels(&link.host, &link.connection);
        let start = async {
            if let Some((kept, saved)) = kept.zip(link.saved()) {
                let own = Arc::clone(&link.connection);
                let opened = kept
                    .shells
                    .open_agent(kept.id, &saved, own, kept.agent, size, kept.note, &fence);
                match opened.await {
                    Ok(stream) => return Ok(stream),
                    Err(NotKept::Failed(error)) => {
                        return Err(AgentRuntimeError::Failed(error.to_string()));
                    }
                    Err(NotKept::Plain(why)) => {
                        tracing::info!(host = %saved.id, why, "this agent ends with the app");
                    }
                }
            }
            if let Some(staging) = staging {
                stage_plain(&channels, &link.connection, staging, &fence).await?;
            }
            link.connection
                .open_agent_pty(size, command, &fence)
                .await
                .map_err(|error| AgentRuntimeError::Failed(error.to_string()))
        };
        tokio::select! {
            biased;
            () = link.revoked() => Err(AgentRuntimeError::Unavailable("host disconnected".into())),
            () = link.sign_in_changed() => Err(AgentRuntimeError::Unavailable("saved host login changed".into())),
            opened = start => opened,
        }
    }
}
