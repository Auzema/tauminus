// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::mpsc;
use std::time::Instant;

use super::*;
use crate::agents::{AgentConsent, AgentConsentPrompt};

struct ApproveLocalMode;

impl AgentConsent for ApproveLocalMode {
    fn approve(&self, prompt: AgentConsentPrompt) -> BoxFuture<'_, bool> {
        assert!(matches!(prompt, AgentConsentPrompt::FullAccess(host) if host == "This computer"));
        Box::pin(async { true })
    }
}

#[test]
fn full_access_raw_stays_usable_after_chat_refuses() {
    assert_raw_only(
        "chat-raw-only-full-access",
        "fullAccess",
        &[],
        "bypassPermissions",
    );
}

#[test]
fn supervised_raw_with_non_resume_arguments_stays_usable_after_chat_refuses() {
    assert_raw_only(
        "chat-raw-only-extra-args",
        "supervised",
        &["--model", "opus"],
        "default",
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "the IPC fixture follows the same raw session through both Chat refusals"
)]
fn assert_raw_only(name: &str, mode: &str, args: &[&str], permission: &str) {
    let (stdout, received) = mpsc::channel();
    let builder = tauri::test::mock_builder()
        .manage(Arc::new(ApproveLocalMode) as Arc<dyn AgentConsent>)
        .manage(Arc::new(Approval(Arc::new(AtomicBool::new(false)))) as Arc<dyn ChatTrust>)
        .channel_interceptor(move |_, channel, _, body| {
            if channel.0 == 12
                && let tauri::ipc::InvokeResponseBody::Raw(bytes) = body
            {
                let _ = stdout.send(bytes.clone());
            }
            true
        });
    let mut root = PathBuf::new();
    let (app, _scratch) = app_with_builder(
        name,
        |config| config.parent().unwrap().clone_into(&mut root),
        builder,
    );
    let folder = root.join("project");
    fs::create_dir(&folder).unwrap();
    let program = fixture(&root);
    let added = call(
        &app,
        "project_add",
        json!({"input":{"host":null,"path":folder,"name":"Chat"}}),
    )
    .unwrap();
    let inventory = HostInventory {
        probes: vec![ProbeResult {
            group: "claude".into(),
            status: CheckStatus::Found,
            reason: None,
            checked_ms: 1,
            observed_ms: Some(1),
            data: vec![Discovery {
                name: "claude".into(),
                path: program.to_str().unwrap().into(),
                version: Some("2.1.286".into()),
                signed_in: SignIn::Unknown,
                distro_id: None,
                login: false,
                args: vec![],
                observed_ms: Some(1),
            }],
        }],
        ..HostInventory::default()
    };
    let state = app.state::<crate::settings::StateDb>();
    let store = tauminus_store::preflight::StateInventory::new(state.store.clone().unwrap());
    tauri::async_runtime::block_on(store.put(&HostRef::Local, &inventory, 1)).unwrap();
    call(
        &app,
        "agent_set_host_mode",
        json!({"hostId":null,"mode":mode}),
    )
    .unwrap();
    let raw = call(
        &app,
        "agent_open_plain",
        json!({
            "size":{"cols":80,"rows":24},"onOutput":"__CHANNEL__:12","onExit":"__CHANNEL__:13",
            "request":{"hostId":null,"cli":"claude-code","projectId":added["added"]["id"],
                "folder":folder,"args":args}
        }),
    )
    .unwrap();
    let key = &raw["key"];
    let session = &raw["session"];
    wait_launches(&folder, 1);
    let launch_log = fs::read_to_string(folder.join("launches")).unwrap();
    assert!(
        launch_log.contains(&format!("[--permission-mode][{permission}]")),
        "{launch_log}"
    );
    for arg in args {
        assert!(launch_log.contains(&format!("[{arg}]")), "{launch_log}");
    }
    assert!(raw["conversation"].is_string());
    let row_key: AgentKeyView = serde_json::from_value(key.clone()).unwrap();
    // Exclude these sessions at enrollment, even before any transcript has been written.
    assert!(
        app.state::<AgentsState>()
            .chats
            .slot(&row_key.try_into().unwrap())
            .is_err()
    );
    let state = call(&app, "agent_chat_state", json!({"key":key})).unwrap();
    assert_eq!(state["available"], false);
    assert!(
        state["reason"]
            .as_str()
            .is_some_and(|reason| !reason.is_empty())
    );
    let error = call(
        &app,
        "agent_chat_open",
        json!({"key":key,"onEvent":"__CHANNEL__:14"}),
    )
    .unwrap_err();
    assert_eq!(error["code"], "not_allowed", "{error}");

    // Only the child adds RAW-ACK. Local PTY echo cannot satisfy this assertion.
    call(
        &app,
        "session_write",
        json!({"id":session,"data":"still interactive\r"}),
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut output = Vec::new();
    while !String::from_utf8_lossy(&output).contains("RAW-ACK:still interactive") {
        let chunk = received
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("the original raw child did not acknowledge input after Chat refused");
        output.extend(chunk);
    }
    call(&app, "session_close", json!({"id":session})).unwrap();
}
