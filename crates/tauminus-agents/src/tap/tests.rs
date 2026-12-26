// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauminus_app::pane_status::PaneStatus;
use tauminus_domain::HostId;
use tauminus_domain::agent_status::Evidence;

use super::*;

const SET: &str = r#"
format = 1
agent = "demo"
version = 1

[[rule]]
name = "ask"
region = "rows"
pattern = '^Allow\?$'
priority = 30
activity = "needs-input"
kind = "permission"

[[rule]]
name = "busy"
region = "rows"
pattern = 'esc to interrupt'
priority = 20
activity = "working"

[[rule]]
name = "ready"
region = "rows"
pattern = '^>'
priority = 10
activity = "idle"
"#;

#[tokio::test(start_paused = true)]
async fn refusal_after_a_live_resize_clears_permission_on_claude_code_2_1_345() {
    let stream = include_bytes!("../../tests/fixtures/claude-code/resized-worktree-2.1.345.bin");
    assert_resized_worktree_refusal(stream, "v2.1.345").await;
}

#[tokio::test(start_paused = true)]
async fn refusal_after_a_live_resize_clears_permission_on_claude_code_2_1_346() {
    let stream = include_bytes!("../../tests/fixtures/claude-code/resized-worktree-2.1.346.bin");
    assert_resized_worktree_refusal(stream, "v2.1.346").await;
}

/// Both independent Windows `ConPTY` captures have the same redraw boundaries.
/// No declines the linked repository's permissions and returns to the composer.
async fn assert_resized_worktree_refusal(stream: &[u8], version: &str) {
    use crate::screen::Screen;
    use tauminus_domain::agent_status::{Activity, AgentState, HostTime, InputKind};

    // The 14-column welcome banner prints its version across three rows.
    let mut banner = Screen::new(TerminalSize::new(14, 3).unwrap());
    banner.feed(&stream[8275..8345]);
    assert_eq!(
        banner.text().split_whitespace().collect::<String>(),
        version
    );
    let screens = AgentScreens::new(RuleBook::built_in(), Handle::current());
    let (signals, mut receiver) = mpsc::channel(64);
    let mut size = TerminalSize::new(100, 36).unwrap();
    let tap = session(&screens, &HostRef::Local, "claude-code", size, signals);
    let mut state = AgentState::launched(HostTime(0));
    let mut from = 0;
    for (cols, rows, to, kind) in [
        (100, 36, 2035, Some(InputKind::Permission)),
        (48, 32, 4124, Some(InputKind::Permission)),
        (28, 24, 5809, Some(InputKind::Permission)),
        (14, 24, 7872, Some(InputKind::Permission)),
        (14, 24, stream.len(), None),
    ] {
        let next = TerminalSize::new(cols, rows).unwrap();
        if size != next {
            tap.resize(next);
            size = next;
        }
        tap.output(&stream[from..to]);
        from = to;
        settle().await;
        while let Ok(signal) = receiver.try_recv() {
            match signal {
                PaneSignal::Evidence { evidence, .. } | PaneSignal::Question { evidence, .. } => {
                    state = state.apply(evidence);
                }
                PaneSignal::StillWorking(evidence) => state = state.apply(evidence),
                PaneSignal::Gap | PaneSignal::ReportsLost => {
                    panic!("lost the recorded redraw at {cols} x {rows}")
                }
            }
        }
        let activity = if kind.is_some() {
            Activity::NeedsInput
        } else {
            Activity::Idle
        };
        assert_eq!(state.activity(), activity, "byte {to} at {cols} x {rows}");
        assert_eq!(state.input_kind(), kind);
    }
}

/// A pane's tap behind its session's scanner, as the pump drives them.
struct Session {
    status: Arc<PaneStatus>,
    tap: Arc<dyn OutputTap>,
    ended: AtomicBool,
}

impl OutputTap for Session {
    fn output(&self, bytes: &[u8]) {
        if !self.ended.load(Ordering::Relaxed) {
            self.status.output(bytes);
            self.tap.output(bytes);
        }
    }

    fn resize(&self, size: TerminalSize) {
        self.tap.resize(size);
    }

    fn end(&self) {
        self.ended.store(true, Ordering::Relaxed);
        self.tap.end();
    }
}

fn session(
    screens: &AgentScreens,
    host: &HostRef,
    agent: &str,
    size: TerminalSize,
    signals: mpsc::Sender<PaneSignal>,
) -> Arc<dyn OutputTap> {
    let status = Arc::<PaneStatus>::default();
    let tap = screens.watch(host, agent, size, signals, Arc::clone(&status));
    Arc::new(Session {
        status,
        tap,
        ended: AtomicBool::new(false),
    })
}

/// No signal arrived.
const NOTHING: [&str; 0] = [];

fn size() -> TerminalSize {
    TerminalSize::new(40, 10).unwrap()
}

fn host(id: &str) -> HostRef {
    HostRef::Saved(HostId::parse(id).unwrap())
}

fn screens() -> AgentScreens {
    let mut book = RuleBook::default();
    book.update(SET).unwrap();
    AgentScreens::new(book, Handle::current())
}

fn watch(
    screens: &AgentScreens,
    host: &HostRef,
    agent: &str,
) -> (Arc<dyn OutputTap>, mpsc::Receiver<PaneSignal>) {
    let (signals, receiver) = mpsc::channel(64);
    (session(screens, host, agent, size(), signals), receiver)
}

/// Lets the worker run to idle, timers included.
async fn settle() {
    for _ in 0..4 {
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// What arrived so far: screen rules by name, other evidence by kind.
fn drain(receiver: &mut mpsc::Receiver<PaneSignal>) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(signal) = receiver.try_recv() {
        seen.push(match signal {
            PaneSignal::Gap => "gap".to_owned(),
            PaneSignal::ReportsLost => "lost".to_owned(),
            PaneSignal::StillWorking(_) => "still working".to_owned(),
            PaneSignal::Evidence {
                evidence: Evidence::Screen(_, report),
                rule: Some(rule),
            } => format!("{}:{report:?}", rule.rule),
            PaneSignal::Evidence {
                evidence: Evidence::Osc7501(_, state),
                ..
            } => format!("osc:{state:?}"),
            PaneSignal::Evidence {
                evidence: Evidence::Weak(_),
                ..
            } => "weak".to_owned(),
            PaneSignal::Question { .. } => "question".to_owned(),
            other @ PaneSignal::Evidence { .. } => panic!("{other:?}"),
        });
    }
    seen
}

#[tokio::test(start_paused = true)]
async fn output_through_the_tap_yields_screen_and_osc_evidence() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    tap.output(b"\x1b]7501;app=demo:state=working\x07> esc to interrupt");
    settle().await;
    assert_eq!(drain(&mut receiver), ["osc:Working", "busy:Working"]);
    tap.output(b"\r\x1b[K> ");
    settle().await;
    assert_eq!(drain(&mut receiver), ["ready:Idle"]);
}

#[tokio::test(start_paused = true)]
async fn evaluation_runs_at_most_every_100_ms_per_pane() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    settle().await;
    // The screen changes outcome every 30 ms for three seconds:
    // unthrottled, that is 100 outcomes; at 100 ms at most 31.
    for step in 0..100 {
        let frame: &[u8] = if step % 2 == 0 {
            b"\r\x1b[K> esc to interrupt"
        } else {
            b"\r\x1b[K> "
        };
        tap.output(frame);
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    settle().await;
    let seen = drain(&mut receiver);
    assert!((10..=31).contains(&seen.len()), "{} {seen:?}", seen.len());
}

#[tokio::test(start_paused = true)]
async fn a_flood_of_output_does_not_starve_the_rules() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    tap.output(b"> esc to interrupt");
    // The worker always has output waiting; evaluation still runs.
    for _ in 0..50 {
        tap.output(b"\r> esc to interrupt");
        tokio::task::yield_now().await;
    }
    settle().await;
    assert_eq!(drain(&mut receiver), ["busy:Working"]);
}

#[tokio::test(start_paused = true)]
async fn output_past_the_queue_is_dropped_and_reported_as_a_gap() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    tap.output(b"> ");
    settle().await;
    assert_eq!(drain(&mut receiver), ["ready:Idle"]);
    // The worker cannot run inside this loop: the fifth chunk is past the
    // queue's bytes and is dropped.
    let chunk = vec![b'x'; 64 * 1024];
    for _ in 0..5 {
        tap.output(&chunk);
    }
    // The worker reads the queue, then hears of the loss.
    settle().await;
    assert_eq!(drain(&mut receiver), ["gap"]);
    // Output that redraws part of the screen only: the rules stay quiet.
    tap.output(b"\x1b[3;1H> esc to interrupt");
    settle().await;
    assert_eq!(drain(&mut receiver), NOTHING);
    // A full redraw ends the silence.
    tap.output(REDRAW);
    settle().await;
    assert_eq!(drain(&mut receiver), ["ready:Idle"]);
}

#[tokio::test(start_paused = true)]
async fn more_messages_than_the_queue_holds_is_a_gap_too() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    settle().await;
    for _ in 0..=QUEUE_MESSAGES {
        tap.output(b"x");
    }
    // Still full: dropped too, the same loss.
    tap.output(b"y");
    settle().await;
    assert_eq!(drain(&mut receiver), ["gap"]);
    // One gap per loss.
    tap.output(b"z");
    settle().await;
    assert_eq!(drain(&mut receiver), NOTHING);
}

#[tokio::test(start_paused = true)]
async fn a_dropped_last_output_is_a_gap_with_nothing_after_it() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    tap.output(b"> esc to interrupt");
    settle().await;
    assert_eq!(drain(&mut receiver), ["busy:Working"]);
    // A full queue before the worker runs, then the turn ends: the idle
    // prompt is dropped and nothing more comes.
    for _ in 0..QUEUE_MESSAGES {
        tap.output(b"\r> esc to interrupt");
    }
    tap.output(b"\r\x1b[K> ");
    settle().await;
    assert_eq!(drain(&mut receiver), ["gap"]);
}

#[tokio::test(start_paused = true)]
async fn a_resize_while_output_is_lost_reaches_the_gap() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    settle().await;
    for _ in 0..=QUEUE_MESSAGES {
        tap.output(b"x");
    }
    let wide = TerminalSize::new(120, 30).unwrap();
    // Dropped, but remembered for the gap.
    tap.resize(wide);
    settle().await;
    assert_eq!(drain(&mut receiver), ["gap"]);
    tap.output(b"\x1b[!p\x1b[2J\x1b[H");
    // 80 columns of text: at the old 40 the prompt would start a row.
    tap.output(&[b'a'; 80]);
    tap.output(b"> ");
    settle().await;
    assert_eq!(drain(&mut receiver), NOTHING);
    tap.output(b"\r\n> ");
    settle().await;
    assert_eq!(drain(&mut receiver), ["ready:Idle"]);
}

#[tokio::test(start_paused = true)]
async fn a_gap_queued_by_the_tap_is_sent_once_and_in_order() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    settle().await;
    // Past the bytes, with message slots left: the resize carries the gap
    // ahead of itself.
    let chunk = vec![b'x'; 64 * 1024];
    for _ in 0..5 {
        tap.output(&chunk);
    }
    tap.resize(TerminalSize::new(120, 30).unwrap());
    settle().await;
    assert_eq!(drain(&mut receiver), ["gap"]);
    // The resize after the gap reached the new screen: at 40 columns the
    // prompt would start a row.
    tap.output(b"\x1b[2J\x1b[H");
    tap.output(&[b'a'; 80]);
    tap.output(b"> ");
    settle().await;
    assert_eq!(drain(&mut receiver), NOTHING);
}

/// A full redraw a screen that lost output can trust: DECSTR sets the
/// modes, ED 2 clears, CUP sets the cursor, then the prompt.
const REDRAW: &[u8] = b"\x1b[!p\x1b[2J\x1b[H> ";

/// More than the queue's bytes in one chunk: always dropped.
fn too_big() -> Vec<u8> {
    vec![b'x'; QUEUE_BYTES + 1]
}

#[tokio::test(start_paused = true)]
async fn a_loss_after_queued_output_comes_after_that_output() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    settle().await;
    // Queued before the loss: its clear is read before the gap, so the
    // rules stay quiet after it.
    tap.output(REDRAW);
    tap.output(&too_big());
    settle().await;
    assert_eq!(drain(&mut receiver), ["gap"]);
    tap.output(b"\r\n> ");
    settle().await;
    assert_eq!(drain(&mut receiver), NOTHING);
}

#[tokio::test(start_paused = true)]
async fn a_loss_before_queued_output_comes_before_that_output() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    settle().await;
    tap.output(&too_big());
    // Queued after the loss: it carries the gap, and its clear counts.
    tap.output(REDRAW);
    settle().await;
    assert_eq!(drain(&mut receiver), ["gap", "ready:Idle"]);
}

#[tokio::test(start_paused = true)]
async fn a_gap_needs_no_slot_of_its_own() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    settle().await;
    for _ in 1..QUEUE_MESSAGES {
        tap.output(b"x");
    }
    tap.output(&too_big());
    // The last slot: the output and its gap both fit in it.
    tap.output(REDRAW);
    settle().await;
    assert_eq!(drain(&mut receiver), ["gap", "ready:Idle"]);
}

#[tokio::test(start_paused = true)]
async fn a_loss_at_the_end_of_a_pane_still_sends_its_gap() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    tap.output(b"> ");
    settle().await;
    assert_eq!(drain(&mut receiver), ["ready:Idle"]);
    // Lost, then the pane ends before the worker wakes.
    tap.output(&too_big());
    tap.end();
    settle().await;
    assert_eq!(drain(&mut receiver), ["gap"]);
}

#[tokio::test(start_paused = true)]
async fn output_the_tap_drops_is_never_copied() {
    let screens = screens();
    let (signals, _receiver) = mpsc::channel(64);
    let tap = screens.open(&HostRef::Local, "demo", size(), signals, Arc::default());
    // Past the bytes.
    let chunk = vec![b'x'; 64 * 1024];
    for _ in 0..4 {
        tap.offer(chunk.len(), || Message::Output(chunk.clone()));
    }
    tap.offer(chunk.len(), || panic!("copied past the bytes"));
    // A gap is owed and the slots run out: the next output is dropped too.
    for _ in 4..QUEUE_MESSAGES {
        tap.offer(0, || Message::Resize(size()));
    }
    tap.offer(0, || panic!("copied with no slot"));
    // Past the slots, with no loss owed.
    let screens = self::screens();
    let (signals, _receiver) = mpsc::channel(64);
    let tap = screens.open(&HostRef::Local, "demo", size(), signals, Arc::default());
    for _ in 0..QUEUE_MESSAGES {
        tap.offer(1, || Message::Output(vec![b'x']));
    }
    tap.offer(1, || panic!("copied with no slot"));
    assert!(lock(&tap.shared.inlet).lost);
}

#[tokio::test(start_paused = true)]
async fn the_tap_never_waits_on_a_stalled_consumer() {
    let screens = screens();
    // Nobody reads the signals; one fits.
    let (signals, _receiver) = mpsc::channel(1);
    let tap = session(&screens, &HostRef::Local, "demo", size(), signals);
    let started = std::time::Instant::now();
    for n in 0..10_000 {
        tap.output(format!("\x1b]7501;app=demo:state=working\x07line {n}\r\n").as_bytes());
    }
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn ending_the_tap_drains_the_queue_and_stops_the_worker() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    tap.output(b"\x1b]7501;app=demo:state=idle\x07");
    tap.end();
    // Nothing more goes in.
    tap.output(b"\x1b]7501;app=demo:state=working\x07");
    settle().await;
    assert_eq!(receiver.recv().await.map(|_| ()), Some(()));
    // The worker ended and dropped its sender.
    assert!(receiver.recv().await.is_none());
}

#[tokio::test(start_paused = true)]
async fn dropping_the_last_tap_drains_the_queue_and_stops_the_worker() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    tap.output(b"\x1b]7501;app=demo:state=idle\x07");
    // As when set_tap fails on a session that ended: no end() call.
    drop(tap);
    let seen = tokio::time::timeout(Duration::from_secs(5), receiver.recv()).await;
    assert!(matches!(seen, Ok(Some(_))), "queued output was lost");
    // The worker ended and dropped its sender.
    let closed = tokio::time::timeout(Duration::from_secs(5), receiver.recv()).await;
    assert!(matches!(closed, Ok(None)), "the worker still runs");
}

#[tokio::test(start_paused = true)]
async fn a_tap_still_held_keeps_the_worker() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    let held = Arc::clone(&tap);
    drop(tap);
    held.output(b"\x1b]7501;app=demo:state=idle\x07");
    settle().await;
    assert_eq!(drain(&mut receiver), ["osc:Idle"]);
}

#[tokio::test(start_paused = true)]
async fn a_pane_closed_mid_evaluation_stops_the_worker() {
    let screens = screens();
    let (signals, receiver) = mpsc::channel(64);
    let tap = screens.open(&HostRef::Local, "demo", size(), signals, Arc::default());
    tap.output(b"> esc to interrupt");
    // The receiver goes before the evaluation runs.
    drop(receiver);
    settle().await;
    // The worker is gone: its end of the queue is closed.
    assert!(lock(&tap.shared.inlet).queue.as_ref().unwrap().is_closed());
    // The tap still never waits or fails.
    tap.output(b"more");
}

#[tokio::test(start_paused = true)]
async fn a_rule_update_reaches_live_panes_without_new_output() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    tap.output(b"$ waiting");
    settle().await;
    assert_eq!(drain(&mut receiver), NOTHING);
    let newer = SET
        .replace("version = 1", "version = 2")
        .replace("'^>'", "'^\\$'");
    screens.update_rules(&newer).unwrap();
    settle().await;
    assert_eq!(drain(&mut receiver), ["ready:Idle"]);
}

#[tokio::test(start_paused = true)]
async fn an_invalid_update_changes_nothing_for_live_panes() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    tap.output(b"> ");
    settle().await;
    assert_eq!(drain(&mut receiver), ["ready:Idle"]);
    let broken = SET
        .replace("version = 1", "version = 2")
        .replace("'^>'", "'(>'");
    assert!(screens.update_rules(&broken).is_err());
    settle().await;
    assert_eq!(drain(&mut receiver), NOTHING);
    assert_eq!(
        screens
            .rules_for(&HostRef::Local, "demo")
            .unwrap()
            .0
            .version(),
        1
    );
}

/// Runs `change` on another thread while this one holds the book's read
/// lock. True when it finished: it parsed without the write lock.
fn finishes_while_the_book_is_read(screens: &Arc<AgentScreens>, change: fn(&AgentScreens)) -> bool {
    let _reading = read(&screens.book);
    let (done, finished) = std::sync::mpsc::channel();
    let screens = Arc::clone(screens);
    std::thread::spawn(move || {
        change(&screens);
        let _ = done.send(());
    });
    finished.recv_timeout(Duration::from_secs(5)).is_ok()
}

#[test]
fn an_invalid_set_is_refused_without_taking_the_write_lock() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let mut book = RuleBook::default();
    book.update(SET).unwrap();
    let screens = Arc::new(AgentScreens::new(book, runtime.handle().clone()));
    assert!(finishes_while_the_book_is_read(&screens, |screens| {
        let broken = SET
            .replace("version = 1", "version = 2")
            .replace("'^>'", "'(>'");
        assert!(screens.update_rules(&broken).is_err());
    }));
    assert!(finishes_while_the_book_is_read(&screens, |screens| {
        let broken = SET.replace("'^>'", "'(>'");
        assert!(
            screens
                .set_override(HostRef::Local, "demo", &broken)
                .is_err()
        );
    }));
}

#[tokio::test(start_paused = true)]
async fn an_override_reaches_only_panes_on_its_host() {
    let screens = screens();
    let (on_a, mut from_a) = watch(&screens, &host("a"), "demo");
    let (on_b, mut from_b) = watch(&screens, &host("b"), "demo");
    for tap in [&on_a, &on_b] {
        tap.output(b"> ");
    }
    settle().await;
    assert_eq!(drain(&mut from_a), ["ready:Idle"]);
    assert_eq!(drain(&mut from_b), ["ready:Idle"]);
    let mine = SET.replace("name = \"ready\"", "name = \"mine\"");
    screens.set_override(host("a"), "demo", &mine).unwrap();
    settle().await;
    assert_eq!(drain(&mut from_a), ["mine:Idle"]);
    assert_eq!(drain(&mut from_b), NOTHING);
    assert!(screens.clear_override(&host("a"), "demo"));
    settle().await;
    assert_eq!(drain(&mut from_a), ["ready:Idle"]);
}

#[tokio::test(start_paused = true)]
async fn an_agent_with_no_rules_still_gets_osc_evidence() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "unknown-agent");
    tap.output(b"> esc to interrupt\x07\x1b]7501;app=unknown-agent:state=blocked\x07");
    settle().await;
    assert_eq!(drain(&mut receiver), ["osc:Blocked(None)", "weak"]);
}

#[tokio::test(start_paused = true)]
async fn a_resize_through_the_tap_reaches_the_screen() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    tap.output(b"> esc to interrupt");
    settle().await;
    assert_eq!(drain(&mut receiver), ["busy:Working"]);
    // Narrower than the hint: it is cut off.
    tap.resize(TerminalSize::new(8, 10).unwrap());
    settle().await;
    assert_eq!(drain(&mut receiver), ["ready:Idle"]);
}

#[test]
fn report_numbers_start_above_the_wall_clock() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let screens = AgentScreens::new(RuleBook::default(), runtime.handle().clone());
    let micros = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_micros(),
    )
    .unwrap();
    let first = screens.sequence.next();
    assert!(first <= micros && first > micros - 60_000_000);
    assert_eq!(screens.sequence.next(), first + 1);
}

/// The pane's records are its agent's: another program's report neither
/// shows nor makes the agent's next report look new.
#[tokio::test(start_paused = true)]
async fn another_programs_report_leaves_the_agents_records_alone() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    tap.output(b"\x1b]7501;app=demo:state=working\x07");
    settle().await;
    assert_eq!(drain(&mut receiver), ["osc:Working"]);
    tap.output(b"\x1b]7501;app=other:state=idle\x07\x1b]7501;app=demo:state=working\x07");
    settle().await;
    assert_eq!(drain(&mut receiver), ["still working"]);
}

/// The report printed after a prompt reaches the consumer after the prompt
/// was seen, whether they came in two batches or in one.
#[tokio::test(start_paused = true)]
async fn a_report_does_not_pass_the_prompt_printed_before_it() {
    let ask: &[u8] = b"\x1b[2J\x1b[HAllow?";
    let working: &[u8] = b"\x1b]7501;app=demo:state=working\x07";
    for batches in [
        vec![ask.to_vec(), working.to_vec()],
        vec![[ask, working].concat()],
    ] {
        let screens = screens();
        let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
        tap.output(b"> ");
        settle().await;
        assert_eq!(drain(&mut receiver), ["ready:Idle"]);
        for batch in &batches {
            tap.output(batch);
        }
        settle().await;
        assert_eq!(
            drain(&mut receiver),
            ["ask:NeedsInput(Some(Permission))", "osc:Working"],
            "{} batches",
            batches.len()
        );
    }
}

/// A bell counts before or after a report of the same batch, as printed.
#[tokio::test(start_paused = true)]
async fn a_bell_keeps_its_place_among_the_reports() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "unknown-agent");
    tap.output(b"\x1b]7501;app=unknown-agent:state=working\x07");
    settle().await;
    assert_eq!(drain(&mut receiver), ["osc:Working"]);
    tap.output(b"\x07\x1b]7501;state=clear\x1b\\");
    settle().await;
    assert_eq!(drain(&mut receiver), ["weak", "osc:Clear"]);
    tap.output(b"\x1b]7501;app=unknown-agent:state=working\x07");
    settle().await;
    assert_eq!(drain(&mut receiver), ["osc:Working"]);
    tap.output(b"\x1b]7501;state=clear\x1b\\\x07");
    settle().await;
    assert_eq!(drain(&mut receiver), ["osc:Clear", "weak"]);
}

/// Reports whose output was dropped come after the loss, and no flood holds
/// them back.
#[tokio::test(start_paused = true)]
async fn reports_of_dropped_output_still_come() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    let flood = [
        &b"\x1b]7501;app=demo:state=working\x07"[..],
        &vec![b'x'; QUEUE_BYTES],
    ]
    .concat();
    tap.output(&flood);
    settle().await;
    assert_eq!(drain(&mut receiver), ["gap", "osc:Working"]);
}

/// The same `working` again reaches the consumer as said again, not as a
/// change.
#[tokio::test(start_paused = true)]
async fn a_repeated_working_is_passed_on_as_still_working() {
    let screens = screens();
    let (tap, mut receiver) = watch(&screens, &HostRef::Local, "demo");
    tap.output(b"\x1b]7501;app=demo:state=working\x07");
    settle().await;
    assert_eq!(drain(&mut receiver), ["osc:Working"]);
    tap.output(b"\x1b]7501;app=demo:state=working\x07");
    settle().await;
    assert_eq!(drain(&mut receiver), ["still working"]);
}
