// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Only this native path can mint a device-local grant.
use super::{AgentConsentPrompt, AgentsState, StartRequest, found_agent};
use crate::ipc::{CommandError, ErrorCode};
use crate::preflight::PreflightState;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::sync::Arc;
use tauminus_agents::launch::{supports_yolo, yolo_args};
use tauminus_app::ports::FoundAgent;
use tauminus_app::state::StateStore;
use tauminus_domain::HostRef;
use tauminus_domain::agent_launch::{AgentCli, AgentMode};
use tauminus_domain::preflight::{CheckStatus, HostInventory};
use tauri::State;

const KEY: &str = "agents.yolo.local.v1";

#[derive(Default, Serialize, Deserialize)]
struct Policy {
    revision: u32,
    enabled: bool,
    selected: Vec<(String, String, Option<String>)>,
}

#[derive(Serialize, Type, PartialEq)]
pub(crate) struct YoloPolicyView {
    revision: u32,
    enabled: bool,
    selected: Vec<String>,
    available: Vec<YoloToolView>,
}

#[derive(Serialize, Type, PartialEq)]
struct YoloToolView {
    id: String,
    path: String,
    version: Option<String>,
    flags: Vec<String>,
}

fn failed(error: &(impl ToString + ?Sized)) -> CommandError {
    CommandError::new(ErrorCode::StoreFailed, error.to_string())
}
fn stale() -> CommandError {
    CommandError::new(
        ErrorCode::NotAllowed,
        "Agent installations or YOLO settings changed. Rescan and review again.",
    )
}

async fn read(store: &Arc<dyn StateStore>) -> Result<(Option<String>, Policy), CommandError> {
    let raw = store
        .setting(KEY.into())
        .await
        .map_err(|error| failed(&error))?;
    let value = raw
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(|error| failed(&error))?
        .unwrap_or_default();
    Ok((raw, value))
}

pub(super) fn verified(inventory: &HostInventory, cli: AgentCli) -> Option<FoundAgent> {
    let probe = inventory.probe(cli.command()?)?;
    if probe.status != CheckStatus::Found {
        return None;
    }
    found_agent(inventory, cli)
        .ok()
        .flatten()
        .filter(|found| supports_yolo(cli, found))
}

pub(super) async fn granted(
    store: &Arc<dyn StateStore>,
    cli: AgentCli,
    found: &FoundAgent,
) -> bool {
    read(store).await.is_ok_and(|(_, p)| {
        p.enabled
            && p.selected.contains(&(
                cli.id().to_owned(),
                found.executable.clone(),
                found.version.clone(),
            ))
    })
}

pub(super) async fn interactive_mode(
    store: Option<&Arc<dyn StateStore>>,
    request: &StartRequest,
) -> AgentMode {
    if request.orchestration.is_some() {
        return AgentMode::Required;
    }
    if request.host != HostRef::Local
        || request.executable.is_some()
        || request.args.iter().any(|arg| {
            matches!(
                arg.split('=').next(),
                Some("resume" | "--resume" | "-r" | "--continue" | "-c")
            )
        })
    {
        return AgentMode::Normal;
    }
    if let Some(store) = store
        && let Ok((_, policy)) = read(store).await
        && policy.enabled
        && policy
            .selected
            .iter()
            .any(|(id, _, _)| id == request.cli.id())
    {
        return AgentMode::Yolo;
    }
    AgentMode::Normal
}

fn store(agents: &AgentsState) -> Result<&Arc<dyn StateStore>, CommandError> {
    agents
        .state_store
        .as_ref()
        .ok_or_else(|| failed("The settings store is unavailable."))
}

async fn view(preflight: &PreflightState, p: &Policy) -> Result<YoloPolicyView, CommandError> {
    let (book, _) = preflight.0.as_ref().ok_or_else(stale)?;
    let inventory = book
        .inventory_get(&HostRef::Local)
        .await
        .map_err(|error| failed(&error))?;
    let available: Vec<_> = AgentCli::ALL
        .into_iter()
        .filter_map(|cli| {
            let found = verified(&inventory, cli)?;
            Some(YoloToolView {
                id: cli.id().into(),
                path: found.executable,
                version: found.version,
                flags: yolo_args(cli).iter().copied().map(String::from).collect(),
            })
        })
        .collect();
    Ok(YoloPolicyView {
        revision: p.revision,
        enabled: p.enabled,
        selected: p
            .selected
            .iter()
            .filter(|(id, path, version)| {
                !p.enabled
                    || available.iter().any(|tool| {
                        &tool.id == id && &tool.path == path && &tool.version == version
                    })
            })
            .map(|(id, _, _)| id.clone())
            .collect(),
        available,
    })
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_host_mode(
    agents: State<'_, AgentsState>,
    preflight: State<'_, PreflightState>,
) -> Result<YoloPolicyView, CommandError> {
    view(&preflight, &read(store(&agents)?).await?.1).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_set_host_mode(
    agents: State<'_, AgentsState>,
    preflight: State<'_, PreflightState>,
    revision: u32,
    enabled: bool,
    selected: Vec<String>,
) -> Result<YoloPolicyView, CommandError> {
    let store = store(&agents)?;
    let (before, mut policy) = read(store).await?;
    if policy.revision != revision {
        return Err(stale());
    }
    if enabled {
        let current = view(&preflight, &policy).await?;
        let mut next = Vec::new();
        let mut names = Vec::new();
        for tool in &current.available {
            if selected.contains(&tool.id) {
                next.push((tool.id.clone(), tool.path.clone(), tool.version.clone()));
                if !current.enabled || !current.selected.contains(&tool.id) {
                    names.push(AgentCli::from_id(&tool.id).ok_or_else(stale)?.name());
                }
            }
        }
        if next.is_empty() || next.len() != selected.len() {
            return Err(stale());
        }
        if !names.is_empty() {
            let mut message = format!(
                "Grant YOLO on this computer to {}? New local processes may run tools without approval.",
                names.join(", ")
            );
            if names.contains(&"Codex") {
                message.push_str(" Codex bypasses approvals AND sandboxing. Use only inside an isolated environment.");
            }
            if !agents
                .consent
                .approve(AgentConsentPrompt::Yolo(message))
                .await
            {
                return Err(CommandError::new(
                    ErrorCode::Cancelled,
                    "YOLO was not confirmed.",
                ));
            }
            if current != view(&preflight, &policy).await? {
                return Err(stale());
            }
        }
        policy.selected = next;
    }
    policy.enabled = enabled;
    policy.revision = policy.revision.checked_add(1).ok_or_else(stale)?;
    // Revocation must work even while the inventory is unavailable.
    let result = match view(&preflight, &policy).await {
        Ok(value) => value,
        Err(_) if !enabled => YoloPolicyView {
            revision: policy.revision,
            enabled,
            selected: policy.selected.iter().map(|item| item.0.clone()).collect(),
            available: Vec::new(),
        },
        Err(error) => return Err(error),
    };
    if !store
        .swap_setting(
            KEY.into(),
            before,
            serde_json::to_string(&policy).map_err(|error| failed(&error))?,
        )
        .await
        .map_err(|error| failed(&error))?
    {
        return Err(stale());
    }
    Ok(result)
}
