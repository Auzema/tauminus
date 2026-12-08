// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The M5 demo's screen-only turn, including the quiet interval between reports.

use std::sync::Arc;
use std::time::Duration;

use tauminus_agents::RuleBook;
use tauminus_agents::pane::{PaneScreen, Sequence};
use tauminus_app::ports::PaneSignal;
use tauminus_domain::agent_status::{Activity, AgentState, HostTime, Source, TurnResult};
use tauminus_domain::{HostRef, TerminalSize};
use tokio::time::Instant;

#[tokio::test(start_paused = true)]
async fn a_quiet_screen_keeps_working_and_a_screen_only_finish_is_unconfirmed() {
    let rules = RuleBook::built_in()
        .rules_for(&HostRef::Local, "codex")
        .unwrap();
    let mut pane = PaneScreen::new(
        TerminalSize::new(80, 24).unwrap(),
        "codex",
        Arc::new(Sequence::new(1)),
    );
    let mut signals = Vec::new();
    let mut state = AgentState::launched(HostTime(0));
    for (bytes, time, activity, result) in [
        (
            b"* Working (esc to interrupt)".as_slice(),
            0,
            Activity::Working,
            None,
        ),
        (
            b"\x1b[2J\x1b[H? for shortcuts".as_slice(),
            600_000,
            Activity::Idle,
            Some(TurnResult::Unconfirmed),
        ),
    ] {
        pane.feed(bytes, HostTime(time), &mut signals);
        assert!(
            signals.is_empty(),
            "these screens must contain no status reports"
        );
        let Some(PaneSignal::Evidence { evidence, .. }) =
            pane.evaluate(Instant::now(), HostTime(time), Some(&rules))
        else {
            panic!("the visible Codex screen should match a built-in rule");
        };
        state = state.apply(evidence);
        assert_eq!((state.activity(), state.result()), (activity, result));
        assert_eq!(state.source(), Some(Source::Screen));
        if activity == Activity::Working {
            tokio::time::advance(Duration::from_secs(600)).await;
            let later = Instant::now();
            assert_eq!(
                (state.activity(), state.result()),
                (Activity::Working, None)
            );
            assert_eq!(pane.due(later), None);
            assert!(
                pane.evaluate(later, HostTime(600_000), Some(&rules))
                    .is_none()
            );
        }
    }
}
