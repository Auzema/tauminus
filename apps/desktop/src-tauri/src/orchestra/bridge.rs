// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A local interactive parent delegates through the Studio process. Its
//! short-lived capability only addresses jobs created by the same tab.
use super::*;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;
use tauminus_app::agents::StreamHandle;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;

const HERE: &str = "here";
const TIP: &str = "For worker delegation inside Tauminus Studio, read the built-in docs first. Run & $env:TAUMINUS_WORKER docs in PowerShell or \"$TAUMINUS_WORKER\" docs in Bash. Use this helper exclusively for Studio delegation, including SSH hosts. Gemini workers use agy. Discover models before choosing. Use run --notify in a background tool (run_in_background=true) so the task can notify you automatically. Do other work while it runs. Check the returned worker IDs and replies. Keep TAUMINUS_PARENT private.";

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(super) struct Rule {
    host_id: Option<String>,
    command: String,
    enabled: bool,
    role: String,
}

#[derive(Default)]
pub(crate) struct Policy(Mutex<Option<Vec<Rule>>>);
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
    owner: Option<crate::agents::AgentKeyView>,
    next_task: AtomicU64,
    listener: TcpListener,
    grant: String,
    cli: AgentCli,
    folder: Option<String>,
    jobs: Mutex<HashMap<String, std::sync::Weak<Job>>>,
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
    Send {
        run: String,
        worker: String,
        message: String,
    },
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
    let workers:Vec<_>=view.workers.iter().enumerate().filter(|(i,_)|which.is_none_or(|w|w==*i+1)).map(|(_,n)|{
        json!({"id":n.id,"cli":n.target.cli,"model":n.target.model,"hostId":n.target.host_id,
               "path":n.path,"branch":n.branch,"phase":n.phase,"events":n.events,"error":n.error,"reply":n.output,"needsInput":job.terminals.attention(&n.id)})
    }).collect();
    let active = which.map_or_else(|| view.active(), |w| view.workers[w - 1].phase.live());
    json!({"run":view.id,"active":active,"workers":workers})
}

fn collect(job: &Job) -> Value {
    let notices = job.terminals.take();
    let mut result = summarize(job, None);
    result["messages"] = Value::Array(notices);
    result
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
        plan: &mut tauminus_agents::LaunchPlan,
        folder: Option<&str>,
    ) -> Option<Self> {
        let cli = plan.cli;
        if !app
            .try_state::<Policy>()?
            .allows(None, cli.command()?, true)
        {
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
        let grant = format!(
            "{:032x}{:032x}",
            rand::random::<u128>(),
            rand::random::<u128>()
        );
        let address = format!("{}:{}", listener.local_addr().ok()?.port(), grant);
        plan.env
            .push(("TAUMINUS_WORKER", path.to_str()?.to_owned()));
        plan.env.push(("TAUMINUS_PARENT", address));
        if cli == AgentCli::ClaudeCode {
            let position = plan
                .argv
                .iter()
                .position(|arg| arg == "--")
                .unwrap_or(plan.argv.len());
            plan.argv.splice(
                position..position,
                ["--append-system-prompt".to_owned(), TIP.to_owned()],
            );
        }
        Some(Self {
            owner: None,
            next_task: AtomicU64::new(1),
            listener,
            grant,
            cli,
            folder: folder.map(str::to_owned),
            jobs: Mutex::default(),
        })
    }

    pub(crate) fn serve<R: tauri::Runtime>(
        mut self,
        app: tauri::AppHandle<R>,
        handle: Arc<StreamHandle>,
        owner: crate::agents::AgentKeyView,
    ) {
        self.owner = Some(owner);
        let bridge = Arc::new(self);
        tauri::async_runtime::spawn(async move {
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
                let (session, app, handle) = (bridge.clone(), app.clone(), handle.clone());
                tauri::async_runtime::spawn(async move {
                    let _permit = permit;
                    session.receive(socket, &app, &handle).await;
                });
            }
            for job in bridge
                .jobs
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .values()
                .filter_map(std::sync::Weak::upgrade)
            {
                if job.working.load(Ordering::Acquire) {
                    job.stop(0);
                }
            }
        });
    }

    fn authorize<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        handle: &StreamHandle,
    ) -> Result<(), CommandError> {
        if handle.has_ended()
            || !app
                .state::<Policy>()
                .allows(None, self.cli.command().unwrap_or_default(), true)
        {
            return Err(refused("This parent has ended or its role was disabled."));
        }
        Ok(())
    }

    async fn receive<R: tauri::Runtime>(
        &self,
        mut socket: TcpStream,
        app: &tauri::AppHandle<R>,
        handle: &StreamHandle,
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
        let Ok(mut message) = serde_json::from_slice::<Value>(&data) else {
            return;
        };
        if message["grant"].as_str() != Some(&self.grant) {
            return;
        }
        let result = match serde_json::from_value::<Action>(message["request"].take()) {
            Ok(action) => self.execute(app, handle, action).await,
            Err(_) => Err(invalid("Invalid worker request. See docs.")),
        };
        let output = result
            .unwrap_or_else(|e| json!({"error":e.message}))
            .to_string();
        let _ = timeout(Duration::from_secs(5), socket.write_all(output.as_bytes())).await;
    }

    fn job(&self, id: &str) -> Result<Arc<Job>, CommandError> {
        self.jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .and_then(std::sync::Weak::upgrade)
            .ok_or_else(|| invalid("No such run in this tab."))
    }

    async fn execute<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        handle: &StreamHandle,
        action: Action,
    ) -> Result<Value, CommandError> {
        self.authorize(app, handle)?;
        let policy = app.state::<Policy>();
        match action {
            Action::List => self.list(app, &policy).await,
            Action::Models { cli, project } => {
                let (host, _) = self.location(app, project.as_deref()).await?;
                if !policy.allows(host.as_deref(), &cli, false)
                    || !matches!(cli.as_str(), "agy" | "opencode" | "codex")
                {
                    return Err(refused("Select an enabled CLI with a model catalog."));
                }
                let state = app.state::<crate::preflight::PreflightState>();
                let models = crate::cli_catalog::worker_models(&state, host, &cli).await?;
                Ok(json!({"cli":cli,"models":models}))
            }
            Action::Run { plan } => self.dispatch(app, handle, plan).await,
            Action::Check { run } => {
                let job = self.job(&run)?;
                Ok(collect(&job))
            }
            Action::Watch { run, batch } => {
                let job = self.job(&run)?;
                job.terminals.wait(&job, batch).await;
                self.authorize(app, handle)?;
                Ok(collect(&job))
            }
            Action::Read { run, worker } => {
                let job = self.job(&run)?;
                Ok(summarize(&job, worker_index(&job, worker.as_deref())?))
            }
            Action::Wait { run, worker } => {
                let job = self.job(&run)?;
                let index = worker_index(&job, worker.as_deref())?;
                let revision = job.revision.load(Ordering::Relaxed);
                for _ in 0..100 {
                    if !job.working.load(Ordering::Acquire)
                        || handle.has_ended()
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
                self.authorize(app, handle)?;
                Ok(summarize(&job, index))
            }
            Action::Stop { run, worker } => {
                let job = self.job(&run)?;
                let index = worker_index(&job, worker.as_deref())?;
                job.stop(index.unwrap_or_default());
                Ok(summarize(&job, index))
            }
            Action::Send {
                run,
                worker,
                message,
            } => {
                if !valid_text(&message) || message.trim().is_empty() {
                    return Err(invalid("Provide a follow-up."));
                }
                let job = self.job(&run)?;
                let index = worker_index(&job, Some(&worker))?
                    .ok_or_else(|| invalid("Choose a worker."))?;
                let target = job.node(index, |n| n.target.clone());
                if !policy.allows(
                    target.host_id.as_deref(),
                    AgentCli::from_id(&target.cli)
                        .and_then(AgentCli::command)
                        .unwrap_or_default(),
                    false,
                ) {
                    return Err(refused("The worker is no longer enabled."));
                }
                engine::follow_up(app, job.clone(), index, message).await?;
                if handle.has_ended() {
                    job.stop(index);
                }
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
        let runs = self
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .iter()
            .filter(|(_, v)| v.strong_count() > 0)
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>();
        Ok(
            json!({"destinations":destinations,"runs":runs,"families":{"Gemini":"agy"},"limit":MAX_WORKERS,"note":"Last scan. Connect SSH hosts before use. No automatic login."}),
        )
    }

    async fn dispatch<R: tauri::Runtime>(
        &self,
        app: &tauri::AppHandle<R>,
        handle: &StreamHandle,
        batch: Batch,
    ) -> Result<Value, CommandError> {
        let projects = projects(app)?;
        let policy = app.state::<Policy>();
        let mut workers = Vec::new();
        if !(1..=MAX_WORKERS).contains(&batch.workers.len()) {
            return Err(invalid("Choose 1–6 workers."));
        }
        for spec in batch.workers {
            let cli = builtin(&spec.cli)
                .ok_or_else(|| invalid("Choose a worker command from list. For Gemini use agy."))?;
            let (host_id, project_id) = self.location(app, spec.project.as_deref()).await?;
            if !policy.allows(host_id.as_deref(), &spec.cli, false) || spec.task.trim().is_empty() {
                return Err(refused(
                    "Each worker needs an enabled role and an explicit task.",
                ));
            }
            workers.push(Target {
                host_id,
                project_id,
                cli: cli.id().to_owned(),
                model: spec.model,
                worktree: spec.worktree,
                task: spec.task,
                full_access: false,
                fallback_models: spec.fallback_models,
                profile: spec.profile,
                executable: None,
            });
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
            executable: None,
        };
        let plan = Plan {
            parent,
            workers,
            prompt: batch.prompt,
        };
        plan.check()?;
        let mut review = format!(
            "Allow this {} tab to start {} workers? Workers can use paid providers, run tools and edit files. Tasks and replies travel between the listed hosts and this tab.\n\nGoal {:?}",
            self.cli.name(),
            plan.workers.len(),
            plan.prompt
        );
        let mut nodes = Vec::new();
        let mut destinations = Vec::new();
        let mut reviewed = Vec::<(String, Vec<(String, String)>)>::new();
        for (i, target) in std::iter::once(plan.parent).chain(plan.workers).enumerate() {
            let mut dest = resolve(app, &projects, &target, i == 0).await?;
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
            if i > 0 {
                let mut shared = target.clone();
                shared.task.clear();
                let mut line = String::new();
                review_line(&mut line, "Worker", &dest, &shared);
                // Keep distinct worktree paths and destinations visible. Group
                // only byte-for-byte equal, fully reviewed launch descriptions.
                if let Some((_, tasks)) = reviewed.iter_mut().find(|(label, _)| label == &line) {
                    tasks.push((id.clone(), target.task.clone()));
                } else {
                    reviewed.push((line, vec![(id.clone(), target.task.clone())]));
                }
            }
            nodes.push(Node {
                target,
                id,
                phase: Phase::Queued,
                terminal: false,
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
        for (group, tasks) in reviewed {
            review.push_str(&group);
            for (id, task) in tasks {
                let _ = writeln!(review, "{id} · {task:?}");
            }
        }
        approve(app, review, false).await?;
        self.authorize(app, handle)?;
        if nodes.iter().skip(1).any(|n| {
            !policy.allows(
                n.target.host_id.as_deref(),
                AgentCli::from_id(&n.target.cli)
                    .and_then(AgentCli::command)
                    .unwrap_or_default(),
                false,
            )
        }) {
            return Err(refused("Worker permissions changed during review."));
        }
        let mut parent = nodes.remove(0);
        let count = nodes.len();
        parent.phase = Phase::Running;
        parent.event("Interactive parent. Replies are available to this tab.");
        let id = format!("{:016x}", rand::random::<u64>());
        let job = Arc::new(Job {
            terminals: terminal::Group::default(),
            revision: 1.into(),
            view: Mutex::new(View {
                parent_key: self.owner.clone(),
                id: id.clone(),
                prompt: plan.prompt,
                parent,
                workers: nodes,
            }),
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
        if handle.has_ended() {
            job.stop(0);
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
    use super::*;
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
