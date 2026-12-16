// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

mod eligibility;
mod handoff;
mod opencode;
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
const RAW_PEER: &str = r#"
#include <fcntl.h>
#include <termios.h>
#include <stdlib.h>
#include <sys/file.h>
#include <sys/ioctl.h>
#include <sys/wait.h>
#include <stdio.h>
#include <unistd.h>
#include <string.h>
#include <pango/pango.h>
#define INPUT_CAPACITY 16384
// Use the desktop text stack as an independent editor for the PTY witness.
static size_t previous_cursor(const char *input, size_t cursor) {
    if(!cursor)return 0;
    int index=g_utf8_strlen(input,cursor);
    PangoLogAttr attrs[INPUT_CAPACITY+1];
    pango_get_log_attrs(input,cursor,-1,NULL,attrs,index+1);
    do { index--; } while(index>0 && !attrs[index].is_cursor_position);
    return g_utf8_offset_to_pointer(input,index)-input;
}
// Measure the actual PTY text with Pango cursor stops and GLib cell widths.
// Include the glyph under the cursor: it can start a row with one cell unused.
static size_t row_start(const char *input, size_t n, size_t cursor, size_t width) {
    size_t row=cursor, end=cursor, columns=0;
    while(row && input[row-1]!='\n')row--;
    while(end<n && input[end]!='\n')end++;
    if(row==end)return row;
    PangoLogAttr attrs[INPUT_CAPACITY+1];
    int count=g_utf8_strlen(input+row,end-row);
    pango_get_log_attrs(input+row,end-row,-1,NULL,attrs,count+1);
    const char *p=input+row;
    for(int i=0;i<count && p<=input+cursor;){
        size_t at=p-input, cells=0;
        do {
            gunichar ch=g_utf8_get_char(p);
            if(!g_unichar_iszerowidth(ch))cells=MAX(cells,g_unichar_iswide(ch)?2u:1u);
            p=g_utf8_next_char(p);
            i++;
        } while(i<count && !attrs[i].is_cursor_position);
        if(columns+cells>width){row=at;columns=0;}
        columns+=cells;
    }
    return row;
}
static int raw_input(void) {
    struct termios term;
    if(tcgetattr(STDIN_FILENO,&term))return -1;
    cfmakeraw(&term);
    return tcsetattr(STDIN_FILENO,TCSANOW,&term);
}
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
    char input[INPUT_CAPACITY]; int multiline=0;
    for(;;){
        if(multiline){
            const char begin[]="\033[200~", end[]="\033[201~";
            size_t n=0, cursor=0, paste_start=0; int byte, in_paste=0;
            while((byte=getchar())!=EOF){
                if(!in_paste && (byte==127 || byte==8)){
                    size_t from=cursor;
                    if(from) {
                        from=previous_cursor(input,cursor);
                        memmove(input+from,input+cursor,n-cursor);
                        n-=cursor-from;
                        cursor=from;
                    }
                    continue;
                }
                if(!in_paste && byte=='\r'){
                    input[n]=0;
                    if(strspn(input," \n")==n || (n==3 && !memcmp(input,"\xef\xbb\xbf",3))){
                        FILE *idle=fopen("empty-enter-seen","wb");
                        if(!idle || fwrite(input,1,n,idle)!=n || fclose(idle))return 97;
                        cursor=n=0;
                        continue;
                    }
                    if(!cursor || input[cursor-1]!='\\')break;
                    input[cursor-1]='\n';
                    FILE *draft=fopen("continued-draft","wb");
                    if(!draft || fprintf(draft,"%zu\n",cursor)<0 ||
                       fwrite(input,1,n,draft)!=n || fclose(draft))return 97;
                    continue;
                }
                if(!in_paste && (byte==1 || byte==5 || byte==21)){
                    if(byte==5){
                        while(cursor<n && input[cursor]!='\n')cursor++;
                        continue;
                    }
                    struct winsize size;
                    if(ioctl(STDIN_FILENO,TIOCGWINSZ,&size) || size.ws_col<=4)return 98;
                    size_t start=row_start(input,n,cursor,size.ws_col-4);
                    if(byte==21){
                        memmove(input+start,input+cursor,n-cursor);
                        n-=cursor-start;
                    }
                    cursor=start;
                    continue;
                }
                if(n+1>=sizeof input)return 96;
                memmove(input+cursor+1,input+cursor,n-cursor);
                input[cursor++]=(char)byte;
                n++;
                size_t mark=sizeof begin-1;
                if(!in_paste && cursor>=3 && !memcmp(input+cursor-3,"\033[D",3)){
                    memmove(input+cursor-3,input+cursor,n-cursor);
                    cursor-=3;
                    n-=3;
                    cursor=previous_cursor(input,cursor);
                }else if(!in_paste && cursor>=mark && !memcmp(input+cursor-mark,begin,mark)){
                    paste_start=cursor-mark;
                    in_paste=1;
                }else if(in_paste && cursor>=paste_start+2*mark && !memcmp(input+cursor-mark,end,mark)){
                    FILE *wire=fopen("raw-pastes","ab");
                    size_t length=cursor-paste_start;
                    if(!wire || fwrite(input+paste_start,1,length,wire)!=length || fclose(wire))return 97;
                    memmove(input+paste_start,input+paste_start+mark,length-2*mark);
                    memmove(input+cursor-2*mark,input+cursor,n-cursor);
                    cursor-=2*mark;
                    n-=2*mark;
                    in_paste=0;
                }
            }
            if(byte==EOF)break;
            input[n]=0;
        }else if(!fgets(input,sizeof input,stdin))break;
        if(settings && sid && access("record.py",R_OK)==0){
            int child=fork(),status=0;
            if(child==0){char pid[32];snprintf(pid,sizeof(pid),"%ld",(long)getppid());
                execlp("python3","python3","record.py",pid,sid,settings,input,(char*)0);_exit(93);}
            if(child<0||waitpid(child,&status,0)<0||status!=0)return 93;
        }
        if(!strcmp(input,"enable multiline input\n")){
            if(raw_input())return 95;
            multiline=1;
        }
        if(access("capture-pastes", F_OK)==0){
            if(raw_input())return 95;
            FILE *received=fopen("raw-pastes","wb");
            if(!received)return 97;
            printf("RAW-ACK:%s",input);fflush(stdout);
            ssize_t n;
            while((n=read(STDIN_FILENO,input,sizeof input))>0){
                fwrite(input,1,n,received);fflush(received);
            }
            fclose(received);return 0;
        }
        printf("RAW-ACK:%s",input);fflush(stdout);
    }
}
"#;

fn fixture(root: &Path) -> PathBuf {
    let program = root.join("claude-fixture");
    let source = root.join("agent.c");
    fs::write(&source, RAW_PEER).unwrap();
    let pango = tauri::async_runtime::block_on(async {
        tokio::process::Command::new("pkg-config")
            .args(["--cflags", "--libs", "pango"])
            .kill_on_drop(true)
            .output()
            .await
            .unwrap()
    });
    assert!(pango.status.success());
    assert!(
        Command::new("cc")
            .arg(&source)
            .args(
                std::str::from_utf8(&pango.stdout)
                    .unwrap()
                    .split_whitespace()
            )
            .arg("-o")
            .arg(&program)
            .status()
            .unwrap()
            .success()
    );
    program
}

fn register_fixture_cli(app: &tauri::App<tauri::test::MockRuntime>, executable: &Path) {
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
                distro_id: None,
                signed_in: SignIn::Unknown,
                login: false,
                args: vec![],
                observed_ms: Some(1),
            }],
        }],
        ..HostInventory::default()
    };
    tauri::async_runtime::block_on(store.put(&HostRef::Local, &inventory, 1)).unwrap();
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

fn wait_for_pending_raw(mut requested: watch::Receiver<bool>) {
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
if not pathlib.Path("keep-registration").exists():
    (cfg/"sessions"/record).write_text(json.dumps(dict(pid=pid,procStart=ticks,cwd=cwd,kind="interactive",status="idle",sessionId=sid)))
else:
    sid="bcdbefbf-4144-497f-9104-7e31fc769e8f"
transcript=path/(sid+".jsonl");prompt=str(uuid.uuid4());uid=str(uuid.uuid4());reply="synthetic complete reply"
case=os.environ.get("TAUMINUS_CHAT_SENTINEL_CHILD")
def notify(e):
    cmd=json.loads(sys.argv[3])["hooks"][e["hook_event_name"]][0]["hooks"][0]["command"]
    subprocess.run(cmd,shell=True,check=True,input=json.dumps(e).encode())
def hold_stop():
    import select,time
    pathlib.Path("note-turn-pending").touch()
    deadline=time.monotonic()+15
    seen=b""
    while not seen.endswith(b"NOTE-READ-BARRIER"):
        ready,_,_=select.select([0],[],[],max(0,deadline-time.monotonic()))
        if not ready: raise TimeoutError("waiting for read barrier")
        chunk=os.read(0,4096)
        if not chunk: raise EOFError("lost original pane")
        seen+=chunk
    pathlib.Path("pending-pane.tmp").write_bytes(seen)
    pathlib.Path("pending-pane.tmp").rename("pending-pane")
    while not pathlib.Path("release-note-stop").exists():
        if time.monotonic()>=deadline: raise TimeoutError("waiting for note check")
        time.sleep(.01)
wrapped_prompt={
    "wrapped-ctrl-u-overlap":"x"*116,
    "wrapped-ctrl-e-overlap":"x"*115+"\\q",
    "wrapped-ctrl-e-utf8-overlap":"x"*115+"\\é",
    "wrapped-ctrl-a-e-utf8-overlap":"x"*115+"\\é",
    "wrapped-ctrl-a-left-e-utf8-overlap":"x"*115+"\\é",
}.get(case)
# The CLI reports the start of each submitted prompt before running its turn.
# The held turn's start has no prompt id, so its late Stop matches no start.
start=dict(hook_event_name="UserPromptSubmit",session_id=sid,prompt_id=prompt,cwd=cwd,transcript_path=str(transcript),prompt=body)
if body==wrapped_prompt: del start["prompt_id"]
notify(start)
if wrapped_prompt is not None and body=="wait for note check":
    held=json.loads(pathlib.Path("held-stop.json").read_text())
    notify(held)
    notify(held)
    hold_stop()
with transcript.open("a") as f:
    print(json.dumps(dict(type="user",cwd=cwd,sessionId=sid,promptId=prompt,uuid=uid,message=dict(role="user",content=body))),file=f)
    print(json.dumps(dict(type="assistant",cwd=cwd,sessionId=sid,parentUuid=uid,uuid=str(uuid.uuid4()),message=dict(role="assistant",stop_reason="end_turn",content=[dict(type="text",text=reply)]))),file=f)
pathlib.Path("fixture-index").write_text(json.dumps(dict(record=record,key=key)))
if os.environ.get("TAUMINUS_CHAT_SENTINEL_CHILD")!="unproven" and not pathlib.Path("missing-stop").exists():
    event=dict(hook_event_name="Stop",session_id=sid,prompt_id=prompt,cwd=cwd,transcript_path=str(transcript),last_assistant_message=reply)
    if body=="hold first Stop" or body==wrapped_prompt:
        pathlib.Path("held-stop.json").write_text(json.dumps(event))
    elif body=="release overlapping Stops":
        held=json.loads(pathlib.Path("held-stop.json").read_text())
        if case=="overlap-mismatch": event["transcript_path"]+=".other"
        # Deliver the second Stop first. Replaying it cannot settle the missing first Stop.
        notify(event)
        notify(event)
        if case!="overlap-missing": notify(held)
    else:
        if case in ("wrapped-ctrl-u-utf8","wrapped-ctrl-u-utf8-mixed") and body.startswith("界"):
            assert sys.argv[4]=="界"*58
            hold_stop()
        elif (case,body) in (("notes-pending-stop","wait for note check"),("notes-split-paste","scratch\rx")):
            hold_stop()
        notify(event)
        # Switch the same receiver after A's Stop, before the PTY acknowledges it.
        # B has no submitted prompt or Stop of its own.
        if case=="first-changed" and body=="finish in A":
            selected=pathlib.Path("select-conversation").read_text()
            registration=cfg/"sessions"/record
            current=json.loads(registration.read_text())
            assert current["pid"]==pid and current["sessionId"]==sid!=selected
            (path/(selected+".jsonl")).touch()
            current["sessionId"]=selected
            registration.write_text(json.dumps(current))
        if case and (case.startswith(("escaped-enter","idle-ctrl-")) or
                     case in ("idle-empty-enter","idle-feff-enter","notes-split-paste","wrapped-ctrl-u-utf8","wrapped-ctrl-u-utf8-mixed")):
            with open("stopped-prompts","a") as f: print(json.dumps(body),file=f)
        if body=="ready" and case in ("replay-stop","conflicting-replay"):
            if case=="conflicting-replay": event["last_assistant_message"]="different reply"
            notify(event)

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
    if mode=="grow saved transcript":
        index=json.loads(pathlib.Path("fixture-index").read_text())
        transcript=pathlib.Path(os.environ["CLAUDE_CONFIG_DIR"])/"projects"/index["key"]/(sid+".jsonl")
        with transcript.open("a") as f: print(json.dumps(dict(type="progress",padding="x"*32768)),file=f)
    if "review-note-marker-" in mode:
        seen=pathlib.Path("batch-wire")
        first=not seen.exists()
        with seen.open("a") as f: print(m["uuid"],file=f)
        if first and os.environ["TAUMINUS_CHAT_SENTINEL_CHILD"]=="resume": sys.exit(7)
        index=json.loads(pathlib.Path("fixture-index").read_text())
        transcript=pathlib.Path(os.environ["CLAUDE_CONFIG_DIR"])/"projects"/index["key"]/(sid+".jsonl")
        with transcript.open("a") as f:
            print(json.dumps(dict(type="user",sessionId=sid,cwd=os.getcwd(),uuid=m["uuid"],message=m["message"])),file=f)
        if first and os.environ["TAUMINUS_CHAT_SENTINEL_CHILD"] not in ("large-history","large-history-replaced","fresh-raw","stale-preview","missing-stop","cold-seed","overlap-complete","overlap-missing","overlap-mismatch"): sys.exit(8)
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
    run_handoff_scenarios(&[
        "new",
        "added",
        "resume",
        "skip",
        "unproven",
        "branch",
        "oversize",
        "idle-close",
        "large-history",
        "large-history-replaced",
        "fresh-raw",
        "stale-preview",
        "first-stale",
        "first-current",
        "first-changed",
        "first-queued-busy",
        "first-queued-changed",
        "first-queued-chat",
        "multiline-raw",
        "escaped-enter",
        "escaped-enter-backspace",
        "escaped-enter-paste",
        "escaped-enter-left",
        "escaped-enter-utf8-backspace",
        "escaped-enter-grapheme-left",
        "escaped-enter-ctrl-e",
        "escaped-enter-wrapped-ctrl-e",
        "escaped-enter-wrapped-ctrl-e-utf8",
        "escaped-enter-wrapped-ctrl-a-e-utf8",
        "escaped-enter-wrapped-ctrl-a-left-e-utf8",
        "idle-empty-enter",
        "idle-feff-enter",
        "idle-ctrl-u",
        "idle-ctrl-u-paste",
        "idle-ctrl-u-exact",
        "idle-ctrl-u-wide",
        "idle-ctrl-u-utf8",
        "idle-ctrl-u-utf8-mixed",
        "idle-ctrl-u-utf8-ambiguous",
        "idle-ctrl-u-utf8-accents",
        "idle-ctrl-u-utf8-retyped",
        "idle-ctrl-u-utf8-erased",
        "idle-ctrl-u-utf8-prefix",
        "idle-ctrl-u-utf8-straddle",
        "idle-ctrl-u-utf8-long",
        "idle-ctrl-u-utf8-long-erased",
        "idle-ctrl-u-utf8-long-erased-bs",
        "idle-ctrl-u-utf8-guess",
        "wrapped-ctrl-u-utf8",
        "wrapped-ctrl-u-utf8-mixed",
        "wrapped-ctrl-u-overlap",
        "wrapped-ctrl-e-overlap",
        "wrapped-ctrl-e-utf8-overlap",
        "wrapped-ctrl-a-e-utf8-overlap",
        "wrapped-ctrl-a-left-e-utf8-overlap",
        "idle-ctrl-u-at-limit",
        "idle-ctrl-u-clipped",
        "idle-ctrl-u-second-line",
        "idle-ctrl-u-second-line-home",
        "idle-ctrl-a",
        "idle-ctrl-a-refused",
        "raw-note-size",
        "notes-pending-stop",
        "notes-split-paste",
        "escaped-enter-cap-below",
        "escaped-enter-cap-above",
        "replay-stop",
        "conflicting-replay",
        "overlap-complete",
        "overlap-missing",
        "overlap-mismatch",
        "missing-stop",
        "cold-seed",
        "cold-read",
    ]);
}

fn run_handoff_scenarios(scenarios: &[&str]) {
    const CHILD: &str = "TAUMINUS_CHAT_SENTINEL_CHILD";
    const TEST: &str = concat!(
        "agents::chat::tests::",
        "actual_foreground_and_sdk_processes_handoff_the_same_project_and_conversation"
    );

    if let Ok(scenario) = std::env::var(CHILD) {
        handoff::run(&scenario);
        return;
    }
    let restart = tempfile::tempdir().unwrap();
    for &scenario in scenarios {
        let private = tempfile::tempdir().unwrap();
        let config = if scenario.starts_with("cold-") {
            restart.path()
        } else {
            private.path()
        };
        let run = tauri::async_runtime::block_on(async {
            let mut child = tokio::process::Command::new(std::env::current_exe().unwrap());
            child
                .env(CHILD, scenario)
                .env("CLAUDE_CONFIG_DIR", config)
                .env(
                    "CLAUDE_CODE_SKIP_PROMPT_HISTORY",
                    if scenario == "skip" { "1" } else { "0" },
                )
                .env("SSH_AUTH_SOCK", "fixture-ssh-agent-socket")
                .env("SSH_AGENT_PID", "fixture-agent-pid")
                .args(["--exact", TEST, "--nocapture"]);
            child.output().await.unwrap()
        });
        assert!(
            run.status.success(),
            "{scenario}: {}\n{}",
            String::from_utf8_lossy(&run.stdout),
            String::from_utf8_lossy(&run.stderr)
        );
        assert!(
            String::from_utf8_lossy(&run.stdout).contains("1 passed; 0 failed"),
            "child did not run {TEST} for {scenario}"
        );
    }
}
