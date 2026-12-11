// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Orchestration grant and worker spawn policy (spec 26-R4, 26-R5).
//!
//! Starting an agent run with orchestration enabled authorizes that parent
//! session to create task worktrees and spawn workers for one `(project, host)`
//! pair, including the project's configured setup commands. A worker stays on
//! its parent's host and project and never gains more rights than its parent.

pub mod request;

use thiserror::Error;

use crate::agent_launch::AgentMode;
use crate::project::{HostRef, ProjectId};
use crate::runtime::SessionKey;

/// Why an orchestration grant or request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum OrchestrationError {
    #[error("orchestration is not authorized for this parent session")]
    NotAuthorized,
    #[error("orchestration grant has ended or been revoked")]
    Revoked,
    #[error("worker must stay on the parent session's host")]
    CrossHostDenied,
    #[error("worker must stay on the parent session's project")]
    CrossProjectDenied,
    #[error("worker cannot be granted more rights than its parent session")]
    ModeExceedsParent,
    #[error("parent session host does not match orchestration host")]
    HostMismatch,
    #[error("orchestration requires a non-home project")]
    MissingProject,
}

/// One directory identifying the saved root and its Git administration at parent launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationDirectory {
    pub path: String,
    pub device: u64,
    pub inode: u64,
}

/// Pure authorization record for an agent run started with orchestration enabled (spec 26-R5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestrationGrant {
    pub parent_session: SessionKey,
    pub project_id: ProjectId,
    pub host_id: HostRef,
    /// Backend binding of the SSH route and account where the parent was launched.
    pub host_binding: Option<String>,
    pub root_directories: Vec<OrchestrationDirectory>,
    pub parent_mode: AgentMode,
    pub setup_commands: Vec<String>,
    active: bool,
}

impl OrchestrationGrant {
    /// Creates an active orchestration grant after validating invariants.
    pub fn new(
        parent_session: SessionKey,
        project_id: ProjectId,
        host_id: HostRef,
        parent_mode: AgentMode,
        setup_commands: Vec<String>,
    ) -> Result<Self, OrchestrationError> {
        if project_id.is_home() {
            return Err(OrchestrationError::MissingProject);
        }
        if parent_session.host != host_id {
            return Err(OrchestrationError::HostMismatch);
        }
        Ok(Self {
            parent_session,
            project_id,
            host_id,
            host_binding: None,
            root_directories: Vec::new(),
            parent_mode,
            setup_commands,
            active: true,
        })
    }

    /// Whether the grant is still active (not ended or revoked).
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Marks the grant ended/revoked so subsequent requests fail closed.
    pub const fn revoke(&mut self) {
        self.active = false;
    }

    /// Restricts the grant's parent mode to [`AgentMode::Supervised`] (for
    /// example when the host becomes guarded while the parent is running).
    pub const fn downgrade_to_supervised(&mut self) {
        self.parent_mode = AgentMode::Supervised;
    }

    /// Whether `command` is one of the project's configured setup commands
    /// authorized by this grant.
    pub fn authorizes_setup_command(&self, command: &str) -> bool {
        self.active && self.setup_commands.iter().any(|allowed| allowed == command)
    }
}

/// Request from an orchestrated parent session to spawn a worker agent (spec 26-R4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSpawnRequest {
    pub parent_session: SessionKey,
    pub project_id: ProjectId,
    pub host_id: HostRef,
    /// Explicit approval mode requested for the worker, or `None` to inherit `parent_mode`.
    pub requested_mode: Option<AgentMode>,
}

/// Approved worker spawn parameters resolved against the parent's grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedWorker {
    pub parent_session: SessionKey,
    pub project_id: ProjectId,
    pub host_id: HostRef,
    pub mode: AgentMode,
}

/// Request from an orchestrated parent session to create a task worktree (spec 26-R4, 26-R5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeCreateRequest {
    pub parent_session: SessionKey,
    pub project_id: ProjectId,
    pub host_id: HostRef,
    pub run_setup_commands: bool,
}

/// Approved worktree creation parameters resolved against the parent's grant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedWorktree {
    /// Effective SSH login and route admitted for the parent.
    pub host_binding: Option<String>,
    pub root_directories: Vec<OrchestrationDirectory>,
    pub parent_session: SessionKey,
    pub project_id: ProjectId,
    pub host_id: HostRef,
    pub setup_commands: Vec<String>,
}

/// Resolves the worker's effective [`AgentMode`], ensuring it never exceeds `parent_mode`.
pub const fn resolve_worker_mode(
    parent_mode: AgentMode,
    requested_mode: Option<AgentMode>,
) -> Result<AgentMode, OrchestrationError> {
    match (parent_mode, requested_mode) {
        (AgentMode::Supervised, Some(AgentMode::FullAccess)) => {
            Err(OrchestrationError::ModeExceedsParent)
        }
        (AgentMode::Supervised, Some(AgentMode::Supervised) | None) => Ok(AgentMode::Supervised),
        (AgentMode::FullAccess, Some(mode)) => Ok(mode),
        (AgentMode::FullAccess, None) => Ok(AgentMode::FullAccess),
    }
}

/// Authorizes a worker in the active parent's project, on its host, at its mode or lower.
pub fn authorize_worker_spawn(
    grant: &OrchestrationGrant,
    request: &WorkerSpawnRequest,
) -> Result<AuthorizedWorker, OrchestrationError> {
    verify_grant_scope(
        grant,
        &request.parent_session,
        &request.host_id,
        &request.project_id,
    )?;
    let mode = resolve_worker_mode(grant.parent_mode, request.requested_mode)?;
    Ok(AuthorizedWorker {
        parent_session: grant.parent_session.clone(),
        project_id: grant.project_id.clone(),
        host_id: grant.host_id.clone(),
        mode,
    })
}

/// Authorizes a task worktree creation against `grant`.
pub fn authorize_worktree_create(
    grant: &OrchestrationGrant,
    request: &WorktreeCreateRequest,
) -> Result<AuthorizedWorktree, OrchestrationError> {
    verify_grant_scope(
        grant,
        &request.parent_session,
        &request.host_id,
        &request.project_id,
    )?;
    let setup_commands = if request.run_setup_commands {
        grant.setup_commands.clone()
    } else {
        Vec::new()
    };
    Ok(AuthorizedWorktree {
        host_binding: grant.host_binding.clone(),
        root_directories: grant.root_directories.clone(),
        parent_session: grant.parent_session.clone(),
        project_id: grant.project_id.clone(),
        host_id: grant.host_id.clone(),
        setup_commands,
    })
}

fn verify_grant_scope(
    grant: &OrchestrationGrant,
    parent_session: &SessionKey,
    host_id: &HostRef,
    project_id: &ProjectId,
) -> Result<(), OrchestrationError> {
    if !grant.is_active() {
        return Err(OrchestrationError::Revoked);
    }
    if parent_session != &grant.parent_session {
        return Err(OrchestrationError::NotAuthorized);
    }
    if host_id != &grant.host_id {
        return Err(OrchestrationError::CrossHostDenied);
    }
    if project_id != &grant.project_id {
        return Err(OrchestrationError::CrossProjectDenied);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
