// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The M7 editor and Git boundary on a saved host, using a throwaway repository on sshd.
use super::*;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::Mutex;
use tauminus_app::ports::AgentTmux as _;
use tauminus_app::ports::{Admission, FsError};
use tauminus_app::project_files::contract::project_files_for_test;
use tauminus_app::project_files::{
    Baseline, Expected, ProjectFilesError, ProjectScope, ReadOutcome, SaveGate, WriteOptions,
};
use tauminus_app::{Connections, GitChanges, SshHosts};
use tauminus_domain::{
    GuardSettings, Host, HostName, HostRef, Inventory, Label, OsFamily, ProjectId,
};

const FILE: &str = "README.md";
const ORIGINAL: &str = "# Demo\n";
const EDIT: &str = "# Demo\nDocument the editor workflow.\n";

struct Repository {
    _server: Sshd,
    client: Client,
    login: Login,
    connections: Arc<Connections>,
    scope: ProjectScope,
}

impl Repository {
    async fn start(subsystem: &str) -> Option<Self> {
        let binary = sshd_binary()?;
        let client = Client::new("");
        let key = client.user_key("id", "");
        let sshd = Sshd::start(
            &binary,
            &[&client.scratch.path("id.pub")],
            None,
            SshdOptions {
                extra: vec![
                    format!("Subsystem sftp {subsystem}"),
                    format!("SetEnv TMUX_TMPDIR={}", client.scratch.0.display()),
                ],
                ..SshdOptions::default()
            },
        );
        let host = HostId::parse("dev-box").unwrap();
        let target = target(sshd.endpoint(), vec![], Route::Direct, key_auth(&[key]));
        let login = Login::new(host.clone(), target, None, Arc::default());
        let connections = Arc::new(Connections::new(Arc::new(client.connector.clone())));
        let root = client.scratch.path("demo");
        std::fs::create_dir(&root).unwrap();
        let scope = ProjectScope {
            host: HostRef::Saved(host),
            root: HostPath::parse(OsFamily::Posix, root.to_str().unwrap()).unwrap(),
        };
        let repo = Self {
            _server: sshd,
            client,
            login,
            connections,
            scope,
        };
        repo.git(&["init", "-q", "-b", "main"]).await;
        repo.git(&["config", "user.name", "Demo"]).await;
        repo.git(&["config", "user.email", "demo@example.invalid"])
            .await;
        repo.git(&["config", "commit.gpgsign", "false"]).await;
        std::fs::write(repo.file(), ORIGINAL).unwrap();
        repo.git(&["add", "--", FILE]).await;
        repo.git(&["commit", "-qm", "Initial README"]).await;
        Some(repo)
    }

    fn file(&self) -> std::path::PathBuf {
        self.client.scratch.path("demo").join(FILE)
    }

    async fn git(&self, args: &[&str]) -> String {
        let result = tokio::process::Command::new("git")
            .args(args)
            .current_dir(Path::new(self.scope.root.as_str()))
            .output()
            .await
            .unwrap();
        assert!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        String::from_utf8(result.stdout).unwrap()
    }

    async fn files(&self) -> tauminus_app::ProjectFiles {
        let connection = self
            .connections
            .acquire(&self.login, prompter(&ScriptedPrompter::trust()))
            .await
            .unwrap();
        project_files_for_test(
            connection.open_project_fs().await.unwrap(),
            tauminus_pty::create_download_stage,
        )
    }

    async fn baseline(&self, files: &tauminus_app::ProjectFiles) -> Baseline {
        let ReadOutcome::Text {
            entry,
            bytes,
            sha256,
            ..
        } = files.read(&self.scope, FILE, None).await.unwrap()
        else {
            panic!("README is not editable")
        };
        assert_eq!(bytes, ORIGINAL.as_bytes());
        Baseline {
            size: entry.size,
            modified: entry.modified,
            sha256,
        }
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one comparison of two checkouts on one host, read while another window saves"
)]
async fn saved_host_committed_task_comparison_reads_only_the_selected_checkout() {
    use tauminus_app::ports::ProjectStore;
    use tauminus_app::{HostBook, Projects};
    use tauminus_domain::ProjectOrigin;
    use tauminus_store::{JsonHostStore, JsonProjectStore};

    let Some(repo) = Repository::start("internal-sftp").await else {
        return;
    };
    let id = ProjectId::parse("saved-project").unwrap();
    let root = repo.scope.root.as_str();
    let host = &repo.scope.host;
    let store = Arc::new(JsonProjectStore::new(
        repo.client.scratch.path("projects.json"),
    ));
    let mut saved = store.load().await.unwrap();
    saved
        .add(
            id.clone(),
            host.clone(),
            repo.scope.root.clone(),
            Label::parse("Demo").unwrap(),
            ProjectOrigin::Manual,
        )
        .unwrap();
    store.save(&saved).await.unwrap();
    let hosts = Arc::new(
        HostBook::open(Arc::new(JsonHostStore::new(
            repo.client.scratch.path("hosts.json"),
        )))
        .await
        .unwrap(),
    );
    let open = |connections| {
        let access = Arc::new(SshHosts::new(
            Arc::new(DemoLogin(repo.login.clone())),
            connections,
        ));
        let store = store.clone();
        let hosts = hosts.clone();
        async move {
            let projects = Projects::open(store, access.clone(), access.clone(), hosts, None)
                .await
                .unwrap();
            (projects, access)
        }
    };
    let (projects, access) = open(repo.connections.clone()).await;
    access
        .connect(host, prompter(&ScriptedPrompter::trust()))
        .await
        .unwrap();
    let mut tasks = Vec::new();
    for name in ["first", "second"] {
        let origin = projects
            .remote_worktree_source(&id, root, host)
            .await
            .unwrap();
        let task = projects
            .create_remote_task_worktree(&id, root, host, name, &origin)
            .await
            .unwrap();
        std::fs::write(
            Path::new(task.path.as_str()).join(FILE),
            format!("saved host {name}\n"),
        )
        .unwrap();
        repo.git(&["-C", task.path.as_str(), "add", "--", FILE])
            .await;
        repo.git(&[
            "-C",
            task.path.as_str(),
            "commit",
            "-qm",
            "edit the shared file",
        ])
        .await;
        tasks.push(task);
    }
    // Advance the base independently so its tip is not the merge base.
    std::fs::write(repo.file(), "parent committed line\n").unwrap();
    repo.git(&["commit", "-qam", "independent parent edit"])
        .await;
    let merge_base = repo.git(&["rev-parse", "main^"]).await;
    let resolve = |task: &tauminus_app::TaskWorktree| {
        let task = task.clone();
        let projects = &projects;
        let id = &id;
        async move {
            projects
                .task_read_checkout(
                    id,
                    root,
                    &task.branch,
                    task.path.as_str(),
                    task.identity.as_deref().unwrap(),
                )
                .await
                .unwrap()
        }
    };
    let (left, right) = tokio::join!(resolve(&tasks[0]), resolve(&tasks[1]));
    let left_read = left.committed_diff("main");
    let right_read = right.status();
    tokio::pin!(left_read, right_read);
    // Keep each real SSH receiver pending while another window saves the project list.
    tokio::select! { biased; value = &mut left_read => panic!("unexpected synchronous Git reply: {value:?}"), () = std::future::ready(()) => {} }
    tokio::select! { biased; value = &mut right_read => panic!("unexpected synchronous status: {value:?}"), () = std::future::ready(()) => {} }
    projects
        .rename(&id, "Edited during SSH reads")
        .await
        .unwrap();
    let (patch, status) = tokio::join!(left_read, right_read);
    assert_eq!(patch.unwrap().merge_base, merge_base.trim());
    assert_eq!(status.unwrap().status.entries, []);
    for (n, task) in tasks.iter().enumerate() {
        let read = projects
            .task_read_checkout(
                &id,
                root,
                &task.branch,
                task.path.as_str(),
                task.identity.as_deref().unwrap(),
            )
            .await
            .unwrap();
        let status = read.status().await.unwrap();
        assert_eq!(status.status.entries, []);
        // The listing names the file; its patch is read on its own.
        let listing = read.committed_diff("main").await.unwrap();
        assert_eq!(listing.total_files, 1);
        assert_eq!(listing.files.len(), 1);
        assert_eq!(listing.files[0].path, FILE);
        assert_eq!(listing.files[0].unavailable, None);
        let file = read.committed_file("main", FILE).await.unwrap();
        assert_eq!(
            (file.merge_base.as_str(), file.head.as_str()),
            (listing.merge_base.as_str(), listing.head.as_str())
        );
        let tauminus_app::CommittedPreview::Diff(diff) = &file.preview else {
            panic!("expected a preview: {:?}", file.preview)
        };
        let tauminus_domain::git_status::DiffContent::Patch { hunks, .. } = &diff.content else {
            panic!("expected a text patch")
        };
        let expected = ["first", "second"];
        assert!(
            hunks
                .iter()
                .flat_map(|h| &h.lines)
                .any(|line| line.text == format!("saved host {}", expected[n]))
        );
        assert!(
            !hunks
                .iter()
                .flat_map(|h| &h.lines)
                .any(|line| line.text == format!("saved host {}", expected[1 - n]))
        );
    }
    for (path, count) in [
        (root, 3),
        (tasks[0].path.as_str(), 1),
        (tasks[1].path.as_str(), 2),
    ] {
        std::fs::write(Path::new(path).join(FILE), "index change\n".repeat(count)).unwrap();
        repo.git(&["-C", path, "add", "--", FILE]).await;
        std::fs::write(Path::new(path).join(FILE), "unstaged\n").unwrap();
    }
    for (n, task) in tasks.iter().enumerate() {
        let status = resolve(task).await.status().await.unwrap();
        let entry = status
            .status
            .entries
            .iter()
            .find(|e| e.staged && e.path == FILE)
            .unwrap();
        assert_eq!(entry.stats.unwrap().additions, [1, 2][n]);
    }
    let task = &tasks[0];
    let checked = projects
        .task_read_checkout(
            &id,
            root,
            &task.branch,
            task.path.as_str(),
            task.identity.as_deref().unwrap(),
        )
        .await
        .unwrap();
    repo.git(&["-C", task.path.as_str(), "switch", "-qc", "other"])
        .await;
    assert!(checked.committed_diff("main").await.is_err());
    drop(checked);
    let (replacement, reconnected) = open(Arc::new(Connections::new(Arc::new(
        repo.client.connector.clone(),
    ))))
    .await;
    reconnected
        .connect(host, prompter(&ScriptedPrompter::trust()))
        .await
        .unwrap();
    let task = &tasks[1];
    assert!(
        replacement
            .task_read_checkout(
                &id,
                root,
                &task.branch,
                task.path.as_str(),
                task.identity.as_deref().unwrap()
            )
            .await
            .is_err()
    );
    let pending = resolve(task).await;
    let read = pending.committed_diff("main");
    tokio::pin!(read);
    tokio::select! { biased; value = &mut read => panic!("unexpected synchronous reply: {value:?}"), () = std::future::ready(()) => {} }
    let editor = JsonProjectStore::new(repo.client.scratch.path("projects.json"));
    let mut edited = editor.load().await.unwrap();
    edited.set_path(&id, tasks[0].path.clone()).unwrap();
    editor.save(&edited).await.unwrap();
    assert!(matches!(
        read.await,
        Err(tauminus_app::GitError::ScopeChanged(_))
    ));
}

/// Admits every agent start under one fixed decision.
struct Permit(tokio::sync::watch::Sender<u64>);
impl tauminus_app::ports::AgentAdmission for Permit {
    fn admit<'a>(
        &'a self,
        _: &'a HostId,
    ) -> BoxFuture<
        'a,
        Result<tauminus_app::ports::AdmissionFence, tauminus_app::ports::AgentRuntimeError>,
    > {
        Box::pin(async {
            Ok(tauminus_app::ports::AdmissionFence::new(
                self.0.subscribe(),
                Arc::new(Mutex::new(())),
            ))
        })
    }
}

#[tokio::test]
#[expect(
    clippy::too_many_lines,
    reason = "one reviewed task checkout on one host, refused at each change and then launched"
)]
async fn saved_host_task_worktree_requires_the_reviewed_connection_and_repository() {
    use tauminus_app::ports::ProjectStore;
    use tauminus_app::{HostBook, Projects};
    use tauminus_domain::ProjectOrigin;
    use tauminus_store::{JsonHostStore, JsonProjectStore};

    let Some(repo) = Repository::start("internal-sftp").await else {
        return;
    };
    let id = ProjectId::parse("saved-project").unwrap();
    let root = repo.scope.root.as_str();
    let host = &repo.scope.host;
    let store = Arc::new(JsonProjectStore::new(
        repo.client.scratch.path("projects.json"),
    ));
    let mut saved = store.load().await.unwrap();
    saved
        .add(
            id.clone(),
            host.clone(),
            repo.scope.root.clone(),
            Label::parse("Demo").unwrap(),
            ProjectOrigin::Manual,
        )
        .unwrap();
    store.save(&saved).await.unwrap();
    let hosts = Arc::new(
        HostBook::open(Arc::new(JsonHostStore::new(
            repo.client.scratch.path("hosts.json"),
        )))
        .await
        .unwrap(),
    );
    let open = |connections| {
        let access = Arc::new(SshHosts::new(
            Arc::new(DemoLogin(repo.login.clone())),
            connections,
        ));
        let store = store.clone();
        let hosts = hosts.clone();
        async move {
            let projects = Projects::open(store, access.clone(), access.clone(), hosts, None)
                .await
                .unwrap();
            (projects, access)
        }
    };
    let (projects, access) = open(repo.connections.clone()).await;
    assert!(
        projects
            .remote_worktree_source(&id, root, host)
            .await
            .is_err()
    );
    access
        .connect(host, prompter(&ScriptedPrompter::trust()))
        .await
        .unwrap();
    // Both creation paths below review the complete config on the host.
    let config = Path::new(root).join(".git/config");
    {
        use std::io::Write as _;
        let mut output = std::fs::OpenOptions::new()
            .append(true)
            .open(&config)
            .unwrap();
        for _ in 0..2048 {
            writeln!(output, "# synthetic repository configuration padding").unwrap();
        }
    }
    assert!(std::fs::metadata(&config).unwrap().len() > 64 * 1024);
    let origin = projects
        .remote_worktree_source(&id, root, host)
        .await
        .unwrap();
    let other = HostRef::Saved(HostId::parse("other").unwrap());
    assert!(
        projects
            .create_remote_task_worktree(&id, root, &other, "wrong", &origin)
            .await
            .is_err()
    );
    let (new_projects, new_access) = open(Arc::new(Connections::new(Arc::new(
        repo.client.connector.clone(),
    ))))
    .await;
    new_access
        .connect(host, prompter(&ScriptedPrompter::trust()))
        .await
        .unwrap();
    assert!(
        new_projects
            .create_remote_task_worktree(&id, root, host, "wrong", &origin)
            .await
            .is_err()
    );
    assert!(!repo.client.scratch.path("demo-task-wrong").exists());
    assert_eq!(repo.git(&["branch", "--list", "task/wrong"]).await, "");

    // Discovery and cancellation only read the selected source. Confirmed setup uses
    // the same authenticated channel and a working directory owned by the new checkout.
    let destination = repo.client.scratch.path("demo-task-prepared");
    let diagnostic = repo.client.scratch.path("setup-witness");
    let command = vec![
        "/bin/sh".to_owned(),
        "-c".to_owned(),
        r#"pwd -P > setup.cwd && printf '%s' "$1" > setup.arg && pwd -P >> "$2""#.to_owned(),
        "setup".to_owned(),
        "spaces '$HOME' ; literal".to_owned(),
        diagnostic.display().to_string(),
    ];
    repo.git(&[
        "config",
        "--local",
        "tauminus.worktreeSetup",
        &serde_json::to_string(&command).unwrap(),
    ])
    .await;
    let (confirmed, commands) = projects
        .remote_worktree_setup(&id, root, host)
        .await
        .unwrap();
    let commands = commands.unwrap();
    assert_eq!(commands, vec![command.clone()]);
    assert!(!destination.exists() && !diagnostic.exists());
    assert_eq!(repo.git(&["branch", "--list", "task/prepared"]).await, "");
    assert!(
        new_projects
            .create_remote_with_setup(&id, root, host, "prepared", &confirmed, Some(&commands))
            .await
            .is_err()
    );
    assert!(
        projects
            .create_remote_with_setup(&id, root, &other, "prepared", &confirmed, Some(&commands))
            .await
            .is_err()
    );
    assert!(
        projects
            .create_remote_with_setup(
                &id,
                root,
                host,
                "prepared",
                &confirmed,
                Some(&[vec!["/bin/false".into()]])
            )
            .await
            .is_err()
    );
    repo.git(&[
        "config",
        "--local",
        "tauminus.worktreeSetup",
        r#"["/bin/false"]"#,
    ])
    .await;
    assert!(
        projects
            .create_remote_with_setup(&id, root, host, "prepared", &confirmed, Some(&commands))
            .await
            .is_err()
    );
    assert!(!destination.exists() && !diagnostic.exists());
    assert_eq!(repo.git(&["branch", "--list", "task/prepared"]).await, "");
    repo.git(&[
        "config",
        "--local",
        "tauminus.worktreeSetup",
        &serde_json::to_string(&command).unwrap(),
    ])
    .await;
    let (confirmed, commands) = projects
        .remote_worktree_setup(&id, root, host)
        .await
        .unwrap();
    let commands = commands.unwrap();
    // A change after byte 65536 invalidates the original review even when the
    // selected setup arguments did not change.
    assert!(std::fs::metadata(&config).unwrap().len() > 64 * 1024);
    {
        use std::io::Write as _;
        let mut output = std::fs::OpenOptions::new()
            .append(true)
            .open(&config)
            .unwrap();
        writeln!(output, "# configuration changed after review").unwrap();
    }
    assert!(
        projects
            .create_remote_with_setup(&id, root, host, "prepared", &confirmed, Some(&commands))
            .await
            .is_err()
    );
    assert!(!destination.exists() && !diagnostic.exists());
    assert_eq!(repo.git(&["branch", "--list", "task/prepared"]).await, "");
    let (confirmed, current) = projects
        .remote_worktree_setup(&id, root, host)
        .await
        .unwrap();
    assert_eq!(current.as_deref(), Some(commands.as_slice()));
    let skipped = projects
        .create_remote_task_worktree(&id, root, host, "skip-setup", &confirmed)
        .await
        .unwrap();
    assert!(Path::new(skipped.path.as_str()).join(FILE).is_file());
    assert!(!Path::new(skipped.path.as_str()).join("setup.cwd").exists() && !diagnostic.exists());
    let (prepared, outcome) = projects
        .create_remote_with_setup(&id, root, host, "prepared", &confirmed, Some(&commands))
        .await
        .unwrap();
    outcome.unwrap();
    assert_eq!(prepared.path.as_str(), destination.to_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(destination.join("setup.arg")).unwrap(),
        command[4]
    );
    assert_eq!(
        std::fs::read_to_string(destination.join("setup.cwd"))
            .unwrap()
            .trim_end(),
        destination.canonicalize().unwrap().to_str().unwrap()
    );
    assert_eq!(
        std::fs::read_to_string(&diagnostic).unwrap(),
        format!("{}\n", destination.canonicalize().unwrap().display())
    );
    assert!(!Path::new(root).join("setup.cwd").exists());
    assert_eq!(
        repo.git(&["rev-parse", "task/prepared"]).await,
        repo.git(&["rev-parse", "HEAD"]).await
    );
    // Replacing the checkout while the first approved command is running stops its
    // successor. A partial setup is reported alongside the preserved checkout.
    let changed = repo.client.scratch.path("setup-replaced");
    let first = vec![
        "/bin/sh",
        "-c",
        r#"mv -- "$PWD" "$1" && mkdir -- "$PWD""#,
        "setup",
        changed.to_str().unwrap(),
    ];
    repo.git(&[
        "config",
        "--local",
        "tauminus.worktreeSetup",
        &serde_json::to_string(&first).unwrap(),
    ])
    .await;
    repo.git(&[
        "config",
        "--local",
        "--add",
        "tauminus.worktreeSetup",
        &serde_json::to_string(&command).unwrap(),
    ])
    .await;
    let (review, sequence) = projects
        .remote_worktree_setup(&id, root, host)
        .await
        .unwrap();
    let (changed_task, outcome) = projects
        .create_remote_with_setup(&id, root, host, "late", &review, sequence.as_deref())
        .await
        .unwrap();
    assert!(outcome.is_err());
    assert!(changed.join(FILE).is_file());
    assert!(
        !changed.join("setup.cwd").exists()
            && !Path::new(changed_task.path.as_str())
                .join("setup.cwd")
                .exists()
    );
    assert_eq!(
        std::fs::read_to_string(&diagnostic)
            .unwrap()
            .lines()
            .count(),
        1
    );
    repo.git(&["config", "--local", "--unset-all", "tauminus.worktreeSetup"])
        .await;
    let origin = projects
        .remote_worktree_source(&id, root, host)
        .await
        .unwrap();

    let added = projects
        .create_remote_task_worktree(&id, root, host, "chosen", &origin)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(Path::new(added.path.as_str()).join(FILE)).unwrap(),
        ORIGINAL
    );
    assert_eq!(
        repo.git(&["rev-parse", "task/chosen"]).await,
        repo.git(&["rev-parse", "HEAD"]).await
    );
    assert!(
        projects
            .task_worktrees(&id)
            .await
            .unwrap()
            .iter()
            .any(|task| task.path == added.path && task.branch == "task/chosen")
    );

    let identity = added.identity.as_deref().unwrap();
    let (guard, pin) = projects
        .task_agent_target(
            &id,
            host,
            root,
            &added.branch,
            added.path.as_str(),
            identity,
        )
        .await
        .unwrap();
    drop(guard);
    assert!(
        new_projects
            .task_agent_target(
                &id,
                host,
                root,
                &added.branch,
                added.path.as_str(),
                identity
            )
            .await
            .is_err()
    );
    let permit = Arc::new(Permit(tokio::sync::watch::channel(1).0));
    access.set_agent_admission(permit.clone());
    new_access.set_agent_admission(permit);
    let (lifetime, lease) = tokio::sync::watch::channel(());
    let lease = tauminus_app::ports::AgentLink(lease, Some(pin.clone()));
    let marker = repo.client.scratch.path("agent-cwd");
    let command_for = |pin: &tauminus_app::ports::TaskAgentPin| {
        let argv = pin.posix_argv(&[
            "/bin/sh".into(),
            "-c".into(),
            r#"{ pwd -P; git symbolic-ref HEAD; } >> "$1""#.into(),
            "fixture".into(),
            marker.display().to_string(),
        ]);
        let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        format!(
            "cd -- {} && exec {}",
            quote(added.path.as_str()),
            argv.iter().map(|s| quote(s)).collect::<Vec<_>>().join(" ")
        )
    };
    let command = command_for(&pin);
    assert!(
        new_access
            .open_plain_agent(host, Some(&lease), SIZE(), &command, None)
            .await
            .is_err()
    );
    let (_, offline) = open(Arc::new(Connections::new(Arc::new(
        repo.client.connector.clone(),
    ))))
    .await;
    assert!(
        offline
            .open_plain_agent(host, Some(&lease), SIZE(), &command, None)
            .await
            .is_err()
    );
    assert!(!marker.exists());
    let mut stream = access
        .open_plain_agent(host, Some(&lease), SIZE(), &command, None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while stream.events.recv().await.is_some() {}
    })
    .await
    .unwrap();
    let expected = format!("{}\nrefs/heads/task/chosen\n", added.path);
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), expected);
    let tmux_start = |name: &str, byte: u8, hold: &Path| tauminus_app::ports::AgentTmuxStart {
        name: tauminus_domain::SessionName::parse(name).unwrap(),
        folder: Some(added.path.to_string()),
        cli: tauminus_domain::agent_launch::AgentCli::Custom,
        session: tauminus_domain::agent_launch::LaunchToken::from_bytes([byte; 16]),
        agent: tauminus_domain::agent_launch::LaunchToken::from_bytes([byte + 1; 16]),
        argv: vec![
            "/bin/sh".into(),
            "-c".into(),
            r#"{ pwd -P; git symbolic-ref HEAD; } >> "$1"; while test -e "$2"; do sleep 1; done"#
                .into(),
            "fixture".into(),
            marker.display().to_string(),
            hold.display().to_string(),
        ],
        checked_checkout: None,
        worker_dispatch: None,
    };
    let tmux_available = which("tmux").is_some();
    let HostRef::Saved(host_id) = host else {
        panic!("the task fixture is a saved host");
    };
    let login = access.login_binding(host_id).await.unwrap();
    let binding = Some(login.as_str());
    assert!(
        tmux_available || std::env::var_os("CI").is_none(),
        "CI needs tmux"
    );
    let gate = repo.client.scratch.path("keep-agent-alive");
    let mut expected = expected;
    if tmux_available {
        std::fs::write(&gate, b"hold").unwrap();
        let start = tmux_start("selected-agent", 7, &gate);
        assert!(
            new_access
                .start(host, Some(&lease), binding, &start)
                .await
                .is_err()
        );
        let created = access
            .start(host, Some(&lease), binding, &start)
            .await
            .unwrap();
        let pane = created
            .pane
            .expect("successful task launch has a checked pane receipt");
        assert_eq!(
            access.pane_of(&created.key, &start.agent).await.unwrap(),
            Some(pane)
        );
        let _ = writeln!(expected, "{}\nrefs/heads/task/chosen", added.path);
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), expected);
        std::fs::remove_file(&gate).unwrap();
    }
    repo.git(&[
        "-C",
        added.path.as_str(),
        "switch",
        "-c",
        "other-selected-branch",
    ])
    .await;
    let before = repo.git(&["rev-parse", "other-selected-branch"]).await;
    let mut refused = access
        .open_plain_agent(host, Some(&lease), SIZE(), &command, None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while refused.events.recv().await.is_some() {}
    })
    .await
    .unwrap();
    if tmux_available {
        let start = tmux_start("wrong-branch-agent", 31, &gate);
        let error = access
            .start(host, Some(&lease), binding, &start)
            .await
            .unwrap_err();
        assert!(
            matches!(error, tauminus_app::ports::AgentRuntimeError::Failed(ref reason) if reason.contains("selected task checkout changed")),
            "{error:?}"
        );
        assert!(
            access
                .find(
                    host,
                    Some(&lease),
                    binding,
                    false,
                    &start.session,
                    &start.agent
                )
                .await
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), expected);
    assert_eq!(
        repo.git(&["-C", added.path.as_str(), "symbolic-ref", "HEAD"])
            .await
            .trim_end(),
        "refs/heads/other-selected-branch"
    );
    assert_eq!(
        repo.git(&["rev-parse", "other-selected-branch"]).await,
        before
    );
    assert_eq!(
        repo.git(&["-C", added.path.as_str(), "status", "--porcelain"])
            .await,
        ""
    );
    repo.git(&["-C", added.path.as_str(), "switch", "task/chosen"])
        .await;
    let (guard, fresh_pin) = projects
        .task_agent_target(
            &id,
            host,
            root,
            &added.branch,
            added.path.as_str(),
            identity,
        )
        .await
        .unwrap();
    drop(guard);
    let command = command_for(&fresh_pin);
    let lease = tauminus_app::ports::AgentLink(lease.0.clone(), Some(fresh_pin));
    // Replace the directory after checking the restored branch, before remote exec.
    let moved_task = repo.client.scratch.path("selected-task-before-replacement");
    std::fs::rename(added.path.as_str(), &moved_task).unwrap();
    std::fs::create_dir(added.path.as_str()).unwrap();
    let mut stream = access
        .open_plain_agent(host, Some(&lease), SIZE(), &command, None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while stream.events.recv().await.is_some() {}
    })
    .await
    .unwrap();
    assert_eq!(std::fs::read_to_string(&marker).unwrap(), expected);
    if tmux_available {
        let start = tmux_start("replaced-agent", 11, &gate);
        assert!(
            access
                .start(host, Some(&lease), binding, &start)
                .await
                .is_err()
        );
        assert_eq!(std::fs::read_to_string(&marker).unwrap(), expected);
    }
    drop(lifetime);

    // Retain the original directory and expose a different committed repository at its old name.
    let moved = repo.client.scratch.path("original");
    std::fs::rename(root, &moved).unwrap();
    std::fs::create_dir(root).unwrap();
    repo.git(&["init", "-q", "-b", "main"]).await;
    repo.git(&[
        "-c",
        "user.name=Fixture",
        "-c",
        "user.email=fixture@example.invalid",
        "commit",
        "--allow-empty",
        "-qm",
        "replacement",
    ])
    .await;
    assert!(
        projects
            .create_remote_task_worktree(&id, root, host, "replaced", &origin)
            .await
            .is_err()
    );
    assert_eq!(repo.git(&["branch", "--list", "task/replaced"]).await, "");
    assert!(!repo.client.scratch.path("demo-task-replaced").exists());
}

#[tokio::test]
async fn demo_m7_commits_the_editor_bytes_through_saved_host_git() {
    let Some(repo) = Repository::start("internal-sftp").await else {
        return;
    };
    let files = repo.files().await;
    let base = repo.baseline(&files).await;
    files
        .save(
            &repo.scope,
            FILE,
            EDIT,
            WriteOptions::default(),
            &Expected::Baseline(base),
            None,
        )
        .await
        .unwrap();
    let access = Arc::new(SshHosts::new(
        Arc::new(DemoLogin(repo.login.clone())),
        repo.connections.clone(),
    ));
    access
        .connect(&repo.scope.host, prompter(&ScriptedPrompter::trust()))
        .await
        .unwrap();
    let git = GitChanges::new(access);
    let project = ProjectId::parse("demo").unwrap();
    git.stage(&project, &repo.scope, &[FILE.into()])
        .await
        .unwrap();
    assert_eq!(repo.git(&["show", ":README.md"]).await, EDIT);
    git.commit(&project, &repo.scope, "Document the editor workflow")
        .await
        .unwrap();
    assert_eq!(
        repo.git(&["log", "-1", "--format=%s"]).await.trim_end(),
        "Document the editor workflow"
    );
    assert_eq!(repo.git(&["show", "HEAD:README.md"]).await, EDIT);
    assert!(repo.git(&["status", "--porcelain"]).await.is_empty());
}

#[tokio::test]
async fn demo_m7_conflicting_hash_and_missing_rename_over_preserve_the_original() {
    let Some(repo) = Repository::start("internal-sftp -P posix-rename").await else {
        return;
    };
    let files = repo.files().await;
    let base = repo.baseline(&files).await;
    let expected = Expected::Baseline(base.clone());
    let modified = std::fs::metadata(repo.file()).unwrap().modified().unwrap();
    // Give the competing writer the same byte count and modification time.
    let changed = "# Edit\n";
    std::fs::write(repo.file(), changed).unwrap();
    std::fs::File::open(repo.file())
        .unwrap()
        .set_modified(modified)
        .unwrap();
    let conflict = files
        .save(
            &repo.scope,
            FILE,
            EDIT,
            WriteOptions::default(),
            &expected,
            None,
        )
        .await;
    assert!(
        matches!(conflict, Err(ProjectFilesError::Conflict { ref observed })
        if observed.size == base.size && observed.modified == base.modified && observed.sha256 != base.sha256),
        "{conflict:?}"
    );
    assert_eq!(std::fs::read_to_string(repo.file()).unwrap(), changed);
    std::fs::write(repo.file(), ORIGINAL).unwrap();
    let fresh = Expected::Baseline(repo.baseline(&files).await);
    let result = files
        .save(
            &repo.scope,
            FILE,
            EDIT,
            WriteOptions::default(),
            &fresh,
            None,
        )
        .await;
    assert!(
        matches!(&result, Err(ProjectFilesError::Fs(FsError::CannotReplace { reason, .. })) if reason.contains("posix-rename")),
        "{result:?}"
    );
    assert_eq!(std::fs::read_to_string(repo.file()).unwrap(), ORIGINAL);
    assert_eq!(
        repo.git(&["status", "--porcelain", "--untracked-files=all"])
            .await,
        ""
    );
}

struct AutoSavePolicy {
    inventory: Arc<Mutex<Inventory>>,
    host: HostId,
}

impl SaveGate for AutoSavePolicy {
    fn check(&self) -> BoxFuture<'_, Result<(), String>> {
        let admission = self.admission();
        Box::pin(async move { admission() })
    }
    fn admission(&self) -> Admission {
        let inventory = self.inventory.clone();
        let host = self.host.clone();
        Box::new(move || {
            let guarded = inventory
                .lock()
                .unwrap()
                .guarded(&host)
                .map_err(|e| e.to_string())?;
            if guarded {
                Err("Host is guarded".into())
            } else {
                Ok(())
            }
        })
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GuardAt {
    Recheck,
    Rename,
}

/// Trigger the inventory edit at the selected save boundary on the loopback server.
struct StagedPolicy {
    policy: AutoSavePolicy,
    guard_at: GuardAt,
    checks: Mutex<usize>,
    enable_guard: Arc<dyn Fn() + Send + Sync>,
}

impl SaveGate for StagedPolicy {
    fn check(&self) -> BoxFuture<'_, Result<(), String>> {
        let mut checks = self.checks.lock().unwrap();
        *checks += 1;
        if *checks == 2 && self.guard_at == GuardAt::Recheck {
            (self.enable_guard)();
        }
        self.policy.check()
    }

    fn admission(&self) -> Admission {
        let admit = self.policy.admission();
        let guard_at = self.guard_at;
        let enable_guard = Arc::clone(&self.enable_guard);
        Box::new(move || {
            if guard_at == GuardAt::Rename {
                enable_guard();
            }
            admit()
        })
    }
}

async fn save_after_staged_policy_change(guard_at: GuardAt) {
    let Some(repo) = Repository::start("internal-sftp").await else {
        return;
    };
    let files = repo.files().await;
    let expected = Expected::Baseline(repo.baseline(&files).await);
    let mut host = Host::new(
        repo.login.host.clone(),
        Label::parse("dev-box").unwrap(),
        HostName::parse("localhost").unwrap(),
    );
    let inventory = Arc::new(Mutex::new(
        Inventory::new(vec![], vec![host.clone()]).unwrap(),
    ));
    let policy = AutoSavePolicy {
        inventory: inventory.clone(),
        host: host.id.clone(),
    };
    let file = repo.file();
    host.settings.guard = GuardSettings::new(Some(true), vec![], vec![]).unwrap();
    let gate = StagedPolicy {
        policy,
        guard_at,
        checks: Mutex::new(0),
        enable_guard: Arc::new(move || {
            // Inspect the sshd's actual directory before changing the saved host.
            let stages: Vec<_> = std::fs::read_dir(file.parent().unwrap())
                .unwrap()
                .map(|entry| entry.unwrap())
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with(".README.md.tauminus-save-")
                })
                .collect();
            assert_eq!(stages.len(), 1);
            assert_eq!(std::fs::read(stages[0].path()).unwrap(), EDIT.as_bytes());
            assert_eq!(std::fs::read(&file).unwrap(), ORIGINAL.as_bytes());
            inventory.lock().unwrap().put_host(host.clone()).unwrap();
        }),
    };
    let result = files
        .save(
            &repo.scope,
            FILE,
            EDIT,
            WriteOptions::default(),
            &expected,
            Some(&gate),
        )
        .await;
    assert!(
        matches!(result, Err(ProjectFilesError::NotEligible(ref reason)) if reason == "Host is guarded"),
        "{result:?}"
    );
    assert_eq!(*gate.checks.lock().unwrap(), 2);
    assert_eq!(std::fs::read(repo.file()).unwrap(), ORIGINAL.as_bytes());
    assert_eq!(
        repo.git(&["status", "--porcelain", "--untracked-files=all"])
            .await,
        ""
    );
}

#[tokio::test]
async fn demo_m7_guard_at_the_staged_recheck_discards_the_edit() {
    save_after_staged_policy_change(GuardAt::Recheck).await;
}

#[tokio::test]
async fn demo_m7_guard_at_rename_admission_discards_the_edit() {
    save_after_staged_policy_change(GuardAt::Rename).await;
}

#[tokio::test]
async fn demo_m7_enabling_the_guard_while_an_edit_is_pending_keeps_it_unsaved() {
    let Some(repo) = Repository::start("internal-sftp").await else {
        return;
    };
    let files = repo.files().await;
    let base = Expected::Baseline(repo.baseline(&files).await);
    let mut host = Host::new(
        repo.login.host.clone(),
        Label::parse("dev-box").unwrap(),
        HostName::parse("localhost").unwrap(),
    );
    let inventory = Arc::new(Mutex::new(
        Inventory::new(vec![], vec![host.clone()]).unwrap(),
    ));
    let gate = AutoSavePolicy {
        inventory: inventory.clone(),
        host: host.id.clone(),
    };
    assert!(gate.check().await.is_ok());

    // Release the pending automatic save after the user has changed this saved host's policy.
    let (elapsed, delay) = tokio::sync::oneshot::channel();
    let scope = repo.scope.clone();
    let save = tokio::spawn(async move {
        delay.await.unwrap();
        files
            .save(
                &scope,
                FILE,
                EDIT,
                WriteOptions::default(),
                &base,
                Some(&gate),
            )
            .await
    });
    host.settings.guard = GuardSettings::new(Some(true), vec![], vec![]).unwrap();
    inventory.lock().unwrap().put_host(host).unwrap();
    elapsed.send(()).unwrap();
    assert!(
        matches!(save.await.unwrap(), Err(ProjectFilesError::NotEligible(ref reason)) if reason == "Host is guarded")
    );
    assert_eq!(std::fs::read_to_string(repo.file()).unwrap(), ORIGINAL);
    assert_eq!(
        repo.git(&["status", "--porcelain", "--untracked-files=all"])
            .await,
        ""
    );
}
