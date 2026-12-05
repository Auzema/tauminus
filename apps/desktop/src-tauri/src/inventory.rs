// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The commands of a saved host's session inventory (spec 6.1, ADR 0044).
//! `inventory_scan` runs one scan on a no-prompt lease pinned to the host's
//! login and answers with what the inventory holds afterwards, a failure
//! included: the last sessions stay and the cause comes with them.
//! `inventory_sessions_get` reads the same view without asking the host.
//! (`inventory_get` is the preflight inventory of shells and tools.)

use std::collections::BTreeMap;
use std::sync::Arc;

use serde::Serialize;
use specta::Type;
use tauminus_app::inventory::{
    Inventory, InventoryError, PlacementInput, PlacementSource, Reason, ScanLease, Snapshot,
};
use tauminus_app::ports::{BoxFuture, ProjectStore};
use tauminus_app::preflight::Reason as LeaseReason;
use tauminus_domain::{HostId, HostRef, Placement, RuntimeKind};
use tauri::State;

use crate::ipc::{CommandError, ErrorCode};

pub(crate) struct InventoryState {
    pub(crate) inventory: Option<Arc<Inventory>>,
    pub(crate) access: Option<Arc<tauminus_app::SshHosts>>,
}

/// Reads the project list for the Unassigned count and nothing else.
pub(crate) struct ProjectPlacements(pub(crate) Arc<dyn ProjectStore>);

impl PlacementSource for ProjectPlacements {
    fn load(&self) -> BoxFuture<'_, Result<PlacementInput, String>> {
        Box::pin(async move {
            let projects = self.0.load().await.map_err(|error| error.to_string())?;
            // Mappings the user confirmed arrive with Assign session (M4-07).
            Ok(PlacementInput {
                projects,
                confirmed: BTreeMap::new(),
            })
        })
    }
}

impl InventoryState {
    fn ready(&self) -> Result<(&Arc<Inventory>, &Arc<tauminus_app::SshHosts>), CommandError> {
        match (&self.inventory, &self.access) {
            (Some(inventory), Some(access)) => Ok((inventory, access)),
            _ => Err(CommandError::new(
                ErrorCode::StoreFailed,
                "the session inventory is unavailable",
            )),
        }
    }
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionInventoryView {
    /// A scan of this host is running now.
    scanning: bool,
    /// When the last good scan ended.
    scanned_ms: Option<f64>,
    runtimes: Vec<RuntimeView>,
    sessions: Vec<SessionView>,
    /// Lines of the last scan that could not be read and were left out.
    skipped: u32,
    /// Sessions that no project takes; `None` when projects could not be read.
    unassigned: Option<u32>,
    /// Sessions the last scan listed for the first time.
    new: u32,
    /// Why the last scan failed. The sessions above are from the scan before.
    failure: Option<FailureView>,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct RuntimeView {
    /// `tmux` or `herdr`.
    kind: String,
    /// `running`, `notRunning` or `absent`.
    state: String,
    version: Option<String>,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct SessionView {
    runtime: String,
    /// Opaque: compared for equality, shown only in Session info.
    instance: String,
    id: String,
    /// The creation second the runtime reported, kept beside the key and sent
    /// back with an attach, a rename and an end.
    witness: f64,
    name: String,
    attached: u32,
    windows: Vec<WindowView>,
    pane_directories: Vec<PaneDirectoryView>,
    /// Where the project list puts the session (spec 6.2, 6.3).
    placement: PlacementView,
}

/// A project that takes the session, or why none does. The tree shows the
/// first as a proposed row under the project and the second in the host's
/// Unassigned group.
#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase", tag = "kind")]
enum PlacementView {
    #[serde(rename_all = "camelCase")]
    Project {
        /// The project's id on the session's host.
        project_id: String,
        /// A mapping the user confirmed, or a match the app suggests.
        confirmed: bool,
    },
    Unassigned {
        /// The words the group shows: from a fixed set, with a window number.
        reason: String,
    },
}

/// What a session with no placement says: the projects could not be read, so
/// no project is guessed.
const PROJECTS_UNREADABLE: &str = "The projects could not be read, so the session is not placed";

fn placement_view(placement: Option<&Placement>) -> PlacementView {
    match placement {
        Some(Placement::Project { id, confirmed }) => PlacementView::Project {
            project_id: id.as_str().to_owned(),
            confirmed: *confirmed,
        },
        Some(Placement::Unassigned { reason }) => PlacementView::Unassigned {
            reason: reason.to_string(),
        },
        None => PlacementView::Unassigned {
            reason: PROJECTS_UNREADABLE.to_owned(),
        },
    }
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct PaneDirectoryView {
    id: String,
    start_dir: Option<String>,
    current_dir: Option<String>,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct WindowView {
    index: u32,
    /// The runtime's stable window id. Null when unknown. Never the index.
    id: Option<u32>,
    name: String,
    panes: u32,
    start_dir: Option<String>,
    current_dir: Option<String>,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct FailureView {
    /// A fixed message from the closed set of reasons.
    message: String,
    at_ms: f64,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "Unix milliseconds fit JavaScript Date's numeric representation"
)]
fn timestamp(value: i64) -> f64 {
    value as f64
}

fn view(snapshot: Snapshot, new: u32) -> SessionInventoryView {
    let Snapshot {
        scanning,
        sessions,
        unassigned,
        placements,
    } = snapshot;
    SessionInventoryView {
        scanning,
        scanned_ms: sessions.scanned_ms.map(timestamp),
        runtimes: sessions
            .runtimes
            .iter()
            .map(|r| RuntimeView {
                kind: match r.kind {
                    RuntimeKind::Tmux => "tmux",
                    RuntimeKind::Herdr => "herdr",
                    RuntimeKind::Plain => "plain",
                }
                .to_owned(),
                state: match r.state {
                    tauminus_app::inventory::RuntimeState::Running => "running",
                    tauminus_app::inventory::RuntimeState::NotRunning => "notRunning",
                    tauminus_app::inventory::RuntimeState::Absent => "absent",
                }
                .to_owned(),
                version: r.version.clone(),
            })
            .collect(),
        sessions: sessions
            .sessions
            .iter()
            .enumerate()
            .map(|(at, record)| SessionView {
                runtime: match record.session.key.kind() {
                    RuntimeKind::Herdr => "herdr",
                    _ => "tmux",
                }
                .to_owned(),
                instance: record.session.key.instance.to_string(),
                id: record.session.key.runtime_id.to_string(),
                witness: crate::runtime_sessions::witness_f64(record.witness),
                name: record.session.name.clone(),
                attached: record.attached,
                windows: record
                    .session
                    .windows
                    .iter()
                    .map(|w| WindowView {
                        index: w.index,
                        id: w.id,
                        name: w.name.clone(),
                        panes: u32::try_from(
                            record.panes.iter().filter(|p| p.window == w.index).count(),
                        )
                        .unwrap_or(u32::MAX),
                        start_dir: w.start_dir.clone(),
                        current_dir: w.current_dir.clone(),
                    })
                    .collect(),
                pane_directories: record
                    .panes
                    .iter()
                    .map(|pane| PaneDirectoryView {
                        id: pane.id.clone(),
                        start_dir: pane.start_dir.clone(),
                        current_dir: pane.current_dir.clone(),
                    })
                    .collect(),
                placement: placement_view(placements.as_ref().and_then(|all| all.get(at))),
            })
            .collect(),
        skipped: sessions.skipped,
        unassigned,
        new,
        failure: sessions.failure.map(|f| FailureView {
            message: f.reason.message().to_owned(),
            at_ms: timestamp(f.at_ms),
        }),
    }
}

fn host(id: &str) -> Result<HostRef, CommandError> {
    HostId::parse(id)
        .map(HostRef::Saved)
        .map_err(|e| CommandError::new(ErrorCode::InvalidArgument, e.to_string()))
}

fn now() -> i64 {
    use tauminus_app::ports::Clock;
    i64::try_from(tauminus_app::ports::SystemClock.unix_ms()).unwrap_or(i64::MAX)
}

#[expect(clippy::needless_pass_by_value, reason = "passed to map_err")]
fn error(error: InventoryError) -> CommandError {
    match error {
        InventoryError::Busy => CommandError::new(ErrorCode::Busy, error.to_string()),
        InventoryError::HostChanged => CommandError::new(ErrorCode::Cancelled, error.to_string()),
        InventoryError::Store(_) => CommandError::new(ErrorCode::StoreFailed, error.to_string()),
    }
}

/// What a lease that could not be taken means for the scan.
fn lease_reason(reason: LeaseReason) -> Reason {
    match reason {
        LeaseReason::NotConnected => Reason::NotConnected,
        LeaseReason::ConnectFailed => Reason::ConnectFailed,
        LeaseReason::LeaseTimeout | LeaseReason::Timeout => Reason::TimedOut,
        _ => Reason::Unreachable,
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn inventory_sessions_get(
    state: State<'_, InventoryState>,
    host_id: String,
) -> Result<SessionInventoryView, CommandError> {
    let (inventory, _) = state.ready()?;
    inventory
        .get(&host(&host_id)?)
        .await
        .map(|snapshot| view(snapshot, 0))
        .map_err(error)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn inventory_scan(
    state: State<'_, InventoryState>,
    host_id: String,
) -> Result<SessionInventoryView, CommandError> {
    let (inventory, access) = state.ready()?;
    let host = host(&host_id)?;
    // One scan per host. The claim covers the lease too, so the tree shows
    // Scanning sessions while the connection is being taken.
    let flight = inventory.begin(&host).map_err(error)?;
    let outcome = match access.preflight_lease(&host).await {
        Ok(lease) => {
            flight
                .scan(
                    ScanLease {
                        exec: &lease,
                        family: lease.family,
                        binding: Some(lease.binding.clone()),
                    },
                    now(),
                )
                .await
        }
        Err(failure) => {
            // The binding of the login this very attempt resolved; none when it did not.
            let attempted = failure
                .binding
                .map(Some)
                .ok_or_else(|| failure.reason.message().to_owned());
            flight
                .failed(lease_reason(failure.reason), attempted, now())
                .await
        }
    }
    .map_err(error)?;
    let mut snapshot = inventory.get(&host).await.map_err(error)?;
    // A failure with no row to file it under (the login did not resolve) is
    // in the outcome only.
    if snapshot.sessions.failure.is_none() {
        snapshot.sessions.failure = outcome.sessions.failure;
    }
    Ok(view(snapshot, outcome.new))
}

#[cfg(test)]
mod tests;
