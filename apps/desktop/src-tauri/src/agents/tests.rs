// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

impl AgentsState {
    pub(crate) fn list_task_handles(&self) -> Vec<tokio::task::AbortHandle> {
        self.streams
            .lock()
            .unwrap()
            .iter()
            .map(|task| task.inner().abort_handle())
            .collect()
    }
}

#[test]
fn separate_failed_turns_reach_the_view_with_distinct_result_serials() {
    use tauminus_domain::agent_launch::LaunchToken;
    use tauminus_domain::agent_status::{AgentState, Evidence, Stamp};
    use tauminus_domain::osc_status::StatusState;

    let mut row = AgentRow {
        key: SessionKey::new(
            HostRef::Local,
            RuntimeInstance::plain_agent(&LaunchToken::from_bytes([1; 16])),
            RuntimeId::parse("pty").unwrap(),
        ),
        agent: None,
        cli: None,
        launch_mode: None,
        project: None,
        state: AgentState::launched(HostTime(1)),
        question: None,
        confirmed_rule: None,
        outranked_rule: None,
        attached: None,
        unseen: false,
        phone_unseen: false,
        cancel_report: 0,
        conversation: None,
        tracking: tauminus_app::agents::Tracking::default(),
        order: String::new(),
    };
    // Even at one host timestamp the three observations can be distinguished.
    for (seq, status, serial) in [
        (1, StatusState::Error, "1"),
        (2, StatusState::Working, "1"),
        (3, StatusState::Error, "2"),
    ] {
        row.state = row.state.apply(Evidence::Osc7501(
            Stamp {
                seq,
                at: HostTime(1),
            },
            status,
        ));
        let json = serde_json::to_value(AgentRowView::from(&row)).unwrap();
        assert_eq!(json["result"], "failed");
        assert_eq!(json["resultSerial"], serial);
    }
}

#[test]
fn the_matrix_serialises_to_the_ipc_type_the_launcher_and_settings_read() {
    let json = serde_json::to_value(agent_capabilities(Some(HostFamilyView::Posix))).unwrap();
    let rows = json.as_array().unwrap();
    let ids: Vec<&str> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        ["claude-code", "codex", "opencode", "gemini-cli", "custom"]
    );

    let claude = &rows[0];
    assert_eq!(claude["name"], "Claude Code");
    assert_eq!(
        claude["launch"],
        serde_json::json!({ "state": "available" })
    );
    assert_eq!(claude["status"], "hook");
    assert!(claude["statusNote"].as_str().is_some());
    assert_eq!(claude["preToolHook"]["state"], "available");
    assert!(claude.get("guardedLaunch").is_none());

    let codex = &rows[1];
    assert_eq!(codex["status"], "osc7501");
    assert_eq!(codex["preToolHook"]["state"], "needsConsent");
    assert_ne!(codex["preToolHook"]["reason"].as_str().unwrap(), "");

    let custom = &rows[4];
    assert_eq!(custom["status"], "process");
    assert!(custom["statusNote"].as_str().is_some());
    for key in ["structured", "resume", "preToolHook"] {
        assert_eq!(custom[key]["state"], "unavailable", "{key}");
        assert_ne!(custom[key]["reason"].as_str().unwrap(), "", "{key}");
    }
}

#[test]
fn the_matrix_follows_the_host_family_it_is_asked_for() {
    let windows = serde_json::to_value(agent_capabilities(Some(HostFamilyView::Windows))).unwrap();
    let claude = &windows[0];
    assert_eq!(claude["status"], "osc7501");
    assert_eq!(claude["preToolHook"]["state"], "unavailable");
    assert!(
        claude["preToolHook"]["reason"]
            .as_str()
            .unwrap()
            .contains("Windows")
    );

    let unknown = serde_json::to_value(agent_capabilities(None)).unwrap();
    let claude = &unknown[0];
    assert_eq!(claude["preToolHook"]["state"], "limited");
    assert!(
        claude["preToolHook"]["reason"]
            .as_str()
            .unwrap()
            .contains("POSIX")
    );

    let family: HostFamilyView = serde_json::from_str("\"windows\"").unwrap();
    assert_eq!(family, HostFamilyView::Windows);
}

mod sessions {
    use std::sync::Arc;

    use tauminus_app::agents::{AgentSessions, MAX_ATTACHED};
    use tauminus_app::ports::PaneSignal;
    use tauminus_app::{SessionConfig, SessionManager};
    use tauminus_domain::agent_launch::LaunchToken;
    use tauminus_domain::agent_status::{Evidence, HostTime, InputKind, Stamp};
    use tauminus_domain::osc_status::StatusState;

    use super::super::*;
    use super::runtime::{Opened, Quiet, open_on};

    fn key(host: Option<&str>, id: &str) -> AgentKeyView {
        AgentKeyView {
            host_id: host.map(str::to_owned),
            instance: format!("plain:{}", LaunchToken::from_bytes([1; 16]).as_str()),
            runtime_id: id.into(),
        }
    }

    #[test]
    fn a_key_goes_over_ipc_and_back_whole_and_a_bad_one_is_refused() {
        for view in [key(Some("web"), "pty"), key(None, "pty")] {
            let session = SessionKey::try_from(view.clone()).unwrap();
            assert_eq!(AgentKeyView::from(&session), view);
        }
        for bad in [
            AgentKeyView {
                instance: "screen:1".into(),
                ..key(None, "pty")
            },
            key(None, "$1"),
            key(Some(""), "pty"),
        ] {
            assert_eq!(
                SessionKey::try_from(bad).unwrap_err().code,
                ErrorCode::InvalidArgument
            );
        }
    }

    /// The agents of a process of their own, and one of `cli` on `host`, shown by a terminal.
    fn opened(host: &HostRef, cli: AgentCli) -> (Arc<AgentSessions>, Opened) {
        let manager = Arc::new(SessionManager::new(SessionConfig::default()));
        let agents = Arc::new(AgentSessions::new(Arc::clone(&manager), || {
            HostTime(1_700_000_000_000)
        }));
        let screens = tauminus_agents::AgentScreens::new(
            tauminus_agents::rules::RuleBook::built_in(),
            tauri::async_runtime::handle().inner().clone(),
        );
        let token = LaunchToken::from_bytes([1; 16]);
        let agent = open_on(&manager, &agents, &screens, host, cli, None, token, Quiet);
        (agents, agent)
    }

    #[test]
    fn a_row_serialises_with_its_status_its_staleness_and_what_is_tracked() {
        let web = HostRef::Saved(HostId::parse("web").unwrap());
        let (agents, agent) = opened(&web, AgentCli::ClaudeCode);
        let stream = agent.session;
        agents
            .pane(
                stream,
                &PaneSignal::Evidence {
                    evidence: Evidence::Osc7501(
                        Stamp {
                            seq: 1,
                            at: HostTime(1_700_000_000_500),
                        },
                        StatusState::Blocked(Some(InputKind::Permission)),
                    ),
                    rule: None,
                },
            )
            .unwrap();
        agents.pane(stream, &PaneSignal::Gap).unwrap();

        let json =
            serde_json::to_value(AgentListEventView::for_list(ListEvent::Rows(agents.rows())))
                .unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "kind": "rows",
                "rows": [{
                    "agent": LaunchToken::from_bytes([1; 16]).as_str(),
                    "key": { "hostId": "web", "instance": format!("plain:{}", LaunchToken::from_bytes([1; 16]).as_str()), "runtimeId": "pty" },
                    "cli": "claude-code",
                    "projectId": null,
                    "activity": "needsInput",
                    "inputKind": "permission",
                    "question": null,
                    "askedMs": null,
                    "result": null,
                    "resultSerial": "0",
                    "source": "osc7501",
                    "explanation": {
                        "confirmed": {
                            "source": "osc7501", "observedMs": 1_700_000_000_500.0,
                            "text": "Needs input (permission)", "rule": null, "version": null
                        },
                        "disagreement": null, "cause": null
                    },
                    "stale": true,
                    "changedMs": 1_700_000_000_500.0,
                    "confirmedMs": 1_700_000_000_500.0,
                    "attached": true,
                    "unseen": false,
                    "cancelReport": 0,
                    "conversation": null,
                    "tracked": "The agent's terminal is read; hook events and process exits are not read",
                    "startOrder": "000000006553f100000l0000000000000001",
                }]
            })
        );
    }

    #[test]
    fn session_info_serialises_the_visible_change_and_its_confirming_report() {
        use tauminus_app::ports::RuleRef;
        use tauminus_domain::agent_status::ScreenReport;

        let (agents, agent) = opened(&HostRef::Local, AgentCli::Codex);
        let stream = agent.session;
        let observe = |evidence, rule| {
            agents
                .pane(stream, &PaneSignal::Evidence { evidence, rule })
                .unwrap();
            let rows = agents.rows();
            serde_json::to_value(AgentRowView::from(&rows[0])).unwrap()
        };
        let stamp = |seq, elapsed_ms: u64| Stamp {
            seq,
            at: HostTime(1_700_000_000_000 + elapsed_ms),
        };

        let working = observe(Evidence::Osc7501(stamp(1, 50), StatusState::Working), None);
        assert_eq!(working["activity"], "working");
        assert_eq!(working["changedMs"], 1_700_000_000_050.0);

        let prompt = observe(
            Evidence::Screen(
                stamp(1, 100),
                ScreenReport::NeedsInput(Some(InputKind::Permission)),
            ),
            Some(RuleRef {
                agent: "demo".into(),
                version: 7,
                rule: "permission".into(),
                evidence: "Allow edit?".into(),
                overridden: false,
            }),
        );
        assert_eq!(prompt["activity"], "needsInput");
        assert_eq!(prompt["inputKind"], "permission");
        assert_eq!(prompt["changedMs"], 1_700_000_000_100.0);
        assert_eq!(
            prompt["explanation"]["confirmed"],
            serde_json::json!({
                "source": "screen", "observedMs": 1_700_000_000_100.0,
                "text": "Allow edit?", "rule": "permission", "version": 7
            })
        );

        let cleared = observe(Evidence::Screen(stamp(2, 300), ScreenReport::Idle), None);
        assert_eq!(cleared["activity"], "working");
        assert_eq!(cleared["changedMs"], 1_700_000_000_300.0);
        assert_eq!(
            cleared["explanation"]["confirmed"],
            serde_json::json!({
                "source": "osc7501", "observedMs": 1_700_000_000_050.0,
                "text": "Working", "rule": null, "version": null
            })
        );
    }

    #[test]
    fn each_failure_has_its_own_code() {
        let cases = [
            (AgentError::Cap, ErrorCode::LimitReached),
            (AgentError::NotFound, ErrorCode::NotFound),
            (AgentError::Duplicate, ErrorCode::Internal),
            (
                AgentError::Runtime(AgentRuntimeError::Unavailable("no host".into())),
                ErrorCode::Unsupported,
            ),
            (
                AgentError::Runtime(AgentRuntimeError::Failed("no shell".into())),
                ErrorCode::LaunchFailed,
            ),
        ];
        for (error, code) in cases {
            assert_eq!(CommandError::from(error).code, code);
        }
        assert!(
            CommandError::from(AgentError::Cap)
                .message
                .contains(&MAX_ATTACHED.to_string())
        );
    }

    #[test]
    fn an_unknown_agent_cli_is_refused() {
        let unknown = AgentStartView {
            task_checkout: None,
            host_id: None,
            cli: "aider".into(),
            args: vec![],
            project_id: None,
            folder: None,
            executable: None,
        };
        assert_eq!(
            StartRequest::try_from(unknown).unwrap_err().code,
            ErrorCode::InvalidArgument
        );
    }
}

/// The commands over an agent on a terminal of its own, with the real use case.
pub(super) mod runtime {
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    use serde_json::{Value, json};
    use tauminus_app::SessionManager;
    use tauminus_app::ports::{
        InventoryError, OutputSink, SinkClosed, TerminalEvent, TerminalInput,
    };
    use tauminus_domain::agent_status::HostTime;
    use tauminus_domain::preflight::{CheckStatus, Discovery, HostInventory, ProbeResult, SignIn};
    use tauminus_domain::{Host, HostName, Label, SessionId, SessionKey, Tag, TerminalSize};
    use tauri::Manager as _;
    use tauri::ipc::{CallbackFn, InvokeResponseBody};
    use tauri::test::{MockRuntime, mock_builder};

    use super::super::*;
    use crate::ipc_tests::{Scratch, app_with_builder, call};

    /// The saved hosts of the tests: `web` is untagged and `prod` carries the
    /// prod tag.
    fn seed_hosts(config: &std::path::Path) {
        use tauminus_app::ports::HostStore;
        let mut hosts = tauminus_domain::Inventory::default();
        for (id, prod) in [("web", false), ("prod", true)] {
            let mut host = Host::new(
                HostId::parse(id).unwrap(),
                Label::parse(id).unwrap(),
                HostName::parse("test.invalid").unwrap(),
            );
            if prod {
                host.set_tags(vec![Tag::parse("prod").unwrap()]).unwrap();
            }
            hosts.put_host(host).unwrap();
        }
        std::fs::create_dir_all(config).unwrap();
        let store = tauminus_store::JsonHostStore::new(config.join("hosts.json"));
        tauri::async_runtime::block_on(async {
            let (_, version) = store.load().await.unwrap();
            store.save(&hosts, version).await.unwrap();
        });
    }

    fn web() -> HostRef {
        HostRef::Saved(HostId::parse("web").unwrap())
    }

    type Events = Arc<Mutex<Vec<Value>>>;
    type App = tauri::App<MockRuntime>;

    pub(crate) fn app_with_test_agents(name: &str) -> (App, Scratch) {
        let (app, scratch, _) = app(name);
        (app, scratch)
    }

    fn app(name: &str) -> (App, Scratch, Events) {
        app_with(name, |builder| builder)
    }

    /// As [`app`], with more managed on the builder.
    fn app_with(
        name: &str,
        more: impl FnOnce(tauri::Builder<MockRuntime>) -> tauri::Builder<MockRuntime>,
    ) -> (App, Scratch, Events) {
        let events: Events = Arc::default();
        let seen = Arc::clone(&events);
        let builder = more(mock_builder()).channel_interceptor(move |_, CallbackFn(_), _, body| {
            let InvokeResponseBody::Json(text) = body else {
                panic!("the list sends JSON");
            };
            seen.lock()
                .unwrap()
                .push(serde_json::from_str(text).unwrap());
            true
        });
        let (app, scratch) = app_with_builder(name, seed_hosts, builder);
        (app, scratch, events)
    }

    /// A view that takes everything it is sent.
    pub(crate) struct Quiet;

    impl OutputSink for Quiet {
        fn send_output(&self, _: u64, _batch: Vec<u8>) -> Result<(), SinkClosed> {
            Ok(())
        }
        fn send_exit(&self, _code: Option<u32>) {}
    }

    struct Nothing;

    impl tauminus_app::ports::Terminator for Nothing {
        fn terminate(&self) {}
    }

    /// An agent opened on a terminal of its own, whose other end the test holds.
    pub(crate) struct Opened {
        pub(crate) key: SessionKey,
        pub(crate) session: SessionId,
        pub(crate) output: tokio::sync::mpsc::Sender<TerminalEvent>,
        /// What the terminal was sent, each taken as a real one takes it.
        pub(crate) received: std::sync::mpsc::Receiver<TerminalInput>,
    }

    impl Opened {
        fn view(&self) -> AgentKeyView {
            (&self.key).into()
        }

        fn shows(&self, text: &str) {
            self.output
                .try_send(TerminalEvent::Output(text.as_bytes().to_vec()))
                .unwrap();
        }
    }

    /// Opens an agent as `agent_open_plain` does once its process runs.
    pub(crate) fn open_agent(
        app: &App,
        host: &HostRef,
        cli: AgentCli,
        project: Option<&str>,
        view: impl OutputSink,
    ) -> Opened {
        let state = app.state::<AgentsState>();
        let manager = app.state::<Arc<SessionManager>>();
        let token = tauminus_agents::runtime::plain_launch_token().unwrap();
        open_on(
            &manager,
            &state.sessions,
            &*state.screens,
            host,
            cli,
            project,
            token,
            view,
        )
    }

    #[expect(clippy::too_many_arguments, reason = "what one launch is made of")]
    pub(super) fn open_on(
        manager: &Arc<SessionManager>,
        agents: &Arc<AgentSessions>,
        screens: &dyn ScreenModel,
        host: &HostRef,
        cli: AgentCli,
        project: Option<&str>,
        token: LaunchToken,
        view: impl OutputSink,
    ) -> Opened {
        // The session pump runs on the app's own runtime.
        let _inside = tauri::async_runtime::handle().inner().enter();
        let (key, slot) = agents.reserve_plain(host, &token).unwrap();
        let (output, events) = tokio::sync::mpsc::channel(64);
        let (writer, mut input) = tokio::sync::mpsc::channel::<TerminalInput>(8);
        let (observed, received) = std::sync::mpsc::channel();
        tokio::spawn(async move {
            while let Some(message) = input.recv().await {
                if let Some((input, delivery)) = message.at_writer() {
                    let _ = observed.send(input);
                    if let Some(delivery) = delivery {
                        delivery.finished();
                    }
                }
            }
        });
        let (sink, handle) = agents.sink(view);
        let session = manager.attach(
            manager.reserve().unwrap(),
            tauminus_app::ports::TerminalStream {
                input: writer,
                events,
                terminator: Box::new(Nothing),
            },
            sink,
            tauminus_domain::SessionMeta {
                agent: true,
                ..tauminus_domain::SessionMeta::local()
            },
        );
        handle.set(session).unwrap();
        let request = StartRequest {
            host: host.clone(),
            cli,
            mode: AgentMode::Required,
            args: vec![],
            project: project.map(|id| ProjectId::parse(id).unwrap()),
            folder: None,
            executable: None,
        };
        agents
            .record_plain(request, key.clone(), token, None, None)
            .unwrap();
        agents
            .stream_started(
                slot,
                session,
                &handle,
                screens,
                TerminalSize::new(100, 30).unwrap(),
            )
            .unwrap();
        Opened {
            key,
            session,
            output,
            received,
        }
    }

    /// Waits for the list stream to have sent what `done` wants.
    fn wait_for(events: &Events, done: impl Fn(&[Value]) -> bool) -> Vec<Value> {
        for _ in 0..200 {
            let seen = events.lock().unwrap().clone();
            if done(&seen) {
                return seen;
            }
            // `sleep` is not allowed here; a park with a timeout waits the same.
            std::thread::park_timeout(std::time::Duration::from_millis(25));
        }
        panic!("the list did not send it: {:?}", events.lock().unwrap());
    }

    #[test]
    fn a_renderer_cannot_select_a_launch_mode() {
        let (app, _scratch, _) = app("agent-start-mode");
        for host in ["web", "prod"] {
            let input = json!({
                "request": {
                    "hostId": host, "cli": "codex", "args": [], "projectId": "web-app",
                    "folder": "/srv/web", "executable": null, "mode": "fullAccess",
                },
                "size": {"cols": 80, "rows": 24},
                "onOutput": "__CHANNEL__:1", "onExit": "__CHANNEL__:2",
            });
            let error = call(&app, "agent_open_plain", input).unwrap_err();
            assert!(
                error.to_string().contains("unknown field `mode`"),
                "{error}"
            );
        }
        assert_eq!(
            tauri::Manager::state::<AgentsState>(&app).sessions.rows(),
            Vec::<AgentRow>::new()
        );
    }

    /// The saved hosts' own decision, as the start uses it: the host is read
    /// for each start, and an edit of the hosts after it makes that decision
    /// stale before the start is sent. A host tagged `prod` takes agents.
    #[test]
    fn the_saved_hosts_decide_at_each_start_and_an_edit_makes_a_decision_stale() {
        use tauminus_app::ports::AgentAdmission as _;
        let (app, _scratch, _) = app("agent-admission");
        let hosts = tauri::Manager::state::<crate::hosts::Hosts>(&app);
        let book = hosts.book().unwrap();
        let web = HostId::parse("web").unwrap();
        tauri::async_runtime::block_on(async {
            let fence = book.admit(&web).await.expect("a saved host takes agents");
            // Nothing changed: the decision holds.
            assert!(
                tokio::time::timeout(std::time::Duration::from_millis(50), fence.stale())
                    .await
                    .is_err()
            );

            // The user tags the host `prod` while a start is under way.
            let fence = book.admit(&web).await.unwrap();
            book.edit(|inventory| {
                let mut host = inventory.host(&web).unwrap().clone();
                host.set_tags(vec![Tag::parse("prod").unwrap()]).unwrap();
                inventory.put_host(host)
            })
            .await
            .unwrap();
            tokio::time::timeout(std::time::Duration::from_secs(1), fence.stale())
                .await
                .expect("the edit makes the decision stale");
            // The next decision admits the `prod` host like any other.
            assert!(book.admit(&web).await.is_ok());
            // A host the list does not hold is refused.
            assert!(
                book.admit(&HostId::parse("nowhere").unwrap())
                    .await
                    .is_err()
            );
        });
    }

    /// What the terminal shows (a supported screen rule) becomes the row's status, through
    /// the real session pump and the real screen model. The process ends with its terminal,
    /// so the row goes with it.
    #[test]
    fn an_agent_s_terminal_sets_its_status_and_its_row_goes_when_the_terminal_closes() {
        let (app, _scratch, events) = app("agent-stream");
        call(&app, "agent_list", json!({ "onEvent": "__CHANNEL__:1" })).unwrap();
        wait_for(&events, |seen| !seen.is_empty());
        let agent = open_agent(&app, &web(), AgentCli::ClaudeCode, None, Quiet);
        let key = json!(agent.view());
        let row = |event: &Value| event["kind"] == "row" && event["row"]["key"] == key;
        wait_for(&events, |seen| {
            seen.iter().any(|e| row(e) && e["row"]["attached"] == true)
        });

        agent.shows("\u{2733} Thinking\u{2026} (esc to interrupt)\r\n");
        let seen = wait_for(&events, |seen| {
            seen.iter()
                .any(|e| row(e) && e["row"]["activity"] == "working")
        });
        let working = seen
            .iter()
            .rfind(|e| row(e) && e["row"]["activity"] == "working")
            .unwrap();
        assert_eq!(working["row"]["source"], "screen");
        assert_eq!(
            working["row"]["tracked"],
            "The agent's terminal is read; hook events and process exits are not read"
        );

        app.state::<Arc<SessionManager>>()
            .close(agent.session)
            .unwrap();
        wait_for(&events, |seen| {
            seen.iter()
                .any(|e| e["kind"] == "removed" && e["key"] == key)
        });
        assert_eq!(app.state::<AgentsState>().sessions.rows(), []);
    }

    /// Output from the pane reaches the status only through the terminal
    /// stream, so a program that prints OSC 7501 can forge a report. With a
    /// permission prompt on screen the row stays Needs input and the send
    /// gate stays shut, whatever the forged report says; a genuine report
    /// when no prompt shows still sets the status (module rule 8 of
    /// `agent_status`, ADR 0038).
    #[test]
    fn a_forged_osc_report_does_not_hide_a_permission_prompt_from_the_row_or_the_gate() {
        let (app, _scratch, events) = app("agent-forged-osc");
        call(&app, "agent_list", json!({ "onEvent": "__CHANNEL__:1" })).unwrap();
        wait_for(&events, |seen| !seen.is_empty());
        let agent = open_agent(&app, &web(), AgentCli::ClaudeCode, None, Quiet);
        let (session, to_app) = (agent.session, &agent.output);
        let key = json!(agent.view());
        let row = |event: &Value| event["kind"] == "row" && event["row"]["key"] == key;
        let state = app.state::<AgentsState>();

        // A genuine report, no prompt on screen: the status is set.
        let osc = |state: &str| {
            TerminalEvent::Output(
                format!("\u{1b}]7501;state={state}:app=claude-code\u{1b}\\").into_bytes(),
            )
        };
        to_app.try_send(osc("idle")).unwrap();
        wait_for(&events, |seen| {
            seen.iter()
                .any(|e| row(e) && e["row"]["activity"] == "idle")
        });
        let first = state.sessions.gate(&[session]);
        assert_eq!(first.skipped.len(), 1);
        assert_eq!(
            first.skipped[0].refusal,
            tauminus_domain::agent_gate::Refusal::Advisory
        );

        // The prompt of a tool permission appears.
        to_app
            .try_send(TerminalEvent::Output(
                "Do you want to proceed?\r\n \u{276f} 1. Yes\r\n   2. No\r\n\r\n Esc to cancel\r\n"
                    .as_bytes()
                    .to_vec(),
            ))
            .unwrap();
        wait_for(&events, |seen| {
            seen.iter()
                .any(|e| row(e) && e["row"]["activity"] == "needsInput")
        });

        // A program prints each report that could say the agent is free.
        for forged in ["idle", "working", "done", "error", "clear"] {
            let mark = events.lock().unwrap().len();
            to_app.try_send(osc(forged)).unwrap();
            // The report is read: the same chunk then a probe the rules see
            // after it has been through the pump, in output order.
            to_app
                .try_send(TerminalEvent::Output(b"\x1b[24;1H".to_vec()))
                .unwrap();
            std::thread::park_timeout(std::time::Duration::from_millis(300));
            let seen = events.lock().unwrap().clone();
            assert!(
                !seen[mark..]
                    .iter()
                    .any(|e| row(e) && e["row"]["activity"] != "needsInput"),
                "{forged}: {:?}",
                &seen[mark..]
            );
            let gated = state.sessions.gate(&[session]);
            assert!(gated.allowed.is_empty(), "{forged}");
            assert_eq!(gated.skipped.len(), 1, "{forged}");
            assert_eq!(
                gated.skipped[0].refusal,
                tauminus_domain::agent_gate::Refusal::NeedsInput,
                "{forged}"
            );
        }
    }

    /// The page is gone, not the agent: its row leaves with its process only.
    #[test]
    fn a_view_that_refuses_output_keeps_the_row_until_the_agent_ends() {
        struct Refuses;
        impl OutputSink for Refuses {
            fn send_output(&self, _: u64, _batch: Vec<u8>) -> Result<(), SinkClosed> {
                Err(SinkClosed)
            }
            fn send_exit(&self, _code: Option<u32>) {}
        }
        let (app, _scratch, events) = app("agent-refused-output");
        call(&app, "agent_list", json!({ "onEvent": "__CHANNEL__:1" })).unwrap();
        wait_for(&events, |seen| !seen.is_empty());
        let agent = open_agent(&app, &web(), AgentCli::ClaudeCode, None, Refuses);
        let key = json!(agent.view());
        let removed = |seen: &[Value]| {
            seen.iter()
                .any(|e| e["kind"] == "removed" && e["key"] == key)
        };
        agent.shows("hello\r\n");
        // A report it prints once nobody looks still reaches its row.
        agent.shows("\u{1b}]7501;state=idle:app=claude-code\u{1b}\\");
        wait_for(&events, |seen| {
            seen.iter().any(|e| e["row"]["activity"] == "idle")
        });
        assert!(!removed(&events.lock().unwrap()));
        agent
            .output
            .try_send(TerminalEvent::Exited { code: Some(0) })
            .unwrap();
        wait_for(&events, |seen| removed(seen));
    }

    #[test]
    fn a_screen_only_cancel_waits_through_codex_counter_ticks() {
        use tauminus_agents::{
            pane::{PaneScreen, Sequence},
            rules::RuleBook,
        };

        let (app, _scratch, _) = app("agent-cancel-counter");
        let agent = open_agent(&app, &HostRef::Local, AgentCli::Codex, None, Quiet);
        let state = app.state::<AgentsState>();
        let mut pane = PaneScreen::new(
            TerminalSize::new(80, 8).unwrap(),
            "codex",
            Arc::new(Sequence::new(1)),
        );
        let rules = RuleBook::built_in()
            .rules_for(&HostRef::Local, "codex")
            .unwrap();
        let mut redraw = |bytes: &[u8], at| {
            let at = HostTime(at);
            let mut signals = Vec::new();
            pane.feed(bytes, at, &mut signals);
            signals.extend(pane.evaluate(tokio::time::Instant::now(), at, Some(&rules)));
            for signal in signals {
                state.sessions.pane(agent.session, &signal).unwrap();
            }
            serde_json::to_value(AgentRowView::from(&state.sessions.rows()[0])).unwrap()
        };
        let first = redraw(b"* Working (4s, esc to interrupt)", 4_000);
        assert_eq!(first["activity"], "working");
        assert_eq!(first["source"], "screen");
        call(&app, "agent_cancel", json!({ "key": agent.view() })).unwrap();
        assert!(
            matches!(agent.received.try_recv(), Ok(TerminalInput::Text(key)) if key == "\u{1b}")
        );
        let ticking = redraw(b"\r* Working (5s, esc to interrupt)", 5_000);
        assert_eq!(ticking["cancelReport"], 0);
        assert_eq!(
            ticking["explanation"]["confirmed"],
            first["explanation"]["confirmed"]
        );
        let response = redraw(b"\r\x1b[K? for shortcuts", 6_000);
        assert_eq!(response["activity"], "idle");
        assert_eq!(response["cancelReport"], 1);
    }

    /// The agent waits for the person, in a report of its own.
    fn waits(app: &App, agent: &Opened) {
        use tauminus_app::ports::PaneSignal;
        use tauminus_domain::agent_status::{Evidence, Stamp};
        use tauminus_domain::osc_status::StatusState;

        app.state::<AgentsState>()
            .sessions
            .pane(
                agent.session,
                &PaneSignal::Evidence {
                    evidence: Evidence::Osc7501(
                        Stamp {
                            seq: 1,
                            at: HostTime(1_700_000_000_001),
                        },
                        StatusState::Blocked(None),
                    ),
                    rule: None,
                },
            )
            .unwrap();
    }

    #[test]
    fn only_an_accepted_stop_suppresses_the_pending_notice() {
        use crate::notices::agents::tests::{enable_os_notices, pending_notice};
        use tauminus_domain::notify_gate::Notice;

        let (app, _scratch, _) = app("agent-stop-notice");
        enable_os_notices(&app);
        let claude = open_agent(&app, &web(), AgentCli::ClaudeCode, Some("web-app"), Quiet);
        let custom = open_agent(&app, &web(), AgentCli::Custom, Some("web-app"), Quiet);
        waits(&app, &claude);
        waits(&app, &custom);
        let refused = pending_notice(&app, custom.key.clone());
        let error = call(&app, "agent_cancel", json!({ "key": custom.view() })).unwrap_err();
        assert_eq!(error["code"], "unsupported");
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("no known cancel key"),
            "{error}"
        );
        let accepted = pending_notice(&app, claude.key.clone());
        call(&app, "agent_cancel", json!({ "key": claude.view() })).unwrap();
        // The key reached the stopped agent's terminal and no other.
        assert!(
            matches!(claude.received.try_recv(), Ok(TerminalInput::Text(key)) if key == "\u{1b}")
        );
        assert!(custom.received.try_recv().is_err());
        assert_eq!(accepted(), None);
        assert_eq!(refused(), Some(Notice::NeedsInput));
    }

    #[test]
    fn what_the_host_check_found_is_what_the_launcher_plans_from() {
        fn inventory(
            status: CheckStatus,
            path: Option<&str>,
            reason: Option<&str>,
        ) -> HostInventory {
            HostInventory {
                probes: vec![ProbeResult {
                    group: "claude".into(),
                    status,
                    reason: reason.map(str::to_owned),
                    checked_ms: 1,
                    observed_ms: Some(1),
                    data: path
                        .map(|path| Discovery {
                            name: "claude".into(),
                            path: path.into(),
                            version: Some("1.0.30".into()),
                            distro_id: None,
                            signed_in: SignIn::Unknown,
                            login: false,
                            args: Vec::new(),
                            observed_ms: Some(1),
                        })
                        .into_iter()
                        .collect(),
                }],
                ..HostInventory::default()
            }
        }
        let found = |inventory: &HostInventory| found_agent(inventory, AgentCli::ClaudeCode);
        assert_eq!(
            found(&inventory(
                CheckStatus::Found,
                Some("/usr/bin/claude"),
                None
            )),
            Ok(Some(FoundAgent {
                executable: "/usr/bin/claude".into(),
                version: Some("1.0.30".into()),
            }))
        );
        assert_eq!(
            found(&inventory(CheckStatus::NotFound, None, None)),
            Ok(None)
        );
        // A check that failed keeps what it knew; with nothing it says why.
        assert!(matches!(
            found(&inventory(CheckStatus::Failed, Some("/old/claude"), Some("timeout"))),
            Ok(Some(agent)) if agent.executable == "/old/claude"
        ));
        assert_eq!(
            found(&inventory(CheckStatus::Failed, None, Some("timeout"))),
            Err(InventoryError("timeout".into()))
        );
        assert!(found(&inventory(CheckStatus::Unsupported, None, None)).is_err());
        // A host never checked, and a custom command, are not "not installed".
        assert!(found(&HostInventory::default()).is_err());
        assert!(found_agent(&HostInventory::default(), AgentCli::Custom).is_err());
    }

    #[derive(Default)]
    struct RecordingConsent {
        allow: std::sync::atomic::AtomicBool,
        asked: Mutex<Vec<String>>,
    }

    impl AgentConsent for RecordingConsent {
        fn approve(&self, message: String) -> BoxFuture<'_, bool> {
            self.asked.lock().unwrap().push(message);
            Box::pin(async { self.allow.load(Ordering::SeqCst) })
        }
    }

    #[test]
    fn local_grant_requires_consent_and_a_current_inventory_and_revision() {
        use tauminus_app::preflight::InventoryStore;
        let consent = Arc::new(RecordingConsent::default());
        let injected = Arc::clone(&consent) as Arc<dyn AgentConsent>;
        let (app, _scratch, _) = app_with("agent-device-grant", |builder| builder.manage(injected));
        let db = app.state::<crate::settings::StateDb>();
        let store = db.store.clone().unwrap();
        let inventory = tauminus_store::preflight::StateInventory::new(store.clone());
        let read = || call(&app, "agent_host_mode", json!({})).unwrap();
        let set = |revision: u32, enabled: bool| {
            call(
                &app,
                "agent_set_host_mode",
                json!({"revision":revision,"enabled":enabled,"selected":["codex"]}),
            )
        };
        for legacy in ["full-access", "supervised", "unknown"] {
            tauri::async_runtime::block_on(
                store.put_setting(AgentMode::host_setting_key(&HostRef::Local), legacy.into()),
            )
            .unwrap();
            assert_eq!(read()["enabled"], false);
        }
        assert!(set(0, true).is_err());
        assert!(consent.asked.lock().unwrap().is_empty());
        let files = Files::new("agent-device-grant");
        let codex = files.file("codex", "shim\n");
        let program = files.file("codex.exe", NATIVE);
        let mut facts = HostInventory {
            probes: vec![ProbeResult {
                group: "codex".into(),
                status: CheckStatus::Found,
                reason: None,
                checked_ms: 1,
                observed_ms: Some(1),
                data: vec![Discovery {
                    name: "codex".into(),
                    path: codex.clone(),
                    version: Some("0.175.0".into()),
                    distro_id: None,
                    signed_in: SignIn::Unknown,
                    login: false,
                    args: vec![],
                    observed_ms: Some(1),
                }],
            }],
            agents: Some(agents_leading(&codex, &program)),
            ..HostInventory::default()
        };
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 1)).unwrap();
        assert_eq!(set(0, true).unwrap_err()["code"], "cancelled");
        assert_eq!(read()["enabled"], false);
        consent.allow.store(true, Ordering::SeqCst);
        assert_eq!(set(0, true).unwrap()["enabled"], true);
        assert!(
            consent.asked.lock().unwrap()[0].contains("Codex bypasses approvals AND sandboxing")
        );
        assert!(set(0, false).is_err());
        assert_eq!(set(1, false).unwrap()["selected"], json!(["codex"]));
        assert_eq!(set(2, true).unwrap()["enabled"], true);
        assert_eq!(consent.asked.lock().unwrap().len(), 3);
        let moved = files.file("moved-codex", "shim\n");
        facts.probes[0].data[0].path.clone_from(&moved);
        facts.agents = Some(agents_leading(&moved, &program));
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 2)).unwrap();
        assert_eq!(read()["selected"], json!([]));
        consent.allow.store(false, Ordering::SeqCst);
        assert_eq!(set(3, true).unwrap_err()["code"], "cancelled");
        facts.probes[0].status = CheckStatus::Failed;
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 3)).unwrap();
        assert_eq!(read()["available"], json!([]));
        assert!(set(3, true).is_err());
        assert_eq!(set(3, false).unwrap()["enabled"], false);
    }

    /// Real files for the YOLO tests: a grant binds the stamps of the files
    /// a tool's path leads to (#1136). Removed on drop.
    struct Files(std::path::PathBuf);

    /// What a native program starts with, which a grant needs to see.
    const NATIVE: &str = if cfg!(windows) { "MZ" } else { "\u{7f}ELF" };

    impl Files {
        fn new(name: &str) -> Self {
            let id = std::process::id();
            let dir = std::env::temp_dir().join(format!("tauminus-yolo-{name}-{id}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }

        /// The absolute path of `name` in the folder, which now holds `text`,
        /// written in place when it was there.
        fn file(&self, name: &str, text: &str) -> String {
            let path = self.0.join(name);
            std::fs::write(&path, text).unwrap();
            path.to_str().unwrap().to_owned()
        }

        /// `name` replaced by another file with the same text, renamed over
        /// it as an installer puts a new release in place.
        fn replace(&self, name: &str) {
            let path = self.0.join(name);
            let next = self.0.join(format!("{name}.next"));
            std::fs::write(&next, std::fs::read(&path).unwrap()).unwrap();
            std::fs::rename(&next, &path).unwrap();
        }
    }

    impl Drop for Files {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// The agent scan's record of `path` leading to `target`.
    fn agents_leading(
        path: &str,
        target: &str,
    ) -> tauminus_domain::agent_inventory::AgentInventory {
        use tauminus_domain::agent_inventory::{
            AgentInstall, AgentInventory, Identity, TargetState,
        };
        use tauminus_domain::agent_product::{AgentProduct, Fact};
        AgentInventory {
            status: CheckStatus::Found,
            reason: None,
            checked_ms: 1,
            observed_ms: Some(1),
            installs: vec![AgentInstall {
                // An empty list is not a valid record, and is not stored.
                identity: Identity::Inconclusive {
                    candidates: vec![AgentProduct::Codex],
                },
                target: Some(target.into()),
                state: TargetState::Resolved,
                paths: vec![path.into()],
                entry_targets: vec![Some(target.into())],
                source: Fact::Unknown,
                version: None,
                observed_ms: Some(1),
            }],
        }
    }

    /// `probes` with an agent scan that read where each found path leads,
    /// each path and its target a real file in `files`.
    fn scanned(files: &Files, mut probes: Vec<ProbeResult>) -> HostInventory {
        let mut agents = agents_leading("", "");
        agents.installs.clear();
        for found in probes.iter_mut().flat_map(|probe| &mut probe.data) {
            found.path = files.file(&found.name, "shim\n");
            let target = files.file(&format!("{}.exe", found.name), NATIVE);
            let mut leading = agents_leading(&found.path, &target);
            agents.installs.append(&mut leading.installs);
        }
        HostInventory {
            probes,
            agents: Some(agents),
            ..HostInventory::default()
        }
    }

    /// Whether the launch check grants Codex YOLO as `found`, with `facts`
    /// as the scan it runs before the launch reads them.
    fn launch_granted(
        store: &Arc<dyn tauminus_app::state::StateStore>,
        facts: &HostInventory,
        found: &FoundAgent,
    ) -> bool {
        tauri::async_runtime::block_on(async {
            let binding = policy::binding(facts, AgentCli::Codex, found).await;
            policy::granted(store, AgentCli::Codex, found, binding.as_ref()).await
        })
    }

    /// Whether the check right before the spawn finds the files the grant
    /// of Codex bound.
    fn spawn_holds(store: &Arc<dyn tauminus_app::state::StateStore>) -> bool {
        tauri::async_runtime::block_on(policy::pinned(store, AgentCli::Codex))
            .is_some_and(|pinned| pinned.program().hold().is_some())
    }

    /// #1042 W7: a shim that leads to another file at the same path and
    /// version loses its grant, at review and at launch, and only a new
    /// confirmation restores it. A policy saved before grants were bound to
    /// a target, or before they were bound to its file (#1136), grants
    /// nothing.
    #[test]
    fn a_retargeted_shim_loses_its_grant_until_reviewed_again() {
        use tauminus_app::preflight::InventoryStore;
        let consent = Arc::new(RecordingConsent::default());
        consent.allow.store(true, Ordering::SeqCst);
        let injected = Arc::clone(&consent) as Arc<dyn AgentConsent>;
        let (app, _scratch, _) =
            app_with("agent-yolo-retarget", |builder| builder.manage(injected));
        let db = app.state::<crate::settings::StateDb>();
        let store = db.store.clone().unwrap();
        let inventory = tauminus_store::preflight::StateInventory::new(store.clone());
        let read = || call(&app, "agent_host_mode", json!({})).unwrap();
        let set = |revision: u32| {
            call(
                &app,
                "agent_set_host_mode",
                json!({"revision":revision,"enabled":true,"selected":["codex"]}),
            )
        };
        let files = Files::new("agent-yolo-retarget");
        let codex = files.file("codex", "shim\n");
        let first = files.file("codex-a.exe", NATIVE);
        let second = files.file("codex-b.exe", NATIVE);
        let found = FoundAgent {
            executable: codex.clone(),
            version: Some("0.175.0".into()),
        };
        let mut facts = HostInventory {
            probes: vec![found_probe_at("codex", Some("0.175.0"), &codex)],
            agents: Some(agents_leading(&codex, &first)),
            ..HostInventory::default()
        };
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 1)).unwrap();
        assert_eq!(set(0).unwrap()["selected"], json!(["codex"]));
        assert_eq!(consent.asked.lock().unwrap().len(), 1);
        assert!(launch_granted(&store, &facts, &found));
        assert!(spawn_holds(&store));
        // The launch recheck reads another target: no grant.
        let elsewhere = HostInventory {
            agents: Some(agents_leading(&codex, &second)),
            ..facts.clone()
        };
        assert!(!launch_granted(&store, &elsewhere, &found));

        // The scan now finds the shim leading elsewhere, same path and version.
        facts.agents = Some(agents_leading(&codex, &second));
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 2)).unwrap();
        assert_eq!(read()["selected"], json!([]));
        assert_eq!(read()["available"][0]["path"], codex.as_str());
        // Enabling it again is a new grant, confirmed again.
        assert_eq!(set(1).unwrap()["selected"], json!(["codex"]));
        assert_eq!(consent.asked.lock().unwrap().len(), 2);
        assert!(launch_granted(&store, &facts, &found));
        let back = HostInventory {
            agents: Some(agents_leading(&codex, &first)),
            ..facts.clone()
        };
        assert!(!launch_granted(&store, &back, &found));

        // Policies saved before targets, then their files, then the program
        // they start were recorded grant nothing, and can be reviewed again.
        for legacy in [
            json!({"revision":5,"enabled":true,"selected":[["codex",codex,"0.175.0"]]}),
            json!({"revision":5,"enabled":true,"selected":[["codex",codex,"0.175.0"]],
                "targets":{"codex":second}}),
            json!({"revision":5,"enabled":true,"selected":[["codex",codex,"0.175.0"]],
                "targets":{"codex":second},
                "stamps":{"codex":{"entry":"w:1:2:5:3:4","target":"u:1:2:0:3.0:4.0"}}}),
        ] {
            let saved = store.put_setting("agents.yolo.local.v1".into(), legacy.to_string());
            tauri::async_runtime::block_on(saved).unwrap();
            assert_eq!(read()["selected"], json!([]));
            assert!(!launch_granted(&store, &facts, &found));
            assert!(!spawn_holds(&store));
        }
        assert_eq!(set(5).unwrap()["selected"], json!(["codex"]));
        assert_eq!(consent.asked.lock().unwrap().len(), 3);
        assert!(spawn_holds(&store));
    }

    /// #1136: a grant binds the file each path leads to as it was when it
    /// was granted. A target replaced at the same path, or a shim rewritten
    /// in place, loses the grant at review, at the launch check and at the
    /// check right before the spawn, even before the scan reads it again,
    /// and only a new confirmation restores it. A file that cannot be read
    /// is not offered.
    #[test]
    fn a_file_replaced_or_rewritten_after_its_grant_needs_a_new_one() {
        use tauminus_app::preflight::InventoryStore;
        let consent = Arc::new(RecordingConsent::default());
        consent.allow.store(true, Ordering::SeqCst);
        let injected = Arc::clone(&consent) as Arc<dyn AgentConsent>;
        let (app, _scratch, _) = app_with("agent-yolo-stamps", |builder| builder.manage(injected));
        let db = app.state::<crate::settings::StateDb>();
        let store = db.store.clone().unwrap();
        let inventory = tauminus_store::preflight::StateInventory::new(store.clone());
        let read = || call(&app, "agent_host_mode", json!({})).unwrap();
        let set = |revision: u32| {
            call(
                &app,
                "agent_set_host_mode",
                json!({"revision":revision,"enabled":true,"selected":["codex"]}),
            )
        };
        let files = Files::new("agent-yolo-stamps");
        let codex = files.file("codex", "codex-native.exe\n");
        let program = files.file("codex-native.exe", NATIVE);
        let found = FoundAgent {
            executable: codex.clone(),
            version: Some("0.175.0".into()),
        };
        let facts = HostInventory {
            probes: vec![found_probe_at("codex", Some("0.175.0"), &codex)],
            agents: Some(agents_leading(&codex, &program)),
            ..HostInventory::default()
        };
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 1)).unwrap();
        assert_eq!(set(0).unwrap()["selected"], json!(["codex"]));
        assert!(launch_granted(&store, &facts, &found));
        assert!(spawn_holds(&store));
        let pinned = tauri::async_runtime::block_on(policy::pinned(&store, AgentCli::Codex));
        assert_eq!(pinned.unwrap().path(), codex);

        // Another file renamed over the target: same path, version and text.
        files.replace("codex-native.exe");
        assert!(!launch_granted(&store, &facts, &found));
        assert!(!spawn_holds(&store));
        assert_eq!(read()["selected"], json!([]));
        assert_eq!(set(1).unwrap()["selected"], json!(["codex"]));
        assert_eq!(consent.asked.lock().unwrap().len(), 2);
        assert!(launch_granted(&store, &facts, &found));
        assert!(spawn_holds(&store));

        // The shim rewritten in place to lead elsewhere, before any scan.
        files.file("codex", "elsewhere.exe\n");
        assert!(!launch_granted(&store, &facts, &found));
        assert!(!spawn_holds(&store));
        assert_eq!(read()["selected"], json!([]));
        assert_eq!(set(2).unwrap()["selected"], json!(["codex"]));
        assert_eq!(consent.asked.lock().unwrap().len(), 3);
        assert!(spawn_holds(&store));

        // The target gone: not offered, and no longer granted.
        std::fs::remove_file(&program).unwrap();
        assert!(!spawn_holds(&store));
        assert_eq!(read()["available"], json!([]));
        assert_eq!(
            read()["excluded"],
            json!([{"id":"codex","name":"Codex","version":"0.175.0","reason":"unknownTarget"}])
        );
        assert!(set(3).is_err());
        assert_eq!(consent.asked.lock().unwrap().len(), 3);
    }

    /// #1136: two shims of one package are one install, whose target is the
    /// best-read entry's. A grant binds the target of the entry it launches:
    /// that entry retargeted loses it while the other entry, and so the
    /// install's target, stays the same; and an entry whose own target was
    /// not read is not offered, whatever the other leads to.
    #[test]
    fn a_grant_binds_the_target_of_the_launched_entry() {
        use tauminus_app::preflight::InventoryStore;
        let consent = Arc::new(RecordingConsent::default());
        consent.allow.store(true, Ordering::SeqCst);
        let injected = Arc::clone(&consent) as Arc<dyn AgentConsent>;
        let (app, _scratch, _) = app_with("agent-yolo-entries", |builder| builder.manage(injected));
        let db = app.state::<crate::settings::StateDb>();
        let store = db.store.clone().unwrap();
        let inventory = tauminus_store::preflight::StateInventory::new(store.clone());
        let read = || call(&app, "agent_host_mode", json!({})).unwrap();
        let files = Files::new("agent-yolo-entries");
        let cmd = files.file("codex.cmd", "shim\n");
        let ps1 = files.file("codex.ps1", "shim\n");
        let a = files.file("codex-a.exe", NATIVE);
        let b = files.file("codex-b.exe", NATIVE);
        let c = files.file("codex-c.exe", NATIVE);
        let found = FoundAgent {
            executable: cmd.clone(),
            version: Some("0.175.0".into()),
        };
        // `codex.cmd` leads to `own`; `codex.ps1`, the best-read entry, to `b`.
        let two = |own: Option<&str>| {
            let mut agents = agents_leading(&ps1, &b);
            let install = &mut agents.installs[0];
            install.paths = vec![cmd.clone(), ps1.clone()];
            install.entry_targets = vec![own.map(str::to_owned), Some(b.clone())];
            agents
        };
        let mut facts = HostInventory {
            probes: vec![found_probe_at("codex", Some("0.175.0"), &cmd)],
            agents: Some(two(Some(a.as_str()))),
            ..HostInventory::default()
        };
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 1)).unwrap();
        let granted = call(
            &app,
            "agent_set_host_mode",
            json!({"revision":0,"enabled":true,"selected":["codex"]}),
        );
        assert_eq!(granted.unwrap()["selected"], json!(["codex"]));
        assert!(launch_granted(&store, &facts, &found));

        facts.agents = Some(two(Some(c.as_str())));
        assert_eq!(
            facts.agents.as_ref().unwrap().installs[0].target.as_deref(),
            Some(b.as_str())
        );
        assert!(!launch_granted(&store, &facts, &found));
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 2)).unwrap();
        assert_eq!(read()["selected"], json!([]));

        facts.agents = Some(two(None));
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 3)).unwrap();
        assert_eq!(read()["available"], json!([]));
        assert_eq!(
            read()["excluded"],
            json!([{"id":"codex","name":"Codex","version":"0.175.0","reason":"unknownTarget"}])
        );
        assert!(!launch_granted(&store, &facts, &found));
    }

    fn found_probe(group: &str, version: Option<&str>) -> ProbeResult {
        found_probe_at(group, version, &format!("/bin/{group}"))
    }

    fn found_probe_at(group: &str, version: Option<&str>, path: &str) -> ProbeResult {
        ProbeResult {
            group: group.into(),
            status: CheckStatus::Found,
            reason: None,
            checked_ms: 1,
            observed_ms: Some(1),
            data: vec![Discovery {
                name: group.into(),
                path: path.into(),
                version: version.map(Into::into),
                distro_id: None,
                signed_in: SignIn::Unknown,
                login: false,
                args: vec![],
                observed_ms: Some(1),
            }],
        }
    }

    /// The scan's tools each land in `available` or in `excluded` with why;
    /// a missing tool is in neither, and an excluded one is never granted
    /// (#1040).
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one scan read with each case a tool can be excluded for"
    )]
    fn found_tools_yolo_cannot_include_are_listed_with_why() {
        use tauminus_app::preflight::InventoryStore;
        let consent = Arc::new(RecordingConsent::default());
        consent.allow.store(true, Ordering::SeqCst);
        let injected = Arc::clone(&consent) as Arc<dyn AgentConsent>;
        let (app, _scratch, _) =
            app_with("agent-yolo-excluded", |builder| builder.manage(injected));
        let db = app.state::<crate::settings::StateDb>();
        let inventory = tauminus_store::preflight::StateInventory::new(db.store.clone().unwrap());
        let read = || call(&app, "agent_host_mode", json!({})).unwrap();
        let files = Files::new("agent-yolo-excluded");
        let cases = [
            // Claude Code 2.1.353 found, Codex 0.179.0 found, OpenCode found,
            // Gemini CLI missing: the mixed scan of the issue.
            (
                vec![
                    found_probe("claude", Some("2.1.353")),
                    found_probe("codex", Some("0.179.0")),
                    found_probe("opencode", Some("2.6.3")),
                ],
                json!(["claude-code", "codex"]),
                json!([{"id":"opencode","name":"OpenCode","version":"2.6.3","reason":"noApprovalMode"}]),
            ),
            // Codex alone, verified.
            (
                vec![found_probe("codex", Some("0.179.0"))],
                json!(["codex"]),
                json!([]),
            ),
            // A future release, a pre-release and a release never checked.
            (
                vec![found_probe("codex", Some("0.181.0"))],
                json!([]),
                json!([{"id":"codex","name":"Codex","version":"0.181.0","reason":"unverifiedVersion"}]),
            ),
            (
                vec![found_probe("codex", Some("0.179.0-alpha.1"))],
                json!([]),
                json!([{"id":"codex","name":"Codex","version":"0.179.0-alpha.1","reason":"unverifiedVersion"}]),
            ),
            (
                vec![found_probe("codex", Some("0.177.0"))],
                json!([]),
                json!([{"id":"codex","name":"Codex","version":"0.177.0","reason":"unverifiedVersion"}]),
            ),
            // No version, or one that is not a release number.
            (
                vec![found_probe("codex", None)],
                json!([]),
                json!([{"id":"codex","name":"Codex","version":null,"reason":"unknownVersion"}]),
            ),
            (
                vec![found_probe("gemini", Some("latest"))],
                json!([]),
                json!([{"id":"gemini-cli","name":"Gemini CLI","version":"latest","reason":"unknownVersion"}]),
            ),
        ];
        for (at, (probes, available, excluded)) in (1..).zip(cases) {
            let facts = scanned(&files, probes);
            tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, at)).unwrap();
            let view = read();
            let ids: Vec<_> = view["available"]
                .as_array()
                .unwrap()
                .iter()
                .map(|tool| tool["id"].clone())
                .collect();
            assert_eq!(json!(ids), available, "{facts:?}");
            assert_eq!(view["excluded"], excluded, "{facts:?}");
        }

        // A failed scan lists nothing either way.
        let mut failed = found_probe("codex", Some("0.181.0"));
        failed.status = CheckStatus::Failed;
        let facts = HostInventory {
            probes: vec![failed],
            ..HostInventory::default()
        };
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 20)).unwrap();
        assert_eq!(read()["available"], json!([]));
        assert_eq!(read()["excluded"], json!([]));

        // A verified release whose file the scan could not read is left
        // out too: a grant could not tell when it leads elsewhere (#1042 W7).
        let facts = HostInventory {
            probes: vec![found_probe("codex", Some("0.179.0"))],
            ..HostInventory::default()
        };
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 19)).unwrap();
        assert_eq!(read()["available"], json!([]));
        assert_eq!(
            read()["excluded"],
            json!([{"id":"codex","name":"Codex","version":"0.179.0","reason":"unknownTarget"}])
        );
        // So is one whose file the scan read but that cannot be read now
        // (#1136).
        let mut facts = scanned(&files, vec![found_probe("codex", Some("0.179.0"))]);
        let gone = files.0.join("gone.exe").to_str().unwrap().to_owned();
        facts.agents = Some(agents_leading(&facts.probes[0].data[0].path, &gone));
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 20)).unwrap();
        assert_eq!(read()["available"], json!([]));
        assert_eq!(
            read()["excluded"],
            json!([{"id":"codex","name":"Codex","version":"0.179.0","reason":"unknownTarget"}])
        );

        // An excluded tool cannot be granted, and asks for no consent.
        let facts = scanned(&files, vec![found_probe("codex", Some("0.181.0"))]);
        tauri::async_runtime::block_on(inventory.put(&HostRef::Local, &facts, 21)).unwrap();
        let refused = call(
            &app,
            "agent_set_host_mode",
            json!({"revision":0,"enabled":true,"selected":["codex"]}),
        );
        assert!(refused.is_err());
        assert!(consent.asked.lock().unwrap().is_empty());
        assert_eq!(read()["enabled"], false);
    }
}
