// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Local interactive tabs delegate through their scoped Studio bridge.
//! Manual plans and follow-ups require explicit review. The coordinator owns
//! the destinations and process lifetimes in both cases.
pub(crate) mod bridge;
mod engine;
mod process;
mod terminal;
pub(crate) use terminal::parent_slot;
#[cfg(test)]
mod tests;

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauminus_app::Projects;
use tauminus_app::ports::{AgentInventory, HostExec};
use tauminus_domain::agent_launch::{AgentCli, AgentMode};
use tauminus_domain::{HostRef, OsFamily, ProjectId};
use tauri::Manager as _;
use tokio::sync::watch;

use crate::agents::{AgentConsentPrompt, AgentsState, resolved_host_mode};
use crate::ipc::{CommandError, ErrorCode};
use crate::projects::{ProjectLogins, ProjectsState};

const MAX_WORKERS: usize = 6;
const MAX_HISTORY: usize = 12;
const MAX_PROMPT: usize = 8192;
const WAIT_SLOT: &str = "Waiting for a free Studio session. Open coordinators, including idle ones, and workers share four slots.";
const WAIT_MEMORY: &str = "Waiting up to two minutes for Windows memory.";
const WAIT_PLAN: &str = "Waiting for the coordinator to finish planning.";

fn invalid(reason: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::InvalidArgument, reason.into())
}

fn refused(reason: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::NotAllowed, reason.into())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or_default()
}

fn clipped(input: &str, limit: usize) -> String {
    if input.len() <= limit {
        return input.to_owned();
    }
    format!(
        "{}\n… [truncated]",
        &input[..input.floor_char_boundary(limit)]
    )
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
enum WorkerPreset {
    AstraPersistentFast,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Target {
    cli: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    host_id: Option<String>,
    project_id: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    fallback_models: Vec<String>,
    #[serde(default)]
    profile: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    preset: Option<WorkerPreset>,
    #[serde(default)]
    full_access: bool,
    #[serde(default)]
    worktree: bool,
    #[serde(default)]
    task: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    executable: Option<String>,
}

fn valid_label(input: &str) -> bool {
    input.len() <= 180
        && !input.starts_with('-')
        && input
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || b"._-:+/@".contains(&ch))
}

fn valid_text(input: &str) -> bool {
    input.len() <= MAX_PROMPT
        && !input.chars().any(|c| {
            (c.is_control() && !matches!(c, '\n' | '\t' | '\r'))
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

impl Target {
    fn preset_args(&self) -> &'static [&'static str] {
        match self.preset {
            None => &[],
            Some(WorkerPreset::AstraPersistentFast) => &[
                "-c",
                "model_reasoning_effort=persistent",
                "-c",
                "service_tier=priority",
            ],
        }
    }

    fn validate(&self, parent: bool) -> Result<AgentCli, CommandError> {
        let cli = AgentCli::from_id(&self.cli).ok_or_else(|| invalid("Unknown CLI."))?;
        if self.preset.is_some()
            && (parent
                || cli != AgentCli::Codex
                || self.full_access
                || self.model != crate::cli_catalog::ASTRA_MODEL
                || !self.profile.is_empty())
        {
            return Err(invalid(
                "Astra Persistent Fast needs a supervised Codex worker without a separate profile.",
            ));
        }
        if !valid_label(&self.model)
            || !valid_label(&self.profile)
            || !valid_text(&self.task)
            || self.project_id.is_empty()
            || self.project_id.len() > 256
        {
            return Err(invalid("Check the project, model, profile and task."));
        }
        if parent && self.worktree {
            return Err(invalid("Choose a project checkout for the coordinator."));
        }
        if self.full_access && (self.host_id.is_some() || cli == AgentCli::Custom) {
            return Err(refused("Full access requires a supported local CLI."));
        }
        if !self.profile.is_empty() && !matches!(cli, AgentCli::Codex | AgentCli::OpenCode) {
            return Err(invalid("That CLI does not accept a named profile."));
        }
        if cli == AgentCli::Custom && !self.model.is_empty() {
            return Err(invalid(
                "Custom executables receive the task on stdin without model flags.",
            ));
        }
        if cli != AgentCli::Custom && self.executable.is_some() {
            return Err(invalid("Use the executable from Scan CLI."));
        }
        if !self.fallback_models.is_empty() {
            if parent || cli != AgentCli::OpenCode || self.fallback_models.len() > 5 {
                return Err(invalid(
                    "Alternate providers are available to OpenCode workers only.",
                ));
            }
            let mut seen = std::collections::BTreeSet::new();
            for choice in std::iter::once(&self.model).chain(&self.fallback_models) {
                let Some((provider, model)) = choice.split_once('/') else {
                    return Err(invalid("Each model needs its provider/model ID."));
                };
                if !valid_label(choice)
                    || provider.is_empty()
                    || model.is_empty()
                    || !seen.insert(provider.to_ascii_lowercase())
                {
                    return Err(invalid("Choose one valid model per distinct provider."));
                }
            }
        }
        Ok(cli)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    parent: Target,
    workers: Vec<Target>,
    prompt: String,
}

impl Plan {
    fn check(&self) -> Result<(), CommandError> {
        if !(1..=MAX_WORKERS).contains(&self.workers.len())
            || self.prompt.trim().is_empty()
            || !valid_text(&self.prompt)
        {
            return Err(invalid(
                "Enter a task of up to 8192 bytes and select 1–6 workers.",
            ));
        }
        self.parent.validate(true)?;
        for worker in &self.workers {
            worker.validate(false)?;
            if worker.full_access && !self.parent.full_access {
                return Err(refused("A worker cannot have more access than its parent."));
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Request {
    Roles {
        rules: Vec<bridge::Rule>,
    },
    Start {
        plan: Box<Plan>,
    },
    List {
        #[serde(default)]
        known: std::collections::BTreeMap<String, u64>,
    },
    Screen {
        run_id: String,
        node_id: String,
        offset: u64,
    },
    Keys {
        run_id: String,
        node_id: String,
        generation: u64,
        text: String,
    },
    Stop {
        run_id: String,
        node_id: Option<String>,
    },
    Delete {
        run_id: String,
        node_id: String,
    },
    Send {
        run_id: String,
        node_id: String,
        message: String,
        #[serde(default)]
        include_previous: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum Phase {
    Queued,
    Running,
    Retrying,
    Completed,
    Stopped,
    Failed,
}

impl Phase {
    fn live(self) -> bool {
        matches!(self, Self::Running | Self::Retrying | Self::Queued)
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Node {
    #[serde(flatten)]
    target: Target,
    id: String,
    phase: Phase,
    terminal: bool,
    #[serde(default)]
    needs_input: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    queue_reason: Option<&'static str>,
    output: String,
    error: String,
    events: Vec<String>,
    path: String,
    branch: String,
    diff: String,
    started_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended_ms: Option<u64>,
}

impl Node {
    fn event(&mut self, text: impl Into<String>) {
        if self.events.len() >= 32 {
            self.events.remove(0);
        }
        self.events.push(clipped(&text.into(), 512));
    }
    fn finish(&mut self, result: Result<String, String>) {
        if self.phase != Phase::Stopped {
            match result {
                Ok(text) => {
                    self.phase = Phase::Completed;
                    self.output = clipped(&text, 32_768);
                }
                Err(reason) => {
                    self.phase = Phase::Failed;
                    self.error = clipped(&reason, 2048);
                }
            }
        }
        self.ended_ms = Some(now());
    }
}

#[derive(Clone, Serialize)]
struct View {
    #[serde(rename = "parentKey", skip_serializing_if = "Option::is_none")]
    parent_key: Option<crate::agents::AgentKeyView>,
    id: String,
    prompt: String,
    parent: Node,
    workers: Vec<Node>,
}

impl View {
    fn node_mut(&mut self, index: usize) -> &mut Node {
        if index == 0 {
            &mut self.parent
        } else {
            &mut self.workers[index - 1]
        }
    }
    fn index(&self, id: &str) -> Result<usize, CommandError> {
        std::iter::once(&self.parent)
            .chain(&self.workers)
            .position(|n| !id.is_empty() && n.id == id)
            .ok_or_else(|| invalid("Unknown session in this run."))
    }
    fn active(&self) -> bool {
        self.parent.phase.live() || self.workers.iter().any(|n| n.phase.live())
    }

    fn snapshot(&self, terminals: &terminal::Group) -> Self {
        let mut view = self.clone();
        view.workers.retain(|n| !n.id.is_empty());
        for worker in &mut view.workers {
            worker.needs_input =
                worker.phase.live() && worker.terminal && terminals.attention(&worker.id);
            if worker.phase != Phase::Queued {
                worker.queue_reason = None;
            }
        }
        view
    }

    fn remove_worker(&mut self, id: &str) -> Result<bool, CommandError> {
        let index = self.index(id)?;
        if index == 0 {
            return Err(invalid("Choose a worker ID."));
        }
        if self.active() {
            return Err(refused(
                "Wait for the batch to finish before deleting a worker.",
            ));
        }
        // Cancellation channels and authorized destinations use the original
        // slot number. Never shift a sibling into a deleted worker's slot.
        let slot = self.node_mut(index);
        slot.id.clear();
        slot.target.task = String::new();
        slot.output = String::new();
        slot.error = String::new();
        slot.events = Vec::new();
        slot.diff = String::new();
        slot.path.clear();
        slot.branch.clear();
        slot.terminal = false;
        slot.queue_reason = None;
        slot.needs_input = false;
        self.parent
            .events
            .retain(|event| !event.starts_with(&format!("{id} · ")));
        // A manual summary can contain arbitrary excerpts of the removed reply.
        self.parent.output = String::new();
        Ok(self.workers.iter().all(|n| n.id.is_empty()))
    }
}

struct Destination {
    host: HostRef,
    label: String,
    path: String,
    cli: AgentCli,
    program: String,
    project: ProjectId,
    origin: Option<String>,
    remote: Option<Arc<dyn HostExec>>,
    pty: Option<terminal::Launch>,
}

struct Job {
    scope: Option<bridge::Scope>,
    terminals: terminal::Group,
    revision: AtomicU64,
    view: Mutex<View>,
    stop: Vec<watch::Sender<bool>>,
    // Never retain live SSH leases or credentials in run history.
    working: std::sync::atomic::AtomicBool,
}

impl Job {
    fn check_scope(&self, index: usize) -> Result<(), CommandError> {
        if let Some(scope) = &self.scope {
            let view = self
                .view
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            scope.check(&view, index)?;
        }
        Ok(())
    }

    fn check_launch(&self, index: usize) -> Result<(), String> {
        if self.stopped(index) {
            return Err("Stopped.".into());
        }
        self.check_scope(index).map_err(|e| e.message)
    }

    fn edit<T>(&self, f: impl FnOnce(&mut View) -> T) -> T {
        let mut view = self
            .view
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.revision.fetch_add(1, Ordering::Relaxed);
        f(&mut view)
    }
    fn node<T>(&self, index: usize, f: impl FnOnce(&mut Node) -> T) -> T {
        let (result, notice) = self.edit(|v| {
            let node = v.node_mut(index);
            let was_live = node.phase.live();
            let result = f(node);
            let notice = (index > 0 && was_live && !node.phase.live())
                .then(|| (node.id.clone(), node.phase));
            (result, notice)
        });
        if let Some((id, phase)) = notice {
            self.terminals.notice(
                &id,
                match phase {
                    Phase::Completed => "completed",
                    Phase::Stopped => "stopped",
                    _ => "failed",
                },
            );
        }
        result
    }
    fn stopped(&self, index: usize) -> bool {
        *self.stop[index].borrow()
    }
    fn stop(&self, index: usize) {
        for (i, tx) in self.stop.iter().enumerate() {
            if i == index || index == 0 {
                tx.send_replace(true);
                self.node(i, |n| {
                    if n.phase.live() {
                        n.phase = Phase::Stopped;
                        n.ended_ms = Some(now());
                        n.event("Stop requested. Check remote processes if the connection closed.");
                    }
                });
            }
        }
    }
}

#[derive(Default)]
pub(crate) struct Runs(Mutex<VecDeque<Arc<Job>>>);

impl Runs {
    fn history(&self) -> std::sync::MutexGuard<'_, VecDeque<Arc<Job>>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn find(&self, id: &str) -> Result<Arc<Job>, CommandError> {
        self.history()
            .iter()
            .find(|job| {
                job.view
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .id
                    == id
            })
            .cloned()
            .ok_or_else(|| invalid("This run is no longer in memory."))
    }
    fn check_capacity(runs: &VecDeque<Arc<Job>>) -> Result<(), CommandError> {
        if runs
            .iter()
            .filter(|j| j.working.load(Ordering::Acquire))
            .count()
            >= 3
        {
            return Err(refused(
                "Finish a run before starting another. Three can run at once.",
            ));
        }
        Ok(())
    }
    fn delete_worker(&self, job: &Arc<Job>, id: &str) -> Result<(), CommandError> {
        let mut runs = self.history();
        let pos = runs
            .iter()
            .position(|j| Arc::ptr_eq(j, job))
            .ok_or_else(|| invalid("This run is no longer in memory."))?;
        if job.working.load(Ordering::Acquire) {
            return Err(refused(
                "Wait for the batch to finish before deleting a worker.",
            ));
        }
        let empty = job.edit(|v| v.remove_worker(id))?;
        job.terminals.forget(id);
        if empty {
            runs.remove(pos);
        }
        Ok(())
    }

    fn close_tab(&self, tab: &Arc<bridge::Tab>) {
        self.history().retain(|job| {
            if !job.scope.as_ref().is_some_and(|scope| scope.owned_by(tab)) {
                return true;
            }
            if job.working.load(Ordering::Acquire) {
                job.stop(0);
            }
            job.terminals.wake();
            false
        });
    }

    fn begin_turn(
        &self,
        job: &Arc<Job>,
        index: usize,
        previous: &Node,
        message: &str,
    ) -> Result<(), CommandError> {
        let runs = self.history();
        if !runs.iter().any(|j| Arc::ptr_eq(j, job)) {
            return Err(refused("This run is no longer in memory."));
        }
        Self::check_capacity(&runs)?;
        job.edit(|view| {
            if job.working.load(Ordering::Acquire) || view.active() {
                return Err(refused("Another turn has begun."));
            }
            if view.index(&previous.id)? != index {
                return Err(invalid("The worker changed. Refresh the run."));
            }
            if let Some(scope) = &job.scope {
                scope.check(view, index)?;
            }
            let node = view.node_mut(index);
            if node.started_ms != previous.started_ms
                || node.ended_ms != previous.ended_ms
                || node.output != previous.output
                || node.target.task != previous.target.task
            {
                return Err(refused(
                    "The previous turn changed. Review this worker again.",
                ));
            }
            job.working.store(true, Ordering::Release);
            job.stop[index].send_replace(false);
            node.target.task = message.to_owned();
            node.error.clear();
            node.output.clear();
            node.diff.clear();
            node.events.clear();
            node.terminal = false;
            node.needs_input = false;
            node.queue_reason = (index > 0).then_some(WAIT_SLOT);
            node.started_ms = now().max(node.started_ms.saturating_add(1));
            node.phase = Phase::Queued;
            node.ended_ms = None;
            node.event("New turn started.");
            Ok(())
        })
    }
    fn insert(&self, job: Arc<Job>) -> Result<(), CommandError> {
        let mut runs = self.history();
        Self::check_capacity(&runs)?;
        while runs.len() >= MAX_HISTORY {
            let Some(pos) = runs
                .iter()
                .rposition(|j| !j.working.load(Ordering::Acquire))
            else {
                return Err(refused("All slots are in use."));
            };
            runs.remove(pos);
        }
        runs.push_front(job);
        Ok(())
    }
}

async fn installed_cli<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    target: &Target,
    cli: AgentCli,
    host: &HostRef,
    label: &str,
    inventory: &tauminus_domain::preflight::HostInventory,
) -> Result<String, CommandError> {
    let program = if cli == AgentCli::Custom {
        let exe = target.executable.as_deref().unwrap_or_default();
        let family = if matches!(host, HostRef::Local) && cfg!(windows) {
            OsFamily::Windows
        } else {
            OsFamily::Posix
        };
        if !tauminus_domain::agent_launch::custom_executable(exe, family) {
            return Err(invalid("Choose an absolute custom CLI executable."));
        }
        if !inventory.probe("other-clis").is_some_and(|probe| {
            probe.status == tauminus_domain::preflight::CheckStatus::Found
                && probe.data.iter().any(|fact| fact.path == exe)
        }) {
            return Err(refused(
                "This CLI is absent from the last scan. Check it before launch.",
            ));
        }
        exe.to_owned()
    } else {
        if !cli
            .command()
            .and_then(|name| inventory.probe(name))
            .is_some_and(|probe| probe.status == tauminus_domain::preflight::CheckStatus::Found)
        {
            return Err(refused(format!(
                "Run Scan CLI to confirm {} on {label}.",
                cli.name()
            )));
        }
        let inventory = app
            .try_state::<Arc<dyn AgentInventory>>()
            .ok_or_else(|| refused("CLI inventory unavailable."))?;
        inventory
            .find(host, cli)
            .await
            .map_err(|_| refused("Scan the CLIs on this host again."))?
            .ok_or_else(|| refused(format!("Scan CLI to locate {} on {label}.", cli.name())))?
            .executable
    };
    Ok(program)
}

// Avoid another app-server startup for each identical worker. Do not cache
// across batches, host logins, executable changes or follow-up requests.
#[derive(Default)]
struct PresetChecks(Vec<(HostRef, Option<String>, String)>);

async fn resolve<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    projects: &Projects,
    target: &Target,
    parent: bool,
    checked: &mut PresetChecks,
) -> Result<Destination, CommandError> {
    let cli = target.validate(parent)?;
    let project = if target.project_id == ProjectId::home().to_string() {
        ProjectId::home()
    } else {
        ProjectId::parse(&target.project_id).map_err(|e| invalid(e.to_string()))?
    };
    let row = projects
        .list()
        .await
        .into_iter()
        .find(|p| p.project.id == project && p.host_known)
        .ok_or_else(|| invalid("Choose a saved project on a known host."))?;
    let info = crate::projects::view(&row);
    if info.host != target.host_id || (info.home && (target.worktree || target.host_id.is_some())) {
        return Err(refused("Choose a registered project on this host."));
    }
    let host = row.project.host;
    let state = app.state::<crate::preflight::PreflightState>();
    let (preflight, _) = state.ready()?;
    let inventory = preflight
        .inventory_get(&host)
        .await
        .map_err(|_| refused("Scan the selected host first."))?;
    let (label, remote) = match &host {
        HostRef::Local => (String::from("This computer"), None),
        HostRef::Saved(_) => {
            let logins = app.state::<ProjectLogins>();
            let ssh = logins
                .0
                .as_ref()
                .ok_or_else(|| refused("SSH is unavailable."))?;
            let lease = ssh
                .install_lease(&host)
                .await
                .map_err(|_| refused("Connect to this SSH host first."))?;
            if inventory.host_binding.as_ref() != Some(&lease.binding) {
                return Err(refused("The SSH login has changed. Scan this host again."));
            }
            if lease.family != OsFamily::Posix {
                return Err(refused("Select a POSIX SSH host."));
            }
            (
                lease.endpoint.clone(),
                Some(Arc::new(lease) as Arc<dyn HostExec>),
            )
        }
    };
    let program = installed_cli(app, target, cli, &host, &label, &inventory).await?;
    if target.preset.is_some()
        && !checked.0.iter().any(|(id, binding, executable)| {
            id == &host && binding == &inventory.host_binding && executable == &program
        })
    {
        let (_, supported) =
            crate::cli_catalog::worker_models(&state, target.host_id.clone(), "codex").await?;
        if !supported {
            return Err(refused(format!(
                "Codex on {label} does not report Astra with Persistent and Fast. Check its model catalog."
            )));
        }
        checked.0.push((
            host.clone(),
            inventory.host_binding.clone(),
            program.clone(),
        ));
    }
    if [&info.path, &program, &label]
        .iter()
        .any(|s| !valid_text(s) || s.chars().any(char::is_control))
        || if remote.is_some() {
            !program.starts_with('/')
        } else {
            !std::path::Path::new(&program).is_absolute()
        }
    {
        return Err(refused(
            "The path or host cannot be reviewed unambiguously.",
        ));
    }
    let origin = if target.worktree && remote.is_some() {
        Some(
            projects
                .remote_worktree_source(&project, &info.path, &host)
                .await
                .map_err(|e| invalid(e.to_string()))?,
        )
    } else {
        None
    };
    let pty = if !parent && cli != AgentCli::Custom && !target.full_access {
        let link = crate::agents::launch_link(
            &app.state::<crate::hosts::Hosts>(),
            &app.state::<Arc<crate::host_links::SavedLinks>>(),
            &host,
        )
        .await?;
        Some(terminal::Launch {
            shells: app.state::<tauminus_app::LocalShells>().inner().clone(),
            ssh: app.state::<crate::preflight::PreflightState>().1.clone(),
            link,
            binding: inventory.host_binding.clone(),
        })
    } else {
        None
    };
    Ok(Destination {
        pty,
        host,
        label,
        path: info.path,
        cli,
        program,
        project,
        origin,
        remote,
    })
}

fn review_line(text: &mut String, title: &str, dest: &Destination, target: &Target) {
    let mode = if target.full_access {
        "FULL ACCESS"
    } else if matches!(dest.cli, AgentCli::Custom | AgentCli::OpenCode) {
        "CLI's own permission settings"
    } else {
        "restricted / CLI defaults"
    };
    let _ = writeln!(
        text,
        "\n{title} · {} · {mode}\n{} at {}\n{}",
        dest.cli.name(),
        dest.label,
        dest.path,
        dest.program
    );
    if !target.model.is_empty() {
        let _ = writeln!(text, "Model {}", target.model);
    }
    if !target.profile.is_empty() {
        let _ = writeln!(text, "Profile {}", target.profile);
    }
    if target.preset.is_some() {
        text.push_str("Persistent reasoning, Fast service (higher usage).\n");
    }
    if !target.fallback_models.is_empty() {
        let _ = writeln!(
            text,
            "On credit exhaustion, one of {}",
            target.fallback_models.join(", ")
        );
    }
    if target.worktree {
        text.push_str("Create an isolated checkout without running setup.\n");
    }
    if !target.task.is_empty() {
        let _ = writeln!(text, "Task {:?}", target.task);
    }
}

fn projects<R: tauri::Runtime>(app: &tauri::AppHandle<R>) -> Result<Arc<Projects>, CommandError> {
    match &*app.state::<ProjectsState>() {
        ProjectsState::Ready(p) => Ok(Arc::clone(p)),
        ProjectsState::Unavailable(reason) => Err(refused(reason.as_str())),
    }
}

async fn approve<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    msg: String,
    full: bool,
) -> Result<(), CommandError> {
    if msg.len() > 24000 {
        return Err(invalid("Shorten the plan for a complete review."));
    }
    let agents = app.state::<AgentsState>();
    if full
        && resolved_host_mode(agents.state_store.as_ref(), &HostRef::Local).await
            != AgentMode::FullAccess
    {
        return Err(refused(
            "Request Full access in local agent settings before using this mode.",
        ));
    }
    if !agents
        .consent
        .approve(AgentConsentPrompt::Orchestration(msg))
        .await
    {
        return Err(refused("Run cancelled before dispatch."));
    }
    Ok(())
}

async fn start<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    plan: Plan,
) -> Result<View, CommandError> {
    plan.check()?;
    let projects = projects(app)?;
    let mut review = format!(
        "Allow the coordinator to delegate this task and review replies? Selected CLIs may edit files, run tools and use paid providers. Tasks and results travel between the listed hosts and models.\n\nRequest {:?}",
        plan.prompt
    );
    let mut destinations = Vec::new();
    let mut nodes = Vec::new();
    let mut checked = PresetChecks::default();
    for (i, target) in std::iter::once(plan.parent).chain(plan.workers).enumerate() {
        let dest = resolve(app, &projects, &target, i == 0, &mut checked).await?;
        let id = if i == 0 {
            String::from("parent")
        } else {
            format!("worker-{i}")
        };
        review_line(&mut review, &id, &dest, &target);
        nodes.push(Node {
            target,
            id,
            phase: Phase::Queued,
            terminal: false,
            needs_input: false,
            queue_reason: (i > 0).then_some(WAIT_PLAN),
            output: String::new(),
            error: String::new(),
            events: Vec::new(),
            path: dest.path.clone(),
            branch: String::new(),
            diff: String::new(),
            started_ms: now(),
            ended_ms: None,
        });
        destinations.push(dest);
    }
    approve(app, review, nodes[0].target.full_access).await?;
    let view = View {
        parent_key: None,
        id: format!("{:016x}", rand::random::<u64>()),
        prompt: plan.prompt,
        parent: nodes.remove(0),
        workers: nodes,
    };
    let job = Arc::new(Job {
        scope: None,
        terminals: terminal::Group::default(),
        revision: AtomicU64::new(1),
        view: Mutex::new(view.clone()),
        stop: destinations
            .iter()
            .map(|_| watch::channel(false).0)
            .collect(),
        working: true.into(),
    });
    app.state::<Runs>().insert(job.clone())?;
    tauri::async_runtime::spawn(engine::coordinate(job, projects, destinations));
    Ok(view)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn orchestra<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    request: String,
) -> Result<String, CommandError> {
    let runs = app.state::<Runs>();
    let request: Request =
        serde_json::from_str(&request).map_err(|_| invalid("Invalid orchestration request."))?;
    match request {
        Request::Roles { rules } => {
            app.state::<bridge::Policy>().update(rules)?;
            Ok("null".into())
        }
        Request::List { known } => {
            // A polling window keeps its own last response. Copy only changed
            // runs across IPC, even when earlier diffs are large.
            let snapshot: Vec<_> = runs
                .history()
                .iter()
                .map(|job| {
                    let view = job
                        .view
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    let rev = job.revision.load(Ordering::Relaxed);
                    (
                        view.id.clone(),
                        rev,
                        (known.get(&view.id) != Some(&rev)).then(|| view.snapshot(&job.terminals)),
                    )
                })
                .collect();
            serde_json::to_string(&snapshot).map_err(|e| invalid(e.to_string()))
        }
        Request::Start { plan } => {
            serde_json::to_string(&start(&app, *plan).await?).map_err(|e| invalid(e.to_string()))
        }
        Request::Screen {
            run_id,
            node_id,
            offset,
        } => {
            let job = runs.find(&run_id)?;
            job.terminals.screen(&node_id, offset)
        }
        Request::Keys {
            run_id,
            node_id,
            generation,
            text,
        } => {
            let job = runs.find(&run_id)?;
            job.terminals.keys(&node_id, generation, text)?;
            Ok("null".to_owned())
        }
        Request::Stop { run_id, node_id } => {
            let job = runs.find(&run_id)?;
            let i = if let Some(id) = node_id {
                job.edit(|v| v.index(&id))?
            } else {
                0
            };
            job.stop(i);
            Ok("null".into())
        }
        Request::Delete { run_id, node_id } => {
            runs.delete_worker(&runs.find(&run_id)?, &node_id)?;
            Ok("null".into())
        }
        Request::Send {
            run_id,
            node_id,
            message,
            include_previous,
        } => {
            if message.trim().is_empty() || !valid_text(&message) {
                return Err(invalid("Enter a follow-up of up to 8192 bytes."));
            }
            let job = runs.find(&run_id)?;
            let i = job.edit(|v| v.index(&node_id))?;
            engine::follow_up(
                &app,
                job,
                i,
                message,
                include_previous,
                engine::FollowUp::Manual,
            )
            .await?;
            Ok("null".into())
        }
    }
}
