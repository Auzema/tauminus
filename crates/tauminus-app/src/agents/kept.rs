// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Agents whose terminal went on while the app was away (ADR 0053).

use std::sync::Arc;

use tauminus_domain::agent_launch::{AgentCli, AgentMode, LaunchToken};
use tauminus_domain::{AgentRef, HostRef, ProjectId, SessionId, TerminalSize};

use super::{AgentError, AgentSessions, StreamHandle};
use crate::ports::{HeldAgent, ScreenModel, StreamFollower};
use crate::session::SessionManager;

impl HeldAgent {
    /// What to keep of an agent that starts now.
    pub fn new(
        token: &LaunchToken,
        cli: AgentCli,
        mode: Option<AgentMode>,
        project: Option<&ProjectId>,
        conversation: Option<&AgentRef>,
    ) -> Self {
        Self {
            token: token.as_str().to_owned(),
            cli: cli.id().to_owned(),
            mode: mode.map(|mode| mode.id().to_owned()),
            project: project.map(|id| id.as_str().to_owned()),
            conversation: conversation.map(|id| id.as_str().to_owned()),
        }
    }
}

/// An agent that is in the list again, and waits for its stream.
pub(crate) struct Returning {
    slot: super::AttachSlot,
    handle: Arc<StreamHandle>,
    pub(crate) follower: Arc<dyn StreamFollower>,
}

impl AgentSessions {
    /// Lists an agent from before this run of the app. What it does now is
    /// unknown until it says or shows something.
    ///
    /// # Errors
    /// [`AgentError::NotFound`] for one this version cannot read, and as for
    /// a new one.
    pub(crate) fn returning(
        self: &Arc<Self>,
        agent: &HeldAgent,
        host: &HostRef,
    ) -> Result<Returning, AgentError> {
        let token = LaunchToken::parse(&agent.token).map_err(|_| AgentError::NotFound)?;
        let cli = AgentCli::from_id(&agent.cli).ok_or(AgentError::NotFound)?;
        let (key, slot) = self.reserve_plain(host, &token)?;
        let project = agent.project.as_deref();
        let conversation = agent.conversation.as_deref();
        self.record(
            key,
            token,
            cli,
            super::AgentState::discovered,
            agent.mode.as_deref().and_then(AgentMode::from_id),
            project.and_then(|id| ProjectId::parse(id).ok()),
            conversation.and_then(|id| AgentRef::parse(id).ok()),
        )?;
        let (follower, handle) = self.follow();
        Ok(Returning {
            slot,
            handle,
            follower,
        })
    }

    /// Its stream runs as session `id`. An agent that cannot be followed
    /// stays an ordinary terminal.
    pub(crate) fn returned(
        self: &Arc<Self>,
        returning: Returning,
        id: SessionId,
        screens: &dyn ScreenModel,
        size: TerminalSize,
        sessions: &SessionManager,
    ) {
        let key = returning.slot.key.clone();
        let _ = returning.handle.set(id);
        let started = self.stream_started(returning.slot, id, &returning.handle, screens, size);
        if let Err(error) = started {
            let _ = self.remove(&key);
            let running = sessions
                .list()
                .iter()
                .any(|one| one.id == id && one.end.is_none());
            tracing::warn!(%id, %error, running, "a kept agent is not in the list");
        }
    }
}
