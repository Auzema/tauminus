// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::{Value, json};
use tauminus_app::observer::fake::{
    FakeProducer, SCENARIO_PIDS, Scenario, identity, local, scenarios,
};
use tauminus_app::observer::{DetectorClaim, ObservationHub};
use tauminus_app::ports::{ObserverCapability, RunGeneration, UnsupportedReason};
use tauminus_domain::HostRef;

use super::*;

#[derive(Serialize)]
struct Fixture {
    name: &'static str,
    changes: Vec<ObservedAgentChangeView>,
    end: ObservedAgentSnapshotView,
}

fn fixture(scenario: &Scenario) -> Fixture {
    Fixture {
        name: scenario.name,
        changes: scenario
            .changes
            .iter()
            .map(|change| change.try_into().expect("a session handle"))
            .collect(),
        end: (&scenario.end).try_into().expect("a session handle"),
    }
}

fn fixtures() -> Vec<Fixture> {
    scenarios().iter().map(fixture).collect()
}

/// Every row in a fixture, from its changes and its end snapshot.
fn rows(fixture: &Value) -> Vec<&Value> {
    let changed = fixture["changes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|change| change.get("row"));
    changed
        .chain(fixture["end"]["rows"].as_array().unwrap())
        .collect()
}

#[test]
fn a_row_serializes_exactly_the_allowed_fields() {
    let allowed: BTreeSet<&str> = OBSERVED_AGENT_FIELDS.into_iter().collect();
    let rendered = serde_json::to_value(fixtures()).unwrap();
    let mut seen = 0;
    for fixture in rendered.as_array().unwrap() {
        for row in rows(fixture) {
            let keys: BTreeSet<&str> = row
                .as_object()
                .unwrap()
                .keys()
                .map(String::as_str)
                .collect();
            assert_eq!(keys, allowed, "{row}");
            assert!(row["observationId"].as_str().unwrap().starts_with('o'));
            let cli = row["cliId"].as_str().unwrap();
            assert_eq!(
                tauminus_app::ports::CliId::new(cli).map(|id| id.as_str().to_owned()),
                Some(cli.to_owned())
            );
            seen += 1;
        }
    }
    assert!(seen >= 8, "the fixtures hold rows: {seen}");
}

#[test]
fn no_process_detail_reaches_the_wire() {
    let rendered = serde_json::to_string(&fixtures()).unwrap();
    for pid in SCENARIO_PIDS {
        let started = identity(pid).started();
        for number in [pid.to_string(), started.to_string()] {
            assert!(!rendered.contains(&number), "{number} in {rendered}");
        }
    }
    for word in [
        "pid",
        "path",
        "argv",
        "args",
        "env",
        "cwd",
        "title",
        "command",
        "transcript",
    ] {
        assert!(
            !rendered.to_ascii_lowercase().contains(&format!("\"{word}")),
            "{word} in {rendered}"
        );
    }
    assert!(
        !rendered.contains('\\') && !rendered.contains('/'),
        "{rendered}"
    );
}

#[test]
fn the_fixtures_cover_the_four_cases_in_order() {
    let rendered = serde_json::to_value(fixtures()).unwrap();
    let names: Vec<&str> = rendered
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "replacement",
            "stale",
            "managed-takeover",
            "reconnect",
            "badge"
        ]
    );
    for fixture in rendered.as_array().unwrap() {
        let seqs: Vec<u64> = fixture["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| c["seq"].as_u64().unwrap())
            .collect();
        let expected: Vec<u64> = (1..=u64::try_from(seqs.len()).unwrap()).collect();
        assert_eq!(seqs, expected, "{}", fixture["name"]);
        assert_eq!(fixture["end"]["watermark"].as_u64(), seqs.last().copied());
    }
    // Managed takeover ends with no observed row, the badge with a badge
    // and no row; the others with one row.
    let ends: Vec<(usize, usize)> = rendered
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["end"]["rows"].as_array().unwrap().len(),
                f["end"]["badges"].as_array().unwrap().len(),
            )
        })
        .collect();
    assert_eq!(ends, [(1, 0), (1, 0), (0, 0), (1, 0), (0, 1)]);
}

#[test]
fn a_badge_carries_a_session_and_a_product_only() {
    const SIX: &str = "00000000000000000000000000000006";
    let all = fixtures();
    let badge = serde_json::to_value(&all[4]).unwrap();
    let kinds: Vec<&str> = badge["changes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["badge", "badge", "upsert", "removed", "badge"]);
    assert_eq!(
        badge["changes"][0],
        json!({ "kind": "badge", "seq": 1, "sessionId": SIX, "cliId": "gemini-cli" })
    );
    assert_eq!(
        badge["changes"][1],
        json!({ "kind": "badge", "seq": 2, "sessionId": SIX, "cliId": null })
    );
    assert_eq!(
        badge["end"]["badges"],
        json!([{ "sessionId": SIX, "cliId": "opencode" }])
    );
}

#[test]
fn capability_and_claim_say_why_outside_any_row() {
    assert_eq!(
        serde_json::to_value(ObserverCapabilityView::from(ObserverCapability::Supported)).unwrap(),
        json!({ "status": "supported" })
    );
    assert_eq!(
        serde_json::to_value(ObserverCapabilityView::from(
            ObserverCapability::Unsupported(UnsupportedReason::Remote)
        ))
        .unwrap(),
        json!({ "status": "unsupported", "reason": "remote" })
    );
    let claims = [
        DetectorClaim::Observer {
            generation: RunGeneration::new(7),
        },
        DetectorClaim::Legacy(UnsupportedReason::Disabled),
        DetectorClaim::Legacy(UnsupportedReason::Platform),
        DetectorClaim::Managed,
    ];
    assert_eq!(
        claims
            .map(|claim| serde_json::to_value(PaneDetectorView::from(claim)).unwrap())
            .to_vec(),
        [
            json!({ "detector": "observer" }),
            json!({ "detector": "legacy", "reason": "disabled" }),
            json!({ "detector": "legacy", "reason": "platform" }),
            json!({ "detector": "managed" }),
        ]
    );
}

/// Writes the sanitized fixtures the desktop's tests and fakes read. CI
/// fails when the committed file differs from the generated one.
#[test]
fn export_observed_agent_fixtures() {
    let target =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../src/ipc/observed-agent-fixtures.ts");
    let body = serde_json::to_string_pretty(&fixtures()).unwrap();
    // REUSE-IgnoreStart
    let text = format!(
        "// SPDX-FileCopyrightText: 2026 Tauminus contributors\n\
         // SPDX-License-Identifier: GPL-3.0-or-later\n\
         // Generated by `cargo test -p tauminus-desktop observed_agents`. Do not edit.\n\
         \n\
         import type {{ ObservedAgentChangeView, ObservedAgentSnapshotView }} from \"./bindings.ts\";\n\
         \n\
         /** One recorded observer stream: replay `changes` from an empty snapshot to reach `end`. */\n\
         interface ObservedAgentFixture {{\n\
         \x20 readonly name: string;\n\
         \x20 readonly changes: readonly ObservedAgentChangeView[];\n\
         \x20 readonly end: ObservedAgentSnapshotView;\n\
         }}\n\
         \n\
         /** Sanitized streams for run replacement, stale state, managed takeover, reconnect and a badge (ADR 0051). */\n\
         export const OBSERVED_AGENT_FIXTURES: readonly ObservedAgentFixture[] = {body};\n"
    );
    // REUSE-IgnoreEnd
    std::fs::write(&target, text).expect("write the fixtures");
}

fn passive() -> (Arc<ObservationHub>, FakeProducer) {
    let producer = FakeProducer::new();
    (Arc::clone(&producer.hub), producer)
}

fn kinds(events: &[ObservedAgentEventView]) -> Vec<String> {
    events
        .iter()
        .map(|event| match event {
            ObservedAgentEventView::Gap => "gap".to_owned(),
            ObservedAgentEventView::Changes { changes } => changes
                .iter()
                .map(|change| {
                    serde_json::to_value(change).unwrap()["seq"]
                        .as_u64()
                        .unwrap()
                        .to_string()
                })
                .collect::<Vec<_>>()
                .join(","),
        })
        .collect()
}

/// One wake sends every waiting change as one event, a gap where the
/// stream lost changes, and the changes after it.
#[test]
fn each_wake_sends_what_waits_as_one_event_and_marks_gaps() {
    let hub = ObservationHub::with_capacity(ObserverMode::Passive, 2);
    hub.register_backend(HostRef::Local, ObserverCapability::Supported);
    let p = FakeProducer::over(Arc::new(hub));
    let mut stream = p.hub.subscribe();
    let g = p.attach(1);
    p.found(1, g, "codex", 10).unwrap();
    p.stale(1, g).unwrap();
    let first = stream.try_next().unwrap();
    assert_eq!(kinds(&events(first, &mut stream)), ["1,2"]);
    // Four changes into a queue of two: the stream reports the loss.
    for _ in 0..2 {
        p.report(1, g, 10, tauminus_app::observer::fake::status("codex"))
            .unwrap();
        p.stale(1, g).unwrap();
    }
    let first = stream.try_next().unwrap();
    assert_eq!(kinds(&events(first, &mut stream)), ["gap", "5,6"]);
    assert!(stream.try_next().is_none());
}

/// A wake sends at most `MAX_BATCH` changes; the rest follow on the next.
#[test]
fn one_wake_sends_a_bounded_event() {
    // A queue longer than one wake, so nothing is lost.
    let hub = ObservationHub::with_capacity(ObserverMode::Passive, MAX_BATCH * 2);
    hub.register_backend(HostRef::Local, ObserverCapability::Supported);
    let p = FakeProducer::over(Arc::new(hub));
    let mut stream = p.hub.subscribe();
    let g = p.attach(1);
    p.found(1, g, "codex", 10).unwrap();
    for round in 0..MAX_BATCH {
        if round % 2 == 0 {
            p.stale(1, g).unwrap();
        } else {
            p.report(1, g, 10, tauminus_app::observer::fake::status("codex"))
                .unwrap();
        }
    }
    let first = stream.try_next().unwrap();
    let sent = events(first, &mut stream);
    let [ObservedAgentEventView::Changes { changes }] = &sent[..] else {
        panic!("{sent:?}")
    };
    assert_eq!(changes.len(), MAX_BATCH);
    let rest = stream.try_next().unwrap();
    assert_eq!(
        kinds(&events(rest, &mut stream)),
        [format!("{}", MAX_BATCH + 1)]
    );
}

fn receive(events: &mpsc::Receiver<ObservedAgentEventView>) -> ObservedAgentEventView {
    events
        .recv_timeout(Duration::from_secs(5))
        .expect("an event")
}

fn wait_until(what: &str, done: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::yield_now();
    }
}

/// A subscription forwards the hub's changes until it is released; a
/// release, a reload and a closed channel each end it and unsubscribe.
#[test]
fn subscriptions_forward_until_released_and_leave_nothing_behind() {
    let (hub, p) = passive();
    let observed = ObservedAgents::new(hub.clone());
    let (send, received) = mpsc::channel();
    let id = observed
        .watch(move |event| send.send(event).is_ok())
        .unwrap();
    let g = p.attach(1);
    p.found(1, g, "claude-code", 7).unwrap();
    let ObservedAgentEventView::Changes { changes } = receive(&received) else {
        panic!("changes")
    };
    assert_eq!(
        serde_json::to_value(&changes[0]).unwrap()["row"]["cliId"],
        "claude-code"
    );
    assert_eq!(hub.subscribers(), 1);
    observed.release(id);
    wait_until("the release unsubscribes", || hub.subscribers() == 0);
    assert_eq!(observed.live_streams(), 0);
    // A release of an unknown or released number is no error.
    observed.release(id);
    observed.release(999);

    // A closed channel ends the forwarding at the next change.
    let closed = observed.watch(|_| false).unwrap();
    assert_ne!(closed, id, "numbers are never reused");
    p.stale(1, g).unwrap();
    wait_until("a closed view unsubscribes", || hub.subscribers() == 0);

    // A reload ends every subscription.
    for _ in 0..3 {
        observed.watch(|_| true).unwrap();
    }
    assert_eq!(hub.subscribers(), 3);
    observed.clear_streams();
    wait_until("a reload unsubscribes", || hub.subscribers() == 0);
    assert_eq!(observed.live_streams(), 0);
}

#[test]
fn the_view_holds_a_bounded_number_of_subscriptions() {
    let (hub, _p) = passive();
    let observed = ObservedAgents::new(hub);
    let ids: Vec<u32> = (0..MAX_STREAMS)
        .map(|_| observed.watch(|_| true).unwrap())
        .collect();
    let refused = observed.watch(|_| true).unwrap_err();
    assert_eq!(refused.code, ErrorCode::LimitReached);
    observed.release(ids[0]);
    observed.watch(|_| true).unwrap();
    observed.clear_streams();
}

/// The switch is on in production.
#[test]
fn the_production_switch_is_passive() {
    assert_eq!(OBSERVER_MODE, ObserverMode::Passive);
}

/// The switch off keeps every pane on the foreground path: nothing is
/// claimed, every snapshot is empty and the stream stays silent.
#[test]
fn the_legacy_switch_observes_nothing() {
    let hub = Arc::new(ObservationHub::new(ObserverMode::Legacy));
    let observed = ObservedAgents::new(hub.clone());
    let (send, received) = mpsc::channel();
    observed
        .watch(move |event| send.send(event).is_ok())
        .unwrap();
    assert_eq!(
        hub.claim(local(1)),
        DetectorClaim::Legacy(UnsupportedReason::Disabled)
    );
    hub.release(tauminus_domain::SessionId::new(1));
    let snapshot =
        serde_json::to_value(ObservedAgentSnapshotView::try_from(&hub.snapshot()).unwrap())
            .unwrap();
    assert_eq!(
        snapshot,
        json!({ "watermark": 0, "rows": [], "badges": [] })
    );
    assert!(received.recv_timeout(Duration::from_millis(50)).is_err());
    observed.clear_streams();
}

/// A local PTY whose adapter minted `root`.
struct Rooted(tauminus_app::ports::ProbeRoot);

impl tauminus_app::ports::Terminator for Rooted {
    fn terminate(&self) {}

    fn probe_root(&self) -> Option<tauminus_app::ports::ProbeRoot> {
        Some(self.0)
    }
}

/// A view that takes everything it is sent.
struct Quiet;

impl tauminus_app::ports::OutputSink for Quiet {
    fn send_output(
        &self,
        _at: u64,
        _batch: Vec<u8>,
    ) -> Result<(), tauminus_app::ports::SinkClosed> {
        Ok(())
    }

    fn send_exit(&self, _code: Option<u32>) {}
}

/// With the switch on, the producer claims a local pane as it attaches and
/// shows a CLI started in it by hand (#1046).
#[tokio::test(start_paused = true)]
async fn the_producer_shows_an_agent_started_in_a_local_pane() {
    use tauminus_app::observer::fake::{FakeProbe, identity};
    use tauminus_app::ports::{
        Candidate, CliId, ForegroundRead, ProbeRoot, TerminalEvent, TerminalStream,
    };
    use tauminus_app::{SessionConfig, SessionManager};
    use tauminus_domain::SessionMeta;

    let hub = Arc::new(ObservationHub::new(ObserverMode::Passive));
    let probe = Arc::new(FakeProbe::new(ObserverCapability::Supported));
    let sessions = SessionManager::new(SessionConfig::default());
    let task = tokio::spawn(producer(
        &sessions,
        &hub,
        Arc::clone(&probe) as Arc<dyn ForegroundProbe>,
    ));
    let root = ProbeRoot::new(1);
    probe.set(root, ForegroundRead::NoForeground);
    let (events_tx, events) = tokio::sync::mpsc::channel(8);
    let (input, _input) = tokio::sync::mpsc::channel(8);
    let id = sessions.attach(
        sessions.reserve().unwrap(),
        TerminalStream {
            input,
            events,
            terminator: Box::new(Rooted(root)),
        },
        Quiet,
        SessionMeta::local(),
    );
    assert!(matches!(
        hub.detector(id),
        Some(DetectorClaim::Observer { .. })
    ));
    tokio::time::sleep(Duration::from_secs(3)).await;

    sessions.write(id, b"claude\r".to_vec()).await.unwrap();
    probe.set(
        root,
        ForegroundRead::Candidate(Candidate {
            cli: CliId::new("claude-code").unwrap(),
            process: identity(10),
        }),
    );
    events_tx
        .send(TerminalEvent::Output(b"\x1b[?2004h".to_vec()))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    let rows = hub.snapshot().rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session, id);
    assert_eq!(rows[0].status.cli.as_str(), "claude-code");

    // The session ends: its row and claim go.
    drop(events_tx);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(hub.snapshot().rows, []);
    assert_eq!(hub.detector(id), None);
    task.abort();
}
