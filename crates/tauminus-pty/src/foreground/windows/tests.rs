// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The Win32 system calls on this machine's own processes. No
//! administrator right is needed.

use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use tauminus_app::ports::{ForegroundProbe, ForegroundRead};

use super::super::probe::{Probe, split_command_line};
use super::*;

const WAIT: Duration = Duration::from_secs(20);
const QUIET: Duration = Duration::from_millis(400);

/// `cmd.exe /d /c <command>` with no window and no inherited input.
fn cmd(command: &str) -> Child {
    Command::new("cmd.exe")
        .args(["/d", "/c", command])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("cmd.exe starts")
}

fn identity(system: &Win32, child: &Child) -> ProcessIdentity {
    let created = system
        .inspect(child.id(), false)
        .expect("inspectable")
        .created;
    ProcessIdentity::new(child.id(), created)
}

/// An exit callback that reports on a channel, as the observer's only signals.
fn signal() -> (ExitCallback, mpsc::Receiver<()>) {
    let (sender, receiver) = mpsc::channel();
    (
        Box::new(move || {
            let _ = sender.send(());
        }),
        receiver,
    )
}

#[test]
fn inspection_reads_the_image_and_the_command_line() {
    let system = Win32::default();
    let mut child = cmd("ping -n 30 127.0.0.1 \"a b\" >nul");
    let found = system.inspect(child.id(), true).unwrap();
    assert!(
        found.image.to_ascii_lowercase().ends_with("\\cmd.exe"),
        "{}",
        found.image
    );
    let arguments = split_command_line(found.command_line.as_deref().unwrap());
    assert!(
        arguments
            .iter()
            .any(|a| a.contains("\"a b\"") || a == "a b"),
        "{arguments:?}"
    );
    assert!(
        system
            .inspect(child.id(), false)
            .unwrap()
            .command_line
            .is_none()
    );
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(system.inspect(child.id(), false), Err(Refused::Gone));
}

#[test]
fn the_exit_wait_fires_once_when_the_process_ends() {
    let system = Win32::default();
    let mut child = cmd("ping -n 2 127.0.0.1 >nul");
    let (exited, fired) = signal();
    let watch = system.watch(identity(&system, &child), exited).unwrap();
    fired.recv_timeout(WAIT).expect("the wait fires at exit");
    assert!(fired.recv_timeout(QUIET).is_err(), "at most once");
    drop(watch);
    child.wait().unwrap();
}

#[test]
fn a_gone_or_reused_process_cannot_be_watched() {
    let system = Win32::default();
    let mut child = cmd("ping -n 30 127.0.0.1 >nul");
    let real = identity(&system, &child);
    // The same id with another start time is another process.
    let other = ProcessIdentity::new(real.pid(), real.started() + 1);
    let (exited, fired) = signal();
    assert!(matches!(
        system.watch(other, exited),
        Err(ExitWatchError::Gone)
    ));
    child.kill().unwrap();
    child.wait().unwrap();
    let (exited, _) = signal();
    assert!(matches!(
        system.watch(real, exited),
        Err(ExitWatchError::Gone)
    ));
    assert!(
        fired.recv_timeout(QUIET).is_err(),
        "a refused wait never fires"
    );
}

#[test]
fn a_wait_dropped_before_the_exit_never_fires() {
    let system = Win32::default();
    let mut child = cmd("ping -n 30 127.0.0.1 >nul");
    let (exited, fired) = signal();
    let watch = system.watch(identity(&system, &child), exited).unwrap();
    drop(watch);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(fired.recv_timeout(QUIET).is_err());
}

/// Drops race exits: every wait fires at most once, and dropping never
/// returns while a callback could still run.
#[test]
fn waits_dropped_while_their_processes_exit_fire_at_most_once() {
    let system = Win32::default();
    let mut fired_total = 0;
    for round in 0..40 {
        let mut child = cmd("exit 0");
        let Ok(created) = system.inspect(child.id(), false).map(|i| i.created) else {
            // Already gone before it could be read.
            child.wait().unwrap();
            continue;
        };
        let (exited, fired) = signal();
        let watch = system.watch(ProcessIdentity::new(child.id(), created), exited);
        if round % 2 == 0 {
            child.wait().unwrap();
        }
        drop(watch);
        let _ = child.wait();
        let count = fired.try_iter().count();
        assert!(count <= 1, "round {round}: {count}");
        fired_total += count;
    }
    // Some rounds saw the exit before the drop.
    assert!(fired_total > 0);
}

/// A drop during the callback returns only once the callback has.
#[test]
fn dropping_a_wait_waits_for_its_running_callback() {
    let system = Win32::default();
    let mut child = cmd("ping -n 30 127.0.0.1 >nul");
    let (entered, running) = mpsc::channel();
    let (release, held) = mpsc::channel::<()>();
    let (done, finished) = mpsc::channel();
    let left = done.clone();
    let watch = system
        .watch(
            identity(&system, &child),
            Box::new(move || {
                entered.send(()).unwrap();
                // Bounded, so a failing test cannot hang on the drop.
                let _ = held.recv_timeout(WAIT);
                let _ = left.send("callback");
            }),
        )
        .unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    running.recv_timeout(WAIT).expect("the callback runs");
    let dropper = std::thread::spawn(move || {
        drop(watch);
        let _ = done.send("drop");
    });
    assert!(
        finished.recv_timeout(QUIET).is_err(),
        "the drop returned while the callback ran"
    );
    release.send(()).unwrap();
    assert_eq!(finished.recv_timeout(WAIT), Ok("callback"));
    assert_eq!(finished.recv_timeout(WAIT), Ok("drop"));
    dropper.join().unwrap();
}

#[test]
fn a_failed_version_read_is_not_remembered() {
    let system = Win32::default();
    let windows = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
    let missing = format!("{windows}\\no-such-dir\\claude.exe");
    assert_eq!(system.signed_product(&missing), None);
    assert!(system.signed.lock().unwrap().is_empty());
    // A resource that was read and names another product is.
    let cmd = format!("{windows}\\System32\\cmd.exe");
    assert_eq!(system.signed_product(&cmd), None);
    assert_eq!(system.signed.lock().unwrap().get(&cmd), Some(&None));
}

/// A child shares its parent's console; a program started with one of its
/// own, as `Start-Process` does, has another.
#[tokio::test]
async fn a_console_is_shared_with_children_and_with_no_other_window() {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
    let system = Win32::default();
    // A console with no window to flash on the screen.
    let start = || {
        Command::new("cmd.exe")
            .args(["/d", "/c", "ping -n 30 127.0.0.1 >nul"])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap()
    };
    let console = |pid| system.inspect(pid, false).ok()?.console;
    let (mut one, mut two) = (start(), start());
    let started = std::time::Instant::now();
    let (ping, other) = loop {
        let list = system.processes().unwrap();
        let ping = list
            .iter()
            .find(|p| p.parent == one.id() && p.name.eq_ignore_ascii_case("ping.exe"));
        if let Some(ping) = ping
            && let (Some(ping), Some(other)) = (console(ping.pid), console(two.id()))
        {
            break (ping, other);
        }
        assert!(started.elapsed() < WAIT, "no ping on a console");
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    assert_eq!(console(one.id()), Some(ping));
    assert_ne!(other, ping);
    for child in [&mut one, &mut two] {
        child.kill().unwrap();
        child.wait().unwrap();
    }
}

#[test]
fn only_a_vendor_signed_claude_is_claude_code() {
    let system = Win32::default();
    let windows = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
    assert_eq!(
        system.signed_product(&format!("{windows}\\System32\\cmd.exe")),
        None
    );
    // A share is never opened for its version resource.
    assert_eq!(system.signed_product(r"\\127.0.0.1\c$\claude.exe"), None);
    let home = std::env::var("USERPROFILE").unwrap_or_default();
    let claude = format!("{home}\\.local\\bin\\claude.exe");
    if std::path::Path::new(&claude).exists() {
        assert_eq!(
            system.signed_product(&claude),
            Some(AgentProduct::ClaudeCode)
        );
    }
}

#[tokio::test]
async fn a_real_shell_reads_idle_then_busy_then_unknown() {
    let probe = Probe::new(Win32::default());
    // A shell at its prompt: `cmd /k` with its input held open.
    let mut shell = Command::new("cmd.exe")
        .args(["/d", "/q", "/k"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let lease = probe.register(shell.id()).unwrap();
    assert_eq!(probe.read(&[lease.root()]), [ForegroundRead::NoForeground]);
    // A program it starts is something else in front.
    let mut busy = cmd("ping -n 30 127.0.0.1 >nul");
    let lease_busy = probe.register(busy.id()).unwrap();
    // `cmd` starts `ping` once it has parsed its line.
    let start = std::time::Instant::now();
    loop {
        let reads = probe.read(&[lease.root(), lease_busy.root()]);
        if reads == [ForegroundRead::NoForeground, ForegroundRead::OtherProcess] {
            break;
        }
        assert!(start.elapsed() < WAIT, "{reads:?}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    busy.kill().unwrap();
    busy.wait().unwrap();
    shell.kill().unwrap();
    shell.wait().unwrap();
    assert_eq!(
        probe.read(&[lease.root()]),
        [ForegroundRead::Unavailable(Unavailable::RootUnknown)]
    );
}

/// Real PowerShell panes on `ConPTY`, typed into as a person would, read
/// through the adapter the app uses. They need Claude Code and Codex
/// installed (`claude` on `PATH`, Codex from npm as `codex.cmd`) and start
/// no prompt: each agent is left with Ctrl+C before it is asked anything.
mod conpty {
    use std::sync::{Arc, Mutex};
    use std::time::Instant;

    use tauminus_app::ports::{
        Candidate, PtyLauncher, TerminalEvent, TerminalInput, TerminalStream,
    };
    use tauminus_domain::{LocalShell, TerminalSize};

    use super::*;
    use crate::NativePtyLauncher;

    struct Pane {
        stream: TerminalStream,
        root: tauminus_app::ports::ProbeRoot,
        probe: Arc<dyn ForegroundProbe>,
        output: Arc<Mutex<Vec<u8>>>,
    }

    impl Pane {
        async fn open() -> Self {
            let dir = std::env::temp_dir().join(format!("tauminus-probe-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let shell = LocalShell {
                program: Some("powershell.exe".into()),
                args: vec!["-NoLogo".into(), "-NoProfile".into()],
                cwd: Some(dir),
                env: Vec::new(),
                integration: true,
                typed: true,
            };
            let mut stream = NativePtyLauncher
                .launch(&shell, TerminalSize::default())
                .unwrap();
            let root = stream
                .terminator
                .probe_root()
                .expect("a typed-in shell has a root");
            let output = Arc::new(Mutex::new(Vec::new()));
            let sink = Arc::clone(&output);
            let replies = stream.input.clone();
            let mut events = std::mem::replace(&mut stream.events, tokio::sync::mpsc::channel(1).1);
            // Answers cursor position requests as a terminal does: `ConPTY`
            // waits for one before the shell starts, and TUIs ask too.
            tokio::spawn(async move {
                while let Some(event) = events.recv().await {
                    if let TerminalEvent::Output(chunk) = event {
                        let asks = chunk.windows(4).filter(|w| *w == b"\x1b[6n").count();
                        sink.lock().unwrap().extend(chunk);
                        for _ in 0..asks {
                            let _ = replies
                                .send(TerminalInput::Data(b"\x1b[1;1R".to_vec()))
                                .await;
                        }
                    }
                }
            });
            let pane = Self {
                stream,
                root,
                probe: crate::local_probe(),
                output,
            };
            pane.until("an idle prompt", |r| *r == ForegroundRead::NoForeground)
                .await;
            pane
        }

        async fn type_line(&self, line: &str) {
            self.send(&format!("{line}\r")).await;
        }

        async fn send(&self, text: &str) {
            self.stream
                .input
                .send(TerminalInput::Data(text.as_bytes().to_vec()))
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "the pane closed; screen {:?}",
                        String::from_utf8_lossy(&self.output.lock().unwrap())
                    )
                });
        }

        fn read(&self) -> ForegroundRead {
            self.probe.read(&[self.root]).remove(0)
        }

        async fn until(
            &self,
            what: &str,
            done: impl Fn(&ForegroundRead) -> bool,
        ) -> ForegroundRead {
            let start = Instant::now();
            loop {
                let read = self.read();
                if done(&read) {
                    return read;
                }
                assert!(
                    start.elapsed() < WAIT,
                    "no {what}: last {read:?}; screen {:?}",
                    String::from_utf8_lossy(&self.output.lock().unwrap())
                );
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }

        /// Reads for `period` and fails on any candidate.
        async fn never_a_candidate(&self, what: &str, period: Duration) -> Vec<ForegroundRead> {
            let start = Instant::now();
            let mut seen = Vec::new();
            while start.elapsed() < period {
                let read = self.read();
                assert!(
                    !matches!(read, ForegroundRead::Candidate(_)),
                    "{what}: {read:?}"
                );
                if seen.last() != Some(&read) {
                    seen.push(read);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            seen
        }

        /// Starts `line`, waits for `cli`, leaves it with Ctrl+C and checks
        /// its exit wait fires and the shell's prompt comes back.
        async fn run_agent(&self, line: &str, cli: &str) {
            self.type_line(line).await;
            let read = self
                .until(
                    cli,
                    |r| matches!(r, ForegroundRead::Candidate(c) if c.cli.as_str() == cli),
                )
                .await;
            let ForegroundRead::Candidate(Candidate { process, .. }) = read else {
                unreachable!()
            };
            let (exited, fired) = signal();
            let watch = self.probe.watch_exit(process, exited).unwrap();
            // Still the same run a moment later.
            tokio::time::sleep(Duration::from_millis(400)).await;
            assert!(matches!(self.read(), ForegroundRead::Candidate(c) if c.process == process));
            let start = Instant::now();
            while fired.try_recv().is_err() {
                assert!(start.elapsed() < WAIT, "{cli} did not leave on Ctrl+C");
                self.send("\x03").await;
                tokio::time::sleep(Duration::from_millis(600)).await;
            }
            drop(watch);
            self.until("the prompt back", |r| *r == ForegroundRead::NoForeground)
                .await;
        }
    }

    #[tokio::test]
    #[ignore = "needs Claude Code and Codex installed; run on Windows with --ignored"]
    async fn agents_typed_into_powershell_are_found_and_their_exits_seen() {
        let pane = Pane::open().await;
        // Straight from the shell, and through Codex's cmd shim and Node.
        pane.run_agent("claude", "claude-code").await;
        pane.run_agent("codex.cmd", "codex").await;
        pane.run_agent("cmd /c claude", "claude-code").await;
        // A delayed launch: the shell waits in-process first.
        pane.type_line("Start-Sleep -Milliseconds 1500; claude")
            .await;
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert_eq!(pane.read(), ForegroundRead::NoForeground);
        pane.run_agent("", "claude-code").await;
    }

    #[tokio::test]
    #[ignore = "needs Claude Code and Codex installed; run on Windows with --ignored"]
    async fn one_shot_runs_and_ordinary_commands_are_never_agents() {
        let pane = Pane::open().await;
        for line in [
            "claude --version",
            "claude --help",
            "codex.cmd --version",
            "codex.cmd --help",
        ] {
            pane.type_line(line).await;
            pane.never_a_candidate(line, Duration::from_secs(4)).await;
            pane.until("the prompt back", |r| *r == ForegroundRead::NoForeground)
                .await;
        }
        // Long one-shot servers: running, never agents, ended with Ctrl+C.
        for line in ["claude mcp serve", "codex.cmd app-server"] {
            pane.type_line(line).await;
            let seen = pane.never_a_candidate(line, Duration::from_secs(5)).await;
            assert!(
                seen.iter()
                    .any(|read| matches!(read, ForegroundRead::OneShot(_))),
                "{line}: {seen:?}"
            );
            let start = Instant::now();
            while pane.read() != ForegroundRead::NoForeground {
                assert!(start.elapsed() < WAIT, "{line} did not stop");
                pane.send("\x03").await;
                tokio::time::sleep(Duration::from_millis(600)).await;
            }
        }
        // A command that completes.
        pane.type_line("ping -n 3 127.0.0.1").await;
        pane.until("ping running", |r| *r == ForegroundRead::OtherProcess)
            .await;
        pane.until("ping done", |r| *r == ForegroundRead::NoForeground)
            .await;
    }

    impl Pane {
        /// Starts `line`, waits for `cli` and leaves it the ways TUIs take:
        /// Ctrl+C, twice; `/exit`; `/quit`; Escape then Ctrl+C; and last,
        /// ending its process. Never Ctrl+D: one that arrives after the TUI
        /// left ends the shell. Its exit wait must fire whichever way it
        /// went. Returns how it left and how long finding it took.
        async fn run_and_leave(&self, line: &str, cli: &str) -> (&'static str, Duration) {
            const WAYS: [(&str, &str); 5] = [
                ("Ctrl+C", "\x03"),
                ("Ctrl+C twice", "\x03\x03"),
                ("/exit", "/exit\r"),
                ("/quit", "/quit\r"),
                ("Escape, Ctrl+C", "\x1b\x03"),
            ];
            let typed = Instant::now();
            self.type_line(line).await;
            let read = self
                .until(
                    cli,
                    |r| matches!(r, ForegroundRead::Candidate(c) if c.cli.as_str() == cli),
                )
                .await;
            let found = typed.elapsed();
            let ForegroundRead::Candidate(Candidate { process, .. }) = read else {
                unreachable!()
            };
            let (exited, fired) = signal();
            let watch = self.probe.watch_exit(process, exited).unwrap();
            // Let it draw before asking it to leave.
            tokio::time::sleep(Duration::from_millis(1500)).await;
            assert!(matches!(self.read(), ForegroundRead::Candidate(c) if c.process == process));
            let mut how = "ended";
            // A key sent after it left reaches the shell: each waits up
            // to three seconds for the exit first.
            'ways: for (name, keys) in WAYS {
                for _ in 0..2 {
                    self.send(keys).await;
                    let sent = Instant::now();
                    while sent.elapsed() < Duration::from_secs(3) {
                        if fired.try_recv().is_ok() {
                            how = name;
                            break 'ways;
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
            if how == "ended" {
                let pid = process.pid().to_string();
                let _ = tokio::process::Command::new("taskkill.exe")
                    .args(["/T", "/F", "/PID", &pid])
                    .status()
                    .await;
                let start = Instant::now();
                while fired.try_recv().is_err() {
                    assert!(
                        start.elapsed() < WAIT,
                        "{cli}: no exit seen after ending it"
                    );
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
            drop(watch);
            // Anything a TUI left typed at the prompt goes with Ctrl+C.
            self.send("\x03").await;
            self.until("the prompt back", |r| *r == ForegroundRead::NoForeground)
                .await;
            (how, found)
        }
    }

    /// The expansion products (#1062 to #1077), each typed into a real
    /// PowerShell pane at once and behind a delay, left with Ctrl+C, and
    /// asked for `--help`. Needs every CLI on `PATH`; `TAUMINUS_PRODUCTS`
    /// (comma-separated ids) runs a subset. Sends no prompt.
    #[tokio::test]
    #[ignore = "needs the expansion CLIs installed; run on Windows with --ignored"]
    #[expect(
        clippy::print_stdout,
        reason = "the measurements are the output, read with --nocapture"
    )]
    async fn every_expansion_product_is_found_and_its_exit_seen() {
        const PRODUCTS: [(&str, &str); 16] = [
            ("hermes", "hermes"),
            ("pi", "pi"),
            ("omp", "omp"),
            ("opencode", "opencode"),
            ("gemini", "gemini-cli"),
            ("cursor-agent", "cursor"),
            ("copilot", "copilot-cli"),
            ("qwen", "qwen-code"),
            ("kiro-cli", "kiro-cli"),
            ("goose", "goose"),
            ("aider", "aider"),
            ("amp", "amp"),
            ("cline", "cline"),
            ("kilo", "kilo"),
            ("crush", "crush"),
            ("auggie", "auggie"),
        ];
        let only = std::env::var("TAUMINUS_PRODUCTS").unwrap_or_default();
        for (command, cli) in PRODUCTS {
            if !only.is_empty() && !only.split(',').any(|id| id == cli) {
                continue;
            }
            // A fresh pane each time: a TUI may leave its console's input
            // modes behind when it exits.
            let (left, found) = Pane::open().await.run_and_leave(command, cli).await;
            let (left_delayed, found_delayed) = Pane::open()
                .await
                .run_and_leave(&format!("Start-Sleep -Milliseconds 1500; {command}"), cli)
                .await;
            let pane = Pane::open().await;
            let help = format!("{command} --help");
            pane.type_line(&help).await;
            pane.never_a_candidate(&help, Duration::from_secs(4)).await;
            let start = Instant::now();
            while pane.read() != ForegroundRead::NoForeground {
                assert!(start.elapsed() < WAIT, "{help} did not end");
                pane.send("\x03").await;
                tokio::time::sleep(Duration::from_millis(600)).await;
            }
            println!(
                "PRODUCT {cli}: found in {found:?} (delayed launch {found_delayed:?}, 1.5 s of it the delay); left by {left} / {left_delayed}, exit seen both times; --help never a run"
            );
        }
    }

    /// What each installed agent CLI writes to its terminal from start to
    /// Ctrl+C with no prompt sent (#1049): every OSC by number, and what the
    /// status scanner reads from it. Writes the raw bytes to
    /// `TAUMINUS_CAPTURE_DIR/<id>.bin` when set.
    #[tokio::test]
    #[ignore = "needs the agent CLIs installed; run on Windows with --ignored"]
    #[expect(
        clippy::print_stdout,
        reason = "the captures are the output, read with --nocapture"
    )]
    async fn agent_output_with_no_prompt_carries_no_status_report() {
        use tauminus_domain::osc_status::{OscScanner, OscSignal};
        const CLIS: [(&str, &str); 2] = [("claude", "claude-code"), ("codex.cmd", "codex")];
        let dir = std::env::var_os("TAUMINUS_CAPTURE_DIR").map(std::path::PathBuf::from);
        for (command, cli) in CLIS {
            let pane = Pane::open().await;
            let before = pane.output.lock().unwrap().len();
            pane.type_line(command).await;
            pane.until(cli, |r| matches!(r, ForegroundRead::Candidate(_)))
                .await;
            tokio::time::sleep(Duration::from_secs(8)).await;
            let start = Instant::now();
            while pane.read() != ForegroundRead::NoForeground {
                assert!(start.elapsed() < WAIT, "{cli} did not leave");
                pane.send("\x03").await;
                tokio::time::sleep(Duration::from_millis(600)).await;
            }
            let bytes = pane.output.lock().unwrap()[before..].to_vec();
            if let Some(dir) = &dir {
                std::fs::write(dir.join(format!("{cli}.bin")), &bytes).unwrap();
            }
            let mut numbers: Vec<String> = Vec::new();
            for at in memchr_osc(&bytes) {
                let rest = &bytes[at + 2..];
                let end = rest.iter().position(|b| !b.is_ascii_digit()).unwrap_or(0);
                let number = String::from_utf8_lossy(&rest[..end]).into_owned();
                if !numbers.contains(&number) {
                    numbers.push(number);
                }
            }
            let signals = OscScanner::new().feed(&bytes);
            let reports = signals
                .iter()
                .filter(|s| matches!(s, OscSignal::Status(_)))
                .count();
            println!(
                "CAPTURE {cli}: {} bytes; OSC numbers {numbers:?}; signals {signals:?}",
                bytes.len()
            );
            assert_eq!(reports, 0, "{cli}: a status report with no prompt sent");
        }
    }

    /// One step of a scripted session: what to send, then how long to wait,
    /// and the name of the phase that wait covers.
    struct Step {
        send: &'static str,
        wait: u64,
        phase: &'static str,
    }

    const fn step(send: &'static str, wait: u64, phase: &'static str) -> Step {
        Step { send, wait, phase }
    }

    /// What Claude Code and Codex write through short prompts (#1049): the
    /// folder trust question, an answer, a permission request that is
    /// refused, and an interrupted task. Sends paid prompts to the signed-in
    /// accounts, so it runs only with `TAUMINUS_PROMPTS=1`. Writes each
    /// session's bytes to `TAUMINUS_CAPTURE_DIR/<id>-prompts.bin`, and the
    /// byte offset where each phase starts to `<id>-prompts.phases`.
    #[tokio::test]
    #[ignore = "sends paid prompts; set TAUMINUS_PROMPTS=1 and run with --ignored"]
    #[expect(
        clippy::print_stdout,
        reason = "the captures are the output, read with --nocapture"
    )]
    async fn agent_output_through_short_prompts() {
        use tauminus_domain::osc_status::OscScanner;
        const ENTER: &str = "\r";
        const ESC: &str = "\x1b";
        const DOWN: &str = "\x1b[B";
        // Folder trust is answered "Yes" (second choice); an update offer
        // is skipped with Escape, never accepted.
        let claude: &[Step] = &[
            // The default mode, whatever the user's own setting, so a write
            // asks for permission.
            step("claude --permission-mode default\r", 8, "trust question"),
            step(DOWN, 1, "trust choice"),
            step(ENTER, 8, "started"),
            step("Reply with just the word ok.", 1, "typed"),
            step(ENTER, 25, "answer"),
            step(
                "Create a file named probe.txt that contains ok.",
                1,
                "typed",
            ),
            step(ENTER, 30, "permission"),
            step(ESC, 6, "refused"),
            step(
                "Count from 1 to 400, one number per line, slowly.",
                1,
                "typed",
            ),
            step(ENTER, 6, "working"),
            step(ESC, 6, "interrupted"),
        ];
        let codex: &[Step] = &[
            step("codex.cmd\r", 10, "start"),
            step(ESC, 6, "first screen skipped"),
            step("Reply with just the word ok.", 1, "typed"),
            step(ENTER, 30, "answer"),
            step("Run the command: curl -s https://example.com", 1, "typed"),
            step(ENTER, 40, "permission"),
            step(ESC, 6, "refused"),
            step(
                "Count from 1 to 400, one number per line, slowly.",
                1,
                "typed",
            ),
            step(ENTER, 6, "working"),
            step(ESC, 6, "interrupted"),
        ];
        // `TAUMINUS_PROMPT_STEPS=n` runs only the first n steps, to look at
        // a screen before sending a prompt.
        let limit: usize = std::env::var("TAUMINUS_PROMPT_STEPS")
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(usize::MAX);
        if std::env::var_os("TAUMINUS_PROMPTS").is_none() {
            return;
        }
        let dir = std::env::var_os("TAUMINUS_CAPTURE_DIR").map(std::path::PathBuf::from);
        let only = std::env::var("TAUMINUS_PROMPT_CLIS").ok();
        for (cli, steps) in [("claude-code", claude), ("codex", codex)] {
            if only
                .as_deref()
                .is_some_and(|ids| !ids.split(',').any(|id| id == cli))
            {
                continue;
            }
            let pane = Pane::open().await;
            let before = pane.output.lock().unwrap().len();
            let mut phases = Vec::new();
            for Step { send, wait, phase } in steps.iter().take(limit) {
                pane.send(send).await;
                let at = pane.output.lock().unwrap().len() - before;
                phases.push(format!("{at} {phase}"));
                tokio::time::sleep(Duration::from_secs(*wait)).await;
            }
            let screen = pane.output.lock().unwrap()[before..].to_vec();
            let tail = &screen[screen.len().saturating_sub(1500)..];
            println!("SCREEN {cli}: {:?}", String::from_utf8_lossy(tail));
            let start = Instant::now();
            while pane.read() != ForegroundRead::NoForeground {
                assert!(start.elapsed() < WAIT, "{cli} did not leave");
                pane.send("\x03").await;
                tokio::time::sleep(Duration::from_millis(600)).await;
            }
            let bytes = pane.output.lock().unwrap()[before..].to_vec();
            if let Some(dir) = &dir {
                std::fs::write(dir.join(format!("{cli}-prompts.bin")), &bytes).unwrap();
                std::fs::write(dir.join(format!("{cli}-prompts.phases")), phases.join("\n"))
                    .unwrap();
            }
            let signals = OscScanner::new().feed(&bytes);
            println!(
                "CAPTURE {cli}: {} bytes; phases {phases:?}; signals {signals:?}",
                bytes.len()
            );
        }
    }

    /// Where each `ESC ]` starts in `bytes`.
    fn memchr_osc(bytes: &[u8]) -> Vec<usize> {
        bytes
            .windows(2)
            .enumerate()
            .filter(|(_, w)| *w == b"\x1b]")
            .map(|(at, _)| at)
            .collect()
    }
}
