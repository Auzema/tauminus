// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A fake probe, a fake producer and a fake consumer for the observer
//! contract (ADR 0051), and the scenarios the desktop's sanitized fixtures
//! are made from.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};

use tauminus_domain::agent_status::{Activity, HostTime, Source, Stamp};
use tauminus_domain::osc_status::StatusReport;
use tauminus_domain::{HostRef, SessionId};

use super::{
    Applied, DetectorClaim, ObservationChange, ObservationHub, ObservationId, ObservationMirror,
    ObservationSnapshot, ObservationStream, Observations, ObserverMode, PaneAttach, Rejected,
    RunStatus,
};
use crate::ports::{
    CliId, ConnectionInstance, ExitCallback, ExitWatch, ExitWatchError, ForegroundProbe,
    ForegroundRead, ObserverCapability, PaneBinding, ProbeRoot, ProcessIdentity, RunGeneration,
    StablePane, Unavailable,
};

/// A probe whose reads the test sets. Counts batches, so a test can check
/// that one batch is one pass. Its exit waits behave as the port requires:
/// dropping a watch waits for its callback when that is running, and a
/// process that has exited gets `Gone`.
///
/// A process lives from the first read set to hold it as a candidate until
/// [`FakeProbe::exit`]. A later read that no longer finds it, such as
/// [`Unavailable::Suspended`] for a stopped agent or another process in
/// front, does not end it: only an exit does, as for a real process.
pub struct FakeProbe {
    capability: ObserverCapability,
    reads: Mutex<HashMap<ProbeRoot, ForegroundRead>>,
    /// Every process a read was set to hold as a candidate.
    started: Mutex<HashSet<ProcessIdentity>>,
    waits: Arc<Waits>,
    next_wait: AtomicU64,
    batches: AtomicUsize,
}

#[derive(Default)]
struct Waits {
    map: Mutex<HashMap<u64, Wait>>,
    /// Processes [`FakeProbe::exit`] ended. Locked only under `map`, so an
    /// exit and a registration never interleave.
    exited: Mutex<HashSet<ProcessIdentity>>,
    /// Signalled when a running callback returns.
    done: Condvar,
}

enum Wait {
    Armed(ProcessIdentity, ExitCallback),
    Running,
}

impl FakeProbe {
    pub fn new(capability: ObserverCapability) -> Self {
        Self {
            capability,
            reads: Mutex::new(HashMap::new()),
            started: Mutex::new(HashSet::new()),
            waits: Arc::default(),
            next_wait: AtomicU64::new(0),
            batches: AtomicUsize::new(0),
        }
    }

    /// What a read of `root` finds from now on. Unset roots read as
    /// [`Unavailable::RootUnknown`]. A candidate's process starts here, and
    /// lives until [`Self::exit`] whatever the root reads later.
    pub fn set(&self, root: ProbeRoot, read: ForegroundRead) {
        if let ForegroundRead::Candidate(candidate) = &read {
            self.started
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(candidate.process);
        }
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(root, read);
    }

    /// Ends `process`: records it, so a later [`ForegroundProbe::watch_exit`]
    /// for it returns [`ExitWatchError::Gone`] whatever a read still finds
    /// (a process never set as a candidate gets `Gone` too),
    /// and runs every wait registered for it, outside the lock, as an
    /// adapter's wait thread does.
    pub fn exit(&self, process: ProcessIdentity) {
        let fired: Vec<(u64, ExitCallback)> = {
            let mut map = self
                .waits
                .map
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            self.waits
                .exited
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(process);
            let keys: Vec<u64> = map
                .iter()
                .filter(|(_, wait)| matches!(wait, Wait::Armed(p, _) if *p == process))
                .map(|(key, _)| *key)
                .collect();
            keys.into_iter()
                .filter_map(|key| match map.insert(key, Wait::Running) {
                    Some(Wait::Armed(_, callback)) => Some((key, callback)),
                    _ => None,
                })
                .collect()
        };
        for (key, callback) in fired {
            callback();
            self.waits
                .map
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .remove(&key);
            self.waits.done.notify_all();
        }
    }

    /// Batches read so far.
    pub fn batches(&self) -> usize {
        self.batches.load(Ordering::Relaxed)
    }

    /// Exit waits registered and not yet dropped or fired.
    pub fn waits(&self) -> usize {
        self.waits
            .map
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|wait| matches!(wait, Wait::Armed(..)))
            .count()
    }
}

impl std::fmt::Debug for FakeProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeProbe")
            .field("capability", &self.capability)
            .field("batches", &self.batches())
            .finish_non_exhaustive()
    }
}

struct FakeWatch {
    key: u64,
    waits: Arc<Waits>,
}

impl ExitWatch for FakeWatch {}

impl Drop for FakeWatch {
    /// Unregisters, waiting for the callback when it is running.
    fn drop(&mut self) {
        let mut map = self
            .waits
            .map
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        while matches!(map.get(&self.key), Some(Wait::Running)) {
            map = self
                .waits
                .done
                .wait(map)
                .unwrap_or_else(PoisonError::into_inner);
        }
        map.remove(&self.key);
    }
}

impl ForegroundProbe for FakeProbe {
    fn capability(&self) -> ObserverCapability {
        self.capability
    }

    fn read(&self, roots: &[ProbeRoot]) -> Vec<ForegroundRead> {
        self.batches.fetch_add(1, Ordering::Relaxed);
        let reads = self.reads.lock().unwrap_or_else(PoisonError::into_inner);
        roots
            .iter()
            .map(|root| {
                reads
                    .get(root)
                    .cloned()
                    .unwrap_or(ForegroundRead::Unavailable(Unavailable::RootUnknown))
            })
            .collect()
    }

    fn watch_exit(
        &self,
        process: ProcessIdentity,
        exited: ExitCallback,
    ) -> Result<Box<dyn ExitWatch>, ExitWatchError> {
        // Started, not "read as a candidate now": a stopped agent reads as
        // `Suspended` and is still alive.
        let started = self
            .started
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&process);
        let mut map = self
            .waits
            .map
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let gone = self
            .waits
            .exited
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&process);
        if !started || gone {
            return Err(ExitWatchError::Gone);
        }
        let key = self.next_wait.fetch_add(1, Ordering::Relaxed);
        map.insert(key, Wait::Armed(process, exited));
        drop(map);
        Ok(Box::new(FakeWatch {
            key,
            waits: Arc::clone(&self.waits),
        }))
    }
}

/// A consumer that follows the contract: subscribe, snapshot, apply, and
/// take a new snapshot after a gap.
#[derive(Debug)]
pub struct FakeConsumer {
    stream: ObservationStream,
    mirror: ObservationMirror,
    snapshots: usize,
}

impl FakeConsumer {
    pub fn connect(observations: &impl Observations) -> Self {
        let stream = observations.subscribe();
        let mut mirror = ObservationMirror::default();
        mirror.load(observations.snapshot());
        Self {
            stream,
            mirror,
            snapshots: 1,
        }
    }

    /// Applies every waiting item.
    pub fn pump(&mut self, observations: &impl Observations) {
        while let Some(item) = self.stream.try_next() {
            if self.mirror.apply(item) == Applied::NeedsSnapshot {
                self.mirror.load(observations.snapshot());
                self.snapshots += 1;
            }
        }
    }

    pub const fn mirror(&self) -> &ObservationMirror {
        &self.mirror
    }

    /// Snapshots taken, the first included.
    pub const fn snapshots(&self) -> usize {
        self.snapshots
    }
}

/// A producer that drives a hub the way the observer does, with made-up
/// process identities. Each method is one batch.
#[derive(Debug)]
pub struct FakeProducer {
    pub hub: Arc<ObservationHub>,
}

impl FakeProducer {
    /// A passive hub whose local backend is supported.
    pub fn new() -> Self {
        let hub = ObservationHub::new(ObserverMode::Passive);
        hub.register_backend(HostRef::Local, ObserverCapability::Supported);
        Self { hub: Arc::new(hub) }
    }

    /// A producer over a hub another part shares, such as the desktop's
    /// managed state in an IPC test.
    pub const fn over(hub: Arc<ObservationHub>) -> Self {
        Self { hub }
    }

    /// A local pane's session attaches; returns its first generation.
    ///
    /// # Panics
    /// When the hub does not give the pane to the observer.
    pub fn attach(&self, session: u64) -> RunGeneration {
        self.attach_as(local(session))
    }

    /// # Panics
    /// When the hub does not give the pane to the observer.
    pub fn attach_as(&self, attach: PaneAttach) -> RunGeneration {
        match self.hub.claim(attach) {
            DetectorClaim::Observer { generation } => generation,
            other => panic!("the observer should own the pane: {other:?}"),
        }
    }

    /// The probe verified `cli` as process `pid` in the pane.
    ///
    /// # Errors
    /// What the hub rejected.
    pub fn found(
        &self,
        session: u64,
        generation: RunGeneration,
        cli: &str,
        pid: u32,
    ) -> Result<ObservationId, Rejected> {
        self.report(session, generation, pid, status(cli))
    }

    /// # Errors
    /// What the hub rejected.
    pub fn report(
        &self,
        session: u64,
        generation: RunGeneration,
        pid: u32,
        status: RunStatus,
    ) -> Result<ObservationId, Rejected> {
        self.hub.batch(|b| {
            b.report(
                SessionId::new(session.into()),
                generation,
                identity(pid),
                status,
            )
        })
    }

    /// The probe recognized `cli`, a product whose adapter is not verified,
    /// in the pane: a badge only. `None` clears it.
    ///
    /// # Errors
    /// What the hub rejected.
    ///
    /// # Panics
    /// When `cli` is not an id.
    pub fn recognize(
        &self,
        session: u64,
        generation: RunGeneration,
        cli: Option<&str>,
    ) -> Result<(), Rejected> {
        let cli = cli.map(|cli| CliId::new(cli).expect("a catalog id"));
        self.hub
            .batch(|b| b.recognize(SessionId::new(session.into()), generation, cli))
    }

    /// An OSC 7501 report read from the pane's output for process `pid`,
    /// numbered `seq`.
    ///
    /// # Errors
    /// What the hub rejected.
    pub fn status_report(
        &self,
        session: u64,
        generation: RunGeneration,
        pid: u32,
        report: &StatusReport,
        seq: u64,
    ) -> Result<bool, Rejected> {
        let stamp = Stamp {
            seq,
            at: HostTime(seq),
        };
        self.hub.batch(|b| {
            b.status_report(
                SessionId::new(session.into()),
                generation,
                identity(pid),
                report,
                stamp,
            )
        })
    }

    /// # Errors
    /// What the hub rejected.
    pub fn stale(&self, session: u64, generation: RunGeneration) -> Result<(), Rejected> {
        self.hub
            .batch(|b| b.mark_stale(SessionId::new(session.into()), generation))
    }

    /// # Errors
    /// What the hub rejected.
    pub fn exited(
        &self,
        session: u64,
        generation: RunGeneration,
        pid: u32,
    ) -> Result<RunGeneration, Rejected> {
        self.hub
            .batch(|b| b.exited(SessionId::new(session.into()), generation, identity(pid)))
    }

    /// A rebind onto a new local session with no stable pane.
    ///
    /// # Errors
    /// What the hub rejected.
    pub fn rebind(&self, session: u64, to: u64) -> Result<RunGeneration, Rejected> {
        self.rebind_to(session, local(to))
    }

    /// # Errors
    /// What the hub rejected.
    pub fn rebind_to(&self, session: u64, to: PaneAttach) -> Result<RunGeneration, Rejected> {
        self.hub
            .batch(|b| b.rebind(SessionId::new(session.into()), to))
            .map(|rebound| rebound.generation)
    }

    pub fn managed(&self, session: u64) {
        self.hub
            .batch(|b| b.mark_managed(SessionId::new(session.into())));
    }
}

impl Default for FakeProducer {
    fn default() -> Self {
        Self::new()
    }
}

/// A local session attaching with a probe root and no stable pane.
pub fn local(session: u64) -> PaneAttach {
    PaneAttach {
        binding: PaneBinding {
            host: HostRef::Local,
            instance: ConnectionInstance::LOCAL,
            session: SessionId::new(session.into()),
            pane: None,
        },
        root: Some(ProbeRoot::new(session)),
        managed: false,
    }
}

/// A local session attaching to stable pane `pane` of one server instance,
/// as a reconnecting transport would.
pub fn in_pane(session: u64, pane: u64) -> PaneAttach {
    let mut attach = local(session);
    attach.binding.instance = ConnectionInstance::new(1);
    attach.binding.pane = Some(StablePane::new(pane));
    attach
}

/// A made-up verified identity; the start time differs from the id.
pub fn identity(pid: u32) -> ProcessIdentity {
    ProcessIdentity::new(pid, 1_000_000 + u64::from(pid))
}

/// A run just found.
///
/// # Panics
/// When `cli` is not an id.
pub fn status(cli: &str) -> RunStatus {
    RunStatus::found(CliId::new(cli).expect("a catalog id"))
}

/// One recorded scenario: the changes a consumer that subscribed at the
/// start received, and the snapshot at the end.
#[derive(Debug, Clone)]
pub struct Scenario {
    pub name: &'static str,
    pub changes: Vec<ObservationChange>,
    pub end: ObservationSnapshot,
}

/// Process ids the scenarios use. They must never reach a fixture.
pub const SCENARIO_PIDS: [u32; 4] = [48_213, 48_377, 51_902, 52_640];

/// The scenarios behind the desktop's sanitized fixtures: run replacement,
/// stale state, managed takeover, reconnect and a badge. Each runs on a hub of its
/// own, so its changes are numbered from 1.
///
/// # Panics
/// When the hub breaks the contract the scenarios rely on.
pub fn scenarios() -> Vec<Scenario> {
    let [claude_pid, codex_pid, other_pid, last_pid] = SCENARIO_PIDS;
    vec![
        record("replacement", |p| {
            // Claude Code runs, exits at the prompt, then Codex starts.
            let first = p.attach(1);
            p.found(1, first, "claude-code", claude_pid).unwrap();
            let second = p.exited(1, first, claude_pid).unwrap();
            p.found(1, second, "codex", codex_pid).unwrap();
        }),
        record("stale", |p| {
            // A run reports activity, one read fails, then a read succeeds.
            let generation = p.attach(2);
            p.found(2, generation, "codex", other_pid).unwrap();
            let working = RunStatus {
                activity: Activity::Working,
                source: Some(Source::Osc7501),
                ..status("codex")
            };
            p.report(2, generation, other_pid, working.clone()).unwrap();
            p.stale(2, generation).unwrap();
            p.report(2, generation, other_pid, working).unwrap();
        }),
        record("managed-takeover", |p| {
            // A managed launch owns a session where a run was observed.
            let generation = p.attach(3);
            p.found(3, generation, "claude-code", last_pid).unwrap();
            p.managed(3);
            assert_eq!(
                p.found(3, generation, "claude-code", last_pid),
                Err(Rejected::Managed)
            );
            assert_eq!(p.hub.claim(local(3)), DetectorClaim::Managed);
        }),
        record("reconnect", |p| {
            // The link drops while Claude Code runs; within the reconnect
            // window a new session reattaches to the same stable pane.
            let generation = p.attach_as(in_pane(4, 1));
            p.found(4, generation, "claude-code", claude_pid).unwrap();
            p.stale(4, generation).unwrap();
            let rebound = p.rebind_to(4, in_pane(5, 1)).unwrap();
            assert_eq!(
                p.found(4, generation, "claude-code", claude_pid),
                Err(Rejected::UnknownSession)
            );
            p.found(5, rebound, "claude-code", claude_pid).unwrap();
        }),
        record("badge", |p| {
            // Gemini CLI, whose adapter is not verified, shows a badge only.
            // Claude Code then runs in the same shell, exits, and OpenCode is
            // recognized at the next read.
            let generation = p.attach(6);
            p.recognize(6, generation, Some("gemini-cli")).unwrap();
            p.found(6, generation, "claude-code", claude_pid).unwrap();
            assert_eq!(
                p.recognize(6, generation, Some("gemini-cli")),
                Err(Rejected::HasRun)
            );
            let next = p.exited(6, generation, claude_pid).unwrap();
            p.recognize(6, next, Some("opencode")).unwrap();
        }),
    ]
}

fn record(name: &'static str, script: impl FnOnce(&FakeProducer)) -> Scenario {
    let producer = FakeProducer::new();
    let mut stream = producer.hub.subscribe();
    script(&producer);
    let mut changes = Vec::new();
    while let Some(item) = stream.try_next() {
        match item {
            super::StreamItem::Change(change) => changes.push(change),
            super::StreamItem::Gap => panic!("a scenario fits the stream"),
        }
    }
    Scenario {
        name,
        changes,
        end: producer.hub.snapshot(),
    }
}
