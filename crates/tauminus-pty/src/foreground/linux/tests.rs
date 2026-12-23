// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Against this machine's `/proc` and pidfds.

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::*;

fn sleeper() -> Child {
    Command::new("sleep")
        .arg("30")
        .stdin(Stdio::null())
        .spawn()
        .expect("sleep runs")
}

fn identity_of(child: &Child) -> ProcessIdentity {
    let stat = Procfs.stat(child.id()).expect("the child is readable");
    ProcessIdentity::new(child.id(), stat.start)
}

/// Waits up to two seconds for `done` to hold.
fn eventually(done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        #[expect(clippy::disallowed_methods, reason = "a test thread polls a counter")]
        std::thread::sleep(Duration::from_millis(5));
    }
    done()
}

#[test]
fn a_process_reads_its_stat_executable_and_arguments() {
    let mut child = sleeper();
    // `spawn` returns once exec closes the parent's pipe, which is before
    // the new image's command line is in place.
    assert!(eventually(|| Procfs
        .arguments(child.id())
        .is_ok_and(|a| a == ["sleep", "30"])));
    let stat = Procfs.stat(child.id()).unwrap();
    assert_eq!(stat.pid, child.id());
    assert_eq!(stat.parent, std::process::id());
    assert!(stat.start > 0);
    let executable = Procfs.executable(child.id()).unwrap();
    assert!(executable.ends_with("/sleep"), "{executable}");
    assert_eq!(Procfs.arguments(child.id()).unwrap(), ["sleep", "30"]);
    let listed = Procfs.processes().unwrap();
    assert!(
        listed
            .iter()
            .any(|p| p.pid == child.id() && p.start == stat.start)
    );
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(Procfs.stat(child.id()), Err(Refused::Gone));
    assert_eq!(Procfs.executable(child.id()), Err(Refused::Gone));
}

#[test]
fn command_lines_split_on_nul_and_keep_empty_arguments() {
    assert_eq!(
        split_arguments(b"claude\0--resume\0"),
        ["claude", "--resume"]
    );
    assert_eq!(split_arguments(b"a\0\0b\0"), ["a", "", "b"]);
    assert_eq!(split_arguments(b"rewritten title"), ["rewritten title"]);
    assert_eq!(split_arguments(b""), Vec::<String>::new());
}

#[test]
fn the_exit_wait_fires_once_when_the_process_ends() {
    let mut child = sleeper();
    let fired = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&fired);
    let watch = Procfs
        .watch(
            identity_of(&child),
            Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .unwrap();
    assert_eq!(fired.load(Ordering::SeqCst), 0);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(eventually(|| fired.load(Ordering::SeqCst) == 1));
    drop(watch);
    assert_eq!(fired.load(Ordering::SeqCst), 1);
}

#[test]
fn a_wait_dropped_before_the_exit_never_fires() {
    let mut child = sleeper();
    let fired = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&fired);
    let watch = Procfs
        .watch(
            identity_of(&child),
            Box::new(move || {
                count.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .unwrap();
    drop(watch);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!eventually(|| fired.load(Ordering::SeqCst) != 0));
}

#[test]
fn waits_dropped_while_their_processes_exit_fire_at_most_once() {
    let fired = Arc::new(AtomicUsize::new(0));
    for _ in 0..40 {
        let mut child = sleeper();
        let count = Arc::clone(&fired);
        let watch = Procfs
            .watch(
                identity_of(&child),
                Box::new(move || {
                    count.fetch_add(1, Ordering::SeqCst);
                }),
            )
            .unwrap();
        let before = fired.load(Ordering::SeqCst);
        child.kill().unwrap();
        drop(watch);
        // Once the drop returns, no callback can run any more.
        let after = fired.load(Ordering::SeqCst);
        assert!(after - before <= 1);
        child.wait().unwrap();
        assert_eq!(fired.load(Ordering::SeqCst), after);
    }
}

/// A wait without a pidfd, as on Linux before 5.3 (#1125).
fn fallback(child: &Child, fired: &Arc<AtomicUsize>) -> Box<dyn ExitWatch> {
    let count = Arc::clone(fired);
    watch_with(
        identity_of(child),
        None,
        Box::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }),
    )
    .unwrap()
}

#[test]
fn without_a_pidfd_the_wait_fires_once_for_an_exit_and_a_zombie() {
    // Reaped: the entry is gone.
    let mut child = sleeper();
    let fired = Arc::new(AtomicUsize::new(0));
    let watch = fallback(&child, &fired);
    assert_eq!(fired.load(Ordering::SeqCst), 0);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(eventually(|| fired.load(Ordering::SeqCst) == 1));
    drop(watch);
    assert_eq!(fired.load(Ordering::SeqCst), 1);

    // Not reaped yet: a zombie has ended too.
    let mut child = sleeper();
    let fired = Arc::new(AtomicUsize::new(0));
    let watch = fallback(&child, &fired);
    child.kill().unwrap();
    assert!(eventually(|| fired.load(Ordering::SeqCst) == 1));
    drop(watch);
    child.wait().unwrap();
    assert_eq!(fired.load(Ordering::SeqCst), 1);
}

#[test]
fn without_a_pidfd_a_dropped_wait_never_fires_and_a_live_one_waits() {
    let mut child = sleeper();
    let fired = Arc::new(AtomicUsize::new(0));
    let watch = fallback(&child, &fired);
    // Several looks while it runs fire nothing.
    assert!(!eventually(|| fired.load(Ordering::SeqCst) != 0));
    drop(watch);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(!eventually(|| fired.load(Ordering::SeqCst) != 0));
}

/// What a look without a pidfd reads as an end: another start time on the
/// pid, or no entry. The process itself, running, is no end.
#[test]
fn a_look_ends_on_another_start_time_or_no_entry() {
    let mut child = sleeper();
    let identity = identity_of(&child);
    assert!(!ended(identity));
    let reused = ProcessIdentity::new(identity.pid(), identity.started() + 1);
    assert!(ended(reused));
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(ended(identity));
}

#[test]
fn a_gone_or_reused_process_cannot_be_watched() {
    let mut child = sleeper();
    let identity = identity_of(&child);
    let wrong = ProcessIdentity::new(identity.pid(), identity.started() + 1);
    assert!(matches!(
        Procfs.watch(wrong, Box::new(|| {})),
        Err(ExitWatchError::Gone)
    ));
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(matches!(
        Procfs.watch(identity, Box::new(|| {})),
        Err(ExitWatchError::Gone)
    ));
}

/// A real bash in a real PTY, with synthetic installs: copies of `sleep`
/// and `bash` placed where each vendor's installer puts its binary, so the
/// path is the only evidence (labelled synthetic in the PR). Run with
/// `--ignored`.
pub(super) mod pty {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use tauminus_app::ports::{
        Candidate, ForegroundProbe, ForegroundRead, ProbeRoot, PtyLauncher, TerminalEvent,
        TerminalInput, TerminalStream, Unavailable,
    };
    use tauminus_domain::{LocalShell, TerminalSize};

    use super::*;
    use crate::NativePtyLauncher;

    const WAIT: Duration = Duration::from_secs(15);

    fn install(home: &Path, from: &str, relative: &str) -> PathBuf {
        let path = home.join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(from, &path).unwrap();
        path
    }

    pub(super) struct Pane {
        stream: TerminalStream,
        root: ProbeRoot,
        pub(super) probe: Arc<dyn ForegroundProbe>,
        output: Arc<Mutex<Vec<u8>>>,
    }

    impl Pane {
        pub(super) async fn open(home: &Path) -> Self {
            let shell = LocalShell {
                program: Some("bash".into()),
                args: vec!["--norc".into(), "--noprofile".into()],
                cwd: Some(home.into()),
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
            let mut events = std::mem::replace(&mut stream.events, tokio::sync::mpsc::channel(1).1);
            tokio::spawn(async move {
                while let Some(event) = events.recv().await {
                    if let TerminalEvent::Output(chunk) = event {
                        sink.lock().unwrap().extend(chunk);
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

        pub(super) async fn send(&self, text: &str) {
            self.stream
                .input
                .send(TerminalInput::Data(text.as_bytes().to_vec()))
                .await
                .unwrap();
        }

        pub(super) async fn type_line(&self, line: &str) {
            self.send(&format!("{line}\r")).await;
        }

        pub(super) fn read(&self) -> ForegroundRead {
            self.probe.read(&[self.root]).remove(0)
        }

        pub(super) async fn until(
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
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }

        pub(super) async fn candidate(&self, cli: &str) -> ProcessIdentity {
            let read = self
                .until(
                    cli,
                    |r| matches!(r, ForegroundRead::Candidate(c) if c.cli.as_str() == cli),
                )
                .await;
            let ForegroundRead::Candidate(Candidate { process, .. }) = read else {
                unreachable!()
            };
            process
        }

        /// Reads for `period` and fails on any candidate.
        pub(super) async fn never_a_candidate(&self, what: &str, period: Duration) {
            let start = Instant::now();
            while start.elapsed() < period {
                let read = self.read();
                assert!(
                    !matches!(read, ForegroundRead::Candidate(_)),
                    "{what}: {read:?}"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }

    pub(super) fn signal() -> (ExitCallback, std::sync::mpsc::Receiver<()>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (
            Box::new(move || {
                let _ = tx.send(());
            }),
            rx,
        )
    }

    #[tokio::test]
    #[ignore = "starts bash in a PTY; run with --ignored"]
    async fn agents_typed_into_bash_are_found_suspended_and_their_exits_seen() {
        let home = tempfile::tempdir().unwrap();
        let claude = install(
            home.path(),
            "/bin/sleep",
            ".local/share/claude/versions/9.9.9",
        );
        let codex = install(
            home.path(),
            "/bin/sleep",
            ".codex/packages/standalone/releases/9.9.9-x86_64-unknown-linux-musl/bin/codex",
        );
        let claude_bash = install(
            home.path(),
            "/bin/bash",
            ".local/share/claude/versions/9.9.8",
        );
        let (claude, codex, claude_bash) = (
            claude.display().to_string(),
            codex.display().to_string(),
            claude_bash.display().to_string(),
        );
        let pane = Pane::open(home.path()).await;

        // An ordinary program, then the prompt again.
        pane.type_line("sleep 30").await;
        pane.until("sleep in front", |r| *r == ForegroundRead::OtherProcess)
            .await;
        pane.send("\x03").await;
        pane.until("the prompt", |r| *r == ForegroundRead::NoForeground)
            .await;

        // Each install found; its exit wait fires on Ctrl+C.
        for (line, cli) in [
            (format!("{claude} 30"), "claude-code"),
            (format!("{codex} 30"), "codex"),
        ] {
            pane.type_line(&line).await;
            let process = pane.candidate(cli).await;
            let (exited, fired) = signal();
            let watch = pane.probe.watch_exit(process, exited).unwrap();
            pane.send("\x03").await;
            let start = Instant::now();
            while fired.try_recv().is_err() {
                assert!(start.elapsed() < WAIT, "{cli}'s exit was not seen");
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            drop(watch);
            pane.until("the prompt", |r| *r == ForegroundRead::NoForeground)
                .await;
        }

        // A one-shot flag, a pipe and a script beside it are never a run.
        pane.type_line(&format!("{claude_bash} -p -c 'sleep 2; true'"))
            .await;
        pane.never_a_candidate("claude -p", Duration::from_secs(1))
            .await;
        pane.until("the prompt", |r| *r == ForegroundRead::NoForeground)
            .await;
        pane.type_line(&format!("{claude} 2 | cat")).await;
        pane.never_a_candidate("claude | cat", Duration::from_secs(1))
            .await;
        pane.until("the prompt", |r| *r == ForegroundRead::NoForeground)
            .await;

        // A pipeline's first command leads its group: once it exits, the
        // agent lives on in front of a group whose leader is gone.
        pane.type_line(&format!("true | {claude} 30")).await;
        let process = pane.candidate("claude-code").await;

        // Ctrl+Z stops it; `bg` resumes it in the background; `fg` brings
        // the same process back; only its end clears the prompt.
        pane.send("\x1a").await;
        pane.until("suspended", |r| {
            *r == ForegroundRead::Unavailable(Unavailable::Suspended)
        })
        .await;
        pane.type_line("bg").await;
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            pane.read(),
            ForegroundRead::Unavailable(Unavailable::Suspended)
        );
        pane.type_line("fg").await;
        assert_eq!(pane.candidate("claude-code").await, process);
        pane.send("\x03").await;
        pane.until("the prompt", |r| *r == ForegroundRead::NoForeground)
            .await;
    }

    #[tokio::test]
    #[ignore = "starts bash in a PTY; run with --ignored"]
    async fn two_identical_panes_each_see_only_their_own_run() {
        let home = tempfile::tempdir().unwrap();
        let claude = install(
            home.path(),
            "/bin/sleep",
            ".local/share/claude/versions/9.9.9",
        )
        .display()
        .to_string();
        let left = Pane::open(home.path()).await;
        let right = Pane::open(home.path()).await;
        left.type_line(&format!("{claude} 30")).await;
        let found = left.candidate("claude-code").await;
        right
            .never_a_candidate("the other pane", Duration::from_millis(500))
            .await;
        assert_eq!(right.read(), ForegroundRead::NoForeground);
        right.type_line(&format!("{claude} 30")).await;
        let other = right.candidate("claude-code").await;
        assert_ne!(found, other);
        assert_eq!(left.candidate("claude-code").await, found);
        left.send("\x03").await;
        right.send("\x03").await;
        left.until("the prompt", |r| *r == ForegroundRead::NoForeground)
            .await;
        right
            .until("the prompt", |r| *r == ForegroundRead::NoForeground)
            .await;
    }
}

/// The installed agent CLIs themselves, for the release measurements of
/// #1051: each started ten times at once and ten times behind a one-second
/// `sleep`, in a fresh folder, then left with Ctrl+C. Reports detection
/// (Enter, or the end of the delay, to the first candidate) and removal
/// (the last Ctrl+C to the exit wait firing). Needs `claude` and `codex` on
/// `PATH` and `TAUMINUS_NATIVE_AGENTS=1`; sends no prompt.
mod native {
    use super::pty::{Pane, signal};
    use super::*;
    use tauminus_app::ports::ForegroundRead;

    async fn launch(pane: &Pane, line: &str, cli: &str, delay: Duration) -> (Duration, Duration) {
        let typed = Instant::now();
        pane.type_line(line).await;
        let process = pane.candidate(cli).await;
        let detected = typed.elapsed().saturating_sub(delay);
        let (exited, fired) = signal();
        let watch = pane.probe.watch_exit(process, exited).unwrap();
        let mut last = Instant::now();
        let start = Instant::now();
        while fired.try_recv().is_err() {
            assert!(
                start.elapsed() < Duration::from_secs(30),
                "{cli} did not leave"
            );
            pane.send("\x03").await;
            last = Instant::now();
            for _ in 0..25 {
                if fired.try_recv().is_ok() {
                    drop(watch);
                    let removed = last.elapsed();
                    pane.until("the prompt", |r| *r == ForegroundRead::NoForeground)
                        .await;
                    return (detected, removed);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
        drop(watch);
        let removed = last.elapsed();
        pane.until("the prompt", |r| *r == ForegroundRead::NoForeground)
            .await;
        (detected, removed)
    }

    fn p95(mut samples: Vec<Duration>) -> Duration {
        samples.sort();
        samples[(samples.len() * 95).div_ceil(100) - 1]
    }

    #[tokio::test]
    #[ignore = "runs the installed agent CLIs; set TAUMINUS_NATIVE_AGENTS=1"]
    #[expect(
        clippy::print_stdout,
        reason = "the measurements are the output, read with --nocapture"
    )]
    async fn installed_agents_are_found_and_their_exits_seen() {
        if std::env::var_os("TAUMINUS_NATIVE_AGENTS").is_none() {
            return;
        }
        let threads = || fs::read_dir("/proc/self/task").unwrap().count();
        let fds = || fs::read_dir("/proc/self/fd").unwrap().count();
        let home = tempfile::tempdir().unwrap();
        let pane = Pane::open(home.path()).await;
        let (threads_before, fds_before) = (threads(), fds());
        for (command, cli) in [("claude", "claude-code"), ("codex", "codex")] {
            let mut detection = Vec::new();
            let mut removal = Vec::new();
            for delayed in [false, true] {
                for _ in 0..10 {
                    let (line, delay) = if delayed {
                        (format!("sleep 1; {command}"), Duration::from_secs(1))
                    } else {
                        (command.to_owned(), Duration::ZERO)
                    };
                    let (found, removed) = launch(&pane, &line, cli, delay).await;
                    detection.push(found);
                    removal.push(removed);
                }
            }
            println!(
                "NATIVE {cli}: 20/20 found; detection p95 {:?} max {:?}; removal p95 {:?} max {:?}",
                p95(detection.clone()),
                detection.iter().max().unwrap(),
                p95(removal.clone()),
                removal.iter().max().unwrap(),
            );
            assert!(p95(detection) < Duration::from_secs(2));
            assert!(p95(removal) < Duration::from_secs(3));
        }
        // Every wait's thread and descriptors are gone.
        assert!(eventually(
            || threads() <= threads_before && fds() <= fds_before
        ));
        println!(
            "NATIVE cleanup: threads {threads_before} -> {}, fds {fds_before} -> {}",
            threads(),
            fds()
        );
    }

    /// Leaves whatever runs in the pane: Ctrl+C twice, Escape, then Ctrl+D,
    /// until the prompt reads again. False when it is still running after
    /// 20 seconds; the pane is then dropped, which hangs it up.
    async fn leave(pane: &Pane) -> bool {
        let start = Instant::now();
        let mut keys = ["\x03\x03", "\x1b", "\x04"].into_iter().cycle();
        while pane.read() != ForegroundRead::NoForeground {
            if start.elapsed() > Duration::from_secs(20) {
                return false;
            }
            let key = keys.next().unwrap();
            for byte in key.chars() {
                pane.send(&byte.to_string()).await;
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        true
    }

    /// The sixteen expansion products (#1062 to #1077, #1130), each typed into
    /// a fresh pane at once and behind a one-second `sleep`, then left with
    /// Ctrl+C; its `--help` must never be a run. A product whose Linux
    /// process carries no evidence the catalog accepts must never be a run
    /// either. Needs the CLIs on `PATH` and `TAUMINUS_NATIVE_AGENTS=1`;
    /// `TAUMINUS_PRODUCTS` limits the ids. Sends no prompt.
    #[tokio::test]
    #[ignore = "runs the installed agent CLIs; set TAUMINUS_NATIVE_AGENTS=1"]
    #[expect(
        clippy::print_stdout,
        reason = "the measurements are the output, read with --nocapture"
    )]
    async fn every_expansion_product_is_found_and_its_exit_seen() {
        // (command, id, found on Linux)
        const PRODUCTS: [(&str, &str, bool); 16] = [
            ("hermes", "hermes", false),
            ("pi", "pi", false),
            ("omp", "omp", false),
            ("opencode", "opencode", true),
            ("gemini", "gemini-cli", true),
            ("cursor-agent", "cursor", false),
            ("copilot", "copilot-cli", true),
            ("qwen", "qwen-code", true),
            ("kiro-cli", "kiro-cli", false),
            ("goose", "goose", false),
            ("aider", "aider", false),
            ("amp", "amp", true),
            ("cline", "cline", true),
            ("kilo", "kilo", true),
            ("crush", "crush", true),
            ("auggie", "auggie", true),
        ];
        if std::env::var_os("TAUMINUS_NATIVE_AGENTS").is_none() {
            return;
        }
        let only = std::env::var("TAUMINUS_PRODUCTS").ok();
        let home = tempfile::tempdir().unwrap();
        for (command, cli, found) in PRODUCTS {
            if only
                .as_deref()
                .is_some_and(|ids| !ids.split(',').any(|id| id == cli))
            {
                continue;
            }
            if !found {
                let pane = Pane::open(home.path()).await;
                pane.type_line(command).await;
                pane.never_a_candidate(cli, Duration::from_secs(5)).await;
                let read = pane.read();
                let left = leave(&pane).await;
                println!(
                    "PRODUCT {cli}: never a run; read {read:?} while it ran; left by keys {left}"
                );
                continue;
            }
            let mut times = Vec::new();
            for delayed in [false, true] {
                let pane = Pane::open(home.path()).await;
                let (line, delay) = if delayed {
                    (format!("sleep 1; {command}"), Duration::from_secs(1))
                } else {
                    (command.to_owned(), Duration::ZERO)
                };
                times.push(launch(&pane, &line, cli, delay).await);
                assert!(leave(&pane).await, "{cli}: the prompt did not return");
            }
            let pane = Pane::open(home.path()).await;
            pane.type_line(&format!("{command} --help </dev/null"))
                .await;
            pane.never_a_candidate("--help", Duration::from_secs(2))
                .await;
            assert!(leave(&pane).await, "{cli} --help did not end");
            println!(
                "PRODUCT {cli}: found in {:?} and {:?} after a delay; exit seen {:?} and {:?} \
                 after the last Ctrl+C; never for --help",
                times[0].0, times[1].0, times[0].1, times[1].1
            );
        }
    }

    /// A hundred verified waits registered and released, with no thread or
    /// descriptor left behind.
    #[test]
    #[ignore = "starts a hundred processes; run with --ignored"]
    fn a_hundred_waits_leave_nothing_behind() {
        let threads = || fs::read_dir("/proc/self/task").unwrap().count();
        let fds = || fs::read_dir("/proc/self/fd").unwrap().count();
        let (threads_before, fds_before) = (threads(), fds());
        for round in 0..100 {
            let mut child = sleeper();
            let fired = Arc::new(AtomicUsize::new(0));
            let count = Arc::clone(&fired);
            let watch = Procfs
                .watch(
                    identity_of(&child),
                    Box::new(move || {
                        count.fetch_add(1, Ordering::SeqCst);
                    }),
                )
                .unwrap();
            child.kill().unwrap();
            child.wait().unwrap();
            if round % 2 == 0 {
                assert!(eventually(|| fired.load(Ordering::SeqCst) == 1));
            }
            drop(watch);
        }
        assert!(eventually(
            || threads() <= threads_before && fds() <= fds_before
        ));
    }
}
