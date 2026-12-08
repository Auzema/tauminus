// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::EvidenceSourceView;
use serde::Serialize;
use specta::Type;
use tauminus_app::{agents::AgentRow, ports::RuleRef};
use tauminus_domain::agent_status::{
    Evidence, ExitCause, HookReport, InputKind, Outcome, ProcessReport, ScreenReport, Source,
};
use tauminus_domain::osc_status::StatusState;

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentEvidenceView {
    source: EvidenceSourceView,
    observed_ms: f64,
    text: String,
    rule: Option<String>,
    version: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentExplanationView {
    confirmed: AgentEvidenceView,
    disagreement: Option<AgentEvidenceView>,
    cause: Option<String>,
}

impl From<Source> for EvidenceSourceView {
    fn from(source: Source) -> Self {
        match source {
            Source::Hook => Self::Hook,
            Source::Osc7501 => Self::Osc7501,
            Source::Screen => Self::Screen,
            Source::Weak => Self::Weak,
            Source::Process => Self::Process,
        }
    }
}

fn input(kind: Option<InputKind>) -> &'static str {
    match kind {
        None => "Needs input",
        Some(InputKind::Permission) => "Needs input (permission)",
        Some(InputKind::Question) => "Needs input (question)",
        Some(InputKind::SignIn) => "Needs input (sign-in)",
    }
}

fn cause_text(cause: ExitCause) -> String {
    match cause {
        ExitCause::ClosedByUser => "Closed by the user".into(),
        ExitCause::Exited { code } => format!("Process exited with status {code}"),
        ExitCause::Signal { signal } => format!("Process ended by signal {signal}"),
        ExitCause::Unknown => "Process ended without a reported exit status".into(),
    }
}

fn describe(report: Evidence) -> String {
    match report {
        Evidence::Hook(_, HookReport::Idle)
        | Evidence::Osc7501(_, StatusState::Idle)
        | Evidence::Screen(_, ScreenReport::Idle) => "Idle",
        Evidence::Hook(_, HookReport::Working)
        | Evidence::Osc7501(_, StatusState::Working)
        | Evidence::Screen(_, ScreenReport::Working) => "Working",
        Evidence::Hook(_, HookReport::NeedsInput(kind))
        | Evidence::Osc7501(_, StatusState::Blocked(kind))
        | Evidence::Screen(_, ScreenReport::NeedsInput(kind)) => input(kind),
        Evidence::Hook(_, HookReport::TurnEnded(Outcome::Completed))
        | Evidence::Osc7501(_, StatusState::Done) => "Turn completed",
        Evidence::Hook(_, HookReport::TurnEnded(Outcome::Failed))
        | Evidence::Osc7501(_, StatusState::Error) => "Turn failed",
        Evidence::Hook(_, HookReport::Cancelled) => "Turn cancelled by the user",
        Evidence::Hook(_, HookReport::SessionEnded) => "Session ended",
        Evidence::Osc7501(_, StatusState::Clear) => "Status withdrawn",
        Evidence::Screen(_, ScreenReport::TurnEnded) => "Turn ended",
        Evidence::Weak(_) => "Terminal bell or notification",
        Evidence::Process(_, ProcessReport::Running) => "Process is running",
        Evidence::Process(_, ProcessReport::Exited(cause)) => return cause_text(cause),
    }
    .into()
}

impl AgentEvidenceView {
    fn new(report: Evidence, rule: Option<&RuleRef>) -> Self {
        #[expect(
            clippy::cast_precision_loss,
            reason = "JavaScript dates use numeric milliseconds"
        )]
        let observed_ms = report.stamp().at.0 as f64;
        Self {
            source: report.source().into(),
            observed_ms,
            text: rule.map_or_else(|| describe(report), |r| r.evidence.clone()),
            rule: rule.map(|r| r.rule.clone()),
            version: rule.map(|r| r.version),
        }
    }
}

impl AgentExplanationView {
    pub(super) fn for_row(row: &AgentRow, confirmed_ms: f64) -> Option<Self> {
        if row.guard_held {
            // The broker's pending request supplies the visible permission status.
            // CLI evidence kept underneath it applies again after the request ends.
            return Some(Self {
                confirmed: AgentEvidenceView {
                    source: EvidenceSourceView::Hook,
                    observed_ms: confirmed_ms,
                    text: "Agent hook is waiting for permission".into(),
                    rule: None,
                    version: None,
                },
                disagreement: None,
                cause: row.state.exit_cause().map(cause_text),
            });
        }
        let confirmed = row.state.confirmed_evidence()?;
        let disagreement = row
            .state
            .disagreement()
            .map(|lower| AgentEvidenceView::new(lower, row.outranked_rule.as_ref()));
        Some(Self {
            confirmed: AgentEvidenceView::new(confirmed, row.confirmed_rule.as_ref()),
            disagreement,
            cause: row.state.exit_cause().map(cause_text),
        })
    }
}
