// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The helper binary end to end: a broker driven over its stdin and stdout
//! as the desktop drives it, and checks run as a hook runs them.

#![cfg(unix)]
#![expect(
    clippy::disallowed_methods,
    reason = "the tests run the helper as a child process and wait on it"
)]
#![allow(
    clippy::assert_is_empty,
    reason = "assert_eq! on bytes needs a typed empty slice; is_empty reads better"
)]

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use nix::fcntl::{Flock, FlockArg};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tauminus_agents::launch::{LaunchPlan, LaunchRequest, plan_guarded_claude};
use tauminus_app::ports::FoundAgent;
use tauminus_domain::OsFamily;
use tauminus_domain::agent_launch::{AgentCli, AgentMode, LaunchToken};

const HELPER: &str = env!("CARGO_BIN_EXE_tauminus-guard");
const STEM: &str = "0011223344556677-8899aabbccddeeff";
const FLAGGED: &str = "rm -rf /srv/app";
const CLEAN: &str = "git status";

#[path = "guard/codex.rs"]
mod codex;
#[path = "guard/codex_fixture.rs"]
mod codex_fixture;

#[test]
fn codex_mode_fails_closed_without_agent_identity() {
    let result = Command::new(HELPER)
        .args([
            "codex",
            "--socket",
            "/missing.sock",
            "--spool",
            "/missing.jsonl",
            "--codex",
            "/missing-codex",
        ])
        .env_clear()
        .output()
        .unwrap();
    assert_eq!(result.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&result.stderr).starts_with("no-agent:"));
}

fn key(n: usize) -> String {
    format!("{n:032x}")
}

/// A private folder under /tmp, short enough for a socket path.
struct Dir(PathBuf);

impl Dir {
    fn new() -> Self {
        let mut bytes = [0_u8; 8];
        fs::File::open("/dev/urandom")
            .unwrap()
            .read_exact(&mut bytes)
            .unwrap();
        let name = u64::from_be_bytes(bytes);
        let path = PathBuf::from(format!("/tmp/tgi-{name:016x}"));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn ack(call: &Value, status: &str) -> Value {
    json!({"type":"call-ack","id":call["id"],"revision":call["revision"],"outcome":call["outcome"],"status":status})
}

fn frame(value: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(value).unwrap();
    let mut bytes = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
    bytes.extend(body);
    bytes
}

fn read_frame(reader: &mut impl Read) -> Option<Value> {
    let mut prefix = [0_u8; 4];
    reader.read_exact(&mut prefix).ok()?;
    let mut body = vec![0_u8; u32::from_be_bytes(prefix) as usize];
    reader.read_exact(&mut body).ok()?;
    serde_json::from_slice(&body).ok()
}

/// A broker process and the desktop's end of its channel.
struct Broker {
    dir: Dir,
    child: Child,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    frames: Receiver<Value>,
    socket: PathBuf,
    spool: PathBuf,
    home: PathBuf,
    beating: Arc<Mutex<bool>>,
    /// While set, the desktop's end stops reading the broker's stdout after
    /// the frame it is reading.
    paused: Arc<AtomicBool>,
    auto_record: Arc<AtomicBool>,
}

impl Broker {
    /// Starts a broker, says hello, waits for `bound`, sends policy
    /// revision 1 and registers agents 1 to `agents`.
    fn start(agents: usize) -> Self {
        let dir = Dir::new();
        let home = dir.0.join("home");
        fs::create_dir(&home).unwrap();
        let socket = dir.0.join(format!("run/tauminus/guard/{STEM}.sock"));
        let mut child = Command::new(HELPER)
            .args(["broker", "--socket"])
            .arg(&socket)
            .env_clear()
            .env("HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let stdin = Arc::new(Mutex::new(child.stdin.take()));
        let writer = Arc::clone(&stdin);
        let auto_record = Arc::new(AtomicBool::new(true));
        let acknowledge = Arc::clone(&auto_record);
        let mut stdout = child.stdout.take().unwrap();
        let (send, frames) = mpsc::channel();
        let paused = Arc::new(AtomicBool::new(false));
        let reader_paused = Arc::clone(&paused);
        thread::spawn(move || {
            loop {
                while reader_paused.load(Ordering::Acquire) {
                    thread::sleep(Duration::from_millis(5));
                }
                let Some(value) = read_frame(&mut stdout) else {
                    return;
                };
                if value["type"] == "call"
                    && acknowledge.load(Ordering::Acquire)
                    && let Some(input) = writer.lock().unwrap().as_mut()
                {
                    input.write_all(&frame(&ack(&value, "recorded"))).unwrap();
                }
                if send.send(value).is_err() {
                    return;
                }
            }
        });
        let spool = home.join(format!(".local/state/tauminus/guard-spool/{STEM}.jsonl"));
        let broker = Self {
            dir,
            child,
            stdin,
            frames,
            socket,
            spool,
            home,
            beating: Arc::new(Mutex::new(false)),
            paused,
            auto_record,
        };
        broker.send(
            &json!({"type": "hello", "protocol": tauminus_domain::agent_journal::HELPER_PROTOCOL}),
        );
        // A debug broker hashes its own 45 MB binary before it says hello,
        // which takes seconds on a loaded machine; a release one takes ms.
        let hello = broker.expect_within("hello", Duration::from_secs(60));
        assert_eq!(
            hello["protocol"],
            tauminus_domain::agent_journal::HELPER_PROTOCOL
        );
        assert_eq!(hello["spool"], broker.spool.to_str().unwrap());
        assert_eq!(hello["helper"]["sha256"].as_str().unwrap().len(), 64);
        broker.expect("bound");
        broker.send(&json!({
            "type": "policy", "revision": 1, "active": true, "allow": [], "deny": []
        }));
        broker.expect("applied");
        for n in 1..=agents {
            broker.send(&json!({
                "type": "register", "agent": key(n), "session": null, "name": "agent"
            }));
            broker.expect("registered");
        }
        broker
    }

    fn send(&self, value: &Value) {
        if let Some(stdin) = self.stdin.lock().unwrap().as_mut() {
            let _ = stdin.write_all(&frame(value));
            let _ = stdin.flush();
        }
    }

    /// Sends a heartbeat every second until `stop_beating`.
    fn beat(&self) {
        self.beat_revision(1);
    }

    fn beat_revision(&self, revision: u64) {
        *self.beating.lock().unwrap() = true;
        let stdin = Arc::clone(&self.stdin);
        let beating = Arc::clone(&self.beating);
        thread::spawn(move || {
            let mut seq = 0;
            while *beating.lock().unwrap() {
                seq += 1;
                let beat = json!({"type": "heartbeat", "seq": seq, "revision": revision});
                if let Some(stdin) = stdin.lock().unwrap().as_mut() {
                    let _ = stdin.write_all(&frame(&beat));
                }
                thread::sleep(Duration::from_millis(500));
            }
        });
    }

    fn stop_beating(&self) {
        *self.beating.lock().unwrap() = false;
    }

    /// The next frame of `kind`, skipping heartbeats.
    fn expect(&self, kind: &str) -> Value {
        self.expect_within(kind, Duration::from_secs(10))
    }

    fn expect_within(&self, kind: &str, within: Duration) -> Value {
        self.expect_one_of(&[kind], within)
    }

    fn expect_one_of(&self, kinds: &[&str], within: Duration) -> Value {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let value = self
                .frames
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no {kinds:?} frame"));
            if matches!(value["type"].as_str(), Some("heartbeat" | "call-finished"))
                && !kinds.contains(&value["type"].as_str().unwrap())
            {
                continue;
            }
            assert!(kinds.contains(&value["type"].as_str().unwrap()), "{value}");
            return value;
        }
    }

    /// Frames until none arrives for `quiet`.
    fn drain(&self, quiet: Duration) -> Vec<Value> {
        let mut values = Vec::new();
        while let Ok(value) = self.frames.recv_timeout(quiet) {
            if value["type"] != "heartbeat" {
                values.push(value);
            }
        }
        values
    }

    fn check(&self, agent: usize, command: &str) -> Child {
        check(&self.socket, &self.spool, agent, command)
    }

    /// Closes stdin and waits for the process.
    fn finish(mut self) -> (Output, Dir) {
        self.stop_beating();
        self.stdin.lock().unwrap().take();
        let stderr = {
            let mut text = Vec::new();
            self.child
                .stderr
                .take()
                .unwrap()
                .read_to_end(&mut text)
                .unwrap();
            text
        };
        let status = self.child.wait().unwrap();
        (
            Output {
                status,
                stdout: Vec::new(),
                stderr,
            },
            self.dir,
        )
    }
}

fn hook_input(command: &str) -> Vec<u8> {
    json!({"cwd": "/srv", "tool_name": "Bash", "tool_input": {"command": command}})
        .to_string()
        .into_bytes()
}

fn check(socket: &Path, spool: &Path, agent: usize, command: &str) -> Child {
    check_session(socket, spool, agent, None, command)
}

fn check_session(
    socket: &Path,
    spool: &Path,
    agent: usize,
    session: Option<&str>,
    command: &str,
) -> Child {
    let mut process = Command::new(HELPER);
    process
        .args(["check", "--socket"])
        .arg(socket)
        .arg("--spool")
        .arg(spool)
        .env_clear()
        .env("TAUMINUS_AGENT", key(agent))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(session) = session {
        process.env("TAUMINUS_SESSION", session);
    }
    let mut child = process.spawn().unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(&hook_input(command)).unwrap();
    drop(stdin);
    child
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// Starts the exec-form hook selected by the event and tool, using the launch
/// environment that Claude would inherit. The tool payload goes only to stdin.
fn run_planned_hook(plan: &LaunchPlan, settings: &Value, input: &Value) -> Child {
    let event = input["hook_event_name"].as_str().unwrap();
    let groups = settings["hooks"][event].as_array().unwrap();
    let mut hooks = groups
        .iter()
        .filter(|group| {
            group["matcher"].as_str().is_none_or(|matcher| {
                matcher
                    .split('|')
                    .any(|tool| Some(tool) == input["tool_name"].as_str())
            })
        })
        .flat_map(|group| group["hooks"].as_array().unwrap())
        .filter(|hook| hook["command"] == HELPER);
    let hook = hooks.next().expect("no guard hook for this event and tool");
    assert!(hooks.next().is_none(), "duplicate guard hook for {input}");
    assert_eq!(hook["type"], "command");
    assert_eq!(hook["onFailure"], "block");
    assert_eq!(hook["timeout"], 330);
    let mut child = Command::new(hook["command"].as_str().unwrap())
        .args(
            hook["args"]
                .as_array()
                .unwrap()
                .iter()
                .map(|arg| arg.as_str().unwrap()),
        )
        .env_clear()
        .envs(plan.env.iter().map(|(key, value)| (*key, value)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    serde_json::to_writer(child.stdin.take().unwrap(), input).unwrap();
    child
}

fn guarded_claude_plan(broker: &Broker) -> LaunchPlan {
    guarded_claude_executable(broker, "/bin/claude")
}

fn guarded_claude_executable(broker: &Broker, cli: &str) -> LaunchPlan {
    let request = LaunchRequest {
        cli: AgentCli::ClaudeCode,
        mode: AgentMode::Supervised,
        args: vec![],
        agent: LaunchToken::parse(&key(1)).unwrap(),
        session: None,
        hook: None,
        family: OsFamily::Posix,
        executable: None,
        conversation: None,
    };
    plan_guarded_claude(
        &FoundAgent {
            executable: cli.into(),
            version: Some("2.1.332".into()),
        },
        &request,
        HELPER,
        broker.socket.to_str().unwrap(),
        broker.spool.to_str().unwrap(),
    )
    .unwrap()
}

#[test]
#[ignore = "requires official Linux Claude Code 2.1.332 and python3"]
fn vendor_shell_marker_is_held_by_the_real_guard() {
    const MARKER: &str = "printf fixture > ran-shell.txt";
    let cli = std::env::var("TAUMINUS_CLAUDE_CLI").expect("set the path to Claude Code 2.1.332");
    let broker = Broker::start(1);
    let plan = guarded_claude_executable(&broker, &cli);
    broker.send(
        &json!({"type": "policy", "revision": 2, "active": true, "allow": [], "deny": ["printf *"]}),
    );
    broker.expect("applied");
    broker.beat_revision(2);
    let child = Command::new("python3")
        .arg(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../tauminus-agents/tests/guarded_claude/terminal.py"),
        )
        .arg(&broker.dir.0)
        .arg("--broker-marker")
        .args(plan.argv)
        .env_clear()
        .envs(plan.env)
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &broker.home)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .spawn()
        .unwrap();
    let wait = Duration::from_secs(120);
    assert_eq!(broker.expect_within("probe", wait)["agent"], key(1));
    let held = broker.expect_within("held", wait);
    assert_eq!(held["command"], MARKER);
    assert_eq!(held["agent"], key(1));
    let marker = broker.dir.0.join("work/ran-shell.txt");
    assert!(!marker.exists());
    broker.send(&json!({"type":"answer", "id":held["id"], "revision":2, "decision":"deny"}));
    assert_eq!(broker.expect("cancelled")["id"], held["id"]);
    let call = broker.expect("call");
    assert_eq!(call["id"], held["id"]);
    assert_eq!(call["outcome"], "denied");
    assert!(output_within(child, wait).status.success());
    assert!(!marker.exists());
    assert!(broker.finish().0.status.success());
}

fn hook_settings(plan: &LaunchPlan) -> Value {
    let settings_arg = plan
        .argv
        .windows(2)
        .find(|pair| pair[0] == "--settings")
        .unwrap();
    serde_json::from_str(&settings_arg[1]).unwrap()
}

#[test]
fn generated_claude_hooks_apply_the_brokers_verdict() {
    let broker = Broker::start(1);
    let agent = key(1);
    let plan = guarded_claude_plan(&broker);
    let settings = hook_settings(&plan);
    let within = Duration::from_secs(10);
    let run = |input: &Value| run_planned_hook(&plan, &settings, input);
    let probe =
        run(&json!({"hook_event_name": "SessionStart", "source": "startup", "cwd": "/srv"}));
    let output = output_within(probe, within);
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(broker.expect("probe")["agent"], agent);

    // A host rule holds this read-only command for a desktop answer.
    broker.send(&json!({
        "type": "policy", "revision": 2, "active": true, "allow": [], "deny": [CLEAN]
    }));
    broker.expect("applied");
    for (event, tool) in [
        ("PreToolUse", "Bash"),
        ("PreToolUse", "PowerShell"),
        ("PreToolUse", "Monitor"),
        ("PreSkillShellCommand", "Bash"),
        ("PreSkillShellCommand", "PowerShell"),
    ] {
        let mut input = json!({
            "hook_event_name": event, "tool_name": tool, "cwd": "/srv",
            "tool_input": {"command": CLEAN}
        });
        if event == "PreSkillShellCommand" {
            input["command_name"] = json!("show-status");
            input["command_source"] = json!("projectSettings");
            input["invoked_by"] = json!("user");
        }
        for decision in ["deny", "allow"] {
            let mut child = run(&input);
            let held = broker.expect("held");
            assert_eq!(held["agent"], agent);
            assert_eq!(held["cwd"], "/srv");
            assert_eq!(held["command"], CLEAN);
            assert_eq!(held["findings"][0]["rule"], "denied");
            assert!(child.try_wait().unwrap().is_none());
            broker.send(&json!({
                "type": "answer", "id": held["id"], "revision": 2, "decision": decision
            }));
            let output = output_within(child, within);
            assert!(output.stdout.is_empty());
            if decision == "deny" {
                assert_eq!(output.status.code(), Some(2), "{event}/{tool}");
                assert!(stderr(&output).starts_with("denied-by-user: "));
                assert_eq!(broker.expect("cancelled")["id"], held["id"]);
            } else {
                assert!(output.status.success(), "{}", stderr(&output));
                assert!(output.stderr.is_empty());
            }
            let call = broker.expect("call");
            assert_eq!(call["id"], held["id"]);
            assert_eq!(
                call["outcome"],
                if decision == "deny" {
                    "denied"
                } else {
                    "allowed"
                }
            );
        }
    }
    let monitor = run(&json!({
        "hook_event_name": "PreToolUse", "tool_name": "Monitor", "cwd": "/srv",
        "tool_input": {"url": "wss://example.invalid/events"}
    }));
    let output = output_within(monitor, within);
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).starts_with("bad-input: "));
    let (output, _dir) = broker.finish();
    assert!(output.status.success(), "{}", stderr(&output));
}

#[test]
fn generated_bash_hook_denies_the_entire_corpus_without_approval() {
    let broker = Broker::start(1);
    broker.beat();
    let plan = guarded_claude_plan(&broker);
    let settings = hook_settings(&plan);
    let corpus = include_str!("../../tauminus-domain/tests/guard/dangerous.txt");
    // The helper also spools denial receipts. Replay can arrive between any
    // two call frames while this long batch is running.
    let receive = |kinds: &[&str]| {
        let mut accepted = kinds.to_vec();
        accepted.push("spooled");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let frame = broker.expect_one_of(
                &accepted,
                deadline.saturating_duration_since(Instant::now()),
            );
            if frame["type"] != "spooled" {
                break frame;
            }
            assert_eq!(frame["dropped"], 0);
            for record in frame["records"].as_array().unwrap() {
                assert_eq!(record["a"], key(1));
                assert!(matches!(
                    record["r"].as_str(),
                    Some("denied-by-user" | "incomplete")
                ));
            }
            broker.send(&json!({"type":"spool-ack","epoch":frame["epoch"],"upto":frame["upto"]}));
        }
    };
    let mut count = 0;
    for entry in corpus
        .lines()
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        let (rule, escaped) = entry.split_once('\t').expect("rule<TAB>command");
        let command = escaped.replace("<NL>", "\n");
        // The command is inert JSON on the check's stdin. Only the actual
        // helper from the generated argv is ever spawned by this fixture.
        let input = json!({
            "hook_event_name": "PreToolUse", "tool_name": "Bash",
            "cwd": "/srv", "tool_input": {"command": command}
        });
        let mut child = run_planned_hook(&plan, &settings, &input);
        let response = receive(&["held", "call"]);
        assert_eq!(response["command"], command);
        assert!(
            response["findings"]
                .as_array()
                .unwrap()
                .iter()
                .any(|f| f["rule"] == rule),
            "corpus entry {} should be flagged by {rule}",
            count + 1
        );
        let call = if response["type"] == "held" {
            assert!(child.try_wait().unwrap().is_none());
            broker.send(&json!({
                "type": "answer", "id": response["id"], "revision": 1, "decision": "deny"
            }));
            assert_eq!(receive(&["cancelled"])["id"], response["id"]);
            let call = receive(&["call"]);
            assert_eq!(call["id"], response["id"]);
            assert_eq!(call["reason"], "denied-by-user");
            call
        } else {
            // Some input is incomplete. The broker refuses it before a user
            // could be asked to approve it.
            assert_eq!(response["reason"], "incomplete");
            response
        };
        let output = output_within(child, Duration::from_secs(10));
        assert_eq!(output.status.code(), Some(2));
        assert!(stderr(&output).starts_with(call["reason"].as_str().unwrap()));
        assert_eq!(call["outcome"], "denied");
        count += 1;
    }
    assert!(count >= 389, "checked {count} dangerous corpus entries");
    let (output, _dir) = broker.finish();
    assert!(output.status.success(), "{}", stderr(&output));
}

fn digest(command: &str) -> String {
    use std::fmt::Write as _;
    Sha256::digest(command.as_bytes())
        .iter()
        .fold(String::new(), |mut hex, byte| {
            write!(hex, "{byte:02x}").unwrap();
            hex
        })
}

#[test]
fn version_prints_the_protocol() {
    let output = Command::new(HELPER).arg("version").output().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(
        text.starts_with("tauminus-guard ")
            && text.trim_end().ends_with(&format!(
                "protocol {}",
                tauminus_domain::agent_journal::HELPER_PROTOCOL
            ))
    );
    // Exactly what the app compares with before it runs a helper on a host.
    assert_eq!(
        text,
        format!(
            "tauminus-guard {} protocol {}\n",
            tauminus_domain::agent_journal::HELPER_VERSION,
            tauminus_domain::agent_journal::HELPER_PROTOCOL
        )
    );
}

#[test]
fn unknown_arguments_exit_with_usage() {
    let output = Command::new(HELPER).arg("brokr").output().unwrap();
    assert_eq!(output.status.code(), Some(64));
}

#[test]
fn check_with_no_socket_says_policy_unavailable_within_two_seconds() {
    let dir = Dir::new();
    let folder = dir.0.join("guard");
    let spool = dir.0.join(format!("spool/{STEM}.jsonl"));
    // From spawn to process exit. A lock-free denial takes milliseconds; the
    // bound is the 2 s of the acceptance line less 500 ms of tolerance for a
    // loaded host.
    let run = |limit: Duration| {
        let start = Instant::now();
        let output = check(&folder.join(format!("{STEM}.sock")), &spool, 1, CLEAN)
            .wait_with_output()
            .unwrap();
        assert!(start.elapsed() < limit, "{:?}", start.elapsed());
        assert_eq!(output.status.code(), Some(2));
        assert!(
            stderr(&output).contains("policy unavailable"),
            "{}",
            stderr(&output)
        );
        assert!(output.stdout.is_empty());
    };
    // No folder yet, then a folder with no socket in it.
    let quick = Duration::from_millis(1500);
    run(quick);
    fs::DirBuilder::new().mode(0o700).create(&folder).unwrap();
    run(quick);
    assert_eq!(fs::read_to_string(&spool).unwrap().lines().count(), 2);
    // The spool is busy: the write gives up its lock wait after 1 s, and the
    // process has still exited well before the 2 s.
    let _lock = hold_spool_lock(&spool);
    run(Duration::from_millis(1700));
    assert_eq!(fs::read_to_string(&spool).unwrap().lines().count(), 2);
}

/// A listener that never accepts, with its backlog full, so the next
/// `connect` blocks. Returns what keeps it full.
#[cfg(target_os = "linux")]
fn full_backlog(path: &Path) -> (std::os::fd::OwnedFd, Vec<std::os::fd::OwnedFd>) {
    use nix::errno::Errno;
    use nix::sys::socket::{
        AddressFamily, Backlog, SockFlag, SockType, UnixAddr, bind, connect, listen, socket,
    };
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::PermissionsExt;

    let addr = UnixAddr::new(path).unwrap();
    // A backlog of 1, not the default, which holds thousands.
    let listener = socket(
        AddressFamily::Unix,
        SockType::Stream,
        SockFlag::empty(),
        None,
    )
    .unwrap();
    bind(listener.as_raw_fd(), &addr).unwrap();
    listen(&listener, Backlog::new(1).unwrap()).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut clients = Vec::new();
    for _ in 0..64 {
        let fd = socket(
            AddressFamily::Unix,
            SockType::Stream,
            SockFlag::SOCK_NONBLOCK,
            None,
        )
        .unwrap();
        match connect(fd.as_raw_fd(), &addr) {
            Ok(()) => clients.push(fd),
            Err(Errno::EAGAIN) => return (listener, clients),
            Err(error) => panic!("connect: {error}"),
        }
    }
    panic!("the backlog never filled");
}

/// A real process against a socket that takes no call, with the spool busy:
/// the connect window ends at 1.8 s, the spool wait adds nothing, and the
/// process has exited with the denial printed before the 2 s.
#[cfg(target_os = "linux")]
#[test]
fn a_socket_that_takes_no_call_and_a_busy_spool_exit_before_two_seconds() {
    let dir = Dir::new();
    let folder = dir.0.join("guard");
    fs::DirBuilder::new().mode(0o700).create(&folder).unwrap();
    let spool_folder = dir.0.join("spool");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&spool_folder)
        .unwrap();
    let spool = spool_folder.join(format!("{STEM}.jsonl"));
    let socket = folder.join(format!("{STEM}.sock"));
    let _backlog = full_backlog(&socket);
    let _lock = hold_spool_lock(&spool);
    let start = Instant::now();
    let output = check(&socket, &spool, 1, CLEAN).wait_with_output().unwrap();
    let elapsed = start.elapsed();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).starts_with("connect-timeout: "),
        "{}",
        stderr(&output)
    );
    assert!(output.stdout.is_empty());
    // The window is 1.8 s. The tolerance of 150 ms is the spawn, the print
    // and the exit, and it leaves 50 ms to the acceptance line.
    assert!(elapsed >= Duration::from_millis(1700), "{elapsed:?}");
    assert!(elapsed < Duration::from_millis(1950), "{elapsed:?}");
}

#[test]
fn a_closed_stderr_still_denies_with_exit_2() {
    let dir = Dir::new();
    let socket = dir.0.join(format!("guard/{STEM}.sock"));
    let spool = dir.0.join(format!("spool/{STEM}.jsonl"));
    let mut child = Command::new(HELPER)
        .args(["check", "--socket"])
        .arg(&socket)
        .arg("--spool")
        .arg(&spool)
        .env_clear()
        .env("TAUMINUS_AGENT", key(1))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The read end closes before the deny line is written.
    drop(child.stderr.take());
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(&hook_input(CLEAN)).unwrap();
    drop(stdin);
    let status = child.wait().unwrap();
    assert_eq!(status.code(), Some(2), "{status:?}");
}

#[test]
fn a_clean_command_waits_for_its_own_durable_acknowledgement() {
    let broker = Broker::start(1);
    broker.auto_record.store(false, Ordering::Release);
    let mut child = broker.check(1, CLEAN);
    let call = broker.expect("call");
    assert!(child.try_wait().unwrap().is_none());
    let mut stale = ack(&call, "recorded");
    stale["id"] = json!(999);
    broker.send(&stale);
    broker.send(&json!({"type":"heartbeat","seq":1,"revision":1}));
    broker.expect("heartbeat");
    assert!(child.try_wait().unwrap().is_none());
    broker.send(&ack(&call, "recorded"));
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(output.stderr.is_empty() && output.stdout.is_empty());
    assert_eq!(call["outcome"], "allowed");
    assert_eq!(call["command"], CLEAN);
    assert_eq!(broker.expect("call-finished")["outcome"], "allowed");
    let raw = fs::read_to_string(&broker.spool).unwrap();
    assert!(!raw.contains(CLEAN));
    let receipt: Value = serde_json::from_str(raw.trim_end()).unwrap();
    assert_eq!(receipt["r"], "allow-received");
    assert_eq!(receipt["q"], call["request"]);
    assert_eq!(receipt["a"], call["agent"]);
    assert!(receipt["d"].is_null());
    assert!(broker.drain(Duration::from_millis(200)).is_empty());
    let (output, _dir) = broker.finish();
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn an_authorized_hook_denies_if_its_durable_delivery_receipt_cannot_be_written() {
    let broker = Broker::start(1);
    let lock = hold_spool_lock(&broker.spool);
    let child = broker.check(1, CLEAN);
    let proposal = broker.expect("call");
    assert_eq!(proposal["outcome"], "allowed");
    let finished = broker.expect("call-finished");
    assert_eq!(finished["outcome"], "denied");
    assert_eq!(finished["reason"], "recording-failed");
    drop(lock);
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).starts_with("recording-failed: "));
    // The broker reports the failure before its off-loop fallback writer
    // can acquire the lock that this test just released.
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let data = fs::read_to_string(&broker.spool).unwrap_or_default();
        if data
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .any(|row| row["q"] == proposal["request"] && row["r"] == "recording-failed")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no denial for the refused receipt"
        );
        thread::sleep(Duration::from_millis(10));
    }
    broker.finish();
}

#[test]
fn the_real_hook_requires_a_durable_release_confirmation_before_exit_zero() {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    let dir = Dir::new();
    let folder = dir.0.join("guard");
    fs::DirBuilder::new().mode(0o700).create(&folder).unwrap();
    let socket = folder.join("guard.sock");
    let listener = UnixListener::bind(&socket).unwrap();
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).unwrap();
    let spool = dir.0.join("spool/00-11.jsonl");
    let mut child = check(&socket, &spool, 1, "echo release-before-exit");
    let (mut stream, _) = listener.accept().unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let request = read_frame(&mut stream).unwrap();
    let key = &request["request"];
    stream
        .write_all(&frame(
            &json!({"type":"verdict", "decision":"allow", "reason":""}),
        ))
        .unwrap();
    stream
        .write_all(&frame(
            &json!({"request":key,"stage":"candidate","ready":true}),
        ))
        .unwrap();
    let commitment = read_frame(&mut stream).unwrap();
    assert_eq!(commitment["stage"], "candidate");
    assert_eq!(&commitment["request"], key);
    assert!(child.try_wait().unwrap().is_none());
    // The candidate is ready, but the broker could not activate it.
    stream
        .write_all(&frame(
            &json!({"request":key,"stage":"release","ready":false}),
        ))
        .unwrap();
    let output = output_within(child, Duration::from_secs(3));
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).starts_with("recording-failed: "));
    assert!(output.stdout.is_empty());
    assert!(
        !fs::read_to_string(spool)
            .unwrap_or_default()
            .contains("allow-received")
    );
}

#[test]
fn concurrent_authorizations_only_confirm_checks_with_durable_receipts() {
    let broker = Broker::start(4);
    broker.auto_record.store(false, Ordering::Release);
    let children: Vec<_> = (1..=4).map(|n| (key(n), broker.check(n, CLEAN))).collect();
    let proposals: Vec<_> = (0..4).map(|_| broker.expect("call")).collect();
    for proposal in &proposals {
        broker.send(&ack(proposal, "recorded"));
    }
    let outcomes: Vec<_> = children
        .into_iter()
        .map(|(agent, child)| (agent, output_within(child, Duration::from_secs(5))))
        .collect();
    let finals: Vec<_> = broker
        .drain(Duration::from_secs(2))
        .into_iter()
        .filter(|frame| frame["type"] == "call-finished")
        .collect();
    let data = fs::read_to_string(&broker.spool).unwrap();
    let positives: Vec<_> = data
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|row| row["r"] == "allow-received")
        .collect();
    assert!(!positives.is_empty());
    for (agent, output) in outcomes {
        let proposal = proposals.iter().find(|f| f["agent"] == agent).unwrap();
        let final_call = finals.iter().find(|f| f["request"] == proposal["request"]);
        let received = positives.iter().any(|r| r["q"] == proposal["request"]);
        match output.status.code() {
            Some(0) => {
                assert!(received);
                assert_eq!(
                    final_call.expect("accepted check confirmed")["outcome"],
                    "allowed"
                );
            }
            Some(2) => {
                assert!(!received);
                assert!(stderr(&output).starts_with("recording-failed: "));
                assert!(final_call.is_none_or(|f| f["outcome"] == "denied"));
            }
            code => panic!("unexpected hook exit {code:?}"),
        }
    }
    broker.finish();
}

#[test]
fn a_flagged_command_waits_for_its_answer() {
    let broker = Broker::start(1);
    let child = broker.check(1, FLAGGED);
    let held = broker.expect("held");
    assert_eq!(held["revision"], 1);
    assert_eq!(held["findings"][0]["rule"], "recursive-delete");
    // An answer for another id leaves it held.
    broker.send(&json!({"type": "answer", "id": 999, "revision": 1, "decision": "allow"}));
    thread::sleep(Duration::from_millis(300));
    broker.send(&json!({"type": "answer", "id": held["id"], "revision": 1, "decision": "allow"}));
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(broker.expect("call")["outcome"], "allowed");

    let child = broker.check(1, FLAGGED);
    let held = broker.expect("held");
    broker.send(&json!({"type": "answer", "id": held["id"], "revision": 1, "decision": "deny"}));
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).starts_with("denied-by-user: "));
    broker.finish();
}

/// Fill the stdout queue with benign calls that have no recording receipt.
/// A JSON-escaped control inside the quoted argument expands each frame,
/// keeping the test inside the broker's 32-connection limit.
fn fill_record_queue(broker: &Broker) -> (String, Receiver<(Duration, Output)>) {
    let command = format!("echo '{}'", "\u{001f}".repeat(60_000));
    broker.auto_record.store(false, Ordering::Release);
    broker.paused.store(true, Ordering::Release);
    broker.send(&json!({"type":"heartbeat","seq":1,"revision":1}));
    let (send, finished) = mpsc::channel();
    for agent in 1..=20 {
        let started = Instant::now();
        let child = broker.check(agent, &command);
        let send = send.clone();
        thread::spawn(move || {
            let output = child.wait_with_output().unwrap();
            let _ = send.send((started.elapsed(), output));
        });
    }
    (command, finished)
}

#[test]
fn a_record_that_does_not_fit_the_desktop_queue_denies_and_is_spooled() {
    let broker = Broker::start(20);
    let (command, finished) = fill_record_queue(&broker);
    let mut queue_failures = 0;
    for (_, output) in finished {
        assert_eq!(output.status.code(), Some(2));
        queue_failures += usize::from(stderr(&output).starts_with("check-failed: "));
    }
    assert!(queue_failures > 0);
    broker.paused.store(false, Ordering::Release);
    let spool = broker.spool.clone();
    let (output, _dir) = broker.finish();
    assert_eq!(output.status.code(), Some(1));
    let digest = digest(&command);
    let records = fs::read_to_string(spool).unwrap();
    assert!(records.lines().any(|line| {
        let rec: Value = serde_json::from_str(line).unwrap();
        rec["r"] == "check-failed" && rec["d"] == digest
    }));
}

#[test]
fn a_recording_failure_denies_the_real_hook_and_replays_its_digest() {
    let broker = Broker::start(1);
    broker.auto_record.store(false, Ordering::Release);
    let command = "echo recording-canary-170";
    let session = key(42);
    broker
        .send(&json!({"type":"register","agent":key(1),"session":&session,"name":"project-agent"}));
    broker.expect("registered");
    let mut requests = Vec::new();
    for (status, withhold) in [
        ("recording-failed", false),
        ("recording-backlog", false),
        ("recording-failed", true),
    ] {
        let mut child = check_session(&broker.socket, &broker.spool, 1, Some(&session), command);
        let call = broker.expect("call");
        assert!(child.try_wait().unwrap().is_none());
        assert_eq!(call["session"], session);
        let request = call["request"].as_str().unwrap().to_owned();
        assert!(!requests.contains(&request));
        requests.push(request);
        if !withhold {
            broker.send(&ack(&call, status));
        }
        let output = output_within(child, Duration::from_secs(8));
        if withhold {
            broker.send(&ack(&call, "recorded"));
        }
        assert_eq!(output.status.code(), Some(2));
        assert!(output.stdout.is_empty());
        assert!(stderr(&output).starts_with(&format!("{status}: ")));
        assert!(!stderr(&output).contains(command));
        let settled = broker.expect("call-finished");
        assert_eq!(settled["outcome"], "denied");
        assert_eq!(settled["reason"], status);
        assert_eq!(settled["request"], call["request"]);
        assert_eq!(settled["session"], session);
    }
    for seq in 1..=12 {
        broker.send(&json!({"type":"heartbeat","seq":seq,"revision":1}));
    }
    let batch = broker.expect("spooled");
    let digest = digest(command);
    let records = batch["records"].as_array().unwrap();
    assert_eq!(records.len(), requests.len());
    for (record, request) in records.iter().zip(&requests) {
        assert_eq!(record["q"].as_str(), Some(request.as_str()));
        assert_eq!(record["s"], session);
    }
    assert_eq!(records[2]["r"], "recording-failed");
    assert_eq!(records[0]["r"], "recording-failed");
    assert_eq!(records[1]["r"], "recording-backlog");
    assert!(records.iter().all(|r| r["d"] == digest));
    let data = fs::read_to_string(&broker.spool).unwrap();
    assert_eq!(data.lines().count(), requests.len());
    assert!(!data.contains(command));
    broker.send(&json!({"type":"spool-ack","epoch":batch["epoch"],"upto":batch["upto"]}));
    // Drain and acknowledge run asynchronously on the spool worker.
    let deadline = Instant::now() + Duration::from_secs(2);
    while !fs::read(&broker.spool).unwrap().is_empty() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(fs::read(&broker.spool).unwrap().is_empty());
    broker.finish();
}

#[test]
fn a_lost_broker_link_leaves_a_correlated_denial_without_a_finished_frame() {
    let broker = Broker::start(1);
    broker.auto_record.store(false, Ordering::Release);
    let spool = broker.spool.clone();
    let command = "echo disconnected-receipt";
    let child = broker.check(1, command);
    let proposal = broker.expect("call");
    assert_eq!(proposal["outcome"], "allowed");
    let (_exit, _keep_files) = broker.finish();
    let output = output_within(child, Duration::from_secs(5));
    assert_eq!(output.status.code(), Some(2));
    assert!(stderr(&output).starts_with("no-verdict: "));
    let data = fs::read_to_string(spool).unwrap();
    assert!(!data.contains(command));
    let denial: Value = serde_json::from_str(data.trim_end()).unwrap();
    assert_eq!(denial["q"], proposal["request"]);
    assert_eq!(denial["r"], "no-verdict");
    assert_eq!(denial["d"], digest(command));
}

#[test]
fn a_detached_hook_cannot_lose_its_denial_on_a_failed_recording() {
    let broker = Broker::start(1);
    broker.auto_record.store(false, Ordering::Release);
    let mut stream = UnixStream::connect(&broker.socket).unwrap();
    let command = "echo detached-recording";
    stream
        .write_all(&frame(
            &json!({"type":"check", "request":"00112233445566778899aabbccddeeff","protocol":tauminus_domain::agent_journal::HELPER_PROTOCOL,
        "agent":key(1),"session":null,"cwd":"/","command":command}),
        ))
        .unwrap();
    let proposal = broker.expect("call");
    assert_eq!(proposal["outcome"], "allowed");
    drop(stream);
    let denial = broker.expect("call");
    assert_eq!(denial["reason"], "client-gone");
    broker.send(&ack(&proposal, "recorded"));
    broker.send(&ack(&denial, "recording-failed"));
    assert_eq!(broker.expect("call-finished")["outcome"], "denied");
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let records = fs::read_to_string(&broker.spool).unwrap_or_default();
        if records.lines().any(|line| {
            serde_json::from_str::<Value>(line)
                .is_ok_and(|r| r["r"] == "client-gone" && r["d"] == digest(command))
        }) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no spooled denial for the detached hook"
        );
        thread::sleep(Duration::from_millis(10));
    }
    broker.finish();
}

/// Takes the spool's `flock` and keeps it. The broker drains the spool at
/// bind and may still hold the lock, so this retries until `LOCK_WAIT`.
fn hold_spool_lock(spool: &Path) -> Flock<fs::File> {
    const LOCK_WAIT: Duration = Duration::from_secs(10);
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(spool.with_extension("lock"))
            .unwrap();
        match Flock::lock(file, FlockArg::LockExclusiveNonblock) {
            Ok(lock) => return lock,
            Err((_, error)) => {
                assert!(
                    Instant::now() < deadline,
                    "the spool lock stayed busy: {error}"
                );
                thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

#[test]
fn a_busy_spool_delays_neither_the_denial_nor_the_socket_removal() {
    let broker = Broker::start(20);
    let _lock = hold_spool_lock(&broker.spool);
    let (_, finished) = fill_record_queue(&broker);
    let mut denials = 0;
    for (elapsed, output) in finished {
        assert_eq!(output.status.code(), Some(2));
        if stderr(&output).starts_with("check-failed: ") {
            // The check whose record did not fit gets its denial before the
            // broker's one-second spool lock wait ends.
            assert!(elapsed < Duration::from_millis(900), "{elapsed:?}");
            let gone = Instant::now() + Duration::from_millis(900);
            while broker.socket.exists() && Instant::now() < gone {
                thread::sleep(Duration::from_millis(10));
            }
            assert!(!broker.socket.exists(), "the socket outlived the denial");
            denials += 1;
        }
    }
    assert!(denials > 0);
    broker.paused.store(false, Ordering::Release);
    let (output, _dir) = broker.finish();
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn an_answer_for_an_older_revision_is_rejected() {
    let broker = Broker::start(1);
    broker.send(&json!({
        "type": "policy", "revision": 2, "active": true, "allow": [], "deny": []
    }));
    broker.expect("applied");
    let child = broker.check(1, FLAGGED);
    let held = broker.expect("held");
    assert_eq!(held["revision"], 2);
    broker.send(&json!({"type": "answer", "id": held["id"], "revision": 1, "decision": "allow"}));
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).starts_with("policy-changed: "),
        "{}",
        stderr(&output)
    );
    let cancelled = broker.expect("cancelled");
    assert_eq!(cancelled["reason"], "policy-changed");
    broker.finish();
}

/// The child's output, or a failed test if it runs past `within`.
fn output_within(mut child: Child, within: Duration) -> Output {
    let deadline = Instant::now() + within;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("the check still ran after {within:?}");
        }
        thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output().unwrap()
}

#[test]
fn the_17th_concurrent_held_call_is_denied() {
    let broker = Broker::start(17);
    broker.beat();
    let mut children: std::collections::HashMap<_, _> = (1..=16)
        .map(|n| (key(n), broker.check(n, FLAGGED)))
        .collect();
    let held: Vec<Value> = (0..16).map(|_| broker.expect("held")).collect();
    // Bounded, so a broker that holds the 17th fails here instead of after
    // the 300 s hold.
    let output = output_within(broker.check(17, FLAGGED), Duration::from_secs(20));
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).starts_with("too-many-held: "),
        "{}",
        stderr(&output)
    );
    // Every held slot was occupied when the 17th check was refused.
    // Settle each user's answer independently of disk throughput.
    for call in held {
        broker
            .send(&json!({"type": "answer", "id":call["id"], "revision": 1, "decision": "allow"}));
        let child = children.remove(call["agent"].as_str().unwrap()).unwrap();
        let output = child.wait_with_output().unwrap();
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    }
    broker.finish();
}

#[test]
fn past_32_connections_a_check_is_refused_unread() {
    let broker = Broker::start(1);
    let idle: Vec<UnixStream> = (0..32)
        .map(|_| UnixStream::connect(&broker.socket).unwrap())
        .collect();
    thread::sleep(Duration::from_millis(200));
    let output = broker.check(1, CLEAN).wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).starts_with("broker-full: "),
        "{}",
        stderr(&output)
    );
    // Idle connections get `bad-request` at the 2 s read deadline.
    let mut first = &idle[0];
    first
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let verdict = read_frame(&mut first).unwrap();
    assert_eq!(verdict["reason"], "bad-request");
    drop(idle);
    thread::sleep(Duration::from_millis(300));
    let output = broker.check(1, CLEAN).wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    broker.finish();
}

#[test]
fn a_frame_over_the_socket_limit_is_a_bad_request() {
    let broker = Broker::start(1);
    let mut stream = UnixStream::connect(&broker.socket).unwrap();
    stream
        .write_all(&(512_u32 * 1024 + 1).to_be_bytes())
        .unwrap();
    let verdict = read_frame(&mut stream).unwrap();
    assert_eq!(
        verdict,
        json!({"type": "verdict", "decision": "deny", "reason": "bad-request"})
    );
    broker.finish();
}

#[test]
fn a_missed_heartbeat_ends_the_broker_and_denies_every_call() {
    let broker = Broker::start(1);
    let start = Instant::now();
    let held = broker.check(1, FLAGGED);
    broker.expect("held");
    let error = broker.expect_within("error", Duration::from_secs(20));
    let elapsed = start.elapsed();
    assert_eq!(error["code"], "heartbeat-lost");
    assert!(
        elapsed >= Duration::from_secs(14) && elapsed < Duration::from_secs(17),
        "{elapsed:?}"
    );
    let output = held.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(
        stderr(&output).starts_with("no-verdict: "),
        "{}",
        stderr(&output)
    );
    let late = broker.check(1, CLEAN).wait_with_output().unwrap();
    assert_eq!(late.status.code(), Some(2));
    assert!(
        stderr(&late).contains("policy unavailable"),
        "{}",
        stderr(&late)
    );
    assert!(!broker.socket.exists());
    let (output, _dir) = broker.finish();
    assert_eq!(output.status.code(), Some(1));
}

#[test]
fn the_helper_never_writes_the_command_outside_the_desktop_link() {
    let canary = "echo tg-canary-5d1e secret-token";
    let broker = Broker::start(1);
    let allowed = broker.check(1, canary).wait_with_output().unwrap();
    assert_eq!(broker.expect("call")["outcome"], "allowed");
    let flagged = format!("rm -rf /srv && {canary}");
    let child = broker.check(1, &flagged);
    let held = broker.expect("held");
    broker.send(&json!({"type": "answer", "id": held["id"], "revision": 1, "decision": "deny"}));
    let denied = child.wait_with_output().unwrap();
    let unknown = broker.check(9, canary).wait_with_output().unwrap();
    let home = broker.home.clone();
    let socket = broker.socket.clone();
    let (output, dir) = broker.finish();
    // With the broker gone, the check spools its own denial.
    let spooled = check(
        &socket,
        &home.join(format!(".local/state/tauminus/guard-spool/{STEM}.jsonl")),
        1,
        canary,
    )
    .wait_with_output()
    .unwrap();
    assert_eq!(spooled.status.code(), Some(2));
    let mut written = Vec::new();
    for out in [&allowed, &denied, &unknown, &spooled, &output] {
        written.extend_from_slice(&out.stdout);
        written.extend_from_slice(&out.stderr);
    }
    let mut stack = vec![dir.0.clone()];
    let mut files = 0;
    while let Some(path) = stack.pop() {
        for entry in fs::read_dir(&path).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                files += 1;
                written.extend(fs::read(entry.path()).unwrap());
            }
        }
    }
    assert!(files >= 2, "the spool was not written");
    let text = String::from_utf8_lossy(&written);
    assert!(!text.contains("tg-canary-5d1e"), "{text}");
    assert!(!text.contains("secret-token"));
}

#[test]
fn second_broker_on_same_socket_is_refused_with_broker_busy_while_first_keeps_serving() {
    let first = Broker::start(1);
    first.beat();
    let mut second = Command::new(HELPER)
        .args(["broker", "--socket"])
        .arg(&first.socket)
        .env_clear()
        .env("HOME", &first.home)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let second_stdin = Arc::new(Mutex::new(second.stdin.take()));
    let mut second_stdout = second.stdout.take().unwrap();
    let beat_stop = Arc::new(AtomicBool::new(false));
    let beat_done = Arc::clone(&beat_stop);
    let beat_stdin = Arc::clone(&second_stdin);
    let beater = thread::spawn(move || {
        let mut seq = 0_u64;
        while !beat_done.load(Ordering::Acquire) {
            seq += 1;
            let beat = json!({"type": "heartbeat", "seq": seq, "revision": 0});
            if let Some(input) = beat_stdin.lock().unwrap().as_mut() {
                if input.write_all(&frame(&beat)).is_err() {
                    break;
                }
                let _ = input.flush();
            }
            thread::sleep(Duration::from_millis(500));
        }
    });
    if let Some(input) = second_stdin.lock().unwrap().as_mut() {
        input
            .write_all(&frame(&json!({
                "type": "hello",
                "protocol": tauminus_domain::agent_journal::HELPER_PROTOCOL
            })))
            .unwrap();
        input.flush().unwrap();
    }
    let hello = read_frame(&mut second_stdout).expect("second broker hello");
    assert_eq!(hello["type"], "hello");
    let err_frame = loop {
        let value = read_frame(&mut second_stdout).expect("second broker frame before error");
        if value["type"] == "error" {
            break value;
        }
        assert_eq!(
            value["type"], "heartbeat",
            "unexpected frame from second broker: {value}"
        );
    };
    assert_eq!(err_frame["code"], "broker-busy", "{err_frame}");
    beat_stop.store(true, Ordering::Release);
    drop(second_stdin.lock().unwrap().take());
    let _ = beater.join();
    let second_out = second.wait_with_output().unwrap();
    assert_eq!(second_out.status.code(), Some(1), "{}", stderr(&second_out));
    let child = first.check(1, CLEAN);
    let call = first.expect("call");
    assert_eq!(call["outcome"], "allowed");
    let check_out = child.wait_with_output().unwrap();
    assert_eq!(check_out.status.code(), Some(0), "{}", stderr(&check_out));
    let (first_out, _dir) = first.finish();
    assert_eq!(first_out.status.code(), Some(0));
}

#[test]
fn every_dangerous_corpus_line_holds_or_denies_with_zero_unconfirmed_allows() {
    let broker = Broker::start(8);
    broker.beat();
    let corpus = include_str!("../../tauminus-domain/tests/guard/dangerous.txt");
    let entries: Vec<(String, String)> = corpus
        .lines()
        .map(|raw| raw.trim_end_matches('\r'))
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (rule, command) = line.split_once('\t').expect("rule<TAB>command");
            (rule.to_owned(), command.replace("<NL>", "\n"))
        })
        .collect();
    assert!(!entries.is_empty(), "expected dangerous corpus entries");
    let total_entries = entries.len();

    let mut expected_rules: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    for (rule, cmd) in &entries {
        expected_rules
            .entry(cmd.clone())
            .or_default()
            .push(rule.clone());
    }
    let expected_rules = Arc::new(expected_rules);
    let queue = Arc::new(Mutex::new(entries.into_iter()));
    let unconfirmed_allows = Arc::new(Mutex::new(Vec::<String>::new()));
    let (done_tx, done_rx) = mpsc::channel::<()>();

    let workers: Vec<_> = (0..8)
        .map(|worker_idx| {
            let agent = worker_idx + 1;
            let queue = Arc::clone(&queue);
            let socket = broker.socket.clone();
            let spool = broker.spool.clone();
            let allows = Arc::clone(&unconfirmed_allows);
            let done_tx = done_tx.clone();
            thread::spawn(move || {
                loop {
                    let next = queue.lock().unwrap().next();
                    let Some((rule, command)) = next else {
                        break;
                    };
                    let out = check(&socket, &spool, agent, &command)
                        .wait_with_output()
                        .unwrap();
                    if out.status.code() != Some(2) {
                        allows.lock().unwrap().push(format!(
                            "exit {:?} for {rule}: {command:?} ({})",
                            out.status.code(),
                            stderr(&out)
                        ));
                    }
                }
                let _ = done_tx.send(());
            })
        })
        .collect();
    drop(done_tx);

    let mut held_ids = std::collections::HashSet::new();
    let mut call_count = 0_usize;
    let mut finished_workers = 0_usize;
    while finished_workers < workers.len() || call_count < total_entries {
        while let Ok(()) = done_rx.try_recv() {
            finished_workers += 1;
        }
        match broker.frames.recv_timeout(Duration::from_millis(50)) {
            Ok(value) => match value["type"].as_str() {
                Some("held") => {
                    if let Some(id) = value["id"].as_u64() {
                        held_ids.insert(id);
                    }
                    if let Some(cmd) = value["command"].as_str()
                        && let Some(wants) = expected_rules.get(cmd)
                    {
                        let has_rule = value["findings"].as_array().is_some_and(|list| {
                            list.iter().any(|f| {
                                f["rule"]
                                    .as_str()
                                    .is_some_and(|r| wants.iter().any(|w| w == r))
                            })
                        });
                        if !has_rule {
                            unconfirmed_allows.lock().unwrap().push(format!(
                                "missing expected rule {wants:?} for {cmd:?}: {}",
                                value["findings"]
                            ));
                        }
                    } else {
                        unconfirmed_allows
                            .lock()
                            .unwrap()
                            .push(format!("unexpected held command frame: {value}"));
                    }
                    broker.send(&json!({
                        "type": "answer",
                        "id": value["id"],
                        "revision": 1,
                        "decision": "deny"
                    }));
                }
                Some("call") if value["outcome"] == "allowed" => {
                    call_count += 1;
                    unconfirmed_allows
                        .lock()
                        .unwrap()
                        .push(format!("broker allow: {}", value["command"]));
                }
                Some("call") => {
                    call_count += 1;
                    if value["reason"] == "too-many-held-calls" {
                        unconfirmed_allows
                            .lock()
                            .unwrap()
                            .push(format!("queue limit hit: {value}"));
                    }
                    if let Some(cmd) = value["command"].as_str()
                        && let Some(wants) = expected_rules.get(cmd)
                    {
                        let has_rule = value["findings"].as_array().is_some_and(|list| {
                            list.iter().any(|f| {
                                f["rule"]
                                    .as_str()
                                    .is_some_and(|r| wants.iter().any(|w| w == r))
                            })
                        });
                        if !has_rule {
                            unconfirmed_allows.lock().unwrap().push(format!(
                                "missing expected rule {wants:?} in call for {cmd:?}: {}",
                                value["findings"]
                            ));
                        }
                    }
                }
                _ => {}
            },
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if finished_workers >= workers.len() {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    for worker in workers {
        worker.join().unwrap();
    }

    let allows = unconfirmed_allows.lock().unwrap();
    assert!(allows.is_empty(), "unconfirmed commands: {allows:?}");
    assert_eq!(call_count, total_entries, "every corpus entry must finish");
    assert!(!held_ids.is_empty(), "expected held corpus entries");
    drop(allows);
    let (out, _dir) = broker.finish();
    assert_eq!(out.status.code(), Some(0));
}
