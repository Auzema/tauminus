// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use tauminus_app::ports::{BoundHostExec, BoxFuture, ExecError, ExecOutput, ExecRequest, HostExec};
use tauminus_app::{HostBook, Projects};
use tauminus_domain::{HostRef, ProjectId};
use tauminus_pty::LocalHost;
use tauminus_store::{JsonHostStore, JsonProjectStore};
use tauri::Manager;
use tokio::sync::{Notify, watch};

use super::{app, call, init_test_git, run_test_git};

#[derive(Clone, Copy, PartialEq, Eq)]
enum PauseAt {
    DestinationCheck,
    GitDispatch,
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
    fn path_absent<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<bool, ExecError>> {
        Box::pin(async move {
            self.gate.pause(PauseAt::DestinationCheck).await;
            self.inner.path_absent(path).await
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
    let list = || call(&app, "projects_list", json!({})).unwrap();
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
