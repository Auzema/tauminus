// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;

use tauminus_domain::agent_status::Activity;
use tauminus_domain::{HostRef, SessionId};

use super::*;
use crate::observer::fake::{identity, in_pane, local};
use crate::observer::{DetectorClaim, ObservationHub, Observations, ObserverMode, PaneAttach};
use crate::ports::{CliId, ObserverCapability, ReadFailure, Unavailable};

const CLAUDE: u32 = 10;
const CODEX: u32 = 20;

fn sid(n: u64) -> SessionId {
    SessionId::new(n.into())
}

fn one_shot(cli: &str, pid: u32) -> ForegroundRead {
    ForegroundRead::OneShot(Candidate {
        cli: CliId::new(cli).unwrap(),
        process: identity(pid),
    })
}

fn agent(cli: &str, pid: u32) -> ForegroundRead {
    ForegroundRead::Candidate(Candidate {
        cli: CliId::new(cli).unwrap(),
        process: identity(pid),
    })
}

/// What a read of a session's root finds at a time.
type World = Box<dyn Fn(SessionId, u64) -> ForegroundRead>;

/// A deterministic observer loop: evidence, reads with delays, exit waits.
struct Sim {
    hub: ObservationHub,
    tracker: RunTracker,
    world: World,
    /// How long a read that starts at a time takes.
    delay: Box<dyn Fn(u64) -> u64>,
    in_flight: Vec<(u64, Probe, ForegroundRead)>,
    watches: HashMap<SessionId, (RunGeneration, ProcessIdentity)>,
    /// How many exit registrations still to fail, as an unavailable wait.
    failing_watches: usize,
    /// Reads made, by session and time.
    reads: Vec<(SessionId, u64)>,
    now: u64,
}

impl Sim {
    fn new(world: World) -> Self {
        let hub = ObservationHub::new(ObserverMode::Passive);
        assert!(hub.register_backend(HostRef::Local, ObserverCapability::Supported));
        Self {
            hub,
            tracker: RunTracker::new(),
            world,
            delay: Box::new(|_| 10),
            in_flight: Vec::new(),
            watches: HashMap::new(),
            failing_watches: 0,
            reads: Vec::new(),
            now: 0,
        }
    }

    fn attach(&mut self, attach: PaneAttach, interactive: bool) {
        let session = attach.binding.session;
        let root = attach.root.unwrap();
        let DetectorClaim::Observer { generation } = self.hub.claim(attach) else {
            panic!("not the observer's");
        };
        self.tracker.track(session, root, generation);
        self.tracker
            .evidence(session, Evidence::Attach { interactive }, self.now);
    }

    fn evidence(&mut self, session: u64, evidence: Evidence) {
        self.tracker.evidence(sid(session), evidence, self.now);
    }

    fn act(&mut self, actions: Vec<Action>) {
        let mut queue: std::collections::VecDeque<Action> = actions.into();
        while let Some(action) = queue.pop_front() {
            match action {
                Action::WatchExit {
                    session,
                    generation,
                    process,
                } if self.failing_watches > 0 => {
                    self.failing_watches -= 1;
                    let (tracker, now) = (&mut self.tracker, self.now);
                    let more = self.hub.batch(|b| {
                        tracker.watch_failed(
                            b,
                            session,
                            generation,
                            process,
                            ExitWatchError::Unavailable(Unavailable::AccessDenied),
                            now,
                        )
                    });
                    queue.extend(more);
                }
                Action::WatchExit {
                    session,
                    generation,
                    process,
                } => {
                    self.watches.insert(session, (generation, process));
                }
                Action::DropWatch { session } => {
                    self.watches.remove(&session);
                }
            }
        }
    }

    /// Advances the clock to `until`, a millisecond at a time. Reads leave
    /// only once [`RunTracker::next_due`] is reached, as the caller's timer
    /// would send them.
    fn run(&mut self, until: u64) {
        while self.now < until {
            self.now += 1;
            let now = self.now;
            let (done, rest): (Vec<_>, Vec<_>) =
                self.in_flight.drain(..).partition(|(at, _, _)| *at <= now);
            self.in_flight = rest;
            for (_, probe, read) in done {
                let tracker = &mut self.tracker;
                let actions = self.hub.batch(|b| tracker.apply(b, probe, read, now));
                self.act(actions);
            }
            if self.tracker.next_due().is_none_or(|due| due > now) {
                continue;
            }
            for probe in self.tracker.due(now) {
                let read = (self.world)(probe.session, now);
                self.reads.push((probe.session, now));
                self.in_flight.push((now + (self.delay)(now), probe, read));
            }
        }
    }

    /// The process exits; its wait fires if one is registered.
    fn exit(&mut self, session: u64, pid: u32) {
        let Some(&(generation, process)) = self.watches.get(&sid(session)) else {
            return;
        };
        if process != identity(pid) {
            return;
        }
        let tracker = &mut self.tracker;
        let actions = self
            .hub
            .batch(|b| tracker.exited(b, sid(session), generation, process));
        self.act(actions);
    }

    /// The agent the pane shows, and whether it is stale.
    fn shown(&self, session: u64) -> Option<(String, bool)> {
        self.hub
            .snapshot()
            .rows
            .into_iter()
            .find(|row| row.session == sid(session))
            .map(|row| (row.status.cli.as_str().to_owned(), row.status.stale))
    }

    fn agent(&self, session: u64) -> Option<String> {
        self.shown(session).map(|(cli, _)| cli)
    }

    /// The badge the pane shows instead of a run.
    fn badge(&self, session: u64) -> Option<String> {
        self.hub
            .snapshot()
            .badges
            .into_iter()
            .find(|badge| badge.session == sid(session))
            .map(|badge| badge.cli.as_str().to_owned())
    }
}

/// A shell that runs `cli` as `pid` from `from` on, idle before.
fn starts(cli: &'static str, pid: u32, from: u64) -> World {
    Box::new(move |_, at| {
        if at >= from {
            agent(cli, pid)
        } else {
            ForegroundRead::NoForeground
        }
    })
}

#[test]
fn a_slow_start_binds_after_an_idle_first_read() {
    let mut sim = Sim::new(starts("claude-code", CLAUDE, 1200));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(1000);
    assert_eq!(sim.agent(1), None);
    sim.run(4000);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), false)));
    // Bound: reading stops, and the exit wait is registered.
    let reads = sim.reads.len();
    sim.run(9000);
    assert_eq!(sim.reads.len(), reads);
    assert_eq!(sim.watches[&sid(1)].1, identity(CLAUDE));
}

#[test]
fn the_window_reads_at_the_planned_probes_and_then_stops() {
    let mut sim = Sim::new(Box::new(|_, _| ForegroundRead::NoForeground));
    sim.attach(local(1), false);
    sim.run(5000);
    let reads: Vec<u64> = sim.reads.iter().map(|(_, at)| *at).collect();
    assert_eq!(reads, PROBES_MS);
    assert!(!sim.tracker.reading(sid(1)));
    // An idle prompt is never polled.
    sim.run(20_000);
    assert_eq!(sim.reads.len(), 4);
}

#[test]
fn an_identity_read_once_or_without_interactive_evidence_never_binds() {
    // Seen once: the confirmation finds the shell idle again.
    let mut sim = Sim::new(Box::new(|_, at| {
        if (200..400).contains(&at) {
            agent("codex", CODEX)
        } else {
            ForegroundRead::NoForeground
        }
    }));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(5000);
    assert_eq!(sim.agent(1), None);

    // Seen throughout, with only inherited modes: no interactive evidence.
    let mut sim = Sim::new(starts("codex", CODEX, 0));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: false });
    sim.run(5000);
    assert_eq!(sim.agent(1), None);
    // A fresh mode edge later supplies it.
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(6000);
    assert_eq!(sim.agent(1).as_deref(), Some("codex"));
}

#[test]
fn the_two_samples_are_at_least_300_ms_apart() {
    let mut sim = Sim::new(starts("codex", CODEX, 0));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    // The mode edge read at ~150 ms and the confirmation 350 ms later.
    sim.run(400);
    assert_eq!(sim.agent(1), None);
    sim.run(700);
    assert_eq!(sim.agent(1).as_deref(), Some("codex"));
}

#[test]
fn attach_binds_on_trusted_mode_state_and_a_verified_identity() {
    let mut sim = Sim::new(starts("claude-code", CLAUDE, 0));
    sim.attach(local(1), true);
    sim.run(3000);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), false)));

    let mut sim = Sim::new(starts("claude-code", CLAUDE, 0));
    sim.attach(local(1), false);
    sim.run(9000);
    assert_eq!(sim.agent(1), None);
}

#[test]
fn a_failed_read_keeps_the_run_stale_retries_and_comes_back_fresh() {
    let mut sim = Sim::new(Box::new(|_, at| {
        if (3500..4500).contains(&at) {
            ForegroundRead::Failed(ReadFailure::Snapshot)
        } else {
            agent("claude-code", CLAUDE)
        }
    }));
    sim.attach(local(1), true);
    sim.run(3400);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), false)));
    // The trace's second submit, to the fresh run: one check read.
    sim.evidence(1, Evidence::Submit);
    sim.run(4300);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), true)));
    sim.run(9000);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), false)));
}

#[test]
fn failures_retry_at_250_1000_and_3000_ms_then_wait_for_evidence() {
    let mut sim = Sim::new(Box::new(|_, _| {
        ForegroundRead::Unavailable(Unavailable::AccessDenied)
    }));
    sim.attach(local(1), false);
    sim.run(20_000);
    let reads: Vec<u64> = sim.reads.iter().map(|(_, at)| *at).collect();
    // The window's four probes, and a retry 250, 1000 and 3000 ms after the
    // first three failures were applied (at 160, 420 and 560); after three,
    // only fresh evidence reads again.
    assert_eq!(reads, [150, 410, 550, 1300, 1420, 2000, 3560]);
    sim.run(40_000);
    assert_eq!(sim.reads.len(), 7);
}

#[test]
fn a_read_that_resolves_after_a_reset_changes_nothing() {
    let mut sim = Sim::new(starts("codex", CODEX, 300));
    sim.delay = Box::new(|at| if (850..1050).contains(&at) { 1000 } else { 10 });
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(1500);
    // The confirmation, issued 350 ms after the first sample was applied
    // at 560, is still in flight.
    assert_eq!(sim.reads.last(), Some(&(sid(1), 910)));
    assert_eq!(sim.in_flight.len(), 1);
    assert_eq!(sim.agent(1), None);
    // The session ends: the attach path ends it in the hub, and the
    // tracker forgets it.
    sim.hub.batch(|b| b.end(sid(1)));
    let actions = sim.tracker.forget(sid(1));
    sim.act(actions);
    sim.run(6000);
    assert_eq!(sim.hub.snapshot().rows, []);
}

#[test]
fn a_slow_read_of_a_replaced_session_never_shows_its_agent() {
    // The old shell runs Claude; the new one starts Codex at 2800 ms.
    let mut sim = Sim::new(Box::new(|session, at| {
        if session == sid(1) {
            if at >= 200 {
                agent("claude-code", CLAUDE)
            } else {
                ForegroundRead::NoForeground
            }
        } else if at >= 2800 {
            agent("codex", CODEX)
        } else {
            ForegroundRead::NoForeground
        }
    }));
    sim.delay = Box::new(|at| if (550..950).contains(&at) { 1600 } else { 10 });
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(1000);
    // Replacement: a new session and shell take the pane.
    sim.hub.batch(|b| b.end(sid(1)));
    let actions = sim.tracker.forget(sid(1));
    sim.act(actions);
    sim.attach(local(2), false);
    sim.run(1200);
    sim.evidence(2, Evidence::Submit);
    sim.run(2300);
    assert_eq!(sim.hub.snapshot().rows, []);
    sim.run(2600);
    assert_eq!(sim.hub.snapshot().rows, []);
    sim.evidence(2, Evidence::ModeEdge { fresh: true });
    sim.run(6000);
    assert_eq!(sim.agent(2).as_deref(), Some("codex"));
    assert_eq!(sim.agent(1), None);
}

#[test]
fn a_reconnect_keeps_the_run_stale_until_a_read_verifies_it() {
    let mut sim = Sim::new(starts("claude-code", CLAUDE, 0));
    sim.attach(in_pane(1, 7), true);
    sim.run(1900);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), false)));
    // The link drops at 2000: the end path tells the tracker, which marks
    // the run stale in both places and holds it for the rebind.
    sim.run(2000);
    let tracker = &mut sim.tracker;
    let actions = sim.hub.batch(|b| tracker.disconnected(b, sid(1)));
    sim.act(actions);
    sim.run(3000);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), true)));
    sim.run(4000);
    let rebound = sim.hub.batch(|b| b.rebind(sid(1), in_pane(2, 7))).unwrap();
    let now = sim.now;
    let actions = sim
        .tracker
        .rebind(sid(1), sid(2), ProbeRoot::new(2), rebound, now);
    sim.act(actions);
    assert!(rebound.kept);
    assert_eq!(sim.shown(2), Some(("claude-code".into(), true)));
    sim.run(7100);
    assert_eq!(sim.shown(2), Some(("claude-code".into(), false)));
    assert_eq!(sim.watches[&sid(2)], (rebound.generation, identity(CLAUDE)));
}

#[test]
fn a_to_b_in_one_shell_replaces_the_run_through_its_exit() {
    let mut sim = Sim::new(Box::new(|_, at| match at {
        200..5000 => agent("claude-code", CLAUDE),
        10_300.. => agent("codex", CODEX),
        _ => ForegroundRead::NoForeground,
    }));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(4000);
    let first = sim.hub.snapshot().rows[0].id;
    sim.run(5000);
    sim.exit(1, CLAUDE);
    sim.run(8100);
    assert_eq!(sim.agent(1), None);
    sim.run(9000);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(12_100);
    let rows = sim.hub.snapshot().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].status.cli.as_str(), "codex");
    assert_ne!(rows[0].id, first);
}

#[test]
fn another_identity_in_front_ends_the_run_and_binds_the_new_one() {
    let mut sim = Sim::new(Box::new(|_, at| {
        if at < 3000 {
            agent("claude-code", CLAUDE)
        } else {
            agent("codex", CODEX)
        }
    }));
    sim.attach(local(1), true);
    sim.run(2500);
    assert_eq!(sim.agent(1).as_deref(), Some("claude-code"));
    // The exit wait was lost; a read on new evidence finds another process.
    sim.watches.clear();
    sim.run(3100);
    sim.evidence(1, Evidence::CommandStart);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(6000);
    assert_eq!(sim.agent(1).as_deref(), Some("codex"));
    assert_eq!(sim.watches[&sid(1)].1, identity(CODEX));
}

#[test]
fn a_stopped_job_stays_stale_and_fg_verifies_the_same_run() {
    let mut sim = Sim::new(Box::new(|_, at| match at {
        3000..9000 => ForegroundRead::Unavailable(Unavailable::Suspended),
        _ => agent("claude-code", CLAUDE),
    }));
    sim.attach(local(1), true);
    sim.run(2900);
    let id = sim.hub.snapshot().rows[0].id;
    // Ctrl+Z, then the shell prompt prints its boundary.
    sim.evidence(1, Evidence::PromptReturn);
    sim.run(9900);
    // The window and its retries are spent while the job is stopped.
    assert_eq!(sim.shown(1), Some(("claude-code".into(), true)));
    assert!(!sim.tracker.reading(sid(1)));
    assert_eq!(sim.tracker.next_due(), None);
    // fg and Enter: the stale run is checked again.
    sim.run(10_000);
    sim.evidence(1, Evidence::Submit);
    sim.run(13_000);
    let rows = sim.hub.snapshot().rows;
    assert_eq!((rows[0].id, rows[0].status.stale), (id, false));
}

#[test]
fn a_verified_prompt_return_ends_the_run() {
    let mut sim = Sim::new(Box::new(|_, at| {
        if at < 3000 {
            agent("codex", CODEX)
        } else {
            ForegroundRead::NoForeground
        }
    }));
    sim.attach(local(1), true);
    sim.run(2500);
    assert_eq!(sim.agent(1).as_deref(), Some("codex"));
    sim.run(3100);
    sim.evidence(1, Evidence::PromptReturn);
    sim.run(4000);
    assert_eq!(sim.agent(1), None);
    assert!(sim.watches.is_empty());
}

#[test]
fn enter_in_a_tui_makes_one_check_read_and_never_restarts_the_window() {
    let mut sim = Sim::new(starts("claude-code", CLAUDE, 0));
    sim.attach(local(1), true);
    sim.run(3000);
    let reads = sim.reads.len();
    for _ in 0..50 {
        sim.evidence(1, Evidence::Submit);
        sim.evidence(1, Evidence::ModeEdge { fresh: true });
        let next = sim.now + 7;
        sim.run(next);
    }
    sim.run(4999);
    // The burst lasts 350 ms: one check read for all 50, no window.
    assert_eq!(sim.reads.len(), reads + 1);
    assert_eq!(sim.reads[reads].1, 3150);
    assert!(!sim.tracker.reading(sid(1)));
    // A submit just under 2 s after the check that began at 3000 makes
    // none; one at 2 s makes the next.
    sim.evidence(1, Evidence::Submit);
    sim.run(5000);
    sim.evidence(1, Evidence::Submit);
    sim.run(9000);
    assert_eq!(sim.reads.len(), reads + 2);
    assert_eq!(sim.reads[reads + 1].1, 5150);
}

#[test]
fn a_burst_of_submits_before_binding_keeps_one_window() {
    let mut sim = Sim::new(Box::new(|_, _| ForegroundRead::NoForeground));
    sim.attach(local(1), false);
    sim.run(3000);
    for _ in 0..40 {
        sim.evidence(1, Evidence::Submit);
        let next = sim.now + 20;
        sim.run(next);
    }
    sim.run(10_000);
    let reads: Vec<u64> = sim.reads[4..].iter().map(|(_, at)| *at).collect();
    // One window from the first submit at 3000 ms, then one from the last
    // at 3780 once that window's last probe left at 5000: its probes at
    // 3930 and 4330 are past, leaving 5080 and 5780. No window has more
    // than its four planned probes.
    assert_eq!(reads, [3150, 3550, 4300, 5000, 5080, 5780]);
}

#[test]
fn the_same_cli_in_two_panes_makes_two_runs_read_in_one_batch() {
    let mut sim = Sim::new(Box::new(|session, _| {
        if session == sid(1) {
            agent("codex", CODEX)
        } else {
            agent("codex", CODEX + 1)
        }
    }));
    sim.attach(local(1), true);
    sim.attach(local(2), true);
    sim.run(3000);
    let rows = sim.hub.snapshot().rows;
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].id, rows[1].id);
    // Both panes' reads left together each time.
    let at = |s: u64| -> Vec<u64> {
        sim.reads
            .iter()
            .filter(|(x, _)| *x == sid(s))
            .map(|(_, t)| *t)
            .collect()
    };
    assert_eq!(at(1), at(2));
}

#[test]
fn a_stale_exit_callback_or_watch_failure_changes_nothing() {
    let mut sim = Sim::new(starts("codex", CODEX, 0));
    sim.attach(local(1), true);
    sim.run(3000);
    let old = sim.tracker.generation(sid(1)).unwrap();
    // A reset moves the pane on; the run is gone.
    let tracker = &mut sim.tracker;
    let actions = sim.hub.batch(|b| tracker.reset(b, sid(1)));
    sim.act(actions);
    let next = sim.tracker.generation(sid(1)).unwrap();
    let tracker = &mut sim.tracker;
    let late = sim
        .hub
        .batch(|b| tracker.exited(b, sid(1), old, identity(CODEX)));
    assert_eq!(late, []);
    let tracker = &mut sim.tracker;
    let failed = sim.hub.batch(|b| {
        tracker.watch_failed(
            b,
            sid(1),
            old,
            identity(CODEX),
            ExitWatchError::Failed(ReadFailure::Identity),
            3000,
        )
    });
    assert_eq!(failed, []);
    assert_eq!(sim.tracker.generation(sid(1)), Some(next));
}

#[test]
fn a_gone_process_at_registration_is_a_verified_exit() {
    let mut sim = Sim::new(starts("codex", CODEX, 0));
    sim.attach(local(1), true);
    sim.run(3000);
    let generation = sim.tracker.generation(sid(1)).unwrap();
    let tracker = &mut sim.tracker;
    let actions = sim.hub.batch(|b| {
        tracker.watch_failed(
            b,
            sid(1),
            generation,
            identity(CODEX),
            ExitWatchError::Gone,
            3000,
        )
    });
    assert_eq!(actions, [Action::DropWatch { session: sid(1) }]);
    assert_eq!(sim.hub.snapshot().rows, []);
}

#[test]
fn a_managed_takeover_stops_all_work_for_the_pane() {
    let mut sim = Sim::new(starts("claude-code", CLAUDE, 0));
    sim.attach(local(1), true);
    sim.run(3000);
    sim.hub.batch(|b| b.mark_managed(sid(1)));
    let actions = sim.tracker.forget(sid(1));
    assert_eq!(actions, [Action::DropWatch { session: sid(1) }]);
    sim.act(actions);
    let reads = sim.reads.len();
    sim.tracker.evidence(sid(1), Evidence::Submit, 3001);
    sim.run(9000);
    assert_eq!((sim.reads.len(), sim.hub.snapshot().rows.len()), (reads, 0));
}

#[test]
fn switching_off_drops_every_wait_and_leaves_no_work() {
    let mut sim = Sim::new(starts("codex", CODEX, 0));
    sim.attach(local(1), true);
    sim.attach(local(2), true);
    sim.run(3000);
    let mut dropped = sim.tracker.shutdown();
    dropped.sort_by_key(|a| match a {
        Action::DropWatch { session } | Action::WatchExit { session, .. } => session.get(),
    });
    assert_eq!(
        dropped,
        [
            Action::DropWatch { session: sid(1) },
            Action::DropWatch { session: sid(2) }
        ]
    );
    assert_eq!(sim.tracker.next_due(), None);
}

#[test]
fn a_failed_exit_registration_is_asked_again_when_a_read_verifies_the_run() {
    let mut sim = Sim::new(starts("claude-code", CLAUDE, 0));
    sim.failing_watches = 1;
    sim.attach(local(1), true);
    sim.run(3000);
    // The first wait failed; the retry read verified the run and asked again.
    assert_eq!(sim.shown(1), Some(("claude-code".into(), false)));
    assert_eq!(sim.watches[&sid(1)].1, identity(CLAUDE));
    sim.exit(1, CLAUDE);
    assert_eq!(sim.hub.snapshot().rows, []);
}

#[test]
fn exit_registration_that_keeps_failing_stops_reading_and_leaves_the_run_stale() {
    let mut sim = Sim::new(starts("claude-code", CLAUDE, 0));
    sim.failing_watches = usize::MAX;
    sim.attach(local(1), true);
    sim.run(10_000);
    let reads = sim.reads.len();
    sim.run(40_000);
    assert_eq!(sim.reads.len(), reads);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), true)));
    assert_eq!(sim.tracker.next_due(), None);
    // The next submit makes one more attempt, and only one.
    sim.evidence(1, Evidence::Submit);
    sim.run(60_000);
    assert_eq!(sim.reads.len(), reads + 1);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), true)));
}

#[test]
fn interactive_evidence_ends_with_its_window() {
    // `vim` first, read as another process; a CLI that changes no mode later.
    let mut sim = Sim::new(Box::new(|_, at| {
        if at < 10_000 {
            ForegroundRead::OtherProcess
        } else {
            agent("codex", CODEX)
        }
    }));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(60_000);
    assert!(!sim.tracker.reading(sid(1)));
    sim.evidence(1, Evidence::Submit);
    sim.run(65_000);
    assert_eq!(sim.agent(1), None);
    // Only a new fresh edge is evidence for this run.
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(66_000);
    assert_eq!(sim.agent(1).as_deref(), Some("codex"));
}

#[test]
fn a_slow_second_read_is_not_300_ms_after_the_first() {
    let mut sim = Sim::new(starts("claude-code", CLAUDE, 0));
    sim.delay = Box::new(|at| if at == 250 { 220 } else { 10 });
    sim.attach(local(1), true);
    sim.run(200);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    // Read 1 issued at 150 and applied at 160; read 2 issued at 250 and
    // applied at 470, 310 ms after read 1 but sampled 90 ms after it.
    sim.run(480);
    assert_eq!(sim.agent(1), None);
    sim.run(530);
    let reads: Vec<u64> = sim.reads.iter().map(|(_, at)| *at).collect();
    assert_eq!(reads, [150, 250, 510]);
    assert_eq!(sim.agent(1).as_deref(), Some("claude-code"));
}

#[test]
fn a_read_in_flight_when_the_run_exits_changes_nothing() {
    let mut sim = Sim::new(Box::new(|_, at| match at {
        3100..3200 => ForegroundRead::Failed(ReadFailure::Snapshot),
        ..3500 => agent("claude-code", CLAUDE),
        _ => ForegroundRead::NoForeground,
    }));
    sim.delay = Box::new(|at| if at == 3150 { 1000 } else { 10 });
    sim.attach(local(1), true);
    sim.run(3000);
    let before = sim.tracker.generation(sid(1)).unwrap();
    // A submit's check read leaves at 3150 and fails at 4150.
    sim.evidence(1, Evidence::Submit);
    sim.run(3500);
    assert_eq!(sim.in_flight.len(), 1);
    sim.exit(1, CLAUDE);
    assert!(sim.tracker.generation(sid(1)).unwrap() > before);
    let reads = sim.reads.len();
    sim.run(9000);
    // The late failure neither retries on an idle shell nor shows anything.
    assert_eq!(sim.reads.len(), reads);
    assert_eq!(sim.hub.snapshot().rows, []);
    assert!(!sim.tracker.reading(sid(1)));
}

#[test]
fn a_mode_edge_is_read_within_50_ms_when_a_probe_is_due_later() {
    let mut sim = Sim::new(Box::new(|_, _| ForegroundRead::NoForeground));
    sim.attach(local(1), false);
    sim.run(60);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(5000);
    assert_eq!(sim.reads[0].1, 110);
}

#[test]
fn a_reset_moves_the_hub_and_the_tracker_together() {
    let mut sim = Sim::new(starts("codex", CODEX, 0));
    sim.attach(local(1), true);
    sim.run(3000);
    let before = sim.tracker.generation(sid(1)).unwrap();
    let tracker = &mut sim.tracker;
    let actions = sim.hub.batch(|b| tracker.reset(b, sid(1)));
    assert_eq!(actions, [Action::DropWatch { session: sid(1) }]);
    sim.act(actions);
    assert_eq!(sim.hub.snapshot().rows, []);
    assert!(sim.tracker.generation(sid(1)).unwrap() > before);
    // New evidence binds again under the generation both sides share.
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(6000);
    assert_eq!(sim.agent(1).as_deref(), Some("codex"));
}

/// The reads of session 1 at or after `from` and before `to`.
fn reads_between(sim: &Sim, from: u64, to: u64) -> Vec<u64> {
    sim.reads
        .iter()
        .filter(|(s, at)| *s == sid(1) && (from..to).contains(at))
        .map(|(_, at)| *at)
        .collect()
}

/// `vim` until 300, an idle prompt until 700, then a CLI that changes no
/// mode.
fn vim_then_codex() -> World {
    Box::new(|_, at| match at {
        ..300 => ForegroundRead::OtherProcess,
        300..700 => ForegroundRead::NoForeground,
        _ => agent("codex", CODEX),
    })
}

#[test]
fn one_commands_interactive_evidence_never_binds_the_next() {
    // With marks: `vim`'s prompt return ends its evidence.
    let mut sim = Sim::new(vim_then_codex());
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(300);
    sim.evidence(1, Evidence::PromptReturn);
    sim.run(700);
    sim.evidence(1, Evidence::Submit);
    sim.run(10_000);
    assert_eq!(sim.agent(1), None);

    // Without marks: the idle read after `vim` was read ends it.
    let mut sim = Sim::new(vim_then_codex());
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(700);
    sim.evidence(1, Evidence::Submit);
    sim.run(10_000);
    assert_eq!(sim.agent(1), None);

    // Trusted attach evidence ends the same way.
    let mut sim = Sim::new(vim_then_codex());
    sim.attach(local(1), true);
    sim.run(700);
    sim.evidence(1, Evidence::Submit);
    sim.run(10_000);
    assert_eq!(sim.agent(1), None);

    // Without marks, an edge `vim` makes after it was last read (at 150)
    // goes at the idle read that follows it (at 330).
    let mut sim = Sim::new(vim_then_codex());
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(280);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(700);
    sim.evidence(1, Evidence::Submit);
    sim.run(10_000);
    assert_eq!(sim.agent(1), None);

    // Without marks, `vim` read once and then a CLI with no idle read
    // between them: the CLI keeps only evidence from after `vim`'s read.
    let mut sim = Sim::new(Box::new(|_, at| match at {
        ..300 => ForegroundRead::OtherProcess,
        300..400 => ForegroundRead::NoForeground,
        _ => agent("codex", CODEX),
    }));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(400);
    sim.evidence(1, Evidence::Submit);
    sim.run(10_000);
    assert_eq!(sim.agent(1), None);

    // A command that quits before any read sees it: only its prompt
    // return ends its evidence, since a first idle read is inconclusive.
    let mut sim = Sim::new(starts("codex", CODEX, 700));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(130);
    sim.evidence(1, Evidence::PromptReturn);
    sim.run(700);
    sim.evidence(1, Evidence::Submit);
    sim.run(10_000);
    assert_eq!(sim.agent(1), None);
}

#[test]
fn a_slow_idle_read_keeps_the_edge_of_the_next_command() {
    let mut sim = Sim::new(vim_then_codex());
    sim.delay = Box::new(|at| if at == 550 { 400 } else { 10 });
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    // The idle read leaves at 550 and lands at 950, after the next
    // command's submit and edge: it clears only what came before 550.
    sim.run(700);
    sim.evidence(1, Evidence::Submit);
    sim.run(720);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(5000);
    assert_eq!(sim.agent(1).as_deref(), Some("codex"));
}

#[test]
fn a_submit_during_a_window_gets_its_own_probes_after_it() {
    // A submit once the last probe has left opens its own window.
    let mut sim = Sim::new(Box::new(|_, _| ForegroundRead::NoForeground));
    sim.attach(local(1), false);
    sim.run(2005);
    assert_eq!(sim.in_flight.len(), 1);
    sim.evidence(1, Evidence::Submit);
    sim.run(10_000);
    assert_eq!(reads_between(&sim, 2001, 10_000), [2155, 2555, 3305, 4005]);

    // One before it waits for the last probe, then starts from its time.
    let mut sim = Sim::new(Box::new(|_, _| ForegroundRead::NoForeground));
    sim.attach(local(1), false);
    sim.run(1900);
    sim.evidence(1, Evidence::Submit);
    sim.run(10_000);
    assert_eq!(
        reads_between(&sim, 1900, 10_000),
        [2000, 2050, 2450, 3200, 3900]
    );
}

#[test]
fn enter_to_a_run_without_an_exit_wait_opens_one_window_per_spacing() {
    let mut sim = Sim::new(starts("claude-code", CLAUDE, 0));
    sim.failing_watches = usize::MAX;
    sim.attach(local(1), true);
    sim.run(10_000);
    assert_eq!(sim.tracker.next_due(), None);
    for at in [10_000, 10_200, 10_400] {
        sim.run(at);
        sim.evidence(1, Evidence::Submit);
    }
    sim.run(12_000);
    // One read within 2 s, and one held read after it.
    assert_eq!(reads_between(&sim, 10_000, 12_000), [10_150]);
    sim.run(20_000);
    assert_eq!(reads_between(&sim, 12_000, 20_000), [12_000]);
    // Enter every 200 ms for 10 s: one read per spacing.
    while sim.now < 30_000 {
        sim.evidence(1, Evidence::Submit);
        let next = sim.now + 200;
        sim.run(next);
    }
    assert!(reads_between(&sim, 20_000, 30_000).len() <= 6);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), true)));
}

#[test]
fn any_evidence_for_a_run_without_an_exit_wait_opens_one_window_per_spacing() {
    // A mode edge every 10 ms; boundaries every 10 ms; Enter with an edge
    // every 500 ms, as a TUI does. Each read would ask for the wait again.
    let streams: [(u64, &[Evidence]); 3] = [
        (10, &[Evidence::ModeEdge { fresh: true }]),
        (10, &[Evidence::CommandStart, Evidence::PromptReturn]),
        (500, &[Evidence::Submit, Evidence::ModeEdge { fresh: true }]),
    ];
    for (every, evidence) in streams {
        let mut sim = Sim::new(starts("claude-code", CLAUDE, 0));
        sim.failing_watches = usize::MAX;
        sim.attach(local(1), true);
        sim.run(10_000);
        assert_eq!(sim.tracker.next_due(), None);
        let mut i = 0;
        while sim.now < 20_000 {
            sim.evidence(1, evidence[i % evidence.len()]);
            if every == 500 {
                // Enter and its edge arrive together.
                sim.evidence(1, evidence[1]);
            }
            i += 1;
            let next = sim.now + every;
            sim.run(next);
        }
        let reads = reads_between(&sim, 10_000, 20_000).len();
        assert!(reads <= 6, "{reads} reads for {evidence:?}");
        assert_eq!(sim.shown(1), Some(("claude-code".into(), true)));
    }
}

#[test]
fn boundaries_on_a_fresh_run_open_one_window_per_spacing() {
    let mut sim = Sim::new(starts("claude-code", CLAUDE, 0));
    sim.attach(local(1), true);
    sim.run(3000);
    let mut command = true;
    while sim.now < 13_000 {
        let evidence = if command {
            Evidence::CommandStart
        } else {
            Evidence::PromptReturn
        };
        command = !command;
        sim.evidence(1, evidence);
        let next = sim.now + 10;
        sim.run(next);
    }
    // About one read per 2 s, against six a second before.
    assert!(reads_between(&sim, 3000, 13_000).len() <= 6);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), false)));
}

#[test]
fn mode_edges_with_no_fresh_run_read_within_a_budget() {
    let mut sim = Sim::new(Box::new(|_, at| {
        if (at / 100) % 2 == 0 {
            ForegroundRead::OtherProcess
        } else {
            ForegroundRead::NoForeground
        }
    }));
    sim.attach(local(1), false);
    sim.run(100);
    while sim.now < 10_100 {
        sim.evidence(1, Evidence::ModeEdge { fresh: true });
        let next = sim.now + 10;
        sim.run(next);
    }
    sim.run(20_000);
    // Six budget periods at most: per period a window's four probes, the
    // edge reads and one shared read. Before, a read every 60 ms.
    let budget = 6 * (PROBES_MS.len() + EDGE_READS + 1);
    let reads = reads_between(&sim, 0, 20_000);
    assert!(reads.len() <= budget, "{} reads", reads.len());
    // The first edge is still read within 50 ms, and reading stops.
    assert_eq!(reads[0], 150);
    assert!(!sim.tracker.reading(sid(1)));
}

#[test]
fn an_identity_that_changes_on_every_read_stops_after_the_window() {
    // Every read finds a new process.
    let mut sim = Sim::new(Box::new(|_, at| agent("codex", u32::try_from(at).unwrap())));
    sim.attach(local(1), true);
    sim.run(10_000);
    let reads = reads_between(&sim, 0, 10_000);
    // No command was recorded, so each new identity keeps the attach
    // evidence and asks for a confirmation 350 ms after its first sample.
    // The window's probes still read too. Once its last planned probe has
    // left (pulled to 1950), only one more confirmation is allowed, at
    // 2310, and reading stops.
    assert_eq!(
        reads,
        [150, 510, 870, 1230, 1300, 1590, 1660, 1950, 2020, 2310]
    );
    assert_eq!(sim.agent(1), None);
    assert_eq!(sim.tracker.next_due(), None);
}

#[test]
fn another_process_in_front_of_a_stale_run_keeps_its_retries() {
    // The exit wait fails once; the retry at 770 finds the agent's tool.
    let mut sim = Sim::new(Box::new(|_, at| match at {
        700..800 => ForegroundRead::OtherProcess,
        _ => agent("claude-code", CLAUDE),
    }));
    sim.failing_watches = 1;
    sim.attach(local(1), true);
    sim.run(5000);
    assert_eq!(reads_between(&sim, 520, 5000), [770, 1780]);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), false)));
    assert_eq!(sim.watches[&sid(1)].1, identity(CLAUDE));
    sim.exit(1, CLAUDE);
    assert_eq!(sim.hub.snapshot().rows, []);

    // With another process on every read, the retries still end.
    let mut sim = Sim::new(Box::new(|_, at| match at {
        ..600 => agent("claude-code", CLAUDE),
        _ => ForegroundRead::OtherProcess,
    }));
    sim.failing_watches = usize::MAX;
    sim.attach(local(1), true);
    sim.run(40_000);
    assert_eq!(reads_between(&sim, 520, 40_000), [770, 1780, 4790]);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), true)));
    assert_eq!(sim.tracker.next_due(), None);

    // Read failures keep their retries the same way.
    let mut sim = Sim::new(Box::new(|_, at| match at {
        3100..3200 => ForegroundRead::Failed(ReadFailure::Snapshot),
        3300..3500 => ForegroundRead::OtherProcess,
        _ => agent("claude-code", CLAUDE),
    }));
    sim.attach(local(1), true);
    sim.run(3000);
    sim.evidence(1, Evidence::Submit);
    sim.run(4000);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), true)));
    sim.run(6000);
    assert_eq!(reads_between(&sim, 3000, 6000), [3150, 3410, 4420]);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), false)));
}

#[test]
fn a_dropped_link_with_a_read_in_flight_shows_nothing_until_rebind() {
    // The confirming read leaves at 510 and lands at 610.
    let mut sim = Sim::new(starts("claude-code", CLAUDE, 0));
    sim.delay = Box::new(|at| if at == 510 { 100 } else { 10 });
    sim.attach(in_pane(1, 7), true);
    sim.run(550);
    assert_eq!(sim.in_flight.len(), 1);
    let tracker = &mut sim.tracker;
    let actions = sim.hub.batch(|b| tracker.disconnected(b, sid(1)));
    sim.act(actions);
    let reads = sim.reads.len();
    sim.run(4000);
    assert_eq!(sim.hub.snapshot().rows, []);
    assert_eq!(sim.reads.len(), reads);
    // Evidence for the dropped session reads nothing either.
    sim.evidence(1, Evidence::Submit);
    sim.run(6000);
    assert_eq!(sim.reads.len(), reads);
    assert_eq!(sim.tracker.next_due(), None);
}

#[test]
fn a_retry_in_flight_for_a_stale_run_stays_stale_after_a_drop() {
    let mut sim = Sim::new(Box::new(|session, at| match at {
        3100..3200 if session == sid(1) => ForegroundRead::Failed(ReadFailure::Snapshot),
        _ => agent("claude-code", CLAUDE),
    }));
    // The retry at 3410 is slow, and lands after the drop.
    sim.delay = Box::new(|at| if at == 3410 { 500 } else { 10 });
    sim.attach(in_pane(1, 7), true);
    sim.run(3000);
    sim.evidence(1, Evidence::Submit);
    sim.run(3500);
    assert_eq!(sim.in_flight.len(), 1);
    let tracker = &mut sim.tracker;
    let actions = sim.hub.batch(|b| tracker.disconnected(b, sid(1)));
    sim.act(actions);
    sim.run(6000);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), true)));
    // The rebind still verifies the kept run.
    let rebound = sim.hub.batch(|b| b.rebind(sid(1), in_pane(2, 7))).unwrap();
    let now = sim.now;
    let actions = sim
        .tracker
        .rebind(sid(1), sid(2), ProbeRoot::new(2), rebound, now);
    sim.act(actions);
    assert!(rebound.kept);
    sim.run(9000);
    assert_eq!(sim.shown(2), Some(("claude-code".into(), false)));
    assert_eq!(sim.watches[&sid(2)], (rebound.generation, identity(CLAUDE)));
}

#[test]
fn a_replacement_keeps_the_windows_remaining_probes() {
    let mut sim = Sim::new(Box::new(|_, at| {
        if at < 3000 {
            agent("claude-code", CLAUDE)
        } else {
            agent("codex", CODEX)
        }
    }));
    sim.attach(local(1), true);
    sim.run(2500);
    sim.watches.clear();
    sim.run(3100);
    // No mode edge: Codex has no interactive evidence yet.
    sim.evidence(1, Evidence::CommandStart);
    sim.run(6000);
    assert_eq!(reads_between(&sim, 3100, 6000), [3250, 3650, 4400, 5100]);
    assert_eq!(sim.agent(1), None);
}

#[test]
fn a_command_started_while_a_prompt_return_read_is_in_flight_is_looked_for() {
    let mut sim = Sim::new(Box::new(|_, at| match at {
        ..3000 => agent("codex", CODEX),
        3000..3300 => ForegroundRead::NoForeground,
        _ => agent("claude-code", CLAUDE),
    }));
    sim.delay = Box::new(|at| if at == 3250 { 300 } else { 10 });
    sim.attach(local(1), true);
    sim.run(3100);
    assert_eq!(sim.agent(1).as_deref(), Some("codex"));
    sim.evidence(1, Evidence::PromptReturn);
    // The read that will find the prompt leaves at 3250 and lands at 3550;
    // Claude starts at 3300 with its own submit and edge.
    sim.run(3300);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(6000);
    assert_eq!(sim.agent(1).as_deref(), Some("claude-code"));
}

/// Another process until `until`, then `cli` as `pid`.
fn other_then(until: u64, cli: &'static str, pid: u32) -> World {
    Box::new(move |_, at| {
        if at < until {
            ForegroundRead::OtherProcess
        } else {
            agent(cli, pid)
        }
    })
}

#[test]
fn a_process_read_before_the_cli_keeps_the_clis_own_evidence() {
    // Finding 1a: trusted attach state, the agent's tool read at 150, and
    // Claude from 500. The attach evidence is the run's own.
    let mut sim = Sim::new(other_then(500, "claude-code", CLAUDE));
    sim.attach(local(1), true);
    sim.run(919);
    assert_eq!(sim.agent(1), None);
    sim.run(921);
    assert_eq!(sim.agent(1).as_deref(), Some("claude-code"));
    assert_eq!(reads_between(&sim, 0, 1000), [150, 550, 910]);

    // A wrapper read at 150 and 450, around Claude's edge at 400.
    let mut sim = Sim::new(other_then(500, "claude-code", CLAUDE));
    sim.attach(local(1), false);
    sim.evidence(1, Evidence::Submit);
    sim.run(400);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(919);
    assert_eq!(sim.agent(1), None);
    sim.run(921);
    assert_eq!(sim.agent(1).as_deref(), Some("claude-code"));
    assert_eq!(reads_between(&sim, 0, 1000), [150, 450, 550, 910]);
}

#[test]
fn an_enter_after_the_first_sample_keeps_the_clis_evidence() {
    // Finding 1b: a starting CLI is another process until 1800, its edge
    // at 1800 is sampled at 1850, and the user presses Enter at 1900.
    let mut sim = Sim::new(other_then(1800, "claude-code", CLAUDE));
    sim.attach(local(1), false);
    sim.evidence(1, Evidence::Submit);
    sim.run(1800);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(1900);
    sim.evidence(1, Evidence::Submit);
    sim.run(2219);
    assert_eq!(sim.agent(1), None);
    sim.run(2221);
    assert_eq!(sim.agent(1).as_deref(), Some("claude-code"));
    assert_eq!(reads_between(&sim, 1800, 2300), [1850, 2000, 2050, 2210]);
}

#[test]
fn a_process_read_outlives_a_window_restart() {
    // Finding 2a: `git log` at 1000 with its pager's edge at 1100, read at
    // 1150 and 1300, quit at 1700; idle at 2000; then a CLI that changes no
    // mode, submitted at 2100 and sampled at 2300.
    let world = |cli_from: u64| -> World {
        Box::new(move |_, at| match at {
            1100..1700 => ForegroundRead::OtherProcess,
            _ if at >= cli_from => agent("codex", CODEX),
            _ => ForegroundRead::NoForeground,
        })
    };
    let mut sim = Sim::new(world(2200));
    sim.attach(local(1), false);
    sim.run(1000);
    sim.evidence(1, Evidence::Submit);
    sim.run(1100);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(2100);
    sim.evidence(1, Evidence::Submit);
    sim.run(10_000);
    assert_eq!(reads_between(&sim, 1000, 2400), [1150, 1300, 2000, 2300]);
    assert_eq!(sim.agent(1), None);

    // `git log; codex` in one line: no submit after the pager, so only the
    // idle read at 2000, after the window restarted, ends the pager's edge.
    let mut sim = Sim::new(world(2200));
    sim.attach(local(1), false);
    sim.run(1000);
    sim.evidence(1, Evidence::Submit);
    sim.run(1100);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(10_000);
    assert_eq!(reads_between(&sim, 1000, 2400), [1150, 1300, 2000, 2300]);
    assert_eq!(sim.agent(1), None);
}

#[test]
fn an_exit_edge_after_the_last_process_read_never_binds_the_next_cli() {
    // Finding 2b: `vim` at 0 with three startup edges at 50, read at 100
    // and 550, quits at 700 with an edge; a CLI that changes no mode is
    // submitted at 900.
    let world = || -> World {
        Box::new(|_, at| match at {
            ..700 => ForegroundRead::OtherProcess,
            700..1000 => ForegroundRead::NoForeground,
            _ => agent("codex", CODEX),
        })
    };
    let mut sim = Sim::new(world());
    sim.attach(local(1), false);
    sim.evidence(1, Evidence::Submit);
    sim.run(50);
    for _ in 0..3 {
        sim.evidence(1, Evidence::ModeEdge { fresh: true });
    }
    sim.run(700);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(900);
    sim.evidence(1, Evidence::Submit);
    sim.run(10_000);
    assert_eq!(sim.agent(1), None);

    // Three redraws that each get a read use up the edge budget, so no
    // idle read follows the exit edge before the CLI's first sample.
    let mut sim = Sim::new(world());
    sim.attach(local(1), false);
    sim.evidence(1, Evidence::Submit);
    for at in [200, 260, 320] {
        sim.run(at);
        sim.evidence(1, Evidence::ModeEdge { fresh: true });
    }
    sim.run(700);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(900);
    sim.evidence(1, Evidence::Submit);
    sim.run(10_000);
    assert_eq!(
        reads_between(&sim, 0, 1400),
        [150, 250, 310, 370, 550, 1300]
    );
    assert_eq!(sim.agent(1), None);
}

/// `git pull` until 1800, then Codex, recognizable from 2050.
fn pull_then_codex() -> World {
    Box::new(|_, at| {
        if at < 2050 {
            ForegroundRead::OtherProcess
        } else {
            agent("codex", CODEX)
        }
    })
}

#[test]
fn a_command_typed_ahead_gets_its_own_window() {
    // Finding 3a: `codex` and Enter typed at 800 during `git pull`; the
    // prompt returns and the command starts at 1800; Codex's edge at 1900
    // pulls the last probe to 1950.
    let marks: [&[Evidence]; 3] = [
        // With marks.
        &[Evidence::PromptReturn, Evidence::CommandStart],
        // Bash before 4.4: no `C` mark.
        &[Evidence::PromptReturn],
        // A command started with no submit seen: it was typed before attach.
        &[Evidence::PromptReturn, Evidence::CommandStart],
    ];
    for (i, boundaries) in marks.into_iter().enumerate() {
        let mut sim = Sim::new(pull_then_codex());
        sim.attach(local(1), false);
        if i < 2 {
            sim.evidence(1, Evidence::Submit);
            sim.run(800);
            sim.evidence(1, Evidence::Submit);
        }
        sim.run(1800);
        for &evidence in boundaries {
            sim.evidence(1, evidence);
        }
        sim.run(1900);
        sim.evidence(1, Evidence::ModeEdge { fresh: true });
        sim.run(3000);
        assert_eq!(
            reads_between(&sim, 1800, 2800),
            [1950, 2350, 2710],
            "case {i}"
        );
        assert_eq!(sim.agent(1).as_deref(), Some("codex"), "case {i}");
    }
}

#[test]
fn a_submit_after_a_last_probe_that_left_early_gets_its_window() {
    // Finding 3b: pane 1's edge at 1900 pulls its last probe to 1950, and
    // pane 2's read due at 1910 takes it early. Submit on pane 1 at 1920.
    for (slow, expected) in [
        (20, &[1910, 2070, 2470, 3220, 3920][..]),
        // The read lands at 2600: the probes already past share one read.
        (690, &[1910, 2600, 3220, 3920][..]),
    ] {
        let mut sim = Sim::new(Box::new(|_, _| ForegroundRead::NoForeground));
        sim.delay = Box::new(move |at| if at == 1910 { slow } else { 10 });
        sim.attach(local(1), false);
        sim.run(1760);
        sim.attach(local(2), false);
        sim.run(1900);
        sim.evidence(1, Evidence::ModeEdge { fresh: true });
        sim.run(1920);
        sim.evidence(1, Evidence::Submit);
        sim.run(10_000);
        assert_eq!(reads_between(&sim, 1900, 10_000), expected, "slow {slow}");
        assert!(!sim.tracker.reading(sid(1)));
    }
}

#[test]
fn accepted_limits_bind_nothing_until_a_fresh_edge() {
    // An Enter between a CLI's edge and its first sample.
    let mut sim = Sim::new(starts("codex", CODEX, 500));
    sim.attach(local(1), false);
    sim.evidence(1, Evidence::Submit);
    sim.run(400);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(420);
    sim.evidence(1, Evidence::Submit);
    sim.run(5000);
    assert_eq!(sim.agent(1), None);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(6000);
    assert_eq!(sim.agent(1).as_deref(), Some("codex"));

    // An idle read after `vim` was read drops the edge the next CLI made
    // before that read.
    let mut sim = Sim::new(Box::new(|_, at| match at {
        ..300 => ForegroundRead::OtherProcess,
        300..500 => ForegroundRead::NoForeground,
        _ => agent("codex", CODEX),
    }));
    sim.attach(local(1), false);
    sim.evidence(1, Evidence::Submit);
    sim.run(400);
    sim.evidence(1, Evidence::Submit);
    sim.run(420);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(5000);
    assert_eq!(reads_between(&sim, 400, 600), [470, 550]);
    assert_eq!(sim.agent(1), None);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(6000);
    assert_eq!(sim.agent(1).as_deref(), Some("codex"));
}

#[test]
fn freshening_a_run_keeps_what_another_producer_reported() {
    let mut sim = Sim::new(Box::new(|_, at| {
        if (3500..4500).contains(&at) {
            ForegroundRead::Failed(ReadFailure::Snapshot)
        } else {
            agent("claude-code", CLAUDE)
        }
    }));
    sim.attach(local(1), true);
    sim.run(3400);
    let generation = sim.tracker.generation(sid(1)).unwrap();
    let working = RunStatus {
        activity: Activity::Working,
        ..RunStatus::found(CliId::new("claude-code").unwrap())
    };
    sim.hub
        .batch(|b| b.report(sid(1), generation, identity(CLAUDE), working))
        .unwrap();
    sim.evidence(1, Evidence::Submit);
    sim.run(4300);
    assert_eq!(sim.shown(1), Some(("claude-code".into(), true)));
    sim.run(9000);
    let row = sim.hub.snapshot().rows.remove(0);
    assert_eq!(
        (row.status.activity, row.status.stale),
        (Activity::Working, false)
    );
}

#[test]
fn only_an_edge_that_adds_a_read_uses_the_edge_budget() {
    // Three edges merge into the probe at 150, pulling it to 110; the
    // fourth, at 300, still gets its own read within 50 ms.
    let mut sim = Sim::new(Box::new(|_, _| ForegroundRead::NoForeground));
    sim.attach(local(1), false);
    for at in [60, 70, 80] {
        sim.run(at);
        sim.evidence(1, Evidence::ModeEdge { fresh: true });
    }
    sim.run(300);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(1000);
    assert_eq!(reads_between(&sim, 0, 1000), [110, 350, 550]);
}

#[test]
fn a_process_read_ends_with_its_window_and_at_a_prompt_return() {
    // A long command read until its window closes, then ends with no mark.
    // Claude's slow start later: its first idle read is inconclusive.
    let mut sim = Sim::new(Box::new(|_, at| match at {
        ..3000 => ForegroundRead::OtherProcess,
        3000..11_200 => ForegroundRead::NoForeground,
        _ => agent("claude-code", CLAUDE),
    }));
    sim.attach(local(1), false);
    sim.run(10_000);
    assert!(!sim.tracker.reading(sid(1)));
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(14_000);
    assert_eq!(sim.agent(1).as_deref(), Some("claude-code"));

    // `vim` read at 150 and ended by its prompt return at 300. Claude's
    // submit and edge at 400, read idle at 450, start at 1200.
    let mut sim = Sim::new(Box::new(|_, at| match at {
        ..300 => ForegroundRead::OtherProcess,
        300..1200 => ForegroundRead::NoForeground,
        _ => agent("claude-code", CLAUDE),
    }));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(300);
    sim.evidence(1, Evidence::PromptReturn);
    sim.run(400);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(5000);
    assert_eq!(reads_between(&sim, 400, 600), [450, 550]);
    assert_eq!(sim.agent(1).as_deref(), Some("claude-code"));
}

#[test]
fn a_commands_own_start_mark_adds_no_window() {
    // With marks: Submit, its `C` 1 ms later, and its prompt return. The
    // `C` belongs to the submit that opened the window: four reads only.
    for end in [30, 1500, 1900] {
        let mut sim = Sim::new(Box::new(move |_, at| {
            if at < 5000 + end {
                ForegroundRead::OtherProcess
            } else {
                ForegroundRead::NoForeground
            }
        }));
        sim.attach(local(1), false);
        sim.run(5000);
        sim.evidence(1, Evidence::Submit);
        sim.run(5001);
        sim.evidence(1, Evidence::CommandStart);
        sim.run(5000 + end);
        sim.evidence(1, Evidence::PromptReturn);
        sim.run(20_000);
        assert_eq!(
            reads_between(&sim, 5000, 20_000),
            [5150, 5550, 6300, 7000],
            "end {end}"
        );
    }
}

#[test]
fn a_last_probe_that_left_early_ends_planning_with_a_retry_due() {
    // Pane 1's run is stale with retries due (the last at 6420). Its
    // window from 3200 has its last probe pulled to 5150 by an edge, and
    // pane 2's read at 5110 takes it early. Submit on pane 1 at 5120 gets
    // its own window at once.
    let mut sim = Sim::new(Box::new(|s, at| {
        if s == sid(2) {
            return ForegroundRead::NoForeground;
        }
        match at {
            ..3150 => agent("claude-code", CLAUDE),
            3150 => ForegroundRead::Failed(ReadFailure::Snapshot),
            _ => ForegroundRead::OtherProcess,
        }
    }));
    sim.attach(local(1), true);
    sim.run(3000);
    sim.evidence(1, Evidence::Submit);
    sim.run(3200);
    sim.evidence(1, Evidence::Submit);
    sim.run(4960);
    sim.attach(local(2), false);
    sim.run(5100);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(5120);
    sim.evidence(1, Evidence::Submit);
    sim.run(12_000);
    assert_eq!(
        reads_between(&sim, 5100, 12_000),
        [5110, 5270, 5670, 6420, 7120]
    );
}

/// Another process in front until `ready`, then Codex.
fn codex_from(ready: u64) -> World {
    Box::new(move |_, at| {
        if at < ready {
            ForegroundRead::OtherProcess
        } else {
            agent("codex", CODEX)
        }
    })
}

/// A prompt return: `D` then `A` in a shell that sends `C`, which follows
/// with the next command's `C`; only `A` in one without it.
fn prompt_return(sim: &mut Sim, marks: bool) {
    if marks {
        sim.evidence(1, Evidence::PromptReturn);
        sim.evidence(1, Evidence::PromptReturn);
        sim.evidence(1, Evidence::CommandStart);
    } else {
        sim.evidence(1, Evidence::PromptReturn);
    }
}

/// A submit, with its own `C` 1 ms later in a shell that sends it.
fn submit(sim: &mut Sim, marks: bool) {
    sim.evidence(1, Evidence::Submit);
    if marks {
        let next = sim.now + 1;
        sim.run(next);
        sim.evidence(1, Evidence::CommandStart);
    }
}

#[test]
fn a_command_typed_after_the_first_window_closed_gets_its_window() {
    // High 1: `git pull` at 5000, its window closes after 7000. `codex`
    // typed ahead at 8000 opens a window; the pull returns at 9800, and
    // Codex's edge at 9900 pulls the last probe to 9950.
    for marks in [true, false] {
        let mut sim = Sim::new(codex_from(10_050));
        sim.attach(local(1), false);
        sim.run(5000);
        submit(&mut sim, marks);
        sim.run(8000);
        sim.evidence(1, Evidence::Submit);
        sim.run(9800);
        prompt_return(&mut sim, marks);
        sim.run(9900);
        sim.evidence(1, Evidence::ModeEdge { fresh: true });
        sim.run(12_000);
        assert_eq!(
            reads_between(&sim, 9800, 12_000),
            [9950, 10_350, 10_710],
            "marks {marks}"
        );
        assert_eq!(sim.agent(1).as_deref(), Some("codex"), "marks {marks}");
    }
}

#[test]
fn a_command_typed_during_the_first_window_gets_its_window_after_its_own() {
    // `codex` typed at 10_800 during the window of the submit at 10_000:
    // its own window starts at 12_000. The first command returns at
    // 12_700, and Codex's edge comes at 12_750.
    for marks in [true, false] {
        let mut sim = Sim::new(codex_from(12_950));
        sim.attach(local(1), false);
        sim.run(10_000);
        submit(&mut sim, marks);
        sim.run(10_800);
        sim.evidence(1, Evidence::Submit);
        sim.run(12_700);
        prompt_return(&mut sim, marks);
        sim.run(12_750);
        sim.evidence(1, Evidence::ModeEdge { fresh: true });
        sim.run(15_000);
        // The read at 12_800 is the window's last planned probe, with the
        // edge's read merged into it.
        assert_eq!(
            reads_between(&sim, 12_700, 15_000),
            [12_800, 12_850, 13_250, 13_610],
            "marks {marks}"
        );
        assert_eq!(sim.agent(1).as_deref(), Some("codex"), "marks {marks}");
    }
}

#[test]
fn the_third_of_three_typed_lines_gets_its_window() {
    // Three lines at 5000, 5100 and 5200; prompt returns at 15_000 and
    // 16_900, and Codex's edge at 16_950.
    for marks in [true, false] {
        let mut sim = Sim::new(codex_from(17_150));
        sim.attach(local(1), false);
        sim.run(5000);
        submit(&mut sim, marks);
        for at in [5100, 5200] {
            sim.run(at);
            sim.evidence(1, Evidence::Submit);
        }
        for at in [15_000, 16_900] {
            sim.run(at);
            prompt_return(&mut sim, marks);
        }
        sim.run(16_950);
        sim.evidence(1, Evidence::ModeEdge { fresh: true });
        sim.run(20_000);
        assert_eq!(
            reads_between(&sim, 16_900, 20_000),
            [17_000, 17_050, 17_450, 17_810],
            "marks {marks}"
        );
        assert_eq!(sim.agent(1).as_deref(), Some("codex"), "marks {marks}");
    }
}

#[test]
fn a_multi_line_paste_with_marks_gets_a_window_for_its_second_command() {
    // One submit for two lines at 5000. The first returns at 6900 with the
    // second's `C`; Codex's edge at 6950.
    let mut sim = Sim::new(codex_from(7150));
    sim.attach(local(1), false);
    sim.run(5000);
    submit(&mut sim, true);
    sim.run(6900);
    prompt_return(&mut sim, true);
    sim.run(6950);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(10_000);
    assert_eq!(reads_between(&sim, 6900, 10_000), [7000, 7050, 7450, 7810]);
    assert_eq!(sim.agent(1).as_deref(), Some("codex"));
}

#[test]
fn an_empty_enter_at_the_prompt_gets_one_window() {
    for marks in [true, false] {
        let mut sim = Sim::new(Box::new(|_, _| ForegroundRead::NoForeground));
        sim.attach(local(1), false);
        sim.run(5000);
        sim.evidence(1, Evidence::Submit);
        sim.run(5003);
        sim.evidence(1, Evidence::PromptReturn);
        if marks {
            sim.evidence(1, Evidence::PromptReturn);
        }
        sim.run(20_000);
        assert_eq!(
            reads_between(&sim, 5000, 20_000),
            [5150, 5550, 6300, 7000],
            "marks {marks}"
        );
    }
}

#[test]
fn enters_read_by_a_pager_count_against_no_later_command() {
    // A pager from 5000 to 9500 reads five Enters from 8000 to 8400. Once
    // the shell is idle, a later command gets its four probes only.
    for marks in [true, false] {
        let mut sim = Sim::new(Box::new(|_, at| {
            if (5000..9500).contains(&at) {
                ForegroundRead::OtherProcess
            } else {
                ForegroundRead::NoForeground
            }
        }));
        sim.attach(local(1), false);
        sim.run(5000);
        submit(&mut sim, marks);
        for at in [8000, 8100, 8200, 8300, 8400] {
            sim.run(at);
            sim.evidence(1, Evidence::Submit);
        }
        sim.run(9500);
        sim.evidence(1, Evidence::PromptReturn);
        if marks {
            sim.evidence(1, Evidence::PromptReturn);
        }
        sim.run(20_000);
        // The window from 8000 ends at 10_000. The rest is the last Enter's
        // window, moved to the prompt return: the one extra window the
        // pager's Enters can cost. Reading stops at 11_500.
        assert_eq!(
            reads_between(&sim, 9500, 20_000),
            [10_000, 10_050, 10_800, 11_500],
            "marks {marks}"
        );
        assert!(!sim.tracker.reading(sid(1)));
        sim.evidence(1, Evidence::Submit);
        sim.run(20_100);
        sim.evidence(1, Evidence::PromptReturn);
        if marks {
            sim.evidence(1, Evidence::PromptReturn);
        }
        sim.run(30_000);
        assert_eq!(
            reads_between(&sim, 20_000, 30_000),
            [20_150, 20_550, 21_300, 22_000],
            "marks {marks}"
        );
    }
}

/// Submits at 0 and 100, and a 1 s read at 1300: the remembered submit at
/// 100 starts its window when the 2000 probe leaves at 2300, with every
/// probe already past. Run to 2305.
fn every_probe_covered() -> Sim {
    let mut sim = Sim::new(Box::new(|_, _| ForegroundRead::NoForeground));
    sim.delay = Box::new(|at| if at == 1300 { 1000 } else { 10 });
    sim.attach(local(1), false);
    sim.evidence(1, Evidence::Submit);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.run(2305);
    sim
}

#[test]
fn a_submit_after_a_window_with_every_probe_covered_gets_its_window() {
    // Low 2: without `done` set in `start`, this reaches the restart
    // branch in `settle`, which reads it the same way.
    let mut sim = every_probe_covered();
    sim.evidence(1, Evidence::Submit);
    sim.run(10_000);
    assert_eq!(
        reads_between(&sim, 2001, 10_000),
        [2300, 2455, 2855, 3605, 4305]
    );
}

#[test]
fn a_mode_edge_after_a_window_with_every_probe_covered_gets_a_full_window() {
    let mut sim = every_probe_covered();
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(10_000);
    assert_eq!(
        reads_between(&sim, 2001, 10_000),
        [2300, 2355, 2455, 2855, 3605, 4305]
    );
}

#[test]
fn a_first_command_read_as_no_process_keeps_the_typed_line_waiting() {
    // Without `C`: a builtin in front of the first command reads idle, and
    // an unreadable one reads unavailable. Neither returned to the prompt,
    // so `codex` typed ahead still gets its window at the prompt return.
    let cases: [(ForegroundRead, u64, u64); 2] = [
        (ForegroundRead::NoForeground, 8000, 9800),
        (
            ForegroundRead::Unavailable(Unavailable::AccessDenied),
            12_000,
            13_800,
        ),
    ];
    for (first, typed, end) in cases {
        let ready = end + 250;
        let label = format!("{first:?}");
        let mut sim = Sim::new(Box::new(move |_, at| {
            if at < 5000 {
                ForegroundRead::NoForeground
            } else if at < end {
                first.clone()
            } else if at < ready {
                ForegroundRead::OtherProcess
            } else {
                agent("codex", CODEX)
            }
        }));
        sim.attach(local(1), false);
        sim.run(5000);
        sim.evidence(1, Evidence::Submit);
        sim.run(typed);
        sim.evidence(1, Evidence::Submit);
        sim.run(end);
        sim.evidence(1, Evidence::PromptReturn);
        sim.run(end + 100);
        sim.evidence(1, Evidence::ModeEdge { fresh: true });
        sim.run(end + 3000);
        assert_eq!(
            reads_between(&sim, end, end + 1000),
            [end + 150, end + 550, end + 910],
            "{label}"
        );
        assert_eq!(sim.agent(1).as_deref(), Some("codex"), "{label}");
    }
}

/// A verified product in front with no interactive evidence, as a CLI at a
/// first-run question or sign-in: a badge, never a run. A fresh mode edge
/// when its own screen starts finds the run, which replaces the badge, and
/// the prompt's return takes it away.
#[test]
fn a_product_in_front_without_interactive_evidence_is_a_badge_until_its_run() {
    let mut sim = Sim::new(Box::new(|_, at| {
        if at < 9000 {
            agent("codex", CODEX)
        } else {
            ForegroundRead::NoForeground
        }
    }));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.run(3000);
    assert_eq!(sim.agent(1), None);
    assert_eq!(sim.badge(1).as_deref(), Some("codex"));
    assert!(sim.watches.is_empty(), "a badge has no exit wait");
    // Its screen starts after the user answers.
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(6000);
    assert_eq!(sim.agent(1).as_deref(), Some("codex"));
    assert_eq!(sim.badge(1), None);
}

#[test]
fn a_badge_goes_when_the_prompt_comes_back_or_another_program_runs() {
    let mut sim = Sim::new(Box::new(|_, at| {
        if at < 3000 {
            agent("codex", CODEX)
        } else {
            ForegroundRead::NoForeground
        }
    }));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.run(2900);
    assert_eq!(sim.badge(1).as_deref(), Some("codex"));
    sim.run(3100);
    sim.evidence(1, Evidence::PromptReturn);
    sim.run(5000);
    assert_eq!(sim.badge(1), None);
    assert_eq!(sim.agent(1), None);

    let mut sim = Sim::new(Box::new(|_, at| {
        if at < 3000 {
            agent("codex", CODEX)
        } else {
            ForegroundRead::OtherProcess
        }
    }));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.run(2900);
    assert_eq!(sim.badge(1).as_deref(), Some("codex"));
    sim.run(3100);
    sim.evidence(1, Evidence::Submit);
    sim.run(5000);
    assert_eq!(sim.badge(1), None);
}

/// `claude -p` marks its pane while it runs, with no run and no row, and
/// a shell that sends no marks still loses the badge when it ends: a pane
/// with a badge is read again until it is gone, and only then.
#[test]
fn a_one_shot_run_is_a_badge_read_again_until_it_ends() {
    let mut sim = Sim::new(Box::new(|_, at| {
        if (100..7000).contains(&at) {
            one_shot("claude-code", CLAUDE)
        } else {
            ForegroundRead::NoForeground
        }
    }));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.run(400);
    assert_eq!(sim.badge(1).as_deref(), Some("claude-code"));
    assert_eq!(sim.agent(1), None);
    sim.run(6900);
    assert_eq!(sim.badge(1).as_deref(), Some("claude-code"));
    // No evidence when it ends: the recheck finds the prompt.
    sim.run(7000 + BADGE_RECHECK_MS + 100);
    assert_eq!(sim.badge(1), None);
    // Gone, nothing is read any more.
    let reads = sim.reads.len();
    sim.run(20_000);
    assert_eq!(sim.reads.len(), reads);
}

#[test]
fn a_one_shot_below_a_run_changes_nothing() {
    let mut sim = Sim::new(Box::new(|_, at| {
        if (1000..3000).contains(&at) {
            one_shot("codex", CODEX)
        } else {
            agent("claude-code", CLAUDE)
        }
    }));
    sim.attach(local(1), true);
    sim.run(900);
    assert_eq!(sim.agent(1).as_deref(), Some("claude-code"));
    sim.evidence(1, Evidence::Submit);
    sim.run(4000);
    assert_eq!(sim.agent(1).as_deref(), Some("claude-code"));
    assert_eq!(sim.badge(1), None);
    // The run is still tracked and waited on.
    assert!(sim.watches.contains_key(&sid(1)));
    assert!(sim.tracker.generation(sid(1)).is_some());
}

/// A badged pane whose reads fail, as a stopped job at the prompt, retries
/// as usual and then stops reading until evidence.
#[test]
fn a_badge_whose_reads_fail_stops_reading_after_the_retries() {
    let mut sim = Sim::new(Box::new(|_, at| {
        if at < 3000 {
            one_shot("claude-code", CLAUDE)
        } else {
            ForegroundRead::Unavailable(Unavailable::Suspended)
        }
    }));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.run(2900);
    assert_eq!(sim.badge(1).as_deref(), Some("claude-code"));
    sim.run(12_000);
    let reads = sim.reads.len();
    sim.run(30_000);
    assert_eq!(
        sim.reads.len(),
        reads,
        "an idle pane with a badge was polled"
    );
}

/// A badge names the product in front: another one on a recheck takes it
/// away, so it never names a CLI that left.
#[test]
fn another_product_on_a_recheck_takes_the_badge_away() {
    let mut sim = Sim::new(Box::new(|_, at| {
        if at < 4000 {
            agent("goose", CODEX)
        } else {
            agent("amp", CLAUDE)
        }
    }));
    sim.attach(local(1), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.run(3000);
    assert_eq!(sim.badge(1).as_deref(), Some("goose"));
    sim.run(4000 + 2 * BADGE_RECHECK_MS);
    assert_eq!(sim.badge(1), None);
    assert_eq!(sim.agent(1), None);
}

/// Badged panes are read again together, one process list for all.
#[test]
fn badged_panes_are_rechecked_in_one_batch() {
    let mut sim = Sim::new(Box::new(|_, _| one_shot("codex", CODEX)));
    sim.attach(local(1), false);
    sim.attach(local(2), false);
    sim.run(100);
    sim.evidence(1, Evidence::Submit);
    sim.run(870);
    sim.evidence(2, Evidence::Submit);
    sim.run(6000);
    assert_eq!(sim.badge(1).as_deref(), Some("codex"));
    assert_eq!(sim.badge(2).as_deref(), Some("codex"));
    let late = |s: u64| -> Vec<u64> {
        sim.reads
            .iter()
            .filter(|(session, at)| *session == sid(s) && *at > 4000)
            .map(|(_, at)| *at)
            .collect()
    };
    assert_ne!(late(1), Vec::<u64>::new());
    assert_eq!(late(1), late(2));
}

/// The pane's records, and a CLI's report as the feed puts it there and the
/// driver takes the notice.
struct Reports(Arc<PaneStatus>);

impl Reports {
    fn keep(sim: &mut Sim, session: u64) -> Self {
        let status = Arc::new(PaneStatus::default());
        sim.tracker.keep(sid(session), status.clone());
        Self(status)
    }

    fn blocked(&self, sim: &mut Sim, session: u64) {
        self.0.report(tauminus_domain::osc_status::StatusReport {
            state: tauminus_domain::osc_status::StatusState::Blocked(None),
            question: None,
            app: Some("codex".into()),
            id: None,
        });
        for change in sim.tracker.reported(sid(session), sim.now) {
            let tracker = &mut sim.tracker;
            sim.hub
                .batch(|batch| tracker.apply_report(batch, sid(session), change));
        }
    }
}

/// What is in front, changed by the test as time goes.
fn front() -> (std::rc::Rc<std::cell::RefCell<ForegroundRead>>, World) {
    let front = std::rc::Rc::new(std::cell::RefCell::new(ForegroundRead::NoForeground));
    let read = std::rc::Rc::clone(&front);
    (front, Box::new(move |_, _| read.borrow().clone()))
}

fn activity(sim: &Sim) -> Option<Activity> {
    let rows = sim.hub.snapshot().rows;
    rows.first().map(|row| row.status.activity)
}

#[test]
fn an_idle_read_sampled_before_a_new_cli_keeps_its_report() {
    let (front, world) = front();
    let mut sim = Sim::new(world);
    sim.delay = Box::new(|_| 500);
    *front.borrow_mut() = agent("codex", CODEX);
    sim.attach(local(1), true);
    let reports = Reports::keep(&mut sim, 1);
    sim.run(3000);
    assert_eq!(activity(&sim), Some(Activity::Unknown));
    // The check read of an Enter samples the shell, and is still out when the
    // next CLI asks.
    *front.borrow_mut() = ForegroundRead::NoForeground;
    sim.evidence(1, Evidence::Submit);
    sim.run(3200);
    *front.borrow_mut() = agent("codex", CODEX + 1);
    reports.blocked(&mut sim, 1);
    sim.run(9000);
    assert_eq!(activity(&sim), Some(Activity::NeedsInput));
}

#[test]
fn an_idle_read_after_another_program_keeps_a_later_report() {
    let (front, world) = front();
    let mut sim = Sim::new(world);
    sim.delay = Box::new(|_| 500);
    *front.borrow_mut() = ForegroundRead::OtherProcess;
    sim.attach(local(1), false);
    let reports = Reports::keep(&mut sim, 1);
    sim.run(700);
    *front.borrow_mut() = ForegroundRead::NoForeground;
    sim.run(1400);
    *front.borrow_mut() = agent("codex", CODEX);
    reports.blocked(&mut sim, 1);
    sim.run(9000);
    assert_eq!(activity(&sim), Some(Activity::NeedsInput));
}

/// A report a command printed, with no process found for it, is not the state
/// of a CLI started later.
#[test]
fn a_report_with_nothing_in_front_is_not_a_later_clis() {
    let (front, world) = front();
    let mut sim = Sim::new(world);
    sim.attach(local(1), false);
    let reports = Reports::keep(&mut sim, 1);
    sim.run(3000);
    reports.blocked(&mut sim, 1);
    sim.run(9000);
    *front.borrow_mut() = agent("codex", CODEX);
    sim.evidence(1, Evidence::Submit);
    sim.evidence(1, Evidence::ModeEdge { fresh: true });
    sim.run(15_000);
    assert_eq!(activity(&sim), Some(Activity::Unknown));
}

/// A CLI that is slow to show as itself still gets the report that opened its
/// window, however late a read confirms it.
#[test]
fn a_cli_confirmed_late_still_gets_its_report() {
    let (front, world) = front();
    let mut sim = Sim::new(world);
    sim.attach(local(1), false);
    let reports = Reports::keep(&mut sim, 1);
    sim.run(3000);
    *front.borrow_mut() = ForegroundRead::OtherProcess;
    reports.blocked(&mut sim, 1);
    sim.run(20_000);
    assert_eq!(activity(&sim), None);
    *front.borrow_mut() = agent("codex", CODEX);
    sim.evidence(1, Evidence::Submit);
    sim.run(30_000);
    assert_eq!(activity(&sim), Some(Activity::NeedsInput));
}
