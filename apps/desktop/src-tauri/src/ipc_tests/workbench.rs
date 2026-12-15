// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use tauminus_app::workspaces::{CONNECTION_NOT_SAVED, CURRENT_WORKSPACE};
use tauri::test::MockRuntime;
use tauri::{App, Manager as _};

use super::status_subscriptions::app_with_events;
use super::{
    SecretFlowCanaries, call, init_test_git, run_test_git, save_password_identity, setting,
};
use crate::{settings::StateDb, workspaces::CloseGate};

const MASTER: &str = "fixture-228-workbench-master";
const PASSWORD: &str = "fixture-228-workbench-password";
const ORIGIN_TOKEN: &str = "fixture-228-workbench-origin";
const OLD_PROXY: &str = "fixture-228-workbench-old-proxy";

fn open_project(app: &App<MockRuntime>, dir: &Path) -> Value {
    let root = dir.join("workbench");
    init_test_git(&root);
    let origin = format!("https://fixture:{ORIGIN_TOKEN}@build.invalid/workbench.git");
    run_test_git(&root, &["remote", "add", "origin", &origin]);
    let browse = call(app, "project_browse", json!({"path": dir})).unwrap();
    let folder = browse["folders"]
        .as_array()
        .unwrap()
        .iter()
        .find(|folder| folder["name"] == "workbench")
        .unwrap();
    assert!(folder["project"].is_null());
    let path = folder["path"].as_str().unwrap();
    let check_path = || {
        call(
            app,
            "project_check_path",
            json!({"target": {"kind": "host", "host": null}, "path": path}),
        )
        .unwrap()
    };
    assert_eq!(check_path(), json!({"kind": "ok", "path": path}));
    let added = call(app, "project_add", json!({"input": {"path": path}})).unwrap();
    let id = added["added"]["id"].as_str().unwrap();
    assert_eq!(added["added"]["path"], path);
    let renamed = call(
        app,
        "project_rename",
        json!({"id": id, "name": "Workbench"}),
    )
    .unwrap();
    let project = renamed
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap();
    assert_eq!(project["name"], "Workbench");
    assert_eq!(project["path"], path);
    assert_eq!(
        check_path(),
        json!({"kind": "taken", "project": {"id": id, "name": "Workbench"}})
    );
    let checked = call(app, "project_check", json!({"id": id})).unwrap();
    assert!(checked["problem"].is_null());
    assert_eq!(checked["git"]["branch"], "main");
    let git_root = Path::new(checked["git"]["root"].as_str().unwrap());
    assert_eq!(
        git_root.canonicalize().unwrap(),
        root.canonicalize().unwrap()
    );
    assert_eq!(checked["git"], added["git"]);
    project.clone()
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one project followed from worktree creation to removal"
)]
fn project_task_worktree_creates_a_branch_and_checkout_from_the_project() {
    let (app, scratch) = super::app("project-task-worktree");
    let root = scratch.0.join("notes");
    init_test_git(&root);
    std::fs::write(root.join("task.md"), b"base").unwrap();
    run_test_git(&root, &["add", "task.md"]);
    run_test_git(&root, &["commit", "--quiet", "-m", "fixture"]);
    let added = call(&app, "project_add", json!({"input":{"path":root}})).unwrap();
    let id = &added["added"]["id"];
    let list = || call(&app, "project_task_worktrees", json!({"id":id})).unwrap();
    assert_eq!(list(), json!([]));
    let create = |name: &str| {
        call(
            &app,
            "project_create_worktree",
            json!({"id":id,"expectedPath":added["added"]["path"],"name":name}),
        )
    };
    let path = scratch.0.join("notes-task-release-notes");
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("keep.txt"), b"user file").unwrap();
    assert!(create("release-notes").is_err());
    assert_eq!(std::fs::read(path.join("keep.txt")).unwrap(), b"user file");
    assert_eq!(
        run_test_git(&root, &["branch", "--list", "task/release-notes"]),
        Vec::<u8>::new()
    );
    assert_eq!(list(), json!([]));
    std::fs::rename(&path, scratch.0.join("preserved")).unwrap();
    let tree = create("release-notes").unwrap();
    assert_eq!(tree["branch"], "task/release-notes");
    assert_eq!(Path::new(tree["path"].as_str().unwrap()), path);
    assert_eq!(std::fs::read(path.join("task.md")).unwrap(), b"base");
    assert_eq!(
        String::from_utf8(run_test_git(&path, &["branch", "--show-current"]))
            .unwrap()
            .trim(),
        "task/release-notes"
    );
    assert_eq!(
        String::from_utf8(run_test_git(&root, &["branch", "--show-current"]))
            .unwrap()
            .trim(),
        "main"
    );
    std::fs::write(path.join("task.md"), b"task").unwrap();
    assert!(create("release-notes").is_err());
    assert!(create("../elsewhere").is_err());
    assert_eq!(std::fs::read(root.join("task.md")).unwrap(), b"base");
    assert_eq!(std::fs::read(path.join("task.md")).unwrap(), b"task");
    assert_eq!(list(), json!([tree]));

    let second = create("independent").unwrap();
    let projects = app.state::<crate::projects::ProjectsState>();
    let project = id.as_str().unwrap();
    let resolve = |candidate: &str| {
        tauri::async_runtime::block_on(crate::cloud::machines::project_folder(
            &projects,
            project,
            Some(candidate),
        ))
    };
    for checkout in [&tree, &second] {
        let selected = checkout["path"].as_str().unwrap();
        assert_eq!(
            resolve(selected).unwrap().folder,
            Path::new(selected).canonicalize().unwrap()
        );
    }
    let unregistered = scratch.0.join("notes-task-unregistered");
    std::fs::create_dir(&unregistered).unwrap();
    assert!(resolve(unregistered.to_str().unwrap()).is_err());

    let replacement = scratch.0.join("archive");
    init_test_git(&replacement);
    run_test_git(
        &replacement,
        &["commit", "--allow-empty", "-m", "another project"],
    );
    let refreshed = call(
        &app,
        "project_set_path",
        json!({"id":id,"path":replacement}),
    )
    .unwrap();
    let error = create("review").unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("Reopen Task worktrees")
    );
    for folder in [&root, &replacement] {
        assert_eq!(
            run_test_git(folder, &["branch", "--list", "task/review"]),
            Vec::<u8>::new()
        );
    }
    assert!(!scratch.0.join("notes-task-review").exists());
    assert!(!scratch.0.join("archive-task-review").exists());
    assert_eq!(list(), json!([]));
    let current = refreshed
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == *id)
        .unwrap();
    let created = call(
        &app,
        "project_create_worktree",
        json!({"id":id,"expectedPath":current["path"],"name":"review"}),
    )
    .unwrap();
    assert_eq!(
        Path::new(created["path"].as_str().unwrap()),
        scratch.0.join("archive-task-review")
    );
    assert_eq!(list(), json!([created]));
    assert_eq!(
        run_test_git(&root, &["branch", "--list", "task/review"]),
        Vec::<u8>::new()
    );
}

#[test]
fn cloud_checkout_identity_covers_plain_projects_and_linked_git_directories() {
    let (app, scratch) = super::app("cloud-checkout-directories");
    let root = scratch.0.join("notes");
    std::fs::create_dir(&root).unwrap();
    let added = call(&app, "project_add", json!({"input":{"path":root}})).unwrap();
    let project = added["added"]["id"].as_str().unwrap();
    let projects = app.state::<crate::projects::ProjectsState>();
    let resolve = |checkout: Option<&str>| {
        tauri::async_runtime::block_on(crate::cloud::machines::project_folder(
            &projects, project, checkout,
        ))
        .unwrap()
    };
    let plain = resolve(None);
    assert_eq!(plain, resolve(None));
    init_test_git(&root);
    run_test_git(&root, &["commit", "--allow-empty", "-m", "fixture"]);
    let main = resolve(None);
    assert_ne!(plain, main);
    assert_eq!(main, resolve(None));
    drop((plain, main));

    let linked = call(
        &app,
        "project_create_worktree",
        json!({"id":project,"expectedPath":added["added"]["path"],"name":"one"}),
    )
    .unwrap();
    let selected = Some(linked["path"].as_str().unwrap());
    let common = root.join(".git");
    let admin = common.join("worktrees").join("notes-task-one");
    for (directory, archive) in [(admin, "old-admin"), (common, "old-common")] {
        let approved = resolve(selected);
        assert_eq!(approved, resolve(selected));
        let archive = scratch.0.join(archive);
        if let Err(error) = std::fs::rename(&directory, &archive) {
            assert!(
                cfg!(windows) && matches!(error.raw_os_error(), Some(5 | 32)),
                "renaming {}: {error}",
                directory.display()
            );
            assert_eq!(approved, resolve(selected));
            drop(approved);
            std::fs::rename(&directory, &archive).unwrap();
            std::fs::rename(&archive, &directory).unwrap();
            continue;
        }
        std::fs::create_dir(&directory).unwrap();
        // Preserve every child, including the linked admin directory when moving the common one.
        let entries = std::fs::read_dir(&archive)
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        for entry in entries {
            std::fs::rename(entry.path(), directory.join(entry.file_name())).unwrap();
        }
        assert_ne!(approved, resolve(selected));
    }
}

fn check_identity_settings(app: &App<MockRuntime>, identity: &Value) {
    const KEY: &str = "connections.identity";
    let saved = call(
        app,
        "host_save",
        json!({"host": {"label": "Build", "address": "build.invalid",
            "settings": {"user": "ops", "identity": identity}}}),
    )
    .unwrap();
    let row = &saved["hosts"][0];
    assert_eq!(row["settings"]["identity"], *identity);
    let host = row["id"].as_str().unwrap();
    let selected = json!({"text": identity});
    let inherited = call(app, "settings_set", json!({"id": KEY, "value": selected})).unwrap();
    assert_eq!(setting(&inherited, KEY)["value"], selected);
    let empty = json!({"text": ""});
    let local = call(
        app,
        "settings_override",
        json!({"host": host, "id": KEY, "value": empty}),
    )
    .unwrap();
    assert_eq!(setting(&local, KEY)["source"], "host");
    assert_eq!(setting(&local, KEY)["value"], empty);
    let overrides = call(app, "settings_overrides", json!({})).unwrap();
    assert_eq!(
        overrides,
        json!([{"host": host, "values": [{"id": KEY, "value": empty}]}])
    );
    let cleared = call(
        app,
        "settings_clear_override",
        json!({"host": host, "id": KEY}),
    )
    .unwrap();
    assert_eq!(setting(&cleared, KEY)["source"], "app");
    assert_eq!(setting(&cleared, KEY)["value"], selected);
    let settled = call(app, "settings_settled", json!({})).unwrap();
    assert_eq!(settled["pending"], false);
    assert_eq!(setting(&settled["settings"], KEY)["value"], selected);
    let reset = call(app, "settings_reset", json!({"id": KEY})).unwrap();
    assert_eq!(setting(&reset, KEY)["source"], "default");
    assert_eq!(setting(&reset, KEY)["value"], empty);
}

fn import_split(app: &App<MockRuntime>) -> (String, Value) {
    let legacy = json!([{"id": "old", "name": "Imported", "tabs": [{
        "kind": "split", "direction": "row", "sizes": [40, 60], "children": [
            {"kind": "pane", "spec": {"kind": "local"}},
            {"kind": "pane", "spec": {"kind": "ssh", "jumps": [], "proxyCommand": OLD_PROXY,
                "destination": {"user": "ops", "host": "build.invalid", "port": 2222}}}
        ]
    }]}]);
    let report = call(
        app,
        "workspace_import_legacy",
        json!({"raw": legacy.to_string()}),
    )
    .unwrap();
    assert_eq!(
        report,
        json!({
            "deleteKey": true, "imported": ["Imported"], "skipped": [], "kept": null,
            "converted": [{"workspace": "Imported", "endpoint": "ops@build.invalid:2222"}]
        })
    );
    let named = call(app, "workspace_named_list", json!({})).unwrap();
    assert_eq!(named.as_array().unwrap().len(), 1);
    assert_eq!(named[0]["name"], "Imported");
    let id = named[0]["id"].as_str().unwrap();
    let mut loaded = call(app, "workspace_named_load", json!({"id": id})).unwrap();
    let workspace = loaded["workspace"].take();
    assert_eq!(workspace["tabs"].as_array().unwrap().len(), 1);
    let tab = &workspace["tabs"][0];
    assert_eq!(tab["projectId"], "home");
    assert_eq!(
        tab["tree"],
        json!({
            "kind": "split", "direction": "row", "focusedChild": 0, "sizes": [40.0, 60.0], "children": [
                {"kind": "pane", "launch": {"kind": "local", "folder": null}},
                {"kind": "pane", "launch": {"kind": "unavailable", "reason": "connectionNotSaved",
                    "label": CONNECTION_NOT_SAVED, "conversation": null}}
            ]
        })
    );
    (id.to_owned(), workspace)
}

fn save_desktop_ratios(app: &App<MockRuntime>, tab: &str) {
    let ratios = json!({"root:row(p,p)": [35.0, 65.0]});
    let save = |sizes: &Value| {
        call(
            app,
            "layout_save_pane_ratios",
            json!({"device": "desktop", "tab": tab, "ratios": sizes}),
        )
    };
    assert_eq!(save(&ratios).unwrap(), Value::Null);
    let invalid = save(&json!({"root:row(p,p)": [100]})).unwrap_err();
    assert_eq!(invalid["code"], "invalid_argument");
    let read = |device: &str| call(app, "layout_pane_ratios", json!({"device": device})).unwrap();
    assert_eq!(read("desktop"), json!({(tab): ratios}));
    assert_eq!(read("phone"), json!({}));
}

#[test]
fn workbench_restores_only_public_project_and_workspace_state() {
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD, ORIGIN_TOKEN, OLD_PROXY]);
    if canaries.checked_child(workbench_restores_only_public_project_and_workspace_state) {
        return;
    }
    let (app, dir, events) = app_with_events("workbench-secret-flow");
    app.manage(canaries);
    let identity = save_password_identity(&app, MASTER, PASSWORD);
    check_identity_settings(&app, &identity);
    let missing = call(
        &app,
        "project_connect",
        json!({"host": "retired", "onPrompt": "__CHANNEL__:44"}),
    )
    .unwrap_err();
    assert_eq!(missing["code"], "not_found");
    let project = open_project(&app, &dir.0);
    let (snapshot, mut workspace) = import_split(&app);
    save_desktop_ratios(&app, workspace["tabs"][0]["id"].as_str().unwrap());

    let shell = json!({
        "id": "project-shell", "title": "Project shell", "hostId": null,
        "projectId": project["id"], "kind": "terminal", "folder": project["path"],
        "tree": {"kind": "pane", "launch": {"kind": "local", "folder": project["path"]}}
    });
    workspace["activeTab"] = shell["id"].clone();
    workspace["selections"] = json!([{"projectId": project["id"], "tabId": shell["id"]}]);
    workspace["tabs"].as_array_mut().unwrap().push(shell);
    let mut named_workspace = workspace.clone();
    named_workspace["tabs"][0]["tree"]["desktopSizes"] = json!([37.0, 63.0]);
    named_workspace["tabs"][0]["tree"]["phoneSizes"] = json!([72.0, 28.0]);
    let window_ratio = format!(r#"{}:[0,["row",0,1,2]]:desktop:0"#, "a".repeat(64));
    named_workspace["tabs"][0]["windowRatios"] = json!({window_ratio: [20.0,30.0,50.0]});
    let saved = call(
        &app,
        "workspace_named_save",
        json!({"name": "Workbench", "workspace": named_workspace}),
    )
    .unwrap();
    assert_eq!(saved, Value::Null);
    assert_eq!(
        call(&app, "workspace_named_delete", json!({"id": snapshot})).unwrap(),
        Value::Null
    );
    let named = call(&app, "workspace_named_list", json!({})).unwrap();
    assert_eq!(named.as_array().unwrap().len(), 1);
    assert_eq!(named[0]["name"], "Workbench");
    let reopened = call(&app, "workspace_named_load", json!({"id": named[0]["id"]})).unwrap();
    let split = &reopened["workspace"]["tabs"][0];
    assert_ne!(split["id"], workspace["tabs"][0]["id"]);
    assert_eq!(split["tree"], named_workspace["tabs"][0]["tree"]);
    assert_eq!(
        split["windowRatios"],
        named_workspace["tabs"][0]["windowRatios"]
    );
    let deleted = call(&app, "workspace_named_load", json!({"id": snapshot})).unwrap_err();
    assert_eq!(deleted["code"], "not_found");

    assert_eq!(
        call(
            &app,
            "workspace_on_close",
            json!({"onClose": "__CHANNEL__:43"})
        )
        .unwrap(),
        Value::Null
    );
    let gate = app.state::<CloseGate>();
    assert_eq!(gate.begin(), Some(true));
    assert_eq!(
        events.recv_timeout(Duration::from_secs(5)).unwrap(),
        (43, Value::Null)
    );
    assert_eq!(
        call(&app, "workspace_save", json!({"workspace": workspace})).unwrap(),
        Value::Null
    );
    assert_eq!(
        call(&app, "workspace_closed", json!({})).unwrap(),
        Value::Null
    );

    tauri::async_runtime::block_on(async {
        tokio::time::timeout(
            Duration::from_secs(5),
            gate.answered(Duration::from_secs(30)),
        )
        .await
        .expect("the view acknowledged the close");
    });

    // Loading also flushes the queue. Read the store first to check the close handshake.
    let db = app.state::<StateDb>();
    let store = db.store.as_ref().unwrap();
    let tabs = tauri::async_runtime::block_on(store.tabs(CURRENT_WORKSPACE.to_owned())).unwrap();
    assert_eq!(tabs.len(), 2);
    assert_eq!(tabs[1].id, "project-shell");
    assert_eq!(tabs[1].project_id.as_deref(), project["id"].as_str());
    let restored = call(&app, "workspace_load", json!({})).unwrap();
    assert_eq!(
        restored,
        json!({"workspace": workspace, "missingHosts": [], "unreadableTabs": [], "failedTabs": []})
    );
    assert_eq!(events.try_iter().count(), 0);
}
