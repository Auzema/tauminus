// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Real panes through the whole passive observer (#1050 on Windows, #1051
//! and #1125 on Linux): the native PTY, the session manager's feed, the
//! observer task and this machine's probe, as the desktop composes them
//! with the switch on. Agent CLIs are started by typing their command at
//! the shell, and exited with Ctrl+C; no prompt is ever sent, so nothing is
//! paid for.
//!
//! Ignored: it needs the CLIs installed. Run it with
//!
//! ```text
//! TAUMINUS_OBSERVER_LAB=1 cargo test -p tauminus-pty --test observer_lab -- --ignored --nocapture
//! ```
//!
//! - `TAUMINUS_OBSERVER_CLIS`: `id=command` pairs separated by commas
//!   (default `claude-code=claude,codex=codex`; on Windows `codex.cmd`).
//! - `TAUMINUS_OBSERVER_RUNS`: normal and delayed starts per CLI (10).
//! - `TAUMINUS_OBSERVER_INTEGRATION`: `on`, `off` or `both` (`both`).
//! - `TAUMINUS_OBSERVER_SHELL`: on Linux, `bash` or `pwsh` (`bash`).
//! - `TAUMINUS_OBSERVER_CYCLES`: open and close cycles (100).
//!
//! A second test, `the_observer_costs_little`, measures what the switch
//! costs (#1050): the same panes with the observer off (`Legacy`) and on,
//! with 1, 10 and 50 idle panes, each settled and then watched for
//! `TAUMINUS_OBSERVER_SETTLE` seconds (60), three runs each. It reports this
//! process's CPU time, memory and handles, the observer's reads, and the
//! echo latency of a typed key. Run it with `TAUMINUS_OBSERVER_OVERHEAD=1`.
//!
//! It prints one line per measurement and asserts the release targets: at
//! least 95% of starts found, no row for a negative, none in the wrong pane
//! or in a managed pane, no read at idle prompts, and nothing left after
//! the cycles. Latencies are reported against the 2 s and 3 s targets.

#![cfg(any(windows, target_os = "linux"))]
#![expect(
    clippy::print_stdout,
    reason = "the measurements are the output, read with --nocapture"
)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tauminus_app::observer::driver::Driver;
use tauminus_app::observer::feed::Feed;
use tauminus_app::observer::{DetectorClaim, ObservationHub, Observations, ObserverMode};
use tauminus_app::ports::{
    ExitCallback, ExitWatch, ExitWatchError, ForegroundProbe, ForegroundRead, ObserverCapability,
    OutputSink, ProbeRoot, ProcessIdentity, PtyLauncher, SinkClosed,
};
use tauminus_app::{FIRST_VIEW, SessionConfig, SessionManager};
use tauminus_domain::agent_status::Activity;
use tauminus_domain::{HostRef, LocalShell, SessionId, SessionMeta, TerminalSize};
use tauminus_pty::{IntegratedPtyLauncher, NativePtyLauncher, ShellIntegration};
use tokio::sync::mpsc;

/// How long a start may take to show before it counts as missed.
const FIND: Duration = Duration::from_secs(15);
/// How long a negative is watched for a row.
const WATCH: Duration = Duration::from_secs(6);
/// How long a CLI is given to leave after Ctrl+C.
const LEAVE: Duration = Duration::from_secs(20);
/// How long a row may stay after its CLI left before it counts as kept.
const GONE: Duration = Duration::from_secs(10);
/// The delay of a delayed start, after the shell accepted the line.
const DELAY: Duration = Duration::from_millis(2500);

/// The probe, counting its passes and the waits alive.
struct Counting {
    inner: Arc<dyn ForegroundProbe>,
    batches: AtomicUsize,
    waits: Arc<AtomicIsize>,
}

struct CountedWait {
    _inner: Box<dyn ExitWatch>,
    waits: Arc<AtomicIsize>,
}

impl ExitWatch for CountedWait {}

impl Drop for CountedWait {
    fn drop(&mut self) {
        self.waits.fetch_sub(1, Ordering::Relaxed);
    }
}

impl ForegroundProbe for Counting {
    fn capability(&self) -> ObserverCapability {
        self.inner.capability()
    }

    fn read(&self, roots: &[ProbeRoot]) -> Vec<ForegroundRead> {
        self.batches.fetch_add(1, Ordering::Relaxed);
        self.inner.read(roots)
    }

    fn watch_exit(
        &self,
        process: ProcessIdentity,
        exited: ExitCallback,
    ) -> Result<Box<dyn ExitWatch>, ExitWatchError> {
        let inner = self.inner.watch_exit(process, exited)?;
        self.waits.fetch_add(1, Ordering::Relaxed);
        Ok(Box::new(CountedWait {
            _inner: inner,
            waits: Arc::clone(&self.waits),
        }))
    }
}

/// What a pane's sink tells its helper task: bytes shown, to acknowledge,
/// and cursor position requests to answer, as a terminal does (`ConPTY`
/// waits for one before the shell starts, and TUIs ask too).
struct Shown {
    bytes: usize,
    asks: usize,
}

struct Sink {
    output: Arc<Mutex<Vec<u8>>>,
    shown: mpsc::UnboundedSender<Shown>,
}

impl OutputSink for Sink {
    fn send_output(&self, _at: u64, batch: Vec<u8>) -> Result<(), SinkClosed> {
        let asks = batch.windows(4).filter(|w| *w == b"\x1b[6n").count();
        let bytes = batch.len();
        let mut output = self.output.lock().unwrap_or_else(PoisonError::into_inner);
        output.extend_from_slice(&batch);
        // Only the end is looked at.
        let excess = output.len().saturating_sub(64 * 1024);
        output.drain(..excess);
        drop(output);
        let _ = self.shown.send(Shown { bytes, asks });
        Ok(())
    }

    fn send_exit(&self, _code: Option<u32>) {}
}

struct Lab {
    mode: ObserverMode,
    sessions: Arc<SessionManager>,
    hub: Arc<ObservationHub>,
    probe: Arc<Counting>,
    raw: Arc<dyn ForegroundProbe>,
    native: NativePtyLauncher,
    integrated: IntegratedPtyLauncher,
    dir: PathBuf,
}

struct Pane {
    id: SessionId,
    root: ProbeRoot,
    output: Arc<Mutex<Vec<u8>>>,
}

impl Lab {
    fn new() -> Self {
        Self::with_mode(ObserverMode::Passive)
    }

    /// With `Legacy`, as the desktop with the switch off: no feed and no
    /// observer task.
    fn with_mode(mode: ObserverMode) -> Self {
        // The host the app ships, as the desktop picks it (#1181).
        #[cfg(windows)]
        {
            static PICKED: std::sync::Once = std::sync::Once::new();
            PICKED.call_once(|| {
                let resources = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .ancestors()
                    .nth(2)
                    .unwrap()
                    .join("apps")
                    .join("desktop")
                    .join("src-tauri");
                tauminus_pty::use_shipped_console_host(&resources).unwrap();
            });
        }
        let dir =
            std::env::temp_dir().join(format!("tauminus-observer-lab-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("integration")).unwrap();
        let sessions = Arc::new(SessionManager::new(SessionConfig::default()));
        let hub = Arc::new(ObservationHub::new(mode));
        let raw = tauminus_pty::local_probe();
        let probe = Arc::new(Counting {
            inner: Arc::clone(&raw),
            batches: AtomicUsize::new(0),
            waits: Arc::new(AtomicIsize::new(0)),
        });
        if mode == ObserverMode::Passive {
            assert_eq!(probe.capability(), ObserverCapability::Supported);
            hub.register_backend(HostRef::Local, probe.capability());
            let (feed, queues) = Feed::new(Arc::clone(&hub));
            sessions.set_observer_feed(Arc::new(feed));
            tokio::spawn(
                Driver::new(
                    Arc::clone(&hub),
                    Arc::clone(&probe) as Arc<dyn ForegroundProbe>,
                    queues,
                )
                .run(),
            );
        }
        Self {
            mode,
            sessions,
            hub,
            probe,
            raw,
            native: NativePtyLauncher,
            integrated: IntegratedPtyLauncher::new(ShellIntegration::new(dir.join("integration"))),
            dir,
        }
    }

    fn shell(&self, integration: bool) -> LocalShell {
        #[cfg(windows)]
        let (program, args) = (
            "powershell.exe",
            vec!["-NoLogo".to_owned(), "-NoProfile".to_owned()],
        );
        #[cfg(target_os = "linux")]
        let (program, args) = match std::env::var("TAUMINUS_OBSERVER_SHELL").as_deref() {
            Ok("pwsh") => ("pwsh", vec!["-NoLogo".to_owned(), "-NoProfile".to_owned()]),
            Ok("bash") | Err(_) => (
                "bash",
                vec![
                    "--noprofile".to_owned(),
                    "--norc".to_owned(),
                    "-i".to_owned(),
                ],
            ),
            Ok(other) => panic!("TAUMINUS_OBSERVER_SHELL: bash or pwsh, not {other}"),
        };
        LocalShell {
            program: Some(program.into()),
            args,
            cwd: Some(self.dir.clone()),
            env: Vec::new(),
            integration,
            typed: true,
        }
    }

    async fn open(&self, integration: bool, managed: bool) -> Pane {
        let shell = self.shell(integration);
        let launcher: &dyn PtyLauncher = if integration {
            &self.integrated
        } else {
            &self.native
        };
        let stream = launcher.launch(&shell, TerminalSize::default()).unwrap();
        let root = stream
            .terminator
            .probe_root()
            .expect("a local shell has a root");
        let output = Arc::new(Mutex::new(Vec::new()));
        let (shown, mut seen) = mpsc::unbounded_channel();
        let meta = SessionMeta {
            agent: managed,
            ..SessionMeta::local()
        };
        let id = self.sessions.attach(
            self.sessions.reserve().unwrap(),
            stream,
            Sink {
                output: Arc::clone(&output),
                shown,
            },
            meta,
        );
        if managed {
            // The managed path holds output until its screen tap is in.
            let _ = self
                .sessions
                .set_tap(id, tauminus_app::TapKind::Agent, None);
        }
        let sessions = Arc::clone(&self.sessions);
        tokio::spawn(async move {
            while let Some(Shown { bytes, asks }) = seen.recv().await {
                let _ = sessions.acknowledge(id, FIRST_VIEW, bytes);
                for _ in 0..asks {
                    let _ = sessions.write(id, b"\x1b[1;1R".to_vec()).await;
                }
            }
        });
        let pane = Pane { id, root, output };
        // The shell's prompt, and nothing in front of it.
        let start = Instant::now();
        loop {
            // `pwsh` drops keys typed before its first prompt.
            let shown = {
                let output = pane.output.lock().unwrap();
                !output.is_empty()
                    && (shell.program.as_deref() != Some("pwsh")
                        || output.windows(3).any(|w| w == b"PS "))
            };
            let ready = shown && self.read(&pane) == ForegroundRead::NoForeground;
            if ready {
                break;
            }
            assert!(start.elapsed() < FIND, "the shell did not start");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        tokio::time::sleep(Duration::from_millis(700)).await;
        pane
    }

    /// The probe read directly, outside the observer: the lab's own view.
    fn read(&self, pane: &Pane) -> ForegroundRead {
        self.raw.read(&[pane.root]).remove(0)
    }

    async fn type_line(&self, pane: &Pane, line: &str) {
        self.sessions
            .write_text(pane.id, format!("{line}\r"))
            .await
            .unwrap();
    }

    fn rows(&self) -> Vec<(SessionId, String, Activity)> {
        self.hub
            .snapshot()
            .rows
            .into_iter()
            .map(|row| {
                (
                    row.session,
                    row.status.cli.as_str().to_owned(),
                    row.status.activity,
                )
            })
            .collect()
    }

    /// The badge the pane shows instead of a row.
    fn badge(&self, pane: &Pane) -> Option<String> {
        self.hub
            .snapshot()
            .badges
            .into_iter()
            .find(|badge| badge.session == pane.id)
            .map(|badge| badge.cli.as_str().to_owned())
    }

    fn row(&self, pane: &Pane) -> Option<(String, Activity)> {
        self.rows()
            .into_iter()
            .find(|(session, _, _)| *session == pane.id)
            .map(|(_, cli, activity)| (cli, activity))
    }

    /// Ctrl+C, twice in a row for CLIs that ask again, and every third
    /// time Ctrl+D, until nothing runs in front of the shell, watching the
    /// pane's row as it goes. How long the row stayed after the probe first
    /// read the prompt, when it went within [`GONE`]; zero when it went
    /// first, as an exit wait makes it.
    async fn leave(&self, pane: &Pane) -> Option<Duration> {
        let start = Instant::now();
        let mut exited: Option<Instant> = None;
        let mut gone: Option<Instant> = None;
        let mut interrupt = start;
        let mut sent = 0_u32;
        loop {
            let now = Instant::now();
            if exited.is_none() && self.read(pane) == ForegroundRead::NoForeground {
                exited = Some(now);
            }
            if gone.is_none() && self.row(pane).is_none() {
                gone = Some(now);
            }
            match exited {
                Some(at) if gone.is_some() || at.elapsed() > GONE => break,
                Some(_) => {}
                None => {
                    if start.elapsed() >= LEAVE {
                        println!("DID NOT LEAVE: {}", tail(pane));
                        return None;
                    }
                    if now >= interrupt {
                        let keys: &[u8] = if sent % 3 == 2 { b"\x04" } else { b"\x03" };
                        let _ = self.sessions.write(pane.id, keys.to_vec()).await;
                        if sent % 3 != 2 {
                            tokio::time::sleep(Duration::from_millis(120)).await;
                            let _ = self.sessions.write(pane.id, keys.to_vec()).await;
                        }
                        sent += 1;
                        interrupt = now + Duration::from_millis(700);
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let exited = exited?;
        gone.map(|gone| gone.saturating_duration_since(exited))
    }

    async fn close(&self, pane: Pane) {
        let _ = self.sessions.close(pane.id);
        let id = pane.id;
        if self.mode == ObserverMode::Legacy {
            // No claim or row to wait for: the session is gone at once.
            return;
        }
        let gone = until(Duration::from_secs(10), || {
            self.hub.detector(id).is_none() && self.row(&pane).is_none()
        })
        .await;
        assert!(gone.is_some(), "the session's claim stayed");
    }
}

/// Waits up to `limit` for `done`; how long it took.
async fn until(limit: Duration, done: impl Fn() -> bool) -> Option<Duration> {
    let start = Instant::now();
    while start.elapsed() < limit {
        if done() {
            return Some(start.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    None
}

fn clis() -> Vec<(String, String)> {
    let default = if cfg!(windows) {
        "claude-code=claude,codex=codex.cmd"
    } else {
        "claude-code=claude,codex=codex"
    };
    std::env::var("TAUMINUS_OBSERVER_CLIS")
        .unwrap_or_else(|_| default.to_owned())
        .split(',')
        .filter_map(|pair| pair.split_once('='))
        .map(|(id, command)| (id.trim().to_owned(), command.trim().to_owned()))
        .collect()
}

/// The mode switches a pane printed, and its last bytes, for a report.
fn tail(pane: &Pane) -> String {
    let output = pane.output.lock().unwrap();
    let text = String::from_utf8_lossy(&output);
    let modes: Vec<&str> = text
        .match_indices("\x1b[?")
        .filter_map(|(at, _)| {
            let rest = &text[at + 3..];
            let end = rest.find(['h', 'l'])?;
            (end < 12).then(|| &text[at + 3..=at + 3 + end])
        })
        .collect();
    let last: String = text
        .chars()
        .rev()
        .take(160)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("modes {modes:?}; last {last:?}")
}

fn number(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(default)
}

fn delayed(command: &str) -> String {
    let ms = DELAY.as_millis();
    if cfg!(windows) {
        format!("Start-Sleep -Milliseconds {ms}; {command}")
    } else {
        format!("sleep {}; {command}", DELAY.as_secs_f64())
    }
}

/// p50 and p95 in milliseconds.
fn percentiles(samples: &[Duration]) -> String {
    if samples.is_empty() {
        return "none".to_owned();
    }
    let mut ms: Vec<u128> = samples.iter().map(Duration::as_millis).collect();
    ms.sort_unstable();
    let at = |p: usize| ms[(ms.len() * p).div_ceil(100).saturating_sub(1)];
    format!(
        "p50 {} ms, p95 {} ms, max {} ms",
        at(50),
        at(95),
        ms[ms.len() - 1]
    )
}

#[derive(Default)]
struct Tally {
    found: usize,
    missed: usize,
    detect: Vec<Duration>,
    removal: Vec<Duration>,
    kept: usize,
    /// Rows in the idle neighbour pane, or under another CLI's id.
    wrong: usize,
    /// Missed starts that showed the CLI's badge instead (#1145).
    badged: usize,
    activity: Vec<Activity>,
}

impl Tally {
    fn report(&self, what: &str) {
        let total = self.found + self.missed;
        println!(
            "{what}: found {}/{total}; badge only {}; detection {}; removal {}; not removed {}; wrong {}; activity {:?}",
            self.found,
            self.badged,
            percentiles(&self.detect),
            percentiles(&self.removal),
            self.kept,
            self.wrong,
            self.activity,
        );
    }
}

/// One start, beside an idle neighbour pane: type, find, leave, see it
/// removed. The neighbour must never get a row.
async fn start(lab: &Lab, integration: bool, cli: &str, line: &str, late: bool, tally: &mut Tally) {
    let neighbour = lab.open(integration, false).await;
    let pane = lab.open(integration, false).await;
    lab.type_line(&pane, line).await;
    let found = until(FIND, || lab.row(&pane).is_some()).await;
    match (found, lab.row(&pane)) {
        (Some(took), Some((id, activity))) if id == cli => {
            tally.found += 1;
            tally.detect.push(if late {
                took.saturating_sub(DELAY)
            } else {
                took
            });
            tally.activity.push(activity);
        }
        (_, row) => {
            tally.missed += 1;
            if row.is_some() {
                tally.wrong += 1;
            }
            let badge = lab.badge(&pane);
            if badge.as_deref() == Some(cli) {
                tally.badged += 1;
            }
            println!(
                "MISSED {cli} (late {late}, integration {integration}); row {row:?}, badge {badge:?}, read {:?}; output {}",
                lab.read(&pane),
                tail(&pane)
            );
        }
    }
    if lab.row(&neighbour).is_some() || lab.badge(&neighbour).is_some() {
        tally.wrong += 1;
        println!("WRONG PANE {cli}: the idle neighbour got a row");
    }
    let had_row = lab.row(&pane).is_some();
    let had_badge = lab.badge(&pane).is_some();
    let removed = lab.leave(&pane).await;
    if had_badge && until(GONE, || lab.badge(&pane).is_none()).await.is_none() {
        tally.kept += 1;
        println!("BADGE KEPT {cli} after it left");
    }
    if had_row {
        match removed {
            Some(took) => tally.removal.push(took),
            None => tally.kept += 1,
        }
    }
    lab.close(pane).await;
    lab.close(neighbour).await;
}

/// Lines that must never give a row.
async fn negatives(lab: &Lab, integration: bool, cli: &str, command: &str) -> usize {
    let mut false_rows = 0;
    for line in [
        format!("{command} --help"),
        format!("{command} --version"),
        format!("echo {command}"),
    ] {
        let pane = lab.open(integration, false).await;
        lab.type_line(&pane, &line).await;
        if until(WATCH, || lab.row(&pane).is_some()).await.is_some() {
            false_rows += 1;
            println!("FALSE ROW {cli}: {line:?}");
        }
        let _ = lab.leave(&pane).await;
        lab.close(pane).await;
    }
    false_rows
}

/// Two panes running the same CLI at once: one run in each.
async fn two_panes(lab: &Lab, integration: bool, cli: &str, command: &str) {
    let first = lab.open(integration, false).await;
    let second = lab.open(integration, false).await;
    lab.type_line(&first, command).await;
    lab.type_line(&second, command).await;
    let both = until(FIND, || {
        lab.row(&first).is_some_and(|(id, _)| id == cli)
            && lab.row(&second).is_some_and(|(id, _)| id == cli)
    })
    .await;
    println!("two panes, {cli}: {both:?}; rows {}", lab.rows().len());
    assert!(both.is_some(), "two panes of one CLI");
    assert_eq!(lab.rows().len(), 2);
    lab.leave(&first).await;
    lab.leave(&second).await;
    lab.close(first).await;
    lab.close(second).await;
}

/// A managed pane running the CLI is the managed path's: no row.
async fn managed(lab: &Lab, integration: bool, cli: &str, command: &str) {
    let pane = lab.open(integration, true).await;
    assert_eq!(lab.hub.detector(pane.id), Some(DetectorClaim::Managed));
    lab.type_line(&pane, command).await;
    let shown = until(WATCH, || lab.row(&pane).is_some()).await;
    println!("managed pane, {cli}: row {shown:?}");
    assert!(shown.is_none(), "a managed pane got an observed row");
    lab.leave(&pane).await;
    lab.close(pane).await;
}

/// Reads of idle prompts once their attach windows, retries included,
/// have closed.
async fn idle_reads(lab: &Lab, integration: bool) -> usize {
    let mut panes = Vec::new();
    for _ in 0..3 {
        panes.push(lab.open(integration, false).await);
    }
    // The last retry of a failed attach read is due 4.25 s after it.
    tokio::time::sleep(Duration::from_secs(6)).await;
    let before = lab.probe.batches.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(30)).await;
    let reads = lab.probe.batches.load(Ordering::Relaxed) - before;
    println!("idle: 3 panes, 30 s, reads {reads}");
    for pane in panes {
        lab.close(pane).await;
    }
    reads
}

/// Open and close cycles: what they leave behind.
async fn cycles(lab: &Lab, integration: bool, cycles: usize) -> (usize, usize, isize) {
    let start = Instant::now();
    for _ in 0..cycles {
        let pane = lab.open(integration, false).await;
        lab.close(pane).await;
    }
    let left = (
        lab.sessions.open_count(),
        lab.rows().len(),
        lab.probe.waits.load(Ordering::Relaxed),
    );
    println!(
        "cycles: {cycles} in {:?}; sessions, rows and waits left {left:?}",
        start.elapsed()
    );
    left
}

#[tokio::test]
#[ignore = "needs the agent CLIs installed; set TAUMINUS_OBSERVER_LAB=1 and run with --ignored"]
async fn the_observer_on_real_panes() {
    if std::env::var_os("TAUMINUS_OBSERVER_LAB").is_none() {
        return;
    }
    let runs = number("TAUMINUS_OBSERVER_RUNS", 10);
    let integrations: &[bool] = match std::env::var("TAUMINUS_OBSERVER_INTEGRATION").as_deref() {
        Ok("on") => &[true],
        Ok("off") => &[false],
        _ => &[true, false],
    };
    let lab = Lab::new();
    println!("OS {}; runs {runs}", std::env::consts::OS);
    let (mut false_rows, mut wrong, mut missed, mut total) = (0, 0, 0, 0);
    // The two-pane and managed checks need a CLI that gave rows.
    let mut shown: Option<(String, String)> = None;
    for &integration in integrations {
        for (cli, command) in clis() {
            let mut normal = Tally::default();
            let mut late = Tally::default();
            for _ in 0..runs {
                start(&lab, integration, &cli, &command, false, &mut normal).await;
                start(&lab, integration, &cli, &delayed(&command), true, &mut late).await;
            }
            normal.report(&format!("{cli} normal, integration {integration}"));
            late.report(&format!("{cli} delayed, integration {integration}"));
            let negative = negatives(&lab, integration, &cli, &command).await;
            println!("{cli} negatives, integration {integration}: false rows {negative}");
            false_rows += negative;
            if shown.is_none() && normal.found > 0 {
                shown = Some((cli.clone(), command.clone()));
            }
            wrong += normal.wrong + late.wrong;
            missed += normal.missed + late.missed;
            total += normal.found + normal.missed + late.found + late.missed;
        }
    }
    let integration = integrations[0];
    let (cli, command) = shown.expect("no CLI gave a row");
    two_panes(&lab, integration, &cli, &command).await;
    managed(&lab, integration, &cli, &command).await;
    let idle = idle_reads(&lab, integration).await;
    let left = cycles(&lab, integration, number("TAUMINUS_OBSERVER_CYCLES", 100)).await;

    println!(
        "TOTAL: found {}/{total}; false rows {false_rows}; wrong {wrong}; idle reads {idle}",
        total - missed
    );
    assert_eq!(false_rows, 0, "a negative gave a row");
    assert_eq!(wrong, 0, "a row in the wrong pane or under the wrong id");
    assert_eq!(idle, 0, "an idle prompt was read");
    assert_eq!(left, (0, 0, 0), "the cycles left something");
    assert!(
        (total - missed) * 100 >= total * 95,
        "found {} of {total}",
        total - missed
    );
}

/// This process's CPU time, memory and open handles (file descriptors on
/// Linux).
#[derive(Clone, Copy)]
struct Usage {
    cpu: Duration,
    memory: u64,
    handles: u64,
}

#[cfg(target_os = "linux")]
fn usage() -> Usage {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    // The fields after the command name, which ends at the last `)`.
    let fields: Vec<&str> = stat[stat.rfind(')').unwrap() + 2..].split(' ').collect();
    // utime and stime, fields 14 and 15, in clock ticks of 100 Hz.
    let ticks: u64 = fields[11].parse::<u64>().unwrap() + fields[12].parse::<u64>().unwrap();
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let rss_kib: u64 = status
        .lines()
        .find_map(|line| line.strip_prefix("VmRSS:"))
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|kib| kib.parse().ok())
        .unwrap_or(0);
    let handles = std::fs::read_dir("/proc/self/fd").unwrap().count() as u64;
    Usage {
        cpu: Duration::from_millis(ticks * 10),
        memory: rss_kib * 1024,
        handles,
    }
}

#[cfg(windows)]
#[expect(
    unsafe_code,
    reason = "reads this process's own times, memory and handle count"
)]
fn usage() -> Usage {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessHandleCount, GetProcessTimes,
    };
    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
    let mut counters = PROCESS_MEMORY_COUNTERS {
        cb: u32::try_from(size_of::<PROCESS_MEMORY_COUNTERS>()).unwrap(),
        PageFaultCount: 0,
        PeakWorkingSetSize: 0,
        WorkingSetSize: 0,
        QuotaPeakPagedPoolUsage: 0,
        QuotaPagedPoolUsage: 0,
        QuotaPeakNonPagedPoolUsage: 0,
        QuotaNonPagedPoolUsage: 0,
        PagefileUsage: 0,
        PeakPagefileUsage: 0,
    };
    let mut handles = 0_u32;
    // SAFETY: the pseudo handle of this process needs no closing, and every
    // pointer is to a local of the type the call writes.
    unsafe {
        let me = GetCurrentProcess();
        assert_ne!(
            GetProcessTimes(
                me,
                &raw mut created,
                &raw mut exited,
                &raw mut kernel,
                &raw mut user
            ),
            0
        );
        assert_ne!(
            K32GetProcessMemoryInfo(me, &raw mut counters, counters.cb),
            0
        );
        assert_ne!(GetProcessHandleCount(me, &raw mut handles), 0);
    }
    let hundreds = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    Usage {
        cpu: Duration::from_nanos((hundreds(kernel) + hundreds(user)) * 100),
        memory: counters.WorkingSetSize as u64,
        handles: u64::from(handles),
    }
}

/// How long a typed key takes to come back as the shell's echo.
async fn echo(lab: &Lab, pane: &Pane, keys: usize) -> Vec<Duration> {
    let mut took = Vec::new();
    for _ in 0..keys {
        let before = pane.output.lock().unwrap().len();
        let start = Instant::now();
        lab.sessions.write(pane.id, b"a".to_vec()).await.unwrap();
        if until(Duration::from_secs(5), || {
            pane.output.lock().unwrap().len() > before
        })
        .await
        .is_some()
        {
            took.push(start.elapsed());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        lab.sessions.write(pane.id, b"\x7f".to_vec()).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    took
}

#[tokio::test]
#[ignore = "opens up to 50 shells for minutes; set TAUMINUS_OBSERVER_OVERHEAD=1 and run with --ignored"]
async fn the_observer_costs_little() {
    if std::env::var_os("TAUMINUS_OBSERVER_OVERHEAD").is_none() {
        return;
    }
    let settle = Duration::from_secs(number("TAUMINUS_OBSERVER_SETTLE", 60) as u64);
    println!("OS {}; settled {settle:?} per run", std::env::consts::OS);
    for count in [1, 10, 50] {
        for run in 1..=3 {
            for mode in [ObserverMode::Legacy, ObserverMode::Passive] {
                let lab = Lab::with_mode(mode);
                let empty = usage();
                let mut panes = Vec::new();
                for _ in 0..count {
                    panes.push(lab.open(true, false).await);
                }
                // The attach windows and their retries are over by then.
                tokio::time::sleep(Duration::from_secs(6)).await;
                let (before, reads) = (usage(), lab.probe.batches.load(Ordering::Relaxed));
                tokio::time::sleep(settle).await;
                let after = usage();
                let reads = lab.probe.batches.load(Ordering::Relaxed) - reads;
                let keys = echo(&lab, &panes[0], 20).await;
                println!(
                    "{mode:?} {count} panes run {run}: cpu {} ms over {settle:?}; memory {} MiB ({:+} MiB for the panes); handles {} ({:+}); observer reads {reads}; echo {}",
                    after.cpu.saturating_sub(before.cpu).as_millis(),
                    after.memory / (1 << 20),
                    (i128::from(after.memory) - i128::from(empty.memory)) / (1 << 20),
                    after.handles,
                    i128::from(after.handles) - i128::from(empty.handles),
                    percentiles(&keys),
                );
                if mode == ObserverMode::Passive {
                    assert_eq!(reads, 0, "the observer read idle panes");
                }
                for pane in panes {
                    lab.close(pane).await;
                }
            }
        }
    }
}
