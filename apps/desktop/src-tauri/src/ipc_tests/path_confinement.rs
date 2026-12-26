// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Raw IPC path-confinement tests for `fs_list`, `inspector_*`, `git_*`, and file/transfer
//! commands: parent-directory traversal (`..`), outside absolute paths, and
//! symlink escapes must be refused before any target outside the root is read
//! or modified.

use super::*;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one confined project checked through every file command"
)]
fn fs_ipc_refuses_dotdot_outside_absolute_and_symlink_escapes() {
    let captured = Arc::new(std::sync::Mutex::new(Vec::new()));
    let streamed = Arc::clone(&captured);
    let builder = mock_builder().channel_interceptor(move |_, CallbackFn(id), _, body| {
        if let InvokeResponseBody::Raw(bytes) = body {
            streamed.lock().unwrap().push((id, bytes.clone()));
        }
        true
    });
    let (app, dir, project_root, project_id, scope) =
        editor_project("fs-path-confinement", builder);
    let outside_dir = dir.0.join("outside");
    std::fs::create_dir_all(&project_root).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    let outside_secret = b"top-secret-outside-data";
    let outside_file = outside_dir.join("outside.txt");
    let inside_file = project_root.join("inside.txt");
    std::fs::write(&outside_file, outside_secret).unwrap();
    std::fs::write(&inside_file, b"inside-project-data").unwrap();

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&outside_file, project_root.join("escape_link.txt")).unwrap();
        std::os::unix::fs::symlink(&outside_dir, project_root.join("escape_dir")).unwrap();
    }

    let outside_abs = outside_file.to_string_lossy().into_owned();
    let outside_dir_abs = outside_dir.to_string_lossy().into_owned();
    let outside_new_abs = outside_dir
        .join("created.txt")
        .to_string_lossy()
        .into_owned();
    let outside_moved_abs = outside_dir.join("moved.txt").to_string_lossy().into_owned();
    let outside_copied_abs = outside_dir
        .join("copied.txt")
        .to_string_lossy()
        .into_owned();

    // fs_list: refuses .., outside absolute directory, and symlinked directory.
    let mut list_escapes = vec!["../outside".to_owned(), outside_dir_abs];
    if cfg!(unix) {
        list_escapes.push("escape_dir".to_owned());
    }
    for bad in &list_escapes {
        let err = call(
            &app,
            "fs_list",
            json!({ "projectId": project_id, "path": bad }),
        )
        .unwrap_err();
        assert_eq!(err["code"], "invalid_argument", "fs_list allowed {bad}");
    }

    // inspector_read, inspector_read_range, inspector_write: refuse .., outside absolute,
    // direct file symlink, and path through symlinked directory.
    let mut file_escapes = vec!["../outside/outside.txt".to_owned(), outside_abs.clone()];
    if cfg!(unix) {
        file_escapes.push("escape_link.txt".to_owned());
        file_escapes.push("escape_dir/outside.txt".to_owned());
    }

    let baseline = json!({
        "kind": "baseline",
        "size": outside_secret.len(),
        "modified": null,
        "sha256": tauminus_app::project_files::sha256_hex(outside_secret)
    });
    for bad in &file_escapes {
        let read_err = call(
            &app,
            "inspector_read",
            json!({
                "projectId": project_id, "scope": scope,
                "path": bad,
                "encoding": null,
                "onData": "__CHANNEL__:101"
            }),
        )
        .unwrap_err();
        assert_eq!(
            read_err["code"], "invalid_argument",
            "inspector_read allowed {bad}"
        );

        let range_err = call(
            &app,
            "inspector_read_range",
            json!({
                "projectId": project_id, "scope": scope,
                "path": bad,
                "range": {"offset": 0,
                "length": 16},
                "onData": "__CHANNEL__:102"
            }),
        )
        .unwrap_err();
        assert_eq!(
            range_err["code"], "invalid_argument",
            "inspector_read_range allowed {bad}"
        );

        for expected in [&Value::Null, &baseline] {
            let write_meta = json!({
                "projectId": project_id, "scope": scope,
                "path": bad,
                "encoding": "UTF-8",
                "bom": false,
                "lineEnding": "lf",
                "expected": expected
            });
            let write_err = call_raw_write(
                &app,
                "inspector_write",
                &write_meta,
                InvokeBody::Raw(b"overwritten".to_vec()),
            )
            .unwrap_err();
            assert_eq!(
                write_err["code"], "invalid_argument",
                "inspector_write allowed {bad}"
            );
        }
    }

    // No bytes from the outside file may have been streamed over IPC channels.
    assert!(
        captured.lock().unwrap().is_empty(),
        "inspector_read/inspector_read_range must not stream bytes on rejected paths"
    );

    // create: refuses .., outside absolute path, and creating through a symlinked directory.
    let mut create_escapes = vec!["../outside/created.txt".to_owned(), outside_new_abs];
    if cfg!(unix) {
        create_escapes.push("escape_dir/created.txt".to_owned());
    }
    for bad in &create_escapes {
        for kind in ["file", "dir"] {
            let err = call(
                &app,
                "inspector_mutate", json!({"projectId": project_id, "scope": scope,"action":{"kind":"create", "path": bad, "entry": kind }}),
            )
            .unwrap_err();
            assert_eq!(
                err["code"], "invalid_argument",
                "create({kind}) allowed {bad}"
            );
        }
    }

    // rename: refuses escaping `from` and escaping `to`.
    let mut rename_from_escapes = vec!["../outside/outside.txt".to_owned(), outside_abs];
    if cfg!(unix) {
        rename_from_escapes.push("escape_dir/outside.txt".to_owned());
    }
    for bad in &rename_from_escapes {
        let err = call(
            &app,
            "inspector_mutate",
            json!({"projectId": project_id, "scope": scope,"action":{"kind":"rename",
                "from": bad,
                "to": "renamed.txt",
                "replace": true
            }}),
        )
        .unwrap_err();
        assert_eq!(
            err["code"], "invalid_argument",
            "rename(from) allowed {bad}"
        );
    }

    let mut rename_to_escapes = vec!["../outside/moved.txt".to_owned(), outside_moved_abs];
    if cfg!(unix) {
        rename_to_escapes.push("escape_dir/moved.txt".to_owned());
    }
    for bad in &rename_to_escapes {
        let err = call(
            &app,
            "inspector_mutate",
            json!({"projectId": project_id, "scope": scope,"action":{"kind":"rename",
                "from": "inside.txt",
                "to": bad,
                "replace": true
            }}),
        )
        .unwrap_err();
        assert_eq!(err["code"], "invalid_argument", "rename(to) allowed {bad}");
    }

    // copy: refuses escaping `from` (including direct file symlink) and escaping `to`.
    for bad in &file_escapes {
        let err = call(
            &app,
            "inspector_mutate",
            json!({"projectId": project_id, "scope": scope,"action":{"kind":"copy",
                "from": bad,
                "to": "copied.txt",
                "replace": true
            }}),
        )
        .unwrap_err();
        assert_eq!(err["code"], "invalid_argument", "copy(from) allowed {bad}");
    }

    let mut copy_to_escapes = vec!["../outside/copied.txt".to_owned(), outside_copied_abs];
    if cfg!(unix) {
        copy_to_escapes.push("escape_dir/copied.txt".to_owned());
    }
    for bad in &copy_to_escapes {
        let err = call(
            &app,
            "inspector_mutate",
            json!({"projectId": project_id, "scope": scope,"action":{"kind":"copy",
                "from": "inside.txt",
                "to": bad,
                "replace": true
            }}),
        )
        .unwrap_err();
        assert_eq!(err["code"], "invalid_argument", "copy(to) allowed {bad}");
    }

    // Outside directory and files remain untouched.
    assert_eq!(std::fs::read(&outside_file).unwrap(), outside_secret);
    assert!(!outside_dir.join("created.txt").exists());
    assert!(!outside_dir.join("moved.txt").exists());
    assert!(!outside_dir.join("copied.txt").exists());
    assert_eq!(std::fs::read(&inside_file).unwrap(), b"inside-project-data");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one confined project checked through every Git command"
)]
fn git_ipc_refuses_dotdot_outside_absolute_and_symlink_escapes() {
    let (app, scratch) = app("git-path-confinement");
    let repo_root = scratch.0.join("repo");
    let outside_dir = scratch.0.join("outside");
    std::fs::create_dir_all(&repo_root).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    for args in [
        &["init", "--quiet", "-b", "main"][..],
        &["config", "user.name", "Tauminus test"],
        &["config", "user.email", "tauminus@example.test"],
        &["config", "commit.gpgSign", "false"],
    ] {
        run_test_git(&repo_root, args);
    }

    let outside_secret = b"outside-git-secret\n";
    let outside_file = outside_dir.join("outside.txt");
    std::fs::write(&outside_file, outside_secret).unwrap();
    std::fs::write(repo_root.join("tracked.txt"), "baseline\n").unwrap();
    run_test_git(&repo_root, &["add", "tracked.txt"]);
    run_test_git(&repo_root, &["commit", "--quiet", "-m", "initial"]);

    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside_dir, repo_root.join("escape_dir")).unwrap();

    let project_id = git_test_project(&app, &repo_root);
    let outside_abs = outside_file.to_string_lossy().into_owned();

    // Lexical escapes (`..` and outside absolute paths) are refused immediately
    // with `invalid_argument` by git_diff, git_stage, git_unstage, git_rollback
    // and git_ignored.
    for bad in ["../outside/outside.txt", outside_abs.as_str()] {
        let diff_err = call(
            &app,
            "git_diff",
            json!({ "projectId": project_id, "path": bad }),
        )
        .unwrap_err();
        assert_eq!(
            diff_err["code"], "invalid_argument",
            "git_diff allowed {bad}"
        );

        let stage_err = call(
            &app,
            "git_stage",
            json!({ "projectId": project_id, "review": git_test_review(&repo_root), "paths": [bad] }),
        )
        .unwrap_err();
        assert_eq!(
            stage_err["code"], "invalid_argument",
            "git_stage allowed {bad}"
        );

        let unstage_err = call(
            &app,
            "git_unstage",
            json!({ "projectId": project_id, "review": git_test_review(&repo_root), "paths": [bad] }),
        )
        .unwrap_err();
        assert_eq!(
            unstage_err["code"], "invalid_argument",
            "git_unstage allowed {bad}"
        );

        let rollback_err = call(
            &app,
            "git_rollback",
            json!({ "projectId": project_id, "review": git_test_review(&repo_root), "paths": [bad] }),
        )
        .unwrap_err();
        assert_eq!(
            rollback_err["code"], "invalid_argument",
            "git_rollback allowed {bad}"
        );

        let ignored_err = call(
            &app,
            "git_ignored",
            json!({ "projectId": project_id, "paths": [bad] }),
        )
        .unwrap_err();
        assert_eq!(
            ignored_err["code"], "invalid_argument",
            "git_ignored allowed {bad}"
        );
    }

    // Symlink escape through a symlinked directory pointing outside the repo.
    #[cfg(unix)]
    {
        let symlink_escape = "escape_dir/outside.txt";
        let diff_err = call(
            &app,
            "git_diff",
            json!({ "projectId": project_id, "path": symlink_escape }),
        )
        .unwrap_err();
        assert_eq!(
            diff_err["code"], "invalid_argument",
            "git_diff must refuse symlink escape {symlink_escape}: {diff_err}"
        );

        // Git itself refuses paths beyond a symbolic link (`GitError::CommandFailed` -> `internal`),
        // so Git is the control pinned here for `git_stage`.
        let stage_err = call(
            &app,
            "git_stage",
            json!({ "projectId": project_id, "review": git_test_review(&repo_root), "paths": [symlink_escape] }),
        )
        .unwrap_err();
        assert_eq!(
            stage_err["code"], "internal",
            "git_stage must refuse symlink escape {symlink_escape}: {stage_err}"
        );

        let unstage_err = call(
            &app,
            "git_unstage",
            json!({ "projectId": project_id, "review": git_test_review(&repo_root), "paths": [symlink_escape] }),
        )
        .unwrap_err();
        assert_eq!(
            unstage_err["code"], "invalid_argument",
            "git_unstage must refuse symlink escape {symlink_escape}: {unstage_err}"
        );
    }

    assert_eq!(std::fs::read(&outside_file).unwrap(), outside_secret);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one confined project checked through every transfer command"
)]
fn transfer_and_file_ipc_refuses_dotdot_and_escape_paths() {
    let (app, scratch) = app("transfer-path-confinement");
    let root = scratch.0.join("root");
    let outside_dir = scratch.0.join("outside");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::create_dir_all(&outside_dir).unwrap();

    let outside_secret = b"outside-transfer-secret";
    let outside_file = outside_dir.join("outside.txt");
    let inside_file = root.join("inside.txt");
    std::fs::write(&outside_file, outside_secret).unwrap();
    std::fs::write(&inside_file, b"inside-transfer-data").unwrap();

    let root_str = root.to_string_lossy().into_owned();
    let inside_str = inside_file.to_string_lossy().into_owned();
    let dotdot_dir = format!("{root_str}/../outside");
    let dotdot_file = format!("{root_str}/../outside/outside.txt");
    let dotdot_win = format!(r"{root_str}\..\outside\outside.txt");
    let dotdot_rel = "../outside/outside.txt";

    let plan = app
        .state::<crate::files::grants::TransferGrants>()
        .selected_plan(&inside_file, &root);
    let assert_refused = |cmd: &str, mut args: Value| {
        args["plan"] = json!(plan);
        let err = call(&app, cmd, args).unwrap_err();
        assert_eq!(
            err["code"], "invalid_argument",
            "{cmd} must refuse traversal path with invalid_argument, got {err}"
        );
    };

    // local_list & local_entry
    for bad in [dotdot_dir.as_str(), dotdot_win.as_str(), dotdot_rel] {
        assert_refused("local_list", json!({ "path": bad }));
    }
    for bad in [dotdot_file.as_str(), dotdot_win.as_str(), dotdot_rel] {
        assert_refused("local_entry", json!({ "path": bad }));
    }

    // local_change (every path-bearing variant)
    assert_refused(
        "local_change",
        json!({ "change": { "kind": "mkdir", "path": format!("{root_str}/../outside/newdir") } }),
    );
    assert_refused(
        "local_change",
        json!({ "change": { "kind": "removeFile", "path": dotdot_file } }),
    );
    assert_refused(
        "local_change",
        json!({ "change": { "kind": "removeDir", "path": dotdot_dir } }),
    );
    assert_refused(
        "local_change",
        json!({ "change": { "kind": "rename", "from": dotdot_file, "to": format!("{root_str}/stolen.txt") } }),
    );
    assert_refused(
        "local_change",
        json!({ "change": { "kind": "rename", "from": inside_str, "to": format!("{root_str}/../outside/moved.txt") } }),
    );
    assert_refused(
        "local_change",
        json!({ "change": { "kind": "chmod", "path": dotdot_file, "mode": 0o600 } }),
    );
    assert_refused(
        "local_change",
        json!({
            "change": {
                "kind": "transferMkdir",
                "parent": dotdot_dir,
                "name": "child",
                "local_source": true,
                "mode": null
            }
        }),
    );
    assert_refused(
        "local_change",
        json!({
            "change": {
                "kind": "transferMkdir",
                "parent": root_str,
                "name": "../outside",
                "local_source": true,
                "mode": null
            }
        }),
    );

    // sftp_list & sftp_change (validated before any SFTP session lookup)
    assert_refused("sftp_list", json!({ "id": 1, "path": "/srv/../etc" }));
    assert_refused("sftp_list", json!({ "id": 1, "path": "../secret" }));
    assert_refused(
        "sftp_change",
        json!({ "id": 1, "change": { "kind": "mkdir", "path": "/srv/../escape" } }),
    );
    assert_refused(
        "sftp_change",
        json!({ "id": 1, "change": { "kind": "removeFile", "path": "/srv/../escape.txt" } }),
    );
    assert_refused(
        "sftp_change",
        json!({ "id": 1, "change": { "kind": "removeDir", "path": "/srv/../escape" } }),
    );
    assert_refused(
        "sftp_change",
        json!({ "id": 1, "change": { "kind": "rename", "from": "/srv/../a", "to": "/srv/b" } }),
    );
    assert_refused(
        "sftp_change",
        json!({ "id": 1, "change": { "kind": "rename", "from": "/srv/a", "to": "/srv/../b" } }),
    );
    assert_refused(
        "sftp_change",
        json!({ "id": 1, "change": { "kind": "chmod", "path": "/srv/../a", "mode": 0o600 } }),
    );
    assert_refused(
        "sftp_change",
        json!({
            "id": 1,
            "change": {
                "kind": "transferMkdir",
                "parent": "/srv/../escape",
                "name": "dir",
                "local_source": false,
                "mode": null
            }
        }),
    );

    for (from, path, to, into, name) in [
        (
            None,
            dotdot_file.as_str(),
            None,
            root_str.as_str(),
            "ok.txt",
        ),
        (
            None,
            inside_str.as_str(),
            None,
            dotdot_dir.as_str(),
            "ok.txt",
        ),
        (
            None,
            inside_str.as_str(),
            None,
            root_str.as_str(),
            "../outside.txt",
        ),
        (
            Some(1),
            "/srv/../secret.txt",
            None,
            root_str.as_str(),
            "ok.txt",
        ),
        (Some(1), "/srv/ok.txt", None, dotdot_dir.as_str(), "ok.txt"),
        (None, dotdot_file.as_str(), Some(1), "/srv/ok", "ok.txt"),
        (
            None,
            inside_str.as_str(),
            Some(1),
            "/srv/../escape",
            "ok.txt",
        ),
        (Some(1), "/srv/../a", Some(2), "/srv/b", "a"),
        (Some(1), "/srv/a", Some(2), "/srv/../b", "a"),
    ] {
        assert_refused(
            "transfer_sftp_file",
            json!({"spec": {
                "from":from,"path":path,"to":to,"into":into,"name":name,"replace":null
            }}),
        );
    }

    // transfer_existing_entries
    assert_refused(
        "transfer_existing_entries",
        json!({ "id": null, "folder": dotdot_dir, "names": ["outside.txt"], "fingerprint": false }),
    );
    assert_refused(
        "transfer_existing_entries",
        json!({ "id": null, "folder": root_str, "names": ["../outside/outside.txt"], "fingerprint": false }),
    );
    assert_refused(
        "transfer_existing_entries",
        json!({ "id": 1, "folder": "/srv/../etc", "names": ["passwd"], "fingerprint": false }),
    );

    // Outside target file and directory remain completely untouched.
    assert_eq!(std::fs::read(&outside_file).unwrap(), outside_secret);
    assert!(!outside_dir.join("newdir").exists());
    assert!(!outside_dir.join("moved.txt").exists());
    assert_eq!(
        std::fs::read(&inside_file).unwrap(),
        b"inside-transfer-data"
    );
}
