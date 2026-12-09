// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

mod eligibility;
mod opencode;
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
    fn confirm(&self, folder: String, _: AgentCli) -> BoxFuture<'_, bool> {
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
#include <sys/wait.h>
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
    if(access("record.py",R_OK)==0) {
        int child=fork(), status=0;
        if(child==0){char pid[32];snprintf(pid,sizeof(pid),"%ld",(long)getppid());
            execlp("python3","python3","record.py",pid,argv[argc-1],(char*)0);_exit(93);}
        if(child<0 || waitpid(child,&status,0)<0 || status!=0)return 93;
    }
    if(access("record.py",R_OK)==0) {
        int current=open("fixture-active",O_RDWR|O_CREAT|O_TRUNC,0600);
        if(current<0 || dup2(current,194)<0 || write(194,argv[argc-1],strlen(argv[argc-1]))!=(ssize_t)strlen(argv[argc-1])) return 96;
        if(current!=194)close(current);
    }
    puts("fixture ready");fflush(stdout);
    char input[256]; while(fgets(input,sizeof input,stdin)){
        if(!strncmp(input,"/branch ",8)){
            char *id=input+8; size_t len=strcspn(id,"\r\n");
            if(len!=36 || ftruncate(194,0) || pwrite(194,id,len,0)!=(ssize_t)len) return 97;
        }
        printf("RAW-ACK:%s",input);fflush(stdout);
    }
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

const RECORD: &str = r#"
import json,os,re,sys,pathlib
pid=int(sys.argv[1]);sid=sys.argv[2];cwd=os.getcwd()
cfg=pathlib.Path(os.environ["CLAUDE_CONFIG_DIR"])
key=re.sub("[^a-zA-Z0-9]","-",cwd)
path=cfg/"projects"/key;path.mkdir(exist_ok=True,parents=True)
(cfg/"sessions").mkdir(exist_ok=True)
ticks=pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")",1)[1].split()[19]
record=str(pid)+".json"
(cfg/"sessions"/record).write_text(json.dumps(dict(pid=pid,procStart=ticks,cwd=cwd,kind="interactive",status="idle",sessionId=sid)))
with (path/(sid+".jsonl")).open("w") as f:
    for role in ["user","assistant"]:
        print(json.dumps(dict(type=role,sessionId=sid,cwd=cwd,message=dict(role=role,content="fixture history"))),file=f)
pathlib.Path("fixture-index").write_text(json.dumps(dict(record=record,key=key)))
"#;

fn maximum_notes() -> String {
    use tauminus_domain::diff_notes::{
        DiffNote, DiffNoteSide, MAX_NOTE_BYTES, MAX_NOTES_PER_PROJECT, format_notes_for_agent,
    };
    let notes: Vec<_> = (0..MAX_NOTES_PER_PROJECT)
        .map(|i| DiffNote {
            id: format!("note-{i}"),
            project_id: "project".into(),
            path: "\"".into(),
            side: DiffNoteSide::Old,
            start_line: u32::MAX - 1,
            end_line: u32::MAX,
            quoted: format!("{}\"", "\n".repeat(MAX_NOTE_BYTES - 3)),
            body: "\"".into(),
            created_ms: 1,
            revision: 1,
        })
        .collect();
    for note in &notes {
        note.validate().unwrap();
    }
    let rendered = format_notes_for_agent(&notes).unwrap();
    assert_eq!(
        serde_json::to_string(&rendered).unwrap().len() - 2,
        3_283_596
    );
    rendered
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
    with open("accepted-by-peer","a") as f: print(sid, len(mode.encode()), file=f)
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
        for scenario in ["new", "resume", "skip", "unproven"] {
            let private = std::env::temp_dir().join(format!(
                "chat-config-{}",
                tauminus_agents::runtime::plain_launch_token().unwrap()
            ));
            fs::create_dir(&private).unwrap();
            let run = Command::new(std::env::current_exe().unwrap()).env(CHILD,scenario).env("CLAUDE_CONFIG_DIR",&private).env("CLAUDE_CODE_SKIP_PROMPT_HISTORY",if scenario=="skip"{"1"}else{"0"})
            .env("SSH_AUTH_SOCK","fixture-ssh-agent-socket").env("SSH_AGENT_PID","fixture-agent-pid")
            .args(["--exact","agents::chat::tests::actual_foreground_and_sdk_processes_handoff_the_same_project_and_conversation","--nocapture"]).output().unwrap();
            fs::remove_dir_all(&private).unwrap();
            assert!(
                run.status.success(),
                "{}\n{}",
                String::from_utf8_lossy(&run.stdout),
                String::from_utf8_lossy(&run.stderr)
            );
        }
        return;
    }
    let scenario = std::env::var(CHILD).unwrap();
    let allow = Arc::new(AtomicBool::new(false));
    let (stdout, raw_output) = std::sync::mpsc::channel();
    let (exit, raw_exits) = std::sync::mpsc::channel();
    let (tx, rx) = std::sync::mpsc::channel();
    let builder = tauri::test::mock_builder()
        .manage(Arc::new(Approval(allow.clone())) as Arc<dyn ChatTrust>)
        .channel_interceptor(move |_, id, _, body| {
            if id.0 == 12
                && let tauri::ipc::InvokeResponseBody::Raw(bytes) = body
            {
                let _ = stdout.send(bytes.clone());
            }
            if id.0 == 13
                && let tauri::ipc::InvokeResponseBody::Json(text) = body
            {
                let _ = exit.send(text.clone());
            }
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
    fs::write(folder.join("record.py"), RECORD).unwrap();
    let original = fixture(&root);
    let executable = root.join("claude");
    std::os::unix::fs::symlink(&original, &executable).unwrap();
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
    const ORIGIN: &str = "aa123456-bbbb-4ccc-8ddd-eeeeeeeeeee1";
    const BRANCH: &str = "bb123456-bbbb-4ccc-8ddd-eeeeeeeeeee2";
    if scenario == "resume" {
        start["request"]["args"] = json!(["--resume", ORIGIN]);
    }
    let raw = call(&app, "agent_open_plain", start).unwrap();
    let old = raw["key"].clone();
    let mut ready_session = None;
    let mut acknowledge = |session: &Value, msg: &str| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let wait_for_line = |expected: &str| {
            let mut output = Vec::new();
            loop {
                let chunk = deadline
                    .checked_duration_since(std::time::Instant::now())
                    .ok_or(std::sync::mpsc::RecvTimeoutError::Timeout)
                    .and_then(|remaining| raw_output.recv_timeout(remaining))
                    .unwrap_or_else(|error| {
                        panic!(
                            "{scenario}: PTY {session} waiting for {expected:?}: {error}; \
                             received {:?}, exits so far {:?}, launches {:?}, index {}, active {:?}",
                            String::from_utf8_lossy(&output),
                            raw_exits.try_iter().collect::<Vec<_>>(),
                            fs::read_to_string(folder.join("launches")).ok(),
                            folder.join("fixture-index").is_file(),
                            fs::read_to_string(folder.join("fixture-active")).ok(),
                        )
                    });
                output.extend(chunk);
                if String::from_utf8_lossy(&output)
                    .split_inclusive('\n')
                    .any(|line| {
                        line.strip_suffix('\n')
                            .is_some_and(|line| line.trim_end_matches('\r') == expected)
                    })
                {
                    return;
                }
            }
        };
        if ready_session.as_ref() != Some(session) {
            wait_for_line("fixture ready");
            ready_session = Some(session.clone());
        }
        call(
            &app,
            "session_write",
            json!({"id":session,"data":format!("{msg}\r")}),
        )
        .unwrap_or_else(|error| panic!("{scenario}: PTY {session} rejected {msg:?}: {error}"));
        wait_for_line(&format!("RAW-ACK:{msg}"));
    };
    acknowledge(&raw["session"], "ready");
    if matches!(scenario.as_str(), "skip" | "unproven") {
        assert_eq!(
            call(&app, "agent_chat_state", json!({"key":old})).unwrap()["available"],
            false
        );
        assert!(
            call(
                &app,
                "agent_chat_open",
                json!({"key":old,"onEvent":"__CHANNEL__:14"})
            )
            .is_err()
        );
        acknowledge(&raw["session"], "proof refused");
        call(&app, "session_close", json!({"id":raw["session"]})).unwrap();
        return;
    }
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
    let config = PathBuf::from(std::env::var_os("CLAUDE_CONFIG_DIR").unwrap());
    let index: Value =
        serde_json::from_slice(&fs::read(folder.join("fixture-index")).unwrap()).unwrap();
    let record = config
        .join("sessions")
        .join(index["record"].as_str().unwrap());
    let transcript = config
        .join("projects")
        .join(index["key"].as_str().unwrap())
        .join(format!("{}.jsonl", raw["conversation"].as_str().unwrap()));
    let history = fs::read(&transcript).unwrap();
    fs::remove_file(&transcript).unwrap();
    assert!(open(&old).is_err());
    acknowledge(&raw["session"], "missing transcript");
    fs::write(&transcript, &history).unwrap();
    let original_record: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    for (key, value) in [
        ("pid", json!(1)),
        ("procStart", json!("0")),
        ("cwd", json!("/wrong")),
        ("status", json!("busy")),
    ] {
        let mut altered = original_record.clone();
        altered[key] = value;
        fs::write(&record, serde_json::to_vec(&altered).unwrap()).unwrap();
        assert!(open(&old).is_err());
        acknowledge(&raw["session"], key);
    }
    // The process changes branch before publishing its registry update. Both
    // old records are still valid and the real raw process must survive.
    acknowledge(&raw["session"], &format!("/branch {BRANCH}"));
    assert!(open(&old).is_err());
    acknowledge(&raw["session"], "stale active registration refused");
    let mut branched = original_record;
    branched["sessionId"] = json!(BRANCH);
    fs::write(&record, serde_json::to_vec(&branched).unwrap()).unwrap();
    let branch_file = transcript.with_file_name(format!("{BRANCH}.jsonl"));
    assert!(open(&old).is_err());
    acknowledge(&raw["session"], "branch pending");
    fs::write(
        &branch_file,
        String::from_utf8(history)
            .unwrap()
            .replace(raw["conversation"].as_str().unwrap(), BRANCH),
    )
    .unwrap();
    let opened = open(&old).unwrap();
    assert_eq!(opened["conversation"], BRANCH);
    let first = opened["generation"].clone();
    let other = root.join("replacement");
    fs::write(&other, "#!/bin/sh\ntouch replacement-started\nexit 95\n").unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    fs::set_permissions(&other, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_file(&executable).unwrap();
    std::os::unix::fs::symlink(other, &executable).unwrap();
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
    let max = maximum_notes();
    assert_eq!(max.len(), MAX_INPUT_BYTES);
    send(&old, &first, &max).unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap()["kind"],
        "assistant"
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
    assert_eq!(replacement["conversation"], BRANCH);
    let new_key = replacement["key"].clone();
    acknowledge(&replacement["session"], "resumed ready");
    let opened = open(&new_key).unwrap();
    assert_eq!(opened["conversation"], BRANCH);
    let second = opened["generation"].clone();
    call(
        &app,
        "agent_chat_close",
        json!({"key":old,"generation":first}),
    )
    .unwrap();
    if let Err(error) = send(&new_key, &second, "after stale close") {
        panic!(
            "second peer refused: {error}, events {:?}, launches {:?}, receipts {:?}",
            rx.try_iter().collect::<Vec<_>>(),
            fs::read_to_string(folder.join("launches")),
            fs::read_to_string(folder.join("accepted-by-peer"))
        );
    }
    send(&new_key, &second, "replay then exit").unwrap();
    let mut reopen = channels.clone();
    reopen["key"] = new_key.clone();
    reopen["generation"] = second;
    let resumed = call(&app, "agent_chat_resume_raw", reopen).unwrap();
    let fresh = resumed["key"].clone();
    acknowledge(&resumed["session"], "again ready");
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
    assert!(lines[0].ends_with(&format!(
        "[{}][{id}]",
        if scenario == "resume" {
            "--resume"
        } else {
            "--session-id"
        }
    )));
    let id = BRANCH;
    assert!(!folder.join("replacement-started").exists());
    assert!(lines[1].contains(&format!("[--resume][{id}]")));
    assert_eq!(
        lines[2],
        format!("[--permission-mode][default][--resume][{id}]")
    );
    assert!(lines[3].contains(&format!("[--resume][{id}]")));
}
