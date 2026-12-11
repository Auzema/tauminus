// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Start and own the private app server used for supervised Codex sessions.
#![expect(
    clippy::disallowed_methods,
    reason = "the host helper has no async runtime"
)]

mod admission;
mod history;
mod proxy;
mod websocket;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
use uds_windows::UnixStream;
#[cfg(windows)]
use windows::{ServerInput, SocketDir, peer_matches, signal_watcher, spawn_server};
#[cfg(unix)]
type ServerInput = UnixStream;

use std::ffi::OsString;
use std::fs;
#[cfg(unix)]
use std::fs::DirBuilder;
#[cfg(unix)]
use std::io::Write;
use std::io::{self, BufReader};
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::os::unix::fs::DirBuilderExt;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
#[cfg(unix)]
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

#[cfg(unix)]
use nix::sys::signal::{SigSet, Signal};
use serde_json::{Value, json};
#[cfg(unix)]
use tauminus_domain::agent_launch::{
    GUARDED_CODEX_VERSIONS, SUPERVISED_CODEX_VERSIONS, is_plain_path,
};

use crate::reason::Reason;
#[cfg(unix)]
use crate::{check, sys, wire::Key};

const WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(25);
const FEATURES: &[&str] = &[
    "apps",
    "plugins",
    "browser_use",
    "computer_use",
    "code_mode",
    "multi_agent",
    "multi_agent_v2",
    "hooks",
    "guardian_approval",
    "remote_control",
    "shell_snapshot",
    "shell_snapshot_v2",
    "view_image",
    "image_generation",
    "in_app_browser",
    "goals",
    // Without a tool PTY, Codex can poll command output and interrupt its
    // own child, but its write_stdin tool cannot send program input.
    "unified_exec_tty",
    "exec_permission_approvals",
];

#[cfg(unix)]
pub(crate) fn run(
    socket: PathBuf,
    spool: PathBuf,
    executable: &Path,
    args: &[OsString],
    env: check::Env,
) -> Result<ExitCode, Reason> {
    if env.agent.as_deref().and_then(Key::new).is_none() {
        return Err(Reason::NoAgent);
    }
    if !matches!(&env.session, check::Session::Set(value) if Key::new(value).is_some()) {
        return Err(Reason::BadSession);
    }
    let helper = std::env::current_exe().map_err(failed)?;
    if ![helper.as_path(), &socket, &spool, executable]
        .into_iter()
        .all(plain)
        || !safe_tui_args(args)
    {
        return Err(Reason::BadInput);
    }
    let stop = signal_watcher().map_err(failed)?;
    let rules = Rules::new()?;
    let guard = Guard {
        args: check::Args {
            socket,
            spool,
            probe: true,
            revision: None,
        },
        env,
    };
    guard.probe(&stop)?;
    run_session(executable, args, rules, ApprovalPath::Broker(guard), &stop).map_err(failed)
}

/// This entry point has no broker. Only a separately verified interactive
/// thread may send its first turn through the supervised proxy.
pub(crate) fn supervised(executable: &Path, args: &[OsString]) -> Result<ExitCode, Reason> {
    #[cfg(windows)]
    let image = windows::vendor_image(executable).map_err(failed)?;
    #[cfg(windows)]
    let executable = image.path();
    #[cfg(unix)]
    if !plain(executable) {
        return Err(Reason::BadInput);
    }
    if !safe_tui_args(args) {
        return Err(Reason::BadInput);
    }
    let stop = signal_watcher().map_err(failed)?;
    run_session(executable, args, Rules::new()?, ApprovalPath::User, &stop).map_err(failed)
}

enum ApprovalPath {
    #[cfg(unix)]
    Broker(Guard),
    User,
}

impl ApprovalPath {
    fn policy_wait(&self) -> Duration {
        match self {
            #[cfg(unix)]
            Self::Broker(_) => WAIT,
            Self::User => Duration::from_secs(60),
        }
    }
    fn accepts_server(&self, agent: &Value) -> bool {
        let Some(version) = agent
            .as_str()
            .and_then(|s| s.split_once(' '))
            .and_then(|(agent, _)| agent.strip_prefix("codex-tui/"))
        else {
            return false;
        };
        match self {
            #[cfg(unix)]
            Self::Broker(_) => GUARDED_CODEX_VERSIONS.contains(&version),
            #[cfg(unix)]
            Self::User => SUPERVISED_CODEX_VERSIONS.contains(&version),
            #[cfg(windows)]
            Self::User => version == "0.175.0",
        }
    }
}

fn failed<T>(_error: T) -> Reason {
    Reason::CheckFailed
}

#[cfg(unix)]
fn plain(path: &Path) -> bool {
    path.is_absolute() && path.file_name().is_some() && path.to_str().is_some_and(is_plain_path)
}

/// Defense in depth for invocations made directly against the host helper.
/// Only interactive options measured with the remote TUI may precede its prompt.
fn safe_tui_args(args: &[OsString]) -> bool {
    let Some(words) = args
        .iter()
        .map(|arg| arg.to_str())
        .collect::<Option<Vec<_>>>()
    else {
        return false;
    };
    tauminus_domain::agent_launch::first_disallowed_guarded_codex_arg(words).is_none()
}

#[cfg(unix)]
#[derive(Clone)]
struct Guard {
    args: check::Args,
    env: check::Env,
}

#[cfg(unix)]
impl Guard {
    fn probe(&self, stop: &AtomicBool) -> Result<(), Reason> {
        let deadline = Instant::now() + WAIT;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(Reason::CheckFailed);
            }
            match check::run(&self.args, io::empty(), &self.env) {
                check::Outcome::Allow => return Ok(()),
                check::Outcome::Deny(Reason::UnknownAgent) if Instant::now() < deadline => {
                    thread::sleep(Duration::from_millis(100));
                }
                check::Outcome::Deny(reason) => return Err(reason),
                check::Outcome::AllowAt(_) => return Err(Reason::CheckFailed),
            }
        }
    }
}

struct Rules {
    home: PathBuf,
    cwd: PathBuf,
}

impl Rules {
    fn new() -> Result<Self, Reason> {
        let home = std::env::var_os("CODEX_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::home_dir().map(|path| path.join(".codex")))
            .filter(|path| path.is_absolute())
            .ok_or(Reason::BadInput)?;
        let cwd = std::env::current_dir().map_err(failed)?;
        if cwd.to_str().is_none() {
            return Err(Reason::BadInput);
        }
        let rules = Self { home, cwd };
        rules.check(&rules.cwd).map_err(failed)?;
        Ok(rules)
    }

    fn check(&self, cwd: &Path) -> io::Result<()> {
        if !cwd.is_absolute() {
            return Err(invalid());
        }
        rules_absent(&self.home.join("rules"))?;
        #[cfg(unix)]
        rules_absent(Path::new("/etc/codex/rules"))?;
        #[cfg(windows)]
        windows::check_system_rules()?;
        let resolved = cwd.canonicalize()?;
        for ancestor in cwd.ancestors().chain(resolved.ancestors()) {
            rules_absent(&ancestor.join(".codex/rules"))?;
        }
        Ok(())
    }
}

fn rules_absent(folder: &Path) -> io::Result<()> {
    rules_absent_depth(folder, 16)
}

fn rules_absent_depth(folder: &Path, remaining: usize) -> io::Result<()> {
    let metadata = match fs::symlink_metadata(folder) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    #[cfg(windows)]
    if windows::is_reparse(&metadata) {
        return Err(invalid());
    }
    if !metadata.is_dir() || remaining == 0 {
        return Err(invalid());
    }
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        #[cfg(windows)]
        if windows::is_reparse(&fs::symlink_metadata(entry.path())?) {
            return Err(invalid());
        }
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            return Err(invalid());
        }
        let path = entry.path();
        if file_type.is_dir() {
            rules_absent_depth(&path, remaining - 1)?;
        } else if path.extension().is_some_and(|extension| {
            if cfg!(windows) {
                extension.eq_ignore_ascii_case("rules")
            } else {
                extension == "rules"
            }
        }) {
            return Err(invalid());
        }
    }
    Ok(())
}

#[cfg(unix)]
fn signal_watcher() -> io::Result<Arc<AtomicBool>> {
    let mut signals = SigSet::empty();
    for signal in [Signal::SIGHUP, Signal::SIGTERM, Signal::SIGINT] {
        signals.add(signal);
    }
    signals.thread_block()?;
    let stop = Arc::new(AtomicBool::new(false));
    let watcher = Arc::clone(&stop);
    thread::Builder::new().spawn(move || {
        let _ = signals.wait();
        watcher.store(true, Ordering::Relaxed);
    })?;
    Ok(stop)
}

#[cfg(unix)]
struct SocketDir(PathBuf);

#[cfg(unix)]
impl SocketDir {
    fn socket_path(&self) -> PathBuf {
        self.0.join("app.sock")
    }
    fn bind() -> io::Result<(Self, UnixListener)> {
        let path = Path::new("/tmp").join(format!("tauminus-codex-{}", sys::random_hex(16)?));
        DirBuilder::new().mode(0o700).create(&path)?;
        let dir = Self(path);
        let listener = sys::with_umask(0o177, || UnixListener::bind(dir.0.join("app.sock")))?;
        listener.set_nonblocking(true)?;
        Ok((dir, listener))
    }
}

#[cfg(unix)]
impl Drop for SocketDir {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.0.join("app.sock"));
        let _ = fs::remove_dir(&self.0);
    }
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run_session(
    executable: &Path,
    args: &[OsString],
    rules: Rules,
    approval: ApprovalPath,
    stop: &AtomicBool,
) -> io::Result<ExitCode> {
    let (directory, listener) = SocketDir::bind()?;
    let (mut server, initialized, disabled_mcp) =
        start_server(executable, &rules, &approval, stop)?;
    let endpoint = format!("unix://{}", directory.socket_path().display());
    let mut tui = Process(
        // A remote resume rejects permission overrides on the TUI. Its
        // authoritative app server receives them and attests the thread.
        hardened(executable, &disabled_mcp, &approval, true)
            .args(["--remote", &endpoint])
            .args(args)
            .spawn()?,
    );
    let deadline = Instant::now() + approval.policy_wait();
    let stream = loop {
        if stop.load(Ordering::Relaxed)
            || Instant::now() >= deadline
            || server.process.0.try_wait()?.is_some()
            || tui.0.try_wait()?.is_some()
        {
            return Err(invalid());
        }
        match listener.accept() {
            Ok((stream, _)) if peer_matches(&stream, &tui.0)? => {
                stream.set_nonblocking(false)?;
                break stream;
            }
            Ok(_) => return Err(invalid()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL),
            Err(error) => return Err(error),
        }
    };
    drop(listener);
    #[cfg(windows)]
    drop(directory);
    let (input, send, events) = server.transport;
    let unguarded = matches!(approval, ApprovalPath::User);
    let (ended, end) = mpsc::sync_channel(1);
    thread::Builder::new().spawn(move || {
        let _ = ended.send(proxy::run(
            stream,
            input,
            send,
            &events,
            approval,
            rules,
            initialized,
        ));
    })?;
    let mut disconnected = None;
    let mut bridge_finished = false;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(invalid());
        }
        if bridge_finished {
            thread::sleep(POLL);
        } else {
            match end.recv_timeout(POLL) {
                Ok(Err(_)) | Err(mpsc::RecvTimeoutError::Disconnected) if unguarded => {
                    // Stop an in-flight turn before waiting for its TUI to exit.
                    let _ = server.process.0.kill();
                    return Err(invalid());
                }
                Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => bridge_finished = true,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
        if let Some(status) = tui.0.try_wait()? {
            return Ok(ExitCode::from(
                status
                    .code()
                    .and_then(|code| u8::try_from(code).ok())
                    .unwrap_or(1),
            ));
        }
        // A normal WebSocket close can precede the TUI restoring its terminal.
        if (bridge_finished || server.process.0.try_wait()?.is_some())
            && disconnected.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(500)
        {
            return Err(invalid());
        }
    }
}

#[cfg(unix)]
fn peer_matches(stream: &UnixStream, _tui: &Child) -> io::Result<bool> {
    Ok(sys::peer_uid(stream)? == sys::euid())
}

fn hardened(
    executable: &Path,
    disabled_mcp: &[String],
    approval: &ApprovalPath,
    remote_tui: bool,
) -> Command {
    let mut command = Command::new(executable);
    if !remote_tui || !matches!(approval, ApprovalPath::User) {
        for value in [
            r#"approval_policy="on-request""#,
            r#"approvals_reviewer="user""#,
            r#"sandbox_mode="read-only""#,
        ] {
            command.args(["-c", value]);
        }
    }
    for value in [
        r#"web_search="disabled""#,
        "notify=[]",
        "allow_login_shell=false",
    ] {
        command.args(["-c", value]);
    }
    if matches!(approval, ApprovalPath::User) {
        // The model can select an agent implementation independently of the
        // legacy multi_agent feature switches.
        command.args(["-c", "agents.enabled=false"]);
    }
    for feature in FEATURES {
        command.args(["-c", &format!("features.{feature}=false")]);
    }
    for name in disabled_mcp {
        command.args(["-c", &format!("mcp_servers.{name}.enabled=false")]);
    }
    command
}

struct Server {
    process: Process,
    transport: (
        ServerInput,
        SyncSender<proxy::Event>,
        Receiver<proxy::Event>,
    ),
}

#[cfg(unix)]
fn spawn_server(command: &mut Command) -> io::Result<(ServerInput, Process)> {
    let (input, server_stdin) = UnixStream::pair()?;
    server_stdin.shutdown(Shutdown::Write)?;
    let process = Process(
        command
            .stdin(Stdio::from(OwnedFd::from(server_stdin)))
            .spawn()?,
    );
    Ok((input, process))
}

fn start_server(
    executable: &Path,
    rules: &Rules,
    approval: &ApprovalPath,
    stop: &AtomicBool,
) -> io::Result<(Server, Value, Vec<String>)> {
    let mut disabled = Vec::new();
    for attempt in 0..=1 {
        let mut command = hardened(executable, &disabled, approval, false);
        command
            .args(["app-server", "--stdio"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (input, mut process) = spawn_server(&mut command)?;
        let mut output = BufReader::new(process.0.stdout.take().ok_or_else(invalid)?);
        let (send, events) = mpsc::sync_channel(8);
        let reader = send.clone();
        thread::Builder::new().spawn(move || {
            loop {
                let result = history::read_rpc(&mut output);
                let done = result.is_err();
                if reader.send(proxy::Event::Server(result)).is_err() || done {
                    return;
                }
            }
        })?;
        let deadline = Instant::now() + approval.policy_wait();
        let initialized = startup_rpc(
            &input,
            &events,
            stop,
            deadline,
            1,
            "initialize",
            &json!({"clientInfo":{"name":"codex-tui","version":"0.172.0"},
                "capabilities":{"experimentalApi":true}}),
        )?;
        if !approval.accepts_server(&initialized["userAgent"]) {
            return Err(invalid());
        }
        write_rpc(&input, &json!({"method":"initialized"}), deadline)?;
        let config = startup_rpc(
            &input,
            &events,
            stop,
            deadline,
            2,
            "config/read",
            &config_params(&rules.cwd),
        )?;
        let requirements = startup_rpc(
            &input,
            &events,
            stop,
            deadline,
            3,
            "configRequirements/read",
            &json!({}),
        )?;
        if !no_requirements(&requirements) {
            return Err(invalid());
        }
        let enabled = enabled_mcp(&config, approval)?;
        if enabled.is_empty() {
            return Ok((
                Server {
                    process,
                    transport: (input, send, events),
                },
                initialized,
                disabled,
            ));
        }
        if attempt == 1 {
            return Err(invalid());
        }
        disabled = enabled;
    }
    Err(invalid())
}

fn startup_rpc(
    input: &ServerInput,
    events: &Receiver<proxy::Event>,
    stop: &AtomicBool,
    deadline: Instant,
    id: u8,
    method: &str,
    params: &Value,
) -> io::Result<Value> {
    write_rpc(
        input,
        &json!({"id":id, "method":method, "params":params}),
        deadline,
    )?;
    while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
        match events.recv_timeout(POLL) {
            Ok(proxy::Event::Server(Ok(history::Packet::Message(message))))
                if message["id"] == id =>
            {
                return message.get("result").cloned().ok_or_else(invalid);
            }
            Ok(proxy::Event::Server(Ok(history::Packet::Message(message))))
                if message.get("id").is_none() => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            _ => return Err(invalid()),
        }
    }
    Err(invalid())
}

fn config_params(cwd: &Path) -> Value {
    json!({"includeLayers":true, "cwd":cwd})
}

fn no_requirements(result: &Value) -> bool {
    result.get("requirements") == Some(&Value::Null)
}

fn enabled_mcp(result: &Value, approval: &ApprovalPath) -> io::Result<Vec<String>> {
    let config = result.get("config").ok_or_else(invalid)?;
    let layers = result["layers"].as_array().ok_or_else(invalid)?;
    if (matches!(approval, ApprovalPath::User) && config["agents"]["enabled"] != false)
        || config["approval_policy"] != "on-request"
        || config["approvals_reviewer"] != "user"
        || config["sandbox_mode"] != "read-only"
        || config["web_search"] != "disabled"
        || config["allow_login_shell"] != false
        || !config["notify"].as_array().is_some_and(Vec::is_empty)
        || FEATURES
            .iter()
            .any(|feature| config["features"][feature] != false)
        || layers.iter().any(unsafe_managed_layer)
    {
        return Err(invalid());
    }
    let servers = config["mcp_servers"].as_object().ok_or_else(invalid)?;
    servers
        .iter()
        .filter(|(_, server)| server["enabled"] != false)
        .map(|(name, server)| {
            if name.is_empty()
                || !name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                || !server.is_object()
            {
                return Err(invalid());
            }
            Ok(name.clone())
        })
        .collect()
}

fn unsafe_managed_layer(layer: &Value) -> bool {
    let kind = layer["name"]["type"].as_str();
    if matches!(
        kind,
        Some("sessionFlags" | "user" | "project" | "packagedDefaults")
    ) {
        return false;
    }
    let Some(config) = layer["config"].as_object() else {
        return true;
    };
    [
        "exec_policy",
        "execpolicy",
        "rules",
        "hooks",
        "approval_policy",
        "approvals_reviewer",
    ]
    .into_iter()
    .any(|field| {
        config.get(field).is_some_and(|value| match value {
            Value::Null => false,
            Value::Object(values) => !values.is_empty(),
            Value::Array(values) => !values.is_empty(),
            _ => true,
        })
    })
}

fn write_rpc(out: &ServerInput, message: &Value, deadline: Instant) -> io::Result<()> {
    let mut body = serde_json::to_vec(message).map_err(|_| invalid())?;
    if body.len() >= websocket::MAX_MESSAGE {
        return Err(invalid());
    }
    body.push(b'\n');
    #[cfg(unix)]
    {
        check::Deadline::new(out, deadline).write_all(&body)
    }
    #[cfg(windows)]
    {
        out.write(body, deadline)
    }
}

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use nix::sys::socket::{setsockopt, sockopt::SndBuf};
    use std::io::Read;

    #[test]
    fn app_server_that_stops_reading_cannot_hold_a_policy_deadline_open() {
        let (input, mut stalled) = UnixStream::pair().unwrap();
        setsockopt(&input, SndBuf, &4096).unwrap();
        let message = json!({"fixture": "x".repeat(128 * 1024)});
        let (send, done) = mpsc::channel();
        thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_millis(250);
            let _ = send.send(write_rpc(&input, &message, deadline));
        });
        let error = done
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap_err();
        assert!(matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ));
        let mut prefix = Vec::new();
        stalled.read_to_end(&mut prefix).unwrap();
        assert!(prefix.starts_with(b"{") && !prefix.ends_with(b"\n"));
    }
}
