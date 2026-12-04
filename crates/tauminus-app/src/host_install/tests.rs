// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The install flow against a scripted host: facts, steps and probe groups answer from tables,
//! and every request is recorded.

use super::*;
use crate::ports::{ExecRequest, ExecSink, HostExec};
use crate::preflight::{HostBindings, InventoryStore};
use crate::state::StateError;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use tauminus_domain::HostId;
use tokio::sync::Notify;

mod flow;
mod homebrew;
mod matrix;
mod model;
mod orders;
mod records;
mod runs;
mod stopping;

const FACTS_APT_USER: &str =
    "uid\t1000\t\nuser\tdeploy\t\nos\tLinux\t\nmanager\tapt-get\t/usr/bin/apt-get\nsudo\tyes\t\n";
const TMUX_34: &str = "found\ttmux\t/usr/bin/tmux\ttmux 3.4\u{1f}0\u{1f}\tunknown\tno\n";

/// What a scripted step does.
#[derive(Clone)]
enum Reply {
    Exit(i32, &'static str),
    /// This many bytes of output in chunks, then this exit code.
    Big(usize, i32),
    Lost,
    /// The channel closed with no exit report from the server: what the adapter returns for it.
    ClosedWithoutExit,
    Hang,
    /// Prints this text, then runs until it is stopped.
    SayThenHang(&'static str),
    /// Waits for the gate, then exits 0.
    Gate(Arc<Notify>),
    SpawnFails,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Seen {
    Facts,
    Idle,
    Probe(String),
    Step(Vec<String>),
}

type StepTable = Arc<dyn Fn(&[String]) -> Reply + Send + Sync>;

struct Host {
    facts: Mutex<String>,
    runtimes: Mutex<Result<String, ExecError>>,
    steps: Mutex<StepTable>,
    seen: Mutex<Vec<Seen>>,
    requests: Mutex<Vec<ExecRequest>>,
    /// What the check for a running package manager answers, in order; `idle` when empty.
    idle: Mutex<VecDeque<&'static str>>,
    /// Runs while the facts probe is answered, as an edit that lands during the read.
    on_facts: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// The fake spawns the command before it looks at a stop request, as the local adapter does.
    spawn_first: AtomicBool,
    /// The fake reports a stop as confirmed, as an adapter that saw the exit does.
    confirm_stops: AtomicBool,
    /// While set, the runtimes probe of a check waits for this gate once it has started, and
    /// `probing` is told: a check that is in the middle of sampling the host.
    probe_gate: Mutex<Option<Arc<Notify>>>,
    probing: Notify,
    /// While set, the facts read waits for this gate once it has started, and `reading_facts` is
    /// told: a confirmation in the middle of reading the host again.
    facts_gate: Mutex<Option<Arc<Notify>>>,
    reading_facts: Notify,
    /// Runs while the check for a running package manager is answered.
    on_idle: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// Runs while the runtimes group of a check is answered.
    on_runtimes: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// While set, a stoppable call waits for this gate before its dispatch check, as an SSH
    /// adapter waits for a channel to open. `opening` is told when a call starts to wait.
    open_gate: Mutex<Option<Arc<Notify>>>,
    opening: Notify,
    /// The exit code of a step that waits on a gate, once it is released.
    gate_exit: std::sync::atomic::AtomicI32,
    /// A step that waits on a gate loses its link when it is released.
    gate_lost: AtomicBool,
    /// Stoppable calls that the dispatch check refused: the channel was closed, nothing sent.
    refused: AtomicUsize,
}

/// A reply cut at `cap` bytes and flagged truncated, as the adapters cut one. A streamed call keeps
/// no output.
fn cut(code: i32, text: &str, cap: usize, streamed: bool) -> ExecOutput {
    let bytes = text.as_bytes();
    ExecOutput {
        code: Some(code),
        stdout: if streamed {
            Vec::new()
        } else {
            bytes[..bytes.len().min(cap)].to_vec()
        },
        truncated: !streamed && bytes.len() > cap,
    }
}

impl Host {
    fn new(facts: &str) -> Arc<Self> {
        Arc::new(Self {
            facts: Mutex::new(facts.to_owned()),
            runtimes: Mutex::new(Ok(String::new())),
            steps: Mutex::new(Arc::new(|_| Reply::Exit(0, "ok\n"))),
            seen: Mutex::new(Vec::new()),
            requests: Mutex::new(Vec::new()),
            idle: Mutex::default(),
            on_facts: Mutex::new(None),
            on_runtimes: Mutex::new(None),
            on_idle: Mutex::new(None),
            probe_gate: Mutex::new(None),
            probing: Notify::new(),
            facts_gate: Mutex::new(None),
            reading_facts: Notify::new(),
            spawn_first: AtomicBool::new(false),
            confirm_stops: AtomicBool::new(false),
            open_gate: Mutex::new(None),
            opening: Notify::new(),
            gate_exit: std::sync::atomic::AtomicI32::new(0),
            gate_lost: AtomicBool::new(false),
            refused: AtomicUsize::new(0),
        })
    }

    fn set_facts(&self, facts: &str) {
        *locked(&self.facts) = facts.to_owned();
    }

    fn set_runtimes(&self, reply: Result<&str, ExecError>) {
        *locked(&self.runtimes) = reply.map(str::to_owned);
    }

    fn during_facts(&self, hook: impl Fn() + Send + Sync + 'static) {
        *locked(&self.on_facts) = Some(Arc::new(hook));
    }

    fn during_idle(&self, hook: impl Fn() + Send + Sync + 'static) {
        *locked(&self.on_idle) = Some(Arc::new(hook));
    }

    fn during_runtimes(&self, hook: impl Fn() + Send + Sync + 'static) {
        *locked(&self.on_runtimes) = Some(Arc::new(hook));
    }

    fn answer_idle(&self, replies: &[&'static str]) {
        *locked(&self.idle) = replies.iter().copied().collect();
    }

    fn on_step(&self, table: impl Fn(&[String]) -> Reply + Send + Sync + 'static) {
        *locked(&self.steps) = Arc::new(table);
    }

    fn steps_run(&self) -> Vec<Vec<String>> {
        locked(&self.seen)
            .iter()
            .filter_map(|s| match s {
                Seen::Step(words) => Some(words.clone()),
                _ => None,
            })
            .collect()
    }

    fn idle_checks(&self) -> usize {
        locked(&self.seen)
            .iter()
            .filter(|s| matches!(s, Seen::Idle))
            .count()
    }

    fn probes_run(&self) -> usize {
        locked(&self.seen)
            .iter()
            .filter(|s| matches!(s, Seen::Probe(_)))
            .count()
    }

    fn group_output(&self, group: &str) -> Result<String, ExecError> {
        match group {
            "os" => Ok("found\tLinux\tx86_64\t6.12\tunknown\tno\n".to_owned()),
            "access" => Ok("found\tdeploy\t1000\t\tunknown\tno\n".to_owned()),
            "runtimes" => {
                let hook = locked(&self.on_runtimes).clone();
                if let Some(hook) = hook {
                    hook();
                }
                locked(&self.runtimes).clone()
            }
            _ => Ok(String::new()),
        }
    }

    fn classify(request: &ExecRequest) -> Seen {
        let script = request.argv.get(2).map_or("", String::as_str);
        if script == facts::script() {
            return Seen::Facts;
        }
        if script == facts::idle_script(true) || script == facts::idle_script(false) {
            return Seen::Idle;
        }
        if script == commands::STEP_SCRIPT || script == commands::step_script(StepRole::Install) {
            return Seen::Step(request.argv[4..].to_vec());
        }
        for group in crate::preflight::probe_groups() {
            if crate::preflight::probe_argv(OsFamily::Posix, group, None).get(2)
                == Some(&script.to_owned())
            {
                return Seen::Probe(group.to_owned());
            }
        }
        panic!("a request no test expects: {:?}", request.argv);
    }

    async fn answer(
        &self,
        request: ExecRequest,
        sink: Option<ExecSink<'_>>,
    ) -> Result<ExecOutput, ExecError> {
        let seen = Self::classify(&request);
        let token = request.argv.get(4).cloned().unwrap_or_default();
        locked(&self.seen).push(seen.clone());
        let cap = request.max_output;
        locked(&self.requests).push(request);
        // The limit is enforced as the adapters enforce it: what is past it is dropped and the
        // output is flagged truncated.
        let done = |code: i32, text: &str| cut(code, text, cap, sink.is_some());
        let emit = |text: &[u8]| {
            if let Some(sink) = sink {
                sink(text);
            }
        };
        match seen {
            Seen::Facts => {
                let gate = locked(&self.facts_gate).clone();
                if let Some(gate) = gate {
                    self.reading_facts.notify_one();
                    gate.notified().await;
                }
                let hook = locked(&self.on_facts).clone();
                if let Some(hook) = hook {
                    hook();
                }
                // A login banner before and after, outside the frame the script prints.
                let facts = locked(&self.facts).clone();
                let framed = format!("tauminus-begin {token}\n{facts}tauminus-end {token}\n");
                let body = format!("Last login: Mon Dec  4 09:30 from 10.0.0.2\n{framed}logout\n");
                Ok(done(0, &body))
            }
            Seen::Idle => {
                let hook = locked(&self.on_idle).clone();
                if let Some(hook) = hook {
                    hook();
                }
                let reply = locked(&self.idle).pop_front().unwrap_or("idle");
                Ok(done(
                    0,
                    &format!(
                        "Last login: Mon Dec  4 09:30 from 10.0.0.2\ntauminus-begin {token}\n{reply}\ntauminus-end {token}\n"
                    ),
                ))
            }
            Seen::Probe(group) => {
                if group == "runtimes" {
                    let gate = locked(&self.probe_gate).clone();
                    if let Some(gate) = gate {
                        self.probing.notify_one();
                        gate.notified().await;
                    }
                }
                self.group_output(&group).map(|text| done(0, &text))
            }
            Seen::Step(words) => {
                let table = Arc::clone(&locked(&self.steps));
                match table(&words) {
                    Reply::Exit(code, text) => {
                        emit(text.as_bytes());
                        Ok(done(code, text))
                    }
                    Reply::Big(total, code) => {
                        emit(b"sudo: a password is required\n");
                        let chunk = vec![b'z'; 8191];
                        let mut sent = 0;
                        while sent < total {
                            emit(&chunk);
                            emit(b"\n");
                            sent += chunk.len() + 1;
                        }
                        Ok(done(code, ""))
                    }
                    Reply::Lost => Err(ExecError::Unreachable("gone".into())),
                    Reply::ClosedWithoutExit => Err(ExecError::Unreachable(
                        "the channel closed without an exit report".into(),
                    )),
                    Reply::Hang => std::future::pending().await,
                    Reply::SayThenHang(text) => {
                        emit(text.as_bytes());
                        std::future::pending().await
                    }
                    Reply::Gate(gate) => {
                        gate.notified().await;
                        if self.gate_lost.load(Ordering::SeqCst) {
                            return Err(ExecError::Unreachable("the link dropped".into()));
                        }
                        Ok(done(self.gate_exit.load(Ordering::SeqCst), "done\n"))
                    }
                    Reply::SpawnFails => Err(ExecError::Spawn("no such program".into())),
                }
            }
        }
    }
}

impl HostExec for Host {
    fn run<'a>(
        &'a self,
        _: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(self.answer(request, None))
    }

    fn run_streaming<'a>(
        &'a self,
        _: &'a HostRef,
        request: ExecRequest,
        sink: ExecSink<'a>,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(self.answer(request, Some(sink)))
    }

    fn run_stoppable<'a>(
        &'a self,
        _: &'a HostRef,
        request: ExecRequest,
        sink: ExecSink<'a>,
        stop: crate::ports::StopSignal,
        _escalate: bool,
        dispatch: crate::ports::Dispatch,
    ) -> BoxFuture<'a, Result<crate::ports::Run, ExecError>> {
        Box::pin(async move {
            let gate = locked(&self.open_gate).clone();
            if let Some(gate) = gate {
                self.opening.notify_one();
                gate.notified().await;
            }
            // The dispatch check right before the send, as every adapter makes it.
            if !dispatch().await {
                self.refused.fetch_add(1, Ordering::SeqCst);
                return Ok(crate::ports::Run::NotSent);
            }
            if self.spawn_first.load(Ordering::SeqCst) {
                // The command starts before the stop request is looked at.
                return self
                    .answer(request, Some(sink))
                    .await
                    .map(crate::ports::Run::Finished);
            }
            let mut stop = stop;
            let stopped = async {
                if stop.wait_for(|asked| *asked).await.is_err() {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                biased;
                () = stopped => Ok(crate::ports::Run::Stopped {
                    confirmed: self.confirm_stops.load(Ordering::SeqCst),
                }),
                done = self.answer(request, Some(sink)) => done.map(crate::ports::Run::Finished),
            }
        })
    }
}

struct Leases {
    host: Arc<Host>,
    binding: Mutex<Binding>,
    live: AtomicBool,
    family: Mutex<OsFamily>,
    taken: AtomicUsize,
}

impl InstallLeases for Leases {
    fn lease<'a>(&'a self, _: &'a HostRef) -> BoxFuture<'a, Result<InstallLease, Refusal>> {
        Box::pin(async {
            self.taken.fetch_add(1, Ordering::SeqCst);
            if !self.live.load(Ordering::SeqCst) {
                return Err(Refusal::NoLiveLink);
            }
            let binding = locked(&self.binding).clone();
            Ok(InstallLease {
                exec: Arc::clone(&self.host) as Arc<dyn HostExec>,
                family: *locked(&self.family),
                endpoint: binding
                    .as_ref()
                    .map_or_else(String::new, |b| format!("ops@{b}.example:22")),
                binding,
            })
        })
    }
}

struct Guard {
    read: Mutex<Result<GuardRead, ()>>,
    hang: AtomicBool,
}

impl InstallGuard for Guard {
    fn read<'a>(&'a self, _: &'a HostRef) -> BoxFuture<'a, Result<GuardRead, ()>> {
        Box::pin(async {
            if self.hang.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            locked(&self.read).clone()
        })
    }
}

struct TestClock(AtomicU64);

impl Clock for TestClock {
    fn unix_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Default)]
struct Memory {
    inventory: Mutex<HostInventory>,
    on_put: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Memory {
    fn during_put(&self, hook: impl Fn() + Send + Sync + 'static) {
        *locked(&self.on_put) = Some(Arc::new(hook));
    }
}

impl InventoryStore for Memory {
    fn get<'a>(&'a self, _: &'a HostRef) -> BoxFuture<'a, Result<HostInventory, StateError>> {
        Box::pin(async { Ok(locked(&self.inventory).clone()) })
    }
    fn put<'a>(
        &'a self,
        _: &'a HostRef,
        inventory: &'a HostInventory,
        _: i64,
    ) -> BoxFuture<'a, Result<(), StateError>> {
        Box::pin(async move {
            let hook = locked(&self.on_put).clone();
            if let Some(hook) = hook {
                hook();
            }
            *locked(&self.inventory) = inventory.clone();
            Ok(())
        })
    }
}

struct Bind(
    Mutex<Option<String>>,
    /// Runs while the binding of a host is looked up, as an edit that lands during the await.
    Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
);

impl Bind {
    fn during_lookup(&self, hook: impl Fn() + Send + Sync + 'static) {
        *locked(&self.1) = Some(Arc::new(hook));
    }
}

impl HostBindings for Bind {
    fn current<'a>(&'a self, _: &'a HostRef) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async {
            let hook = locked(&self.1).clone();
            if let Some(hook) = hook {
                hook();
            }
            Ok(locked(&self.0).clone())
        })
    }
}

#[derive(Default)]
struct Recorder {
    steps: Mutex<Vec<String>>,
    lines: Mutex<Vec<String>>,
}

impl InstallEvents for Recorder {
    fn step(&self, index: usize, total: usize, command: &str) {
        locked(&self.steps).push(format!("{index}/{total} {command}"));
    }
    fn log(&self, line: &str) {
        locked(&self.lines).push(line.to_owned());
    }
}

/// A write the store refused.
#[derive(Clone)]
pub(super) struct Failure {
    /// It would have created a row that did not exist.
    creates: bool,
    /// It closed an interruption: an ended row for an older run, or a row that stops carrying one.
    closes: bool,
    ids: Vec<String>,
}

/// The durable runs, in memory. `fail_puts` makes every write fail, `fail_open` the read.
#[derive(Default)]
pub(super) struct Runs {
    rows: Mutex<Vec<StoredRun>>,
    fail_puts: AtomicBool,
    fail_open: AtomicBool,
    /// While set, a write of a run awaiting a check waits for `release` before it lands.
    hold_awaiting: AtomicBool,
    /// `open` answers newest first: recovery must not depend on the order of the rows.
    reverse_open: AtomicBool,
    release: Notify,
    /// While set, a write that closes an interruption waits for `release_close`.
    hold_closes: AtomicBool,
    release_close: Notify,
    /// While set, an atomic write of several rows waits for `release_batch` before it is judged.
    hold_batches: AtomicBool,
    release_batch: Notify,
    /// Writes taken so far, one per `put` or `put_all`.
    calls: AtomicUsize,
    /// The write (counted from 1) that fails, once.
    fail_at: Mutex<Option<usize>>,
    /// Each write that failed: whether it created a row that did not exist, and the ids in it.
    failed: Mutex<Vec<Failure>>,
    /// The next writes that close an interruption are refused, this many of them.
    fail_closes: AtomicUsize,
    /// Called with each run as it is written.
    seen: Mutex<Vec<StoredRun>>,
    /// The runs of each `put_all`, in order: one entry per atomic write.
    batches: Mutex<Vec<Vec<(String, RunPhase)>>>,
}

impl Runs {
    fn rows(&self) -> Vec<StoredRun> {
        locked(&self.rows).clone()
    }
}

impl Runs {
    /// Counts one write and says whether the injected failure is this one.
    fn fails(&self, runs: &[StoredRun]) -> bool {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        let stored = locked(&self.rows).clone();
        let creates = runs
            .iter()
            .any(|run| !stored.iter().any(|r| r.record.id == run.record.id));
        let closes = !creates
            && runs.iter().any(|run| {
                let ends = run.phase == RunPhase::Ended
                    && run.outcome == Some(StoredOutcome::Interrupted)
                    && run.why.is_none();
                let drops = run.record.inherits_since_ms.is_none()
                    && matches!(run.phase, RunPhase::Running | RunPhase::Held)
                    && stored.iter().any(|r| {
                        r.record.id == run.record.id && r.record.inherits_since_ms.is_some()
                    });
                ends || drops
            });
        let injected = {
            let mut at = locked(&self.fail_at);
            if *at == Some(call) {
                *at = None;
                true
            } else {
                false
            }
        };
        let close_injected = closes
            && self
                .fail_closes
                .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok();
        if injected || close_injected || self.fail_puts.load(Ordering::SeqCst) {
            locked(&self.failed).push(Failure {
                creates,
                closes,
                ids: runs.iter().map(|r| r.record.id.clone()).collect(),
            });
            return true;
        }
        false
    }

    fn keep(&self, run: StoredRun) {
        locked(&self.seen).push(run.clone());
        let mut rows = locked(&self.rows);
        match rows.iter_mut().find(|r| r.record.id == run.record.id) {
            Some(old) => *old = run,
            None => rows.push(run),
        }
    }
}

impl InstallRuns for Runs {
    fn put(&self, run: StoredRun) -> BoxFuture<'_, Result<(), ()>> {
        Box::pin(async move {
            if self.fails(std::slice::from_ref(&run)) {
                return Err(());
            }
            if run.phase == RunPhase::AwaitingCheck && self.hold_awaiting.load(Ordering::SeqCst) {
                self.release.notified().await;
            }
            if run.phase == RunPhase::Ended
                && run.why.is_none()
                && self.hold_closes.load(Ordering::SeqCst)
            {
                self.release_close.notified().await;
            }
            self.keep(run);
            Ok(())
        })
    }

    fn put_all(&self, runs: Vec<StoredRun>) -> BoxFuture<'_, Result<(), ()>> {
        Box::pin(async move {
            if self.hold_batches.load(Ordering::SeqCst) {
                self.release_batch.notified().await;
            }
            if self.fails(&runs) {
                return Err(());
            }
            locked(&self.batches).push(
                runs.iter()
                    .map(|r| (r.record.id.clone(), r.phase))
                    .collect(),
            );
            for run in runs {
                self.keep(run);
            }
            Ok(())
        })
    }

    fn delete_host(&self, host: &HostRef) -> BoxFuture<'_, Result<(), ()>> {
        let host = host.clone();
        Box::pin(async move {
            locked(&self.rows).retain(|r| r.record.host != host);
            Ok(())
        })
    }

    fn open(&self) -> BoxFuture<'_, Result<Vec<StoredRun>, ()>> {
        Box::pin(async move {
            if self.fail_open.load(Ordering::SeqCst) {
                return Err(());
            }
            let mut open: Vec<StoredRun> = locked(&self.rows)
                .iter()
                .filter(|r| r.phase != RunPhase::Ended)
                .cloned()
                .collect();
            if self.reverse_open.load(Ordering::SeqCst) {
                open.reverse();
            }
            Ok(open)
        })
    }
}

struct Rig {
    installs: Arc<HostInstalls>,
    runs: Arc<Runs>,
    host: Arc<Host>,
    leases: Arc<Leases>,
    guard: Arc<Guard>,
    clock: Arc<TestClock>,
    preflight: Arc<Preflight>,
    store: Arc<Memory>,
    bind: Arc<Bind>,
    events: Arc<Recorder>,
    web: HostRef,
}

fn guard_off() -> GuardRead {
    GuardRead {
        label: "web".into(),
        confirm_name: None,
        revision: 1,
    }
}

fn rig(facts: &str) -> Rig {
    let host = Host::new(facts);
    let leases = Arc::new(Leases {
        host: Arc::clone(&host),
        binding: Mutex::new(Some("b1".into())),
        live: AtomicBool::new(true),
        family: Mutex::new(OsFamily::Posix),
        taken: AtomicUsize::new(0),
    });
    let guard = Arc::new(Guard {
        read: Mutex::new(Ok(guard_off())),
        hang: AtomicBool::new(false),
    });
    let clock = Arc::new(TestClock(AtomicU64::new(1_000_000)));
    let store = Arc::new(Memory::default());
    let bind = Arc::new(Bind(Mutex::new(Some("b1".into())), Mutex::new(None)));
    let preflight = Arc::new(Preflight::new(
        Arc::clone(&host) as Arc<dyn HostExec>,
        Arc::clone(&store) as Arc<dyn InventoryStore>,
        Arc::clone(&bind) as Arc<dyn HostBindings>,
    ));
    let runs = Arc::new(Runs::default());
    let installs = Arc::new(HostInstalls::new(
        Arc::clone(&leases) as Arc<dyn InstallLeases>,
        Arc::clone(&guard) as Arc<dyn InstallGuard>,
        Arc::clone(&preflight),
        Arc::clone(&clock) as Arc<dyn Clock>,
        Arc::clone(&runs) as Arc<dyn InstallRuns>,
    ));
    installs.observe_checks();
    Rig {
        installs,
        runs,
        host,
        leases,
        guard,
        clock,
        preflight,
        store,
        bind,
        events: Arc::default(),
        web: HostRef::Saved(HostId::parse("web").unwrap()),
    }
}

impl HostInstalls {
    /// Whether the use case holds a slot for the host at all.
    fn slots_of(&self, host: &HostRef) -> Option<()> {
        locked(&self.slots).get(host).map(|_| ())
    }
}

impl Rig {
    /// The inventory a person has after Check environment, with no tmux.
    async fn checked(self) -> Self {
        self.rescan().await;
        self
    }

    async fn rescan(&self) {
        let now = i64::try_from(self.clock.unix_ms()).unwrap();
        self.preflight
            .run_with(
                &self.web,
                OsFamily::Posix,
                now,
                Some("b1".into()),
                &*self.host,
            )
            .await
            .unwrap();
    }

    async fn plan(&self) -> Result<PlanView, Refused> {
        self.installs.plan(&self.web, InstallRuntime::Tmux).await
    }

    async fn run(&self, id: &str) -> Result<StatusView, Refused> {
        self.installs.run(&self.web, id, None, &*self.events).await
    }

    /// Plans and runs to the end.
    async fn install(&self) -> StatusView {
        let plan = self.plan().await.unwrap();
        self.run(&plan.id).await.unwrap()
    }

    fn tmux_in_inventory(&self) -> Option<String> {
        locked(&self.store.inventory)
            .probe("runtimes")
            .and_then(|p| p.data.iter().find(|d| d.name == "tmux"))
            .and_then(|d| d.version.clone())
    }
}
