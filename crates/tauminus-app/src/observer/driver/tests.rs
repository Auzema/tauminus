// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The task, driven through the feed as the session path drives it, on a
//! paused clock, against the fake probe.

use std::sync::Arc;
use std::time::Duration;

use tauminus_domain::{HostRef, SessionId, SessionKind, SessionMeta};

use tauminus_domain::agent_status::{Activity, TurnResult};

use super::Driver;
use crate::observer::fake::{FakeProbe, identity};
use crate::observer::feed::{Feed, PaneFeed};
use crate::observer::{ObservationHub, Observations, ObserverMode};
use crate::ports::{
    Candidate, CliId, ForegroundProbe, ForegroundRead, ObserverCapability, ProbeRoot,
};

const CLAUDE: u32 = 10;
const CODEX: u32 = 20;

fn root(session: u64) -> ProbeRoot {
    ProbeRoot::new(100 + session)
}

fn agent(cli: &str, pid: u32) -> ForegroundRead {
    ForegroundRead::Candidate(Candidate {
        cli: CliId::new(cli).unwrap(),
        process: identity(pid),
    })
}

struct World {
    hub: Arc<ObservationHub>,
    probe: Arc<FakeProbe>,
    feed: Option<Feed>,
    task: tokio::task::JoinHandle<()>,
}

impl World {
    fn new() -> Self {
        Self::with_capacity(crate::observer::feed::EVIDENCE_QUEUE)
    }

    fn with_capacity(capacity: usize) -> Self {
        let hub = Arc::new(ObservationHub::new(ObserverMode::Passive));
        let probe = Arc::new(FakeProbe::new(ObserverCapability::Supported));
        hub.register_backend(HostRef::Local, probe.capability());
        let (feed, queues) = Feed::with_capacity(Arc::clone(&hub), capacity);
        let driver = Driver::new(
            Arc::clone(&hub),
            Arc::clone(&probe) as Arc<dyn ForegroundProbe>,
            queues,
        );
        Self {
            hub,
            probe,
            feed: Some(feed),
            task: tokio::spawn(driver.run()),
        }
    }

    fn feed(&self) -> &Feed {
        self.feed.as_ref().unwrap()
    }

    /// A local shell attaches, idle at its prompt.
    fn attach(&self, session: u64) -> Arc<PaneFeed> {
        self.probe.set(root(session), ForegroundRead::NoForeground);
        self.feed()
            .attach(
                SessionId::new(session.into()),
                &SessionMeta::local(),
                Some(root(session)),
            )
            .unwrap()
    }

    fn end(&self, session: u64) {
        self.feed()
            .ended(SessionId::new(session.into()), SessionKind::Local);
    }

    /// The activity the pane's run shows.
    fn activity(&self, session: u64) -> Option<Activity> {
        self.hub
            .snapshot()
            .rows
            .into_iter()
            .find(|row| row.session == SessionId::new(session.into()))
            .map(|row| row.status.activity)
    }

    /// The CLI the pane shows.
    fn shown(&self, session: u64) -> Option<String> {
        self.hub
            .snapshot()
            .rows
            .into_iter()
            .find(|row| row.session == SessionId::new(session.into()))
            .map(|row| row.status.cli.as_str().to_owned())
    }
}

async fn wait(ms: u64) {
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

/// The user types a CLI's name at the shell, and the CLI turns its modes
/// on.
fn starts(world: &World, pane: &PaneFeed, session: u64, cli: &str, pid: u32) {
    pane.submitted_lines(1);
    world.probe.set(root(session), agent(cli, pid));
    pane.output(b"\x1b[?2004h\x1b[?1049h");
}

#[tokio::test(start_paused = true)]
async fn a_cli_started_by_hand_shows_and_goes_with_its_exit() {
    let world = World::new();
    let pane = world.attach(1);
    wait(3000).await;
    let attach_reads = world.probe.batches();
    assert_eq!(world.shown(1), None);

    starts(&world, &pane, 1, "claude-code", CLAUDE);
    wait(3000).await;
    assert_eq!(world.shown(1).as_deref(), Some("claude-code"));
    assert_eq!(world.probe.waits(), 1, "its exit is waited for");
    // Bound: nothing more is read.
    let bound_reads = world.probe.batches();
    assert!(bound_reads > attach_reads);
    wait(20_000).await;
    assert_eq!(world.probe.batches(), bound_reads);

    // It exits: the wait fires and the row goes.
    world.probe.set(root(1), ForegroundRead::NoForeground);
    world.probe.exit(identity(CLAUDE));
    wait(10).await;
    assert_eq!(world.shown(1), None);
    assert_eq!(world.probe.waits(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_idle_shell_is_never_polled() {
    let world = World::new();
    let _pane = world.attach(1);
    wait(5000).await;
    // The attach window's probes, then nothing.
    assert_eq!(world.probe.batches(), 4);
    wait(60_000).await;
    assert_eq!(world.probe.batches(), 4);
}

#[tokio::test(start_paused = true)]
async fn the_end_drops_the_wait_and_releases_the_claim() {
    let world = World::new();
    let pane = world.attach(1);
    wait(3000).await;
    starts(&world, &pane, 1, "codex", CODEX);
    wait(3000).await;
    assert_eq!(world.shown(1).as_deref(), Some("codex"));
    world.end(1);
    wait(10).await;
    assert_eq!(world.shown(1), None);
    assert_eq!(world.probe.waits(), 0);
    assert_eq!(world.hub.detector(SessionId::new(1)), None);
}

#[tokio::test(start_paused = true)]
async fn two_panes_read_together_in_one_batch() {
    let world = World::new();
    let first = world.attach(1);
    let second = world.attach(2);
    wait(3000).await;
    let before = world.probe.batches();
    starts(&world, &first, 1, "claude-code", CLAUDE);
    starts(&world, &second, 2, "claude-code", CLAUDE + 1);
    wait(3000).await;
    assert_eq!(world.shown(1).as_deref(), Some("claude-code"));
    assert_eq!(world.shown(2).as_deref(), Some("claude-code"));
    // Each probe served both panes: no more batches than one pane needs.
    let both = world.probe.batches() - before;

    let world = World::new();
    let only = world.attach(1);
    wait(3000).await;
    let before = world.probe.batches();
    starts(&world, &only, 1, "claude-code", CLAUDE);
    wait(3000).await;
    assert_eq!(both, world.probe.batches() - before);
}

#[tokio::test(start_paused = true)]
async fn a_lost_item_resyncs_the_pane_from_its_modes() {
    /// The CLI starts with room for `capacity` queued items.
    async fn run(capacity: usize) -> Option<String> {
        let world = World::with_capacity(capacity);
        let pane = world.attach(1);
        // Before the task reads the queue: with room for two, the edge is
        // lost.
        pane.submitted_lines(1);
        world.probe.set(root(1), agent("claude-code", CLAUDE));
        pane.output(b"\x1b]133;C\x07\x1b[?1049h");
        wait(3000).await;
        // A keystroke line in the CLI, which alone proves nothing.
        pane.submitted_lines(1);
        wait(3000).await;
        world.shown(1)
    }
    // Nothing lost: the fresh edge binds.
    assert_eq!(run(64).await.as_deref(), Some("claude-code"));
    // Lost: the resync before the next item carries the modes on now, a
    // trusted interactive state, and with the verified identity it binds.
    assert_eq!(run(2).await.as_deref(), Some("claude-code"));
}

#[tokio::test(start_paused = true)]
async fn a_submit_with_no_interactive_evidence_binds_nothing() {
    let world = World::new();
    let pane = world.attach(1);
    pane.submitted_lines(1);
    world.probe.set(root(1), agent("claude-code", CLAUDE));
    pane.output(b"\x1b]133;C\x07");
    wait(3000).await;
    pane.submitted_lines(1);
    wait(3000).await;
    assert_eq!(world.shown(1), None);
}

#[tokio::test(start_paused = true)]
async fn the_task_ends_with_the_feed_and_drops_every_wait() {
    let mut world = World::new();
    let pane = world.attach(1);
    wait(3000).await;
    starts(&world, &pane, 1, "codex", CODEX);
    wait(3000).await;
    assert_eq!(world.probe.waits(), 1);
    world.feed = None;
    drop(pane);
    (&mut world.task).await.unwrap();
    assert_eq!(world.probe.waits(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_bound_runs_status_reports_set_its_activity() {
    let world = World::new();
    let pane = world.attach(1);
    wait(3000).await;
    starts(&world, &pane, 1, "codex", CODEX);
    wait(3000).await;
    assert_eq!(world.shown(1).as_deref(), Some("codex"));
    assert_eq!(world.activity(1), Some(Activity::Unknown));
    // Another product's report changes nothing, nor does a child that
    // does not wait.
    pane.output(b"\x1b]7501;state=working:app=claude-code\x1b\\");
    pane.output(b"\x1b]7501;state=working:app=codex:id=w\x1b\\");
    wait(10).await;
    assert_eq!(world.activity(1), Some(Activity::Unknown));
    pane.output(b"\x1b]7501;state=working:app=codex\x1b\\");
    wait(10).await;
    assert_eq!(world.activity(1), Some(Activity::Working));
    // A root `clear`, as a CLI sends on its way out, makes it unknown
    // again.
    pane.output(b"\x1b]7501;state=clear\x1b\\");
    wait(10).await;
    assert_eq!(world.activity(1), Some(Activity::Unknown));
}

impl World {
    /// The run's row.
    fn row(&self, session: u64) -> Option<crate::observer::Observation> {
        self.hub
            .snapshot()
            .rows
            .into_iter()
            .find(|row| row.session == SessionId::new(session.into()))
    }
}

const TRUST: &[u8] = b"\x1b]7501;state=blocked:app=claude-code:kind=permission\x07";

/// A trust question before the process is confirmed and before any mode is
/// on: the row starts at Needs input, and answering it leaves no result.
#[tokio::test(start_paused = true)]
async fn a_report_before_the_run_is_found_is_kept_and_starts_the_row() {
    let world = World::new();
    let pane = world.attach(1);
    wait(3000).await;
    pane.submitted_lines(1);
    // The window of the Enter closes before the CLI is in front.
    wait(3000).await;
    world.probe.set(root(1), agent("claude-code", CLAUDE));
    let mut changes = world.hub.subscribe();
    pane.output(TRUST);
    wait(2000).await;
    assert_eq!(world.activity(1), Some(Activity::NeedsInput));
    let mut first = None;
    while let Some(crate::observer::StreamItem::Change(change)) = changes.try_next() {
        if let crate::observer::ChangeKind::Upsert(row) = change.kind {
            first.get_or_insert(row.status.activity);
        }
    }
    assert_eq!(first, Some(Activity::NeedsInput), "bound, then applied");
    // Claude Code's answer to the trust question.
    pane.output(b"\x1b]7501;state=clear\x07");
    wait(10).await;
    pane.output(b"\x1b]7501;state=idle:app=claude-code\x07");
    wait(10).await;
    assert_eq!(world.activity(1), Some(Activity::Idle));
    assert_eq!(world.row(1).unwrap().status.result, None);
}

#[tokio::test(start_paused = true)]
async fn a_report_alone_makes_no_row() {
    let world = World::new();
    let pane = world.attach(1);
    wait(3000).await;
    // A file with a forged report, printed in a shell.
    pane.output(TRUST);
    wait(20_000).await;
    assert_eq!(world.shown(1), None);
    let reads = world.probe.batches();
    assert!(reads > 0, "the report started the check");
    wait(20_000).await;
    assert_eq!(world.probe.batches(), reads, "and the check ended");
}

/// The report names another product than the one in front: it is no
/// evidence for it, and is dropped when it binds.
#[tokio::test(start_paused = true)]
async fn a_report_of_another_product_is_dropped() {
    let world = World::new();
    let pane = world.attach(1);
    wait(3000).await;
    pane.submitted_lines(1);
    world.probe.set(root(1), agent("codex", CODEX));
    pane.output(TRUST);
    wait(3000).await;
    assert_eq!(world.shown(1), None, "no interactive evidence");
    pane.output(b"\x1b[?2004h\x1b[?1049h");
    wait(3000).await;
    assert_eq!(world.shown(1).as_deref(), Some("codex"));
    assert_eq!(world.activity(1), Some(Activity::Unknown));
    // Once bound, another product's reports do not reach the records.
    pane.output(b"\x1b]7501;state=working:app=codex\x07");
    pane.output(TRUST);
    wait(10).await;
    assert_eq!(world.activity(1), Some(Activity::Working));
    assert_eq!(pane.status().records().app(), Some("codex"));
}

#[tokio::test(start_paused = true)]
async fn working_and_idle_in_one_chunk_are_one_finished_turn() {
    let world = World::new();
    let pane = world.attach(1);
    wait(3000).await;
    starts(&world, &pane, 1, "codex", CODEX);
    wait(3000).await;
    let mut changes = world.hub.subscribe();
    pane.output(b"\x1b]7501;state=working:app=codex\x07\x1b]7501;state=idle:app=codex\x07");
    wait(10).await;
    let mut seen = Vec::new();
    while let Some(crate::observer::StreamItem::Change(change)) = changes.try_next() {
        if let crate::observer::ChangeKind::Upsert(row) = change.kind {
            seen.push((row.status.activity, row.status.result));
        }
    }
    assert_eq!(
        seen,
        [
            (Activity::Working, None),
            (Activity::Idle, Some(TurnResult::Unconfirmed))
        ],
        "every change is published, in order"
    );
}

/// The sessions of #1181 as real CLIs wrote them to a terminal that answered
/// the query: each chunk at its time, the user's Enters from the recording's
/// marks, and what the status was from which second on.
const TRUTH: &str =
    include_str!("../../../../tauminus-agents/tests/fixtures/recordings/truth.json");

enum Replayed {
    Output(String),
    Enter,
    Exit,
}

/// The row over time: `None` once it is gone or before it shows.
type Timeline = Vec<(f64, Option<Activity>)>;

async fn replay(cli: &str, recording: &str) -> Timeline {
    let world = World::new();
    let pane = world.attach(1);
    wait(3000).await;
    let start = tokio::time::Instant::now();

    let mut lines = recording.lines();
    let meta: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    let mut events: Vec<(f64, Replayed)> = lines
        .map(|line| {
            let (at, output): (f64, String) = serde_json::from_str(line).unwrap();
            (at, Replayed::Output(output))
        })
        .collect();
    for mark in meta["meta"]["marks"].as_array().unwrap() {
        let at = mark[0].as_f64().unwrap();
        let name = mark[1].as_str().unwrap();
        if ["submit", "approve", "deny", "trust-answered"]
            .iter()
            .any(|entered| name.ends_with(entered))
        {
            events.push((at, Replayed::Enter));
        } else if name == "exit" {
            events.push((at, Replayed::Exit));
        }
    }
    events.sort_by(|a, b| a.0.total_cmp(&b.0));

    let mut changes = world.hub.subscribe();
    let timeline = tokio::spawn(async move {
        let mut timeline = Timeline::new();
        while let Some(item) = changes.next().await {
            let crate::observer::StreamItem::Change(change) = item else {
                panic!("the replay fell behind");
            };
            let at = start.elapsed().as_secs_f64();
            match change.kind {
                crate::observer::ChangeKind::Upsert(row) => {
                    timeline.push((at, Some(row.status.activity)));
                }
                crate::observer::ChangeKind::Removed(_) => {
                    timeline.push((at, None));
                    break;
                }
                crate::observer::ChangeKind::Badge { .. } => {}
            }
        }
        timeline
    });

    // The user types the CLI's name.
    pane.submitted_lines(1);
    world.probe.set(root(1), agent(cli, CODEX));
    for (at, event) in events {
        tokio::time::sleep_until(start + Duration::from_secs_f64(at)).await;
        match event {
            Replayed::Output(output) => {
                pane.output(output.as_bytes());
            }
            Replayed::Enter => pane.submitted_lines(1),
            Replayed::Exit => {
                world.probe.set(root(1), ForegroundRead::NoForeground);
                world.probe.exit(identity(CODEX));
            }
        }
    }
    wait(5000).await;
    timeline.await.unwrap()
}

#[tokio::test(start_paused = true)]
async fn the_recorded_clis_miss_no_prompt_and_end_no_turn_early() {
    let truth: serde_json::Value = serde_json::from_str(TRUTH).unwrap();
    for (cli, name, recording) in [
        (
            "claude-code",
            "claude-answer",
            include_str!(
                "../../../../tauminus-agents/tests/fixtures/recordings/claude-answer.jsonl"
            ),
        ),
        (
            "codex",
            "codex-answer",
            include_str!(
                "../../../../tauminus-agents/tests/fixtures/recordings/codex-answer.jsonl"
            ),
        ),
        (
            "opencode",
            "opencode-answer",
            include_str!(
                "../../../../tauminus-agents/tests/fixtures/recordings/opencode-answer.jsonl"
            ),
        ),
    ] {
        let timeline = replay(cli, recording).await;
        // What the row shows at `at`.
        let shows = |at: f64| {
            timeline
                .iter()
                .take_while(|(changed, _)| *changed <= at)
                .last()
                .and_then(|&(_, activity)| activity)
        };
        // Every activity the row shows between `from` and `to`.
        let during = |from: f64, to: f64| {
            let mut seen = vec![shows(from)];
            seen.extend(
                timeline
                    .iter()
                    .filter(|(changed, _)| *changed > from && *changed <= to)
                    .map(|&(_, activity)| activity),
            );
            seen
        };
        let steps: Vec<(f64, &str)> = truth[name]["truth"]
            .as_array()
            .unwrap()
            .iter()
            .map(|step| (step[0].as_f64().unwrap(), step[1].as_str().unwrap()))
            .collect();
        for pair in steps.windows(2) {
            let ((from, word), (until, _)) = (pair[0], pair[1]);
            let context = format!("{name}: {word} from {from} s\n{timeline:?}");
            match word {
                "needs input" => assert!(
                    during(from - 0.5, from + 2.0).contains(&Some(Activity::NeedsInput)),
                    "a missed prompt, {context}"
                ),
                "idle" => assert!(
                    during(from - 0.5, (from + 2.5).min(until))
                        .iter()
                        .any(|seen| !matches!(
                            seen,
                            Some(Activity::Working | Activity::NeedsInput)
                        )),
                    "a turn that did not end, {context}"
                ),
                "working" => {}
                other => panic!("{other}"),
            }
            if word != "idle" {
                // From when the row can have followed until just before the
                // next step, a turn or a question is on.
                for seen in during(from + 1.0, until - 0.5) {
                    let running = matches!(seen, Some(Activity::Working | Activity::NeedsInput));
                    assert!(running, "a turn ended early, {context}");
                }
            }
        }
        assert_eq!(shows(f64::MAX), None, "{name}: the row goes with the CLI");
    }
}

/// A new generation starts with no reports: the next CLI in the pane does
/// not get what the last one said.
#[tokio::test(start_paused = true)]
async fn the_reports_go_with_the_run() {
    let world = World::new();
    let pane = world.attach(1);
    wait(3000).await;
    starts(&world, &pane, 1, "codex", CODEX);
    wait(3000).await;
    pane.output(b"\x1b]7501;state=blocked:app=codex\x07");
    wait(10).await;
    assert_eq!(world.activity(1), Some(Activity::NeedsInput));
    world.probe.set(root(1), ForegroundRead::NoForeground);
    world.probe.exit(identity(CODEX));
    wait(3000).await;
    assert_eq!(world.shown(1), None);
    assert_eq!(pane.status().records().app(), None);
    // The shell is back at its prompt, with the CLI's modes off.
    pane.output(b"\x1b[?1049l\x1b[?2004l\x1b]133;D\x07");
    starts(&world, &pane, 1, "codex", CODEX + 1);
    wait(3000).await;
    assert_eq!(world.activity(1), Some(Activity::Unknown));
}

/// Changes past the eight that wait are a gap in the run's state: the turn
/// end after it counts as a new result, though it repeats the one shown.
#[tokio::test(start_paused = true)]
async fn lost_changes_mark_a_gap_in_the_observed_runs_state() {
    let world = World::new();
    let pane = world.attach(1);
    wait(3000).await;
    starts(&world, &pane, 1, "codex", CODEX);
    wait(3000).await;
    let turn = "\x1b]7501;state=working:app=codex\x07\x1b]7501;state=done:app=codex\x07";
    // Four turns fill the queue; of the fifth only the end is kept.
    pane.output(turn.repeat(5).as_bytes());
    wait(10).await;
    // No row says how many results there were, so the run's state is read.
    let serial = {
        let state = world.hub.lock();
        let run = state.panes[&SessionId::new(1)].run.as_ref().unwrap();
        run.state.unwrap().result_serial()
    };
    assert_eq!(serial, 5);
}
