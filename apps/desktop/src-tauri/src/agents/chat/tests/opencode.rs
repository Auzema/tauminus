// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

const FIRST: &str = "ses_00000000000000000000000001";
const SECOND: &str = "ses_00000000000000000000000002";

#[tokio::test]
async fn resumed_output_reaches_the_pane_in_order_after_a_full_pty_queue() {
    use tauminus_app::ports::TerminalEvent;
    let (tx, mut events) = tokio::sync::mpsc::channel(1);
    let (ready, check) = tokio::sync::oneshot::channel();
    let writer = tokio::spawn(async move {
        for byte in b"abc" {
            tx.send(TerminalEvent::Output(vec![*byte])).await.unwrap();
        }
        ready.send(()).unwrap();
        tx.send(TerminalEvent::Output(vec![b'd'])).await.unwrap();
        tx.send(TerminalEvent::Exited { code: Some(0) })
            .await
            .unwrap();
    });
    assert!(
        super::super::opencode::hold_startup_output(&mut events, async { check.await.is_ok() })
            .await
    );
    let mut screen = Vec::new();
    while let Some(event) = events.recv().await {
        match event {
            TerminalEvent::Output(bytes) => screen.extend(bytes),
            TerminalEvent::Exited { code: Some(0) } => break,
            other => panic!("unexpected terminal event {other:?}"),
        }
    }
    assert_eq!(screen, b"abcd");
    assert!(events.recv().await.is_none());
    writer.await.unwrap();
}

#[tokio::test]
async fn excessive_unverified_startup_output_refuses_the_switch() {
    use tauminus_app::ports::TerminalEvent;
    let (tx, mut events) = tokio::sync::mpsc::channel(1);
    tx.send(TerminalEvent::Output(vec![0; 256 * 1024 + 1]))
        .await
        .unwrap();
    assert!(
        !super::super::opencode::hold_startup_output(&mut events, std::future::pending(),).await
    );
}

fn start_raw(
    app: &tauri::App<tauri::test::MockRuntime>,
    folder: &Path,
    exe: &Path,
) -> (Value, Value) {
    let project = call(
        app,
        "project_add",
        json!({"input":{"host":null,"path":folder,"name":"Chat"}}),
    )
    .unwrap();
    let store = tauminus_store::preflight::StateInventory::new(
        app.state::<crate::settings::StateDb>()
            .store
            .clone()
            .unwrap(),
    );
    let inventory = HostInventory {
        probes: vec![ProbeResult {
            group: "opencode".into(),
            status: CheckStatus::Found,
            reason: None,
            checked_ms: 1,
            observed_ms: Some(1),
            data: vec![Discovery {
                name: "opencode".into(),
                path: exe.to_str().unwrap().into(),
                version: Some("1.19.6".into()),
                signed_in: SignIn::Unknown,
                distro_id: None,
                login: false,
                args: vec![],
                observed_ms: Some(1),
            }],
        }],
        ..HostInventory::default()
    };
    tauri::async_runtime::block_on(store.put(&HostRef::Local, &inventory, 1)).unwrap();
    let channels =
        json!({"size":{"cols":80,"rows":24},"onOutput":"__CHANNEL__:12","onExit":"__CHANNEL__:13"});
    let mut start = channels.clone();
    start["request"] = json!({"hostId":null,"cli":"opencode","projectId":project["added"]["id"],"folder":folder,"args":[]});
    let raw = call(app, "agent_open_plain", start).unwrap();
    (raw, channels)
}

fn observe_chat(
    builder: tauri::Builder<tauri::test::MockRuntime>,
) -> (
    tauri::Builder<tauri::test::MockRuntime>,
    std::sync::mpsc::Receiver<Value>,
) {
    let (events, received) = std::sync::mpsc::channel();
    let builder = builder
        .manage(Arc::new(Approval(Arc::new(AtomicBool::new(true)))) as Arc<dyn ChatTrust>)
        .channel_interceptor(move |_, id, _, body| {
            if let (14, tauri::ipc::InvokeResponseBody::Json(text)) = (id.0, body) {
                let _ = events.send(serde_json::from_str::<Value>(text).unwrap());
            }
            true
        });
    (builder, received)
}

struct RecoveryChat {
    app: tauri::App<tauri::test::MockRuntime>,
    folder: PathBuf,
    resume: Value,
    events: std::sync::mpsc::Receiver<Value>,
    _scratch: crate::ipc_tests::Scratch,
}

impl RecoveryChat {
    fn open(name: &str, builder: tauri::Builder<tauri::test::MockRuntime>) -> Self {
        use sha2::{Digest, Sha256};
        use std::fmt::Write as _;

        let (builder, received) = observe_chat(builder);
        let mut root = PathBuf::new();
        let (app, scratch) = app_with_builder(
            name,
            |config| root = config.parent().unwrap().into(),
            builder,
        );
        let folder = root.join("project");
        fs::create_dir(&folder).unwrap();
        let executable = root.join("opencode");
        let source = root.join("pty.rs");
        fs::write(&source, include_str!("opencode-recovery-pty.rs")).unwrap();
        assert!(
            Command::new("rustc")
                .arg("--edition=2024")
                .arg(source)
                .arg("-o")
                .arg(&executable)
                .status()
                .unwrap()
                .success()
        );
        fs::write(folder.join("peer.py"), include_str!("opencode-recovery.py")).unwrap();
        let history = folder.join("history.json");
        let initial = json!([["Initial question", "Initial answer"]]);
        fs::write(&history, initial.to_string()).unwrap();
        let hash = |s: &[u8]| {
            let mut hex = String::new();
            for byte in Sha256::digest(s) {
                write!(hex, "{byte:02x}").unwrap();
            }
            hex
        };
        fs::write(folder.join("route.json"), json!({
            "session":"ses_fixture", "user":"msg_user0", "assistant":"msg_agent0", "directory":folder,
            "user_hash":hash(b"Initial question"), "assistant_hash":hash(b"Initial answer"),
        }).to_string()).unwrap();
        let (raw, mut resume) = start_raw(&app, &folder, &executable);
        let key = &raw["key"];
        let opened = call(
            &app,
            "agent_chat_open",
            json!({"key":key,"onEvent":"__CHANNEL__:14"}),
        )
        .unwrap();
        let generation = &opened["generation"];
        assert_eq!(opened["conversation"], "ses_fixture");
        assert_eq!(
            opened["history"],
            json!([{"user": true, "text": "Initial question"}, {"user": false, "text": "Initial answer"}])
        );
        resume["key"] = key.clone();
        resume["generation"] = generation.clone();
        Self {
            app,
            folder,
            resume,
            events: received,
            _scratch: scratch,
        }
    }

    fn send(&self, text: &str) -> Result<Value, Value> {
        call(
            &self.app,
            "agent_chat_send",
            json!({
                "key":self.resume["key"], "generation":self.resume["generation"], "text":text
            }),
        )
    }

    fn resume_error(&self) -> Value {
        call(&self.app, "agent_chat_resume_raw", self.resume.clone()).unwrap_err()
    }

    fn refuse_route(&self) {
        let error = self.resume_error();
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("could not confirm"),
            "{error}"
        );
    }

    fn event(&self, kind: &str, text: &str) {
        assert_eq!(
            self.events.recv_timeout(Duration::from_secs(5)).unwrap(),
            json!({"generation":self.resume["generation"], "kind":kind, "text":text})
        );
    }

    fn history(&self) -> Value {
        serde_json::from_slice(&fs::read(self.folder.join("history.json")).unwrap()).unwrap()
    }

    fn close(self) {
        call(
            &self.app,
            "agent_chat_close",
            json!({
                "key":self.resume["key"], "generation":self.resume["generation"]
            }),
        )
        .unwrap();
    }
}

#[test]
fn failed_raw_resume_restores_the_same_chat_receiver() {
    let chat = RecoveryChat::open("opencode-recovery", tauri::test::mock_builder());
    chat.send("Before switch").unwrap();
    chat.event("assistant", "Reply to Before switch");
    chat.refuse_route();
    chat.send("After switch")
        .expect("the original Chat must accept input after the candidate CLI is refused");
    chat.event("closed", "");
    chat.event("restored", "");
    chat.event("assistant", "Reply to After switch");
    let pid = fs::read_to_string(chat.folder.join("candidate.pid"))
        .unwrap()
        .parse::<u32>()
        .unwrap();
    assert!(
        !PathBuf::from(format!("/proc/{pid}")).exists(),
        "refused CLI still running"
    );
    let saved = chat.history();
    assert_eq!(
        saved,
        json!([
            ["Initial question", "Initial answer"],
            ["Before switch", "Reply to Before switch"],
            ["After switch", "Reply to After switch"]
        ])
    );
    // A second recovery must use the turn acknowledged by the replacement peer.
    chat.refuse_route();
    chat.event("closed", "");
    chat.event("restored", "");
    let mut changed = saved;
    changed[2][1] = json!("Changed under the same assistant ID");
    fs::write(chat.folder.join("history.json"), changed.to_string()).unwrap();
    chat.refuse_route();
    assert!(chat.send("Must not reach changed history").is_err());
    assert_eq!(chat.history(), changed);
    chat.event("closed", "");
    assert!(chat.events.try_iter().all(|e| e["kind"] != "restored"));
    chat.close();
}

#[test]
fn undo_blocks_restored_input_until_redo_on_the_same_chat() {
    let chat = RecoveryChat::open("opencode-undo-recovery", tauri::test::mock_builder());
    chat.send("Second turn").unwrap();
    chat.event("assistant", "Reply to Second turn");
    let saved = chat.history();
    assert_eq!(
        saved,
        json!([
            ["Initial question", "Initial answer"],
            ["Second turn", "Reply to Second turn"]
        ])
    );

    // Like OpenCode 1.19.6, ACP still replays both saved turns under Undo.
    let reverted = chat.folder.join("reverted");
    fs::write(&reverted, "msg_user1").unwrap();
    chat.refuse_route();
    chat.event("closed", "");
    assert!(
        chat.events.try_iter().all(|e| e["kind"] != "restored"),
        "Undo must keep the original Chat input closed"
    );
    assert!(chat.send("Must not reach the undone turn").is_err());
    assert_eq!(chat.history(), saved);

    fs::remove_file(reverted).unwrap();
    chat.refuse_route();
    chat.event("restored", "");
    chat.send("After Redo").unwrap();
    chat.event("assistant", "Reply to After Redo");
    let mut expected = saved;
    expected
        .as_array_mut()
        .unwrap()
        .push(json!(["After Redo", "Reply to After Redo"]));
    assert_eq!(chat.history(), expected);
    chat.close();
}

#[test]
fn post_spawn_writer_failure_restores_the_same_chat_after_candidate_exit() {
    use std::sync::atomic::AtomicU32;
    use tauminus_app::ports::{LaunchError, PtyLauncher, TerminalStream};
    use tauminus_pty::NativePtyLauncher;

    struct FailResumeWriter(Arc<AtomicU32>);

    impl PtyLauncher for FailResumeWriter {
        fn launch(
            &self,
            shell: &LocalShell,
            size: TerminalSize,
        ) -> Result<TerminalStream, LaunchError> {
            if shell.args.first().is_none_or(|arg| arg != "--session")
                || self.0.load(Ordering::SeqCst) != 0
            {
                return NativePtyLauncher.launch(shell, size);
            }
            let result = NativePtyLauncher.launch_with_writer_check(shell, size, |pid| {
                let pid = pid.expect("Linux PTY candidate has a PID");
                assert!(Path::new(&format!("/proc/{pid}")).exists());
                self.0.store(pid, Ordering::SeqCst);
                Err(std::io::Error::other("fixture PTY writer setup failed"))
            });
            let pid = self.0.load(Ordering::SeqCst);
            assert_ne!(pid, 0, "the writer setup check must run after spawn");
            assert!(
                !Path::new(&format!("/proc/{pid}")).exists(),
                "candidate still exists when the launcher returns to Chat"
            );
            assert!(
                matches!(&result, Err(LaunchError::Spawn { .. })),
                "{result:?}"
            );
            result
        }
    }

    let failed_pid = Arc::new(AtomicU32::new(0));
    let shells = LocalShells::new(
        Arc::new(FailResumeWriter(Arc::clone(&failed_pid))),
        Arc::new(SessionManager::new(tauminus_app::SessionConfig::default())),
    );
    let chat = RecoveryChat::open(
        "opencode-pty-setup-failure",
        tauri::test::mock_builder().manage(shells),
    );
    chat.send("Before writer failure").unwrap();
    chat.event("assistant", "Reply to Before writer failure");
    chat.resume_error();
    assert_ne!(failed_pid.load(Ordering::SeqCst), 0);
    chat.event("closed", "");
    chat.event("restored", "");
    chat.send("After writer failure").unwrap();
    chat.event("assistant", "Reply to After writer failure");
    assert_eq!(
        chat.history(),
        json!([
            ["Initial question", "Initial answer"],
            ["Before writer failure", "Reply to Before writer failure"],
            ["After writer failure", "Reply to After writer failure"]
        ])
    );
    chat.close();
}

// No prompts are submitted. The public import format seeds completed turns for the real TUI and ACP.
fn seed(exe: &Path, folder: &Path, session: &str, turns: &[(u32, &str, &str)]) {
    let model = json!({"modelID":"fixture","providerID":"offline"});
    let mut messages = Vec::new();
    let created = 1_700_000_000_000_u64;
    let mut updated = created;
    for &(number, question, reply) in turns {
        let user = format!("msg_{:026}", number * 10 + 1);
        let assistant = format!("msg_{:026}", number * 10 + 2);
        let now = created + u64::from(number) * 100;
        updated = now + 2;
        let part = |message: &str, id: u32, text: &str| {
            json!({
                "id":format!("prt_{id:026}"),"messageID":message,"sessionID":session,"type":"text","text":text
            })
        };
        messages.push(json!({
            "info":{"id":user,"sessionID":session,"role":"user","agent":"build","model":model,"time":{"created":now}},
            "parts":[part(&user, number*10, question)]
        }));
        messages.push(json!({
            "info":{"id":assistant,"sessionID":session,"role":"assistant","parentID":user,"agent":"build","mode":"build",
                "modelID":"fixture","providerID":"offline","path":{"cwd":folder,"root":folder},"cost":0,"finish":"stop",
                "tokens":{"input":0,"output":0,"reasoning":0,"cache":{"read":0,"write":0}},
                "time":{"created":now+1,"completed":updated}},
            "parts":[part(&assistant, number*10+1, reply)]
        }));
    }
    let file = folder.join("import.json");
    let document = json!({
        "info":{"id":session,"slug":"local-fixture","projectID":"global","directory":folder,
            "version":"1.19.6","title":"Local fixture","time":{"created":created,"updated":updated}},
        "messages":messages,
    });
    fs::write(&file, document.to_string()).unwrap();
    let result = fixture_output(
        Command::new(exe)
            .args(["import"])
            .arg(&file)
            .current_dir(folder),
    );
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
}

fn route(folder: &Path, session: &str, prompt: Option<&str>) -> u64 {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(bytes) = fs::read(folder.join("observed.json"))
            && let Ok(row) = serde_json::from_slice::<Value>(&bytes)
            && row["session"].as_str() == Some(session)
            && prompt.is_none_or(|expected| row["prompt"].as_str() == Some(expected))
            && let Some(pid) = row["pid"].as_u64()
        {
            return pid;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "OpenCode did not show session {session} with prompt {prompt:?}"
        );
        #[expect(
            clippy::disallowed_methods,
            reason = "polling the real TUI from a synchronous test thread"
        )]
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[ignore = "requires TAUMINUS_OPENCODE_BIN set to the Linux OpenCode 1.19.6 native executable"]
#[expect(
    clippy::too_many_lines,
    reason = "one real OpenCode session is followed through repeated switches, Undo and Redo"
)]
fn native_opencode_handoff_preserves_the_displayed_turn() {
    const DRAFT: &str = "Unsent local draft";
    let exe = fs::canonicalize(
        std::env::var_os("TAUMINUS_OPENCODE_BIN")
            .expect("supply the installed OpenCode executable"),
    )
    .unwrap();
    if std::env::var_os("TAUMINUS_OPENCODE_TEST_CHILD").is_none() {
        let temp = tempfile::tempdir().unwrap();
        let mut run = Command::new(std::env::current_exe().unwrap());
        for key in [
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "OPENCODE_TEST_HOME",
        ] {
            let path = temp.path().join(key);
            fs::create_dir(&path).unwrap();
            run.env(key, path);
        }
        let output = fixture_output(run.env("TAUMINUS_OPENCODE_TEST_CHILD","1").env("TAUMINUS_OPENCODE_BIN",exe)
            .env_remove("OPENCODE_TUI_CONFIG").env_remove("OPENCODE_CONFIG").env_remove("OPENCODE_CONFIG_DIR")
            .env("OPENCODE_DISABLE_MODELS_FETCH","true").env("OPENCODE_DISABLE_AUTOUPDATE","true")
            .env("OPENCODE_CONFIG_CONTENT",r#"{"enabled_providers":[],"plugin":[],"mcp":{}}"#)
            .args(["--ignored","--exact","agents::chat::tests::opencode::native_opencode_handoff_preserves_the_displayed_turn","--nocapture"]));
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let (builder, events) = observe_chat(tauri::test::mock_builder());
    let mut root = PathBuf::new();
    let (app, _scratch) = app_with_builder(
        "opencode-handoff",
        |config| root = config.parent().unwrap().into(),
        builder,
    );
    let folder = root.join("project");
    fs::create_dir(&folder).unwrap();
    seed(&exe, &folder, FIRST, &[(1, "Question 1", "Saved reply 1")]);
    seed(&exe, &folder, SECOND, &[(2, "Question 2", "Saved reply 2")]);
    // This second, user-configured TUI plugin navigates using the real route API, like the session picker.
    let prefs = PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").unwrap()).join("opencode");
    fs::create_dir_all(&prefs).unwrap();
    let nav = prefs.join("navigation.mjs");
    fs::write(&nav,r"
import fs from 'node:fs';
export default {id:'test-session-picker',tui(api){
 setInterval(()=>{
   try {const id=fs.readFileSync('select','utf8'); fs.unlinkSync('select');api.route.navigate('session',{sessionID:id});} catch {}
   const route=api.route.current, id=route.params?.sessionID;
   if(route.name==='session' && api.ui.dialog.open) api.ui.dialog.clear();
   if(route.name==='home'||(id && api.state.session.messages(id).at(-1)?.role==='assistant'))
     fs.writeFileSync('observed.json',JSON.stringify({pid:process.pid,session:id??'home',prompt:api.renderer.currentFocusedEditor?.plainText}));
 },40);
}};").unwrap();
    fs::write(
        prefs.join("tui.json"),
        json!({"plugin":[tauri::Url::from_file_path(&nav).unwrap().as_str()]}).to_string(),
    )
    .unwrap();
    let (raw, channels) = start_raw(&app, &folder, &exe);
    let open = |key: &Value| {
        call(
            &app,
            "agent_chat_open",
            json!({"key":key,"onEvent":"__CHANNEL__:14"}),
        )
    };
    let pid = route(&folder, "home", None);
    let state = call(&app, "agent_chat_state", json!({"key":raw["key"]})).unwrap();
    assert_eq!(state["available"], false);
    assert_eq!(state["retryable"], true);
    assert!(open(&raw["key"]).is_err());
    for session in [FIRST, SECOND] {
        fs::write(folder.join("select"), session).unwrap();
        assert_eq!(route(&folder, session, Some("")), pid);
    }
    assert_eq!(
        call(&app, "agent_chat_state", json!({"key":raw["key"]})).unwrap()["available"],
        true
    );
    call(
        &app,
        "session_write",
        json!({"id":raw["session"],"data":DRAFT}),
    )
    .unwrap();
    assert_eq!(route(&folder, SECOND, Some(DRAFT)), pid);
    assert!(open(&raw["key"]).is_err());
    assert_eq!(route(&folder, SECOND, Some(DRAFT)), pid);
    call(
        &app,
        "session_write",
        json!({"id":raw["session"],"data":"\u{7f}".repeat(DRAFT.len())}),
    )
    .unwrap();
    assert_eq!(route(&folder, SECOND, Some("")), pid);
    let chat = open(&raw["key"]).unwrap();
    let history = json!([{"user":true,"text":"Question 2"},{"user":false,"text":"Saved reply 2"}]);
    assert_eq!(chat["conversation"], SECOND);
    assert_eq!(chat["history"], history);
    assert!(!PathBuf::from(format!("/proc/{pid}")).exists());
    fs::remove_file(folder.join("observed.json")).unwrap();
    let mut resume = channels;
    resume["key"] = raw["key"].clone();
    resume["generation"] = chat["generation"].clone();
    let resumed = call(&app, "agent_chat_resume_raw", resume.clone()).unwrap();
    assert_eq!(resumed["conversation"], SECOND);
    assert_ne!(route(&folder, SECOND, Some("")), pid);
    // Lose the raw exit receipt after the turn is verified. Chat still owns that
    // checkpoint even though its structured peer cannot start.
    let agents = app.state::<AgentsState>();
    let key: AgentKeyView = serde_json::from_value(resumed["key"].clone()).unwrap();
    let slot = agents.chats.slot(&key.try_into().unwrap()).unwrap();
    let (_, lost) = watch::channel(false);
    let exit = std::mem::replace(&mut *slot.raw_exit.lock().unwrap(), lost);
    let again = open(&resumed["key"]).unwrap();
    assert_eq!(again["conversation"], SECOND);
    assert_eq!(again["history"], history);
    *slot.raw_exit.lock().unwrap() = exit;
    tauri::async_runtime::block_on(async {
        raw_stopped(&slot).await.unwrap();
        let mut view = slot.view.lock().await;
        assert!(
            current(&mut view, again["generation"].as_str().unwrap())
                .unwrap()
                .is_none()
        );
    });

    let replace_history = |turns: &[(u32, &str, &str)]| {
        let deleted = fixture_output(
            Command::new(&exe)
                .args(["session", "delete", SECOND])
                .current_dir(&folder),
        );
        assert!(
            deleted.status.success(),
            "{}",
            String::from_utf8_lossy(&deleted.stderr)
        );
        seed(&exe, &folder, SECOND, turns);
    };
    let mut retry = resume;
    retry["key"] = resumed["key"].clone();
    retry["generation"] = again["generation"].clone();
    replace_history(&[(2, "Question 2", "Changed under the same message ID")]);
    let error = call(&app, "agent_chat_resume_raw", retry.clone()).unwrap_err();
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("could not confirm")
    );

    let preview = "n".repeat(64 * 1024 - 1);
    let large_note = format!("{preview}📝reviewed tail");
    replace_history(&[
        (2, "Question 2", "Saved reply 2"),
        (3, &large_note, "Late completed reply"),
    ]);
    fs::remove_file(folder.join("observed.json")).unwrap();
    let recovered = call(&app, "agent_chat_resume_raw", retry).unwrap();
    assert_eq!(recovered["conversation"], SECOND);
    // The restore receipt can precede the resumed TUI mounting its empty editor.
    route(&folder, SECOND, Some(""));
    let latest = open(&recovered["key"]).unwrap();
    assert_eq!(latest["conversation"], SECOND);
    assert_eq!(
        latest["history"],
        json!([
            {"user":true,"text":"Question 2"},{"user":false,"text":"Saved reply 2"},
            {"user":true,"text":preview},{"user":false,"text":"Late completed reply"}
        ])
    );
    let set_revert = |action: &str| {
        let status = Command::new("python3")
            .args(["-c", include_str!("opencode-revert.py")])
            .arg(&exe)
            .args([SECOND, action, &format!("msg_{:026}", 31)])
            .current_dir(&folder)
            .status()
            .unwrap();
        assert!(
            status.success(),
            "OpenCode {action} helper exited with {status}"
        );
    };
    set_revert("revert");
    let key = &recovered["key"];
    let generation = &latest["generation"];
    let switch = json!({"key":key,"generation":generation,"size":{"cols":80,"rows":24},
        "onOutput":"__CHANNEL__:12","onExit":"__CHANNEL__:13"});
    let error = call(&app, "agent_chat_resume_raw", switch.clone()).unwrap_err();
    assert_eq!(error["code"], "not_allowed", "{error}");
    let signals: Vec<_> = events
        .try_iter()
        .filter(|e| &e["generation"] == generation)
        .collect();
    assert!(signals.iter().any(|e| e["kind"] == "closed"), "{signals:?}");
    assert!(
        signals.iter().all(|e| e["kind"] != "restored"),
        "{signals:?}"
    );
    let error = call(
        &app,
        "agent_chat_send",
        json!({"key":key,"generation":generation,"text":"Must remain unsent under Undo"}),
    )
    .unwrap_err();
    assert_eq!(error["code"], "not_allowed", "{error}");

    set_revert("unrevert");
    let after_redo = call(&app, "agent_chat_resume_raw", switch).unwrap();
    assert_eq!(after_redo["conversation"], SECOND);
    route(&folder, SECOND, Some(""));
    let reopened = open(&after_redo["key"]).unwrap();
    assert_eq!(reopened["conversation"], SECOND);
    assert_eq!(reopened["history"], latest["history"]);
    call(
        &app,
        "agent_chat_close",
        json!({"key":after_redo["key"],"generation":reopened["generation"]}),
    )
    .unwrap();
}
