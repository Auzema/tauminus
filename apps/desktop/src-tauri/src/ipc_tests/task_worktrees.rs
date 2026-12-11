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

use super::{app, call, init_test_git, run_test_git};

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
    assert!(run_test_git(recovery, &["branch", "--show-current"]).is_empty());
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
    assert!(run_test_git(path, &["status", "--porcelain"]).is_empty());
    assert_eq!(run_test_git(path, &["show", ":tracked.txt"]), b"base");
    std::fs::write(recovery.join("tracked.txt"), b"recovery-only staging").unwrap();
    run_test_git(recovery, &["add", "--", "tracked.txt"]);
    assert_eq!(
        run_test_git(recovery, &["show", ":tracked.txt"]),
        b"recovery-only staging"
    );
    assert_eq!(run_test_git(path, &["show", ":tracked.txt"]), b"base");
    assert!(run_test_git(path, &["status", "--porcelain"]).is_empty());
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
    assert!(run_test_git(path, &["status", "--porcelain", "--untracked-files=no"]).is_empty());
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
        assert!(run_test_git(path, &["status", "--porcelain"]).is_empty());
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
        let (app, scratch) = app(label);
        let root = scratch.0.join("notes");
        init_test_git(&root);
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
        Self {
            app,
            scratch,
            root,
            project,
            tree,
        }
    }

    fn pause_removal(&self) -> (Arc<Gate>, RemovalOperation) {
        let local = Arc::new(LocalHost::new());
        let gate = Arc::new(Gate {
            at: PauseAt::RemovalDispatch,
            entered: Notify::new(),
            release: Notify::new(),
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
    DestinationCheck,
    GitDispatch,
    RemovalDispatch,
}

struct Gate {
    at: PauseAt,
    entered: Notify,
    release: Notify,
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
            self.gate.pause(PauseAt::GitDispatch).await;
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
    assert!(run_test_git(&original, &["branch", "--list", "task/fresh"]).is_empty());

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
        assert!(
            run_test_git(folder, &["branch", "--list", "task/stale", "task/removed"]).is_empty()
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
            assert!(run_test_git(&root, &["branch", "--list", "task/review"]).is_empty());
            assert!(!target.exists());
            if !remove {
                call(&app, "project_remove", json!({"id":id.as_str()})).unwrap();
            }
        }
        assert!(run_test_git(&replacement, &["branch", "--list", "task/review"]).is_empty());
        assert!(!physical.join("replacement-task-review").exists());
    }
}
