// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Guarded app-server startup and process ownership for Codex 0.172.0.
#![expect(
    clippy::disallowed_methods,
    reason = "the host helper has no async runtime"
)]

mod proxy;
mod websocket;

use std::ffi::OsString;
use std::fs::{self, DirBuilder};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::DirBuilderExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::{SigSet, Signal};
use serde_json::{Value, json};
use tauminus_domain::agent_launch::is_plain_path;

use crate::{check, reason::Reason, sys, wire::Key};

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
    run_session(executable, args, rules, guard, &stop).map_err(failed)
}

fn failed<T>(_error: T) -> Reason {
    Reason::CheckFailed
}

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

#[derive(Clone)]
struct Guard {
    args: check::Args,
    env: check::Env,
}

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
        rules_absent(Path::new("/etc/codex/rules"))?;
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
    if !metadata.is_dir() || remaining == 0 {
        return Err(invalid());
    }
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            return Err(invalid());
        }
        let path = entry.path();
        if file_type.is_dir() {
            rules_absent_depth(&path, remaining - 1)?;
        } else if path
            .extension()
            .is_some_and(|extension| extension == "rules")
        {
            return Err(invalid());
        }
    }
    Ok(())
}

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

struct SocketDir(PathBuf);

impl SocketDir {
    fn bind() -> io::Result<(Self, UnixListener)> {
        let path = Path::new("/tmp").join(format!("tauminus-codex-{}", sys::random_hex(16)?));
        DirBuilder::new().mode(0o700).create(&path)?;
        let dir = Self(path);
        let listener = sys::with_umask(0o177, || UnixListener::bind(dir.0.join("app.sock")))?;
        listener.set_nonblocking(true)?;
        Ok((dir, listener))
    }
}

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
    guard: Guard,
    stop: &AtomicBool,
) -> io::Result<ExitCode> {
    let (directory, listener) = SocketDir::bind()?;
    let (mut server, initialized, disabled_mcp) = start_server(executable, &rules, stop)?;
    let endpoint = format!("unix://{}", directory.0.join("app.sock").display());
    let mut tui = Process(
        hardened(executable, &disabled_mcp)
            .args(["--remote", &endpoint])
            .args(args)
            .spawn()?,
    );
    let deadline = Instant::now() + WAIT;
    let stream = loop {
        if stop.load(Ordering::Relaxed)
            || Instant::now() >= deadline
            || server.process.0.try_wait()?.is_some()
            || tui.0.try_wait()?.is_some()
        {
            return Err(invalid());
        }
        match listener.accept() {
            Ok((stream, _)) if sys::peer_uid(&stream)? == sys::euid() => break stream,
            Ok(_) => return Err(invalid()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL),
            Err(error) => return Err(error),
        }
    };
    drop(listener);
    let (input, send, events) = server.transport;
    let bridge = thread::Builder::new()
        .spawn(move || proxy::run(stream, input, send, events, guard, rules, initialized))?;
    let mut disconnected = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            return Err(invalid());
        }
        if let Some(status) = tui.0.try_wait()? {
            return Ok(ExitCode::from(
                status
                    .code()
                    .and_then(|code| u8::try_from(code).ok())
                    .unwrap_or(1),
            ));
        }
        // A normal WebSocket close drops the app-server's stdin before
        // the TUI finishes restoring its terminal and exits.
        if (bridge.is_finished() || server.process.0.try_wait()?.is_some())
            && disconnected.get_or_insert_with(Instant::now).elapsed() >= Duration::from_millis(500)
        {
            return Err(invalid());
        }
        thread::sleep(POLL);
    }
}

fn hardened(executable: &Path, disabled_mcp: &[String]) -> Command {
    let mut command = Command::new(executable);
    for value in [
        r#"approval_policy="on-request""#,
        r#"approvals_reviewer="user""#,
        r#"sandbox_mode="read-only""#,
        r#"web_search="disabled""#,
        "notify=[]",
        "allow_login_shell=false",
    ] {
        command.args(["-c", value]);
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
    transport: (ChildStdin, SyncSender<proxy::Event>, Receiver<proxy::Event>),
}

fn start_server(
    executable: &Path,
    rules: &Rules,
    stop: &AtomicBool,
) -> io::Result<(Server, Value, Vec<String>)> {
    let mut disabled = Vec::new();
    for attempt in 0..=1 {
        let mut process = Process(
            hardened(executable, &disabled)
                .args(["app-server", "--stdio"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()?,
        );
        let mut input = process.0.stdin.take().ok_or_else(invalid)?;
        let mut output = BufReader::new(process.0.stdout.take().ok_or_else(invalid)?);
        let (send, events) = mpsc::sync_channel(8);
        let reader = send.clone();
        thread::Builder::new().spawn(move || {
            loop {
                let result = read_rpc(&mut output);
                let done = result.is_err();
                if reader.send(proxy::Event::Server(result)).is_err() || done {
                    return;
                }
            }
        })?;
        let deadline = Instant::now() + WAIT;
        let initialized = startup_rpc(
            &mut input,
            &events,
            stop,
            deadline,
            1,
            "initialize",
            &json!({"clientInfo":{"name":"codex-tui","version":"0.172.0"},
                "capabilities":{"experimentalApi":true}}),
        )?;
        if !initialized["userAgent"]
            .as_str()
            .is_some_and(|agent| agent.starts_with("codex-tui/0.172.0 "))
        {
            return Err(invalid());
        }
        write_rpc(&mut input, &json!({"method":"initialized"}))?;
        let config = startup_rpc(
            &mut input,
            &events,
            stop,
            deadline,
            2,
            "config/read",
            &config_params(&rules.cwd),
        )?;
        let requirements = startup_rpc(
            &mut input,
            &events,
            stop,
            deadline,
            3,
            "configRequirements/read",
            &json!({}),
        )?;
        if requirements.get("requirements") != Some(&Value::Null) {
            return Err(invalid());
        }
        let enabled = enabled_mcp(&config)?;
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
    input: &mut ChildStdin,
    events: &Receiver<proxy::Event>,
    stop: &AtomicBool,
    deadline: Instant,
    id: u8,
    method: &str,
    params: &Value,
) -> io::Result<Value> {
    write_rpc(input, &json!({"id":id, "method":method, "params":params}))?;
    while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
        match events.recv_timeout(POLL) {
            Ok(proxy::Event::Server(Ok(message))) if message["id"] == id => {
                return message.get("result").cloned().ok_or_else(invalid);
            }
            Ok(proxy::Event::Server(Ok(message))) if message.get("id").is_none() => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            _ => return Err(invalid()),
        }
    }
    Err(invalid())
}

fn config_params(cwd: &Path) -> Value {
    json!({"includeLayers":true, "cwd":cwd})
}

fn enabled_mcp(result: &Value) -> io::Result<Vec<String>> {
    let config = result.get("config").ok_or_else(invalid)?;
    let layers = result["layers"].as_array().ok_or_else(invalid)?;
    if config["approval_policy"] != "on-request"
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

fn read_rpc(input: &mut impl BufRead) -> io::Result<Value> {
    let mut line = Vec::new();
    (&mut *input)
        .take((websocket::MAX_MESSAGE + 1) as u64)
        .read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') || line.len() > websocket::MAX_MESSAGE {
        return Err(invalid());
    }
    serde_json::from_slice(&line).map_err(|_| invalid())
}

fn write_rpc(out: &mut ChildStdin, message: &Value) -> io::Result<()> {
    let body = serde_json::to_vec(message).map_err(|_| invalid())?;
    if body.len() >= websocket::MAX_MESSAGE {
        return Err(invalid());
    }
    out.write_all(&body)?;
    out.write_all(b"\n")
}

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}
