// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{Destination, Job, Node, Phase, Plan, Request, Target, View, engine, now};
use serde_json::json;
use std::sync::Arc;
use tauminus_app::{HostBook, Projects};
use tauminus_domain::{HostRef, ProjectId};
use tauminus_pty::LocalHost;
use tauminus_store::{JsonHostStore, JsonProjectStore};

fn sample(cli: &str) -> Target {
    serde_json::from_value(json!({"cli":cli,"projectId":"one","hostId":null})).unwrap()
}

#[test]
fn requests_cannot_override_launch_destinations_or_modes() {
    let mut plan = Plan {
        parent: sample("claude-code"),
        workers: vec![sample("opencode")],
        prompt: "Audit the tests".into(),
    };
    assert!(plan.check().is_ok());
    plan.workers[0].full_access = true;
    assert!(plan.check().is_err());
    plan.parent.full_access = true;
    assert!(plan.check().is_ok());
    plan.workers[0].host_id = Some("remote".into());
    assert!(plan.check().is_err());
    plan.workers[0].full_access = false;
    plan.workers[0].model = "first/one".into();
    plan.workers[0].fallback_models = vec!["first/alias".into()];
    assert!(plan.check().is_err());
    plan.workers[0].fallback_models = vec!["second/two".into()];
    assert!(plan.check().is_ok());
    plan.workers[0].model = "--not-a-model".into();
    assert!(plan.check().is_err());
    let extra = json!({"action":"start","plan":{"prompt":"test","parent":sample("codex"),
        "workers":[{"cli":"codex","projectId":"one","argv":["--extra"]}]}});
    assert!(serde_json::from_value::<Request>(extra).is_err());
}

fn test_node(id: &str, target: Target, root: &str) -> Node {
    Node {
        target,
        id: id.to_owned(),
        phase: Phase::Queued,
        terminal: false,
        output: String::new(),
        error: String::new(),
        events: Vec::new(),
        path: root.into(),
        branch: String::new(),
        diff: String::new(),
        started_ms: now(),
        ended_ms: None,
    }
}

pub(super) fn job(root: &str) -> Arc<Job> {
    let mut worker = sample("opencode");
    worker.model = "first/coder".into();
    worker.fallback_models = vec!["second/coder".into()];
    Arc::new(Job {
        terminals: Default::default(),
        revision: 1.into(),
        view: std::sync::Mutex::new(View {
            parent_key: None,
            id: "test".into(),
            prompt: "Fix the test".into(),
            parent: test_node("parent", sample("claude-code"), root),
            workers: vec![test_node("worker-1", worker, root)],
        }),
        stop: vec![
            tokio::sync::watch::channel(false).0,
            tokio::sync::watch::channel(false).0,
        ],
        working: true.into(),
    })
}

#[test]
fn a_cancelled_worker_does_not_overwrite_its_state_with_a_late_reply() {
    let job = job("/example");
    job.stop(1);
    assert!(job.stopped(1));
    assert!(!job.stopped(0));
    job.node(1, |n| {
        n.finish(Ok("late".into()));
        assert_eq!(n.output, "");
        assert_eq!(n.phase, Phase::Stopped);
    });
    job.stop(0);
    assert!(!job.edit(|v| v.active()));
}

async fn project_book(root: &std::path::Path) -> Arc<Projects> {
    let hosts = HostBook::open(Arc::new(JsonHostStore::new(root.join("hosts.json"))))
        .await
        .unwrap();
    let local = Arc::new(LocalHost::new());
    Arc::new(
        Projects::open(
            Arc::new(JsonProjectStore::new(root.join("projects.json"))),
            local.clone(),
            local,
            Arc::new(hosts),
            None,
        )
        .await
        .unwrap(),
    )
}

fn destination(node: &Node, program: &std::path::Path) -> Destination {
    Destination {
        host: HostRef::Local,
        label: "Local fixture".into(),
        path: node.path.clone(),
        cli: node.target.validate(node.id == "parent").unwrap(),
        program: program.to_str().unwrap().to_owned(),
        project: ProjectId::parse("one").unwrap(),
        origin: None,
        remote: None,
        pty: None,
    }
}

#[cfg(unix)]
fn fixture(root: &std::path::Path) -> std::path::PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let program = root.join("fixture agent");
    std::fs::write(&program,r#"#!/bin/sh
set -eu
task=$(cat)
case "$task" in
  *"You coordinate a coding team"*) echo '{"tasks":{"worker-1":"write test for $(touch should-not-run)"}}';;
  *"No tool call was recorded"*|*"The worker used tools"*) echo '{"model":"second/coder"}';;
  *"Summarize results"*) case "$task" in *"fixture worker finished"*) echo "reviewed the result";; *) exit 8;; esac;;
  *"write test"*) case "$*" in
    *"first/coder"*) echo '{"type":"error","error":{"data":{"statusCode":402}}}'; exit 1;;
    *"second/coder"*) printf '%s' "$task" > assigned.txt; echo '{"type":"text","part":{"text":"fixture worker finished"}}';;
    *) exit 9;;
    esac;;
  *) exit 7;;
esac
"#).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700)).unwrap();
    program
}

#[cfg(windows)]
fn fixture(root: &std::path::Path) -> std::path::PathBuf {
    let program = root.join("fixture agent.cmd");
    std::fs::write(&program, "@node \"%~dp0fixture.cjs\" %*\r\n").unwrap();
    std::fs::write(root.join("fixture.cjs"),r#"const fs=require("node:fs");
const text=fs.readFileSync(0,"utf8");
const argv=process.argv.slice(2);
if(text.includes("You coordinate a coding team"))console.log(JSON.stringify({tasks:{"worker-1":"write test for $(touch should-not-run)"}}));
else if(text.includes("No tool call was recorded")||text.includes("The worker used tools"))console.log(JSON.stringify({model:"second/coder"}));
else if(text.includes("Summarize results")&&text.includes("fixture worker finished"))console.log("reviewed the result");
else if(text.includes("write test")&&argv.includes("first/coder")){console.log(JSON.stringify({type:"error",error:{data:{statusCode:402}}}));process.exitCode=1;}
else if(text.includes("write test")&&argv.includes("second/coder")){fs.writeFileSync("assigned.txt",text);console.log(JSON.stringify({type:"text",part:{text:"fixture worker finished"}}));}
else process.exitCode=8;
"#).unwrap();
    program
}

#[tokio::test]
async fn real_cli_dispatch_round_trips_stdin_credit_failure_and_parent_choice() {
    let tmp = tempfile::tempdir().unwrap();
    let cwd = tmp.path().join("folder with spaces");
    std::fs::create_dir(&cwd).unwrap();
    let script = fixture(tmp.path());
    let projects = project_book(tmp.path()).await;
    let job = job(cwd.to_str().unwrap());
    let destinations = job.edit(|v| {
        vec![
            destination(&v.parent, &script),
            destination(&v.workers[0], &script),
        ]
    });
    engine::coordinate(job.clone(), projects, destinations).await;
    job.edit(|v| {
        assert_eq!(
            v.parent.phase,
            Phase::Completed,
            "{} / {}",
            v.parent.error,
            v.workers[0].error
        );
        assert_eq!(v.parent.output, "reviewed the result");
        assert_eq!(v.workers[0].phase, Phase::Completed);
        assert_eq!(v.workers[0].target.model, "second/coder");
        assert_eq!(v.workers[0].output, "fixture worker finished");
        assert!(
            v.parent
                .events
                .iter()
                .any(|e| e.contains("exhausted credit"))
        );
        assert!(!v.active());
    });
    assert!(!cwd.join("should-not-run").exists());
    let task = std::fs::read_to_string(cwd.join("assigned.txt")).unwrap();
    assert_eq!(task.trim(), "write test for $(touch should-not-run)");
}

#[tokio::test]
async fn isolated_worker_writes_only_in_a_registered_git_checkout() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("checkout");
    std::fs::create_dir(&root).unwrap();
    for argv in [
        vec!["init", "-b", "main"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "commit",
            "--allow-empty",
            "-m",
            "seed",
        ],
    ] {
        let cmd = tauminus_app::ports::ExecRequest::new(
            std::iter::once("git")
                .chain(argv)
                .map(str::to_owned)
                .collect::<Vec<_>>(),
        );
        let mut cmd = cmd;
        cmd.argv
            .splice(1..1, ["-C".to_owned(), root.to_str().unwrap().to_owned()]);
        let result = tauminus_app::ports::HostExec::run(&LocalHost::new(), &HostRef::Local, cmd)
            .await
            .unwrap();
        assert_eq!(result.code, Some(0));
    }
    let projects = project_book(tmp.path()).await;
    let path = root.to_str().unwrap();
    let added = projects
        .add(
            HostRef::Local,
            path,
            None,
            tauminus_domain::ProjectOrigin::Manual,
        )
        .await
        .unwrap();
    let script = fixture(tmp.path());
    let job = job(path);
    let targets = job.edit(|v| {
        v.workers[0].target.worktree = true;
        let mut worker = destination(&v.workers[0], &script);
        worker.project = added.project.id.clone();
        vec![destination(&v.parent, &script), worker]
    });
    engine::coordinate(job.clone(), projects.clone(), targets).await;
    let trees = projects.task_worktrees(&added.project.id).await.unwrap();
    job.edit(|v| {
        let worker = &v.workers[0];
        assert_eq!(
            worker.phase,
            Phase::Completed,
            "{} / {}",
            worker.error,
            v.parent.error
        );
        assert!(
            trees
                .iter()
                .any(|tree| tree.path.as_str() == worker.path && tree.branch == worker.branch)
        );
        assert!(
            std::path::Path::new(&worker.path)
                .join("assigned.txt")
                .exists()
        );
        assert!(worker.diff.contains("assigned.txt"));
        assert!(!root.join("assigned.txt").exists());
    });
}

#[derive(Default)]
struct Remote {
    calls: std::sync::Mutex<Vec<tauminus_app::ports::ExecRequest>>,
}

impl tauminus_app::ports::HostExec for Remote {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        request: tauminus_app::ports::ExecRequest,
    ) -> tauminus_app::ports::BoxFuture<
        'a,
        Result<tauminus_app::ports::ExecOutput, tauminus_app::ports::ExecError>,
    > {
        assert!(matches!(host, HostRef::Saved(_)));
        assert!(request.live_only);
        let argv = &request.argv;
        let stdout = if argv[0] == "git" {
            if argv.iter().any(|s| s == "branch") {
                "main"
            } else {
                ""
            }
        } else if argv.iter().any(|s| s == "first/coder") {
            r#"{"type":"tool_use","sessionID":"ses_fixture1"}
{"type":"error","error":{"data":{"code":"insufficient_quota","statusCode":429}}}"#
        } else {
            assert!(argv.windows(2).any(|a| a == ["--session", "ses_fixture1"]));
            assert!(argv.windows(2).any(|a| a == ["--model", "second/coder"]));
            assert!(
                String::from_utf8_lossy(request.stdin.as_ref().unwrap())
                    .contains("Continue the unfinished assignment")
            );
            r#"{"type":"text","part":{"text":"fixture worker finished"}}"#
        };
        self.calls.lock().unwrap().push(request);
        Box::pin(async move {
            Ok(tauminus_app::ports::ExecOutput {
                code: Some(0),
                stdout: stdout.as_bytes().to_vec(),
                stderr: vec![],
                truncated: false,
                stopped_at_cap: false,
                post_pin_error: None,
            })
        })
    }
}

#[tokio::test]
async fn remote_worker_continues_its_exact_session_after_quota_during_work() {
    let tmp = tempfile::tempdir().unwrap();
    let projects = project_book(tmp.path()).await;
    let script = fixture(tmp.path());
    let job = job(tmp.path().to_str().unwrap());
    let remote = Arc::new(Remote::default());
    let destinations = job.edit(|v| {
        let mut target = destination(&v.workers[0], &script);
        target.remote = Some(remote.clone());
        target.host = HostRef::Saved(tauminus_domain::HostId::parse("build").unwrap());
        target.path = "/srv/worker checkout".into();
        target.program = "/home/test/bin/opencode".into();
        v.workers[0].path.clone_from(&target.path);
        v.workers[0].target.host_id = Some("build".into());
        vec![destination(&v.parent, &script), target]
    });
    engine::coordinate(job.clone(), projects, destinations).await;
    job.edit(|v| {
        assert_eq!(
            v.parent.phase,
            Phase::Completed,
            "{} / {}",
            v.parent.error,
            v.workers[0].error
        );
        assert_eq!(v.workers[0].branch, "main");
        assert_eq!(v.workers[0].target.model, "second/coder");
    });
    let calls = remote.calls.lock().unwrap();
    let requests: Vec<_> = calls.iter().filter(|r| r.argv[0] != "git").collect();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|r| r.argv[4] == "/srv/worker checkout" && r.argv[5] == "/home/test/bin/opencode")
    );
}

#[tokio::test]
async fn interactive_tab_delegates_without_a_second_planner_or_summary() {
    let tmp = tempfile::tempdir().unwrap();
    let script = fixture(tmp.path());
    let projects = project_book(tmp.path()).await;
    let job = job(tmp.path().to_str().unwrap());
    let destinations = job.edit(|v| {
        let worker = &mut v.workers[0];
        worker.target.task = "write test from interactive tab".into();
        worker.target.model = "second/coder".into();
        worker.target.fallback_models.clear();
        vec![
            destination(&v.parent, &tmp.path().join("must-never-run")),
            destination(worker, &script),
        ]
    });
    engine::finish_run(job.clone(), projects, destinations, true).await;
    job.edit(|v| {
        assert_eq!(v.parent.phase, Phase::Completed, "{}", v.parent.error);
        assert_eq!(
            v.workers[0].phase,
            Phase::Completed,
            "{}",
            v.workers[0].error
        );
        assert_eq!(v.workers[0].output, "fixture worker finished");
        assert_eq!(v.workers[0].target.task, "write test from interactive tab");
    });
}
