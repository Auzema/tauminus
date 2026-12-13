// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt::Write as _;
use std::sync::Arc;

use tauminus_app::agents::{AgentError, ReviewedParentLaunch, StartRequest};
use tauminus_app::ports::{AgentInventory, BoxFuture, CheckedAgentCheckout};
use tauminus_app::{OrchestrationCheckout, Projects};
use tauminus_domain::agent_launch::AgentMode;
use tauminus_domain::{HostRef, OrchestrationError, ProjectId};
use tauri::Manager as _;

use super::{AgentsState, resolved_host_mode};
use crate::ipc::{CommandError, ErrorCode};

pub(crate) enum AgentConsentPrompt {
    FullAccess(String),
    Orchestration(String),
}

/// Only the native dialog can approve launch privileges.
pub(crate) trait AgentConsent: Send + Sync + 'static {
    fn approve(&self, prompt: AgentConsentPrompt) -> BoxFuture<'_, bool>;
}

pub(super) struct DenyAgentConsent;

impl AgentConsent for DenyAgentConsent {
    fn approve(&self, _: AgentConsentPrompt) -> BoxFuture<'_, bool> {
        Box::pin(async { false })
    }
}

pub(crate) struct DialogAgentConsent<R: tauri::Runtime>(pub(crate) tauri::AppHandle<R>);

impl<R: tauri::Runtime> AgentConsent for DialogAgentConsent<R> {
    fn approve(&self, prompt: AgentConsentPrompt) -> BoxFuture<'_, bool> {
        use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

        let (title, action, message) = match prompt {
            AgentConsentPrompt::FullAccess(host) => (
                "Allow full access",
                "Allow",
                format!(
                    "Allow agents on \u{201c}{host}\u{201d} to run in full access without asking for approval? Codex also disables its sandbox. Antigravity skips tool approvals and runs without the Studio sandbox flag."
                ),
            ),
            AgentConsentPrompt::Orchestration(message) => {
                ("Allow orchestration", "Allow this run", message)
            }
        };
        let app = self.0.clone();
        Box::pin(async move {
            tauri::async_runtime::spawn_blocking(move || {
                app.dialog()
                    .message(message)
                    .title(title)
                    .kind(MessageDialogKind::Warning)
                    .buttons(MessageDialogButtons::OkCancelCustom(
                        action.into(),
                        "Cancel".into(),
                    ))
                    .blocking_show()
            })
            .await
            .unwrap_or(false)
        })
    }
}

async fn host_for_review<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    host: &HostRef,
    binding: Option<&str>,
) -> Result<String, CommandError> {
    let HostRef::Saved(id) = host else {
        return Ok("This computer".to_owned());
    };
    let logins = app.state::<crate::projects::ProjectLogins>();
    let target = logins
        .0
        .as_ref()
        .ok_or_else(|| {
            CommandError::new(ErrorCode::NotAllowed, "The saved SSH login is unavailable.")
        })?
        .reviewed_agent_target(host, binding)
        .await
        .map_err(AgentError::Runtime)?;
    let hosts = app.state::<crate::hosts::Hosts>();
    let book = hosts.book()?.reading().await;
    let saved = book
        .host(id)
        .ok_or_else(|| CommandError::new(ErrorCode::NotFound, "The saved host was removed."))?;
    let mut description = format!("{} ({})", saved.label.as_str(), target.destination);
    for hop in target.jumps {
        write!(description, " via {hop}").expect("writing a String cannot fail");
    }
    Ok(description)
}

pub(super) async fn parent_launch<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    request: &StartRequest,
) -> Result<ReviewedParentLaunch, CommandError> {
    use tauminus_agents::launch::{full_access_args, supervised_args};
    use tauminus_domain::agent_launch::validate_arg_list;
    let mode_args = match request.mode {
        AgentMode::Supervised => supervised_args(request.cli),
        AgentMode::FullAccess => full_access_args(request.cli),
    };
    if mode_args.is_empty() || request.executable.is_some() {
        return Err(CommandError::new(
            ErrorCode::NotAllowed,
            "Choose an installed agent with an enforceable launch mode for orchestration.",
        ));
    }
    validate_arg_list(&request.args)
        .map_err(|err| CommandError::new(ErrorCode::InvalidArgument, err.to_string()))?;
    let inventory = app.try_state::<Arc<dyn AgentInventory>>().ok_or_else(|| {
        CommandError::new(ErrorCode::NotAllowed, "The agent inventory is unavailable.")
    })?;
    let agent = inventory
        .find(&request.host, request.cli)
        .await
        .map_err(|err| CommandError::new(ErrorCode::NotAllowed, err.to_string()))?
        .filter(|agent| {
            tauminus_domain::HostPath::parse(tauminus_domain::OsFamily::Posix, &agent.executable)
                .is_ok_and(|path| path.file_name().is_some() && path.as_str() == agent.executable)
        })
        .ok_or_else(|| {
            CommandError::new(
                ErrorCode::NotAllowed,
                "Check the agent executable on this host.",
            )
        })?;
    Ok(ReviewedParentLaunch {
        cli: request.cli,
        mode: request.mode,
        agent,
        args: request.args.clone(),
    })
}

fn parent_question(
    host: &str,
    project: &ProjectId,
    checkout: &OrchestrationCheckout,
    launch: &ReviewedParentLaunch,
) -> Result<String, CommandError> {
    let mode = match launch.mode {
        AgentMode::Supervised => "Supervised",
        AgentMode::FullAccess => "Full access",
    };
    let mut message = format!(
        "Allow this {} run to start workers and create worktrees?\n\nHost: {host:?}\nProject: {:?} ({:?})\nCheckout: {:?}\nExecutable: {:?}\nArguments: {:?}\nLaunch mode: {mode}\n\nSetup commands allowed in new worktrees:",
        launch.cli.name(),
        checkout.project_name(),
        project.as_str(),
        checkout.path.as_str(),
        launch.agent.executable,
        launch.args,
    );
    if checkout.policy.setup_commands.is_empty() {
        message.push_str("\nNone");
    }
    for command in &checkout.policy.setup_commands {
        let argv: Vec<String> = serde_json::from_str(command).map_err(|_| {
            crate::projects::worktree_error(tauminus_app::TaskWorktreeError::OrchestrationPolicy)
        })?;
        // Debug quotes each argument and escapes controls, including directional overrides.
        write!(message, "\n{argv:?}").expect("writing a String cannot fail");
    }
    // The complete review must fit in a native message. Never approve a clipped argument.
    if message.len() > 2048 {
        return Err(CommandError::new(
            ErrorCode::LimitReached,
            "The orchestration details are too long to review in full. Shorten the launch arguments, setup commands or checkout path.",
        ));
    }
    Ok(message)
}

pub(super) async fn approve_parent<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    agents: &AgentsState,
    projects: &Projects,
    request: &mut StartRequest,
    store: Option<&Arc<dyn tauminus_app::state::StateStore>>,
) -> Result<CheckedAgentCheckout, CommandError> {
    let id = request.project.as_ref().ok_or(AgentError::Orchestration(
        OrchestrationError::MissingProject,
    ))?;
    let launch = parent_launch(app, request).await?;
    let mut checkout = projects
        .orchestration_checkout(id, &request.host, request.folder.as_deref())
        .await
        .map_err(crate::projects::worktree_error)?;
    let host = host_for_review(app, &request.host, checkout.policy.host_binding.as_deref()).await?;
    let question = parent_question(&host, id, &checkout, &launch)?;
    if !agents
        .consent
        .approve(AgentConsentPrompt::Orchestration(question))
        .await
    {
        return Err(CommandError::new(
            ErrorCode::Cancelled,
            "Orchestration was not approved for this run.",
        ));
    }
    let checked = projects
        .recheck_reviewed_checkout(&mut checkout)
        .await
        .map_err(crate::projects::worktree_error)?;
    if resolved_host_mode(store, &request.host).await != request.mode {
        return Err(CommandError::new(
            ErrorCode::NotAllowed,
            "The launch mode changed during confirmation. Review the run again.",
        ));
    }
    request.folder = Some(checkout.path.as_str().to_owned());
    checkout.policy.reviewed_launch = Some(launch);
    request.orchestration = Some(checkout.policy);
    Ok(checked)
}
