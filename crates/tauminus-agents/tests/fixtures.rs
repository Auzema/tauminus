// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The built-in rule sets against real screens.
//!
//! Each agent directory under `tests/fixtures` holds `stream.bin`, the bytes
//! the agent wrote to a 200 x 50 pane in one session, and one
//! `<state>.screen` file per moment captured: the byte offset reached, the
//! pane title, and the rows the terminal showed. Captured from Claude Code 2.1.334
//! and codex-cli 0.173.0; paths were rewritten to equal-length stand-ins.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tauminus_agents::pane::{PaneScreen, Sequence};
use tauminus_agents::rules::{MAX_ROWS, Verdict};
use tauminus_agents::{RuleBook, Screen, Tail};
use tauminus_app::observer::Observations;
use tauminus_app::observer::fake::{FakeProducer, status};
use tauminus_app::pane_status::PaneStatus;
use tauminus_app::ports::PaneSignal;
use tauminus_domain::agent_gate::{Refusal, check};
use tauminus_domain::agent_status::{
    Activity, AgentState, Evidence, HostTime, InputKind, ScreenReport,
};
use tauminus_domain::osc_status::{OscScanner, OscSignal, StatusState};
use tauminus_domain::{HostRef, TerminalSize};

const PERMISSION: ScreenReport = ScreenReport::NeedsInput(Some(InputKind::Permission));

/// The state, the rule expected to match, and its activity.
const CLAUDE: [(&str, &str, ScreenReport); 8] = [
    ("start", "folder-trust", PERMISSION),
    ("idle", "prompt", ScreenReport::Idle),
    ("typed", "prompt", ScreenReport::Idle),
    ("working", "working", ScreenReport::Working),
    ("permission", "tool-permission", PERMISSION),
    ("denied", "prompt", ScreenReport::Idle),
    ("working2", "working", ScreenReport::Working),
    ("answered", "prompt", ScreenReport::Idle),
];

const CODEX: [(&str, &str, ScreenReport); 6] = [
    ("start", "shortcuts-hint", ScreenReport::Idle),
    ("typed", "composer", ScreenReport::Idle),
    ("working", "working", ScreenReport::Working),
    ("permission", "command-approval", PERMISSION),
    ("denied", "shortcuts-hint", ScreenReport::Idle),
    ("answered", "shortcuts-hint", ScreenReport::Idle),
];

struct Fixture {
    name: String,
    screen: Screen,
    /// The rows the terminal showed.
    rows: Vec<String>,
    title: String,
}

fn dir(agent: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(agent)
}

fn load(agent: &str, state: &str) -> Fixture {
    let stream = std::fs::read(dir(agent).join("stream.bin")).unwrap();
    let file = std::fs::read_to_string(dir(agent).join(format!("{state}.screen"))).unwrap();
    let mut lines = file.lines();
    let offset: usize = lines
        .next()
        .and_then(|l| l.strip_prefix("offset: "))
        .unwrap()
        .parse()
        .unwrap();
    let title = lines
        .next()
        .and_then(|l| l.strip_prefix("title: "))
        .unwrap();
    assert_eq!(lines.next(), Some(""));
    let rows = lines.map(|l| l.trim_end().to_owned()).collect();
    let mut screen = Screen::new(TerminalSize::new(200, 50).unwrap());
    screen.feed(&stream[..offset]);
    Fixture {
        name: format!("{agent}/{state}"),
        screen,
        rows,
        title: title.to_owned(),
    }
}

fn fixtures() -> Vec<(Fixture, &'static str, &'static str, ScreenReport)> {
    let claude = CLAUDE
        .map(|(state, rule, report)| (load("claude-code", state), "claude-code", rule, report));
    let codex = CODEX.map(|(state, rule, report)| (load("codex", state), "codex", rule, report));
    claude.into_iter().chain(codex).collect()
}

#[test]
fn the_grid_shows_what_the_terminal_showed() {
    for (fixture, ..) in fixtures() {
        for row in 0..50 {
            // The capture prints a no-break space as a space in some rows only.
            let ours = fixture.screen.row_text(row).replace('\u{a0}', " ");
            let ours = ours.trim_end();
            let theirs = fixture
                .rows
                .get(row)
                .map_or(String::new(), |r| r.replace('\u{a0}', " "));
            let theirs = theirs.trim_end();
            assert_eq!(ours, theirs, "{} row {row}", fixture.name);
        }
        assert_eq!(fixture.screen.title(), fixture.title, "{}", fixture.name);
    }
}

#[test]
fn a_five_column_prompt_matches_its_single_row_rule() {
    let rule = tauminus_agents::rules::RuleSet::parse(
        r#"
format = 1
agent = "codex"
version = 1
[[rule]]
name = "prompt"
region = "rows"
rows = 2
pattern = '^abc☰x$'
priority = 1
activity = "working"
"#,
    )
    .unwrap();
    let mut screen = Screen::new(TerminalSize::new(5, 2).unwrap());
    screen.feed("abc☰x".as_bytes());
    let mut tail = Tail::default();
    screen.tail(MAX_ROWS, &mut tail);
    let Verdict::Matched(found) = rule.evaluate(screen.title(), &tail) else {
        panic!("expected the five-column prompt on one row");
    };
    assert_eq!(found.name(), "prompt");
    assert_eq!(found.report(), ScreenReport::Working);
}

#[test]
fn saved_screens_match_the_expected_rule_and_activity() {
    let book = RuleBook::built_in();
    let mut tail = Tail::default();
    for (fixture, agent, rule, report) in fixtures() {
        let (set, _) = book.rules_for(&HostRef::Local, agent).unwrap();
        fixture.screen.tail(MAX_ROWS, &mut tail);
        match set.evaluate(fixture.screen.title(), &tail) {
            Verdict::Matched(found) => {
                assert_eq!(
                    (found.name(), found.report()),
                    (rule, report),
                    "{}",
                    fixture.name
                );
            }
            other => panic!("{}: {other:?}", fixture.name),
        }
    }
}

/// Claude Code 2.1.345 on Windows `ConPTY` (#838). The 64-column capture
/// wraps the question. At 20 columns the question scrolls away, the choices
/// and footer wrap, and Down moves the selection without answering.
/// Only the workspace paths and hyperlink ids were anonymized.
#[test]
fn windows_workspace_trust_reports_permission_until_the_composer_returns() {
    let rules = RuleBook::built_in()
        .rules_for(&HostRef::Local, "claude-code")
        .unwrap();
    let now = tokio::time::Instant::now();
    for (cols, rows) in [(64, 24), (32, 24), (29, 36), (20, 24)] {
        let path = dir("claude-code").join(format!("trust-windows-{cols}x{rows}.bin"));
        let capture = std::fs::read(path).unwrap();
        let mut pane = PaneScreen::new(
            TerminalSize::new(cols, rows).unwrap(),
            "claude-code",
            Arc::new(Sequence::new(1)),
        );
        let mut signals = Vec::new();
        let reports = reports_of("claude-code");
        read(&mut pane, &reports, &capture, HostTime(1), &mut signals);
        assert!(signals.is_empty(), "the OSC 7501 query reports no status");
        assert_eq!(pane.screen().title(), "claude");
        let Some(PaneSignal::Evidence {
            evidence: Evidence::Screen(_, PERMISSION),
            rule: Some(rule),
        }) = pane.evaluate(now, HostTime(1), Some(&rules))
        else {
            panic!("the {cols}-column Windows trust prompt must report permission");
        };
        assert_eq!(rule.rule, "folder-trust");

        // The same dialog in the transcript above a live composer.
        let composer = format!("\x1b[{rows};1H\r\n? for shortcuts");
        pane.feed(composer.as_bytes(), HostTime(2), &mut signals);
        assert!(matches!(
            pane.evaluate(now, HostTime(2), Some(&rules)),
            Some(PaneSignal::Evidence {
                evidence: Evidence::Screen(_, ScreenReport::Idle),
                ..
            })
        ));
    }
}

/// Real 2.1.345 Windows worktrees. A first-time launch offers to exit.
/// An already trusted folder whose repository is new can continue without
/// its project permissions. The narrow layout shortens the scope notice.
#[test]
fn a_linked_worktree_reports_permission_at_both_repository_notice_sizes() {
    let (rules, _) = RuleBook::built_in()
        .rules_for(&HostRef::Local, "claude-code")
        .unwrap();
    for cols in [80, 32, 20, 18, 16] {
        let rows = 24;
        let path = dir("claude-code").join(format!("scope-{cols}x{rows}.bin"));
        let mut screen = Screen::new(TerminalSize::new(cols, rows).unwrap());
        screen.feed(&std::fs::read(path).unwrap());
        let mut tail = Tail::default();
        screen.tail(MAX_ROWS, &mut tail);
        let Verdict::Matched(rule) = rules.evaluate(screen.title(), &tail) else {
            panic!("the {cols}-column repository trust controls must report permission");
        };
        assert_eq!(rule.report(), PERMISSION);
    }
}

/// Continuous Windows `ConPTY` recordings with the repository untrusted.
/// At both sizes the user moves Down, Up, then confirms No.
#[test]
fn declining_repository_permissions_returns_the_running_agent_to_idle() {
    let rules = RuleBook::built_in()
        .rules_for(&HostRef::Local, "claude-code")
        .unwrap();
    for (cols, rows, selection_offsets) in
        [(100, 36, [1934, 1990, 2046]), (14, 24, [1503, 1565, 1627])]
    {
        let path = dir("claude-code").join(format!("scope-{cols}x{rows}.bin"));
        let recording = std::fs::read(path).unwrap();
        let mut pane = PaneScreen::new(
            TerminalSize::new(cols, rows).unwrap(),
            "claude-code",
            Arc::new(Sequence::new(1)),
        );
        let mut state = AgentState::launched(HostTime(0));
        let now = tokio::time::Instant::now();
        let mut from = 0;
        for (to, expected) in [
            (selection_offsets[0], PERMISSION), // No is selected by default.
            (selection_offsets[1], PERMISSION), // Down highlights Yes without accepting.
            (selection_offsets[2], PERMISSION), // Up returns to No.
            (recording.len(), ScreenReport::Idle), // Enter refuses the permissions.
        ] {
            let at = HostTime(to as u64);
            let mut signals = Vec::new();
            pane.feed(&recording[from..to], at, &mut signals);
            from = to;
            // The pane deduplicates consecutive reports. Check each selection
            // still matches, as well as the activity its reports produce.
            let mut tail = Tail::default();
            pane.screen().tail(MAX_ROWS, &mut tail);
            let Verdict::Matched(rule) = rules.0.evaluate(pane.screen().title(), &tail) else {
                panic!("no active screen rule at byte {to} on the {cols}-column screen");
            };
            assert_eq!(rule.report(), expected, "at {to}");
            signals.extend(pane.evaluate(now, at, Some(&rules)));
            state = applied(state, &signals);
            if expected == PERMISSION {
                assert_eq!(state.activity(), Activity::NeedsInput);
                assert_eq!(state.input_kind(), Some(InputKind::Permission));
            } else {
                assert_eq!(state.activity(), Activity::Idle);
                assert_eq!(state.input_kind(), None);
            }
        }
    }
}

#[test]
fn a_short_composer_box_needs_its_live_mode_footer() {
    let (rules, _) = RuleBook::built_in()
        .rules_for(&HostRef::Local, "claude-code")
        .unwrap();
    let is_idle = |cols, text: &str| {
        let mut screen = Screen::new(TerminalSize::new(cols, 24).unwrap());
        screen.feed(text.as_bytes());
        let mut tail = Tail::default();
        screen.tail(MAX_ROWS, &mut tail);
        matches!(rules.evaluate(screen.title(), &tail), Verdict::Matched(rule) if rule.report() == ScreenReport::Idle)
    };
    let border = "─".repeat(14);
    let composer = format!("{border}\r\n>\r\n{border}");
    for (text, idle) in [
        (format!("{composer}\r\n  ⏵⏵ auto  ·"), true),
        (format!("{composer}\r\n  ⏸ manual"), true),
        (format!("{composer}\r\n  ⏸ plan  ·"), true),
        (format!("{composer}\r\n  ⏵⏵ accept"), true),
        (format!("{composer}\r\n  ⏵⏵ don't"), true),
        (composer.clone(), false),
        (format!("{composer}\r\n  ordinary text"), false),
        (format!("{composer}\r\n  ⏸ paused"), false),
        (format!("{composer}\r\n  ⏸ manual\r\n  ◐ still busy"), false),
        (format!("{composer}\r\n  ⏸ manual\r\n  ◐ mediumish"), false),
        (format!("{composer}\r\n  ⏸ manual\r\n  ◐ low"), false),
        (format!("{composer}\r\n  ⏸ manual\r\n  ◐ medium x"), false),
        (format!("{composer}\r\n  ⏸ manual\r\n  ○ low · /run"), false),
        (format!("{composer}\r\n  ⏸ manual\r\n  ○ low · /…"), true),
        (format!("{composer}\r\n  ⏸ manual\r\n  ◐ medium …"), true),
        (format!("{composer}\r\n  ⏸ manual\r\n  ◐ mediu…"), true),
        (format!("{composer}\r\n  ⏸ manual\r\n  ● high · …"), true),
        (format!("{composer}\r\n  ⏸ manual\r\n  ◉ xhigh ·…"), true),
        (format!("{composer}\r\n  ⏸ manual\r\n  ◈ max · /…"), true),
        (format!("{composer}\r\n  ⏸ manual\r\n  Not logs…"), false),
        (
            format!("{composer}\r\n  ⏸ manual\r\n  Not logge…\r\n  ◐ medium …\r\nMore output"),
            false,
        ),
        (
            format!("{composer}\r\n  ⏸ manual\r\n  Note about a\r\n  ◐ medium …"),
            false,
        ),
        ("  ⏵⏵ auto  ·".to_owned(), false),
        (format!("{composer}\r\n  ⏸ manual\r\nEnd of example"), false),
    ] {
        assert_eq!(is_idle(14, &text), idle, "{text}");
    }

    // The low-effort footer reveals more of its command at each width.
    for (cols, hint) in [
        (15, "/e…"),
        (16, "/ef…"),
        (17, "/eff…"),
        (18, "/effo…"),
        (19, "/effort"),
    ] {
        let border = "─".repeat(usize::from(cols));
        let text = format!("{border}\r\n>\r\n{border}\r\n  ⏸ manual\r\n  ○ low · {hint}");
        assert!(is_idle(cols, &text), "{text}");
    }
}

#[test]
fn quoting_trust_text_without_the_active_dialog_does_not_report_permission() {
    let (rules, _) = RuleBook::built_in()
        .rules_for(&HostRef::Local, "claude-code")
        .unwrap();
    for quote in [
        "\x1b]0;claude\x07Is this a project you created or one you trust?\r\n\
         The old footer said:\r\n Enter to confirm · Esc to cancel",
        " Security guide\r\n   No, exit\r\n   Yes, I trust this folder\r\n enter to confirm · esc to cancel",
        " > No, exit\r\n   Yes, I trust this folder\r\n enter to confirm · esc to cancel",
        " Security guide\r\n > No, exit\r\n   Yes, I trust this folder\r\n enter to confirm · esc to cancel\r\nEnd of example",
    ] {
        let mut screen = Screen::new(TerminalSize::new(100, 24).unwrap());
        screen.feed(quote.as_bytes());
        let mut tail = Tail::default();
        screen.tail(MAX_ROWS, &mut tail);
        assert!(matches!(
            rules.evaluate(screen.title(), &tail),
            Verdict::NoMatch
        ));
    }
}

#[test]
fn repository_trust_requires_the_notice_one_selection_and_a_live_footer() {
    let (rules, _) = RuleBook::built_in()
        .rules_for(&HostRef::Local, "claude-code")
        .unwrap();
    let notice = " Security guide\r\n Trust the whole repository:\r\n example";
    let no = "No, continue without these permissions";
    let yes = "Yes, I trust this folder and its repository";
    let footer = " enter to confirm · esc to cancel";
    for quote in [
        format!("{notice}\r\n   {no}\r\n   {yes}\r\n{footer}"),
        format!("{notice}\r\n > {no}\r\n > {yes}\r\n{footer}"),
        format!(" > {no}\r\n   {yes}\r\n{footer}"),
        format!(" Security guide\r\n Example\r\n > {no}\r\n   {yes}\r\n{footer}"),
        format!("{notice}\r\n > {no}\r\n   {yes}\r\n{footer}\r\nEnd of example"),
        format!("{notice}\r\n > {no}\r\n   {yes}\r\n{footer}\r\n? for shortcuts"),
    ] {
        let mut screen = Screen::new(TerminalSize::new(100, 36).unwrap());
        screen.feed(quote.as_bytes());
        let mut tail = Tail::default();
        screen.tail(MAX_ROWS, &mut tail);
        if let Verdict::Matched(rule) = rules.evaluate(screen.title(), &tail) {
            assert_ne!(rule.report(), PERMISSION, "{quote}");
        }
    }
}

#[test]
fn a_shell_screen_matches_no_built_in_rule() {
    let book = RuleBook::built_in();
    let mut screen = Screen::new(TerminalSize::new(200, 50).unwrap());
    screen.feed(b"\x1b]2;user@host: ~\x07$ ls\r\nCargo.toml  src\r\n$ echo 'Do you want to proceed?'\r\nDo you want to proceed?\r\n$ ");
    let mut tail = Tail::default();
    screen.tail(MAX_ROWS, &mut tail);
    for agent in ["claude-code", "codex"] {
        let (set, _) = book.rules_for(&HostRef::Local, agent).unwrap();
        let verdict = set.evaluate(screen.title(), &tail);
        assert!(matches!(verdict, Verdict::NoMatch), "{agent}: {verdict:?}");
    }
}

/// The rule that matches a 200 x 50 screen showing `text`, and its report.
fn verdict_on(agent: &str, text: &str) -> (String, ScreenReport) {
    let book = RuleBook::built_in();
    let (set, _) = book.rules_for(&HostRef::Local, agent).unwrap();
    let mut screen = Screen::new(TerminalSize::new(200, 50).unwrap());
    screen.feed(text.as_bytes());
    let mut tail = Tail::default();
    screen.tail(MAX_ROWS, &mut tail);
    match set.evaluate(screen.title(), &tail) {
        Verdict::Matched(rule) => (rule.name().to_owned(), rule.report()),
        other => panic!("{agent}: {other:?}"),
    }
}

#[test]
fn a_permission_dialog_quoted_above_the_idle_box_is_idle() {
    let line = "─".repeat(200);
    let claude = format!(
        "❯ what does the permission dialog look like?\r\n● It looks like this:\r\n  Do you want to proceed?\r\n  ❯ 1. Yes\r\n    2. No\r\n  Esc to cancel\r\n\r\n{line}\r\n❯\u{a0}\r\n{line}\r\n  ? for shortcuts"
    );
    assert_eq!(verdict_on("claude-code", &claude).1, ScreenReport::Idle);
    // The input box alone, with no hint under it.
    let boxed = format!(
        "  Do you want to proceed?\r\n  ❯ 1. Yes\r\n    2. No\r\n  Esc to cancel\r\n\r\n{line}\r\n❯\u{a0}draft\r\n{line}"
    );
    assert_eq!(
        verdict_on("claude-code", &boxed),
        ("prompt".to_owned(), ScreenReport::Idle)
    );
    let codex = "• The approval dialog reads:\r\n  Would you like to run the following command?\r\n  $ ls\r\n  Press enter to confirm or esc to cancel\r\n\r\n› \r\n\r\n  ? for shortcuts";
    assert_eq!(
        verdict_on("codex", codex),
        ("shortcuts-hint".to_owned(), ScreenReport::Idle)
    );
    // The composer with a draft hides the hint; its status line remains.
    let drafted = "  Would you like to run the following command?\r\n  $ ls\r\n  Press enter to confirm or esc to cancel\r\n\r\n› run it\r\n  model low · ~/work";
    assert_eq!(
        verdict_on("codex", drafted),
        ("composer".to_owned(), ScreenReport::Idle)
    );
}

/// Needs input rules matched while the session replays, in order, with
/// repeats folded and other screens as "-". Evaluated after every 256
/// bytes.
fn outcomes(agent: &str) -> Vec<String> {
    let book = RuleBook::built_in();
    let (set, _) = book.rules_for(&HostRef::Local, agent).unwrap();
    let stream = std::fs::read(dir(agent).join("stream.bin")).unwrap();
    let mut screen = Screen::new(TerminalSize::new(200, 50).unwrap());
    let mut tail = Tail::default();
    let mut seen: Vec<String> = Vec::new();
    for chunk in stream.chunks(256) {
        screen.feed(chunk);
        screen.tail(MAX_ROWS, &mut tail);
        let now = match set.evaluate(screen.title(), &tail) {
            Verdict::Matched(rule) if matches!(rule.report(), ScreenReport::NeedsInput(_)) => {
                rule.name()
            }
            _ => "-",
        };
        if seen.last().map_or(now != "-", |last| last != now) {
            seen.push(now.to_owned());
        }
    }
    seen
}

#[test]
fn a_replayed_session_needs_input_only_while_a_dialog_is_up() {
    // Each run of Needs input in the recorded sessions, with the gaps
    // between them as "-": the live dialogs still match, and nothing else
    // does. Codex puts "Action Required" in the title a moment before it
    // draws the dialog.
    assert_eq!(
        outcomes("claude-code"),
        ["folder-trust", "-", "tool-permission", "-"]
    );
    assert_eq!(
        outcomes("codex"),
        ["action-required-title", "command-approval", "-"]
    );
}

#[test]
fn a_permission_dialog_quoted_in_the_transcript_is_no_prompt() {
    // The dialog text scrolled up into the transcript, and the footer below
    // says the turn runs: the rule needs the choices and the footer right
    // under the question.
    let book = RuleBook::built_in();
    let (set, _) = book.rules_for(&HostRef::Local, "claude-code").unwrap();
    let mut screen = Screen::new(TerminalSize::new(200, 50).unwrap());
    screen.feed(
        "❯ what does \"Do you want to proceed?\" mean\r\n● It is the permission dialog.\r\n· Thinking…\r\n  ⏸ manual mode on · esc to interrupt\r\n"
            .as_bytes(),
    );
    let mut tail = Tail::default();
    screen.tail(MAX_ROWS, &mut tail);
    let Verdict::Matched(rule) = set.evaluate("", &tail) else {
        panic!("no match");
    };
    assert_eq!(rule.report(), ScreenReport::Working);
}

/// Spec: evaluation takes under 1 ms on the fixture screens. Covers reading
/// the last 24 rows and every rule of the agent's set.
#[test]
#[expect(clippy::print_stderr, reason = "a measure to read")]
fn evaluation_takes_under_a_millisecond() {
    const RUNS: u32 = 200;
    let book = RuleBook::built_in();
    let mut tail = Tail::default();
    let mut slowest = (Duration::ZERO, String::new());
    for (fixture, agent, ..) in fixtures() {
        let (set, _) = book.rules_for(&HostRef::Local, agent).unwrap();
        let started = Instant::now();
        for _ in 0..RUNS {
            fixture.screen.tail(MAX_ROWS, &mut tail);
            std::hint::black_box(set.evaluate(fixture.screen.title(), &tail));
        }
        let each = started.elapsed() / RUNS;
        if each > slowest.0 {
            slowest = (each, fixture.name.clone());
        }
    }
    // Debug builds run the regex engine about 20 times slower.
    let bound = Duration::from_millis(if cfg!(debug_assertions) { 20 } else { 1 });
    eprintln!("slowest evaluation: {:?} on {}", slowest.0, slowest.1);
    assert!(slowest.0 < bound, "{slowest:?}");
}

/// The byte offset a saved screen was captured at.
fn offset(agent: &str, state: &str) -> usize {
    let file = std::fs::read_to_string(dir(agent).join(format!("{state}.screen"))).unwrap();
    file.lines()
        .next()
        .and_then(|l| l.strip_prefix("offset: "))
        .unwrap()
        .parse()
        .unwrap()
}

/// Pins a known limit: after a gap the rules wait for a full redraw with
/// the cursor and every mode set, and both agents clear their whole screen
/// only when they start and exit, with no DECSTR or RIS. A
/// gap mid-session silences the screen rules for the rest of it, until the
/// consumer asks the program to redraw (issue #153).
#[test]
fn after_a_gap_mid_session_the_rules_stay_quiet() {
    let book = RuleBook::built_in();
    for (agent, before, after) in [
        ("claude-code", "idle", ["working", "permission", "answered"]),
        ("codex", "start", ["working", "permission", "answered"]),
    ] {
        let rules = book.rules_for(&HostRef::Local, agent).unwrap();
        let stream = std::fs::read(dir(agent).join("stream.bin")).unwrap();
        let size = TerminalSize::new(200, 50).unwrap();
        let mut pane = PaneScreen::new(size, agent, Arc::new(Sequence::new(1)));
        let mut out = Vec::new();
        let mut at = offset(agent, before);
        pane.feed(&stream[..at], HostTime(1), &mut out);
        let now = tokio::time::Instant::now();
        assert!(
            pane.evaluate(now, HostTime(1), Some(&rules)).is_some(),
            "{agent}"
        );
        pane.gap(size);
        for state in after {
            let to = offset(agent, state);
            pane.feed(&stream[at..to], HostTime(1), &mut out);
            at = to;
            let found = pane.evaluate(now, HostTime(1), Some(&rules));
            assert!(
                !matches!(
                    found,
                    Some(PaneSignal::Evidence {
                        evidence: Evidence::Screen(..),
                        ..
                    })
                ),
                "{agent}/{state}: {found:?}"
            );
        }
    }
}

/// Codex reports `done` and then `idle` as a turn ends. Read as one chunk,
/// the turn end still comes through, before the idle.
#[test]
fn the_codex_turn_end_survives_a_replay_read_as_one_chunk() {
    let stream = std::fs::read(dir("codex").join("stream.bin")).unwrap();
    let size = TerminalSize::new(200, 50).unwrap();
    let mut pane = PaneScreen::new(size, "codex", Arc::new(Sequence::new(1)));
    let reports = reports_of("codex");
    // The turns before the last one, which more than fill the queue of one
    // read. The last turn's end then comes in one chunk.
    let last_turn = 20_181;
    let mut out = Vec::new();
    for part in stream[..last_turn].chunks(1024) {
        read(&mut pane, &reports, part, HostTime(1), &mut out);
    }
    out.clear();
    read(
        &mut pane,
        &reports,
        &stream[last_turn..],
        HostTime(1),
        &mut out,
    );
    let states: Vec<StatusState> = out
        .iter()
        .filter_map(|signal| match signal {
            PaneSignal::Evidence {
                evidence: Evidence::Osc7501(_, state),
                ..
            } => Some(*state),
            _ => None,
        })
        .collect();
    assert_eq!(
        states,
        [
            StatusState::Idle,
            StatusState::Working,
            StatusState::Done,
            StatusState::Idle,
            StatusState::Clear
        ]
    );
}

/// `bytes` as a session reads them: its scanner keeps the reports, and the
/// pane takes the changes and the bytes.
fn read(
    pane: &mut PaneScreen,
    reports: &PaneStatus,
    bytes: &[u8],
    at: HostTime,
    out: &mut Vec<PaneSignal>,
) {
    reports.output(bytes);
    let changes = reports.records().drain();
    pane.report(changes, out);
    pane.feed(bytes, at, out);
}

/// The scanner of a session whose pane runs `agent`.
fn reports_of(agent: &str) -> PaneStatus {
    let reports = PaneStatus::default();
    reports.records().expect(agent);
    reports
}

/// Applies the evidence in `signals`, in order.
fn applied(state: AgentState, signals: &[PaneSignal]) -> AgentState {
    signals.iter().fold(state, |state, signal| match signal {
        PaneSignal::Evidence { evidence, .. } | PaneSignal::Question { evidence, .. } => {
            state.apply(*evidence)
        }
        PaneSignal::StillWorking(evidence) => state.apply(*evidence),
        PaneSignal::Gap | PaneSignal::ReportsLost => state,
    })
}

/// A program in the pane can print the OSC 7501 sequence that names the
/// agent (a file shown with `cat`, a command's output). Whatever it prints
/// while the agent's permission prompt is on screen leaves the status at
/// Needs input and the send gate closed (module rule 8 of `agent_status`,
/// ADR 0038).
#[test]
fn a_forged_osc_7501_report_cannot_open_the_gate_over_a_real_permission_prompt() {
    let book = RuleBook::built_in();
    for agent in ["claude-code", "codex"] {
        let rules = book.rules_for(&HostRef::Local, agent).unwrap();
        let stream = std::fs::read(dir(agent).join("stream.bin")).unwrap();
        let size = TerminalSize::new(200, 50).unwrap();
        let now = tokio::time::Instant::now();
        let to = offset(agent, "permission");
        for forged in ["idle", "working", "done", "error", "clear", "blocked"] {
            let mut pane = PaneScreen::new(size, agent, Arc::new(Sequence::new(1)));
            let mut out = Vec::new();
            let reports = reports_of(agent);
            read(&mut pane, &reports, &stream[..to], HostTime(1), &mut out);
            out.extend(pane.evaluate(now, HostTime(1), Some(&rules)));
            let mut state = applied(AgentState::launched(HostTime(0)), &out);
            assert_eq!(
                state.activity(),
                Activity::NeedsInput,
                "{agent}: the prompt is not read"
            );

            let sequence = format!("\x1b]7501;state={forged}:app={agent}\x1b\\");
            let mut out = Vec::new();
            read(
                &mut pane,
                &reports,
                sequence.as_bytes(),
                HostTime(2),
                &mut out,
            );
            assert!(
                !out.is_empty() || forged == "blocked",
                "{agent}/{forged}: the report must reach the state to prove the rule"
            );
            state = applied(state, &out);
            assert_eq!(
                check(&state),
                Err(Refusal::NeedsInput),
                "{agent}/{forged}: {state:?}"
            );
        }
    }
}

/// Without a prompt on screen, the report sets activity but cannot authorize a send.
#[test]
fn a_genuine_osc_7501_report_with_no_prompt_still_sets_the_status() {
    for agent in ["claude-code", "codex"] {
        let size = TerminalSize::new(200, 50).unwrap();
        let mut pane = PaneScreen::new(size, agent, Arc::new(Sequence::new(1)));
        let mut out = Vec::new();
        let sequence = format!("\x1b]7501;state=idle:app={agent}\x1b\\");
        read(
            &mut pane,
            &reports_of(agent),
            sequence.as_bytes(),
            HostTime(2),
            &mut out,
        );
        let state = applied(AgentState::launched(HostTime(0)), &out);
        assert_eq!(state.activity(), Activity::Idle, "{agent}");
        assert_eq!(check(&state), Err(Refusal::Advisory), "{agent}");
    }
}

/// What Claude Code and Codex wrote from start to Ctrl+C with no prompt sent
/// (#1049): `no-prompt-<version>-<os>.bin`, from a `ConPTY` pane on Windows 11
/// and a `script` pty on Linux, with user and temporary paths rewritten. And
/// what Claude Code wrote through short prompts in the default permission
/// mode, `prompts-<version>-<os>.bin`: folder trust, an answer, a write it
/// asked permission for and was refused, and a task interrupted with Escape.
/// Through all of them it only sets a spinner title (OSC 0).
/// Claude asks `OSC 7501 ; ?` on both systems; neither answers, sets the title
/// (OSC 0), prints a link (OSC 8) or asks for colours (OSC 10, 11) with a
/// status report. Read whole and in every split, none of it is evidence, and
/// a run the observer found keeps an Unknown activity.
#[test]
fn a_status_query_titles_and_links_with_no_prompt_are_no_evidence() {
    let captures = [
        ("claude-code", "no-prompt-2.1.355-windows.bin"),
        ("claude-code", "no-prompt-2.1.355-linux.bin"),
        ("claude-code", "prompts-2.1.355-windows.bin"),
        ("codex", "no-prompt-0.179.0-windows.bin"),
        ("codex", "no-prompt-0.154.0-linux.bin"),
    ];
    let size = TerminalSize::new(80, 24).unwrap();
    for (agent, file) in captures {
        let stream = std::fs::read(dir(agent).join(file)).unwrap();
        if agent == "claude-code" {
            let query = b"\x1b]7501;?";
            assert!(
                stream.windows(query.len()).any(|w| w == query),
                "{file}: the capture no longer holds the query it proves"
            );
        }
        for chunk in [stream.len(), 1, 2, 3, 7, 64] {
            let mut pane = PaneScreen::new(size, agent, Arc::new(Sequence::new(1)));
            let mut out = Vec::new();
            let reports = reports_of(agent);
            for part in stream.chunks(chunk) {
                read(&mut pane, &reports, part, HostTime(1), &mut out);
            }
            assert!(out.is_empty(), "{file} in {chunk}-byte chunks: {out:?}");
            let state = applied(AgentState::discovered(HostTime(0)), &out);
            assert_eq!(state.activity(), Activity::Unknown, "{file}");

            // The same bytes from a pane the observer found the agent in.
            let producer = FakeProducer::new();
            let generation = producer.attach(1);
            producer.found(1, generation, agent, 7).unwrap();
            let mut scanner = OscScanner::new();
            let mut seq = 0;
            for part in stream.chunks(chunk) {
                for signal in scanner.feed(part) {
                    if let OscSignal::Status(report) = signal {
                        seq += 1;
                        producer
                            .status_report(1, generation, 7, &report, seq)
                            .unwrap();
                    }
                }
            }
            assert_eq!(seq, 0, "{file}: no status report");
            let rows = producer.hub.snapshot().rows;
            assert_eq!(rows[0].status, status(agent), "{file}");
        }
    }
}

/// What Codex 0.180.0 wrote on Windows 11 through short prompts (#1049),
/// `prompts-0.180.0-windows.bin`: an answer, a command its automatic review
/// refused, and a task interrupted with Escape. Each turn is reported with
/// OSC 7501 of the root record: working, then done and idle, and an
/// interrupted turn goes from working straight to idle. Read whole and in
/// every split it gives the same reports, and a run the observer found
/// follows them.
#[test]
fn codex_reports_each_turn_with_osc_7501() {
    let stream = std::fs::read(dir("codex").join("prompts-0.180.0-windows.bin")).unwrap();
    let want = [
        StatusState::Idle,
        StatusState::Working,
        StatusState::Done,
        StatusState::Idle,
        StatusState::Working,
        StatusState::Done,
        StatusState::Idle,
        StatusState::Working,
        StatusState::Idle,
        StatusState::Clear,
    ];
    for chunk in [stream.len(), 1, 2, 3, 7, 64] {
        let mut scanner = OscScanner::new();
        let mut reports = Vec::new();
        for part in stream.chunks(chunk) {
            for signal in scanner.feed(part) {
                if let OscSignal::Status(report) = signal {
                    reports.push(report);
                }
            }
        }
        let states: Vec<_> = reports.iter().map(|r| r.state).collect();
        assert_eq!(states, want, "{chunk}-byte chunks");
        // Every one but the release names Codex and no child record.
        for report in &reports[..reports.len() - 1] {
            assert_eq!(report.app.as_deref(), Some("codex"), "{report:?}");
            assert_eq!(report.id, None, "{report:?}");
        }

        // An observed run follows them: working while a turn runs.
        let producer = FakeProducer::new();
        let generation = producer.attach(1);
        producer.found(1, generation, "codex", 7).unwrap();
        let mut seen = Vec::new();
        for (seq, report) in (1..).zip(&reports) {
            producer
                .status_report(1, generation, 7, report, seq)
                .unwrap();
            seen.push(producer.hub.snapshot().rows[0].status.activity);
        }
        assert_eq!(seen[1], Activity::Working, "{seen:?}");
        assert_eq!(seen[7], Activity::Working, "{seen:?}");
        assert_ne!(
            seen[8],
            Activity::Working,
            "an interrupted turn ends: {seen:?}"
        );
    }
}
