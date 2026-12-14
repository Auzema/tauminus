// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tauminus_app::ports::{
    BoundHostExec, BoxFuture, DirIdentity, ExecError, ExecOutput, ExecRequest, HostExec,
    PinnedFile, ProjectStore,
};
use tauminus_app::{HostBook, Projects};
use tauminus_domain::{HostRef, ProjectId};
use tauminus_pty::{LocalHost, LocalProjectFs};
use tauminus_store::{JsonHostStore, JsonProjectStore};
use tauri::Manager;
use tokio::sync::{Notify, watch};

use super::{app, call, init_test_git, orchestration_test_setup, run_test_git};

#[cfg(unix)]
mod ssh_actions;

#[test]
fn a_selected_task_checkout_refuses_worktree_and_worker_access() {
    let fixture = RemovalFixture::new("task-agent-orchestration");
    let path = fixture.tree["path"].as_str().unwrap();
    let request = json!({
        "hostId": null, "projectId": fixture.project["id"], "folder": path,
        "cli": "claude-code", "executable": null, "args": [], "orchestration": {},
        "taskCheckout": {
            "projectId": fixture.project["id"], "projectPath": fixture.project["path"],
            "path": path, "branch": fixture.tree["branch"], "identity": fixture.tree["identity"],
        }
    });
    let error = call(&fixture.app, "agent_start", json!({ "request": request })).unwrap_err();
    assert!(
        error.to_string().contains("project's own checkout"),
        "{error}"
    );
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a synchronous test, with no async runtime to block"
)]
fn selected_task_agent_runs_once_in_the_registered_checkout_and_refuses_a_replacement() {
    // The foreground CLI is an inert program reporting its own cwd.
    let fixture = RemovalFixture::new("task-agent-cwd");
    let path = fixture.tree["path"].as_str().unwrap();
    let record = fixture.scratch.0.join("agent-locations");
    let request = json!({
        "hostId": null, "projectId": fixture.project["id"], "folder": path,
        "cli": "custom", "executable": "/bin/sh",
        "args": ["-c", "{ pwd -P; git symbolic-ref HEAD; } >> \"$1\"", "task-agent", record],
        "taskCheckout": {
            "projectId": fixture.project["id"], "projectPath": fixture.project["path"],
            "path": path, "branch": fixture.tree["branch"], "identity": fixture.tree["identity"],
        }
    });
    let open = |request: &serde_json::Value| {
        call(
            &fixture.app,
            "agent_open_plain",
            json!({
                "request": request, "size":{"cols":80,"rows":24}, "onOutput":"__CHANNEL__:1", "onExit":"__CHANNEL__:2"
            }),
        )
    };
    open(&request).unwrap();
    let expected = format!(
        "{}\nrefs/heads/task/review\n",
        std::fs::canonicalize(path).unwrap().display()
    );
    let started = std::time::Instant::now();
    while std::fs::read_to_string(&record).unwrap_or_default() != expected {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "selected agent did not record its checkout"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut changed = request.clone();
    changed["folder"] = json!(fixture.root);
    assert!(open(&changed).is_err());
    let original = fixture.scratch.0.join("original-task");
    std::fs::rename(path, &original).unwrap();
    std::fs::create_dir(path).unwrap();
    assert!(open(&request).is_err());
    assert_eq!(std::fs::read_to_string(record).unwrap(), expected);
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a synchronous test, with no async runtime to block"
)]
fn admitted_task_agent_checks_the_branch_from_its_working_directory() {
    let fixture = RemovalFixture::new("task-agent-branch");
    let path = Path::new(fixture.tree["path"].as_str().unwrap());
    let local = Arc::new(LocalHost::new());
    let actor = tauri::async_runtime::block_on(window(
        &fixture.scratch.0.join("config"),
        Arc::clone(&local),
        local,
    ));
    let id = ProjectId::parse(fixture.project["id"].as_str().unwrap()).unwrap();
    let (_guard, pin) = tauri::async_runtime::block_on(actor.task_agent_target(
        &id,
        &HostRef::Local,
        fixture.root.to_str().unwrap(),
        "task/review",
        path.to_str().unwrap(),
        fixture.tree["identity"].as_str().unwrap(),
    ))
    .unwrap();
    // The registered Git probe must succeed even if the foreground agent's search path
    // contains only an empty relative directory. The chosen receiver itself uses no PATH.
    std::fs::create_dir(path.join("agent-bin")).unwrap();
    let fixed = pin.posix_argv(&["/bin/pwd".into(), "-P".into()]);
    let receiver = std::process::Command::new(&fixed[0])
        .args(&fixed[1..])
        .env("PATH", "agent-bin")
        .current_dir(path)
        .output()
        .unwrap();
    assert!(receiver.status.success());
    assert_eq!(
        std::str::from_utf8(&receiver.stdout).unwrap().trim_end(),
        path.canonicalize().unwrap().to_str().unwrap()
    );
    let argv = pin.posix_argv(&[
        "/bin/sh".into(),
        "-c".into(),
        r#"test "$TAUMINUS_TASK_LAUNCH_FIXTURE" = retained &&
test "$GIT_ASKPASS" = fixture-askpass &&
test "$(git config --get credential.helper)" = fixture-helper &&
git rev-parse --path-format=absolute --show-toplevel --git-path index --symbolic-full-name HEAD > launches"#.into(),
    ]);
    let config = fixture.scratch.0.join("agent.gitconfig");
    std::fs::write(&config, "[credential]\n\thelper = fixture-helper\n").unwrap();
    let launch = || {
        std::process::Command::new(&argv[0])
            .args(&argv[1..])
            .env("GIT_DIR", fixture.root.join(".git"))
            .env("GIT_WORK_TREE", &fixture.root)
            .env("GIT_INDEX_FILE", fixture.root.join(".git/index"))
            .env("GIT_CONFIG_GLOBAL", &config)
            .env("GIT_ASKPASS", "fixture-askpass")
            .env("TAUMINUS_TASK_LAUNCH_FIXTURE", "retained")
            .current_dir(path)
            .status()
            .unwrap()
    };
    let peer = fixture.scratch.0.join("peer");
    init_test_git(&peer);
    run_test_git(&peer, &["symbolic-ref", "HEAD", "refs/heads/task/review"]);
    run_test_git(&peer, &["commit", "--allow-empty", "-m", "fixture"]);
    let link = path.join(".git");
    let original = std::fs::read(&link).unwrap();
    std::fs::write(&link, format!("gitdir: {}\n", peer.join(".git").display())).unwrap();
    assert_eq!(
        run_test_git(path, &["branch", "--show-current"]),
        b"task/review\n"
    );
    assert_eq!(launch().code(), Some(97));
    assert!(!path.join("launches").exists());
    std::fs::write(link, original).unwrap();
    assert!(launch().success());
    assert_eq!(
        std::fs::read(path.join("launches")).unwrap(),
        run_test_git(
            path,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-path",
                "index",
                "--symbolic-full-name",
                "HEAD"
            ]
        )
    );
    // Switching back would create a new HEAD inode and require a fresh admission.
    std::fs::remove_file(path.join("launches")).unwrap();
    run_test_git(path, &["switch", "-c", "other"]);
    assert_eq!(launch().code(), Some(97));
    assert!(!path.join("launches").exists());
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a synchronous test, with no async runtime to block"
)]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario through the IPC commands, checked step by step"
)]
fn reftable_task_launch_checks_the_selected_branch_and_receiver() {
    let Some(f) = RemovalFixture::with_ref_format("reftable-task-agent", Some("reftable")) else {
        return;
    };
    let path = Path::new(f.tree["path"].as_str().unwrap());
    let record = path.join("receiver");
    #[cfg(windows)]
    let (executable, args) = {
        let script = f.scratch.0.join("receiver.cmd");
        std::fs::write(
            &script,
            b"@echo off\r\ncd > receiver-cwd\r\ngit symbolic-ref HEAD >> receiver\r\n",
        )
        .unwrap();
        (json!(script), json!([]))
    };
    #[cfg(not(windows))]
    let (executable, args) = (
        json!("/bin/sh"),
        json!(["-c", "git symbolic-ref HEAD >> receiver"]),
    );
    let request = json!({
        "hostId": null, "projectId": f.project["id"], "folder": f.tree["path"],
        "cli": "custom", "executable": executable, "args": args,
        "taskCheckout": {
            "projectId": f.project["id"], "projectPath": f.project["path"],
            "path": f.tree["path"], "branch": f.tree["branch"], "identity": f.tree["identity"]
        }
    });
    let projects = f.app.state::<crate::projects::ProjectsState>();
    let (guard, reviewed) =
        tauri::async_runtime::block_on(projects.projects().unwrap().task_agent_target(
            &ProjectId::parse(f.project["id"].as_str().unwrap()).unwrap(),
            &HostRef::Local,
            f.project["path"].as_str().unwrap(),
            f.tree["branch"].as_str().unwrap(),
            path.to_str().unwrap(),
            f.tree["identity"].as_str().unwrap(),
        ))
        .unwrap();
    drop(guard);
    let open = || {
        call(
            &f.app,
            "agent_open_plain",
            json!({
                "request": request, "size":{"cols":80,"rows":24},
                "onOutput":"__CHANNEL__:1", "onExit":"__CHANNEL__:2"
            }),
        )
    };
    open().unwrap();
    let start = std::time::Instant::now();
    while std::fs::read_to_string(&record)
        .unwrap_or_default()
        .trim_end()
        != "refs/heads/task/review"
    {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "the selected receiver did not run"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let initial = std::fs::read(&record).unwrap();
    #[cfg(windows)]
    assert_ne!(
        std::fs::read_to_string(path.join("receiver-cwd"))
            .unwrap()
            .trim(),
        ""
    );
    let sessions = &f.app.state::<crate::agents::AgentsState>().sessions;
    let keys = || {
        sessions
            .rows()
            .into_iter()
            .map(|row| row.key)
            .collect::<Vec<_>>()
    };
    let accepted = keys();
    #[cfg(windows)]
    {
        let mut missing = request.clone();
        missing["executable"] = json!(f.scratch.0.join("absent.exe"));
        assert!(
            call(
                &f.app,
                "agent_open_plain",
                json!({
                    "request": missing, "size":{"cols":80,"rows":24},
                    "onOutput":"__CHANNEL__:1", "onExit":"__CHANNEL__:2"
                })
            )
            .is_err()
        );
        assert!(keys().iter().all(|key| accepted.contains(key)));
    }
    run_test_git(path, &["switch", "-c", "other"]);
    assert!(open().is_err());
    // Exercise a request that already passed project selection before the switch.
    #[cfg(unix)]
    {
        let pinned = reviewed.posix_argv(&[
            "/bin/sh".into(),
            "-c".into(),
            "echo stale >> receiver".into(),
        ]);
        assert_eq!(
            std::process::Command::new(&pinned[0])
                .args(&pinned[1..])
                .current_dir(path)
                .status()
                .unwrap()
                .code(),
            Some(97)
        );
    }
    #[cfg(windows)]
    assert!(tauminus_pty::hold_task_agent_directory(path, &reviewed).is_err());
    assert_eq!(std::fs::read(record).unwrap(), initial);
    assert!(keys().iter().all(|key| accepted.contains(key)));
}

#[cfg(windows)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a plain test thread, not a runtime worker: blocking stalls nothing"
)]
fn task_interpreters_confirm_the_selected_program_before_opening_a_session() {
    const CHILD: &str = "TAUMINUS_TEST_TASK_INTERPRETER_POLICY";
    let Ok(policy) = std::env::var(CHILD) else {
        let case = "ipc_tests::task_worktrees::task_interpreters_confirm_the_selected_program_before_opening_a_session";
        for policy in ["Restricted", "RemoteSigned"] {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([case, "--exact", "--nocapture"])
                .env(CHILD, policy)
                .env("PSExecutionPolicyPreference", policy)
                .output()
                .unwrap();
            assert!(
                output.status.success()
                    && String::from_utf8_lossy(&output.stdout).contains("1 passed; 0 failed"),
                "{policy}: {}\n{}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
        return;
    };
    let f = RemovalFixture::new("task-interpreter-start");
    let checkout = Path::new(f.tree["path"].as_str().unwrap());
    let marker = checkout.join("received-script");
    let script = f.scratch.0.join("receive.ps1");
    std::fs::write(
        &script,
        "[IO.File]::WriteAllText([IO.Path]::Combine([Environment]::CurrentDirectory, 'received-script'), [string]::Join('|', $args))",
    )
    .unwrap();
    let open = |exe: &Path| {
        call(
            &f.app,
            "agent_open_plain",
            json!({
                "request": {
                    "hostId": null, "projectId": f.project["id"], "folder": f.tree["path"],
                    "cli": "custom", "executable": exe, "args": ["one word", "", "last"],
                    "taskCheckout": {
                        "projectId": f.project["id"], "projectPath": f.project["path"],
                        "path": f.tree["path"], "branch": f.tree["branch"], "identity": f.tree["identity"]
                    }
                },
                "size":{"cols":80,"rows":24}, "onOutput":"__CHANNEL__:1", "onExit":"__CHANNEL__:2"
            }),
        )
    };
    if policy == "Restricted" {
        assert!(open(&f.scratch.0.join("missing.cmd")).is_err());
        assert!(open(&script).is_err());
        assert_eq!(
            f.app.state::<crate::agents::AgentsState>().sessions.rows(),
            Vec::<tauminus_app::agents::AgentRow>::new()
        );
        assert!(!marker.exists());
        return;
    }
    open(&script).unwrap();
    let started = std::time::Instant::now();
    while std::fs::read_to_string(&marker).ok().as_deref() != Some("one word||last") {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "script never received its arguments"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// A loopback Git daemon, killed and reaped when dropped.
struct Daemon(std::process::Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a synchronous test, with no async runtime to block"
)]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario through the IPC commands, checked step by step"
)]
fn reviewed_task_branch_actions_update_only_the_selected_local_and_remote_refs() {
    let f = RemovalFixture::new("task-branch-actions");
    let checkout = Path::new(f.tree["path"].as_str().unwrap());
    let selection = json!({"projectId":f.project["id"],"projectPath":f.project["path"],"branch":f.tree["branch"],"path":f.tree["path"],"identity":f.tree["identity"]});
    let action = |destination: Option<&str>, approved: Option<&str>| {
        call(
            &f.app,
            "project_task_branch_action",
            json!({"selection":selection,"destination":destination,"approved":approved}),
        )
    };
    let original = run_test_git(&f.root, &["rev-parse", "HEAD"]);
    run_test_git(&f.root, &["branch", "integration"]);
    for name in ["one", "two"] {
        std::fs::write(checkout.join("tracked.txt"), name).unwrap();
        run_test_git(checkout, &["add", "tracked.txt"]);
        run_test_git(checkout, &["commit", "-m", name]);
        if name == "one" {
            run_test_git(checkout, &["branch", "earlier"]);
        }
    }
    let head = run_test_git(checkout, &["rev-parse", "HEAD"]);
    let preview = action(Some("integration"), None).unwrap();
    assert!(preview.as_str().unwrap().contains("tracked.txt"));
    assert_eq!(
        run_test_git(&f.root, &["rev-parse", "integration"]),
        original
    );
    run_test_git(&f.root, &["branch", "-f", "integration", "earlier"]);
    assert!(action(Some("integration"), preview.as_str()).is_err());
    assert_ne!(run_test_git(&f.root, &["rev-parse", "integration"]), head);
    let fresh = action(Some("integration"), None).unwrap();
    let occupied = f.scratch.0.join("occupied");
    run_test_git(
        &f.root,
        &["worktree", "add", occupied.to_str().unwrap(), "integration"],
    );
    assert!(action(Some("integration"), fresh.as_str()).is_err());
    assert_ne!(run_test_git(&occupied, &["rev-parse", "HEAD"]), head);
    run_test_git(&f.root, &["worktree", "remove", occupied.to_str().unwrap()]);
    run_test_git(&f.root, &["config", "worktree.useRelativePaths", "true"]);
    let registrations = run_test_git(&f.root, &["worktree", "list", "--porcelain"]);
    action(Some("integration"), fresh.as_str()).unwrap();
    assert_eq!(
        run_test_git(&f.root, &["worktree", "list", "--porcelain"]),
        registrations
    );
    assert_eq!(run_test_git(&f.root, &["rev-parse", "integration"]), head);
    run_test_git(
        &f.root,
        &["worktree", "add", occupied.to_str().unwrap(), "integration"],
    );
    assert_eq!(run_test_git(&occupied, &["rev-parse", "HEAD"]), head);
    run_test_git(&f.root, &["worktree", "remove", occupied.to_str().unwrap()]);
    assert_eq!(run_test_git(&f.root, &["rev-parse", "HEAD"]), original);
    let remote = f.scratch.0.join("fixture.git");
    run_test_git(&f.root, &["init", "--bare", remote.to_str().unwrap()]);
    run_test_git(
        checkout,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    assert!(
        action(None, None).is_err(),
        "Filesystem origins cannot run local receiver configuration"
    );
    let port = std::net::TcpListener::bind(("127.0.0.1", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    // `git daemon` runs `git-daemon` as its child, which outlives a kill of `git`: start the
    // daemon itself, so the kill and wait in `Drop` reach it.
    let exec_path = String::from_utf8(run_test_git(checkout, &["--exec-path"])).unwrap();
    let base = f.scratch.0.display().to_string();
    let _daemon = Daemon(
        std::process::Command::new(Path::new(exec_path.trim_end()).join("git-daemon"))
            .args([
                "--listen=127.0.0.1",
                &format!("--port={port}"),
                "--export-all",
                "--enable=receive-pack",
                &format!("--base-path={base}"),
                // The daemon joins the base path and the URL's path with `/` and
                // serves a repository whose path, so spelled, starts with a listed
                // one. On Windows the `\` spelling of the same folder never does.
                &format!("{base}/fixture.git"),
            ])
            .spawn()
            .unwrap(),
    );
    let until = std::time::Instant::now() + Duration::from_secs(8);
    while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
        assert!(
            std::time::Instant::now() < until,
            "loopback Git daemon did not start"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
    let url = format!("git://127.0.0.1:{port}/fixture.git");
    run_test_git(checkout, &["remote", "set-url", "origin", &url]);
    let preview = action(None, None).unwrap();
    assert!(preview.as_str().unwrap().contains("(new branch)"));
    // Git for Windows' daemon stalls a push over side-band-64k.
    run_test_git(
        checkout,
        &[
            "-c",
            "sendpack.sideband=false",
            "push",
            "origin",
            "earlier:refs/heads/task/review",
        ],
    );
    assert!(action(None, preview.as_str()).is_err());
    let fresh = action(None, None).unwrap();
    action(None, fresh.as_str()).unwrap();
    assert_eq!(
        run_test_git(&remote, &["rev-parse", "refs/heads/task/review"]),
        head
    );
    assert_eq!(run_test_git(&f.root, &["rev-parse", "HEAD"]), original);
}

#[test]
fn reviewed_task_merge_refuses_a_checkout_that_claims_the_branch_at_dispatch() {
    let f = RemovalFixture::new("task-merge-dispatch");
    let checkout = Path::new(f.tree["path"].as_str().unwrap());
    run_test_git(&f.root, &["branch", "integration"]);
    run_test_git(checkout, &["commit", "--allow-empty", "-m", "task"]);
    let before = run_test_git(&f.root, &["rev-parse", "integration"]);
    let local = Arc::new(LocalHost::new());
    let gate = Arc::new(Gate {
        at: PauseAt::MergeDispatch,
        entered: Notify::new(),
        release: Notify::new(),
        diffs: std::sync::atomic::AtomicUsize::default(),
    });
    let actor = tauri::async_runtime::block_on(window(
        &f.scratch.0.join("config"),
        Arc::clone(&local),
        Arc::new(PausedGit {
            local,
            gate: Arc::clone(&gate),
        }),
    ));
    let id = ProjectId::parse(f.project["id"].as_str().unwrap()).unwrap();
    let task = tauri::async_runtime::block_on(actor.task_checkout(
        &id,
        f.project["path"].as_str().unwrap(),
        "task/review",
        checkout.to_str().unwrap(),
        f.tree["identity"].as_str().unwrap(),
    ))
    .unwrap();
    let operation = tauri::async_runtime::spawn(async move {
        let preview = task
            .merge_to_branch("task/review", "integration", None)
            .await?;
        task.merge_to_branch("task/review", "integration", Some(&preview))
            .await
    });
    tauri::async_runtime::block_on(async {
        tokio::time::timeout(Duration::from_secs(12), gate.entered.notified())
            .await
            .unwrap();
    });
    run_test_git(&f.root, &["switch", "integration"]);
    gate.release.notify_one();
    assert!(tauri::async_runtime::block_on(operation).unwrap().is_err());
    assert_eq!(run_test_git(&f.root, &["rev-parse", "HEAD"]), before);
    assert_eq!(run_test_git(&f.root, &["show", ":tracked.txt"]), b"base");
}

fn write_task_index(checkout: &Path, records: &str) {
    let mut child = std::process::Command::new("git")
        .current_dir(checkout)
        .args(["update-index", "--index-info"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), records.as_bytes()).unwrap();
    assert!(child.wait().unwrap().success());
}

#[test]
fn reviewed_task_conflict_protected_files_show_only_metadata() {
    use std::fmt::Write as _;

    let f = RemovalFixture::new("task-conflict-metadata");
    let checkout = Path::new(f.tree["path"].as_str().unwrap());
    let selection = json!({"projectId":f.project["id"],"projectPath":f.project["path"],"branch":f.tree["branch"],"path":f.tree["path"],"identity":f.tree["identity"]});
    std::fs::create_dir(checkout.join("nested")).unwrap();
    let sample = "Synthetic conflict fixture";
    let protected = ["nested/identity", "nested/ordinary.txt"];
    std::fs::write(checkout.join(protected[0]), sample).unwrap();
    std::fs::write(
        checkout.join(protected[1]),
        format!("-----BEGIN PRIVATE KEY-----\n{sample}\n"),
    )
    .unwrap();
    let base = run_test_git(checkout, &["rev-parse", "HEAD:tracked.txt"]);
    let base = std::str::from_utf8(&base).unwrap().trim();
    let mut records = String::new();
    for path in protected {
        let saved = run_test_git(checkout, &["hash-object", "-w", path]);
        let saved = std::str::from_utf8(&saved).unwrap().trim();
        writeln!(records, "100644 {base} 2\t{path}\n100644 {saved} 3\t{path}").unwrap();
    }
    write_task_index(checkout, &records);
    let before = run_test_git(checkout, &["ls-files", "-u"]);
    assert_ne!(before, b"");
    let status = call(
        &f.app,
        "project_task_status",
        json!({"selection":selection}),
    )
    .unwrap();
    assert!(!status.to_string().contains(sample));
    for path in protected {
        assert!(
            status["entries"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["path"] == path)
        );
        for approved in [None, Some("stale approval")] {
            let error = call(
                &f.app,
                "project_task_conflict_resolution",
                json!({"selection":selection,"path":path,"approved":approved}),
            )
            .unwrap_err();
            assert!(error.to_string().contains("This file cannot be previewed."));
            assert!(!error.to_string().contains(sample));
        }
    }
    assert_eq!(run_test_git(checkout, &["ls-files", "-u"]), before);
}

#[test]
fn reviewed_task_conflict_stages_only_the_approved_saved_file() {
    let f = RemovalFixture::new("task-reviewed-resolution");
    let checkout = Path::new(f.tree["path"].as_str().unwrap());
    let selection = json!({"projectId":f.project["id"],"projectPath":f.project["path"],"branch":f.tree["branch"],"path":f.tree["path"],"identity":f.tree["identity"]});
    let theirs = run_test_git(&f.root, &["hash-object", "-w", "tracked.txt"]);
    std::fs::write(checkout.join("tracked.txt"), b"saved resolution\n").unwrap();
    let ours = run_test_git(checkout, &["hash-object", "-w", "tracked.txt"]);
    let oid = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    let records = format!(
        "0 {}\ttracked.txt\n100644 {} 2\ttracked.txt\n100644 {} 3\ttracked.txt\n",
        "0".repeat(ours.len() - 1),
        oid(&ours),
        oid(&theirs)
    );
    let mut records = records;
    for idx in 0..1600 {
        use std::fmt::Write as _;
        writeln!(records, "100644 {}\tlarge/file-{idx:04}.txt", oid(&ours)).unwrap();
    }
    write_task_index(checkout, &records);
    let action = |approved: Option<&str>| {
        call(
            &f.app,
            "project_task_conflict_resolution",
            json!({"selection":selection,"path":"tracked.txt","approved":approved}),
        )
    };
    let index = run_test_git(
        checkout,
        &["rev-parse", "--path-format=absolute", "--git-path", "index"],
    );
    assert!(
        std::fs::metadata(Path::new(oid(&index).as_str()))
            .unwrap()
            .len()
            > 65536
    );
    let before = run_test_git(checkout, &["ls-files", "-u", "--", "tracked.txt"]);
    let preview = action(None).unwrap();
    assert!(preview.as_str().unwrap().contains("saved resolution"));
    assert_eq!(
        run_test_git(checkout, &["ls-files", "-u", "--", "tracked.txt"]),
        before
    );
    std::fs::write(
        checkout.join(".gitattributes"),
        b"tracked.txt text eol=lf\n",
    )
    .unwrap();
    std::fs::write(checkout.join("tracked.txt"), b"changed resolution\r\n").unwrap();
    assert!(action(preview.as_str()).is_err());
    assert_eq!(
        run_test_git(checkout, &["ls-files", "-u", "--", "tracked.txt"]),
        before
    );
    let stale_index = action(None).unwrap();
    std::fs::write(checkout.join("unrelated.txt"), b"retain this staged change").unwrap();
    run_test_git(checkout, &["add", "unrelated.txt"]);
    assert!(action(stale_index.as_str()).is_err());
    assert_eq!(
        run_test_git(checkout, &["ls-files", "-u", "--", "tracked.txt"]),
        before
    );
    let preview = action(None).unwrap();
    action(preview.as_str()).unwrap();
    assert_eq!(
        run_test_git(checkout, &["show", ":unrelated.txt"]),
        b"retain this staged change"
    );
    assert_eq!(
        run_test_git(checkout, &["show", ":large/file-1599.txt"]),
        b"saved resolution\n"
    );
    assert_eq!(
        run_test_git(checkout, &["ls-files", "-u", "--", "tracked.txt"]),
        b""
    );
    assert_eq!(
        run_test_git(checkout, &["show", ":tracked.txt"]),
        b"changed resolution\r\n"
    );
    let raw = run_test_git(checkout, &["hash-object", "--no-filters", "tracked.txt"]);
    let normalized = run_test_git(
        checkout,
        &["hash-object", "--path=tracked.txt", "tracked.txt"],
    );
    assert_ne!(raw, normalized);
    assert_eq!(
        run_test_git(checkout, &["ls-files", "--stage", "--", "tracked.txt"]),
        format!("100644 {} 0\ttracked.txt\n", oid(&raw)).as_bytes()
    );
    assert_eq!(run_test_git(&f.root, &["show", ":tracked.txt"]), b"base");
    assert!(action(preview.as_str()).is_err());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario through the IPC commands, checked step by step"
)]
fn project_worktree_setup_runs_only_the_reviewed_commands_in_the_new_checkout() {
    let f = RemovalFixture::new("task-setup-consent");
    let git_name = if cfg!(windows) { "git.exe" } else { "git" };
    let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|dir| dir.join(git_name))
        .find(|p| p.is_absolute() && p.is_file())
        .unwrap();
    let command = |name: &str| {
        json!([
            executable,
            "diff",
            "--no-ext-diff",
            "--no-index",
            format!("--output={name}"),
            "tracked.txt",
            "tracked.txt"
        ])
    };
    let configured = command("setup-marker.txt");
    let set = |args: &serde_json::Value| {
        run_test_git(
            &f.root,
            &[
                "config",
                "--local",
                "--add",
                "tauminus.worktreeSetup",
                &args.to_string(),
            ],
        );
    };
    let preview = || {
        call(
            &f.app,
            "project_worktree_setup",
            json!({"id":f.project["id"],"expectedPath":f.project["path"]}),
        )
        .unwrap()
    };
    let create = |name: &str, reviewed: &serde_json::Value| {
        call(
            &f.app,
            "project_create_worktree_with_setup",
            json!({"id":f.project["id"],"expectedPath":f.project["path"],"name":name,"reviewed":reviewed}),
        )
    };
    assert_eq!(preview()[1], json!([]));
    set(&configured);
    let first = preview();
    assert_eq!(first[1], json!([configured]));
    let skipped = call(
        &f.app,
        "project_create_worktree",
        json!({"id":f.project["id"],"expectedPath":f.project["path"],"name":"skip"}),
    )
    .unwrap();
    assert!(
        !Path::new(skipped["path"].as_str().unwrap())
            .join("setup-marker.txt")
            .exists()
    );
    let result = create("prepared", &first).unwrap();
    assert!(result[1].is_null(), "{result}");
    assert!(
        Path::new(result[0]["path"].as_str().unwrap())
            .join("setup-marker.txt")
            .is_file()
    );
    assert!(!f.root.join("setup-marker.txt").exists());
    assert!(
        !Path::new(f.tree["path"].as_str().unwrap())
            .join("setup-marker.txt")
            .exists()
    );
    set(&json!([
        executable,
        "rev-parse",
        "--verify",
        "refs/heads/unavailable-fixture"
    ]));
    set(&command("must-not-run.txt"));
    assert!(create("stale", &first).is_err());
    assert!(!f.scratch.0.join("notes-task-stale").exists());
    let result = create("failed", &preview()).unwrap();
    let folder = Path::new(result[0]["path"].as_str().unwrap());
    assert!(
        result[1]
            .as_str()
            .unwrap()
            .contains("command 2 exited with status")
    );
    assert!(folder.join("setup-marker.txt").exists());
    assert!(!folder.join("must-not-run.txt").exists());
    let reviewed = preview();
    std::fs::rename(&f.root, f.scratch.0.join("original-project")).unwrap();
    init_test_git(&f.root);
    std::fs::write(f.root.join("tracked.txt"), b"replacement").unwrap();
    run_test_git(&f.root, &["add", "tracked.txt"]);
    run_test_git(&f.root, &["commit", "-m", "replacement"]);
    for row in reviewed[1].as_array().unwrap() {
        set(row);
    }
    let replacement = preview();
    assert_eq!(reviewed[1], replacement[1]);
    assert_ne!(reviewed[0], replacement[0]);
    assert!(create("replacement", &reviewed).is_err());
    let skip = |name: &str, origin: &serde_json::Value| {
        call(
            &f.app,
            "project_create_worktree",
            json!({"id":f.project["id"],"expectedPath":f.project["path"],"name":name,"reviewedOrigin":origin}),
        )
    };
    assert!(skip("stale-skip", &reviewed[0]).is_err());
    assert!(!f.scratch.0.join("notes-task-stale-skip").exists());
    run_test_git(
        &f.root,
        &[
            "config",
            "--local",
            "--replace-all",
            "tauminus.worktreeSetup",
            "malformed",
        ],
    );
    let invalid = preview();
    assert!(invalid[1].is_null());
    let skipped = skip("bad-config", &invalid[0]).unwrap();
    assert!(Path::new(skipped["path"].as_str().unwrap()).is_dir());
    assert!(!f.scratch.0.join("notes-task-replacement").exists());
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a synchronous test, with no async runtime to block"
)]
fn project_worktree_setup_ignores_another_repositories_git_environment() {
    const REENTRY: &str = "TAUMINUS_TEST_WORKTREE_SETUP_ENV_CHILD";
    if let Some(root) = std::env::var_os(REENTRY) {
        let (app, _scratch) = app("setup-env-child");
        let project = call(
            &app,
            "project_add",
            json!({"input":{"path":root.to_str().unwrap()}}),
        )
        .unwrap()["added"]
            .clone();
        let args = json!({"id":project["id"],"expectedPath":project["path"]});
        let review = call(&app, "project_worktree_setup", args).unwrap();
        let result = call(
            &app,
            "project_create_worktree_with_setup",
            json!({
                "id":project["id"],"expectedPath":project["path"],"name":"env","reviewed":review
            }),
        )
        .unwrap();
        assert!(result[1].is_null(), "{result}");
        return;
    }
    let f = RemovalFixture::new("setup-env-parent");
    let decoy = f.scratch.0.join("decoy");
    init_test_git(&decoy);
    std::fs::write(decoy.join("tracked.txt"), b"other").unwrap();
    run_test_git(&decoy, &["add", "tracked.txt"]);
    let executable = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join(if cfg!(windows) { "git.exe" } else { "git" }))
        .find(|p| p.is_absolute() && p.is_file())
        .unwrap();
    run_test_git(
        &f.root,
        &[
            "config",
            "--local",
            "tauminus.worktreeSetup",
            &json!([executable, "update-index", "--chmod=+x", "tracked.txt"]).to_string(),
        ],
    );
    let decoy_before = run_test_git(&decoy, &["ls-files", "--stage", "tracked.txt"]);
    let root_before = run_test_git(&f.root, &["ls-files", "--stage", "tracked.txt"]);
    let out=std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact","ipc_tests::task_worktrees::project_worktree_setup_ignores_another_repositories_git_environment","--nocapture"])
        .env(REENTRY,&f.root).env("GIT_DIR",decoy.join(".git")).env("GIT_WORK_TREE",&decoy).env("GIT_INDEX_FILE",decoy.join(".git/index")).output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        run_test_git(
            &f.scratch.0.join("notes-task-env"),
            &["ls-files", "--stage", "tracked.txt"]
        )
        .starts_with(b"100755 ")
    );
    assert_eq!(
        run_test_git(&f.root, &["ls-files", "--stage", "tracked.txt"]),
        root_before
    );
    assert_eq!(
        run_test_git(&decoy, &["ls-files", "--stage", "tracked.txt"]),
        decoy_before
    );
}

#[test]
fn project_task_port_observes_a_real_loopback_conflict_for_the_selected_checkout() {
    let fixture = RemovalFixture::new("task-service-port");
    let path = Path::new(fixture.tree["path"].as_str().unwrap());
    let selection = json!({
        "projectId": fixture.project["id"], "projectPath": fixture.project["path"],
        "branch": fixture.tree["branch"], "path": fixture.tree["path"], "identity": fixture.tree["identity"]
    });
    let check = |port: u16| {
        call(
            &fixture.app,
            "project_task_port_in_use",
            json!({"selection":selection, "port":port}),
        )
    };
    let service = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = service.local_addr().unwrap().port();
    assert_eq!(check(port).unwrap(), json!(true));
    assert_eq!(check(port).unwrap(), json!(true));
    drop(service);
    assert_eq!(check(port).unwrap(), json!(false));
    assert!(check(0).is_err());

    run_test_git(path, &["switch", "--detach"]);
    assert!(check(port).is_err());
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario through the IPC commands, checked step by step"
)]
fn reviewed_committed_task_patches_read_two_clean_branches_and_refuse_sensitive_content() {
    let fixture = RemovalFixture::new("task-committed-patches");
    run_test_git(&fixture.root, &["branch", "comparison-base"]);
    let second = call(
        &fixture.app,
        "project_create_worktree",
        json!({"id":fixture.project["id"],"expectedPath":fixture.project["path"],"name":"second"}),
    )
    .unwrap();
    let selection = |tree: &serde_json::Value| {
        json!({
            "projectId":fixture.project["id"], "projectPath":fixture.project["path"],
            "branch":tree["branch"], "path":tree["path"], "identity":tree["identity"],
        })
    };
    let preview = |tree: &serde_json::Value| {
        call(
            &fixture.app,
            "project_task_committed_diff",
            json!({"selection":selection(tree), "base":"comparison-base"}),
        )
    };
    let file = |tree: &serde_json::Value, path: &str| {
        call(
            &fixture.app,
            "project_task_committed_file",
            json!({"selection":selection(tree), "base":"comparison-base", "path":path}),
        )
    };
    for (tree, line) in [
        (&fixture.tree, "first committed line"),
        (&second, "second committed line"),
    ] {
        let path = Path::new(tree["path"].as_str().unwrap());
        std::fs::write(path.join("tracked.txt"), format!("{line}\n")).unwrap();
        run_test_git(path, &["add", "tracked.txt"]);
        run_test_git(path, &["commit", "-m", "edit shared filename"]);
    }
    let ancestor = String::from_utf8(run_test_git(&fixture.root, &["rev-parse", "HEAD"])).unwrap();
    std::fs::write(
        fixture.root.join("tracked.txt"),
        "independent parent edit\n",
    )
    .unwrap();
    run_test_git(
        &fixture.root,
        &["commit", "-am", "advance parent independently"],
    );
    run_test_git(&fixture.root, &["branch", "-f", "comparison-base", "HEAD"]);
    for (tree, own, other) in [
        (&fixture.tree, "first", "second"),
        (&second, "second", "first"),
    ] {
        let status = call(
            &fixture.app,
            "project_task_status",
            json!({"selection":selection(tree)}),
        )
        .unwrap();
        assert_eq!(status["entries"], json!([]));
        let result = preview(tree).unwrap();
        assert_eq!(result["mergeBase"], ancestor.trim());
        assert_eq!(result["head"], status["branch"]["oid"]);
        assert_eq!(result["totalFiles"], 1);
        assert_eq!(result["truncated"], false);
        assert_eq!(
            result["files"],
            json!([{"path":"tracked.txt","stats":{"additions":1,"deletions":1,"binary":false},"unavailable":null}])
        );
        let read = file(tree, "tracked.txt").unwrap();
        assert_eq!(read["mergeBase"], result["mergeBase"]);
        assert_eq!(read["head"], result["head"]);
        assert_eq!(read["preview"]["kind"], "diff");
        let lines = read["preview"]["file"]["content"]["hunks"][0]["lines"]
            .as_array()
            .unwrap();
        assert!(lines.iter().any(|line| line["text"] == format!("{own} committed line") && line["newLine"] == 1));
        assert!(
            !lines
                .iter()
                .any(|line| line["text"] == format!("{other} committed line"))
        );
    }
    for (path, count) in [
        (fixture.root.as_path(), 3),
        (Path::new(fixture.tree["path"].as_str().unwrap()), 1),
        (Path::new(second["path"].as_str().unwrap()), 2),
    ] {
        std::fs::write(path.join("tracked.txt"), "staged only\n".repeat(count)).unwrap();
        run_test_git(path, &["add", "--", "tracked.txt"]);
        std::fs::write(path.join("tracked.txt"), "unstaged only\n").unwrap();
    }
    for (tree, count) in [(&fixture.tree, 1), (&second, 2)] {
        let status = call(
            &fixture.app,
            "project_task_status",
            json!({"selection":selection(tree)}),
        )
        .unwrap();
        let staged = status["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["staged"] == true)
            .unwrap();
        assert_eq!(staged["path"], "tracked.txt");
        assert_eq!(staged["stats"]["additions"], count);
    }
    let path = Path::new(second["path"].as_str().unwrap());
    std::fs::write(path.join("binary.dat"), [0, 1, 2, 3]).unwrap();
    run_test_git(path, &["add", "binary.dat"]);
    run_test_git(path, &["commit", "-m", "binary fixture"]);
    let listed = preview(&second).unwrap();
    let binary = listed["files"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["path"] == "binary.dat")
        .unwrap();
    assert_eq!(binary["stats"]["binary"], true);
    assert_eq!(
        file(&second, "binary.dat").unwrap()["preview"]["file"]["content"]["kind"],
        "binary"
    );
    std::fs::write(
        path.join("ordinary.txt"),
        "-----BEGIN PRIVATE KEY-----\nfixture-only\n",
    )
    .unwrap();
    std::fs::write(path.join("id_ed25519"), "fixture-only protected name\n").unwrap();
    run_test_git(path, &["add", "ordinary.txt", "id_ed25519"]);
    run_test_git(path, &["commit", "-m", "restricted preview fixture"]);
    // One sensitive file no longer fails the comparison. It is listed without content,
    // and its preview is refused with a reason while the other files stay previewable.
    let listed = preview(&second).unwrap();
    let names: Vec<_> = listed["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| (f["path"].as_str().unwrap(), f["unavailable"].clone()))
        .collect();
    assert_eq!(
        names,
        [
            ("binary.dat", json!(null)),
            ("id_ed25519", json!("This file cannot be previewed.")),
            ("ordinary.txt", json!(null)),
            ("tracked.txt", json!(null)),
        ]
    );
    for name in ["ordinary.txt", "id_ed25519"] {
        let read = file(&second, name).unwrap();
        assert_eq!(
            read["preview"],
            json!({"kind":"unavailable","reason":"This file cannot be previewed."})
        );
    }
    assert_eq!(
        file(&second, "tracked.txt").unwrap()["preview"]["kind"],
        "diff"
    );
    // No response carries the protected bytes.
    for response in [
        listed,
        file(&second, "ordinary.txt").unwrap(),
        file(&second, "id_ed25519").unwrap(),
    ] {
        let text = response.to_string();
        assert!(!text.contains("fixture-only"), "{text}");
        assert!(!text.contains("BEGIN PRIVATE KEY"), "{text}");
    }
    let first = Path::new(fixture.tree["path"].as_str().unwrap());
    run_test_git(first, &["switch", "-c", "replacement"]);
    assert!(preview(&fixture.tree).is_err());
    assert!(file(&fixture.tree, "tracked.txt").is_err());
}

#[cfg(unix)]
fn committed_selection(fixture: &RemovalFixture) -> serde_json::Value {
    json!({
        "projectId": fixture.project["id"], "projectPath": fixture.project["path"],
        "branch": fixture.tree["branch"], "path": fixture.tree["path"],
        "identity": fixture.tree["identity"],
    })
}

#[cfg(unix)]
fn committed_listing(fixture: &RemovalFixture) -> serde_json::Value {
    call(
        &fixture.app,
        "project_task_committed_diff",
        json!({"selection": committed_selection(fixture), "base": "comparison-base"}),
    )
    .unwrap()
}

#[cfg(unix)]
fn committed_file(fixture: &RemovalFixture, path: &str) -> serde_json::Value {
    call(
        &fixture.app,
        "project_task_committed_file",
        json!({"selection": committed_selection(fixture), "base": "comparison-base", "path": path}),
    )
    .unwrap()
}

/// Lines of 200 bytes keep the serialized hunks small while the patch bytes stay large.
#[cfg(unix)]
fn wide_lines(count: usize) -> String {
    (0..count).fold(String::new(), |mut text, i| {
        use std::fmt::Write as _;
        let _ = writeln!(text, "{i:08}{}", "x".repeat(191));
        text
    })
}

/// Adds a file named `name` to the index of the checkout at `root` without
/// making it on disk. APFS and HFS+ refuse a name that is not UTF-8, so on
/// macOS a commit can hold one only this way, as a clone from elsewhere does.
#[cfg(unix)]
fn index_non_utf8(root: &Path, name: &std::ffi::OsStr, contents: &str) {
    let source = root.join("index-source");
    std::fs::write(&source, contents).unwrap();
    let blob = run_test_git(root, &["hash-object", "-w", "index-source"]);
    std::fs::remove_file(source).unwrap();
    let mut entry = std::ffi::OsString::from("100644,");
    entry.push(std::str::from_utf8(&blob).unwrap().trim());
    entry.push(",");
    entry.push(name);
    let added = tauri::async_runtime::block_on(async {
        tokio::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["update-index", "--add", "--cacheinfo"])
            .arg(entry)
            .status()
            .await
    })
    .unwrap();
    assert!(added.success());
}

#[cfg(unix)]
#[test]
fn committed_task_comparison_lists_every_file_and_previews_one_at_a_time() {
    use std::os::unix::ffi::OsStrExt as _;
    let fixture = RemovalFixture::new("task-committed-many-files");
    run_test_git(&fixture.root, &["branch", "comparison-base"]);
    let path = Path::new(fixture.tree["path"].as_str().unwrap());
    for i in 0..129 {
        std::fs::write(
            path.join(format!("small-{i:03}.txt")),
            format!("line {i}\n"),
        )
        .unwrap();
    }
    // A patch just under the 2 MiB per-file limit keeps its hunks. Two files pass it.
    std::fs::write(path.join("wide.js"), format!("{}\n", "b".repeat(1_900_000))).unwrap();
    std::fs::write(path.join("long-line.txt"), "l".repeat(2_500_000)).unwrap();
    std::fs::write(path.join("huge.txt"), wide_lines(16_000)).unwrap();
    std::fs::write(path.join("image.bin"), [0_u8, 1, 2, 3, 0, 255]).unwrap();
    run_test_git(path, &["add", "--all"]);
    // A name that is not UTF-8 is listed, unavailable, without failing the listing.
    index_non_utf8(path, std::ffi::OsStr::from_bytes(b"caf\xe9.txt"), "odd\n");
    run_test_git(path, &["commit", "-m", "many committed files"]);

    let result = committed_listing(&fixture);
    let files = result["files"].as_array().unwrap();
    assert_eq!(files.len(), 134);
    assert_eq!(result["totalFiles"], 134);
    assert_eq!(result["totalKnown"], true);
    assert_eq!(result["truncated"], false);
    let by_path = |name: &str| files.iter().find(|f| f["path"] == name).unwrap();
    assert_eq!(
        by_path("huge.txt")["stats"],
        json!({"additions":16_000,"deletions":0,"binary":false})
    );
    assert_eq!(by_path("image.bin")["stats"]["binary"], true);
    let odd = files
        .iter()
        .find(|f| f["path"] == "caf\u{fffd}.txt")
        .unwrap();
    assert_eq!(odd["unavailable"], "The filename is not UTF-8.");
    // Listing reads no file content.
    assert!(files.iter().all(|f| f.get("content").is_none()));

    let small = committed_file(&fixture, "small-128.txt");
    assert_eq!(
        (&small["mergeBase"], &small["head"]),
        (&result["mergeBase"], &result["head"])
    );
    let line = &small["preview"]["file"]["content"]["hunks"][0]["lines"][0];
    assert_eq!(
        (&line["kind"], &line["newLine"], &line["text"]),
        (&json!("addition"), &json!(1), &json!("line 128"))
    );
    assert_eq!(
        committed_file(&fixture, "wide.js")["preview"]["file"]["content"]["kind"],
        "patch"
    );
    for name in ["long-line.txt", "huge.txt"] {
        let content = &committed_file(&fixture, name)["preview"]["file"]["content"];
        assert_eq!(content["kind"], "tooLarge", "{name}");
        assert!(content.get("hunks").is_none());
    }
    // Git order is kept for display.
    let names: Vec<&str> = files.iter().map(|f| f["path"].as_str().unwrap()).collect();
    let mut sorted = names.clone();
    sorted.sort_unstable();
    assert_eq!(names, sorted);
}

#[test]
fn committed_task_listing_is_one_git_diff_and_reports_files_past_the_limit() {
    let fixture = RemovalFixture::new("task-committed-listing-limit");
    run_test_git(&fixture.root, &["branch", "comparison-base"]);
    let path = Path::new(fixture.tree["path"].as_str().unwrap());
    let total = tauminus_app::MAX_COMMITTED_FILES + 2;
    for i in 0..total {
        std::fs::write(path.join(format!("f{i:05}.txt")), "one line\n").unwrap();
    }
    run_test_git(path, &["add", "--all"]);
    run_test_git(path, &["commit", "-m", "past the listing limit"]);

    let local = Arc::new(LocalHost::new());
    let gate = Arc::new(Gate {
        at: PauseAt::MergeDispatch,
        entered: Notify::new(),
        release: Notify::new(),
        diffs: std::sync::atomic::AtomicUsize::default(),
    });
    tauri::async_runtime::block_on(async {
        let actor = window(
            &fixture.scratch.0.join("config"),
            Arc::clone(&local),
            Arc::new(PausedGit {
                local,
                gate: Arc::clone(&gate),
            }),
        )
        .await;
        let checked = actor
            .task_read_checkout(
                &ProjectId::parse(fixture.project["id"].as_str().unwrap()).unwrap(),
                fixture.project["path"].as_str().unwrap(),
                "task/review",
                path.to_str().unwrap(),
                fixture.tree["identity"].as_str().unwrap(),
            )
            .await
            .unwrap();
        let listed = checked.committed_diff("comparison-base").await.unwrap();
        assert_eq!(listed.files.len(), tauminus_app::MAX_COMMITTED_FILES);
        assert_eq!(listed.total_files, total);
        assert!(listed.total_known);
        assert!(listed.truncated);
        assert_eq!(listed.files[0].path, "f00000.txt");
        // 1002 files cost one `git diff`, whatever the file count.
        assert_eq!(gate.diffs.load(std::sync::atomic::Ordering::SeqCst), 1);
        let file = checked
            .committed_file("comparison-base", "f00999.txt")
            .await
            .unwrap();
        assert!(matches!(
            file.preview,
            tauminus_app::CommittedPreview::Diff(ref diff) if diff.path == "f00999.txt"
        ));
        // One preview adds one `git diff` for that file only.
        assert_eq!(gate.diffs.load(std::sync::atomic::Ordering::SeqCst), 2);
    });
}

#[test]
fn reviewed_committed_task_patch_refuses_a_base_that_moves_during_the_read() {
    let fixture = RemovalFixture::new("task-moving-comparison-base");
    run_test_git(&fixture.root, &["branch", "comparison-base"]);
    let path = Path::new(fixture.tree["path"].as_str().unwrap());
    std::fs::write(path.join("tracked.txt"), "committed").unwrap();
    run_test_git(path, &["commit", "-am", "edit"]);
    let local = Arc::new(LocalHost::new());
    let gate = Arc::new(Gate {
        at: PauseAt::ComparisonRead,
        entered: Notify::new(),
        release: Notify::new(),
        diffs: std::sync::atomic::AtomicUsize::default(),
    });
    tauri::async_runtime::block_on(async {
        let actor = window(
            &fixture.scratch.0.join("config"),
            Arc::clone(&local),
            Arc::new(PausedGit {
                local,
                gate: Arc::clone(&gate),
            }),
        )
        .await;
        let checked = actor
            .task_read_checkout(
                &ProjectId::parse(fixture.project["id"].as_str().unwrap()).unwrap(),
                fixture.project["path"].as_str().unwrap(),
                "task/review",
                path.to_str().unwrap(),
                fixture.tree["identity"].as_str().unwrap(),
            )
            .await
            .unwrap();
        let read = tokio::spawn(async move { checked.committed_diff("comparison-base").await });
        tokio::time::timeout(Duration::from_secs(30), gate.entered.notified())
            .await
            .unwrap();
        let root = fixture.root.clone();
        tokio::task::spawn_blocking(move || {
            run_test_git(&root, &["branch", "-f", "comparison-base", "task/review"])
        })
        .await
        .unwrap();
        gate.release.notify_one();
        assert!(matches!(
            read.await.unwrap(),
            Err(tauminus_app::GitError::ScopeChanged(_))
        ));
    });
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario through the IPC commands, checked step by step"
)]
fn project_task_changes_read_the_selected_checkout_and_reject_its_replacement() {
    let fixture = RemovalFixture::new("task-changes-scope");
    let checkout = Path::new(fixture.tree["path"].as_str().unwrap());
    let mut selection = json!({"projectId": fixture.project["id"], "projectPath": fixture.project["path"],
        "branch": fixture.tree["branch"], "path": fixture.tree["path"], "identity": fixture.tree["identity"]});
    let status = |selection: &serde_json::Value| {
        call(
            &fixture.app,
            "project_task_status",
            json!({"selection":selection}),
        )
    };
    let diff = |selection: &serde_json::Value, scope: &str| {
        call(
            &fixture.app,
            "project_task_diff",
            json!({"selection":selection,"path":"tracked.txt","scope":scope}),
        )
    };
    let draft = |selection: &serde_json::Value| {
        call(
            &fixture.app,
            "project_task_pull_request_text",
            json!({"selection":selection,"base":"draft-base"}),
        )
    };
    run_test_git(checkout, &["branch", "draft-base", "HEAD"]);
    assert!(draft(&selection).is_err());
    std::fs::write(checkout.join("committed-in-task.txt"), b"committed\n").unwrap();
    run_test_git(checkout, &["add", "committed-in-task.txt"]);
    run_test_git(checkout, &["commit", "-m", "task change"]);
    std::fs::write(fixture.root.join("tracked.txt"), b"parent change\n").unwrap();
    std::fs::write(fixture.root.join("parent-only.txt"), b"parent only").unwrap();
    std::fs::write(checkout.join("tracked.txt"), b"task index\n").unwrap();
    run_test_git(checkout, &["add", "tracked.txt"]);
    std::fs::write(checkout.join("tracked.txt"), b"task working tree\n").unwrap();
    std::fs::write(checkout.join("task-only.txt"), b"task only").unwrap();
    let description = draft(&selection).unwrap();
    let description = description.as_str().unwrap();
    assert!(description.contains("Head: task/review"));
    assert!(description.contains("committed-in-task.txt  (+1, -0)"));
    assert!(!description.contains("parent-only.txt"));
    assert!(!description.contains("tracked.txt"));
    let result = status(&selection).unwrap();
    assert_eq!(result["branch"]["name"], "task/review");
    assert_eq!(result["repoRoot"], fixture.tree["path"]);
    let mut files: Vec<_> = result["entries"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["path"].as_str().unwrap(), e["staged"].as_bool().unwrap()))
        .collect();
    files.sort_unstable();
    assert_eq!(
        files,
        [
            ("task-only.txt", false),
            ("tracked.txt", false),
            ("tracked.txt", true)
        ]
    );
    for (scope, before, after) in [
        ("staged", "base", "task index"),
        ("unstaged", "task index", "task working tree"),
    ] {
        let patch = diff(&selection, scope).unwrap();
        let lines: Vec<_> = patch["content"]["hunks"][0]["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| {
                (
                    line["kind"].as_str().unwrap(),
                    line["text"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(lines, [("deletion", before), ("addition", after)]);
    }

    let moved = fixture.scratch.0.join("previous-task");
    run_test_git(
        &fixture.root,
        &[
            "worktree",
            "move",
            checkout.to_str().unwrap(),
            moved.to_str().unwrap(),
        ],
    );
    assert!(diff(&selection, "unstaged").is_err());
    run_test_git(&moved, &["switch", "--detach"]);
    run_test_git(
        &fixture.root,
        &["worktree", "add", checkout.to_str().unwrap(), "task/review"],
    );
    std::fs::write(checkout.join("tracked.txt"), b"replacement checkout\n").unwrap();
    assert!(status(&selection).is_err());
    assert!(diff(&selection, "unstaged").is_err());
    assert!(draft(&selection).is_err());
    selection["identity"] = fixture.list()[0]["identity"].clone();
    assert!(diff(&selection, "unstaged").is_ok());

    run_test_git(checkout, &["restore", "tracked.txt"]);
    run_test_git(
        &fixture.root,
        &["worktree", "remove", checkout.to_str().unwrap()],
    );
    run_test_git(
        &fixture.root,
        &["worktree", "add", checkout.to_str().unwrap(), "task/review"],
    );
    assert!(diff(&selection, "unstaged").is_err());
    selection["identity"] = fixture.list()[0]["identity"].clone();
    assert!(status(&selection).is_ok());

    let relocated = fixture.scratch.0.join("relocated");
    init_test_git(&relocated);
    call(
        &fixture.app,
        "project_set_path",
        json!({"id":fixture.project["id"], "path":relocated}),
    )
    .unwrap();
    assert!(status(&selection).is_err());
    assert!(diff(&selection, "unstaged").is_err());
}

#[test]
fn project_task_worktree_removal_preserves_late_files_and_the_independent_index() {
    let fixture = RemovalFixture::new("late-worktree-write");
    let path = Path::new(fixture.tree["path"].as_str().unwrap());
    let head = run_test_git(path, &["rev-parse", "HEAD"]);
    let original_git_dir = run_test_git(path, &["rev-parse", "--absolute-git-dir"]);
    let (gate, operation) = fixture.pause_removal();
    std::fs::write(path.join("ignored.txt"), b"late private bytes").unwrap();
    // Write the new version directly to the index, leaving the tracked file untouched.
    let index_input = fixture.scratch.0.join("staged-only");
    std::fs::write(&index_input, b"late staged bytes").unwrap();
    let blob = run_test_git(
        path,
        &["hash-object", "-w", "--", index_input.to_str().unwrap()],
    );
    let cache_info = format!(
        "100644,{},tracked.txt",
        String::from_utf8_lossy(&blob).trim()
    );
    run_test_git(path, &["update-index", "--cacheinfo", &cache_info]);
    #[cfg(unix)]
    let mut open_file = std::fs::OpenOptions::new()
        .append(true)
        .open(path.join("tracked.txt"))
        .unwrap();
    gate.release.notify_one();
    let recovery = tauri::async_runtime::block_on(operation).unwrap().unwrap();
    let recovery = Path::new(recovery.as_str());
    assert!(!path.exists());
    assert_eq!(
        std::fs::read(recovery.join("tracked.txt")).unwrap(),
        b"base"
    );
    assert_eq!(
        run_test_git(recovery, &["show", ":tracked.txt"]),
        b"late staged bytes"
    );
    assert_eq!(
        run_test_git(recovery, &["rev-parse", "--absolute-git-dir"]),
        original_git_dir
    );
    assert_eq!(
        run_test_git(recovery, &["branch", "--show-current"]),
        Vec::<u8>::new()
    );
    assert_eq!(run_test_git(recovery, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        run_test_git(&fixture.root, &["rev-parse", "refs/heads/task/review"]),
        head
    );
    assert_eq!(
        std::fs::read(recovery.join("ignored.txt")).unwrap(),
        b"late private bytes"
    );
    #[cfg(unix)]
    {
        use std::io::Write as _;
        open_file.write_all(b" via open handle").unwrap();
        assert_eq!(
            std::fs::read(recovery.join("tracked.txt")).unwrap(),
            b"base via open handle"
        );
    }
    assert_eq!(fixture.list(), json!([]));
    assert_eq!(
        run_test_git(&fixture.root, &["worktree", "list", "--porcelain"])
            .split(|&byte| byte == b'\n')
            .filter(|line| line.starts_with(b"worktree "))
            .count(),
        2
    );
    assert_recreated_checkout_is_independent(
        &fixture.root,
        path,
        recovery,
        &original_git_dir,
        &head,
    );
}

fn assert_recreated_checkout_is_independent(
    root: &Path,
    path: &Path,
    recovery: &Path,
    original_git_dir: &[u8],
    head: &[u8],
) {
    run_test_git(
        root,
        &["worktree", "add", path.to_str().unwrap(), "task/review"],
    );
    assert_ne!(
        run_test_git(path, &["rev-parse", "--absolute-git-dir"]),
        original_git_dir
    );
    assert_eq!(
        run_test_git(path, &["status", "--porcelain"]),
        Vec::<u8>::new()
    );
    assert_eq!(run_test_git(path, &["show", ":tracked.txt"]), b"base");
    std::fs::write(recovery.join("tracked.txt"), b"recovery-only staging").unwrap();
    run_test_git(recovery, &["add", "--", "tracked.txt"]);
    assert_eq!(
        run_test_git(recovery, &["show", ":tracked.txt"]),
        b"recovery-only staging"
    );
    assert_eq!(run_test_git(path, &["show", ":tracked.txt"]), b"base");
    assert_eq!(
        run_test_git(path, &["status", "--porcelain"]),
        Vec::<u8>::new()
    );
    assert_eq!(run_test_git(path, &["rev-parse", "HEAD"]), head);
}

#[test]
fn project_task_worktree_removal_leaves_a_switched_branch_at_its_original_path() {
    let fixture = RemovalFixture::new("switched-task-checkout");
    let path = Path::new(fixture.tree["path"].as_str().unwrap());
    let head = run_test_git(path, &["rev-parse", "HEAD"]);
    let (gate, operation) = fixture.pause_removal();
    run_test_git(path, &["switch", "-c", "other-task"]);
    std::fs::write(path.join("tracked.txt"), b"staged on other task").unwrap();
    run_test_git(path, &["add", "--", "tracked.txt"]);
    std::fs::write(path.join("tracked.txt"), b"unstaged on other task").unwrap();
    let git_dir = run_test_git(path, &["rev-parse", "--absolute-git-dir"]);
    let admin = Path::new(std::str::from_utf8(&git_dir).unwrap().trim());
    let index = std::fs::read(admin.join("index")).unwrap();

    gate.release.notify_one();
    let result = tauri::async_runtime::block_on(operation).unwrap();
    assert!(
        matches!(result, Err(tauminus_app::TaskWorktreeError::Selection)),
        "{result:?}"
    );
    assert_eq!(
        run_test_git(path, &["rev-parse", "--absolute-git-dir"]),
        git_dir
    );
    assert_eq!(run_test_git(path, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        run_test_git(path, &["symbolic-ref", "HEAD"]),
        b"refs/heads/other-task\n"
    );
    assert_eq!(
        std::fs::read(path.join("tracked.txt")).unwrap(),
        b"unstaged on other task"
    );
    assert_eq!(std::fs::read(admin.join("index")).unwrap(), index);
    assert_eq!(
        run_test_git(path, &["show", ":tracked.txt"]),
        b"staged on other task"
    );
}

#[test]
fn project_task_worktree_removal_refuses_lossy_clean_filters_without_running_them() {
    let fixture = RemovalFixture::new("lossy-worktree-filter");
    let path = Path::new(fixture.tree["path"].as_str().unwrap());
    run_test_git(
        path,
        &[
            "config",
            "filter.notebook.clean",
            "touch ../helper-ran; sed '/^output:/d'",
        ],
    );
    std::fs::write(path.join(".gitattributes"), b"*.nb filter=notebook\n").unwrap();
    std::fs::write(path.join("notes.nb"), b"cell\noutput: original task data\n").unwrap();
    run_test_git(path, &["add", ".gitattributes", "notes.nb"]);
    run_test_git(path, &["commit", "-m", "notebook"]);
    let marker = fixture.scratch.0.join("helper-ran");
    std::fs::remove_file(&marker).unwrap();
    let notebook = b"cell\noutput: unique task result\n";
    std::fs::write(path.join("notes.nb"), notebook).unwrap();
    assert_eq!(
        run_test_git(path, &["status", "--porcelain", "--untracked-files=no"]),
        Vec::<u8>::new()
    );
    assert!(marker.exists());
    std::fs::remove_file(&marker).unwrap();

    let error = fixture.remove(&fixture.tree).unwrap_err();
    assert!(
        error["message"].as_str().unwrap().contains("clean filters"),
        "{error}"
    );
    assert_eq!(std::fs::read(path.join("notes.nb")).unwrap(), notebook);
    assert!(!marker.exists());
    assert_eq!(fixture.list(), json!([fixture.tree]));
}

#[test]
fn project_task_worktree_removal_keeps_the_branch_and_commits() {
    let fixture = RemovalFixture::new("task-worktree-removal");
    let path = Path::new(fixture.tree["path"].as_str().unwrap());
    std::fs::write(path.join("notes.txt"), b"task commit").unwrap();
    run_test_git(path, &["add", "notes.txt"]);
    run_test_git(path, &["commit", "-m", "task notes"]);
    let head = run_test_git(path, &["rev-parse", "HEAD"]);
    let recovery = fixture.remove(&fixture.tree).unwrap();
    assert_eq!(
        std::fs::read(Path::new(recovery.as_str().unwrap()).join("notes.txt")).unwrap(),
        b"task commit"
    );
    assert!(!path.exists());
    assert_eq!(fixture.list(), json!([]));
    assert_eq!(
        run_test_git(&fixture.root, &["rev-parse", "task/review"]),
        head
    );
    assert!(fixture.root.join("tracked.txt").exists());
}

#[test]
fn project_task_worktree_removal_respects_a_git_lock() {
    let fixture = RemovalFixture::new("locked-task-worktree-removal");
    let path = fixture.tree["path"].as_str().unwrap();
    run_test_git(&fixture.root, &["worktree", "lock", path]);
    assert!(fixture.remove(&fixture.tree).is_err());
    assert_eq!(
        std::fs::read(Path::new(path).join("tracked.txt")).unwrap(),
        b"base"
    );
    assert_eq!(fixture.list(), json!([fixture.tree]));
}

#[test]
fn project_task_worktree_removal_refuses_stale_or_foreign_selections() {
    let fixture = RemovalFixture::new("task-worktree-stale-selection");
    let path = Path::new(fixture.tree["path"].as_str().unwrap());
    let mut selection = fixture.tree.clone();
    selection["path"] = json!(fixture.root);
    assert!(fixture.remove(&selection).is_err());
    selection = fixture.tree.clone();
    selection["branch"] = json!("task/elsewhere");
    assert!(fixture.remove(&selection).is_err());
    run_test_git(path, &["switch", "-c", "different"]);
    assert!(fixture.remove(&fixture.tree).is_err());
    assert!(path.join("tracked.txt").exists());

    run_test_git(path, &["switch", "task/review"]);
    std::fs::rename(path, fixture.root.with_file_name("moved")).unwrap();
    init_test_git(path);
    run_test_git(path, &["commit", "--allow-empty", "-m", "replacement"]);
    assert!(fixture.remove(&fixture.tree).is_err());
    assert!(path.join(".git").is_dir());
}

#[test]
fn project_task_worktree_removal_refuses_tracked_untracked_and_ignored_changes() {
    let fixture = RemovalFixture::new("task-worktree-dirty-removal");
    let path = Path::new(fixture.tree["path"].as_str().unwrap());
    for name in ["tracked.txt", "new.txt", "ignored.txt"] {
        std::fs::write(path.join(name), b"keep this").unwrap();
        let error = fixture.remove(&fixture.tree).unwrap_err();
        assert!(
            error["message"].as_str().unwrap().contains("changes"),
            "{error}"
        );
        assert_eq!(std::fs::read(path.join(name)).unwrap(), b"keep this");
        assert_eq!(fixture.list(), json!([fixture.tree]));
        if name == "tracked.txt" {
            run_test_git(path, &["restore", name]);
        } else {
            std::fs::remove_file(path.join(name)).unwrap();
        }
    }
}

struct RemovalFixture {
    app: tauri::App<tauri::test::MockRuntime>,
    scratch: super::Scratch,
    root: std::path::PathBuf,
    project: serde_json::Value,
    tree: serde_json::Value,
}

#[test]
fn project_task_worktree_removal_refuses_changes_hidden_by_index_flags() {
    let fixture = RemovalFixture::new("task-worktree-hidden-changes");
    let path = Path::new(fixture.tree["path"].as_str().unwrap());
    for (set, unset) in [
        ("--assume-unchanged", "--no-assume-unchanged"),
        ("--skip-worktree", "--no-skip-worktree"),
    ] {
        run_test_git(path, &["update-index", set, "tracked.txt"]);
        std::fs::write(path.join("tracked.txt"), b"hidden change").unwrap();
        assert_eq!(run_test_git(path, &["status", "--porcelain"]), b"");
        let error = fixture.remove(&fixture.tree).unwrap_err();
        assert!(
            error["message"].as_str().unwrap().contains("index flags"),
            "{error}"
        );
        assert_eq!(
            std::fs::read(path.join("tracked.txt")).unwrap(),
            b"hidden change"
        );
        assert_eq!(fixture.list(), json!([fixture.tree]));
        run_test_git(path, &["update-index", unset, "tracked.txt"]);
        run_test_git(path, &["restore", "tracked.txt"]);
    }
}

type RemovalOperation = tauri::async_runtime::JoinHandle<
    Result<tauminus_domain::HostPath, tauminus_app::TaskWorktreeError>,
>;

impl RemovalFixture {
    fn new(label: &str) -> Self {
        Self::with_ref_format(label, None).expect("ordinary Git fixture")
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "a synchronous test, with no async runtime to block"
    )]
    #[expect(
        clippy::print_stderr,
        reason = "a fixture this Git cannot make says why its test does nothing"
    )]
    fn with_ref_format(label: &str, format: Option<&str>) -> Option<Self> {
        let (app, scratch) = app(label);
        let root = scratch.0.join("notes");
        if let Some(format) = format {
            let init = std::process::Command::new("git")
                .args([
                    "init",
                    "--quiet",
                    "-b",
                    "main",
                    &format!("--ref-format={format}"),
                ])
                .arg(&root)
                .env("LC_ALL", "C")
                .output()
                .unwrap();
            if !init.status.success() {
                let err = String::from_utf8_lossy(&init.stderr);
                if err.contains("unknown option") && err.contains("ref-format") {
                    eprintln!("This Git cannot initialize a {format} worktree: {err}");
                    return None;
                }
                panic!("git init --ref-format={format} failed: {err}");
            }
            super::configure_test_git(&root);
        } else {
            init_test_git(&root);
        }
        std::fs::write(root.join(".gitignore"), b"ignored.txt\n").unwrap();
        std::fs::write(root.join("tracked.txt"), b"base").unwrap();
        run_test_git(&root, &["add", ".gitignore", "tracked.txt"]);
        run_test_git(&root, &["commit", "-m", "fixture"]);
        let project =
            call(&app, "project_add", json!({"input":{"path":root}})).unwrap()["added"].clone();
        let tree = call(
            &app,
            "project_create_worktree",
            json!({"id":project["id"], "expectedPath":project["path"], "name":"review"}),
        )
        .unwrap();
        Some(Self {
            app,
            scratch,
            root,
            project,
            tree,
        })
    }

    fn pause_removal(&self) -> (Arc<Gate>, RemovalOperation) {
        let local = Arc::new(LocalHost::new());
        let gate = Arc::new(Gate {
            at: PauseAt::RemovalDispatch,
            entered: Notify::new(),
            release: Notify::new(),
            diffs: std::sync::atomic::AtomicUsize::default(),
        });
        let actor = tauri::async_runtime::block_on(window(
            &self.scratch.0.join("config"),
            Arc::clone(&local),
            Arc::new(PausedGit {
                local,
                gate: Arc::clone(&gate),
            }),
        ));
        let id = ProjectId::parse(self.project["id"].as_str().unwrap()).unwrap();
        let expected = self.project["path"].as_str().unwrap().to_owned();
        let selected = self.tree["path"].as_str().unwrap().to_owned();
        let operation = tauri::async_runtime::spawn(async move {
            actor
                .remove_task_worktree(
                    &id,
                    &expected,
                    "task/review",
                    &selected,
                    Arc::new(LocalProjectFs::new()),
                    rand::random(),
                )
                .await
        });
        tauri::async_runtime::block_on(async {
            tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
                .await
                .unwrap();
        });
        (gate, operation)
    }

    fn remove(
        &self,
        selection: &serde_json::Value,
    ) -> Result<serde_json::Value, serde_json::Value> {
        call(
            &self.app,
            "project_remove_worktree",
            json!({"id":self.project["id"], "expectedPath":self.project["path"],
                "branch":selection["branch"], "path":selection["path"]}),
        )
    }

    fn list(&self) -> serde_json::Value {
        call(
            &self.app,
            "project_task_worktrees",
            json!({"id":self.project["id"]}),
        )
        .unwrap()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PauseAt {
    ComparisonRead,
    DestinationCheck,
    GitDispatch,
    RemovalDispatch,
    MergeDispatch,
    OrchestrationDispatch,
}

struct Gate {
    at: PauseAt,
    entered: Notify,
    release: Notify,
    /// Git diff processes dispatched through this gate.
    diffs: std::sync::atomic::AtomicUsize,
}

impl Gate {
    async fn pause(&self, at: PauseAt) {
        if self.at == at {
            self.entered.notify_one();
            self.release.notified().await;
        }
    }
}

struct PausedGit {
    local: Arc<LocalHost>,
    gate: Arc<Gate>,
}

impl HostExec for PausedGit {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        self.local.run(host, request)
    }

    fn bind<'a>(
        &'a self,
        host: &'a HostRef,
        live_only: bool,
    ) -> BoxFuture<'a, Result<Arc<dyn BoundHostExec>, ExecError>> {
        Box::pin(async move {
            Ok(Arc::new(PausedCheckout {
                inner: self.local.bind(host, live_only).await?,
                gate: Arc::clone(&self.gate),
            }) as Arc<dyn BoundHostExec>)
        })
    }
}

struct PausedCheckout {
    inner: Arc<dyn BoundHostExec>,
    gate: Arc<Gate>,
}

impl BoundHostExec for PausedCheckout {
    fn dir_identity<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<DirIdentity>, ExecError>> {
        self.inner.dir_identity(path)
    }

    fn inspect_file<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<PinnedFile>, ExecError>> {
        self.inner.inspect_file(path)
    }

    fn path_absent<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<bool, ExecError>> {
        Box::pin(async move {
            self.gate.pause(PauseAt::DestinationCheck).await;
            self.inner.path_absent(path).await
        })
    }

    fn run_git_branch_merge(
        &self,
        request: ExecRequest,
        checkout: String,
        branch: String,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            self.gate.pause(PauseAt::MergeDispatch).await;
            self.inner
                .run_git_branch_merge(request, checkout, branch)
                .await
        })
    }

    fn run_orchestrated(
        &self,
        request: ExecRequest,
        permit: tauminus_app::agents::OrchestrationPermit,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            self.gate.pause(PauseAt::OrchestrationDispatch).await;
            self.inner.run_orchestrated(request, permit).await
        })
    }

    fn run_worktree_move(
        &self,
        request: ExecRequest,
        git_dir: String,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            self.gate.pause(PauseAt::RemovalDispatch).await;
            self.inner.run_worktree_move(request, git_dir).await
        })
    }

    fn run_cancellable(
        &self,
        request: ExecRequest,
        cancel: Option<watch::Receiver<bool>>,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            if request.argv.iter().any(|arg| arg == "diff") {
                self.gate
                    .diffs
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            // The committed comparison lists its files once with numstat and no patch.
            if request.argv.iter().any(|arg| arg == "--numstat")
                && !request.argv.iter().any(|arg| arg == "--patch")
            {
                self.gate.pause(PauseAt::ComparisonRead).await;
            }
            // A task checkout's registration. Creation asks Git about the branch
            // first, and a gate is released only once.
            if request
                .argv
                .windows(2)
                .any(|pair| pair == ["worktree", "add"])
            {
                self.gate.pause(PauseAt::GitDispatch).await;
            }
            self.inner.run_cancellable(request, cancel).await
        })
    }
}

async fn window(config: &Path, local: Arc<LocalHost>, exec: Arc<dyn HostExec>) -> Projects {
    let hosts = HostBook::open(Arc::new(JsonHostStore::new(config.join("hosts.json"))))
        .await
        .unwrap();
    Projects::open(
        Arc::new(JsonProjectStore::new(config.join("projects.json"))),
        local,
        exec,
        Arc::new(hosts),
        None,
    )
    .await
    .unwrap()
}

#[test]
fn ordinary_projects_list_returns_the_published_projects_during_a_save() {
    let (app, dir) = app("project-list-during-save");
    let add = |name: &str| {
        let path = dir.0.join(name);
        std::fs::create_dir(&path).unwrap();
        call(
            &app,
            "project_add",
            json!({"input": {"path": path, "name": name}}),
        )
        .unwrap()
    };
    let first = add("First");
    let second = add("Second");
    let id = ProjectId::parse(second["added"]["id"].as_str().unwrap()).unwrap();
    let published = call(&app, "projects_list", json!({})).unwrap();
    assert!(published.as_array().unwrap().contains(&first["added"]));
    assert!(published.as_array().unwrap().contains(&second["added"]));

    let state = app.state::<crate::projects::ProjectsState>();
    let projects = state.projects().unwrap();
    let store = JsonProjectStore::new(dir.0.join("config/projects.json"));
    let webview = app.get_webview_window("main").unwrap();
    tauri::async_runtime::block_on(async {
        let (writers, _) = store.hold_project(&id).await.unwrap();
        let mut rename = std::pin::pin!(projects.rename(&id, "Renamed"));
        // Start the rename while its file writer is excluded, then leave the
        // future suspended at save until after the ordinary webview reply.
        tokio::select! {
            biased;
            result = &mut rename => panic!("rename should be waiting for the writer: {result:?}"),
            () = std::future::ready(()) => {}
        }
        drop(writers);
        let list = tauri::async_runtime::spawn_blocking(move || {
            super::call_from(&webview, "projects_list", json!({}))
        });
        let during = tokio::time::timeout(Duration::from_secs(5), list).await;
        rename.await.unwrap();
        assert_eq!(
            during
                .expect("list waited for the paused rename")
                .unwrap()
                .unwrap(),
            published
        );
    });
    let after = call(&app, "projects_list", json!({})).unwrap();
    assert!(after.as_array().unwrap().contains(&first["added"]));
    assert!(
        after
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["id"] == second["added"]["id"] && p["name"] == "Renamed")
    );
}

#[test]
fn new_local_terminal_starts_in_the_committed_folder_or_home_after_removal() {
    let (app, dir) = app("shortcut-committed-cwd");
    let old = dir.0.join("old");
    let moved = dir.0.join("moved");
    let home = dir.0.join("home");
    for folder in [&old, &moved] {
        std::fs::create_dir(folder).unwrap();
    }
    let added = call(&app, "project_add", json!({"input": {"path": old}})).unwrap();
    let id = ProjectId::parse(added["added"]["id"].as_str().unwrap()).unwrap();
    let local = Arc::new(LocalHost::new());
    let writer =
        tauri::async_runtime::block_on(window(&dir.0.join("config"), Arc::clone(&local), local));
    tauri::async_runtime::block_on(writer.set_path(&id, moved.to_str().unwrap())).unwrap();
    let published = || call(&app, "projects_list", json!({})).unwrap();
    let original = published();
    assert!(
        original
            .as_array()
            .unwrap()
            .iter()
            .any(|row| row["id"] == added["added"]["id"]
                && Path::new(row["path"].as_str().unwrap()) == old)
    );

    // Let the actual shell create a relative marker to report where it started.
    let open = |marker: &str, expected: &Path| {
        let ids = call(&app, "local_terminal_project_ids", json!({})).unwrap();
        let project = if ids.as_array().unwrap().contains(&added["added"]["id"]) {
            id.as_str()
        } else {
            "home"
        };
        let handle = call(
            &app,
            "session_open",
            json!({
                "project": project, "size": {"cols": 80, "rows": 24},
                "onOutput": "__CHANNEL__:1", "onExit": "__CHANNEL__:2"
            }),
        )
        .unwrap();
        // ConPTY waits for the cursor report that xterm.js sends on startup.
        #[cfg(windows)]
        call(
            &app,
            "session_write",
            json!({"id": handle, "data": "\u{1b}[1;1R"}),
        )
        .unwrap();
        let write = call(
            &app,
            "session_write",
            json!({"id": handle, "data": format!("echo here > {marker}\r")}),
        );
        let observed = tauri::async_runtime::block_on(async {
            tokio::time::timeout(Duration::from_secs(10), async {
                while ![&old, &moved, &home]
                    .iter()
                    .any(|path| path.join(marker).is_file())
                {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
        });
        call(&app, "session_close", json!({"id": handle})).unwrap();
        write.unwrap();
        observed.expect("shell did not create its relative marker");
        for folder in [&old, &moved, &home] {
            assert_eq!(
                folder.join(marker).is_file(),
                folder.as_path() == expected,
                "{}",
                folder.display()
            );
        }
    };
    open("shortcut-moved.txt", &moved);
    let notes = crate::diff_notes::service(&app.state::<crate::settings::StateDb>()).unwrap();
    tauri::async_runtime::block_on(writer.remove(&id, &notes)).unwrap();
    assert_eq!(published(), original);
    open("shortcut-removed.txt", &home);
}

#[test]
fn reopening_reads_another_windows_saved_worktree_project() {
    let (app, dir) = app("worktree-reopen");
    let original = dir.0.join("original");
    let moved = dir.0.join("moved");
    for folder in [&original, &moved] {
        init_test_git(folder);
        run_test_git(folder, &["commit", "--allow-empty", "-m", "fixture"]);
    }
    let added = call(&app, "project_add", json!({"input":{"path": original}})).unwrap();
    let project = &added["added"];
    let id = ProjectId::parse(project["id"].as_str().unwrap()).unwrap();
    let local = Arc::new(LocalHost::new());
    let writer =
        tauri::async_runtime::block_on(window(&dir.0.join("config"), Arc::clone(&local), local));
    tauri::async_runtime::block_on(writer.set_path(&id, moved.to_str().unwrap())).unwrap();

    let create = |path: &str, name: &str| {
        call(
            &app,
            "project_create_worktree",
            json!({
                "id": id.as_str(), "expectedPath": path, "name": name
            }),
        )
    };
    let refused = create(project["path"].as_str().unwrap(), "stale").unwrap_err();
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("Reopen Task worktrees")
    );
    let list = || call(&app, "projects_list", json!({"refresh": true})).unwrap();
    let refreshed = list();
    let current = refreshed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == project["id"])
        .unwrap();
    let path = current["path"].as_str().unwrap();
    assert_eq!(Path::new(path), moved);
    let created = create(path, "fresh").unwrap();
    assert_eq!(
        Path::new(created["path"].as_str().unwrap()),
        dir.0.join("moved-task-fresh")
    );
    assert_eq!(
        call(&app, "project_task_worktrees", json!({"id": id.as_str()})).unwrap(),
        json!([created])
    );
    assert_eq!(
        String::from_utf8(run_test_git(
            &dir.0.join("moved-task-fresh"),
            &["branch", "--show-current"]
        ))
        .unwrap()
        .trim(),
        "task/fresh"
    );
    assert!(!dir.0.join("original-task-fresh").exists());
    assert_eq!(
        run_test_git(&original, &["branch", "--list", "task/fresh"]),
        Vec::<u8>::new()
    );

    let notes = crate::diff_notes::service(&app.state::<crate::settings::StateDb>()).unwrap();
    tauri::async_runtime::block_on(writer.remove(&id, &notes)).unwrap();
    assert!(
        list()
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["id"] != project["id"])
    );
    assert!(create(path, "removed").is_err());
    for folder in [&original, &moved] {
        assert_eq!(
            run_test_git(folder, &["branch", "--list", "task/stale", "task/removed"]),
            Vec::<u8>::new()
        );
        for name in ["stale", "removed"] {
            assert!(
                !dir.0
                    .join(format!(
                        "{}-task-{name}",
                        folder.file_name().unwrap().to_str().unwrap()
                    ))
                    .exists()
            );
        }
    }
}

#[test]
fn saved_project_ownership_orders_task_checkout_against_other_windows() {
    let (app, dir) = app("task-worktree-windows");
    let physical = &dir.0;
    let config = dir.0.join("config");
    let replacement = physical.join("replacement");
    init_test_git(&replacement);
    run_test_git(
        &replacement,
        &["commit", "--allow-empty", "-m", "replacement"],
    );

    for (label, at, remove) in [
        ("retargeted", PauseAt::DestinationCheck, false),
        ("removed", PauseAt::DestinationCheck, true),
        ("creating", PauseAt::GitDispatch, false),
    ] {
        let root = physical.join(label);
        init_test_git(&root);
        run_test_git(&root, &["commit", "--allow-empty", "-m", "original"]);
        let added = call(&app, "project_add", json!({"input":{"path":root}})).unwrap();
        let id = ProjectId::parse(added["added"]["id"].as_str().unwrap()).unwrap();
        let expected = added["added"]["path"].as_str().unwrap().to_owned();
        let gate = Arc::new(Gate {
            at,
            entered: Notify::new(),
            release: Notify::new(),
            diffs: std::sync::atomic::AtomicUsize::default(),
        });
        let local = Arc::new(LocalHost::new());
        let actor = tauri::async_runtime::block_on(window(
            &config,
            Arc::clone(&local),
            Arc::new(PausedGit {
                local: Arc::clone(&local),
                gate: Arc::clone(&gate),
            }),
        ));
        let task_id = id.clone();
        let create = tauri::async_runtime::spawn(async move {
            actor
                .create_task_worktree(&task_id, &expected, "review")
                .await
        });
        tauri::async_runtime::block_on(async {
            tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
                .await
                .unwrap();
        });
        let target = physical.join(format!("{label}-task-review"));

        if at == PauseAt::GitDispatch {
            let writer = tauri::async_runtime::block_on(window(&config, Arc::clone(&local), local));
            tauri::async_runtime::block_on(async {
                let mut retarget =
                    std::pin::pin!(writer.set_path(&id, replacement.to_str().unwrap()));
                assert!(
                    tokio::time::timeout(Duration::from_millis(150), &mut retarget)
                        .await
                        .is_err()
                );
                gate.release.notify_one();
                let created = create.await.unwrap().unwrap();
                assert_eq!(Path::new(created.path.as_str()), target);
                retarget.await.unwrap();
            });
            assert_eq!(
                String::from_utf8(run_test_git(&target, &["branch", "--show-current"]))
                    .unwrap()
                    .trim(),
                "task/review"
            );
        } else {
            if remove {
                call(&app, "project_remove", json!({"id":id.as_str()})).unwrap();
            } else {
                call(
                    &app,
                    "project_set_path",
                    json!({"id":id.as_str(),"path":replacement}),
                )
                .unwrap();
            }
            gate.release.notify_one();
            let error = tauri::async_runtime::block_on(create).unwrap().unwrap_err();
            assert!(
                error.to_string().contains("Reopen Task worktrees"),
                "{error}"
            );
            assert_eq!(
                run_test_git(&root, &["branch", "--list", "task/review"]),
                b""
            );
            assert!(!target.exists());
            if !remove {
                call(&app, "project_remove", json!({"id":id.as_str()})).unwrap();
            }
        }
        assert_eq!(
            run_test_git(&replacement, &["branch", "--list", "task/review"]),
            b""
        );
        assert!(!physical.join("replacement-task-review").exists());
    }
}

#[test]
fn orchestration_checkout_allows_another_window_to_save_while_host_verification_is_paused() {
    let (app, scratch) = app("orchestration-concurrent-save");
    let root = scratch.0.join("selected");
    let other = scratch.0.join("other");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&other).unwrap();
    let id = ProjectId::parse(&super::git_test_project(&app, &root)).unwrap();
    let other_id = ProjectId::parse(&super::git_test_project(&app, &other)).unwrap();
    let gate = Arc::new(Gate {
        at: PauseAt::DestinationCheck,
        entered: Notify::new(),
        release: Notify::new(),
        diffs: std::sync::atomic::AtomicUsize::default(),
    });
    let local = Arc::new(LocalHost::new());
    let state = app.state::<crate::projects::ProjectsState>();
    tauri::async_runtime::block_on(async {
        let actor = window(
            &scratch.0.join("config"),
            Arc::clone(&local),
            Arc::new(PausedGit {
                local,
                gate: Arc::clone(&gate),
            }),
        )
        .await;
        let verifying = tauri::async_runtime::spawn(async move {
            actor
                .orchestration_checkout(&id, &HostRef::Local, None)
                .await
        });
        tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
            .await
            .unwrap();
        let saved = state.projects().unwrap().rename(&other_id, "Renamed").await;
        gate.release.notify_one();
        let verified = verifying.await.unwrap().unwrap();
        assert_eq!(Path::new(verified.path.as_str()), root);
        saved.unwrap();
    });
}

#[test]
fn orchestration_checkout_pins_the_registered_worktree_and_project_policy() {
    let (app, scratch) = app("orchestration-pinned-checkout");
    let root = scratch.0.join("project");
    let linked = scratch.0.join("detached checkout");
    init_test_git(&root);
    run_test_git(&root, &["commit", "--allow-empty", "-m", "fixture"]);
    run_test_git(
        &root,
        &[
            "worktree",
            "add",
            "--detach",
            "--",
            linked.to_str().unwrap(),
        ],
    );
    run_test_git(
        &root,
        &[
            "config",
            "--local",
            "tauminus.worktreeSetup",
            orchestration_test_setup(),
        ],
    );
    let id = ProjectId::parse(&super::git_test_project(&app, &root)).unwrap();
    let state = app.state::<crate::projects::ProjectsState>();
    let projects = state.projects().unwrap();
    let check = || {
        tauri::async_runtime::block_on(projects.orchestration_checkout(
            &id,
            &HostRef::Local,
            linked.to_str(),
        ))
    };
    let checked = check().unwrap();
    assert_eq!(checked.policy.setup_commands, [orchestration_test_setup()]);
    assert_eq!(Path::new(checked.path.as_str()), linked);
    let dispatch = || {
        let mut request = ExecRequest::new(vec!["git".into(), "--version".into()]);
        request.dispatch_pins.clone_from(&checked.pins);
        tauri::async_runtime::block_on(LocalHost::new().run(&HostRef::Local, request))
    };
    assert_eq!(dispatch().unwrap().code, Some(0));
    run_test_git(
        &root,
        &["config", "--local", "--unset-all", "tauminus.worktreeSetup"],
    );
    assert!(matches!(dispatch(), Err(ExecError::ScopeChanged(_))));
    drop(checked);
    let checked = check().unwrap();
    assert_eq!(checked.policy.setup_commands, Vec::<String>::new());
    drop(checked);
    run_test_git(
        &root,
        &["config", "--local", "tauminus.worktreeSetup", "invalid"],
    );
    assert!(matches!(
        check(),
        Err(tauminus_app::TaskWorktreeError::OrchestrationPolicy)
    ));
}

#[test]
fn orchestration_setup_policy_checks_command_argument_and_byte_limits() {
    let (app, scratch) = app("orchestration-setup-bounds");
    let root = scratch.0.join("repo");
    init_test_git(&root);
    let id = ProjectId::parse(&super::git_test_project(&app, &root)).unwrap();
    let state = app.state::<crate::projects::ProjectsState>();
    let projects = state.projects().unwrap();
    let program: Vec<String> = serde_json::from_str(orchestration_test_setup()).unwrap();
    for (commands, argc, bytes, allowed) in [
        (8, 32, 3, true),
        (9, 2, 3, false),
        (1, 33, 3, false),
        (1, 2, 4096, true),
        (1, 2, 4097, false),
    ] {
        let mut argv = vec!["x".repeat(bytes); argc];
        argv[0].clone_from(&program[0]);
        let entry = serde_json::to_string(&argv).unwrap();
        for n in 0..commands {
            run_test_git(
                &root,
                &[
                    "config",
                    if n == 0 { "--replace-all" } else { "--add" },
                    "tauminus.worktreeSetup",
                    &entry,
                ],
            );
        }
        let result = tauri::async_runtime::block_on(projects.orchestration_checkout(
            &id,
            &HostRef::Local,
            None,
        ));
        if allowed {
            assert_eq!(result.unwrap().policy.setup_commands.len(), commands);
        } else {
            assert!(matches!(
                result,
                Err(tauminus_app::TaskWorktreeError::OrchestrationPolicy)
            ));
        }
    }
}

#[test]
fn orchestration_rejects_a_saved_folder_pointing_at_another_primary_git_directory() {
    let (app, scratch) = app("orchestration-primary-ownership");
    let repo = scratch.0.join("repo");
    let folder = scratch.0.join("saved");
    init_test_git(&repo);
    run_test_git(&repo, &["commit", "--allow-empty", "-m", "fixture"]);
    std::fs::create_dir(&folder).unwrap();
    std::fs::write(
        folder.join(".git"),
        format!("gitdir: {}\n", repo.join(".git").display()),
    )
    .unwrap();
    let id = ProjectId::parse(&super::git_test_project(&app, &folder)).unwrap();
    let state = app.state::<crate::projects::ProjectsState>();
    let result = tauri::async_runtime::block_on(state.projects().unwrap().orchestration_checkout(
        &id,
        &HostRef::Local,
        None,
    ));
    assert!(matches!(
        result,
        Err(tauminus_app::TaskWorktreeError::Selection)
    ));
}

#[test]
fn a_saved_plain_folder_cannot_create_worktrees_of_its_enclosing_repository() {
    let (app, scratch) = crate::agents::app_with_test_agents("orchestration-plain-project");
    let outer = scratch.0.join("outer");
    let folder = outer.join("notes");
    init_test_git(&outer);
    run_test_git(&outer, &["commit", "--allow-empty", "-m", "fixture"]);
    run_test_git(
        &outer,
        &[
            "config",
            "tauminus.worktreeSetup",
            orchestration_test_setup(),
        ],
    );
    let id = super::git_test_project(&app, &folder);
    let parent = call(
        &app,
        "agent_start",
        json!({"request":{
            "hostId":null, "cli":"codex", "args":[], "projectId":id,
            "folder":null, "executable":null, "orchestration":{}
        }}),
    )
    .unwrap();
    let grant = call(
        &app,
        "agent_orchestration_grant",
        json!({"parentSession":parent}),
    )
    .unwrap();
    assert_eq!(grant["setupCommands"], json!([]));
    call(&app, "project_orchestrated_create_worktree", json!({
        "parentSession":parent, "id":id, "expectedPath":folder, "name":"new", "runSetupCommands":false
    })).unwrap_err();
    assert_eq!(run_test_git(&outer, &["branch", "--list", "task/new"]), b"");
    assert!(!outer.join("notes-task-new").exists());
}

#[test]
fn revoking_a_parent_while_git_dispatch_is_paused_creates_no_checkout_or_branch() {
    let (app, scratch) = crate::agents::app_with_test_agents("revoke-before-git-spawn");
    let project = super::orchestration_test_project(&app, &scratch);
    let id = ProjectId::parse(project["id"].as_str().unwrap()).unwrap();
    let expected = project["path"].as_str().unwrap().to_owned();
    let root = std::path::PathBuf::from(&expected);
    run_test_git(&root, &["commit", "--allow-empty", "-m", "fixture"]);
    let parent = call(
        &app,
        "agent_start",
        json!({"request":{
            "hostId":null, "cli":"codex", "args":[], "projectId":id.as_str(),
            "folder":null, "executable":null, "orchestration":{}
        }}),
    )
    .unwrap();
    let parent: tauminus_domain::SessionKey =
        serde_json::from_value::<crate::agents::AgentKeyView>(parent)
            .unwrap()
            .try_into()
            .unwrap();
    let sessions = Arc::clone(&app.state::<crate::agents::AgentsState>().sessions);
    let gate = Arc::new(Gate {
        at: PauseAt::OrchestrationDispatch,
        entered: Notify::new(),
        release: Notify::new(),
        diffs: std::sync::atomic::AtomicUsize::default(),
    });
    tauri::async_runtime::block_on(async {
        let local = Arc::new(LocalHost::new());
        let projects = window(
            &scratch.0.join("config"),
            Arc::clone(&local),
            Arc::new(PausedGit {
                local,
                gate: Arc::clone(&gate),
            }),
        )
        .await;
        let running = Arc::clone(&sessions);
        let key = parent.clone();
        let create = tauri::async_runtime::spawn(async move {
            projects
                .create_orchestrated_task_worktree(&running, &key, &id, &expected, "paused", false)
                .await
        });
        tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
            .await
            .unwrap();
        assert!(sessions.revoke_orchestration(&parent));
        gate.release.notify_one();
        let error = create.await.unwrap().unwrap_err();
        assert!(matches!(
            &error,
            tauminus_app::TaskWorktreeError::Execution(ExecError::ScopeChanged(_))
        ));
        assert_eq!(
            tauminus_app::agents::run_requests::RunOutcome::from(&error),
            tauminus_app::agents::run_requests::RunOutcome::Refused
        );
    });
    assert_eq!(
        run_test_git(&root, &["branch", "--list", "task/paused"]),
        b""
    );
    let sibling = format!(
        "{}-task-paused",
        root.file_name().unwrap().to_str().unwrap()
    );
    assert!(!root.with_file_name(sibling).exists());
}

fn start_worktree_parent(
    app: &tauri::App<tauri::test::MockRuntime>,
    project: &serde_json::Value,
) -> serde_json::Value {
    call(
        app,
        "agent_start",
        json!({
            "request": {
                "hostId": null,
                "cli": "claude-code",
                "args": [],
                "projectId": project["id"],
                "folder": project["path"],
                "executable": null,
                "orchestration": {}
            }
        }),
    )
    .unwrap()
}

fn worktree_notifications(
    app: &tauri::App<tauri::test::MockRuntime>,
) -> std::sync::mpsc::Receiver<serde_json::Value> {
    let (events, received) = std::sync::mpsc::channel();
    app.state::<crate::lifecycle::LifecycleState>()
        .set_channel(tauri::ipc::Channel::new(move |body| {
            if let tauri::ipc::InvokeResponseBody::Json(body) = body {
                events
                    .send(serde_json::from_str::<serde_json::Value>(&body).unwrap())
                    .unwrap();
            }
            Ok(())
        }));
    received
}

#[test]
fn orchestrated_worktree_creation_verifies_grant_scope_and_revocation() {
    let (app, scratch) = crate::agents::app_with_test_agents("orchestrated-worktree");
    let project = super::orchestration_test_project(&app, &scratch);
    let root = Path::new(project["path"].as_str().unwrap());
    std::fs::write(root.join("README.md"), b"hello\n").unwrap();
    run_test_git(root, &["add", "README.md"]);
    run_test_git(root, &["commit", "-m", "init"]);
    let other_root = scratch.0.join("other");
    init_test_git(&other_root);
    std::fs::write(other_root.join("README.md"), b"other\n").unwrap();
    run_test_git(&other_root, &["add", "README.md"]);
    run_test_git(&other_root, &["commit", "-m", "init"]);
    let other_project =
        call(&app, "project_add", json!({"input":{"path":other_root}})).unwrap()["added"].clone();

    let parent = start_worktree_parent(&app, &project);
    let received = worktree_notifications(&app);
    let changed = json!({"kind": "taskWorktreesChanged", "projectId": project["id"]});
    // Authorized parent creates worktree and receives configured setup commands.
    let create = |name: &str| {
        crate::agents::test_run_operation(
            &app,
            &parent,
            tauminus_app::agents::run_requests::RunOperation::CreateWorktree {
                name: name.into(),
                run_setup: true,
            },
        )
    };
    let created = create("worker-1").unwrap();
    assert_eq!(received.try_recv().unwrap(), changed);
    assert_eq!(created["worktree"]["branch"], "task/worker-1");
    assert_eq!(
        created["authorizedSetupCommands"],
        json!([orchestration_test_setup()])
    );

    let mut revised: Vec<String> = serde_json::from_str(orchestration_test_setup()).unwrap();
    revised.push("updated".into());
    run_test_git(
        root,
        &[
            "config",
            "--local",
            "tauminus.worktreeSetup",
            &serde_json::to_string(&revised).unwrap(),
        ],
    );
    let after_edit = create("worker-after-edit").unwrap();
    assert_eq!(received.try_recv().unwrap(), changed);
    assert_eq!(after_edit["authorizedSetupCommands"], json!([]));

    // Cross-project worktree request is denied before creating anything.
    let cross_project = call(
        &app,
        "project_orchestrated_create_worktree",
        json!({
            "parentSession": parent,
            "id": other_project["id"],
            "expectedPath": other_project["path"],
            "name": "worker-other",
            "runSetupCommands": true
        }),
    )
    .unwrap_err();
    assert_eq!(cross_project["code"], "not_allowed");
    assert_eq!(
        run_test_git(&other_root, &["branch", "--list", "task/worker-other"]).as_slice(),
        b""
    );

    // Revoking the grant blocks subsequent orchestrated worktree creation.
    assert_eq!(
        call(
            &app,
            "agent_orchestration_revoke",
            json!({ "parentSession": parent })
        )
        .unwrap(),
        json!(true)
    );
    let after_revoke = call(
        &app,
        "project_orchestrated_create_worktree",
        json!({
            "parentSession": parent,
            "id": project["id"],
            "expectedPath": project["path"],
            "name": "worker-2",
            "runSetupCommands": true
        }),
    )
    .unwrap_err();
    assert_eq!(after_revoke["code"], "not_allowed");
    assert!(create("worker-revoked").is_err());
    assert!(received.try_recv().is_err());
}
