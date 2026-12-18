// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A local interactive parent delegates through the Studio process. Its
//! short-lived capability only addresses jobs created by the same tab.
use super::*;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Weak;
use std::time::Duration;
use tauminus_agents::LaunchPlan;
use tauminus_app::agents::StreamHandle;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

const HERE: &str = "here";
const TIP: &str = "For Studio delegation, use only the Tauminus helper. Run & $env:TAUMINUS_WORKER docs in PowerShell or \"$TAUMINUS_WORKER\" docs in Bash. Use list, then models agy for Gemini. Submit each batch once via run. Never launch a second CLI directly. Check existing run IDs before retrying. Use run --notify in a background tool when available. Report blocked workers and their reasons here. Use delete RUN_ID WORKER_ID when asked to remove a settled worker. Send starts fresh unless --with-context is requested. Keep TAUMINUS_PARENT private.";

// Only attach to launch forms we know open an interactive local agent. A
// non-interactive subcommand can use the same executable and PTY as a tab.
fn interactive(plan: &LaunchPlan) -> bool {
    use tauminus_agents::launch::{full_access_args, supervised_args};
    let Some((_, args)) = plan.argv.split_first() else {
        return false;
    };
    let args = match args {
        [guard, flag, _, separator, rest @ ..]
            if plan.cli == AgentCli::Codex
                && plan.mode == Some(AgentMode::Supervised)
                && guard == "codex-supervised"
                && flag == "--codex"
                && separator == "--" =>
        {
            rest
        }
        _ => {
            let prefix = match plan.mode {
                Some(AgentMode::Supervised) => supervised_args(plan.cli),
                Some(AgentMode::FullAccess) => full_access_args(plan.cli),
                None if plan.cli == AgentCli::OpenCode => &[],
                None => return false,
            };
            if !args
                .iter()
                .map(String::as_str)
                .take(prefix.len())
                .eq(prefix.iter().copied())
            {
                return false;
            }
            &args[prefix.len()..]
        }
    };
    if plan.cli == AgentCli::Codex {
        return tauminus_domain::agent_launch::first_disallowed_codex_arg(
            args.iter().map(String::as_str),
        )
        .is_none()
            && !args
                .iter()
                .any(|a| a.starts_with("-C") || a.starts_with("--cd"));
    }
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        match (plan.cli, word) {
            (_, "--model")
            | (AgentCli::ClaudeCode, "--session-id" | "--resume")
            | (AgentCli::OpenCode, "--session") => {
                if words
                    .next()
                    .is_none_or(|s| s.is_empty() || s.starts_with('-'))
                {
                    return false;
                }
            }
            (AgentCli::ClaudeCode | AgentCli::OpenCode, "--continue") => {}
            (AgentCli::ClaudeCode, "--") => return true,
            _ => return false,
        }
    }
    plan.cli.command().is_some()
}

fn add_guide(plan: &mut LaunchPlan) {
    match plan.cli {
        AgentCli::ClaudeCode => {
            let position = plan
                .argv
                .iter()
                .position(|a| a == "--")
                .unwrap_or(plan.argv.len());
            plan.argv.splice(
                position..position,
                ["--append-system-prompt".to_owned(), TIP.to_owned()],
            );
        }
        // The supervised Codex launcher has no approved additive instructions
        // flag. Expose a discoverable hint without submitting a synthetic turn.
        AgentCli::Codex => plan.env.push(("TAUMINUS_WORKER_GUIDE", TIP.to_owned())),
        _ => {}
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Rule {
    host_id: Option<String>,
    command: String,
    enabled: bool,
    role: String,
}

#[derive(Clone, Default)]
pub(crate) struct Policy(Arc<Mutex<Option<Vec<Rule>>>>);
impl Policy {
    pub(super) fn update(&self, rules: Vec<Rule>) -> Result<(), CommandError> {
        if rules.len() > 2048
            || rules.iter().any(|r| {
                !valid_label(&r.command) || !matches!(r.role.as_str(), "parent" | "worker" | "both")
            })
        {
            return Err(invalid("Invalid CLI choices."));
        }
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(rules);
        Ok(())
    }
    fn allows(&self, host: Option<&str>, cmd: &str, parent: bool) -> bool {
        let rules = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(rules) = rules.as_ref() else {
            return false;
        };
        if let Some(rule) = rules
            .iter()
            .find(|r| r.host_id.as_deref() == host && r.command == cmd)
        {
            return rule.enabled
                && (rule.role == "both" || rule.role == if parent { "parent" } else { "worker" });
        }
        matches!(cmd, "claude" | "codex" | "agy") || (!parent && cmd == "opencode")
    }
}

pub(crate) struct Bridge {
    next_task: AtomicU64,
    listener: TcpListener,
    grant: String,
    cli: AgentCli,
    folder: Option<String>,
    jobs: Mutex<HashMap<String, Weak<Job>>>,
}

// Created only when a local tab has enrolled its live stream. Run history
// must not keep the stream, the bridge grant or a host lease alive.
pub(super) struct Tab {
    owner: crate::agents::AgentKeyView,
    handle: Weak<StreamHandle>,
    cli: AgentCli,
    policy: Policy,
}

impl Tab {
    fn authorize(&self) -> Result<(), CommandError> {
        if self.owner.host_id.is_some()
            || self.handle.upgrade().is_none_or(|h| h.has_ended())
            || !self
                .cli
                .command()
                .is_some_and(|cmd| self.policy.allows(None, cmd, true))
        {
            return Err(refused(
                "Open a live local tab with the Parent role enabled.",
            ));
        }
        Ok(())
    }

    fn worker(&self, target: &Target) -> Result<(), CommandError> {
        self.authorize()?;
        let Some(cmd) = AgentCli::from_id(&target.cli).and_then(AgentCli::command) else {
            return Err(refused("Choose a built-in CLI from list."));
        };
        if !self.policy.allows(target.host_id.as_deref(), cmd, false) {
            return Err(refused(format!(
                "Enable the Worker role for {cmd} on the selected host in CLIs & accounts."
            )));
        }
        if target.full_access || target.executable.is_some() || !target.profile.is_empty() {
            return Err(refused(
                "Use the built-in worker with default permissions and no custom profile.",
            ));
        }
        if !target.fallback_models.is_empty() {
            return Err(refused(
                "Remove fallbackModels. Switching providers requires explicit review.",
            ));
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq)]
struct Worker {
    cli: AgentCli,
    host: HostRef,
    project: ProjectId,
    path: String,
    program: String,
    binding: Option<String>,
}

impl Worker {
    fn capture(dest: &Destination) -> Result<Self, CommandError> {
        let launch = dest.pty.as_ref().ok_or_else(|| {
            refused("Choose a supported interactive worker. Headless starts require review.")
        })?;
        if dest.host != HostRef::Local
            && (launch.binding.is_none() || launch.link.as_ref().is_none_or(|link| link.retired()))
        {
            return Err(refused("Reconnect the SSH host and run Scan CLI again."));
        }
        Ok(Self {
            cli: dest.cli,
            host: dest.host.clone(),
            project: dest.project.clone(),
            path: dest.path.clone(),
            program: dest.program.clone(),
            binding: launch.binding.clone(),
        })
    }
}

pub(super) struct Scope {
    tab: Arc<Tab>,
    workers: Vec<Worker>,
}

impl Scope {
    pub(super) fn owned_by(&self, tab: &Arc<Tab>) -> bool {
        Arc::ptr_eq(&self.tab, tab)
    }

    fn capture(
        tab: &Arc<Tab>,
        view: &View,
        destinations: &[Destination],
    ) -> Result<Self, CommandError> {
        if destinations.len() != view.workers.len()
            || !(1..=MAX_WORKERS).contains(&destinations.len())
        {
            return Err(refused("Check the worker list and destinations."));
        }
        let workers = destinations
            .iter()
            .enumerate()
            .map(|(i, dest)| Worker::capture(dest).map_err(|e| worker_error(i + 1, e)))
            .collect::<Result<_, _>>()?;
        let scope = Self {
            tab: tab.clone(),
            workers,
        };
        // A previous worker's role may have changed while resolving a later one.
        for i in 1..=destinations.len() {
            scope.check(view, i).map_err(|e| worker_error(i, e))?;
        }
        Ok(scope)
    }

    pub(super) fn check(&self, view: &View, index: usize) -> Result<(), CommandError> {
        self.tab.authorize()?;
        if view.parent_key.as_ref() != Some(&self.tab.owner)
            || view.parent.target.cli != self.tab.cli.id()
            || view.parent.target.host_id.is_some()
            || view.parent.target.full_access
        {
            return Err(refused(
                "Open the original parent tab to continue this run.",
            ));
        }
        if index > 0 {
            let Some((worker, node)) = self.workers.get(index - 1).zip(view.workers.get(index - 1))
            else {
                return Err(refused("Choose a worker started by this tab."));
            };
            let target = &node.target;
            let host = match &worker.host {
                HostRef::Local => None,
                HostRef::Saved(id) => Some(id.as_str()),
            };
            if node.id.is_empty()
                || worker.cli.id() != target.cli
                || host != target.host_id.as_deref()
                || worker.project.as_str() != target.project_id
            {
                return Err(refused(
                    "The worker or destination changed. Check list before starting a new run.",
                ));
            }
            self.tab.worker(target)?;
        }
        Ok(())
    }

    pub(super) fn follow_up(
        &self,
        tab: &Arc<Tab>,
        index: usize,
        dest: &Destination,
    ) -> Result<(), CommandError> {
        if !Arc::ptr_eq(&self.tab, tab) || index == 0 {
            return Err(refused("Choose a worker started by this tab."));
        }
        if self.workers.get(index - 1) != Some(&Worker::capture(dest)?) {
            return Err(refused(
                "The CLI, folder or SSH login changed. Check list and start a new run.",
            ));
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Assignment {
    cli: String,
    task: String,
    project: Option<String>,
    #[serde(default)]
    model: String,
    #[serde(default)]
    profile: String,
    #[serde(default)]
    preset: Option<WorkerPreset>,
    #[serde(default)]
    worktree: bool,
    #[serde(default)]
    fallback_models: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    prompt: String,
    workers: Vec<Assignment>,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "camelCase", deny_unknown_fields)]
enum Action {
    List,
    Models {
        cli: String,
        project: Option<String>,
    },
    Run {
        plan: Batch,
    },
    Check {
        run: String,
    },
    Watch {
        run: String,
        #[serde(default)]
        batch: bool,
    },
    Read {
        run: String,
        worker: Option<String>,
    },
    Wait {
        run: String,
        worker: Option<String>,
    },
    Stop {
        run: String,
        worker: Option<String>,
    },
    Delete {
        run: String,
        worker: String,
    },
    Send {
        run: String,
        worker: String,
        message: String,
        #[serde(default, rename = "includePrevious")]
        include_previous: bool,
    },
}

fn worker_error(position: usize, mut error: CommandError) -> CommandError {
    if position > 0 {
        error.message = format!("Worker {position}: {}", error.message);
    }
    error
}

fn builtin(command: &str) -> Option<AgentCli> {
    AgentCli::ALL
        .into_iter()
        .find(|c| c.command() == Some(command))
}

fn summarize(job: &Job, which: Option<usize>) -> Value {
    let view = job
        .view
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let workers: Vec<_> = view
        .workers
        .iter()
        .enumerate()
        .filter(|(i, n)| !n.id.is_empty() && which.is_none_or(|w| w == *i + 1))
        .map(|(_, n)| {
            json!({
                "id": n.id, "cli": n.target.cli, "model": n.target.model,
                "hostId": n.target.host_id, "path": n.path, "branch": n.branch,
                "phase": n.phase, "events": n.events, "error": n.error, "reply": n.output,
                "userInputGeneration": job.terminals.user_input_generation(&n.id),
                "needsInput": n.phase.live() && n.terminal && job.terminals.attention(&n.id),
                "queueReason": n.queue_reason.filter(|_| n.phase == Phase::Queued)
            })
        })
        .collect();
    let active = which.map_or_else(|| view.active(), |w| view.workers[w - 1].phase.live());
    json!({"run":view.id,"active":active,"workers":workers})
}

fn collect(job: &Job) -> Value {
    let notices = job.terminals.take();
    let mut result = summarize(job, None);
    result["messages"] = Value::Array(notices);
    result
}

#[cfg(test)]
#[tokio::test]
async fn a_single_worker_completion_wakes_a_parent_while_the_batch_is_active() {
    let job = super::tests::job("/tmp");
    job.node(1, |worker| worker.finish(Ok("first done".into())));
    timeout(Duration::from_secs(1), job.terminals.wait(&job, false))
        .await
        .unwrap();
    let delivery = collect(&job);
    assert_eq!(delivery["active"], true);
    assert_eq!(delivery["messages"][0]["event"], "completed");
    assert_eq!(delivery["workers"][0]["reply"], "first done");
    assert_eq!(collect(&job)["messages"], json!([]));
}

fn worker_index(job: &Job, worker: Option<&str>) -> Result<Option<usize>, CommandError> {
    let Some(id) = worker else { return Ok(None) };
    let index = job.edit(|v| v.index(id))?;
    if index == 0 {
        return Err(invalid("Choose a worker ID."));
    }
    Ok(Some(index))
}

impl Bridge {
    pub(crate) async fn attach<R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
        plan: &mut LaunchPlan,
        folder: Option<&str>,
    ) -> Option<Self> {
        let cli = plan.cli;
        let policy = app.try_state::<Policy>()?;
        if !interactive(plan) || !policy.allows(None, cli.command()?, true) {
            return None;
        }
        let path = std::env::current_exe()
            .ok()?
            .with_file_name(format!("tauminus-worker{}", std::env::consts::EXE_SUFFIX));
        if !path.is_file() {
            return None;
        }
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .ok()?;
        if !policy.allows(None, cli.command()?, true) {
            return None;
        }
        let grant = format!(
            "{:032x}{:032x}",
            rand::random::<u128>(),
            rand::random::<u128>()
        );
        let address = format!("{}:{}", listener.local_addr().ok()?.port(), grant);
        plan.env
            .push(("TAUMINUS_WORKER", path.to_str()?.to_owned()));
        plan.env.push(("TAUMINUS_PARENT", address));
        add_guide(plan);
        Some(Self {
            next_task: AtomicU64::new(1),
            listener,
            grant,
            cli,
            folder: folder.map(str::to_owned),
            jobs: Mutex::default(),
        })
    }

    pub(crate) fn serve<R: tauri::Runtime>(
        self,
        app: tauri::AppHandle<R>,
        handle: Arc<StreamHandle>,
        owner: crate::agents::AgentKeyView,
        slot: terminal::Slots<'static>,
    ) {
        let tab = Arc::new(Tab {
            owner,
            handle: Arc::downgrade(&handle),
            cli: self.cli,
            policy: app.state::<Policy>().inner().clone(),
        });
        let bridge = Arc::new(self);
        tauri::async_runtime::spawn(async move {
            // Only the live tab holds a parent slot, never history or pending readers.
            let _session = slot;
            let capacity = Arc::new(tokio::sync::Semaphore::new(6));
            while !handle.has_ended() {
                let Ok(outcome) =
                    timeout(Duration::from_millis(500), bridge.listener.accept()).await
                else {
                    continue;
                };
                let Ok((socket, _)) = outcome else { break };
                let Ok(permit) = capacity.clone().try_acquire_owned() else {
                    continue;
                };
                let (session, app, tab) = (bridge.clone(), app.clone(), tab.clone());
                tauri::async_runtime::spawn(async move {
                    let _permit = permit;
                    session.receive(socket, &app, &tab).await;
                });
            }
            app.state::<Runs>().close_tab(&tab);
        });
    }

    async fn receive<R: tauri::Runtime>(
        &self,
        mut socket: TcpStream,
        app: &tauri::AppHandle<R>,
        tab: &Arc<Tab>,
    ) {
        let mut data = Vec::new();
        if !matches!(
            timeout(
                Duration::from_secs(4),
                (&mut socket).take(65537).read_to_end(&mut data)
            )
            .await,
            Ok(Ok(1..=65536))
        ) {
            return;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&data) else {
            return;
        };
        let result = if message["grant"].as_str() == Some(&self.grant) {
            let request = &message["request"];
            match Action::deserialize(request) {
                Ok(action) => self.execute(app, tab, action).await,
                Err(_) => {
                    let position = request["plan"]["workers"]
                        .as_array()
                        .and_then(|items| {
                            items
                                .iter()
                                .position(|w| Assignment::deserialize(w).is_err())
                        })
                        .map_or(0, |i| i + 1);
                    Err(worker_error(
                        position,
                        invalid(
                            "Use only fields and presets in docs. Custom commands, CLI flags and permission overrides are unavailable.",
                        ),
                    ))
                }
            }
        } else {
            Err(refused("Use the helper from the original Studio tab."))
        };
        let output = result
            .unwrap_or_else(|e| json!({"error":e.message}))
            .to_string();
        let _ = timeout(Duration::from_secs(5), socket.write_all(output.as_bytes())).await;
    }

    fn job(&self, runs: &Runs, id: &str) -> Result<Arc<Job>, CommandError> {
        let job = self
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .and_then(Weak::upgrade)
            .ok_or_else(|| invalid("No such run in this tab."))?;
        // A waiting reader can temporarily hold a strong reference after
        // deletion or eviction. That does not make the run available again.
        if !runs.history().iter().any(|entry| Arc::ptr_eq(entry, &job)) {
            return Err(invalid("This run is no longer in memory."));
        }
        Ok(job)
    }

    async fn execute<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        tab: &Arc<Tab>,
        action: Action,
    ) -> Result<Value, CommandError> {
        tab.authorize()?;
        let policy = &tab.policy;
        let runs = app.state::<Runs>();
        match action {
            Action::List => {
                let list = self.list(app, policy).await?;
                tab.authorize()?;
                Ok(list)
            }
            Action::Models { cli, project } => {
                let (host, _) = self.location(app, project.as_deref()).await?;
                tab.authorize()?;
                if !policy.allows(host.as_deref(), &cli, false)
                    || !matches!(cli.as_str(), "agy" | "opencode" | "codex")
                {
                    return Err(refused("Select an enabled CLI with a model catalog."));
                }
                let state = app.state::<crate::preflight::PreflightState>();
                let (models, astra) =
                    crate::cli_catalog::worker_models(&state, host.clone(), &cli).await?;
                tab.authorize()?;
                if !policy.allows(host.as_deref(), &cli, false) {
                    return Err(refused(
                        "Worker role changed. Use list to check available CLIs.",
                    ));
                }
                let presets = astra.then_some(WorkerPreset::AstraPersistentFast);
                Ok(json!({"cli":cli,"models":models,"presets":presets.as_slice()}))
            }
            Action::Run { plan } => self.dispatch(app, tab, plan).await,
            Action::Check { run } => {
                let job = self.job(&runs, &run)?;
                Ok(collect(&job))
            }
            Action::Watch { run, batch } => {
                let job = self.job(&runs, &run)?;
                job.terminals.wait(&job, batch).await;
                tab.authorize()?;
                let job = self.job(&runs, &run)?;
                Ok(collect(&job))
            }
            Action::Read { run, worker } => {
                let job = self.job(&runs, &run)?;
                Ok(summarize(&job, worker_index(&job, worker.as_deref())?))
            }
            Action::Wait { run, worker } => {
                let job = self.job(&runs, &run)?;
                let index = worker_index(&job, worker.as_deref())?;
                let revision = job.revision.load(Ordering::Relaxed);
                for _ in 0..100 {
                    if !job.working.load(Ordering::Acquire)
                        || tab.authorize().is_err()
                        || revision != job.revision.load(Ordering::Relaxed)
                    {
                        break;
                    }
                    if let Some(i) = index
                        && !job
                            .view
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .workers[i - 1]
                            .phase
                            .live()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                tab.authorize()?;
                let job = self.job(&runs, &run)?;
                Ok(summarize(&job, worker_index(&job, worker.as_deref())?))
            }
            Action::Stop { run, worker } => {
                let job = self.job(&runs, &run)?;
                let index = worker_index(&job, worker.as_deref())?;
                job.stop(index.unwrap_or_default());
                Ok(summarize(&job, index))
            }
            Action::Delete { run, worker } => {
                let job = self.job(&runs, &run)?;
                if !job.scope.as_ref().is_some_and(|scope| scope.owned_by(tab)) {
                    return Err(refused("Choose a worker started by this tab."));
                }
                runs.delete_worker(&job, &worker)?;
                Ok(json!({"run":run,"deleted":worker}))
            }
            Action::Send {
                run,
                worker,
                message,
                include_previous,
            } => {
                if !valid_text(&message) || message.trim().is_empty() {
                    return Err(invalid("Provide a follow-up."));
                }
                let job = self.job(&runs, &run)?;
                let index = worker_index(&job, Some(&worker))?
                    .ok_or_else(|| invalid("Choose a worker."))?;
                engine::follow_up(
                    app,
                    job.clone(),
                    index,
                    message,
                    include_previous,
                    engine::FollowUp::FromTab(tab),
                )
                .await
                .map_err(|e| worker_error(index, e))?;
                tab.authorize()?;
                Ok(summarize(&job, Some(index)))
            }
        }
    }
}

impl Bridge {
    async fn location<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        project: Option<&str>,
    ) -> Result<(Option<String>, String), CommandError> {
        if project.is_none_or(|p| p == HERE) {
            return Ok((None, ProjectId::home().to_string()));
        }
        let projects = projects(app)?;
        let row = projects
            .list()
            .await
            .into_iter()
            .map(|r| crate::projects::view(&r))
            .find(|p| p.host_known && Some(p.id.as_str()) == project && !p.home)
            .ok_or_else(|| invalid("Choose a project from list."))?;
        Ok((row.host, row.id))
    }

    async fn list<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        policy: &Policy,
    ) -> Result<Value, CommandError> {
        let book = projects(app)?;
        let state = app.state::<crate::preflight::PreflightState>();
        let (preflight, _) = state.ready()?;
        let hosts = app.state::<crate::hosts::Hosts>();
        let names = crate::hosts::listed(hosts.book()?)
            .hosts
            .into_iter()
            .map(|h| (h.id, h.label))
            .collect::<HashMap<_, _>>();
        let mut destinations = Vec::new();
        let mut cache = HashMap::new();
        for entry in book
            .list()
            .await
            .into_iter()
            .filter(|e| e.host_known)
            .take(256)
        {
            let row = crate::projects::view(&entry);
            let host = &entry.project.host;
            if !cache.contains_key(&row.host) {
                let mut commands = Vec::new();
                if let Ok(inventory) = preflight.inventory_get(host).await {
                    for command in AgentCli::ALL.into_iter().filter_map(AgentCli::command) {
                        if policy.allows(row.host.as_deref(), command, false)
                            && inventory.probe(command).is_some_and(|v| {
                                v.status == tauminus_domain::preflight::CheckStatus::Found
                            })
                        {
                            commands.push(command);
                        }
                    }
                }
                cache.insert(row.host.clone(), commands);
            }
            let label = row
                .host
                .as_ref()
                .and_then(|id| names.get(id))
                .map_or("This computer", String::as_str);
            destinations.push(json!({"project":if row.home {HERE}else{&row.id},"hostId":row.host,"host":label,"name":if row.home {"Current tab"}else{&row.name},"path":if row.home{self.folder.as_ref().unwrap_or(&row.path)}else{&row.path},"workers":cache.get(&row.host)}));
        }
        let history = app.state::<Runs>();
        let current = history.history();
        let runs = self
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(_, v)| {
                v.upgrade()
                    .is_some_and(|job| current.iter().any(|entry| Arc::ptr_eq(entry, &job)))
            })
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>();
        Ok(
            json!({"destinations":destinations,"runs":runs,"families":{"Gemini":"agy"},"limit":MAX_WORKERS,"note":"Last scan. Connect SSH hosts before use. No automatic login."}),
        )
    }

    async fn dispatch<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        tab: &Arc<Tab>,
        batch: Batch,
    ) -> Result<Value, CommandError> {
        let projects = projects(app)?;
        let mut workers = Vec::new();
        if !(1..=MAX_WORKERS).contains(&batch.workers.len()) {
            return Err(invalid("Choose 1–6 workers."));
        }
        for (offset, spec) in batch.workers.into_iter().enumerate() {
            let position = offset + 1;
            let cli = builtin(&spec.cli).ok_or_else(|| {
                invalid(format!(
                    "Worker {position}: choose a CLI from list. For Gemini use agy."
                ))
            })?;
            if spec.task.trim().is_empty() {
                return Err(invalid(format!(
                    "Worker {position}: provide an explicit task."
                )));
            }
            tab.authorize()?;
            let (host_id, project_id) = self
                .location(app, spec.project.as_deref())
                .await
                .map_err(|e| worker_error(position, e))?;
            let target = Target {
                host_id,
                project_id,
                cli: cli.id().to_owned(),
                model: if spec.preset.is_some() && spec.model.is_empty() {
                    crate::cli_catalog::ASTRA_MODEL.to_owned()
                } else {
                    spec.model
                },
                worktree: spec.worktree,
                task: spec.task,
                full_access: false,
                fallback_models: spec.fallback_models,
                profile: spec.profile,
                preset: spec.preset,
                executable: None,
            };
            tab.worker(&target).map_err(|e| worker_error(position, e))?;
            workers.push(target);
        }
        let parent = Target {
            host_id: None,
            project_id: ProjectId::home().to_string(),
            cli: self.cli.id().to_owned(),
            model: String::new(),
            worktree: false,
            task: String::new(),
            full_access: false,
            fallback_models: vec![],
            profile: String::new(),
            preset: None,
            executable: None,
        };
        let plan = Plan {
            parent,
            workers,
            prompt: batch.prompt,
        };
        plan.check()?;
        let mut nodes = Vec::new();
        let mut destinations = Vec::new();
        let mut checked = PresetChecks::default();
        for (i, target) in std::iter::once(plan.parent).chain(plan.workers).enumerate() {
            if i > 0 {
                tab.worker(&target).map_err(|e| worker_error(i, e))?;
            }
            let mut dest = resolve(app, &projects, &target, i == 0, &mut checked)
                .await
                .map_err(|e| worker_error(i, e))?;
            if i == 0 {
                tab.authorize()?;
            } else {
                tab.worker(&target).map_err(|e| worker_error(i, e))?;
            }
            if dest.project.is_home()
                && let Some(folder) = &self.folder
            {
                if !valid_text(folder)
                    || folder.chars().any(char::is_control)
                    || !std::path::Path::new(folder).is_absolute()
                {
                    return Err(invalid("Check this tab's folder."));
                }
                dest.path.clone_from(folder);
            }
            let id = if i == 0 {
                "parent".to_owned()
            } else {
                format!("worker-{}", self.next_task.fetch_add(1, Ordering::Relaxed))
            };
            nodes.push(Node {
                target,
                id,
                phase: Phase::Queued,
                terminal: false,
                needs_input: false,
                queue_reason: (i > 0).then_some(WAIT_SLOT),
                output: String::new(),
                error: String::new(),
                events: vec![],
                path: dest.path.clone(),
                branch: String::new(),
                diff: String::new(),
                started_ms: now(),
                ended_ms: None,
            });
            destinations.push(dest);
        }
        let mut parent = nodes.remove(0);
        let count = nodes.len();
        parent.phase = Phase::Running;
        parent.event("Interactive parent. Replies are available to this tab.");
        let id = format!("{:016x}", rand::random::<u64>());
        let view = View {
            parent_key: Some(tab.owner.clone()),
            id: id.clone(),
            prompt: plan.prompt,
            parent,
            workers: nodes,
        };
        let scope = Scope::capture(tab, &view, &destinations[1..])?;
        let job = Arc::new(Job {
            scope: Some(scope),
            terminals: terminal::Group::default(),
            revision: 1.into(),
            view: Mutex::new(view),
            stop: destinations
                .iter()
                .map(|_| watch::channel(false).0)
                .collect(),
            working: true.into(),
        });
        app.state::<Runs>().insert(job.clone())?;
        {
            let mut jobs = self
                .jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            jobs.retain(|_, job| job.strong_count() > 0);
            jobs.insert(id.clone(), Arc::downgrade(&job));
        }
        if let Err(error) = tab.authorize() {
            job.stop(0);
            job.working.store(false, Ordering::Release);
            app.state::<Runs>()
                .history()
                .retain(|j| !Arc::ptr_eq(j, &job));
            return Err(error);
        }
        let tasks = job.edit(|view| {
            view.workers
                .iter()
                .map(|n| n.id.clone())
                .collect::<Vec<_>>()
        });
        tauri::async_runtime::spawn(engine::finish_run(job, projects, destinations, true));
        Ok(json!({"run":id,"next":"watch","workers":count,"tasks":tasks}))
    }
}

#[cfg(test)]
mod tests {
    use super::super::engine::FollowUp;
    use super::*;
    use tauminus_app::{LocalShells, SessionConfig, SessionManager};
    use tauminus_domain::agent_status::Source;

    fn live_tab() -> (Arc<Tab>, Arc<StreamHandle>) {
        let handle = Arc::new(StreamHandle::default());
        let tab = Arc::new(Tab {
            owner: crate::agents::AgentKeyView {
                host_id: None,
                instance: "local".into(),
                runtime_id: "parent-one".into(),
            },
            handle: Arc::downgrade(&handle),
            cli: AgentCli::ClaudeCode,
            policy: Policy::default(),
        });
        tab.policy.update(vec![]).unwrap();
        (tab, handle)
    }

    // Launch descriptions only. No PTY or agent is opened.
    fn automatic(tab: &Arc<Tab>) -> (Arc<Job>, Destination) {
        let mut job = super::super::tests::job("/example");
        let dest = Destination {
            host: HostRef::Local,
            label: "Local".into(),
            path: "/example".into(),
            cli: AgentCli::OpenCode,
            program: "/bin/opencode".into(),
            project: ProjectId::parse("one").unwrap(),
            origin: None,
            remote: None,
            pty: Some(terminal::Launch {
                shells: LocalShells::new(
                    Arc::new(tauminus_pty::NativePtyLauncher),
                    Arc::new(SessionManager::new(SessionConfig::default())),
                ),
                ssh: None,
                link: None,
                binding: None,
            }),
        };
        let scope = job.edit(|view| {
            view.parent_key = Some(tab.owner.clone());
            let worker = &mut view.workers[0].target;
            worker.task = "Read the tests".into();
            worker.fallback_models.clear();
            Scope::capture(tab, view, std::slice::from_ref(&dest)).unwrap()
        });
        Arc::get_mut(&mut job).unwrap().scope = Some(scope);
        (job, dest)
    }

    #[test]
    fn ending_a_parent_removes_only_its_runs_and_requests_stop() {
        let (tab, _handle) = live_tab();
        let (other, _other_handle) = live_tab();
        let (mine, _) = automatic(&tab);
        let (theirs, _) = automatic(&other);
        let manual = super::super::tests::job("/manual");
        let runs = Runs::default();
        for job in [&mine, &theirs, &manual] {
            runs.insert(job.clone()).unwrap();
        }
        runs.close_tab(&tab);
        assert!(mine.stopped(1));
        assert!(!theirs.stopped(1));
        assert!(!manual.stopped(1));
        let remaining = runs.history();
        assert_eq!(remaining.len(), 2);
        assert!(remaining.iter().all(|j| !Arc::ptr_eq(j, &mine)));
    }

    #[test]
    fn only_the_live_tab_can_delegate_and_follow_up_without_review() {
        let (tab, stream) = live_tab();
        let (job, dest) = automatic(&tab);
        job.check_launch(0).unwrap();
        job.check_launch(1).unwrap();
        let caller = FollowUp::FromTab(&tab);
        assert!(!caller.needs_review(&job, 1, &dest).unwrap());
        assert!(caller.needs_review(&job, 0, &dest).is_err());
        assert!(FollowUp::Manual.needs_review(&job, 1, &dest).unwrap());
        let (other, _other_stream) = live_tab();
        assert!(
            FollowUp::FromTab(&other)
                .needs_review(&job, 1, &dest)
                .is_err()
        );
        job.edit(|v| v.parent_key = None);
        assert!(job.check_launch(1).is_err());
        job.edit(|v| v.parent_key = Some(tab.owner.clone()));
        drop(stream);
        assert!(job.check_launch(1).is_err());
        assert!(caller.needs_review(&job, 1, &dest).is_err());
    }

    #[test]
    fn five_workers_have_one_parent_and_a_disabled_worker_blocks_the_batch() {
        let (tab, _stream) = live_tab();
        let (job, _) = automatic(&tab);
        let mut destinations: Vec<_> = (0..5).map(|_| automatic(&tab).1).collect();
        job.edit(|v| {
            let sample = v.workers[0].clone();
            v.workers = destinations
                .iter_mut()
                .enumerate()
                .map(|(i, dest)| {
                    let mut node = sample.clone();
                    node.id = format!("worker-{}", i + 1);
                    node.target.cli = AgentCli::Antigravity.id().into();
                    dest.cli = AgentCli::Antigravity;
                    dest.program = "/bin/agy".into();
                    node
                })
                .collect();
            let scope = Scope::capture(&tab, v, &destinations).unwrap();
            assert_eq!(scope.workers.len(), 5);
            for i in 1..=5 {
                scope.check(v, i).unwrap();
            }
            v.workers[3].target.cli = "codex".into();
            destinations[3].cli = AgentCli::Codex;
            destinations[3].program = "/bin/codex".into();
            tab.policy
                .update(vec![Rule {
                    host_id: None,
                    command: "codex".into(),
                    enabled: false,
                    role: "both".into(),
                }])
                .unwrap();
            let error = Scope::capture(&tab, v, &destinations).err().unwrap();
            assert!(error.message.starts_with("Worker 4:"));
            assert!(error.message.contains("codex"));
        });
    }

    #[test]
    fn role_changes_after_resolution_block_queued_starts_and_follow_ups() {
        let (tab, _stream) = live_tab();
        let settings = tab.policy.clone();
        let (job, dest) = automatic(&tab);
        for (command, enabled, role) in [
            ("opencode", false, "worker"),
            ("opencode", true, "parent"),
            ("claude", true, "worker"),
            ("claude", false, "both"),
        ] {
            settings
                .update(vec![Rule {
                    host_id: None,
                    command: command.into(),
                    enabled,
                    role: role.into(),
                }])
                .unwrap();
            let err = job.edit(|v| {
                Scope::capture(&tab, v, std::slice::from_ref(&dest))
                    .err()
                    .unwrap()
            });
            assert!(err.message.starts_with("Worker 1:"));
            assert!(job.check_launch(1).is_err());
            assert!(
                FollowUp::FromTab(&tab)
                    .needs_review(&job, 1, &dest)
                    .is_err()
            );
        }
        settings.update(vec![]).unwrap();
        job.check_launch(1).unwrap();
        job.stop(1);
        assert!(job.check_launch(1).is_err());
    }

    #[test]
    fn follow_up_rejects_a_changed_or_headless_destination() {
        let (tab, _stream) = live_tab();
        let (job, mut dest) = automatic(&tab);
        let caller = FollowUp::FromTab(&tab);
        dest.program = "/other/opencode".into();
        assert!(caller.needs_review(&job, 1, &dest).is_err());
        dest.program = "/bin/opencode".into();
        dest.path = "/other".into();
        assert!(caller.needs_review(&job, 1, &dest).is_err());
        dest.path = "/example".into();
        dest.pty = None;
        assert!(caller.needs_review(&job, 1, &dest).is_err());
        assert!(job.edit(|v| Scope::capture(&tab, v, &[dest])).is_err());
    }

    #[test]
    fn ssh_follow_up_requires_the_original_live_binding() {
        let (tab, _stream) = live_tab();
        let (mut job, mut dest) = automatic(&tab);
        let (link, receiver) = watch::channel(());
        dest.host = HostRef::Saved(tauminus_domain::HostId::parse("build").unwrap());
        let launch = dest.pty.as_mut().unwrap();
        launch.link = Some(tauminus_app::ports::AgentLink(receiver, None));
        launch.binding = Some("first".into());
        let scope = job.edit(|v| {
            v.workers[0].target.host_id = Some("build".into());
            Scope::capture(&tab, v, std::slice::from_ref(&dest)).unwrap()
        });
        Arc::get_mut(&mut job).unwrap().scope = Some(scope);
        let caller = FollowUp::FromTab(&tab);
        assert!(!caller.needs_review(&job, 1, &dest).unwrap());
        dest.pty.as_mut().unwrap().binding = Some("changed".into());
        assert!(caller.needs_review(&job, 1, &dest).is_err());
        dest.pty.as_mut().unwrap().binding = Some("first".into());
        drop(link);
        assert!(caller.needs_review(&job, 1, &dest).is_err());
    }

    #[test]
    fn no_automatic_escalation_or_provider_fallback_and_manual_consent_stays_explicit() {
        let (tab, _stream) = live_tab();
        let (job, dest) = automatic(&tab);
        let target = job.node(1, |n| n.target.clone());
        let changes: [fn(&mut Target); 6] = [
            |t| t.full_access = true,
            |t| t.profile = "unknown".into(),
            |t| t.fallback_models.push("other/paid".into()),
            |t| t.executable = Some("/custom".into()),
            |t| t.host_id = Some("other".into()),
            |t| t.cli = "custom".into(),
        ];
        for change in changes {
            job.node(1, |n| {
                n.target.clone_from(&target);
                change(&mut n.target);
            });
            assert!(job.check_launch(1).is_err());
            assert!(
                FollowUp::FromTab(&tab)
                    .needs_review(&job, 1, &dest)
                    .is_err()
            );
        }
        let manual = super::super::tests::job("/example");
        for full in [false, true] {
            manual.node(1, |n| n.target.full_access = full);
            assert!(FollowUp::Manual.needs_review(&manual, 1, &dest).unwrap());
            assert!(
                FollowUp::FromTab(&tab)
                    .needs_review(&manual, 1, &dest)
                    .is_err()
            );
        }
    }

    #[test]
    fn guide_preserves_supervised_arguments_and_never_attaches_to_headless_commands() {
        let mut codex = LaunchPlan {
            cli: AgentCli::Codex,
            mode: Some(AgentMode::Supervised),
            argv: [
                "guard",
                "codex-supervised",
                "--codex",
                "/bin/codex",
                "--",
                "resume",
                "id",
            ]
            .map(str::to_owned)
            .to_vec(),
            env: vec![],
            status: Source::Screen,
        };
        assert!(interactive(&codex));
        let original = codex.argv.clone();
        add_guide(&mut codex);
        assert_eq!(codex.argv, original);
        assert_eq!(codex.env, [("TAUMINUS_WORKER_GUIDE", TIP.to_owned())]);
        for arg in ["exec", "e", "review", "--config", "--cd", "--profile"] {
            codex.argv.truncate(5);
            codex.argv.push(arg.to_owned());
            assert!(!interactive(&codex));
        }
        let mut claude = LaunchPlan {
            cli: AgentCli::ClaudeCode,
            mode: Some(AgentMode::Supervised),
            argv: ["claude", "--permission-mode", "default", "--", "user text"]
                .map(str::to_owned)
                .to_vec(),
            env: vec![],
            status: Source::Screen,
        };
        assert!(interactive(&claude));
        add_guide(&mut claude);
        assert_eq!(
            claude.argv,
            [
                "claude",
                "--permission-mode",
                "default",
                "--append-system-prompt",
                TIP,
                "--",
                "user text",
            ]
        );
        for arg in ["--print", "-p", "--append-system-prompt"] {
            claude.argv.truncate(3);
            claude.argv.push(arg.to_owned());
            assert!(!interactive(&claude));
        }
    }

    #[test]
    fn scopes_roles_by_host_and_rejects_shells_and_mode_overrides() {
        let policy = Policy::default();
        assert!(!policy.allows(None, "claude", true));
        policy
            .update(vec![Rule {
                host_id: Some("test".into()),
                command: "agy".into(),
                enabled: true,
                role: "parent".into(),
            }])
            .unwrap();
        assert!(policy.allows(None, "agy", false));
        assert!(!policy.allows(Some("test"), "agy", false));
        assert!(policy.allows(Some("test"), "agy", true));
        assert!(!policy.allows(None, "opencode", true));
        assert_eq!(builtin("agy"), Some(AgentCli::Antigravity));
        assert!(builtin("gemini").is_none() && builtin("sh").is_none());
        let mut request = json!({"action":"run","plan":{"prompt":"Review","workers":[{"cli":"agy","task":"Read tests"}]}});
        assert!(serde_json::from_value::<Action>(request.clone()).is_ok());
        for key in ["fullAccess", "argv", "executable", "hostId", "folder"] {
            request["plan"]["workers"][0][key] = json!(true);
            assert!(serde_json::from_value::<Action>(request.clone()).is_err());
            request["plan"]["workers"][0]
                .as_object_mut()
                .unwrap()
                .remove(key);
        }
    }
}
