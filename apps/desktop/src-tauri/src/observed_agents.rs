// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Desktop-local wire types for agent runs the passive observer found in
//! ordinary terminals (ADR 0051, issue #1044).
//!
//! These views are the whole of what an observed run may tell the webview:
//! the fields of [`OBSERVED_AGENT_FIELDS`] and nothing else. No process id,
//! path, argument, environment, transcript or message text has a field
//! here or in the app-level row they are made from. They are desktop-local:
//! never synced, never sent to a paired phone, never stored.
//!
//! An `observationId` is opaque and is not an `AgentKeyView`: it reaches no
//! managed action, control or grant.
//!
//! Numbers are JavaScript numbers. Sequence numbers, generations and
//! revisions count from 1 and stay far below 2^53 in any real process.
//!
//! No command carries them yet: #1047 adds the commands and the store, and
//! the bindings export them now so the fixtures and the store share one
//! type.

use serde::Serialize;
use specta::Type;
use tauminus_app::observer::{
    ChangeKind, DetectorClaim, Observation, ObservationChange, ObservationId, ObservationSnapshot,
};
use tauminus_app::ports::{ObserverCapability, UnsupportedReason};
use tauminus_domain::agent_status::{Activity, InputKind, Source, TurnResult};

use crate::agents::{ActivityView, EvidenceSourceView, InputKindView, TurnResultView};
use crate::ipc::{CommandError, SessionHandle};

/// Every key an [`ObservedAgentView`] serializes, and the only ones it may.
#[cfg(test)]
pub(crate) const OBSERVED_AGENT_FIELDS: [&str; 10] = [
    "observationId",
    "sessionId",
    "generation",
    "cliId",
    "activity",
    "inputKind",
    "result",
    "source",
    "stale",
    "revision",
];

/// One agent run found in an ordinary terminal pane. It supports focus and
/// the explanation of its source only.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ObservedAgentView {
    /// Opaque; stays the same while the same process runs in the pane.
    observation_id: String,
    /// The pane's session: the target of a focus.
    session_id: SessionHandle,
    /// The observer's epoch for the pane binding.
    #[specta(type = u32)]
    generation: u64,
    /// The product catalog's id for the CLI.
    cli_id: String,
    activity: ActivityView,
    input_kind: Option<InputKindView>,
    /// How the last turn ended; `null` is not known, never success.
    result: Option<TurnResultView>,
    /// The source of the latest evidence for the activity.
    source: Option<EvidenceSourceView>,
    /// Kept through a transient failure or a disconnect; it may have ended.
    stale: bool,
    /// Counts this observation's upserts, from 1.
    #[specta(type = u32)]
    revision: u64,
}

/// One numbered change of the observed runs. Apply in order; see
/// [`ObservedAgentSnapshotView`].
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum ObservedAgentChangeView {
    Upsert {
        #[specta(type = u32)]
        seq: u64,
        row: ObservedAgentView,
    },
    #[serde(rename_all = "camelCase")]
    Removed {
        #[specta(type = u32)]
        seq: u64,
        observation_id: String,
    },
}

/// Every observed run, and the number of the last change included. Subscribe
/// first, then load this; drop changes at or below the watermark, apply the
/// next, and load a new snapshot on a gap or a hole.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ObservedAgentSnapshotView {
    #[specta(type = u32)]
    watermark: u64,
    rows: Vec<ObservedAgentView>,
}

/// Whether a backend can observe runs; never part of a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "status", rename_all = "camelCase")]
pub(crate) enum ObserverCapabilityView {
    Supported,
    Unsupported { reason: UnsupportedReasonView },
}

/// Why a backend cannot observe runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum UnsupportedReasonView {
    /// The internal switch keeps the legacy foreground path.
    Disabled,
    /// No native adapter for this operating system yet.
    Platform,
    /// The shell's processes are outside this machine's process tree as
    /// the observer reads it: a remote host, a serial line, a WSL shell.
    Remote,
}

/// Which detector owns a pane, decided once in the backend's attach path.
/// `observer`: the view starts no foreground watch. `legacy`: the view keeps
/// today's behaviour. `managed`: the managed agent path marks the pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "detector", rename_all = "camelCase")]
pub(crate) enum PaneDetectorView {
    Observer,
    Legacy { reason: UnsupportedReasonView },
    Managed,
}

fn observation_id(id: ObservationId) -> String {
    format!("o{}", id.get())
}

impl TryFrom<&Observation> for ObservedAgentView {
    type Error = CommandError;

    fn try_from(row: &Observation) -> Result<Self, Self::Error> {
        let status = &row.status;
        Ok(Self {
            observation_id: observation_id(row.id),
            session_id: SessionHandle::try_from(row.session)?,
            generation: row.generation.get(),
            cli_id: status.cli.as_str().to_owned(),
            activity: activity(status.activity),
            input_kind: status.input_kind.map(input_kind),
            result: status.result.map(turn_result),
            source: status.source.map(source),
            stale: status.stale,
            revision: row.revision,
        })
    }
}

impl TryFrom<&ObservationChange> for ObservedAgentChangeView {
    type Error = CommandError;

    fn try_from(change: &ObservationChange) -> Result<Self, Self::Error> {
        Ok(match &change.kind {
            ChangeKind::Upsert(row) => Self::Upsert {
                seq: change.seq,
                row: row.try_into()?,
            },
            ChangeKind::Removed(id) => Self::Removed {
                seq: change.seq,
                observation_id: observation_id(*id),
            },
        })
    }
}

impl TryFrom<&ObservationSnapshot> for ObservedAgentSnapshotView {
    type Error = CommandError;

    fn try_from(snapshot: &ObservationSnapshot) -> Result<Self, Self::Error> {
        Ok(Self {
            watermark: snapshot.watermark,
            rows: snapshot
                .rows
                .iter()
                .map(TryInto::try_into)
                .collect::<Result<_, _>>()?,
        })
    }
}

impl From<UnsupportedReason> for UnsupportedReasonView {
    fn from(reason: UnsupportedReason) -> Self {
        match reason {
            UnsupportedReason::Disabled => Self::Disabled,
            UnsupportedReason::Platform => Self::Platform,
            UnsupportedReason::Remote => Self::Remote,
        }
    }
}

impl From<ObserverCapability> for ObserverCapabilityView {
    fn from(capability: ObserverCapability) -> Self {
        match capability {
            ObserverCapability::Supported => Self::Supported,
            ObserverCapability::Unsupported(reason) => Self::Unsupported {
                reason: reason.into(),
            },
        }
    }
}

impl From<DetectorClaim> for PaneDetectorView {
    fn from(claim: DetectorClaim) -> Self {
        match claim {
            DetectorClaim::Observer { .. } => Self::Observer,
            DetectorClaim::Legacy(reason) => Self::Legacy {
                reason: reason.into(),
            },
            DetectorClaim::Managed => Self::Managed,
        }
    }
}

const fn activity(activity: Activity) -> ActivityView {
    match activity {
        Activity::Starting => ActivityView::Starting,
        Activity::Working => ActivityView::Working,
        Activity::NeedsInput => ActivityView::NeedsInput,
        Activity::Idle => ActivityView::Idle,
        Activity::Unknown => ActivityView::Unknown,
    }
}

const fn input_kind(kind: InputKind) -> InputKindView {
    match kind {
        InputKind::Permission => InputKindView::Permission,
        InputKind::Question => InputKindView::Question,
        InputKind::SignIn => InputKindView::SignIn,
    }
}

const fn turn_result(result: TurnResult) -> TurnResultView {
    match result {
        TurnResult::Completed => TurnResultView::Completed,
        TurnResult::Failed => TurnResultView::Failed,
        TurnResult::Cancelled => TurnResultView::Cancelled,
        TurnResult::Interrupted => TurnResultView::Interrupted,
        TurnResult::Unconfirmed => TurnResultView::Unconfirmed,
    }
}

const fn source(source: Source) -> EvidenceSourceView {
    match source {
        Source::Hook => EvidenceSourceView::Hook,
        Source::Osc7501 => EvidenceSourceView::Osc7501,
        Source::Screen => EvidenceSourceView::Screen,
        Source::Weak => EvidenceSourceView::Weak,
        Source::Process => EvidenceSourceView::Process,
    }
}

#[cfg(test)]
mod tests;
