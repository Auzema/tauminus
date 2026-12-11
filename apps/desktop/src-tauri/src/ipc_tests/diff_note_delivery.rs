// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::Path;
use std::sync::{Arc, mpsc};
use std::time::Duration;

use serde_json::{Value, json};
use tauminus_app::SessionManager;
use tauminus_app::ports::{PaneSignal, TerminalEvent, TerminalInput};
use tauminus_domain::agent_status::{Evidence, Stamp};
use tauminus_domain::osc_status::StatusState;
use tauminus_domain::{SessionId, SessionKey, SessionMeta};
use tauri::ipc::Channel;
use tauri::test::MockRuntime;
use tauri::{App, Manager as _};

use super::{
    SecretFlowCanaries, attach_terminal, call, git_test_project, init_test_git, run_test_git,
    save_password_identity,
};
use crate::agents::{AgentKeyView, AgentsState, app_with_test_agents};

struct Pane {
    id: SessionId,
    _output: tokio::sync::mpsc::Sender<TerminalEvent>,
    received: mpsc::Receiver<TerminalInput>,
}

impl Pane {
    fn close_and_check_empty(&self, app: &App<MockRuntime>) {
        call(app, "session_close", json!({"id": self.id.get()})).unwrap();
        assert!(matches!(
            self.received.recv_timeout(Duration::from_secs(5)),
            Err(mpsc::RecvTimeoutError::Disconnected)
        ));
    }
}

fn open_pane(app: &App<MockRuntime>, project: &str, folder: &Path) -> Pane {
    let started = call(
        app,
        "agent_start",
        json!({"request": {
            "hostId": null, "cli": "claude-code", "args": [], "projectId": project, "folder": folder
        }}),
    )
    .unwrap();
    let view: AgentKeyView = serde_json::from_value(started).unwrap();
    let key = SessionKey::try_from(view).unwrap();
    let (id, output, mut writer) = tauri::async_runtime::block_on(async {
        attach_terminal(
            &app.state::<Arc<SessionManager>>(),
            SessionMeta {
                agent: true,
                ..SessionMeta::local()
            },
            Channel::new(|_| Ok(())),
        )
    });
    let agents = &app.state::<AgentsState>().sessions;
    agents.attach(agents.reserve(&key).unwrap(), id).unwrap();
    let row = agents.row(&key).unwrap();
    assert_eq!(row.project.unwrap().as_str(), project);
    assert_eq!(row.attached, Some(id));
    assert!(row.pane.is_some());
    let stamp = Stamp {
        seq: 1,
        at: row.state.changed_at(),
    };
    agents
        .pane(
            id,
            &PaneSignal::Evidence {
                evidence: Evidence::Osc7501(stamp, StatusState::Idle),
                rule: None,
            },
        )
        .unwrap();

    let (observed, received) = mpsc::channel();
    tauri::async_runtime::spawn(async move {
        while let Some(message) = writer.recv().await {
            if let Some((input, delivery)) = message.at_writer() {
                observed.send(input).unwrap();
                if let Some(delivery) = delivery {
                    delivery.finished();
                }
            }
        }
    });
    Pane {
        id,
        _output: output,
        received,
    }
}

fn save_staged_note(app: &App<MockRuntime>, project: &str, folder: &Path) -> Value {
    const PATH: &str = "release.md";
    std::fs::write(folder.join(PATH), "Release date\n").unwrap();
    run_test_git(folder, &["add", "--", PATH]);
    let diff = call(
        app,
        "git_diff",
        json!({"projectId": project, "path": PATH, "scope": "staged"}),
    )
    .unwrap();
    let line = &diff["content"]["hunks"][0]["lines"][0];
    assert_eq!(line["kind"], "addition");
    call(
        app,
        "git_diff_notes_save",
        json!({"note": {
            "id": null, "projectId": project, "path": PATH, "side": "new",
            "startLine": line["newLine"], "endLine": line["newLine"], "quoted": line["text"],
            "body": "Please check Friday."
        }}),
    )
    .unwrap()
}

#[test]
fn only_the_selected_agent_pane_receives_the_prepared_line_note() {
    const MASTER: &str = "fixture-228-line-note-master";
    const PASSWORD: &str = r"fixture-228\line-note-password";
    const NOTE: &str = "release.md:L1\n> Release date\nPlease check Friday.";
    let canaries = SecretFlowCanaries(vec![MASTER, PASSWORD]);
    if canaries.checked_child(only_the_selected_agent_pane_receives_the_prepared_line_note) {
        return;
    }
    let (app, scratch) = app_with_test_agents("diff-note-writers");
    app.manage(canaries);
    save_password_identity(&app, MASTER, PASSWORD);
    let folder = scratch.0.join("release");
    init_test_git(&folder);
    let project = git_test_project(&app, &folder);
    let other = open_pane(&app, &project, &folder);
    let selected = open_pane(&app, &project, &folder);
    assert_ne!(other.id, selected.id);
    let allowed = json!({"kind": "allowed"});
    for pane in [&other, &selected] {
        let verdict = call(
            &app,
            "agent_gate_user_send",
            json!({"session": pane.id.get()}),
        )
        .unwrap();
        assert_eq!(verdict, allowed);
    }

    let saved = save_staged_note(&app, &project, &folder);
    let scope = json!({"projectId": project});
    let prepare = || call(&app, "git_diff_notes_prepare_send", scope.clone()).unwrap();
    let prepared = prepare();
    assert_eq!(
        prepared,
        json!({"payload": NOTE, "notes": [{"id": saved["id"], "revision": 1}]})
    );
    let text = prepared["payload"].as_str().unwrap();
    let paste = format!("\x1b[200~{text}\x1b[201~");
    let session = selected.id.get();
    let reserve = |pending: bool| {
        call(
            &app,
            "git_diff_notes_set_pending",
            json!({
                "projectId": project, "notes": prepared["notes"], "pending": pending
            }),
        )
    };
    reserve(true).unwrap();
    assert!(reserve(true).is_err());
    let send = |epoch: u32| {
        call(
            &app,
            "agent_write_user_send",
            json!({"session": session, "data": paste,
                "guards": [{"session": session, "epoch": epoch, "seen": null}]}),
        )
    };
    call(
        &app,
        "agent_input_changed",
        json!({"session": session, "epoch": 2}),
    )
    .unwrap();
    assert_eq!(
        send(1).unwrap(),
        json!({"kind": "skipped", "confirmation": null, "busy": false,
            "reason": "the pane's broadcast or sign-in state changed before the input was sent"})
    );
    for pane in [&other, &selected] {
        assert!(matches!(
            pane.received.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
    }
    assert_eq!(prepare(), prepared);

    reserve(false).unwrap();
    reserve(true).unwrap();
    assert_eq!(send(2).unwrap(), allowed);
    let received = selected
        .received
        .try_recv()
        .expect("selected writer accepted the paste");
    assert!(matches!(received, TerminalInput::Text(value) if value == paste));
    let consume = json!({"projectId": project, "notes": prepared["notes"]});
    assert_eq!(call(&app, "git_diff_notes_consume", consume).unwrap(), 1);
    assert!(prepare().is_null());

    selected.close_and_check_empty(&app);
    assert_eq!(
        send(2).unwrap_err(),
        json!({"code": "not_found", "class": null,
            "message": format!("{} does not exist or has ended", selected.id)})
    );
    other.close_and_check_empty(&app);
}

#[cfg(unix)]
#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "a synchronous test, with no async runtime to block"
)]
#[expect(
    clippy::too_many_lines,
    reason = "one end-to-end scenario through the IPC commands, checked step by step"
)]
fn task_committed_line_paste_reaches_only_its_checkout_writer() {
    let (app, scratch) = super::app("task-note-writers");
    let folder = scratch.0.join("notes");
    init_test_git(&folder);
    std::fs::write(folder.join("shared.txt"), "parent\n").unwrap();
    run_test_git(&folder, &["add", "--", "shared.txt"]);
    run_test_git(&folder, &["commit", "-m", "parent"]);
    run_test_git(&folder, &["branch", "task-base"]);
    let project = git_test_project(&app, &folder);
    // Use the same foreground IPC path as a local task tab. Each inert receiver
    // records the raw terminal bytes in its own checkout.
    let open = |cwd: &Path, selection: Option<&Value>| {
        let result = call(
            &app,
            "agent_open_plain",
            json!({"request":{"hostId":null,"projectId":project,"folder":cwd,
                "cli":"custom","executable":"/bin/sh",
                "args":["-c","stty raw -echo && : > received && exec cat >> received"],
                "taskCheckout":selection}, "size":{"cols":80,"rows":24},
                "onOutput":"__CHANNEL__:1","onExit":"__CHANNEL__:2"}),
        )
        .unwrap();
        let key: AgentKeyView = serde_json::from_value(result["key"].clone()).unwrap();
        let agents = &app.state::<AgentsState>().sessions;
        let row = agents.row(&SessionKey::try_from(key).unwrap()).unwrap();
        let id = row.attached.unwrap();
        assert_eq!(row.project.as_ref().unwrap().as_str(), project);
        assert_eq!(result["session"], id.get());
        let started = std::time::Instant::now();
        while !cwd.join("received").exists() {
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "receiver did not start"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        agents
            .pane(
                id,
                &PaneSignal::Evidence {
                    evidence: Evidence::Osc7501(
                        Stamp {
                            seq: 1,
                            at: row.state.changed_at(),
                        },
                        StatusState::Idle,
                    ),
                    rule: None,
                },
            )
            .unwrap();
        (id.get(), cwd.join("received"))
    };
    let parent = open(&folder, None);
    let make = |name: &str| {
        let tree = call(
            &app,
            "project_create_worktree",
            json!({"id":project,"expectedPath":folder,"name":name}),
        )
        .unwrap();
        let path = Path::new(tree["path"].as_str().unwrap());
        let selection = json!({"projectId":project,"projectPath":folder,"path":path,"branch":tree["branch"],"identity":tree["identity"]});
        std::fs::write(path.join("shared.txt"), format!("{name}\n")).unwrap();
        // A file past the 2 MiB preview limit in the same range leaves the note unaffected.
        std::fs::write(path.join("bundle.js"), "b".repeat(2_500_000)).unwrap();
        run_test_git(path, &["add", "--all"]);
        run_test_git(path, &["commit", "-m", "edit shared line"]);
        (open(path, Some(&selection)), selection)
    };
    let (sibling, _) = make("second");
    let (selected, selection) = make("first");
    let diff = call(
        &app,
        "project_task_committed_diff",
        json!({"selection":selection,"base":"task-base"}),
    )
    .unwrap();
    assert_eq!(diff["totalFiles"], 2);
    let large = call(
        &app,
        "project_task_committed_file",
        json!({"selection":selection,"base":"task-base","path":"bundle.js"}),
    )
    .unwrap();
    assert_eq!(large["preview"]["file"]["content"]["kind"], "tooLarge");
    let read = call(
        &app,
        "project_task_committed_file",
        json!({"selection":selection,"base":"task-base","path":"shared.txt"}),
    )
    .unwrap();
    assert_eq!(
        (&read["mergeBase"], &read["head"]),
        (&diff["mergeBase"], &diff["head"])
    );
    let file = &read["preview"]["file"];
    let lines = file["content"]["hunks"][0]["lines"].as_array().unwrap();
    let added = lines
        .iter()
        .find(|line| line["kind"] == "addition")
        .unwrap();
    assert_eq!(added["text"], "first");
    assert_eq!(added["newLine"], 1);
    let payload = format!(
        "\x1b[200~task/first ({}...{})\n{}:L{}\n> {}\nReview this line\x1b[201~",
        diff["mergeBase"].as_str().unwrap(),
        diff["head"].as_str().unwrap(),
        file["path"].as_str().unwrap(),
        added["newLine"],
        added["text"].as_str().unwrap()
    );
    let id = selected.0;
    call(&app, "agent_input_changed", json!({"session":id,"epoch":2})).unwrap();
    let write = |epoch| {
        call(&app,"agent_write_user_send",json!({"session":id,"data":payload,"guards":[{"session":id,"epoch":epoch,"seen":null}]})).unwrap()
    };
    assert_eq!(write(1)["kind"], "skipped");
    for (_, file) in [&parent, &sibling, &selected] {
        assert_eq!(std::fs::read(file).unwrap(), b"");
    }
    assert_eq!(write(2)["kind"], "allowed");
    let start = std::time::Instant::now();
    while std::fs::read(&selected.1).unwrap() != payload.as_bytes() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "selected pane did not receive the paste"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(std::fs::read(&parent.1).unwrap(), b"");
    assert_eq!(std::fs::read(&sibling.1).unwrap(), b"");
    for (session, _) in [&selected, &sibling, &parent] {
        call(&app, "session_close", json!({"id": session})).unwrap();
    }
    // Closing the terminal writes a newline and its end-of-file character, which the
    // raw `cat` keeps when it reads them before it stops. Nothing else arrives.
    let closed = |file: &Path, before: &[u8]| {
        let after = std::fs::read(file).unwrap();
        assert!(
            after == before || after == [before, b"\n\x04"].concat(),
            "{after:?}"
        );
    };
    closed(&selected.1, payload.as_bytes());
    closed(&parent.1, b"");
    closed(&sibling.1, b"");
}
