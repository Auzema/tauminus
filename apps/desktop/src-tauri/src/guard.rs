// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The guard helper install over IPC (ADR 0045, ADR 0043): what a host has of
//! the helper and the install the user asks for.
//!
//! The commands are `guard_helper_status` and `guard_helper_install`.
//! `guard_helper_login` gives the login a host resolves to now, so a view
//! shows a status only under the login it was read for.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::guard_broker::{
    Action, Bundled, CheckedLogin, HelperInstaller, HelperSource, HelperStatus, InstallOffer,
    InstallOutcome, InstallRequest, MAX_HELPER_BYTES, Origin, Target, remove_command,
};
use tauminus_app::ports::{BoxFuture, HostAction, Transport};
use tauminus_domain::HostId;
use tauminus_domain::agent_journal::HELPER_VERSION;
use tauri::State;

use crate::ipc::{CommandError, ErrorCode};

/// The helper install, once the saved hosts and the state database are there.
pub(crate) struct GuardState(pub(crate) Option<Arc<Guard>>);

pub(crate) struct Guard {
    pub(crate) installer: Arc<HelperInstaller>,
}

impl GuardState {
    fn ready(&self) -> Result<&Arc<Guard>, CommandError> {
        self.0
            .as_ref()
            .ok_or_else(|| CommandError::new(ErrorCode::StoreFailed, "the guard is unavailable"))
    }
}

/// The folder of the resource directory the helper binaries are read from.
/// `tauri.conf.json` bundles the files of the folder of this name
/// (`bundle.resources`), and a test holds the two together.
pub(crate) const BUNDLE_DIR: &str = "guard-helper";

/// The name of the helper file for `target` in [`BUNDLE_DIR`], as
/// `cargo xtask guard-helper` names its output.
fn bundled_name(target: Target) -> String {
    format!("tauminus-guard-{}", target.triple())
}

/// The helper binaries of the app bundle: one file per target in `dir`, named
/// `tauminus-guard-<target triple>`, as `cargo xtask guard-helper` writes them.
/// A build that bundled none has none, and the helper status says so.
///
/// A file is read once, off the async workers. "No such file" is kept, since
/// it is a fact about the build; a read that failed is not, so a transient
/// error is not remembered until the next start.
pub(crate) struct BundledHelpers {
    dir: Option<PathBuf>,
    read: Mutex<HashMap<&'static str, Option<Bundled>>>,
}

/// What reading one bundled file came to.
enum Loaded {
    Found(Option<Bundled>),
    /// The folder or the file is not there: a fact about this build.
    Missing,
    /// An error that may not come again.
    Failed,
}

impl BundledHelpers {
    pub(crate) fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            read: Mutex::default(),
        }
    }

    fn load(dir: &std::path::Path, target: Target) -> Loaded {
        use std::io::Read as _;
        let file = match std::fs::File::open(dir.join(bundled_name(target))) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Loaded::Missing;
            }
            Err(_) => return Loaded::Failed,
        };
        // One byte past the cap tells a file that is too large.
        let mut bytes = Vec::new();
        match file
            .take(MAX_HELPER_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
        {
            Ok(_) => Loaded::Found(Bundled::new(HELPER_VERSION, bytes).ok()),
            Err(_) => Loaded::Failed,
        }
    }
}

impl HelperSource for BundledHelpers {
    fn helper(&self, target: Target) -> BoxFuture<'_, Option<Bundled>> {
        Box::pin(async move {
            let dir = self.dir.clone()?;
            if let Some(known) = self
                .read
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(target.triple())
            {
                return known.clone();
            }
            let loaded = tauri::async_runtime::spawn_blocking(move || Self::load(&dir, target))
                .await
                .unwrap_or(Loaded::Failed);
            let found = match loaded {
                Loaded::Found(found) => found,
                Loaded::Missing => None,
                Loaded::Failed => return None,
            };
            self.read
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(target.triple(), found.clone());
            found
        })
    }
}

// -- views --

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum GuardActionView {
    Install,
    Update,
}

impl From<Action> for GuardActionView {
    fn from(action: Action) -> Self {
        match action {
            Action::Install => Self::Install,
            Action::Update => Self::Update,
        }
    }
}

/// How an install step reaches the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum TransportView {
    /// A request on the SFTP channel.
    Sftp,
    /// A command on an SSH exec channel, which the account's login shell reads.
    Exec,
}

/// One action of an install on the host: how it gets there, the request or the
/// command with its path, and the case it runs in (`null`: it always runs).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HostActionView {
    transport: TransportView,
    action: String,
    when: Option<String>,
}

impl From<HostAction> for HostActionView {
    fn from(step: HostAction) -> Self {
        Self {
            transport: match step.transport {
                Transport::Sftp => TransportView::Sftp,
                Transport::Exec => TransportView::Exec,
            },
            action: step.action,
            when: step.when,
        }
    }
}

/// What the dialog of **Install helper** shows and confirms.
#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstallOfferView {
    version: String,
    sha256: String,
    size: u32,
    account: String,
    path: String,
    /// What the install does on the host, in the order it does it, as the
    /// backend builds it from the steps it runs.
    steps: Vec<HostActionView>,
    /// The read-only lookups, in summary.
    lookups: Vec<HostActionView>,
    /// The digest of this offer (host, version, bundled digest, size, account,
    /// path, folders and the steps). The install must carry it back and the
    /// backend recomputes it, so an install is bound to the offer the user was
    /// shown.
    digest: String,
    update: bool,
}

impl From<InstallOffer> for InstallOfferView {
    fn from(offer: InstallOffer) -> Self {
        Self {
            version: offer.version,
            sha256: offer.sha256,
            size: u32::try_from(offer.size).unwrap_or(u32::MAX),
            account: offer.account,
            path: offer.path,
            steps: offer.steps.into_iter().map(HostActionView::from).collect(),
            lookups: offer
                .lookups
                .into_iter()
                .map(HostActionView::from)
                .collect(),
            digest: offer.digest,
            update: offer.update,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(tag = "state", rename_all = "camelCase")]
pub(crate) enum HelperStateView {
    Installed {
        path: String,
        version: String,
    },
    /// The helper is not usable on the host: `reason` says why in words and
    /// `code` is a fixed id. `action` is what the user can do, and `offer` is the
    /// install that action confirms. `remove` is the step the user takes by
    /// hand when a file that fails its check is at the helper's path: the app
    /// never replaces it.
    Unavailable {
        code: String,
        reason: String,
        action: Option<GuardActionView>,
        offer: Option<Box<InstallOfferView>>,
        remove: Option<RemoveStepView>,
    },
}

/// The manual step that clears the helper's path: the login it applies to
/// as `user@host:port` with the jump hosts it goes through, the file, and the
/// command that removes it, quoted for a POSIX shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoveStepView {
    target: String,
    /// `user@host:port` of each jump host, in order; empty for a direct login.
    via: Vec<String>,
    path: String,
    command: String,
}

/// A login: the one a status was read under, or the one a host resolves to
/// now. `binding` is opaque: equal bindings are the same route, effective
/// user and identity. A view shows a status only while its binding is the
/// host's current one. `endpoint` is the destination's `user@host:port` after
/// any identity override, and `via` the jump hosts in order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CheckedLoginView {
    binding: String,
    endpoint: String,
    via: Vec<String>,
}

impl From<CheckedLogin> for CheckedLoginView {
    fn from(login: CheckedLogin) -> Self {
        Self {
            binding: login.binding,
            endpoint: login.endpoint,
            via: login.via,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GuardHelperStatusView {
    host_id: String,
    /// `null` when the host could not be reached: no advice is given then.
    login: Option<CheckedLoginView>,
    helper: HelperStateView,
}

/// The view of a status read under `login`. A removal is shown only with the
/// login it applies to.
fn helper_view(status: HelperStatus, login: Option<&CheckedLogin>) -> HelperStateView {
    match status {
        HelperStatus::Installed { path, version } => HelperStateView::Installed { path, version },
        HelperStatus::Unavailable { why, offer, remove } => HelperStateView::Unavailable {
            code: why.code().to_owned(),
            reason: why.message(),
            action: why.action().map(Into::into),
            offer: offer.map(|offer| Box::new((*offer).into())),
            remove: remove.zip(login).map(|(path, login)| RemoveStepView {
                target: login.endpoint.clone(),
                via: login.via.clone(),
                command: remove_command(&path),
                path,
            }),
        },
    }
}

/// What the user confirmed in the dialog: the digest of the offer as it was
/// shown.
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstallRequestView {
    host_id: String,
    digest: String,
}

fn host_id(text: &str) -> Result<HostId, CommandError> {
    HostId::parse(text)
        .map_err(|error| CommandError::new(ErrorCode::InvalidArgument, error.to_string()))
}

impl TryFrom<InstallRequestView> for InstallRequest {
    type Error = CommandError;

    fn try_from(view: InstallRequestView) -> Result<Self, CommandError> {
        Ok(Self {
            host: host_id(&view.host_id)?,
            digest: view.digest,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GuardInstallResultView {
    installed: bool,
    /// A fixed id: `installed`, `rejected`, `left` (the partial file may remain
    /// at the path `message` names), `corrupted`, `noExec`, `checkFailed`,
    /// `unsafe`, `publishUnsupported` (the host's SFTP server lacks the
    /// extension `message` names) or `failed`.
    kind: String,
    message: String,
}

fn install_view(outcome: &InstallOutcome) -> GuardInstallResultView {
    let kind = match outcome {
        InstallOutcome::Installed { .. } => "installed",
        InstallOutcome::Rejected(_) => "rejected",
        InstallOutcome::Left { .. } => "left",
        InstallOutcome::Corrupted => "corrupted",
        InstallOutcome::NoExec => "noExec",
        InstallOutcome::CheckFailed => "checkFailed",
        InstallOutcome::Unsafe => "unsafe",
        InstallOutcome::PublishUnsupported { .. } => "publishUnsupported",
        InstallOutcome::Failed(_) => "failed",
    };
    GuardInstallResultView {
        installed: outcome.installed(),
        kind: kind.to_owned(),
        message: outcome.message(),
    }
}

// -- commands --

/// What the host has of the guard helper. Reads the host and changes nothing
/// on it.
#[tauri::command]
#[specta::specta]
pub(crate) async fn guard_helper_status(
    state: State<'_, GuardState>,
    host_id: String,
) -> Result<GuardHelperStatusView, CommandError> {
    let guard = state.ready()?;
    let id = self::host_id(&host_id)?;
    let checked = guard.installer.checked_status(&id).await;
    Ok(GuardHelperStatusView {
        host_id,
        helper: helper_view(checked.status, checked.login.as_ref()),
        login: checked.login.map(Into::into),
    })
}

/// The login the host resolves to now, read without connecting and without
/// reading the host: what a view compares the login of a shown status with.
/// `null` when the host does not resolve to a login.
#[tauri::command]
#[specta::specta]
pub(crate) async fn guard_helper_login(
    state: State<'_, GuardState>,
    host_id: String,
) -> Result<Option<CheckedLoginView>, CommandError> {
    let guard = state.ready()?;
    let id = self::host_id(&host_id)?;
    Ok(guard.installer.current_login(&id).await.map(Into::into))
}

/// Installs the helper on the host, after the user's yes. The dialog's offer
/// comes back as the request: the host and the account are read again and the
/// install runs only if they are what the user saw.
#[tauri::command]
#[specta::specta]
pub(crate) async fn guard_helper_install(
    state: State<'_, GuardState>,
    request: InstallRequestView,
) -> Result<GuardInstallResultView, CommandError> {
    let guard = state.ready()?;
    let request = InstallRequest::try_from(request)?;
    // As a start: it runs to its record even if this call is dropped, so a
    // closed window does not leave a partial file or an open record.
    let installer = Arc::clone(&guard.installer);
    let outcome =
        tauri::async_runtime::spawn(async move { installer.install(request, Origin::User).await })
            .await
            .map_err(|error| CommandError::new(ErrorCode::Internal, error.to_string()))?;
    Ok(install_view(&outcome))
}

#[cfg(test)]
mod tests;
