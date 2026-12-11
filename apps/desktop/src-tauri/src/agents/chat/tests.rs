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

#[expect(
    clippy::disallowed_methods,
    reason = "the synchronous fixture captures both output streams until the child exits"
)]
fn fixture_output(command: &mut Command) -> std::process::Output {
    command.output().unwrap()
}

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
    const char *sid=NULL,*settings=NULL;
    for(int i=1;i+1<argc;i++){
        if(!strcmp(argv[i],"--session-id")||!strcmp(argv[i],"--resume"))sid=argv[i+1];
        if(!strcmp(argv[i],"--settings"))settings=argv[i+1];
    }
    puts("fixture ready");fflush(stdout);
    char input[256]; while(fgets(input,sizeof input,stdin)){
        if(settings && sid && access("record.py",R_OK)==0){
            int child=fork(),status=0;
            if(child==0){char pid[32];snprintf(pid,sizeof(pid),"%ld",(long)getppid());
                execlp("python3","python3","record.py",pid,sid,settings,input,(char*)0);_exit(93);}
            if(child<0||waitpid(child,&status,0)<0||status!=0)return 93;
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
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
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
import json,os,re,sys,pathlib,subprocess,uuid
pid=int(sys.argv[1]);sid=sys.argv[2];cwd=os.getcwd();body=sys.argv[4].strip()
cfg=pathlib.Path(os.environ["CLAUDE_CONFIG_DIR"]);key=re.sub("[^a-zA-Z0-9]","-",cwd)
path=cfg/"projects"/key;path.mkdir(exist_ok=True,parents=True);(cfg/"sessions").mkdir(exist_ok=True)
ticks=pathlib.Path(f"/proc/{pid}/stat").read_text().rsplit(")",1)[1].split()[19]
record=str(pid)+".json"
(cfg/"sessions"/record).write_text(json.dumps(dict(pid=pid,procStart=ticks,cwd=cwd,kind="interactive",status="idle",sessionId=sid)))
transcript=path/(sid+".jsonl");prompt=str(uuid.uuid4());uid=str(uuid.uuid4());reply="synthetic complete reply"
with transcript.open("a") as f:
    print(json.dumps(dict(type="user",cwd=cwd,sessionId=sid,promptId=prompt,uuid=uid,message=dict(role="user",content=body))),file=f)
    print(json.dumps(dict(type="assistant",cwd=cwd,sessionId=sid,parentUuid=uid,uuid=str(uuid.uuid4()),message=dict(role="assistant",stop_reason="end_turn",content=[dict(type="text",text=reply)]))),file=f)
pathlib.Path("fixture-index").write_text(json.dumps(dict(record=record,key=key)))
if os.environ.get("TAUMINUS_CHAT_SENTINEL_CHILD")!="unproven":
    cmd=json.loads(sys.argv[3])["hooks"]["Stop"][0]["hooks"][0]["command"]
    subprocess.run(cmd,shell=True,check=True,input=json.dumps(dict(hook_event_name="Stop",session_id=sid,prompt_id=prompt,cwd=cwd,transcript_path=str(transcript),last_assistant_message=reply)).encode())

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
import json,os,sys,time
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
    if mode=="wrong session":
        emit({**m,"session_id":"unexpected","isReplay":True})
        continue
    with open("accepted-by-peer","a") as f: print(sid, len(mode.encode()), file=f)
    emit({**m,"uuid":m["uuid"] if mode!="wrong receipt" else "wrong","isReplay":True})
    while os.path.exists("hold-answer"): time.sleep(0.01)
    if mode=="replay then fail":
        emit({"type":"result","subtype":"error_during_execution","is_error":True,"session_id":sid})
        continue
    if mode=="replay then exit": sys.exit(3)
    content=[{"type":"tool_use","name":"private tool output"}]+[{"type":"text","text":""},{"type":"text","text":"x"}]*1024+[{"type":"text","text":"!"}]
    emit({"type":"assistant","message":{"role":"assistant","content":content},"session_id":sid})
    while os.path.exists("hold-result"): time.sleep(0.01)
    emit({"type":"result","subtype":"success","is_error":False,"session_id":sid})
"#;

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one IPC scenario follows the original foreground and SDK processes through handoff and recovery"
)]
fn actual_foreground_and_sdk_processes_handoff_the_same_project_and_conversation() {
    use std::os::unix::fs::PermissionsExt as _;
    const ORIGIN: &str = "aa123456-bbbb-4ccc-8ddd-eeeeeeeeeee1";
    const CHILD: &str = "TAUMINUS_CHAT_SENTINEL_CHILD";
    if std::env::var_os(CHILD).is_none() {
        for scenario in ["new", "resume", "skip", "unproven", "branch", "oversize"] {
            let private = std::env::temp_dir().join(format!(
                "chat-config-{}",
                tauminus_agents::runtime::plain_launch_token().unwrap()
            ));
            fs::create_dir(&private).unwrap();
            let run = fixture_output(Command::new(std::env::current_exe().unwrap()).env(CHILD,scenario).env("CLAUDE_CONFIG_DIR",&private).env("CLAUDE_CODE_SKIP_PROMPT_HISTORY",if scenario=="skip"{"1"}else{"0"})
            .env("SSH_AUTH_SOCK","fixture-ssh-agent-socket").env("SSH_AGENT_PID","fixture-agent-pid")
            .args(["--exact","agents::chat::tests::actual_foreground_and_sdk_processes_handoff_the_same_project_and_conversation","--nocapture"]));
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
    start["request"] = json!({"hostId":null,"cli":"claude-code","projectId":added["added"]["id"],"folder":folder,"args":[]});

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
                             received {:?}, exits so far {:?}, launches {:?}, index {}",
                            String::from_utf8_lossy(&output),
                            raw_exits.try_iter().collect::<Vec<_>>(),
                            fs::read_to_string(folder.join("launches")).ok(),
                            folder.join("fixture-index").is_file(),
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
    if scenario == "skip" {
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
    if scenario == "unproven" {
        assert_eq!(open(&old).unwrap_err()["code"], "not_allowed");
        acknowledge(&raw["session"], "still usable without a stop receipt");
        call(&app, "session_close", json!({"id":raw["session"]})).unwrap();
        return;
    }
    assert_eq!(open(&old).unwrap_err()["code"], "cancelled");
    assert_eq!(
        call(&app, "agent_chat_state", json!({"key":old})).unwrap()["available"],
        true
    );
    allow.store(true, Ordering::SeqCst);
    if scenario == "unproven" || scenario == "branch" {
        if scenario == "branch" {
            acknowledge(&raw["session"], "/branch synthetic");
        }
        assert!(open(&old).is_err());
        acknowledge(&raw["session"], "still usable");
        call(&app, "session_close", json!({"id":raw["session"]})).unwrap();
        return;
    }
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
    }
    fs::write(&record, serde_json::to_vec(&original_record).unwrap()).unwrap();
    acknowledge(&raw["session"], "Xin ch\u{00e0}o Vi\u{1ec7}t Nam");
    let opened = open(&old).unwrap();
    assert_eq!(opened["conversation"], raw["conversation"]);
    let first = opened["generation"].clone();
    let other = root.join("replacement");
    fs::write(&other, "#!/bin/sh\ntouch replacement-started\nexit 95\n").unwrap();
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
    let wait_idle = |key: &Value| {
        let key: AgentKeyView = serde_json::from_value(key.clone()).unwrap();
        let slot = app
            .state::<AgentsState>()
            .chats
            .slot(&key.try_into().unwrap())
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while tauri::async_runtime::block_on(async {
            matches!(&*slot.view.lock().await, View::Chat { peer: Some(peer), .. } if peer.busy())
        }) {
            assert!(
                std::time::Instant::now() < deadline,
                "Claude turn stayed busy"
            );
            #[expect(
                clippy::disallowed_methods,
                reason = "polling on the synchronous IPC test thread"
            )]
            std::thread::sleep(Duration::from_millis(2));
        }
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
    wait_idle(&old);
    send(&old, &first, &max).unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap()["kind"],
        "assistant"
    );
    wait_idle(&old);
    send(&old, &first, "replay then fail").unwrap();
    let failed_turn = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(failed_turn["kind"], "turnError");
    assert!(failed_turn["text"].as_str().unwrap().contains("accepted"));
    send(&old, &first, "ordinary follow-up after failed reply").unwrap();
    assert_eq!(
        rx.recv_timeout(Duration::from_secs(5)).unwrap()["kind"],
        "assistant"
    );
    wait_idle(&old);
    assert!(send(&old, &first, "exit before receipt").is_err());
    wait_idle(&old);
    let mut resume = channels.clone();
    resume["key"] = old.clone();
    resume["generation"] = first.clone();
    let replacement = call(&app, "agent_chat_resume_raw", resume).unwrap();
    assert_eq!(replacement["conversation"], raw["conversation"]);
    let new_key = replacement["key"].clone();
    acknowledge(&replacement["session"], "resumed ready");
    let opened = open(&new_key).unwrap();
    assert_eq!(opened["conversation"], raw["conversation"]);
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
    wait_idle(&new_key);
    send(&new_key, &second, "replay then exit").unwrap();
    wait_idle(&new_key);
    let mut reopen = channels.clone();
    reopen["key"] = new_key.clone();
    reopen["generation"] = second;
    let resumed = call(&app, "agent_chat_resume_raw", reopen).unwrap_or_else(|err| {
        panic!(
            "second raw return failed in {scenario}: {err}; launches {:?}; receipts {:?}",
            fs::read_to_string(folder.join("launches")),
            fs::read_to_string(folder.join("accepted-by-peer"))
        )
    });
    let fresh = resumed["key"].clone();
    acknowledge(&resumed["session"], "again ready");
    let third = open(&fresh).unwrap()["generation"].clone();
    let project = &added["added"]["id"];
    call(
        &app,
        "git_diff_notes_save",
        json!({"note":{"id":null,"projectId":project,"path":"review.md","side":"new",
            "startLine":1,"endLine":1,"quoted":"","body":"Review the delayed answer."}}),
    )
    .unwrap();
    let notes = call(
        &app,
        "git_diff_notes_prepare_send",
        json!({"projectId":project}),
    )
    .unwrap();
    fs::write(folder.join("hold-answer"), []).unwrap();
    fs::write(folder.join("hold-result"), []).unwrap();
    send(&fresh, &third, notes["payload"].as_str().unwrap()).unwrap();
    assert_eq!(
        call(
            &app,
            "git_diff_notes_consume",
            json!({"projectId":project,"notes":notes["notes"]})
        ),
        Ok(json!(1))
    );
    let mut back = channels.clone();
    back["key"] = fresh.clone();
    back["generation"] = third.clone();
    let refused = call(&app, "agent_chat_resume_raw", back.clone()).unwrap_err();
    assert_eq!(refused["code"], "not_allowed");
    assert_eq!(
        refused["message"],
        "Wait for the current reply before returning to the CLI."
    );
    assert_eq!(
        send(&fresh, &third, "overlapping turn").unwrap_err()["code"],
        "not_allowed"
    );
    fs::remove_file(folder.join("hold-answer")).unwrap();
    let reply = std::iter::from_fn(|| rx.recv_timeout(Duration::from_secs(5)).ok())
        .find(|event| event["generation"] == third)
        .expect("the acknowledged Claude turn lost its reply");
    assert_eq!(
        reply,
        json!({"generation":third,"kind":"assistant","text":format!("{}!", "x".repeat(1024))})
    );
    assert_eq!(
        call(&app, "agent_chat_resume_raw", back.clone()).unwrap_err(),
        refused
    );
    fs::remove_file(folder.join("hold-result")).unwrap();
    wait_idle(&fresh);
    if scenario == "oversize" {
        let history = fs::OpenOptions::new()
            .write(true)
            .open(&transcript)
            .unwrap();
        history.set_len(16 * 1024 * 1024 + 1).unwrap();
        let raw_only = call(&app, "agent_chat_resume_raw", back).unwrap();
        acknowledge(&raw_only["session"], "raw after oversized chat history");
        assert_eq!(
            call(&app, "agent_chat_state", json!({"key":raw_only["key"]})).unwrap()["available"],
            false
        );
        assert!(open(&raw_only["key"]).is_err());
        call(&app, "session_close", json!({"id":raw_only["session"]})).unwrap();
        return;
    }
    fs::write(folder.join("exit-on-raw"), []).unwrap();
    let outcome = call(&app, "agent_chat_resume_raw", back.clone());
    if let Err(error) = &outcome {
        panic!("Fast raw resume was not acknowledged: {error}");
    }
    assert!(call(&app, "agent_chat_resume_raw", back).is_err());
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
    assert!(lines[0].contains(&format!(
        "[{}][{id}]",
        if scenario == "resume" {
            "--resume"
        } else {
            "--session-id"
        }
    )));

    assert!(!folder.join("replacement-started").exists());
    assert!(lines[1].contains(&format!("[--resume][{id}]")));
    assert!(lines[2].starts_with(&format!(
        "[--permission-mode][default][--resume][{id}][--settings]"
    )));
    assert!(lines[3].contains(&format!("[--resume][{id}]")));
}
