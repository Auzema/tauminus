// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a host has of the agent CLIs. A check starts by a click, runs over a link that is
//! already open and changes nothing on the host.

use std::sync::Arc;

use serde::Serialize;
use specta::Type;
use tauminus_app::SshHosts;
use tauminus_app::host_install::{HostInstalls, InstallLease, InstallLeases};
use tauminus_app::ports::{BoxFuture, HostExec};
use tauminus_domain::host_install::Refusal;
use tauminus_domain::{HostId, HostRef, OsFamily};
use tauri::State;

use crate::ipc::{CommandError, ErrorCode};

/// The use case, when the inventory and the saved hosts could be opened.
pub(crate) struct InstallState(pub(crate) Option<Arc<HostInstalls>>);

impl InstallState {
    fn ready(&self) -> Result<&Arc<HostInstalls>, CommandError> {
        self.0.as_ref().ok_or_else(|| {
            CommandError::new(ErrorCode::StoreFailed, "host inventory is unavailable")
        })
    }
}

/// Live links for the use case: This computer through its own adapter, a saved host through a
/// connection that is already open. Nothing here logs in or prompts.
pub(crate) struct Leases {
    pub(crate) saved: Arc<SshHosts>,
    pub(crate) local: Arc<dyn HostExec>,
}

impl InstallLeases for Leases {
    fn lease<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<InstallLease, Refusal>> {
        Box::pin(async move {
            match host {
                HostRef::Local => Ok(InstallLease {
                    exec: Arc::clone(&self.local),
                    family: if cfg!(windows) {
                        OsFamily::Windows
                    } else {
                        OsFamily::Posix
                    },
                    binding: None,
                }),
                HostRef::Saved(_) => {
                    let lease = self
                        .saved
                        .install_lease(host)
                        .await
                        .map_err(|_| Refusal::NoLiveLink)?;
                    Ok(InstallLease {
                        family: lease.family,
                        binding: Some(lease.binding.clone()),
                        exec: Arc::new(lease),
                    })
                }
            }
        })
    }
}

pub(crate) fn host(id: Option<String>) -> Result<HostRef, CommandError> {
    id.map_or(Ok(HostRef::Local), |id| {
        HostId::parse(&id)
            .map(HostRef::Saved)
            .map_err(|e| CommandError::new(ErrorCode::InvalidArgument, e.to_string()))
    })
}

fn refused_error(refusal: Refusal) -> CommandError {
    let code = match refusal {
        Refusal::InProgress => ErrorCode::Busy,
        Refusal::NoLiveLink => ErrorCode::ConnectFailed,
        Refusal::HostChanged | Refusal::ProbeFailed => ErrorCode::NotAllowed,
    };
    CommandError::new(code, refusal.message())
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum DependencyStatusView {
    NotChecked,
    NotInstalled,
    Installed,
    UpToDate,
    UpdateAvailable,
    Unsupported,
    CheckFailed,
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HostDependencyView {
    id: String,
    status: DependencyStatusView,
    version: Option<String>,
    available_version: Option<String>,
    source: Option<String>,
    reason: Option<String>,
    instructions: Option<String>,
    checked_ms: Option<f64>,
}
#[derive(Serialize, Type)]
pub(crate) struct HostDependenciesView {
    rows: Vec<HostDependencyView>,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "Unix milliseconds fit JavaScript Date's numeric representation"
)]
fn dependency_view(inventory: &tauminus_domain::preflight::HostInventory) -> HostDependenciesView {
    use tauminus_app::host_install::dependencies::{DependencyStatus as S, dependencies};
    HostDependenciesView {
        rows: dependencies(inventory)
            .into_iter()
            .map(|row| HostDependencyView {
                id: row.id.to_owned(),
                status: match row.status {
                    S::NotChecked => DependencyStatusView::NotChecked,
                    S::NotInstalled => DependencyStatusView::NotInstalled,
                    S::Installed => DependencyStatusView::Installed,
                    S::UpToDate => DependencyStatusView::UpToDate,
                    S::UpdateAvailable => DependencyStatusView::UpdateAvailable,
                    S::Unsupported => DependencyStatusView::Unsupported,
                    S::CheckFailed => DependencyStatusView::CheckFailed,
                },
                version: row.version,
                available_version: row.available_version,
                source: row.source,
                reason: row.reason,
                instructions: row.instructions,
                checked_ms: row
                    .checked_ms
                    .and_then(|t| u64::try_from(t).ok())
                    .map(|t| t as f64),
            })
            .collect(),
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn host_dependencies_get(
    state: State<'_, InstallState>,
    host_id: Option<String>,
) -> Result<HostDependenciesView, CommandError> {
    let host = host(host_id)?;
    let inventory = state
        .ready()?
        .dependency_inventory(&host)
        .await
        .map_err(|err| CommandError::new(ErrorCode::StoreFailed, err.to_string()))?;
    Ok(dependency_view(&inventory))
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn host_dependencies_check(
    state: State<'_, InstallState>,
    host_id: Option<String>,
) -> Result<HostDependenciesView, CommandError> {
    let host = host(host_id)?;
    let inventory = state
        .ready()?
        .check_dependencies(&host)
        .await
        .map_err(refused_error)?;
    Ok(dependency_view(&inventory))
}
