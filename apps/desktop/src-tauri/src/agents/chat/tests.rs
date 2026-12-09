// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

mod eligibility;
mod restart;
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

fn wait_for_held(folder: &Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    while fs::read_to_string(folder.join("received-held")).unwrap_or_default() != "held\n" {
        assert!(
            std::time::Instant::now() < deadline,
            "peer must read the held input"
        );
        std::thread::yield_now();
    }
}

fn wait_for_pending_raw(mut requested: tokio::sync::watch::Receiver<bool>) {
    tauri::async_runtime::block_on(async {
        drop(
            tokio::time::timeout(Duration::from_secs(5), requested.wait_for(|yes| *yes))
                .await
                .expect("actor must receive Raw")
                .expect("Raw must keep the written turn alive"),
        );
    });
}

fn close_during_raw(
    app: &tauri::App<tauri::test::MockRuntime>,
    folder: &Path,
    key: &Value,
    generation: &Value,
    channels: &Value,
) {
    use crate::ipc_tests::call_from;
    let window = app.get_webview_window("main").unwrap();
    let agents = app.state::<AgentsState>();
    let id: AgentKeyView = serde_json::from_value(key.clone()).unwrap();
    let slot = agents.chats.slot(&id.try_into().unwrap()).unwrap();
    let mut back = channels.clone();
    back["key"] = key.clone();
    back["generation"] = generation.clone();
    std::thread::scope(|scope| {
        let input = scope.spawn(|| {
            call_from(
                &window,
                "agent_chat_send",
                json!({"key":key,"generation":generation,"text":"held"}),
            )
        });
        wait_for_held(folder);
        let (requested, queued) = tauri::async_runtime::block_on(async {
            let mut view = slot.view.lock().await;
            let peer = current(&mut view, generation.as_str().unwrap())
                .unwrap()
                .as_ref()
                .unwrap();
            (
                peer.raw_requested(),
                peer.send("queued behind held".to_owned(), None).unwrap(),
            )
        });
        let returning = scope.spawn(|| call_from(&window, "agent_chat_resume_raw", back));
        wait_for_pending_raw(requested);
        let (complete, closed) = std::sync::mpsc::channel();
        let window = &window;
        scope.spawn(move || {
            call_from(
                window,
                "agent_chat_close",
                json!({"key":key,"generation":"stale"}),
            )
            .unwrap();
            assert!(
                slot.live.has_changed().is_ok(),
                "stale Close retired the current chat"
            );
            let result = call_from(
                window,
                "agent_chat_close",
                json!({"key":key,"generation":generation}),
            );
            let _ = complete.send(result);
        });
        let close = closed.recv_timeout(Duration::from_secs(5));
        if close.is_err() {
            // Release a broken implementation so the scoped IPC calls can still join.
            fs::write(folder.join("release-replay"), []).unwrap();
        }
        let result = returning.join().unwrap();
        let sent = input.join().unwrap();
        close
            .expect("confirmed Close must finish while replay is withheld")
            .unwrap();
        assert!(result.is_err(), "a closed chat launched Raw");
        assert!(sent.is_err());
        assert!(tauri::async_runtime::block_on(queued).is_err());
    });
    assert!(!folder.join("release-replay").exists());
    assert_eq!(
        fs::read_to_string(folder.join("received-held")).unwrap(),
        "held\n"
    );
    assert_eq!(
        fs::read_to_string(folder.join("launches"))
            .unwrap()
            .lines()
            .count(),
        6
    );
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
import json,os,sys,pathlib,time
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
    if mode in ("held","queued behind held"):
        with open("received-held","a") as f: print(mode,file=f)
    if mode=="held":
        while not pathlib.Path("release-replay").exists(): time.sleep(0.01)
    if "review-note-marker-" in mode:
        seen=pathlib.Path("batch-wire")
        first=not seen.exists()
        with seen.open("a") as f: print(m["uuid"],file=f)
        if first and os.environ["TAUMINUS_CHAT_SENTINEL_CHILD"]=="resume": sys.exit(7)
        index=json.loads(pathlib.Path("fixture-index").read_text())
        transcript=pathlib.Path(os.environ["CLAUDE_CONFIG_DIR"])/"projects"/index["key"]/(sid+".jsonl")
        with transcript.open("a") as f:
            print(json.dumps(dict(type="user",sessionId=sid,cwd=os.getcwd(),uuid=m["uuid"],message=m["message"])),file=f)
        if first: sys.exit(8)
    if mode=="wrong session":
        emit({**m,"session_id":"unexpected","isReplay":True})
        continue
    with open("accepted-by-peer","a") as f: print(sid, len(mode.encode()), file=f)
    emit({**m,"uuid":m["uuid"] if mode!="wrong receipt" else "wrong","isReplay":True})
    if mode in ("hold accepted answer","held"):
        if mode=="hold accepted answer":
            while not pathlib.Path("release-answer").exists(): time.sleep(0.01)
        emit({"type":"assistant","session_id":sid,"message":{"role":"assistant","content":[{"type":"text","text":"final answer before raw"}]}})
        emit({"type":"result","subtype":"success","is_error":False,"session_id":sid})
        continue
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
        for scenario in [
            "new",
            "added",
            "resume",
            "skip",
            "unproven",
            "branch",
            "oversize",
            "idle-close",
        ] {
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
    let (tx, rx) = std::sync::mpsc::channel();
    let builder = tauri::test::mock_builder()
        .manage(Arc::new(Approval(allow.clone())) as Arc<dyn ChatTrust>)
        .channel_interceptor(move |_, id, _, body| {
            if id.0 == 12
                && let tauri::ipc::InvokeResponseBody::Raw(bytes) = body
            {
                let _ = stdout.send(bytes.clone());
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

    if scenario == "resume" {
        start["request"]["args"] = json!(["--resume", ORIGIN]);
    }
    let raw = call(&app, "agent_open_plain", start).unwrap();
    let old = raw["key"].clone();
    let acknowledge = |session: &Value, msg: &str| {
        call(
            &app,
            "session_write",
            json!({"id":session,"data":format!("{msg}\r")}),
        )
        .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(15);
        let mut output = Vec::new();
        while !String::from_utf8_lossy(&output).contains(&format!("RAW-ACK:{msg}")) {
            output.extend(
                raw_output
                    .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                    .unwrap_or_else(|error| {
                        panic!("original raw child must acknowledge {msg:?} in {scenario}: {error}")
                    }),
            );
        }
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
    let project_id = &added["added"]["id"];
    let save_note = |id: Option<&Value>, line: u32, body: &str| {
        call(&app,"git_diff_notes_save",json!({"note":{"id":id,"projectId":project_id,"path":"src/main.rs","side":"new","startLine":line,"endLine":line,"quoted":"line","body":body}})).unwrap()
    };
    let prepare_notes = || {
        call(
            &app,
            "git_diff_notes_prepare_send",
            json!({"projectId":project_id}),
        )
        .unwrap()
    };
    let consume_notes = |versions: &Value| {
        call(
            &app,
            "git_diff_notes_consume",
            json!({"projectId":project_id,"notes":versions}),
        )
        .unwrap()
    };
    let batch = |key: &Value, generation: &Value, versions: &Value, text: &Value| {
        call(
            &app,
            "agent_chat_send",
            json!({"key":key,"generation":generation,"text":text,"noteVersions":versions}),
        )
    };
    let check_batch = matches!(scenario.as_str(), "new" | "added" | "resume");
    let mut original = Value::Null;
    if check_batch {
        save_note(None, 1, "review-note-marker-A1");
        let b = save_note(None, 2, "review-note-marker-B1");
        original = prepare_notes();
        assert!(batch(&old, &first, &original["notes"], &original["payload"]).is_err());
        assert_eq!(
            fs::read_to_string(folder.join("batch-wire"))
                .unwrap()
                .lines()
                .count(),
            1
        );
        if scenario != "resume" {
            save_note(None, 3, "review-note-marker-C1");
            if scenario == "new" {
                save_note(Some(&b["id"]), 2, "review-note-marker-B2");
            }
        }
    } else {
        assert!(send(&old, &first, "exit before receipt").is_err());
    }
    let mut resume = channels.clone();
    resume["key"] = old.clone();
    resume["generation"] = first.clone();
    let replacement = call(&app, "agent_chat_resume_raw", resume).unwrap();
    assert_eq!(replacement["conversation"], raw["conversation"]);
    wait_launches(&folder, 3);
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
    let assistant_for = |generation: &Value| {
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let event = rx
                .recv_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
                .unwrap();
            if event["generation"] == *generation && event["kind"] == "assistant" {
                break event;
            }
        }
    };
    if check_batch {
        if scenario == "resume" {
            let mut reordered = original["notes"].as_array().unwrap().clone();
            reordered.reverse();
            assert!(
                batch(&new_key, &second, &json!(reordered), &original["payload"])
                    .unwrap()
                    .is_null()
            );
            assert!(assistant_for(&second)["text"].as_str().is_some());
            assert_eq!(consume_notes(&original["notes"]), 2);
        } else {
            assert!(
                batch(
                    &new_key,
                    &second,
                    &original["notes"],
                    &json!("wrong content for the same revisions")
                )
                .is_err()
            );
            assert!(
                batch(&new_key, &second, &original["notes"], &original["payload"])
                    .unwrap()
                    .is_null()
            );
            let changed = prepare_notes();
            let prior = batch(&new_key, &second, &changed["notes"], &changed["payload"]).unwrap();
            let earlier = original["notes"].as_array().unwrap();
            assert!(prior.as_array().is_some_and(
                |list| list.len() == 2 && earlier.iter().all(|version| list.contains(version))
            ));
            assert_eq!(
                fs::read_to_string(folder.join("batch-wire"))
                    .unwrap()
                    .lines()
                    .count(),
                1
            );
            assert_eq!(consume_notes(&prior), if scenario == "new" { 1 } else { 2 });
            let fresh = prepare_notes();
            let payload = fresh["payload"].as_str().unwrap();
            assert!(
                !payload.contains("review-note-marker-A1")
                    && !payload.contains("review-note-marker-B1")
            );
            assert!(payload.contains("review-note-marker-C1"));
            assert_eq!(payload.contains("review-note-marker-B2"), scenario == "new");
            assert!(
                batch(&new_key, &second, &fresh["notes"], &fresh["payload"])
                    .unwrap()
                    .is_null()
            );
            assert!(assistant_for(&second)["text"].as_str().is_some());
            assert_eq!(
                consume_notes(&fresh["notes"]),
                if scenario == "new" { 2 } else { 1 }
            );
        }
        let wire = fs::read_to_string(folder.join("batch-wire")).unwrap();
        let ids: Vec<_> = wire.lines().collect();
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0] == ids[1], scenario == "resume");
        let history = fs::read_to_string(&transcript).unwrap();
        let rows: Vec<Value> = history
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|r| {
                r["type"] == "user"
                    && r["sessionId"] == raw["conversation"]
                    && ids.contains(&r["uuid"].as_str().unwrap_or(""))
            })
            .collect();
        assert_eq!(rows.len(), if scenario == "resume" { 1 } else { 2 });
        for (marker, expected) in [
            ("A1", 1),
            ("B1", 1),
            ("B2", usize::from(scenario == "new")),
            ("C1", usize::from(scenario != "resume")),
        ] {
            assert_eq!(
                rows.iter()
                    .filter(|r| r["message"]["content"]
                        .as_str()
                        .unwrap()
                        .contains(&format!("review-note-marker-{marker}")))
                    .count(),
                expected
            );
        }
        assert!(prepare_notes().is_null());
    }
    if let Err(error) = send(&new_key, &second, "after stale close") {
        panic!(
            "second peer refused: {error}, events {:?}, launches {:?}, receipts {:?}",
            rx.try_iter().collect::<Vec<_>>(),
            fs::read_to_string(folder.join("launches")),
            fs::read_to_string(folder.join("accepted-by-peer"))
        );
    }
    assert!(assistant_for(&second)["text"].as_str().is_some());
    let hold_answer = scenario == "new";
    let mut requested = if hold_answer {
        let agents = app.state::<AgentsState>();
        let key: AgentKeyView = serde_json::from_value(new_key.clone()).unwrap();
        let slot = agents.chats.slot(&key.try_into().unwrap()).unwrap();
        Some(tauri::async_runtime::block_on(async {
            let mut view = slot.view.lock().await;
            current(&mut view, second.as_str().unwrap())
                .unwrap()
                .as_ref()
                .unwrap()
                .raw_requested()
        }))
    } else {
        None
    };
    send(
        &new_key,
        &second,
        if hold_answer {
            "hold accepted answer"
        } else {
            "replay then exit"
        },
    )
    .unwrap();
    let mut reopen = channels.clone();
    reopen["key"] = new_key.clone();
    reopen["generation"] = second.clone();
    let resumed = std::thread::scope(|scope| {
        if let Some(requested) = requested.take() {
            let folder = &folder;
            scope.spawn(move || {
                wait_for_pending_raw(requested);
                assert!(!folder.join("release-answer").exists());
                fs::write(folder.join("release-answer"), []).unwrap();
            });
        }
        call(&app, "agent_chat_resume_raw", reopen).unwrap_or_else(|err| {
            panic!(
                "second raw return failed in {scenario}: {err}; launches {:?}; receipts {:?}",
                fs::read_to_string(folder.join("launches")),
                fs::read_to_string(folder.join("accepted-by-peer"))
            )
        })
    });
    if hold_answer {
        let final_answer = assistant_for(&second);
        assert_eq!(final_answer["text"], "final answer before raw");
    }
    let fresh = resumed["key"].clone();
    wait_launches(&folder, 5);
    acknowledge(&resumed["session"], "again ready");
    let third = open(&fresh).unwrap()["generation"].clone();
    if scenario == "added" {
        close_during_raw(&app, &folder, &fresh, &third, &channels);
        return;
    }
    if scenario == "idle-close" {
        wait_launches(&folder, 6);
        call(
            &app,
            "agent_chat_close",
            json!({"key":fresh,"generation":third}),
        )
        .unwrap();
        assert!(send(&fresh, &third, "after close").is_err());
        assert_eq!(
            fs::read_to_string(folder.join("launches"))
                .unwrap()
                .lines()
                .count(),
            6
        );
        return;
    }
    let held = (scenario == "new").then(|| {
        let agents = app.state::<AgentsState>();
        let key: AgentKeyView = serde_json::from_value(fresh.clone()).unwrap();
        let slot = agents.chats.slot(&key.try_into().unwrap()).unwrap();
        tauri::async_runtime::block_on(async {
            let mut view = slot.view.lock().await;
            let peer = current(&mut view, third.as_str().unwrap())
                .unwrap()
                .as_ref()
                .unwrap();
            let receipt = peer.send("held".to_owned(), None).unwrap();
            wait_for_held(&folder);
            (
                receipt,
                peer.raw_requested(),
                peer.send("queued behind held".to_owned(), None).unwrap(),
            )
        })
    });
    if scenario == "oversize" {
        let history = fs::OpenOptions::new()
            .write(true)
            .open(&transcript)
            .unwrap();
        history.set_len(16 * 1024 * 1024 + 1).unwrap();
        let mut back = channels.clone();
        back["key"] = fresh.clone();
        back["generation"] = third.clone();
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
    let mut early = channels.clone();
    early["key"] = fresh.clone();
    early["generation"] = third.clone();
    let outcome = std::thread::scope(|scope| {
        if let Some((receipt, requested, queued)) = held {
            let folder = &folder;
            scope.spawn(move || {
                wait_for_pending_raw(requested);
                assert_eq!(
                    fs::read_to_string(folder.join("launches"))
                        .unwrap()
                        .lines()
                        .count(),
                    6
                );
                fs::write(folder.join("release-replay"), []).unwrap();
                assert!(
                    tauri::async_runtime::block_on(receipt)
                        .unwrap()
                        .unwrap()
                        .is_none()
                );
                assert!(tauri::async_runtime::block_on(queued).is_err());
            });
        }
        call(&app, "agent_chat_resume_raw", early.clone())
    });
    if let Err(error) = &outcome {
        panic!("Fast raw resume was not acknowledged: {error}");
    }
    assert!(call(&app, "agent_chat_resume_raw", early).is_err());
    if scenario == "new" {
        assert_eq!(assistant_for(&third)["text"], "final answer before raw");
        assert_eq!(
            fs::read_to_string(folder.join("received-held")).unwrap(),
            "held\n"
        );
    }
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
