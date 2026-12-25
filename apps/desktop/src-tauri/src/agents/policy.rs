// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Only this native path can mint a device-local grant.
use super::program::{self, Program};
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
    /// What a launch of each selected tool starts and the stamps of its
    /// files when it was granted, by id (#1144). A file replaced or rewritten
    /// at the same path no longer matches. A policy saved before this field,
    /// with stamps of another form in `stamps`, grants nothing until it is
    /// reviewed again.
    #[serde(default)]
    programs: BTreeMap<String, Program>,
}

impl Policy {
    /// What the grant of `id` binds besides its path and version.
    fn binding(&self, id: &str) -> Option<Binding> {
        Some(Binding {
            target: self.targets.get(id)?.clone(),
            program: self.programs.get(id)?.clone(),
        })
    }
}

/// What a grant binds besides the tool's path and version, and what a
/// launch must find again: the file the scan read that very path leads to,
/// and the program that gets the flags, with the stamps of every file on the
/// way to it (#1042 W7, #1136, #1144).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Binding {
    target: String,
    program: Program,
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
    /// could not tell when a shim starts leading elsewhere (#1042 W7), or
    /// the program that file starts could not be found and read (#1144).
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

/// The file `found`'s own path leads to, by the agent scan of `inventory`:
/// the shim or link target, the program itself otherwise. Never the target
/// of another entry of the same install (#1136). `None` when the scan did
/// not read one: such a tool is never granted.
pub(super) fn target(inventory: &HostInventory, found: &FoundAgent) -> Option<String> {
    let family = if cfg!(windows) {
        OsFamily::Windows
    } else {
        OsFamily::Posix
    };
    inventory
        .agents
        .as_ref()?
        .installs
        .iter()
        .find_map(|install| install.target_of(&found.executable, family))
        .map(str::to_owned)
}

/// What a grant of `found` would bind now: the target the scan in
/// `inventory` read for its path, and the program they start as its files are
/// now. `None` when any of them cannot be read: such a tool is never
/// granted.
pub(super) async fn binding(
    inventory: &HostInventory,
    cli: AgentCli,
    found: &FoundAgent,
) -> Option<Binding> {
    let target = target(inventory, found)?;
    let (entry, file) = (found.executable.clone(), target.clone());
    let program =
        tauri::async_runtime::spawn_blocking(move || program::resolve(cli, &entry, &file))
            .await
            .ok()??;
    Some(Binding { target, program })
}

pub(super) async fn granted(
    store: &Arc<dyn StateStore>,
    cli: AgentCli,
    found: &FoundAgent,
    binding: Option<&Binding>,
) -> bool {
    read(store).await.is_ok_and(|(_, p)| {
        p.enabled
            && p.selected.contains(&(
                cli.id().to_owned(),
                found.executable.clone(),
                found.version.clone(),
            ))
            && binding.is_some_and(|binding| p.binding(cli.id()).as_ref() == Some(binding))
    })
}

/// A YOLO grant as the policy holds it, to check once more on the thread
/// that spawns the launch, right before the spawn (#1136).
pub(super) struct Pinned {
    path: String,
    binding: Binding,
}

impl Pinned {
    /// A grant of `program` for the tool's `path`, with no policy behind it.
    #[cfg(all(test, windows))]
    pub(super) fn of(path: &str, program: Program) -> Self {
        Self {
            path: path.to_owned(),
            binding: Binding {
                target: path.to_owned(),
                program,
            },
        }
    }

    /// The tool's path the grant is for: the launch's executable.
    pub(super) fn path(&self) -> &str {
        &self.path
    }

    /// The program the launch starts in place of that path.
    pub(super) fn program(&self) -> &Program {
        &self.binding.program
    }

    /// The environment that program expects from the script it replaces.
    pub(super) fn env(&self) -> Vec<(&'static str, String)> {
        program::env(&self.binding.program)
    }
}

/// The current YOLO grant of `cli`, or `None` when there is none.
pub(super) async fn pinned(store: &Arc<dyn StateStore>, cli: AgentCli) -> Option<Pinned> {
    let (_, p) = read(store).await.ok()?;
    if !p.enabled {
        return None;
    }
    let (_, path, _) = p.selected.iter().find(|(id, _, _)| id == cli.id())?;
    Some(Pinned {
        path: path.clone(),
        binding: p.binding(cli.id())?,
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

/// The view, and what a grant of each available tool would bind, by id. A
/// grant binds both, so a confirmation is refused when either moved while it
/// was open.
async fn snapshot(
    preflight: &PreflightState,
    p: &Policy,
) -> Result<(YoloPolicyView, BTreeMap<String, Binding>), CommandError> {
    let (book, _) = preflight.0.as_ref().ok_or_else(stale)?;
    let inventory = book
        .inventory_get(&HostRef::Local)
        .await
        .map_err(|error| failed(&error))?;
    let mut available = Vec::new();
    let mut excluded = Vec::new();
    let mut bindings = BTreeMap::new();
    for cli in AgentCli::ALL {
        let Some((found, blocker)) = found(&inventory, cli) else {
            continue;
        };
        let reason = match blocker {
            Some(blocker) => blocker.into(),
            None => match binding(&inventory, cli, &found).await {
                Some(bound) => {
                    bindings.insert(cli.id().to_owned(), bound);
                    available.push(YoloToolView {
                        id: cli.id().into(),
                        path: found.executable,
                        version: found.version,
                        flags: yolo_args(cli).iter().copied().map(String::from).collect(),
                    });
                    continue;
                }
                // The scan did not read where its own path leads, or that
                // file cannot be read now (#1136).
                None => YoloExclusionView::UnknownTarget,
            },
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
                            && p.binding(id).as_ref() == bindings.get(id)
                    })
            })
            .map(|(id, _, _)| id.clone())
            .collect(),
        available,
        excluded,
    };
    Ok((view, bindings))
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
        let (current, bindings) = snapshot(&preflight, &policy).await?;
        let mut next = Vec::new();
        let mut bound = BTreeMap::new();
        let mut names = Vec::new();
        for tool in &current.available {
            if selected.contains(&tool.id) {
                next.push((tool.id.clone(), tool.path.clone(), tool.version.clone()));
                bound.insert(
                    tool.id.clone(),
                    bindings.get(&tool.id).cloned().ok_or_else(stale)?,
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
            // The confirmation was for these paths, versions, targets and
            // files as they were before it.
            if (current, bindings) != snapshot(&preflight, &policy).await? {
                return Err(stale());
            }
        }
        policy.selected = next;
        policy.targets = bound
            .iter()
            .map(|(id, binding)| (id.clone(), binding.target.clone()))
            .collect();
        policy.programs = bound
            .into_iter()
            .map(|(id, binding)| (id, binding.program))
            .collect();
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
