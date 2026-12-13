// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use nix::sys::socket::{getsockopt, sockopt::PeerPidfd};
use nix::unistd::geteuid;
use std::collections::{HashMap, HashSet};
use std::os::unix::{fs::symlink, net::UnixStream};
use std::path::PathBuf;
use std::process::Stdio;
use tauminus_agents::{TmuxAgentRuntime, runtime::run_channel_ticket};
use tauminus_app::agents::{
    AgentError, AgentSessions, StartRequest,
    run_requests::{RunOperation, RunOutcome, RunReceiver},
};
use tauminus_app::ports::{AgentInventory, AgentLink, FoundAgent, InventoryError};
use tauminus_app::{HostBook, Projects, SessionConfig, SessionManager};
use tauminus_domain::agent_launch::AgentMode;
use tauminus_domain::{
    Host, Label, OrchestrationError, OrchestrationGrant, ProjectId, ProjectOrigin, SessionKey,
};
use tauminus_store::{JsonHostStore, JsonProjectStore};
use tokio::process::Command;

// Preflight selects these local fixtures in place of invoking an external coding agent.
struct FixtureAgents(String);

impl AgentInventory for FixtureAgents {
    fn find<'a>(
        &'a self,
        _: &'a HostRef,
        cli: AgentCli,
    ) -> BoxFuture<'a, Result<Option<FoundAgent>, InventoryError>> {
        Box::pin(async move {
            Ok(
                matches!(cli, AgentCli::ClaudeCode | AgentCli::Codex).then(|| FoundAgent {
                    executable: self.0.clone(),
                    version: (cli == AgentCli::Codex).then(|| "0.143.0".into()),
                }),
            )
        })
    }

    fn refresh<'a>(
        &'a self,
        host: &'a HostRef,
        cli: AgentCli,
    ) -> BoxFuture<'a, Result<Option<FoundAgent>, InventoryError>> {
        self.find(host, cli)
    }
}

struct PrivateTmux(PathBuf);

impl Drop for PrivateTmux {
    fn drop(&mut self) {
        if self.0.exists() {
            let _ = std::process::Command::new("timeout")
                .args(["3", "tmux", "-S"])
                .arg(&self.0)
                .arg("kill-server")
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

impl PrivateTmux {
    async fn live_panes(&self) -> HashMap<String, u32> {
        let out = Command::new("tmux")
            .arg("-S")
            .arg(&self.0)
            .args([
                "list-panes",
                "-a",
                "-F",
                "#{pane_id} #{pane_pid} #{pane_dead}",
            ])
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout)
            .unwrap()
            .lines()
            .map(|line| {
                let mut fields = line.split_whitespace();
                let pane = fields.next().unwrap().to_owned();
                let pid = fields.next().unwrap().parse().unwrap();
                assert_eq!(fields.next(), Some("0"), "dead pane {pane}");
                (pane, pid)
            })
            .collect()
    }
}

async fn saved_project(
    fixture: &Fixture,
    ssh: &Arc<SshHosts>,
    root: &Path,
) -> (Projects, ProjectId) {
    fs::create_dir(root).unwrap();
    for args in [
        &["init", "--quiet"][..],
        &[
            "config",
            "--local",
            "tauminus.worktreeSetup",
            r#"["/bin/sh","-c","case \"$PWD\" in *-public-partial) echo private-setup-detail >&2; exit 23 ;; esac; : > prepared"]"#,
        ],
        &[
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--no-gpg-sign",
            "--allow-empty",
            "-qm",
            "initial",
        ],
    ] {
        let status = Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .kill_on_drop(true)
            .status()
            .await
            .unwrap();
        assert!(status.success(), "git {args:?} exited with {status}");
    }
    let hosts = Arc::new(
        HostBook::open(Arc::new(JsonHostStore::new(
            fixture.home.path("hosts.json"),
        )))
        .await
        .unwrap(),
    );
    let login = &fixture.source.login;
    let host = Host::new(
        login.host.clone(),
        Label::parse("Worker fixture").unwrap(),
        login.target.destination.host.clone(),
    );
    hosts.edit(|book| book.put_host(host)).await.unwrap();
    let projects = Projects::open(
        Arc::new(JsonProjectStore::new(fixture.home.path("projects.json"))),
        ssh.clone(),
        ssh.clone(),
        hosts,
        None,
    )
    .await
    .unwrap();
    let project = projects
        .add(
            HostRef::Saved(login.host.clone()),
            root.to_str().unwrap(),
            None,
            ProjectOrigin::Manual,
        )
        .await
        .unwrap();
    (projects, project.project.id)
}

#[tokio::test]
#[ignore = "requires unprivileged Linux, SO_PEERPIDFD, loopback sshd, tmux and git"]
async fn five_public_worker_requests_start_five_live_supervised_processes() {
    assert!(
        !geteuid().is_root(),
        "run the SSH fixture as an ordinary user"
    );
    let (probe, _peer) = UnixStream::pair().unwrap();
    drop(getsockopt(&probe, PeerPidfd).expect("the live run channel needs SO_PEERPIDFD"));
    timeout(Duration::from_secs(210), exercise_workers())
        .await
        .expect("the private parent and five workers must finish the protocol before the deadline");
}

async fn exercise_workers() {
    let fixture = private_host()
        .await
        .expect("the live run test needs sshd and tmux");
    let tmux = PrivateTmux(fixture.home.path(&format!("tmux-{}/default", geteuid())));
    let (ssh, _connection) = connect(&fixture.source, &fixture.connector).await;
    let ssh = Arc::new(ssh);
    let host = HostRef::Saved(fixture.source.login.host.clone());
    let checkouts = fixture.home.path("checkouts");
    fs::create_dir(&checkouts).unwrap();
    fs::set_permissions(&checkouts, fs::Permissions::from_mode(0o700)).unwrap();
    let root = checkouts.join("project");
    let (projects, project) = saved_project(&fixture, &ssh, &root).await;
    let program = fixture.home.path("fixture-agent");
    fs::write(&program, include_str!("../fixtures/m5-run-workers.sh")).unwrap();
    fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
    // Workers can find the real client even though only the parent adds it to PATH.
    symlink(
        fixture
            .home
            .path(HELPER_FOLDER)
            .join(HELPER_VERSION)
            .join(HELPER_FILE),
        root.join("fixture-tauminus"),
    )
    .unwrap();
    let sessions = Arc::new(AgentSessions::new(
        Arc::new(TmuxAgentRuntime::new(
            Arc::new(FixtureAgents(program.to_str().unwrap().into())),
            ssh.clone(),
        )),
        Arc::new(SessionManager::new(SessionConfig::default())),
        || HostTime(0),
    ));
    let (_link_owner, lifetime) = watch::channel(());
    let link = AgentLink(lifetime, None);
    let mut checkout = projects
        .orchestration_checkout(&project, &host, None)
        .await
        .unwrap();
    checkout.policy.reviewed_launch = Some(tauminus_app::agents::ReviewedParentLaunch {
        cli: AgentCli::ClaudeCode,
        mode: AgentMode::Supervised,
        agent: FoundAgent {
            executable: program.to_str().unwrap().into(),
            version: None,
        },
        args: Vec::new(),
    });
    let request = StartRequest {
        host: host.clone(),
        cli: AgentCli::ClaudeCode,
        mode: AgentMode::Supervised,
        project: Some(project.clone()),
        folder: Some(checkout.path.as_str().to_owned()),
        args: Vec::new(),
        executable: None,
        orchestration: Some(std::mem::take(&mut checkout.policy)),
    };
    let (parent, receiver) = sessions
        .start_with_run_receiver(
            request,
            Some(link.clone()),
            checkout.take_checked_checkout(),
            run_channel_ticket().unwrap(),
        )
        .await
        .unwrap();
    let mut receiver = receiver.expect("the original checked SSH launch registers its receiver");
    let grant = sessions.orchestration_grant(&parent).unwrap();
    assert!(sessions.orchestration_active(&parent));
    let binding = ssh.login_binding(&fixture.source.login.host).await.unwrap();
    assert_eq!(grant.host_binding.as_ref(), Some(&binding));
    fs::write(root.join("receiver-ready"), []).unwrap();
    check_requested_worktrees(&mut receiver, &sessions, &projects, &root).await;
    let workers = start_requested_workers(&mut receiver, &sessions, &projects, &grant, &link).await;
    wait_for(&root.join("parent-denied")).await;
    drop(receiver);
    // Dropping the request consumer shuts down only the original registration.
    timeout(Duration::from_secs(5), async {
        while sessions.orchestration_active(&parent) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the disconnected CLI must no longer appear active");

    check_live_workers(workers, &sessions, &grant, &tmux, &root).await;
}

async fn check_requested_worktrees(
    receiver: &mut RunReceiver,
    sessions: &AgentSessions,
    projects: &Projects,
    root: &Path,
) {
    for (name, run_setup) in [
        ("public-setup", true),
        ("public-skip", false),
        ("public-partial", true),
        ("public-unconfirmed", false),
        ("public-existing", false),
        ("public-residue", false),
    ] {
        let delivery = timeout(Duration::from_secs(20), receiver.next())
            .await
            .expect("the parent CLI requests its task worktree")
            .expect("the original parent remains registered");
        assert_eq!(
            delivery.request.operation(),
            &RunOperation::CreateWorktree {
                name: name.to_owned(),
                run_setup,
            }
        );
        let created = projects
            .create_received_worktree(sessions, &delivery.request)
            .await;
        let path = root.with_file_name(format!("project-task-{name}"));
        if matches!(name, "public-existing" | "public-residue") {
            let error = created.unwrap_err();
            let expected = if name == "public-existing" {
                RunOutcome::Refused
            } else {
                RunOutcome::Unconfirmed
            };
            assert_eq!(RunOutcome::from(&error), expected, "{error}");
            assert!(!path.exists());
            delivery.reply(RunOutcome::from(&error));
            continue;
        }
        if name == "public-partial" {
            let error = created.unwrap_err();
            assert!(
                matches!(&error, tauminus_app::TaskWorktreeError::CreatedSetup { branch, path: checkout, .. }
                if branch == "task/public-partial" && Path::new(checkout.as_str()) == path)
            );
            assert!(path.join(".git").is_file());
            assert!(!path.join("prepared").exists());
            delivery.reply(RunOutcome::from(&error));
            continue;
        }
        let created = created.unwrap();
        assert_eq!(Path::new(created.worktree.path.as_str()), path);
        assert_eq!(created.worktree.branch, format!("task/{name}"));
        assert_eq!(path.join("prepared").exists(), run_setup);
        if name == "public-unconfirmed" {
            drop(delivery);
        } else {
            delivery.reply(RunOutcome::Completed);
        }
    }
}

async fn start_requested_workers(
    receiver: &mut RunReceiver,
    sessions: &AgentSessions,
    projects: &Projects,
    grant: &OrchestrationGrant,
    link: &AgentLink,
) -> HashSet<SessionKey> {
    let mut workers = HashSet::new();
    for mode in [AgentMode::Supervised; 5]
        .into_iter()
        .chain([AgentMode::FullAccess])
    {
        let delivery = timeout(Duration::from_secs(20), receiver.next())
            .await
            .expect("the parent CLI sends its next request")
            .expect("registered parent is live");
        let request = &delivery.request;
        assert_eq!(
            request.operation(),
            &RunOperation::StartWorker {
                cli: AgentCli::Codex,
                requested_mode: Some(mode)
            }
        );
        assert_eq!(&request.caller().grant(sessions).unwrap(), grant);
        let checked = projects
            .received_worker_checkout(sessions, request)
            .await
            .unwrap();
        let result = request
            .start_worker(sessions, Some(link.clone()), checked)
            .await;
        if mode == AgentMode::FullAccess {
            assert!(
                matches!(
                    result,
                    Err(AgentError::Orchestration(
                        OrchestrationError::ModeExceedsParent
                    ))
                ),
                "escalation got {result:?}"
            );
            delivery.reply(RunOutcome::Refused);
        } else {
            assert!(workers.insert(result.expect("authorized worker starts in tmux")));
            delivery.reply(RunOutcome::Completed);
        }
    }
    workers
}

async fn check_live_workers(
    workers: HashSet<SessionKey>,
    sessions: &AgentSessions,
    grant: &OrchestrationGrant,
    tmux: &PrivateTmux,
    root: &Path,
) {
    assert_eq!(sessions.rows().len(), 6);
    let panes = tmux.live_panes().await;
    assert_eq!(
        panes.len(),
        6,
        "only the parent and its five workers are running"
    );
    let mut pids = HashSet::new();
    for worker in workers {
        let row = sessions.row(&worker).unwrap();
        assert_eq!(worker.host, grant.host_id);
        assert_eq!(row.project.as_ref(), Some(&grant.project_id));
        assert_eq!(row.launch_mode, Some(AgentMode::Supervised));
        assert!(sessions.orchestration_grant(&worker).is_none());
        let marker = root.join(format!("worker-{}", row.agent.unwrap().as_str()));
        wait_for(&marker).await;
        let pid: u32 = fs::read_to_string(marker).unwrap().trim().parse().unwrap();
        assert!(pids.insert(pid), "each worker has its own process");
        assert_eq!(panes[&format!("%{}", row.pane.unwrap().0)], pid);
        let process = Path::new("/proc").join(pid.to_string());
        assert_eq!(fs::read_link(process.join("cwd")).unwrap(), root);
        let argv = fs::read(process.join("cmdline")).unwrap();
        assert!(
            argv.ends_with(b"\0--ask-for-approval\0untrusted\0--sandbox\0workspace-write\0"),
            "worker {pid} must run with the supervised Codex flags"
        );
    }
    assert_eq!(pids.len(), 5);
}
