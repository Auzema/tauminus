// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Merge, push and conflict resolution for a task checkout of a project on a saved host.
//! The commands resolve the checkout on that host; while it is not connected they write nothing.

use std::path::{Path, PathBuf};

use serde_json::json;
use tauminus_app::ports::ProjectStore as _;
use tauminus_domain::{HostId, HostPath, HostRef, Label, OsFamily, ProjectId, ProjectOrigin};
use tauminus_store::JsonProjectStore;

use super::{app, call, init_test_git, run_test_git};

/// A repository with a committed task checkout whose index holds a conflict.
fn conflicted_checkout(base: &Path) -> (PathBuf, PathBuf) {
    let root = base.join("notes");
    init_test_git(&root);
    // Keep the account's commit hooks out of the fixture's own commits.
    run_test_git(&root, &["config", "core.hooksPath", "/dev/null"]);
    std::fs::write(root.join("tracked.txt"), b"base").unwrap();
    run_test_git(&root, &["add", "tracked.txt"]);
    run_test_git(&root, &["commit", "-m", "fixture"]);
    run_test_git(&root, &["branch", "integration"]);
    let checkout = base.join("notes-task-review");
    run_test_git(
        &root,
        &[
            "worktree",
            "add",
            "-b",
            "task/review",
            checkout.to_str().unwrap(),
        ],
    );
    std::fs::write(checkout.join("tracked.txt"), b"task").unwrap();
    run_test_git(&checkout, &["commit", "-am", "task"]);
    let theirs = run_test_git(&root, &["hash-object", "-w", "tracked.txt"]);
    let theirs = std::str::from_utf8(&theirs).unwrap().trim();
    let mut child = std::process::Command::new("git")
        .current_dir(&checkout)
        .args(["update-index", "--index-info"])
        .stdin(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(
        &mut child.stdin.take().unwrap(),
        format!("100644 {theirs} 3\ttracked.txt\n").as_bytes(),
    )
    .unwrap();
    assert!(child.wait().unwrap().success());
    (root, checkout)
}

#[test]
fn ssh_task_actions_resolve_on_the_saved_host_and_write_nothing_while_it_is_offline() {
    let (app, scratch) = app("ssh-task-actions");
    let saved = call(
        &app,
        "host_save",
        json!({"host": {"label": "Build", "address": "build.invalid"}}),
    )
    .unwrap();
    let host = saved["hosts"][0]["id"].as_str().unwrap().to_owned();
    let (root, checkout) = conflicted_checkout(&scratch.0.join("remote"));

    // Another window saved the project on the host; the commands read the saved file.
    let id = ProjectId::parse("saved-notes").unwrap();
    let store = JsonProjectStore::new(scratch.0.join("config/projects.json"));
    tauri::async_runtime::block_on(async {
        let mut list = store.load().await.unwrap();
        list.add(
            id.clone(),
            HostRef::Saved(HostId::parse(&host).unwrap()),
            HostPath::parse(OsFamily::Posix, root.to_str().unwrap()).unwrap(),
            Label::parse("Notes").unwrap(),
            ProjectOrigin::Manual,
        )
        .unwrap();
        store.save(&list).await.unwrap();
    });

    let selection = json!({
        "projectId": id.as_str(), "projectPath": root, "branch": "task/review",
        "path": checkout, "identity": "1:reviewed"
    });
    let state = || {
        (
            run_test_git(&root, &["for-each-ref"]),
            run_test_git(&checkout, &["ls-files", "--stage"]),
            run_test_git(&root, &["worktree", "list", "--porcelain"]),
        )
    };
    let before = state();
    let offline = |result: Result<serde_json::Value, serde_json::Value>| {
        let error = result.unwrap_err();
        assert!(
            error["message"].as_str().unwrap().contains("not connected"),
            "{error}"
        );
    };
    for approved in [None, Some("Fast-forward integration")] {
        offline(call(
            &app,
            "project_task_branch_action",
            json!({"selection": selection, "destination": "integration", "approved": approved}),
        ));
        offline(call(
            &app,
            "project_task_branch_action",
            json!({"selection": selection, "destination": null, "approved": approved}),
        ));
        offline(call(
            &app,
            "project_task_conflict_resolution",
            json!({"selection": selection, "path": "tracked.txt", "approved": approved}),
        ));
    }
    assert_eq!(state(), before);

    // A selection whose project folder changed is refused before the host is asked.
    let moved = json!({
        "projectId": id.as_str(), "projectPath": scratch.0.join("remote/other"),
        "branch": "task/review", "path": checkout, "identity": "1:reviewed"
    });
    let refused = call(
        &app,
        "project_task_branch_action",
        json!({"selection": moved, "destination": "integration", "approved": "Fast-forward"}),
    )
    .unwrap_err();
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("project folder changed"),
        "{refused}"
    );
    assert_eq!(state(), before);
    assert!(Path::new(&checkout).join(".git").is_file());
}
