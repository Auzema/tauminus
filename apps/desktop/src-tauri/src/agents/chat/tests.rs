// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs;
use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;
use crate::ipc_tests::{app_with_builder, call};
use serde_json::{Value, json};
use tauminus_app::preflight::InventoryStore;
use tauminus_domain::preflight::{CheckStatus, Discovery, HostInventory, ProbeResult, SignIn};
use tauri::Manager as _;

struct Approval(Arc<AtomicBool>);
impl ChatTrust for Approval {
    fn confirm(&self, folder: String) -> BoxFuture<'_, bool> {
        assert!(folder.ends_with("/project"));
        Box::pin(async { self.0.load(Ordering::SeqCst) })
    }
}

// The same foreground process waits in raw mode and starts the JSON peer in
// structured mode. The kernel lock catches any overlap in either direction.
fn fixture(root: &Path) -> PathBuf {
    let program = root.join("claude-fixture");
    let source = root.join("agent.c");
    fs::write(
        &source,
        r#"
#include <fcntl.h>
#include <stdlib.h>
#include <sys/file.h>
#include <stdio.h>
#include <unistd.h>
#include <string.h>
int main(int argc, char **argv) {
    if ((getenv("SSH_AUTH_SOCK") && *getenv("SSH_AUTH_SOCK")) || (getenv("SSH_AGENT_PID") && *getenv("SSH_AGENT_PID"))) return 94;
    if(argc==2 && !strcmp(argv[1],"--help")) {
        puts("--safe-mode --tools --strict-mcp-config --disable-slash-commands --permission-mode --permission-prompts --replay-user-messages --input-format --output-format --resume");
        return 0;
    }
    int fd=open("conversation.lock",O_CREAT|O_RDWR,0600);
    if(fd<0 || flock(fd,LOCK_EX|LOCK_NB)) return 91;
    int chat=0;
    FILE *log=fopen("launches","a");
    for(int i=1;i<argc;i++){fprintf(log,"[%s]",argv[i]);if(!strcmp(argv[i],"--print"))chat=1;}
    fprintf(log,"\n");fclose(log);
    if(chat){
        char *args[64]={"python3","peer.py"};
        if(argc>=62)return 90;
        for(int i=1;i<argc;i++)args[i+1]=argv[i];
        execvp(args[0],args);return 92;
    }
    if(access("exit-on-raw", F_OK)==0) return 0;
    puts("fixture ready");fflush(stdout);
    for(;;)pause();
}
"#,
    )
    .unwrap();
    assert!(
        Command::new("cc")
            .arg(&source)
            .arg("-o")
            .arg(&program)
            .status()
            .unwrap()
            .success()
    );
    program
}

fn wait_launches(folder: &Path, expected: usize) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while fs::read_to_string(folder.join("launches"))
        .unwrap_or_default()
        .lines()
        .count()
        < expected
    {
        assert!(
            std::time::Instant::now() < deadline,
            "fixture did not start writer {expected}"
        );
        std::thread::yield_now();
    }
}

const PEER: &str = r#"
import json,os,sys
def emit(obj): print(json.dumps(obj),flush=True)
sid=sys.argv[sys.argv.index("--resume")+1]
assert sys.argv[sys.argv.index("--tools")+1]==""
assert all(x in sys.argv for x in ("--safe-mode","--strict-mcp-config","--replay-user-messages"))
assert not os.environ.get("SSH_AUTH_SOCK")
init=json.loads(sys.stdin.readline())
emit({"type":"control_response","response":{"subtype":"success","request_id":init["request_id"]}})
for line in sys.stdin:
    m=json.loads(line)
    mode=m["message"]["content"]
    assert m["session_id"]==sid
    if mode=="exit before receipt": sys.exit(2)
    if mode=="held":
        open("received-held","w").close()
        import time; time.sleep(60)
    if mode=="wrong session":
        emit({**m,"session_id":"unexpected","isReplay":True})
        continue
    emit({**m,"uuid":m["uuid"] if mode!="wrong receipt" else "wrong","isReplay":True})
    if mode=="replay then fail":
        emit({"type":"result","subtype":"error_during_execution","is_error":True,"session_id":sid})
        continue
    if mode=="replay then exit": sys.exit(3)
    content=[{"type":"tool_use","name":"private tool output"}]+[{"type":"text","text":""},{"type":"text","text":"x"}]*1024+[{"type":"text","text":"!"}]
    emit({"type":"assistant","message":{"role":"assistant","content":content},"session_id":sid})
    emit({"type":"result","subtype":"success","is_error":False,"session_id":sid})
"#;

#[test]
fn actual_foreground_and_sdk_processes_handoff_the_same_project_and_conversation() {
    const CHILD: &str = "TAUMINUS_CHAT_SENTINEL_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let run = Command::new(std::env::current_exe().unwrap()).env(CHILD,"1")
            .env("SSH_AUTH_SOCK","fixture-ssh-agent-socket").env("SSH_AGENT_PID","fixture-agent-pid")
            .args(["--exact","agents::chat::tests::actual_foreground_and_sdk_processes_handoff_the_same_project_and_conversation","--nocapture"]).output().unwrap();
        assert!(
            run.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        return;
    }
    let allow = Arc::new(AtomicBool::new(false));
    let (tx, rx) = std::sync::mpsc::channel();
    let builder = tauri::test::mock_builder()
        .manage(Arc::new(Approval(allow.clone())) as Arc<dyn ChatTrust>)
        .channel_interceptor(move |_, id, _, body| {
            if id.0 == 14
                && let tauri::ipc::InvokeResponseBody::Json(text) = body
            {
                tx.send(serde_json::from_str::<Value>(text).unwrap())
                    .unwrap();
            }
            true
        });
    let mut root = PathBuf::new();
    let (app, _scratch) = app_with_builder(
        "native-chat-handoff",
        |config| root = config.parent().unwrap().to_owned(),
        builder,
    );
    let folder = root.join("project");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("peer.py"), PEER).unwrap();
    let executable = fixture(&root);
    let added = call(
        &app,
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
            group: "claude".into(),
            status: CheckStatus::Found,
            reason: None,
            checked_ms: 1,
            observed_ms: Some(1),
            data: vec![Discovery {
                name: "claude".into(),
                path: executable.to_str().unwrap().into(),
                version: Some("2.1.286".into()),
                signed_in: SignIn::Unknown,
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
    start["request"] = json!({"hostId":null,"cli":"claude-code","projectId":added["added"]["id"],"folder":folder,"args":[]});
    let raw = call(&app, "agent_open_plain", start).unwrap();
    let old = raw["key"].clone();
    assert_eq!(
        call(&app, "agent_chat_state", json!({"key":old})).unwrap()["available"],
        true
    );
    let open = |key: &Value| {
        call(
            &app,
            "agent_chat_open",
            json!({"key":key,"onEvent":"__CHANNEL__:14"}),
        )
    };
    assert_eq!(open(&old).unwrap_err()["code"], "cancelled");
    assert_eq!(
        call(&app, "agent_chat_state", json!({"key":old})).unwrap()["available"],
        true
    );
    allow.store(true, Ordering::SeqCst);
    let first = open(&old).unwrap()["generation"].clone();
    let send = |key: &Value, generation: &Value, text: &str| {
        call(
            &app,
            "agent_chat_send",
            json!({"key":key,"generation":generation,"text":text}),
        )
    };
    assert!(send(&old, &json!("stale"), "stale").is_err());
    send(&old, &first, "hello").unwrap();
    let event = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(
        event,
        json!({"generation":first,"kind":"assistant","text":format!("{}!", "x".repeat(1024))})
    );
    send(&old, &first, "replay then fail").unwrap();
    let failed_turn = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(failed_turn["kind"], "turnError");
    assert!(failed_turn["text"].as_str().unwrap().contains("accepted"));
    send(&old, &first, "ordinary follow-up after failed reply").unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap()["kind"],
        "assistant"
    );
    assert!(send(&old, &first, "exit before receipt").is_err());
    let mut resume = channels.clone();
    resume["key"] = old.clone();
    resume["generation"] = first.clone();
    let replacement = call(&app, "agent_chat_resume_raw", resume).unwrap();
    assert_eq!(replacement["conversation"], raw["conversation"]);
    wait_launches(&folder, 3);
    let new_key = replacement["key"].clone();
    let second = open(&new_key).unwrap()["generation"].clone();
    call(
        &app,
        "agent_chat_close",
        json!({"key":old,"generation":first}),
    )
    .unwrap();
    send(&new_key, &second, "after stale close").unwrap();
    send(&new_key, &second, "replay then exit").unwrap();
    let mut reopen = channels.clone();
    reopen["key"] = new_key.clone();
    reopen["generation"] = second;
    let fresh = call(&app, "agent_chat_resume_raw", reopen).unwrap()["key"].clone();
    wait_launches(&folder, 5);
    let third = open(&fresh).unwrap()["generation"].clone();
    let receipt = tauri::async_runtime::block_on(async {
        let agents = app.state::<AgentsState>();
        let key: AgentKeyView = serde_json::from_value(fresh.clone()).unwrap();
        let slot = agents.chats.slot(&key.try_into().unwrap()).unwrap();
        let mut view = slot.view.lock().await;
        current(&mut view, third.as_str().unwrap())
            .unwrap()
            .as_ref()
            .unwrap()
            .send("held".to_owned())
            .unwrap()
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !folder.join("received-held").exists() {
        assert!(std::time::Instant::now() < deadline);
        std::thread::yield_now();
    }
    fs::write(folder.join("exit-on-raw"), []).unwrap();
    let mut early = channels.clone();
    early["key"] = fresh.clone();
    early["generation"] = third.clone();
    let outcome = call(&app, "agent_chat_resume_raw", early.clone());
    if let Err(error) = &outcome {
        panic!("Fast raw resume was not acknowledged: {error}");
    }
    assert!(call(&app, "agent_chat_resume_raw", early).is_err());
    assert!(tauri::async_runtime::block_on(receipt).is_err());
    call(
        &app,
        "agent_chat_close",
        json!({"key":fresh,"generation":third}),
    )
    .unwrap();
    wait_launches(&folder, 7);
    let launches = fs::read_to_string(folder.join("launches")).unwrap();
    let lines: Vec<_> = launches.lines().collect();
    let id = raw["conversation"].as_str().unwrap();
    assert_eq!(lines.len(), 7, "{launches}");
    assert!(lines[0].ends_with(&format!("[--session-id][{id}]")));
    assert!(lines[1].contains(&format!("[--resume][{id}]")));
    assert_eq!(
        lines[2],
        format!("[--permission-mode][default][--resume][{id}]")
    );
    assert!(lines[3].contains(&format!("[--resume][{id}]")));
}
