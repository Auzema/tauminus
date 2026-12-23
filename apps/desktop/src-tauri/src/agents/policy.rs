// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Only this native path can mint a device-local grant.
use super::{AgentsState, StartRequest, found_agent};
use crate::ipc::{CommandError, ErrorCode};
use crate::preflight::PreflightState;
use serde::{Deserialize, Serialize};
use specta::Type;
use std::collections::BTreeMap;
use std::sync::Arc;
use tauminus_agents::launch::{YoloBlocker, yolo_args, yolo_blocker};
use tauminus_app::ports::FoundAgent;
use tauminus_app::state::StateStore;
use tauminus_domain::HostRef;
use tauminus_domain::OsFamily;
use tauminus_domain::agent_inventory::same_path;
use tauminus_domain::agent_launch::{AgentCli, AgentMode};
use tauminus_domain::preflight::{CheckStatus, HostInventory};
use tauri::State;

const KEY: &str = "agents.yolo.local.v1";

#[derive(Default, Serialize, Deserialize)]
struct Policy {
    revision: u32,
    enabled: bool,
    selected: Vec<(String, String, Option<String>)>,
    /// The file each selected tool's path led to when it was granted, by
    /// id (#1042 W7). A shim retargeted at the same path and version no
    /// longer matches. A policy saved before this field grants nothing
    /// until it is reviewed again.
    #[serde(default)]
    targets: BTreeMap<String, String>,
}

#[derive(Serialize, Type, PartialEq)]
pub(crate) struct YoloPolicyView {
    revision: u32,
    enabled: bool,
    selected: Vec<String>,
    available: Vec<YoloToolView>,
    /// Tools the scan found that YOLO cannot include, each with why.
    excluded: Vec<YoloExcludedView>,
}

#[derive(Serialize, Type, PartialEq)]
struct YoloExcludedView {
    id: String,
    name: String,
    version: Option<String>,
    reason: YoloExclusionView,
}

/// Why a found tool is not offered YOLO (#1040).
#[derive(Serialize, Type, PartialEq, Clone, Copy)]
#[serde(rename_all = "camelCase")]
enum YoloExclusionView {
    /// The CLI has no mode that skips approvals.
    NoApprovalMode,
    /// The install reported no release number Tauminus can read.
    UnknownVersion,
    /// A release Tauminus has not verified for YOLO yet.
    UnverifiedVersion,
    /// The scan could not read which file its path leads to, so a grant
    /// could not tell when a shim starts leading elsewhere (#1042 W7).
    UnknownTarget,
}

impl From<YoloBlocker> for YoloExclusionView {
    fn from(blocker: YoloBlocker) -> Self {
        match blocker {
            YoloBlocker::NoApprovalMode => Self::NoApprovalMode,
            YoloBlocker::UnknownVersion => Self::UnknownVersion,
            YoloBlocker::UnverifiedVersion => Self::UnverifiedVersion,
        }
    }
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

/// The install the scan found for `cli`, with what keeps it from YOLO.
fn found(inventory: &HostInventory, cli: AgentCli) -> Option<(FoundAgent, Option<YoloBlocker>)> {
    let probe = inventory.probe(cli.command()?)?;
    if probe.status != CheckStatus::Found {
        return None;
    }
    let found = found_agent(inventory, cli).ok().flatten()?;
    let blocker = yolo_blocker(cli, &found);
    Some((found, blocker))
}

pub(super) fn verified(inventory: &HostInventory, cli: AgentCli) -> Option<FoundAgent> {
    found(inventory, cli).and_then(|(found, blocker)| blocker.is_none().then_some(found))
}

/// The file `found`'s path leads to, by the agent scan of `inventory`:
/// the shim or link target, the program itself otherwise. `None` when the
/// scan did not read one: such a tool is never granted.
pub(super) fn target(inventory: &HostInventory, found: &FoundAgent) -> Option<String> {
    let family = if cfg!(windows) {
        OsFamily::Windows
    } else {
        OsFamily::Posix
    };
    let same = |path: &str| same_path(path, &found.executable, family);
    inventory
        .agents
        .as_ref()?
        .installs
        .iter()
        .find(|install| install.paths.iter().any(|path| same(path)))?
        .target
        .clone()
}

pub(super) async fn granted(
    store: &Arc<dyn StateStore>,
    cli: AgentCli,
    found: &FoundAgent,
    target: Option<&str>,
) -> bool {
    read(store).await.is_ok_and(|(_, p)| {
        p.enabled
            && p.selected.contains(&(
                cli.id().to_owned(),
                found.executable.clone(),
                found.version.clone(),
            ))
            && target
                .is_some_and(|target| p.targets.get(cli.id()).map(String::as_str) == Some(target))
    })
}

pub(super) async fn interactive_mode(
    store: Option<&Arc<dyn StateStore>>,
    request: &StartRequest,
) -> AgentMode {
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
    Ok(snapshot(preflight, p).await?.0)
}

/// The view, and the target of each available tool by id. A grant binds
/// both, so a confirmation is refused when either moved while it was open.
async fn snapshot(
    preflight: &PreflightState,
    p: &Policy,
) -> Result<(YoloPolicyView, BTreeMap<String, String>), CommandError> {
    let (book, _) = preflight.0.as_ref().ok_or_else(stale)?;
    let inventory = book
        .inventory_get(&HostRef::Local)
        .await
        .map_err(|error| failed(&error))?;
    let mut available = Vec::new();
    let mut excluded = Vec::new();
    let mut targets = BTreeMap::new();
    for cli in AgentCli::ALL {
        let Some((found, blocker)) = found(&inventory, cli) else {
            continue;
        };
        let reason = match (blocker, target(&inventory, &found)) {
            (None, Some(target)) => {
                targets.insert(cli.id().to_owned(), target);
                available.push(YoloToolView {
                    id: cli.id().into(),
                    path: found.executable,
                    version: found.version,
                    flags: yolo_args(cli).iter().copied().map(String::from).collect(),
                });
                continue;
            }
            (Some(blocker), _) => blocker.into(),
            (None, None) => YoloExclusionView::UnknownTarget,
        };
        excluded.push(YoloExcludedView {
            id: cli.id().into(),
            name: cli.name().into(),
            version: found.version,
            reason,
        });
    }
    let view = YoloPolicyView {
        revision: p.revision,
        enabled: p.enabled,
        selected: p
            .selected
            .iter()
            .filter(|(id, path, version)| {
                !p.enabled
                    || available.iter().any(|tool| {
                        &tool.id == id
                            && &tool.path == path
                            && &tool.version == version
                            && p.targets.get(id) == targets.get(id)
                    })
            })
            .map(|(id, _, _)| id.clone())
            .collect(),
        available,
        excluded,
    };
    Ok((view, targets))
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
        let (current, targets) = snapshot(&preflight, &policy).await?;
        let mut next = Vec::new();
        let mut bound = BTreeMap::new();
        let mut names = Vec::new();
        for tool in &current.available {
            if selected.contains(&tool.id) {
                next.push((tool.id.clone(), tool.path.clone(), tool.version.clone()));
                bound.insert(
                    tool.id.clone(),
                    targets.get(&tool.id).cloned().ok_or_else(stale)?,
                );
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
            if !agents.consent.approve(message).await {
                return Err(CommandError::new(
                    ErrorCode::Cancelled,
                    "YOLO was not confirmed.",
                ));
            }
            // The confirmation was for these paths, versions and targets.
            if (current, targets) != snapshot(&preflight, &policy).await? {
                return Err(stale());
            }
        }
        policy.selected = next;
        policy.targets = bound;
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
            excluded: Vec::new(),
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
