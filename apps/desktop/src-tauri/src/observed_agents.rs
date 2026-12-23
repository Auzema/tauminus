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
//! # Commands (#1047)
//!
//! The view subscribes with [`observed_agents_watch`] before it loads
//! [`observed_agents_snapshot`], as the stream contract requires, and ends
//! the subscription with [`observed_agents_release`]; a reload ends them
//! all. Each wake of the stream sends what is waiting as one event: nothing
//! polls, and an idle hub sends nothing. [`observed_agents_capability`] and
//! [`observed_agents_detector`] say why a host or pane is not observed,
//! outside any row.
//!
//! The composition root decides the hub's mode once ([`OBSERVER_MODE`]).
//! With [`ObserverMode::Passive`], [`start_observer`] starts the producer
//! on this machine's probe (#1045, #1046): local panes are claimed as they
//! attach and fed to its task. With [`ObserverMode::Legacy`] every pane
//! keeps the foreground path, every snapshot is empty and no change is ever
//! sent.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use specta::Type;
use tauminus_app::SessionManager;
use tauminus_app::observer::driver::Driver;
use tauminus_app::observer::feed::Feed;
use tauminus_app::observer::{
    ChangeKind, DetectorClaim, Observation, ObservationChange, ObservationHub, ObservationId,
    ObservationSnapshot, ObservationStream, Observations, ObserverMode, PaneBadge, STREAM_CAPACITY,
    StreamItem,
};
use tauminus_app::ports::{ForegroundProbe, ObserverCapability, UnsupportedReason};
use tauminus_domain::HostRef;
use tauminus_domain::agent_status::{Activity, InputKind, TurnResult};
use tauri::State;
use tauri::ipc::Channel;

use crate::agents::{ActivityView, EvidenceSourceView, InputKindView, TurnResultView};
use crate::ipc::{CommandError, ErrorCode, SessionHandle};

/// The observer's composition switch (ADR 0051): a constant, never a
/// setting. Passive since the producer was measured on real panes on
/// Windows and Linux (#1050, #1051). A host whose probe is unsupported, as
/// macOS still is (#1052), claims its panes for the legacy path.
pub(crate) const OBSERVER_MODE: ObserverMode = ObserverMode::Passive;

/// Starts the producer on this machine's probe when the switch is on:
/// local sessions attached from now on are claimed and observed. With it
/// off, nothing starts and no session is claimed.
pub(crate) fn start_observer(sessions: &SessionManager, hub: &Arc<ObservationHub>) {
    if OBSERVER_MODE == ObserverMode::Passive {
        tauri::async_runtime::spawn(producer(sessions, hub, tauminus_pty::local_probe()));
    }
}

/// Registers the local backend with `probe`'s capability and sets the feed
/// on `sessions`; the task to run is returned. A platform with no adapter
/// registers as unsupported, so its panes keep the foreground path.
fn producer(
    sessions: &SessionManager,
    hub: &Arc<ObservationHub>,
    probe: Arc<dyn ForegroundProbe>,
) -> impl Future<Output = ()> + Send + 'static {
    hub.register_backend(HostRef::Local, probe.capability());
    let (feed, queues) = Feed::new(Arc::clone(hub));
    sessions.set_observer_feed(Arc::new(feed));
    Driver::new(Arc::clone(hub), probe, queues).run()
}

/// Subscriptions the view may hold at once: one store per window, and
/// room for a reload racing the release of the old one.
const MAX_STREAMS: usize = 8;

/// Changes one event carries at most, so one wake sends a bounded message.
const MAX_BATCH: usize = STREAM_CAPACITY;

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
    /// The pane's badge is now `cliId`; `null` removes it.
    #[serde(rename_all = "camelCase")]
    Badge {
        #[specta(type = u32)]
        seq: u64,
        session_id: SessionHandle,
        cli_id: Option<String>,
    },
}

/// A product recognized in a pane whose adapter is not verified: a name for
/// the pane's badge, never a run. It has no observation id, activity or
/// grant.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ObservedBadgeView {
    session_id: SessionHandle,
    cli_id: String,
}

/// Every observed run and badge, and the number of the last change
/// included. Subscribe first, then load this; drop changes at or below the
/// watermark, apply the next, and load a new snapshot on a gap or a hole.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ObservedAgentSnapshotView {
    #[specta(type = u32)]
    watermark: u64,
    rows: Vec<ObservedAgentView>,
    badges: Vec<ObservedBadgeView>,
}

/// What one wake of a subscription sends.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum ObservedAgentEventView {
    /// Numbered changes, in order.
    Changes {
        changes: Vec<ObservedAgentChangeView>,
    },
    /// Changes were lost: load a new snapshot.
    Gap,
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
            source: status.source.map(Into::into),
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
            ChangeKind::Badge { session, cli } => Self::Badge {
                seq: change.seq,
                session_id: SessionHandle::try_from(*session)?,
                cli_id: cli.as_ref().map(|cli| cli.as_str().to_owned()),
            },
        })
    }
}

impl TryFrom<&PaneBadge> for ObservedBadgeView {
    type Error = CommandError;

    fn try_from(badge: &PaneBadge) -> Result<Self, Self::Error> {
        Ok(Self {
            session_id: SessionHandle::try_from(badge.session)?,
            cli_id: badge.cli.as_str().to_owned(),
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
            badges: snapshot
                .badges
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

/// The observations the view reads, and its subscriptions.
pub(crate) struct ObservedAgents {
    observations: Arc<dyn Observations>,
    streams: Mutex<Streams>,
}

#[derive(Default)]
struct Streams {
    next_id: u32,
    tasks: HashMap<u32, tauri::async_runtime::JoinHandle<()>>,
}

impl ObservedAgents {
    pub(crate) fn new(observations: Arc<dyn Observations>) -> Self {
        Self {
            observations,
            streams: Mutex::default(),
        }
    }

    /// Ends every subscription, as when the view reloads.
    pub(crate) fn clear_streams(&self) {
        for (_, task) in self
            .streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .tasks
            .drain()
        {
            task.abort();
        }
    }

    /// Starts forwarding a new subscription; returns its number.
    fn watch(
        &self,
        send: impl Fn(ObservedAgentEventView) -> bool + Send + 'static,
    ) -> Result<u32, CommandError> {
        let mut streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        streams.tasks.retain(|_, task| !task.inner().is_finished());
        if streams.tasks.len() >= MAX_STREAMS {
            return Err(CommandError::new(
                ErrorCode::LimitReached,
                "Too many observed agent subscriptions",
            ));
        }
        let id = streams.next_id;
        streams.next_id = id.checked_add(1).ok_or_else(|| {
            CommandError::new(ErrorCode::Internal, "Observed agent id space exhausted")
        })?;
        // Subscribed here, before the command returns, so a snapshot the
        // view takes next includes nothing this stream will not send.
        let stream = self.observations.subscribe();
        let task = tauri::async_runtime::spawn(forward(stream, send));
        streams.tasks.insert(id, task);
        Ok(id)
    }

    fn release(&self, subscription: u32) {
        if let Some(task) = self
            .streams
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .tasks
            .remove(&subscription)
        {
            task.abort();
        }
    }

    /// Subscriptions still forwarding, for tests of their cleanup.
    #[cfg(test)]
    pub(crate) fn live_streams(&self) -> usize {
        let mut streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        streams.tasks.retain(|_, task| !task.inner().is_finished());
        streams.tasks.len()
    }
}

/// The view reloaded: its subscriptions end with it.
pub(crate) fn page_reloaded<R: tauri::Runtime>(webview: &tauri::Webview<R>) {
    use tauri::Manager as _;
    webview.state::<ObservedAgents>().clear_streams();
}

/// Sends each wake's items until the view or the hub goes away.
async fn forward(
    mut stream: ObservationStream,
    send: impl Fn(ObservedAgentEventView) -> bool + Send + 'static,
) {
    while let Some(first) = stream.next().await {
        for event in events(first, &mut stream) {
            if !send(event) {
                return;
            }
        }
    }
}

/// `first` and the items waiting behind it, at most [`MAX_BATCH`], as
/// events: runs of changes, and a gap where changes were lost. A change the
/// wire cannot carry is a gap too, so the view loads a snapshot rather than
/// skip it.
fn events(first: StreamItem, stream: &mut ObservationStream) -> Vec<ObservedAgentEventView> {
    let mut events = Vec::new();
    let mut changes = Vec::new();
    let mut item = Some(first);
    let mut taken = 0;
    while let Some(next) = item {
        let change = match next {
            StreamItem::Change(change) => ObservedAgentChangeView::try_from(&change).ok(),
            StreamItem::Gap => None,
        };
        if let Some(change) = change {
            changes.push(change);
        } else {
            if !changes.is_empty() {
                events.push(ObservedAgentEventView::Changes {
                    changes: std::mem::take(&mut changes),
                });
            }
            events.push(ObservedAgentEventView::Gap);
        }
        taken += 1;
        item = if taken < MAX_BATCH {
            stream.try_next()
        } else {
            None
        };
    }
    if !changes.is_empty() {
        events.push(ObservedAgentEventView::Changes { changes });
    }
    events
}

/// Subscribes the view to observed runs and badges; returns the
/// subscription's number for [`observed_agents_release`]. Load
/// [`observed_agents_snapshot`] after this returns.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn observed_agents_watch(
    observed: State<'_, ObservedAgents>,
    on_event: Channel<ObservedAgentEventView>,
) -> Result<u32, CommandError> {
    observed.watch(move |event| on_event.send(event).is_ok())
}

/// Every observed run and badge, and the watermark.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn observed_agents_snapshot(
    observed: State<'_, ObservedAgents>,
) -> Result<ObservedAgentSnapshotView, CommandError> {
    (&observed.observations.snapshot()).try_into()
}

/// Ends a subscription; an unknown number is no error.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn observed_agents_release(observed: State<'_, ObservedAgents>, subscription: u32) {
    observed.release(subscription);
}

/// Whether runs on a host can be observed; `null` is This computer.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn observed_agents_capability(
    observed: State<'_, ObservedAgents>,
    host: Option<String>,
) -> Result<ObserverCapabilityView, CommandError> {
    let host = crate::agents::host_ref(host.as_deref())?;
    Ok(observed.observations.capability(&host).into())
}

/// Which detector owns a pane; `null` before its session attaches or after
/// it ends.
#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn observed_agents_detector(
    observed: State<'_, ObservedAgents>,
    session: SessionHandle,
) -> Option<PaneDetectorView> {
    observed
        .observations
        .detector(session.into())
        .map(Into::into)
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

#[cfg(test)]
mod tests;
