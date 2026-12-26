// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::ops::{Deref, DerefMut};

use tauminus_app::pane_status::PaneStatus;
use tauminus_domain::agent_status::InputKind;
use tauminus_domain::osc_status::{MAX_CHANGES, StatusState};

use super::*;

const AT: HostTime = HostTime(1_000);

fn size(cols: u16, rows: u16) -> TerminalSize {
    TerminalSize::new(cols, rows).unwrap()
}

/// A pane and its session's scanner, as the tap has them.
struct Pane {
    screen: PaneScreen,
    status: PaneStatus,
}

impl Deref for Pane {
    type Target = PaneScreen;

    fn deref(&self) -> &PaneScreen {
        &self.screen
    }
}

impl DerefMut for Pane {
    fn deref_mut(&mut self) -> &mut PaneScreen {
        &mut self.screen
    }
}

fn pane() -> Pane {
    pane_of(size(40, 10), "demo")
}

fn pane_of(size: TerminalSize, agent: &str) -> Pane {
    Pane {
        screen: PaneScreen::new(size, agent, Arc::new(Sequence::new(1))),
        status: PaneStatus::default(),
    }
}

const SET: &str = r#"
format = 1
agent = "demo"
version = 7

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
rows = 2
pattern = 'esc to interrupt'
priority = 20
activity = "working"

[[rule]]
name = "ready"
region = "rows"
rows = 2
pattern = '^>'
priority = 10
activity = "idle"
"#;

fn rules() -> (Arc<RuleSet>, bool) {
    (Arc::new(RuleSet::parse(SET).unwrap()), false)
}

/// The session's scanner reads `bytes`, and then the pane its changes and
/// the bytes.
fn feed(pane: &mut Pane, bytes: &[u8]) -> Vec<PaneSignal> {
    let mut out = Vec::new();
    pane.status.output(bytes);
    let changes = pane.status.records().drain();
    pane.screen.report(changes, &mut out);
    pane.screen.feed(bytes, AT, &mut out);
    out
}

/// Evaluates now, whatever `due` says.
fn evaluate(pane: &mut Pane, rules: &(Arc<RuleSet>, bool)) -> Option<(String, ScreenReport)> {
    match pane.evaluate(Instant::now(), AT, Some(rules)) {
        Some(PaneSignal::Evidence {
            evidence: Evidence::Screen(_, report),
            rule: Some(rule),
        }) => Some((rule.rule, report)),
        None => None,
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_first_evaluation_is_due_at_once_then_after_output_only() {
    let mut pane = pane();
    let now = Instant::now();
    assert_eq!(pane.due(now), Some(now));
    pane.evaluate(now, AT, None);
    assert_eq!(pane.due(now), None);
    feed(&mut pane, b"x");
    assert_eq!(pane.due(now), Some(now + EVALUATE_EVERY));
}

#[test]
fn evaluation_runs_at_most_every_100_ms() {
    let mut pane = pane();
    let rules = rules();
    let start = Instant::now();
    let mut runs = 0;
    // A spinner writing every millisecond for one second.
    for ms in 0..1000 {
        let now = start + Duration::from_millis(ms);
        feed(&mut pane, b"\r> esc to interrupt");
        if pane.due(now).is_some_and(|due| due <= now) {
            pane.evaluate(now, AT, Some(&rules));
            runs += 1;
        }
    }
    assert_eq!(runs, 10);
}

#[test]
fn a_repeated_outcome_is_reported_once() {
    let mut pane = pane();
    let rules = rules();
    feed(&mut pane, b"> esc to interrupt");
    assert_eq!(
        evaluate(&mut pane, &rules),
        Some(("busy".into(), ScreenReport::Working))
    );
    feed(&mut pane, b"\r> esc to interrupt");
    assert_eq!(evaluate(&mut pane, &rules), None);
    // A change is reported.
    feed(&mut pane, b"\r\x1b[K> ");
    assert_eq!(
        evaluate(&mut pane, &rules),
        Some(("ready".into(), ScreenReport::Idle))
    );
}

#[test]
fn a_codex_counter_tick_keeps_the_first_working_report() {
    let rules = crate::rules::RuleBook::built_in()
        .rules_for(&tauminus_domain::HostRef::Local, "codex")
        .unwrap();
    let mut pane = pane_of(size(80, 8), "codex");
    feed(&mut pane, b"* Working (0s, esc to interrupt)");
    let Some(PaneSignal::Evidence {
        rule: Some(first), ..
    }) = pane.evaluate(Instant::now(), AT, Some(&rules))
    else {
        panic!("missing initial working report")
    };
    assert_eq!(first.rule, "working");
    assert_eq!(first.evidence, "* Working (0s, esc to interrupt)");
    feed(&mut pane, b"\r* Working (1s, esc to interrupt)");
    assert!(pane.evaluate(Instant::now(), AT, Some(&rules)).is_none());
    feed(&mut pane, b"\r\x1b[K? for shortcuts");
    assert_eq!(
        evaluate(&mut pane, &rules),
        Some(("shortcuts-hint".into(), ScreenReport::Idle))
    );
    feed(&mut pane, b"\r\x1b[K* Working (2s, esc to interrupt)");
    let Some(PaneSignal::Evidence {
        rule: Some(next), ..
    }) = pane.evaluate(Instant::now(), AT, Some(&rules))
    else {
        panic!("missing new working report")
    };
    assert_eq!(next.evidence, "* Working (2s, esc to interrupt)");
}

#[test]
fn a_screen_with_no_match_reports_nothing_and_forgets_the_last_outcome() {
    let mut pane = pane();
    let rules = rules();
    feed(&mut pane, b"> ");
    assert!(evaluate(&mut pane, &rules).is_some());
    feed(&mut pane, b"\x1b[2J\x1b[Hplain text");
    assert_eq!(evaluate(&mut pane, &rules), None);
    // The same outcome as before the gap in matches is reported again.
    feed(&mut pane, b"\r\n> ");
    assert_eq!(
        evaluate(&mut pane, &rules),
        Some(("ready".into(), ScreenReport::Idle))
    );
}

#[test]
fn an_ambiguous_screen_reports_nothing() {
    let set = SET.replace("priority = 20", "priority = 30");
    let rules = (Arc::new(RuleSet::parse(&set).unwrap()), false);
    let mut pane = pane();
    feed(&mut pane, b"Allow?\r\nesc to interrupt");
    assert_eq!(evaluate(&mut pane, &rules), None);
}

#[test]
fn an_agent_with_no_rules_reports_nothing() {
    let mut pane = pane();
    feed(&mut pane, b"> esc to interrupt");
    assert_eq!(pane.evaluate(Instant::now(), AT, None), None);
}

#[test]
fn a_rule_reads_a_character_split_across_chunks() {
    let rules = (
        Arc::new(RuleSet::parse(&SET.replace("'^>'", "'^❯'")).unwrap()),
        false,
    );
    let bytes = "❯ ".as_bytes();
    let mut pane = pane();
    feed(&mut pane, &bytes[..1]);
    assert_eq!(evaluate(&mut pane, &rules), None);
    feed(&mut pane, &bytes[1..]);
    feed(&mut pane, b"x");
    assert_eq!(
        evaluate(&mut pane, &rules),
        Some(("ready".into(), ScreenReport::Idle))
    );
}

#[test]
fn rules_read_the_alternate_screen_while_it_shows() {
    let rules = rules();
    let mut pane = pane();
    feed(&mut pane, b"> ");
    assert_eq!(evaluate(&mut pane, &rules).unwrap().0, "ready");
    feed(&mut pane, b"\x1b[?1049h\x1b[HAllow?");
    assert_eq!(evaluate(&mut pane, &rules).unwrap().0, "ask");
    feed(&mut pane, b"\x1b[?1049l");
    assert_eq!(evaluate(&mut pane, &rules).unwrap().0, "ready");
}

#[test]
fn a_resize_is_evaluated_again() {
    let rules = rules();
    let mut pane = pane();
    feed(&mut pane, b"> esc to interrupt");
    assert_eq!(evaluate(&mut pane, &rules).unwrap().0, "busy");
    // Narrower: the hint is cut off the row.
    pane.resize(size(8, 10));
    assert!(pane.due(Instant::now()).is_some());
    assert_eq!(evaluate(&mut pane, &rules).unwrap().0, "ready");
}

#[test]
fn osc_7501_reports_in_one_chunk_all_come_back_in_order() {
    let mut pane = pane();
    let out = feed(
        &mut pane,
        b"\x1b]7501;app=demo:state=working\x07text\x1b]7501;app=demo:state=blocked:kind=permission\x1b\\\x1b]7501;app=demo:state=idle:id=child\x07",
    );
    let states: Vec<StatusState> = out
        .iter()
        .map(|signal| match signal {
            PaneSignal::Evidence {
                evidence: Evidence::Osc7501(_, state),
                rule: None,
            } => *state,
            other => panic!("{other:?}"),
        })
        .collect();
    // The child does not wait, so it is no change.
    assert_eq!(
        states,
        [
            StatusState::Working,
            StatusState::Blocked(Some(InputKind::Permission))
        ]
    );
}
/// The OSC 7501 states and stamps `out` holds, in order.
fn osc_states(out: &[PaneSignal]) -> Vec<(StatusState, u64)> {
    out.iter()
        .filter_map(|signal| match signal {
            PaneSignal::Evidence {
                evidence: Evidence::Osc7501(stamp, state),
                ..
            } => Some((*state, stamp.seq)),
            _ => None,
        })
        .collect()
}

#[test]
fn a_turn_end_followed_by_idle_in_one_chunk_keeps_both_in_order() {
    // As the codex replay sends them at the end of a turn.
    for (bytes, want) in [
        (
            &b"\x1b]7501;app=demo:state=working\x07\x1b]7501;app=demo:state=done\x07\x1b]7501;app=demo:state=idle\x07"[..],
            &[StatusState::Working, StatusState::Done, StatusState::Idle][..],
        ),
        (
            b"\x1b]7501;app=demo:state=error\x07\x1b]7501;app=demo:state=working\x07\x1b]7501;app=demo:state=idle\x07",
            &[StatusState::Error, StatusState::Working, StatusState::Idle],
        ),
        // A turn end that is the last report comes back once.
        (
            b"\x1b]7501;app=demo:state=idle\x07\x1b]7501;app=demo:state=done\x07",
            &[StatusState::Idle, StatusState::Done],
        ),
    ] {
        let states = osc_states(&feed(&mut pane(), bytes));
        assert_eq!(states.iter().map(|s| s.0).collect::<Vec<_>>(), want);
        assert!(states.windows(2).all(|pair| pair[0].1 < pair[1].1));
    }
}
#[test]
fn a_flood_of_reports_in_one_chunk_is_eight_a_loss_and_the_latest() {
    let chunk =
        b"\x1b]7501;app=demo:state=done\x07\x1b]7501;app=demo:state=working\x07".repeat(1_000);
    let out = feed(&mut pane(), &chunk);
    assert_eq!(out.len(), MAX_CHANGES + 2);
    assert_eq!(out[MAX_CHANGES], PaneSignal::ReportsLost);
    let states = osc_states(&out);
    assert_eq!(states.len(), MAX_CHANGES + 1);
    assert_eq!(states[0].0, StatusState::Done);
    assert_eq!(states[MAX_CHANGES].0, StatusState::Working);
}
#[test]
fn a_repeated_osc_7501_report_is_no_change() {
    let mut pane = pane();
    let mut chunk = b"\x1b]7501;app=demo:state=working\x07\x07".repeat(1_000);
    chunk.extend_from_slice(b"\x1b]7501;app=demo:state=idle\x07");
    let out = feed(&mut pane, &chunk);
    assert!(matches!(
        out[..],
        [
            PaneSignal::Evidence {
                evidence: Evidence::Osc7501(_, StatusState::Working),
                ..
            },
            PaneSignal::Evidence {
                evidence: Evidence::Osc7501(_, StatusState::Idle),
                ..
            },
            PaneSignal::Evidence {
                evidence: Evidence::Weak(_),
                ..
            }
        ]
    ));
}
#[test]
fn an_osc_7501_report_counts_only_when_it_names_the_panes_agent() {
    let mut pane = pane();
    for forged in [
        &b"\x1b]7501;state=blocked:kind=permission\x07"[..],
        b"\x1b]7501;app=codex:state=blocked:kind=permission\x07",
        b"\x1b]7501;app=demox:state=idle\x07",
        b"\x1b]7501;app=:state=idle\x07",
    ] {
        assert_eq!(feed(&mut pane, forged).len(), 0, "{forged:?}");
    }
    let out = feed(&mut pane, b"\x1b]7501;state=working:app=demo\x07");
    assert!(matches!(
        out[..],
        [PaneSignal::Evidence {
            evidence: Evidence::Osc7501(_, StatusState::Working),
            rule: None
        }]
    ));
}

#[test]
fn bells_and_notifications_in_one_chunk_are_one_weak_report() {
    let mut pane = pane();
    let out = feed(
        &mut pane,
        b"a\x07b\x07\x1b]9;done\x07\x1b]777;notify;t;b\x07",
    );
    assert_eq!(out.len(), 1);
    assert!(matches!(
        out[0],
        PaneSignal::Evidence {
            evidence: Evidence::Weak(_),
            rule: None
        }
    ));
    assert_eq!(feed(&mut pane, b"quiet").len(), 0);
}

#[test]
fn an_osc_split_across_chunks_is_reported_once_complete() {
    let mut pane = pane();
    assert_eq!(feed(&mut pane, b"\x1b]7501;app=demo:state=wor").len(), 0);
    assert_eq!(feed(&mut pane, b"king\x07").len(), 1);
}

#[test]
fn stamps_increase_across_sources_and_panes() {
    let sequence = Arc::new(Sequence::new(10));
    let mut one = Pane {
        screen: PaneScreen::new(size(40, 10), "demo", Arc::clone(&sequence)),
        status: PaneStatus::default(),
    };
    let mut two = PaneScreen::new(size(40, 10), "demo", Arc::clone(&sequence));
    let rules = rules();
    let mut seqs = Vec::new();
    let mut take = |signal: &PaneSignal| match signal {
        PaneSignal::Evidence { evidence, .. } | PaneSignal::Question { evidence, .. } => {
            match evidence {
                Evidence::Osc7501(stamp, _)
                | Evidence::Screen(stamp, _)
                | Evidence::Weak(stamp) => {
                    seqs.push(stamp.seq);
                }
                other => panic!("{other:?}"),
            }
        }
        PaneSignal::Gap | PaneSignal::ReportsLost | PaneSignal::StillWorking(_) => {
            panic!("gap")
        }
    };
    let mut out = feed(&mut one, b"\x1b]7501;app=demo:state=working\x07> ");
    two.feed(b"\x07", AT, &mut out);
    out.iter().for_each(&mut take);
    take(&one.evaluate(Instant::now(), AT, Some(&rules)).unwrap());
    assert_eq!(seqs, [10, 11, 12]);
}

#[test]
fn after_a_gap_rules_stay_quiet_until_the_screen_is_cleared() {
    let rules = rules();
    let mut pane = pane();
    feed(&mut pane, b"> ");
    assert!(evaluate(&mut pane, &rules).is_some());
    pane.gap(size(40, 10));
    assert_eq!(pane.screen().text().trim(), "");
    // A partial redraw that would match.
    feed(&mut pane, b"\x1b[5;1H> esc to interrupt");
    assert!(pane.due(Instant::now()).is_some());
    assert_eq!(evaluate(&mut pane, &rules), None);
    // A full redraw with the modes set: the rules speak again, and report
    // even the outcome they reported before the gap.
    feed(&mut pane, b"\x1b[!p\x1b[2J\x1b[H> ");
    assert_eq!(
        evaluate(&mut pane, &rules),
        Some(("ready".into(), ScreenReport::Idle))
    );
}

#[test]
fn after_a_gap_a_clear_leaves_the_real_cursor_where_it_was() {
    let rules = rules();
    let mut pane = pane();
    // The real cursor is on row 7 when output is lost.
    feed(&mut pane, b"\x1b[7;1Hworking");
    pane.gap(size(40, 10));
    // ED 2 does not move the cursor: the real terminal prints the prompt on
    // row 7 and the model on row 1.
    feed(&mut pane, b"\x1b[2J> ");
    assert_eq!(evaluate(&mut pane, &rules), None);
    // An absolute cursor now, but the prompt before it is where the model
    // cannot tell, and the modes are unknown.
    feed(&mut pane, b"\x1b[H> ");
    assert_eq!(evaluate(&mut pane, &rules), None);
    // DECSTR sets the modes; the screen is still not known whole.
    feed(&mut pane, b"\x1b[!p\x1b[H> ");
    assert_eq!(evaluate(&mut pane, &rules), None);
    feed(&mut pane, b"\x1b[2J\x1b[H> ");
    assert_eq!(
        evaluate(&mut pane, &rules),
        Some(("ready".into(), ScreenReport::Idle))
    );
}

#[test]
fn after_a_gap_ris_ends_the_silence() {
    let rules = rules();
    let mut pane = pane();
    pane.gap(size(40, 10));
    feed(&mut pane, b"\x1bc> ");
    assert_eq!(
        evaluate(&mut pane, &rules),
        Some(("ready".into(), ScreenReport::Idle))
    );
}

#[test]
fn a_screen_out_of_sync_forgets_the_last_outcome() {
    let rules = rules();
    let mut pane = pane();
    pane.gap(size(40, 10));
    // In sync, but which screen is shown is still unknown.
    feed(&mut pane, b"\x1b[!p\x1b[2J\x1b[H> ");
    assert!(evaluate(&mut pane, &rules).is_some());
    // The program leaves an alternate screen the model never saw.
    feed(&mut pane, b"\x1b[?1049l");
    assert_eq!(evaluate(&mut pane, &rules), None);
    // Back in sync on the same screen: the outcome is reported again.
    feed(&mut pane, b"\x1b[!p\x1b[2J\x1b[H> ");
    assert!(evaluate(&mut pane, &rules).is_some());
}

#[test]
fn after_a_gap_osc_reports_still_come() {
    let mut pane = pane();
    pane.gap(size(40, 10));
    assert_eq!(
        feed(&mut pane, b"\x1b]7501;app=demo:state=idle\x07").len(),
        1
    );
}

#[test]
fn a_gap_takes_the_new_size() {
    let mut pane = pane();
    pane.gap(size(100, 30));
    assert_eq!(pane.screen().size(), size(100, 30));
}

#[test]
fn the_rule_ref_names_the_set_and_whether_it_is_an_override() {
    let set = Arc::new(RuleSet::parse(SET).unwrap());
    let mut pane = pane();
    feed(&mut pane, b"> ");
    let Some(PaneSignal::Evidence {
        rule: Some(rule), ..
    }) = pane.evaluate(Instant::now(), AT, Some(&(Arc::clone(&set), true)))
    else {
        panic!("no evidence");
    };
    assert_eq!(
        rule,
        RuleRef {
            agent: "demo".into(),
            version: 7,
            rule: "ready".into(),
            evidence: ">".into(),
            overridden: true
        }
    );
    // The same rule from the base set is another outcome.
    pane.rules_changed();
    assert!(
        pane.evaluate(Instant::now(), AT, Some(&(set, false)))
            .is_some()
    );
}

#[test]
fn new_rules_are_due_without_output() {
    let mut pane = pane();
    let now = Instant::now();
    pane.evaluate(now, AT, None);
    assert_eq!(pane.due(now), None);
    pane.rules_changed();
    assert!(pane.due(now).is_some());
}

#[test]
fn a_root_question_from_the_panes_own_agent_reaches_the_list() {
    let mut pane = pane();
    let out = feed(
        &mut pane,
        b"\x1b]7501;app=demo:state=blocked:kind=question:msg=Q29udGludWU/:tauminuskeys=y.WWVz,n.Tm8\x07",
    );
    assert!(
        matches!(out.as_slice(), [PaneSignal::Question { question, .. }] if question.text == "Continue?" && question.keys == [('y', "Yes".into()), ('n', "No".into())])
    );
    let other = feed(
        &mut pane,
        b"\x1b]7501;app=other:state=blocked:msg=Q29udGludWU/\x07",
    );
    assert_eq!(other, Vec::<PaneSignal>::new());
}
