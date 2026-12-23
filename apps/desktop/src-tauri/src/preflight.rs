// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One inventory for all host consumers; no raw execution command is exposed to IPC.
use crate::agents::{StatusSourceView, SupportView};
use crate::ipc::{CommandError, ErrorCode};
use serde::Serialize;
use specta::Type;
use std::sync::Arc;
use std::time::Duration;
use tauminus_agents::ProductSupport;
use tauminus_app::{
    ports::HostFolders,
    preflight::{InventoryStore, Preflight, Reason},
};
use tauminus_domain::{
    HostId, HostRef,
    preflight::{CheckStatus, Discovery, HostInventory, SignIn},
};
use tauri::State;

pub(crate) struct PreflightState(
    pub(crate) Option<(Arc<Preflight>, Arc<dyn HostFolders>)>,
    pub(crate) Option<Arc<tauminus_app::SshHosts>>,
);
/// Cached inventories live in state.db independently of the saved-host configuration.
pub(crate) struct InventoryCache(pub(crate) Option<Arc<dyn InventoryStore>>);

/// The outstanding filesystem checks at one time, across all requests.
const MAX_OUTSTANDING_CHECKS: usize = 4;

/// Filesystem checks of cached shells, bounded across requests. A check on a mount that stopped
/// answering holds its blocking thread until the mount answers; a request that gave up does not
/// free it. So a path with a check still outstanding is never submitted again (single flight),
/// and no more than a few checks are outstanding in total. Requests wait asynchronously for
/// paths and capacity, replenishing checks within their whole-list deadline. A path that still
/// has no answer at that deadline is unknown and is not offered in that request.
pub(crate) struct ShellChecks {
    in_flight: std::sync::Mutex<std::collections::HashSet<String>>,
    permits: Arc<tokio::sync::Semaphore>,
    changed: tokio::sync::Notify,
}

pub(crate) type PathCheck = dyn Fn(&str) -> Option<bool> + Send + Sync;

/// One outstanding check: its permit, and its path in the in-flight set until it ends.
struct Outstanding {
    checks: Arc<ShellChecks>,
    path: String,
    permit: Option<tokio::sync::OwnedSemaphorePermit>,
}

impl Drop for Outstanding {
    fn drop(&mut self) {
        self.checks
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.path);
        drop(self.permit.take());
        self.checks.changed.notify_waiters();
    }
}

impl ShellChecks {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            in_flight: std::sync::Mutex::default(),
            permits: Arc::new(tokio::sync::Semaphore::new(cap)),
            changed: tokio::sync::Notify::new(),
        }
    }

    /// The checks that have not ended.
    #[cfg(test)]
    pub(crate) fn outstanding(&self) -> usize {
        self.in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    fn start(self: &Arc<Self>, path: &str) -> Option<Outstanding> {
        let mut in_flight = self
            .in_flight
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if in_flight.contains(path) {
            return None;
        }
        let permit = Arc::clone(&self.permits).try_acquire_owned().ok()?;
        in_flight.insert(path.to_owned());
        Some(Outstanding {
            checks: Arc::clone(self),
            path: path.to_owned(),
            permit: Some(permit),
        })
    }

    /// A path is unknown if the filesystem cannot answer or its check misses the deadline.
    /// Each submitted check frees its own slot when it ends.
    pub(crate) async fn run(
        self: &Arc<Self>,
        paths: Vec<String>,
        check: &Arc<PathCheck>,
        deadline: tokio::time::Instant,
    ) -> Vec<Option<bool>> {
        let mut pending = tokio::task::JoinSet::new();
        let mut runnable = vec![None; paths.len()];
        let mut remaining: std::collections::VecDeque<_> = paths.into_iter().enumerate().collect();
        loop {
            // Register before checking capacity, including slots held by another request.
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if tokio::time::Instant::now() >= deadline {
                break;
            }
            let count = remaining.len();
            for _ in 0..count {
                let (index, path) = remaining.pop_front().expect("queued path");
                let Some(slot) = self.start(&path) else {
                    remaining.push_back((index, path));
                    continue;
                };
                let check = Arc::clone(check);
                pending.spawn_blocking(move || {
                    let answer = check(&slot.path);
                    drop(slot);
                    (index, answer)
                });
            }
            if remaining.is_empty() && pending.is_empty() {
                break;
            }
            tokio::select! {
                done = pending.join_next(), if !pending.is_empty() => {
                    if let Some(Ok((index, answer))) = done {
                        runnable[index] = answer;
                    }
                }
                () = &mut changed => {}
                () = tokio::time::sleep_until(deadline) => break,
            }
        }
        // What did not answer in time is not offered; its thread ends when its check does.
        pending.detach_all();
        runnable
    }
}

/// The whole list of cached shells is checked within this budget at launch.
pub(crate) const LAUNCH_CHECK_BUDGET: Duration = Duration::from_millis(500);

/// Whether the file can run, or `None` when filesystem access is inconclusive.
pub(crate) fn runnable_here(path: &str) -> Option<bool> {
    let meta = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(error) => {
            return match error.kind() {
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => Some(false),
                _ => None,
            };
        }
    };
    #[cfg(unix)]
    let executable = {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = true;
    Some(meta.is_file() && executable)
}

impl PreflightState {
    pub(crate) fn ready(&self) -> Result<&(Arc<Preflight>, Arc<dyn HostFolders>), CommandError> {
        self.0.as_ref().ok_or_else(|| {
            CommandError::new(ErrorCode::StoreFailed, "host inventory is unavailable")
        })
    }
}
/// What a terminal launch takes from the inventory. Inventory problems never reach
/// a Unix launch. Native discovery supplies its fallback when the inventory cannot answer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LocalChoice<'a> {
    /// Use native discovery to validate the requested path or start the platform default.
    Native,
    Shell(&'a Discovery),
    /// The inventory lists shells and none matches the request.
    Refused,
}

/// Shells a launch may use: facts from a check that succeeded, or the last known
/// facts of a check that failed. Empty facts are never a usable answer.
pub(crate) fn usable_shells(inventory: &HostInventory) -> Vec<&Discovery> {
    inventory.launch_shells()
}

pub(crate) fn local_choice<'a>(
    inventory: &'a HostInventory,
    requested: Option<&str>,
) -> LocalChoice<'a> {
    let shells = usable_shells(inventory);
    if shells.is_empty() {
        return LocalChoice::Native;
    }
    if let Some(path) = requested {
        return shells
            .iter()
            .copied()
            .find(|s| s.path == path)
            .map_or(LocalChoice::Refused, LocalChoice::Shell);
    }
    inventory
        .default_launch()
        .map_or(LocalChoice::Native, LocalChoice::Shell)
}

impl InventoryCache {
    /// The inventory of This computer for a launch, or `None` when it is unavailable
    /// or unreadable (corrupt, or written by a newer version).
    pub(crate) async fn local_for_launch(&self) -> Option<HostInventory> {
        self.local_for_launch_until(tokio::time::Instant::now() + LAUNCH_CHECK_BUDGET)
            .await
            .ok()
            .flatten()
    }

    pub(crate) async fn local_for_launch_until(
        &self,
        deadline: tokio::time::Instant,
    ) -> Result<Option<HostInventory>, CommandError> {
        static CHECKS: std::sync::LazyLock<Arc<ShellChecks>> =
            std::sync::LazyLock::new(|| Arc::new(ShellChecks::new(MAX_OUTSTANDING_CHECKS)));
        self.local_for_launch_with(&CHECKS, Arc::new(runnable_here), deadline)
            .await
    }

    /// A corrupt or newer inventory falls back to native discovery. A timed-out read
    /// leaves the saved preference unknown, so a Windows launch can be retried.
    pub(crate) async fn local_for_launch_with(
        &self,
        checks: &Arc<ShellChecks>,
        check: Arc<PathCheck>,
        deadline: tokio::time::Instant,
    ) -> Result<Option<HostInventory>, CommandError> {
        use tauminus_app::state::StateError;
        let Some(store) = &self.0 else {
            return Err(CommandError::new(
                ErrorCode::Unavailable,
                "The local shell preference store is unavailable. Reopen the app to try again.",
            ));
        };
        let mut inventory =
            match tokio::time::timeout_at(deadline, store.get(&HostRef::Local)).await {
                // This computer never has a saved SSH login binding.
                Ok(Ok(inventory)) if inventory.host_binding.is_none() => inventory,
                Ok(Ok(_)) => return Ok(None),
                Ok(Err(StateError::Corrupt(_) | StateError::NewerVersion { .. })) => {
                    return Ok(None);
                }
                _ => {
                    return Err(CommandError::new(
                        ErrorCode::Unavailable,
                        "The local shell preference could not be read. Try again.",
                    ));
                }
            };
        // Keep an unchecked saved path so Windows can cross-check native discovery
        // or ask the user to retry. Only a confirmed absence permits a different default.
        if inventory
            .default_shell
            .as_deref()
            .is_some_and(|path| inventory.shell(path).is_none())
        {
            inventory.default_shell = None;
        }
        for probe in inventory.probes.iter_mut().filter(|p| p.group == "shells") {
            let paths: Vec<String> = probe.data.iter().map(|s| s.path.clone()).collect();
            let mut checks = checks.run(paths, &check, deadline).await.into_iter();
            probe.data.retain(|shell| {
                let result = checks.next().flatten();
                if result == Some(false)
                    && inventory.default_shell.as_deref() == Some(shell.path.as_str())
                {
                    inventory.default_shell = None;
                }
                result == Some(true)
            });
        }
        Ok(Some(inventory))
    }
}

impl PreflightState {
    /// The shell a saved host's next terminal starts, when its inventory names one
    /// that is valid for the login in use. Any inventory problem answers `None`.
    pub(crate) async fn saved_shell(
        &self,
        login: &tauminus_app::Login,
    ) -> Option<(String, Vec<String>)> {
        let inventory = self
            .0
            .as_ref()?
            .0
            .inventory_get(&HostRef::Saved(login.host.clone()))
            .await
            .ok()?;
        if inventory.host_binding.as_deref() != Some(&tauminus_app::preflight::login_binding(login))
        {
            return None;
        }
        let shell = inventory.shell(inventory.default_shell.as_deref()?)?;
        Some((shell.path.clone(), shell.args.clone()))
    }
}

#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InventoryView {
    probes: Vec<ProbeView>,
    default_shell: Option<String>,
    /// The agent CLI installations the last inventory read found (#1057), each
    /// keyed by the catalog's stable product id. `null` before any read.
    agents: Option<AgentsView>,
    /// Every catalog product and what Tauminus can tell and do about it on this
    /// host's system (#1059), in catalog order. With no system known yet, a fact
    /// that depends on it is `limited`.
    products: Vec<AgentProductView>,
}
/// One catalog product and what Tauminus can tell and do about it on a host
/// (#1059). Keyed by the catalog's stable id; `launchId` is the launch
/// adapter's id, the key of every managed control, and only a product with an
/// adapter has one. Installed copies are the inventory's, never here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct AgentProductView {
    /// The catalog's stable id: `claude-code`, `codex`, `hermes`, `qwen-code`.
    id: String,
    name: String,
    /// The command names it is known by, which other programs may share.
    commands: Vec<String>,
    /// Native support on the host's system, as the vendor states it.
    platform: SupportView,
    /// The status sources read beyond the process on this host; `null` when
    /// not measured. A source the capability matrix does not read on the
    /// host's family is left out.
    status_sources: Option<Vec<StatusSourceView>>,
    /// What limits those sources on this host, or why none is measured.
    status_note: Option<String>,
    launch: SupportView,
    launch_id: Option<String>,
    /// The host check's probe group, which keys its explicit version check and
    /// the saved launch arguments: `claude`, `gemini`.
    probe_group: Option<String>,
    /// Comparing an installed copy with its release channel.
    update: SupportView,
}

impl AgentProductView {
    fn from_support(support: ProductSupport) -> Self {
        let profile = support.product.profile();
        let (status_sources, status_note) = match support.status {
            Ok(sources) => {
                let mut views: Vec<StatusSourceView> = Vec::new();
                for view in sources.into_iter().map(StatusSourceView::from) {
                    if !views.contains(&view) {
                        views.push(view);
                    }
                }
                (Some(views), support.status_note.map(str::to_owned))
            }
            Err(reason) => (None, Some(reason.to_owned())),
        };
        Self {
            id: profile.id.to_owned(),
            name: profile.name.to_owned(),
            commands: profile
                .aliases
                .iter()
                .map(|a| a.command.to_owned())
                .collect(),
            platform: support.platform.into(),
            status_sources,
            status_note,
            launch: support.launch.into(),
            launch_id: profile.launch.map(|cli| cli.id().to_owned()),
            probe_group: profile.keys.probe_group.map(str::to_owned),
            update: support.update.into(),
        }
    }
}

/// The agent CLI installations of a host.
#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct AgentsView {
    /// `found`, `notFound`, `failed` or `unsupported`. A failed or unsupported
    /// read keeps the installs of the last one that concluded, marked stale.
    status: String,
    reason: Option<String>,
    checked_ms: f64,
    observed_ms: Option<f64>,
    installs: Vec<AgentInstallView>,
}
/// One installation: a product only where evidence confirms it.
#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct AgentInstallView {
    /// The catalog's stable id, when evidence beyond the command name ties the
    /// install to a product.
    product: Option<String>,
    /// What confirmed it: `entryPoint`, `installPath`, `fileMetadata` or
    /// `versionCommand`.
    evidence: Option<String>,
    /// For an unconfirmed install: every product its command names could be.
    candidates: Vec<String>,
    /// Every `PATH` entry that leads to it; the first is the one a shell runs.
    paths: Vec<String>,
    target: Option<String>,
    /// `itself`, `resolved`, `missing`, `denied` or `unknown`.
    state: String,
    /// `npm`, `homebrewFormula`, `homebrewCask`, `pypi`, `winget` or `vendor`,
    /// with its package name where it has one; `null` when unknown.
    source: Option<InstallSourceView>,
    version: Option<String>,
    /// `packageMetadata`, `installPath`, `versionCommand` or `fileMetadata`.
    version_from: Option<String>,
    /// Kept from an earlier read: the last one did not see it.
    stale: bool,
}
#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct InstallSourceView {
    kind: String,
    name: Option<String>,
}
impl From<&tauminus_domain::agent_inventory::AgentInventory> for AgentsView {
    fn from(agents: &tauminus_domain::agent_inventory::AgentInventory) -> Self {
        use tauminus_domain::agent_inventory::{Evidence, Identity, TargetState, VersionFrom};
        use tauminus_domain::agent_product::InstallSource;
        Self {
            status: check_status(agents.status).into(),
            reason: agents.reason.clone(),
            checked_ms: timestamp(agents.checked_ms),
            observed_ms: agents.observed_ms.map(timestamp),
            installs: agents
                .installs
                .iter()
                .map(|install| {
                    let (product, evidence, candidates) = match &install.identity {
                        Identity::Confirmed { product, by } => (
                            Some(product.id().to_owned()),
                            Some(
                                match by {
                                    Evidence::EntryPoint => "entryPoint",
                                    Evidence::InstallPath => "installPath",
                                    Evidence::FileMetadata => "fileMetadata",
                                    Evidence::VersionCommand => "versionCommand",
                                }
                                .to_owned(),
                            ),
                            Vec::new(),
                        ),
                        Identity::Inconclusive { candidates } => (
                            None,
                            None,
                            candidates.iter().map(|p| p.id().to_owned()).collect(),
                        ),
                    };
                    AgentInstallView {
                        product,
                        evidence,
                        candidates,
                        paths: install.paths.clone(),
                        target: install.target.clone(),
                        state: match install.state {
                            TargetState::Itself => "itself",
                            TargetState::Resolved => "resolved",
                            TargetState::Missing => "missing",
                            TargetState::Denied => "denied",
                            TargetState::Unknown => "unknown",
                        }
                        .into(),
                        source: install.source.known().map(|source| {
                            let (kind, name) = match source {
                                InstallSource::Npm(n) => ("npm", Some(n)),
                                InstallSource::HomebrewFormula(n) => ("homebrewFormula", Some(n)),
                                InstallSource::HomebrewCask(n) => ("homebrewCask", Some(n)),
                                InstallSource::PyPi(n) => ("pypi", Some(n)),
                                InstallSource::WinGet(n) => ("winget", Some(n)),
                                InstallSource::Vendor => ("vendor", None),
                            };
                            InstallSourceView {
                                kind: kind.to_owned(),
                                name: name.map(str::to_owned),
                            }
                        }),
                        version: install.version.as_ref().map(|v| v.version.clone()),
                        version_from: install.version.as_ref().map(|v| {
                            match v.from {
                                VersionFrom::PackageMetadata => "packageMetadata",
                                VersionFrom::InstallPath => "installPath",
                                VersionFrom::VersionCommand => "versionCommand",
                                VersionFrom::FileMetadata => "fileMetadata",
                            }
                            .to_owned()
                        }),
                        stale: agents.is_stale(install),
                    }
                })
                .collect(),
        }
    }
}
/// The system a host runs, as far as its checks know. A failed check keeps
/// the system its last concluded check named, and a Windows host over SSH,
/// which runs no check, is still a Windows host.
fn host_system(inventory: &HostInventory) -> tauminus_agents::HostSystem {
    use tauminus_agents::HostSystem;
    use tauminus_domain::agent_product::Platform;
    let Some(os) = inventory.probe("os") else {
        return HostSystem::NotKnown;
    };
    if os.status == CheckStatus::Unsupported
        && os.reason.as_deref() == Some(Reason::WindowsSsh.message())
    {
        return HostSystem::Known(Platform::Windows);
    }
    if !matches!(os.status, CheckStatus::Found | CheckStatus::Failed) {
        return HostSystem::NotKnown;
    }
    let Some(name) = os.data.first().map(|d| d.name.to_ascii_lowercase()) else {
        return HostSystem::NotKnown;
    };
    if name.starts_with("windows") {
        HostSystem::Known(Platform::Windows)
    } else if name == "darwin" {
        HostSystem::Known(Platform::MacOs)
    } else if name == "linux" {
        HostSystem::Known(Platform::Linux)
    } else if name.is_empty() {
        HostSystem::NotKnown
    } else {
        HostSystem::Other
    }
}
fn check_status(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Found => "found",
        CheckStatus::NotFound => "notFound",
        CheckStatus::Unsupported => "unsupported",
        CheckStatus::Failed => "failed",
    }
}
#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct ProbeView {
    group: String,
    status: String,
    reason: Option<String>,
    checked_ms: f64,
    observed_ms: Option<f64>,
    data: Vec<DiscoveryView>,
}
#[derive(Serialize, Type)]
#[serde(rename_all = "camelCase")]
struct DiscoveryView {
    name: String,
    path: String,
    version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[specta(optional)]
    distro_id: Option<String>,
    signed_in: String,
    login: bool,
    args: Vec<String>,
    observed_ms: Option<f64>,
}
impl From<HostInventory> for InventoryView {
    fn from(inventory: HostInventory) -> Self {
        Self {
            agents: inventory.agents.as_ref().map(AgentsView::from),
            products: tauminus_agents::catalog_support(host_system(&inventory))
                .into_iter()
                .map(AgentProductView::from_support)
                .collect(),
            default_shell: inventory
                .default_shell
                .filter(|path| tauminus_domain::preflight::can_host_terminal(path)),
            probes: inventory
                .probes
                .into_iter()
                .map(|p| {
                    let p_group = p.group.clone();
                    (p, p_group)
                })
                .map(|(p, p_group)| ProbeView {
                    group: p.group,
                    status: check_status(p.status).into(),
                    reason: p.reason,
                    checked_ms: timestamp(p.checked_ms),
                    observed_ms: p.observed_ms.map(timestamp),
                    data: p
                        .data
                        .into_iter()
                        // Settings lists the shells a terminal can run, never a program
                        // that exits at once.
                        .filter(|d| {
                            p_group != "shells"
                                || tauminus_domain::preflight::can_host_terminal(&d.path)
                        })
                        .map(|d| DiscoveryView {
                            name: d.name,
                            path: d.path,
                            version: d.version,
                            distro_id: d.distro_id,
                            signed_in: match d.signed_in {
                                SignIn::Unknown => "unknown",
                                SignIn::SignedIn => "signedIn",
                                SignIn::SignedOut => "signedOut",
                            }
                            .into(),
                            login: d.login,
                            args: d.args,
                            observed_ms: d.observed_ms.map(timestamp),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}
#[expect(
    clippy::cast_precision_loss,
    reason = "Unix milliseconds fit JavaScript Date's numeric representation"
)]
fn timestamp(value: i64) -> f64 {
    value as f64
}

fn host(id: Option<String>) -> Result<HostRef, CommandError> {
    id.map_or(Ok(HostRef::Local), |id| {
        HostId::parse(&id)
            .map(HostRef::Saved)
            .map_err(|e| CommandError::new(ErrorCode::InvalidArgument, e.to_string()))
    })
}
fn error(e: impl std::fmt::Display) -> CommandError {
    CommandError::new(ErrorCode::StoreFailed, e.to_string())
}
fn now() -> i64 {
    use tauminus_app::ports::Clock;
    i64::try_from(tauminus_app::ports::SystemClock.unix_ms()).unwrap_or(i64::MAX)
}
#[tauri::command]
#[specta::specta]
pub(crate) async fn inventory_get(
    state: State<'_, PreflightState>,
    host_id: Option<String>,
) -> Result<InventoryView, CommandError> {
    state
        .ready()?
        .0
        .inventory_get(&host(host_id)?)
        .await
        .map(Into::into)
        .map_err(error)
}
#[tauri::command]
#[specta::specta]
pub(crate) async fn preflight_run(
    state: State<'_, PreflightState>,
    host_id: Option<String>,
) -> Result<InventoryView, CommandError> {
    let (preflight, folders) = state.ready()?;
    let host = host(host_id)?;
    // Only this explicit command may acquire a no-prompt foreground lease.
    let lease = if matches!(host, HostRef::Saved(_)) {
        let access = state
            .1
            .as_ref()
            .ok_or_else(|| error("SSH access unavailable"))?;
        match access.preflight_lease(&host).await {
            Ok(lease) => Some(lease),
            Err(failure) => {
                // The binding of the login this very attempt resolved; none when it did not.
                let attempted = failure
                    .binding
                    .ok_or_else(|| failure.reason.message().to_owned());
                return preflight
                    .failed(&host, failure.reason, now(), attempted.map(Some))
                    .await
                    .map(Into::into)
                    .map_err(error);
            }
        }
    } else {
        None
    };
    let result = if let Some(lease) = lease {
        preflight
            .run_with(
                &host,
                lease.family,
                now(),
                Some(lease.binding.clone()),
                &lease,
            )
            .await
    } else {
        match folders.family_live(&host).await {
            Ok(family) => preflight.run_bound(&host, family, now(), None).await,
            Err(_) => {
                preflight
                    .failed(&host, Reason::Unreachable, now(), Ok(None))
                    .await
            }
        }
    };
    result.map(Into::into).map_err(error)
}
/// Reads only the system of a host, over a connection that is already open. A background
/// caller may run it without a click: it never logs in, never prompts, and stores only a
/// found system. A saved host with no open connection answers `not connected`.
#[tauri::command]
#[specta::specta]
pub(crate) async fn preflight_os(
    state: State<'_, PreflightState>,
    host_id: Option<String>,
) -> Result<InventoryView, CommandError> {
    let (preflight, folders) = state.ready()?;
    let host = host(host_id)?;
    let result = if matches!(host, HostRef::Saved(_)) {
        let access = state
            .1
            .as_ref()
            .ok_or_else(|| error("SSH access unavailable"))?;
        match access.live_lease(&host).await {
            Ok(lease) => {
                preflight
                    .os_check(
                        &host,
                        lease.family,
                        now(),
                        Some(lease.binding.clone()),
                        &lease,
                    )
                    .await
            }
            Err(failure) => preflight.os_unreached(&host, failure.reason, now()).await,
        }
    } else {
        match folders.family_live(&host).await {
            Ok(family) => preflight.os_check_local(&host, family, now()).await,
            Err(_) => {
                preflight
                    .os_unreached(&host, Reason::Unreachable, now())
                    .await
            }
        }
    };
    result.map(Into::into).map_err(error)
}
#[tauri::command]
#[specta::specta]
pub(crate) async fn host_default_shell_set(
    state: State<'_, PreflightState>,
    host_id: Option<String>,
    path: Option<String>,
) -> Result<InventoryView, CommandError> {
    state
        .ready()?
        .0
        .set_default_shell(&host(host_id)?, path.as_deref(), now())
        .await
        .map(Into::into)
        .map_err(error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauminus_app::ports::{BoxFuture, ExecError, ExecOutput, ExecRequest, HostExec};
    use tauminus_app::preflight::HostBindings;
    use tauminus_app::state::{InventoryCacheRecord, MemoryStateStore, StateStore};
    use tauminus_domain::preflight::ProbeResult;

    struct NoExec;
    impl HostExec for NoExec {
        fn run<'a>(
            &'a self,
            _: &'a HostRef,
            _: ExecRequest,
        ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
            Box::pin(async { Err(ExecError::Spawn("no exec in this test".into())) })
        }
    }
    struct NoFolders;
    impl HostFolders for NoFolders {
        fn family<'a>(
            &'a self,
            _: &'a HostRef,
        ) -> BoxFuture<'a, Result<tauminus_domain::OsFamily, tauminus_app::ports::FolderProblem>>
        {
            Box::pin(async { Ok(tauminus_domain::OsFamily::Posix) })
        }
        fn probe<'a>(
            &'a self,
            _: &'a HostRef,
            _: &'a tauminus_domain::HostPath,
        ) -> BoxFuture<'a, Result<(), tauminus_app::ports::FolderProblem>> {
            Box::pin(async { Ok(()) })
        }
        fn home<'a>(
            &'a self,
            _: &'a HostRef,
        ) -> BoxFuture<'a, Result<tauminus_domain::HostPath, tauminus_app::ports::FolderProblem>>
        {
            Box::pin(async {
                Err(tauminus_app::ports::FolderProblem::Unreadable(
                    "no folders in this test".into(),
                ))
            })
        }
        fn list<'a>(
            &'a self,
            _: &'a HostRef,
            _: &'a tauminus_domain::HostPath,
        ) -> BoxFuture<
            'a,
            Result<tauminus_app::ports::FolderScan, tauminus_app::ports::FolderProblem>,
        > {
            Box::pin(async {
                Err(tauminus_app::ports::FolderProblem::Unreadable(
                    "no folders in this test".into(),
                ))
            })
        }
    }
    struct Bound(Option<String>);
    impl HostBindings for Bound {
        fn current<'a>(&'a self, _: &'a HostRef) -> BoxFuture<'a, Result<Option<String>, String>> {
            Box::pin(async { Ok(self.0.clone()) })
        }
    }
    fn login() -> tauminus_app::Login {
        use tauminus_domain::{AuthOptions, Endpoint, HostName, Route, SshTarget, UserName};
        tauminus_app::Login::new(
            HostId::parse("web").unwrap(),
            SshTarget::new(
                Endpoint::new(
                    UserName::parse("ops").unwrap(),
                    HostName::parse("host.test").unwrap(),
                    22,
                )
                .unwrap(),
                vec![],
                Route::Direct,
                AuthOptions::default(),
            )
            .unwrap(),
            None,
            Arc::default(),
        )
    }
    fn cache_over(state: &Arc<MemoryStateStore>) -> InventoryCache {
        InventoryCache(Some(Arc::new(
            tauminus_store::preflight::StateInventory::new(Arc::clone(state) as Arc<dyn StateStore>),
        )))
    }

    fn state_over(state: &Arc<MemoryStateStore>, binding: Option<String>) -> PreflightState {
        let preflight = Preflight::new(
            Arc::new(NoExec),
            cache_over(state).0.unwrap(),
            Arc::new(Bound(binding)),
        );
        PreflightState(
            Some((
                Arc::new(preflight),
                Arc::new(NoFolders) as Arc<dyn HostFolders>,
            )),
            None,
        )
    }
    async fn write(state: &MemoryStateStore, key: &str, payload: &str) {
        state
            .put_inventory(
                key.into(),
                InventoryCacheRecord {
                    payload: payload.into(),
                    fetched_ms: 1,
                },
            )
            .await
            .unwrap();
    }
    #[cfg(windows)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a plain test thread, not a runtime worker: blocking stalls nothing"
    )]
    #[expect(
        clippy::print_stderr,
        reason = "says which shell the Windows runner started, for a failure to read"
    )]
    #[expect(
        clippy::too_many_lines,
        reason = "one slow preference read raced against each shell start"
    )]
    fn a_slow_preference_read_never_starts_a_different_local_shell() {
        use crate::ipc_tests::{app_with_builder, call};
        use serde_json::json;
        use std::sync::atomic::{AtomicBool, Ordering};
        use tauri::Manager as _;

        struct SlowRead {
            saved: HostInventory,
            delayed: AtomicBool,
        }
        impl InventoryStore for SlowRead {
            fn get<'a>(
                &'a self,
                _: &'a HostRef,
            ) -> BoxFuture<'a, Result<HostInventory, tauminus_app::state::StateError>> {
                Box::pin(async {
                    if self.delayed.load(Ordering::SeqCst) {
                        tokio::time::sleep(Duration::from_millis(600)).await;
                    }
                    Ok(self.saved.clone())
                })
            }
            fn put<'a>(
                &'a self,
                _: &'a HostRef,
                _: &'a HostInventory,
                _: i64,
            ) -> BoxFuture<'a, Result<(), tauminus_app::state::StateError>> {
                unreachable!("launch reads the preference")
            }
        }
        let cmd = std::env::var("ComSpec").unwrap();
        let mut profile = shell(&cmd, true);
        profile.name = "cmd.exe".into();
        profile.args.clear();
        let store = Arc::new(SlowRead {
            saved: inventory(CheckStatus::Found, vec![profile], Some(&cmd)),
            delayed: AtomicBool::new(true),
        });
        let builder = tauri::test::mock_builder().manage(InventoryCache(Some(store.clone())));
        let mut folder = std::path::PathBuf::new();
        let (app, _scratch) = app_with_builder(
            "slow-local-shell-preference",
            |config| {
                folder = config.with_file_name("saved project");
                std::fs::create_dir_all(&folder).unwrap();
            },
            builder,
        );
        let added = call(&app, "project_add", json!({"input":{"path":folder}})).unwrap();
        let open = |directory: Option<&std::path::Path>| {
            call(
                &app,
                "session_open",
                json!({
                    "project":added["added"]["id"], "folder":directory, "shell":null, "size":{"cols":80,"rows":24},
                    "onOutput":"__CHANNEL__:1","onExit":"__CHANNEL__:2"
                }),
            )
        };
        let sessions = app.state::<Arc<tauminus_app::SessionManager>>();
        let mut opened = Vec::new();
        for (marker, directory) in [
            ("first", None),
            ("sibling", None),
            ("restore", Some(folder.as_path())),
        ] {
            store.delayed.store(true, Ordering::SeqCst);
            let refused = open(directory).unwrap_err();
            assert_eq!(refused["code"], "unavailable", "{refused}");
            assert_eq!(sessions.open_count(), opened.len());
            store.delayed.store(false, Ordering::SeqCst);
            let id = open(directory).unwrap();
            call(&app, "session_write", json!({"id":id,"data":"\u{1b}[1;1R"})).unwrap();
            call(
                &app,
                "session_write",
                json!({"id":id,"data":format!("echo %COMSPEC%>{marker}\r")}),
            )
            .unwrap();
            let until = std::time::Instant::now() + Duration::from_secs(15);
            let path = folder.join(marker);
            loop {
                if let Ok(actual) = std::fs::read_to_string(&path)
                    && actual.trim().eq_ignore_ascii_case(&cmd)
                {
                    eprintln!(
                        "{marker} after retry in {} reported {}",
                        folder.display(),
                        actual.trim()
                    );
                    break;
                }
                assert!(
                    std::time::Instant::now() < until,
                    "CMD did not write {path:?}"
                );
                std::thread::sleep(Duration::from_millis(50));
            }
            opened.push(id);
        }
        for id in opened {
            call(&app, "session_close", json!({"id":id})).unwrap();
        }
    }

    const CORRUPT: &str = "{not json";
    const NEWER: &str = r#"{"version":2,"default_shell":"/bin/zsh","probes":[]}"#;

    fn shell(path: &str, login: bool) -> Discovery {
        Discovery {
            name: path.rsplit('/').next().unwrap().into(),
            path: path.into(),
            version: None,
            distro_id: None,
            signed_in: SignIn::Unknown,
            login,
            args: vec!["-l".into()],
            observed_ms: None,
        }
    }
    fn inventory(
        status: CheckStatus,
        data: Vec<Discovery>,
        default: Option<&str>,
    ) -> HostInventory {
        HostInventory {
            agent_sources: std::collections::BTreeMap::new(),
            agent_latest: std::collections::BTreeMap::new(),
            probes: vec![ProbeResult {
                group: "shells".into(),
                status,
                reason: None,
                checked_ms: 1,
                observed_ms: Some(1),
                data,
            }],
            default_shell: default.map(Into::into),
            host_binding: None,
            agents: None,
        }
    }

    #[tokio::test]
    async fn an_unreadable_local_inventory_leaves_the_launch_to_native_discovery() {
        for payload in [CORRUPT, NEWER] {
            let memory = Arc::new(MemoryStateStore::default());
            write(&memory, "local", payload).await;
            let state = cache_over(&memory);
            assert!(state.local_for_launch().await.is_none(), "{payload}");
            // The inventory commands still say what is wrong.
            assert!(
                state_over(&memory, None)
                    .ready()
                    .unwrap()
                    .0
                    .inventory_get(&HostRef::Local)
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn an_unreadable_saved_host_inventory_leaves_the_launch_unchanged() {
        let login = login();
        let binding = tauminus_app::preflight::login_binding(&login);
        for payload in [CORRUPT, NEWER] {
            let memory = Arc::new(MemoryStateStore::default());
            write(&memory, "ssh:web", payload).await;
            let state = state_over(&memory, Some(binding.clone()));
            assert_eq!(state.saved_shell(&login).await, None, "{payload}");
        }
    }

    #[tokio::test]
    async fn a_saved_host_launches_its_default_shell_only_under_the_same_login() {
        let login = login();
        let binding = tauminus_app::preflight::login_binding(&login);
        let memory = Arc::new(MemoryStateStore::default());
        let mut stored = inventory(
            CheckStatus::Found,
            vec![shell("/bin/zsh", true)],
            Some("/bin/zsh"),
        );
        stored.host_binding = Some(binding.clone());
        tauminus_store::preflight::StateInventory::new(Arc::clone(&memory) as Arc<dyn StateStore>)
            .put(&HostRef::Saved(login.host.clone()), &stored, 1)
            .await
            .unwrap();
        let state = state_over(&memory, Some(binding));
        assert_eq!(
            state.saved_shell(&login).await,
            Some(("/bin/zsh".into(), vec!["-l".into()]))
        );
        let repointed = state_over(&memory, Some("another-endpoint".into()));
        assert_eq!(repointed.saved_shell(&login).await, None);
    }

    #[test]
    fn a_failed_first_check_keeps_the_native_launcher_choices() {
        let failed = inventory(CheckStatus::Failed, vec![], None);
        assert_eq!(local_choice(&failed, None), LocalChoice::Native);
        assert_eq!(local_choice(&failed, Some("/bin/sh")), LocalChoice::Native);
        assert!(crate::commands::inventory_shell_views(&failed).is_empty());
        let missing = inventory(CheckStatus::NotFound, vec![], None);
        assert_eq!(local_choice(&missing, None), LocalChoice::Native);
        assert!(crate::commands::inventory_shell_views(&missing).is_empty());
        assert_eq!(
            local_choice(&HostInventory::default(), None),
            LocalChoice::Native
        );
    }

    #[test]
    fn the_inventory_picks_the_requested_then_default_then_login_shell() {
        let shells = vec![shell("/bin/bash", true), shell("/bin/zsh", false)];
        let found = inventory(CheckStatus::Found, shells.clone(), Some("/bin/zsh"));
        let path = |choice: LocalChoice| match choice {
            LocalChoice::Shell(s) => s.path.clone(),
            other => format!("{other:?}"),
        };
        assert_eq!(path(local_choice(&found, None)), "/bin/zsh");
        assert_eq!(path(local_choice(&found, Some("/bin/bash"))), "/bin/bash");
        assert_eq!(local_choice(&found, Some("/tmp/x")), LocalChoice::Refused);
        let stale = inventory(CheckStatus::Found, shells.clone(), Some("/bin/gone"));
        assert_eq!(path(local_choice(&stale, None)), "/bin/bash");
        let views = crate::commands::inventory_shell_views(&found);
        assert_eq!(views[0].path, "/bin/zsh");
        assert!(views[0].default && !views[1].default);
        let last_known = inventory(CheckStatus::Failed, shells, Some("/bin/zsh"));
        assert_eq!(path(local_choice(&last_known, None)), "/bin/zsh");
    }

    #[test]
    fn a_non_interactive_entry_is_never_a_launch_choice_and_a_saved_one_is_ignored() {
        let shells = vec![
            shell("/usr/sbin/nologin", true),
            shell("/bin/false", false),
            shell("/bin/bash", false),
        ];
        // Saved earlier as the default, and also the login shell.
        let stored = inventory(CheckStatus::Found, shells, Some("/bin/false"));
        let path = |choice: LocalChoice| match choice {
            LocalChoice::Shell(s) => s.path.clone(),
            other => format!("{other:?}"),
        };
        assert_eq!(path(local_choice(&stored, None)), "/bin/bash");
        assert_eq!(
            local_choice(&stored, Some("/bin/false")),
            LocalChoice::Refused
        );
        let views = crate::commands::inventory_shell_views(&stored);
        assert_eq!(
            views.iter().map(|v| v.path.as_str()).collect::<Vec<_>>(),
            ["/bin/bash"]
        );
        assert!(views[0].default);
        let shown = InventoryView::from(stored);
        assert!(shown.default_shell.is_none());
        let listed = &shown
            .probes
            .iter()
            .find(|p| p.group == "shells")
            .unwrap()
            .data;
        assert_eq!(listed.len(), 1);
    }

    /// The view keys each install by the catalog's stable id, keeps an
    /// unconfirmed one to its candidates, marks one the last read did not see,
    /// and lists every catalog product with support for the host's system.
    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one inventory with each kind of install the view keys"
    )]
    fn the_view_keys_installs_and_products_by_catalog_id() {
        use tauminus_domain::agent_inventory::{
            AgentInstall, AgentInventory, Evidence, Identity, TargetState, VersionFrom, Versioned,
        };
        use tauminus_domain::agent_product::{AgentProduct, Fact, InstallSource};
        let mut stored = inventory(CheckStatus::Found, vec![shell("/bin/bash", true)], None);
        stored.probes.push(ProbeResult {
            group: "os".into(),
            status: CheckStatus::Found,
            reason: None,
            checked_ms: 1,
            observed_ms: Some(1),
            data: vec![Discovery {
                name: "Windows".into(),
                path: "AMD64".into(),
                version: None,
                distro_id: None,
                signed_in: SignIn::Unknown,
                login: false,
                args: Vec::new(),
                observed_ms: Some(1),
            }],
        });
        stored.agents = Some(AgentInventory {
            status: CheckStatus::Failed,
            reason: Some("timed out".into()),
            checked_ms: 20,
            observed_ms: Some(10),
            installs: vec![
                AgentInstall {
                    identity: Identity::Confirmed {
                        product: AgentProduct::QwenCode,
                        by: Evidence::EntryPoint,
                    },
                    target: Some(r"C:\npm\node_modules\@qwen-code\qwen-code\cli-entry.js".into()),
                    state: TargetState::Resolved,
                    paths: vec![r"C:\npm\qwen.cmd".into(), r"C:\npm\qwen.ps1".into()],
                    entry_targets: vec![
                        Some(r"C:\npm\node_modules\@qwen-code\qwen-code\cli-entry.js".into()),
                        Some(r"C:\npm\node_modules\@qwen-code\qwen-code\cli-entry.js".into()),
                    ],
                    source: Fact::Known(InstallSource::Npm("@qwen-code/qwen-code")),
                    version: Some(Versioned {
                        version: "0.31.0".into(),
                        from: VersionFrom::PackageMetadata,
                    }),
                    observed_ms: Some(10),
                },
                AgentInstall {
                    identity: Identity::Inconclusive {
                        candidates: vec![AgentProduct::Goose],
                    },
                    target: None,
                    state: TargetState::Unknown,
                    paths: vec![r"C:\tools\goose.exe".into()],
                    entry_targets: vec![None],
                    source: Fact::Unknown,
                    version: None,
                    observed_ms: Some(20),
                },
            ],
        });
        let view = InventoryView::from(stored);
        let agents = view.agents.unwrap();
        assert_eq!(agents.status, "failed");
        let qwen = &agents.installs[0];
        assert_eq!(qwen.product.as_deref(), Some("qwen-code"));
        assert_eq!(qwen.evidence.as_deref(), Some("entryPoint"));
        assert_eq!(qwen.paths.len(), 2);
        assert_eq!(qwen.state, "resolved");
        let source = qwen.source.as_ref().unwrap();
        assert_eq!(
            (source.kind.as_str(), source.name.as_deref()),
            ("npm", Some("@qwen-code/qwen-code"))
        );
        assert_eq!(qwen.version_from.as_deref(), Some("packageMetadata"));
        assert!(qwen.stale, "kept from the read at 10, not the one at 20");
        let goose = &agents.installs[1];
        assert_eq!(goose.product, None);
        assert_eq!(goose.candidates, ["goose"]);
        assert!(goose.source.is_none() && !goose.stale);
        assert_eq!(view.products.len(), AgentProduct::ALL.len());
        let product = |id: &str| view.products.iter().find(|p| p.id == id).unwrap();
        assert_eq!(
            product("claude-code").launch_id.as_deref(),
            Some("claude-code")
        );
        assert_eq!(
            product("claude-code").probe_group.as_deref(),
            Some("claude")
        );
        assert_eq!(product("qwen-code").launch_id, None);
        assert!(matches!(
            product("qwen-code").launch,
            SupportView::Unavailable { .. }
        ));
        assert_eq!(product("qwen-code").status_sources, None);
        assert!(matches!(
            &product("auggie").platform,
            SupportView::Unavailable { reason } if reason.contains("WSL")
        ));
        assert_eq!(product("kilo").commands, ["kilo", "kilocode"]);
    }

    /// Writes the catalog support rows for each host system to the fakes'
    /// fixture, so the in-memory client and its tests read what this build
    /// sends instead of a copy by hand. `cargo xtask bindings` runs it and
    /// rewrites the file; `cargo xtask ci` and the CI bindings step fail when
    /// the committed file differs.
    #[test]
    fn export_agent_product_fixtures() {
        use tauminus_agents::HostSystem;
        use tauminus_domain::agent_product::Platform;
        let systems = [
            ("notKnown", HostSystem::NotKnown),
            ("windows", HostSystem::Known(Platform::Windows)),
            ("macos", HostSystem::Known(Platform::MacOs)),
            ("linux", HostSystem::Known(Platform::Linux)),
            ("other", HostSystem::Other),
        ];
        let table: serde_json::Map<String, serde_json::Value> = systems
            .into_iter()
            .map(|(key, system)| {
                let rows: Vec<AgentProductView> = tauminus_agents::catalog_support(system)
                    .into_iter()
                    .map(AgentProductView::from_support)
                    .collect();
                (key.to_owned(), serde_json::to_value(rows).unwrap())
            })
            .collect();
        let body = serde_json::to_string_pretty(&table).unwrap();
        let target = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../src/ipc/agent-products-fixture.ts");
        // REUSE-IgnoreStart
        let text = format!(
            "// SPDX-FileCopyrightText: 2026 Tauminus contributors\n\
             // SPDX-License-Identifier: GPL-3.0-or-later\n\
             // Generated by `cargo test -p tauminus-desktop export_agent_product_fixtures`. Do not edit.\n\
             \n\
             import type {{ AgentProductView }} from \"./bindings.ts\";\n\
             \n\
             /** The catalog support rows the backend sends for each host system. */\n\
             export const AGENT_PRODUCTS: Readonly<\n\
             \x20 Record<\"notKnown\" | \"windows\" | \"macos\" | \"linux\" | \"other\", readonly AgentProductView[]>\n\
             > = {body};\n"
        );
        // REUSE-IgnoreEnd
        std::fs::write(&target, text).expect("write the fixture");
    }

    /// The products view never answers `available` without knowing the
    /// system, and keeps "not known yet" apart from another system: a failed
    /// check keeps the system its last check named, and a Windows host over
    /// SSH is still Windows.
    #[test]
    fn the_products_view_tells_unknown_other_and_kept_systems_apart() {
        let os = |status: CheckStatus, name: Option<&str>, reason: Option<String>| {
            let mut stored = inventory(CheckStatus::Found, vec![shell("/bin/sh", true)], None);
            stored.probes.push(ProbeResult {
                group: "os".into(),
                status,
                reason,
                checked_ms: 1,
                observed_ms: Some(1),
                data: name
                    .map(|name| Discovery {
                        name: name.into(),
                        path: "x86_64".into(),
                        version: None,
                        distro_id: None,
                        signed_in: SignIn::Unknown,
                        login: false,
                        args: Vec::new(),
                        observed_ms: Some(1),
                    })
                    .into_iter()
                    .collect(),
            });
            InventoryView::from(stored)
        };
        let product = |view: &InventoryView, id: &str| {
            view.products
                .iter()
                .find(|p| p.id == id)
                .unwrap()
                .platform
                .clone()
        };
        let freebsd = os(CheckStatus::Found, Some("FreeBSD"), None);
        for row in &freebsd.products {
            assert!(
                matches!(&row.platform, SupportView::Unavailable { reason } if reason.ends_with("not this system")),
                "{}",
                row.id
            );
        }
        let windows_ssh = os(
            CheckStatus::Unsupported,
            None,
            Some(Reason::WindowsSsh.message().to_owned()),
        );
        assert!(matches!(
            product(&windows_ssh, "auggie"),
            SupportView::Unavailable { reason } if reason.contains("does not support Windows")
        ));
        let claude = windows_ssh
            .products
            .iter()
            .find(|p| p.id == "claude-code")
            .unwrap();
        assert!(matches!(claude.platform, SupportView::Available));
        assert!(
            !claude
                .status_sources
                .as_ref()
                .unwrap()
                .contains(&StatusSourceView::Hook),
            "hooks are not measured on Windows"
        );
        let kept = os(CheckStatus::Failed, Some("Linux"), Some("timed out".into()));
        assert!(matches!(product(&kept, "cursor"), SupportView::Available));
        let never = InventoryView::from(HostInventory::default());
        assert!(
            never
                .products
                .iter()
                .all(|row| matches!(&row.platform, SupportView::Limited { reason } if reason.ends_with("not known yet")))
        );
    }

    #[tokio::test]
    async fn a_saved_non_interactive_default_leaves_a_saved_host_launch_unchanged() {
        let login = login();
        let binding = tauminus_app::preflight::login_binding(&login);
        let memory = Arc::new(MemoryStateStore::default());
        let mut stored = inventory(
            CheckStatus::Found,
            vec![shell("/usr/sbin/nologin", true)],
            Some("/usr/sbin/nologin"),
        );
        stored.host_binding = Some(binding.clone());
        tauminus_store::preflight::StateInventory::new(Arc::clone(&memory) as Arc<dyn StateStore>)
            .put(&HostRef::Saved(login.host.clone()), &stored, 1)
            .await
            .unwrap();
        let state = state_over(&memory, Some(binding));
        assert_eq!(state.saved_shell(&login).await, None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cached_shell_that_is_gone_is_not_offered_at_launch() {
        let memory = Arc::new(MemoryStateStore::default());
        let mut stored = inventory(
            CheckStatus::Found,
            vec![shell("/opt/removed/zsh", true), shell("/bin/sh", false)],
            Some("/opt/removed/zsh"),
        );
        stored.host_binding = None;
        tauminus_store::preflight::StateInventory::new(Arc::clone(&memory) as Arc<dyn StateStore>)
            .put(&HostRef::Local, &stored, 1)
            .await
            .unwrap();
        let state = cache_over(&memory);
        let launch = state.local_for_launch().await.unwrap();
        assert_eq!(
            launch.default_launch().map(|s| s.path.as_str()),
            Some("/bin/sh"),
            "the removed login shell and the default that named it are skipped"
        );
        let views = crate::commands::inventory_shell_views(&launch);
        assert_eq!(views.len(), 1);
        // The stored inventory itself is not rewritten by a launch.
        let kept = state_over(&memory, None)
            .ready()
            .unwrap()
            .0
            .inventory_get(&HostRef::Local)
            .await
            .unwrap();
        assert!(kept.shell("/opt/removed/zsh").is_some());
    }

    /// A path on an unavailable mount blocks its check. The launcher still answers within the
    /// budget, with the healthy shells only.
    #[tokio::test]
    async fn a_blocked_filesystem_check_does_not_stall_the_launcher() {
        let memory = Arc::new(MemoryStateStore::default());
        let mut stored = inventory(
            CheckStatus::Found,
            vec![shell("/mnt/dead/zsh", true), shell("/bin/sh", false)],
            Some("/mnt/dead/zsh"),
        );
        stored.host_binding = None;
        tauminus_store::preflight::StateInventory::new(Arc::clone(&memory) as Arc<dyn StateStore>)
            .put(&HostRef::Local, &stored, 1)
            .await
            .unwrap();
        let state = cache_over(&memory);
        let checks = Arc::new(ShellChecks::new(4));
        // A check on an unavailable mount blocks until it is released or five seconds pass.
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let blocked = std::sync::Mutex::new(blocked);
        let submitted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&submitted);
        let check: Arc<PathCheck> = Arc::new(move |path: &str| {
            if path.starts_with("/mnt/dead") {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let _ = blocked
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .recv_timeout(Duration::from_secs(5));
            }
            Some(true)
        });
        // Twenty-five launches while the one path stays blocked: it is submitted once, and
        // every launch answers within the bound with /bin/sh.
        for launch_number in 0..25 {
            let started = std::time::Instant::now();
            let launch = state
                .local_for_launch_with(
                    &checks,
                    Arc::clone(&check),
                    tokio::time::Instant::now() + Duration::from_millis(100),
                )
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                launch.default_shell.as_deref(),
                Some("/mnt/dead/zsh"),
                "a timeout never clears the saved preference"
            );
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "launch {launch_number} waited: {:?}",
                started.elapsed()
            );
            assert_eq!(
                launch.default_launch().map(|s| s.path.as_str()),
                Some("/bin/sh")
            );
            assert_eq!(crate::commands::inventory_shell_views(&launch).len(), 1);
            let error = crate::windows_shells::merge(
                Some(&launch),
                &[],
                crate::windows_shells::Request::Launch(None),
            )
            .unwrap_err();
            assert_eq!(error.code, ErrorCode::Unavailable);
        }
        assert_eq!(submitted.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(checks.outstanding(), 1);
        // When the blocked check finishes, the path is checked again on the next request.
        drop(release);
        let freed = tokio::time::timeout(Duration::from_secs(3), async {
            while checks.outstanding() > 0 {
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(freed.is_ok(), "the blocked check never freed its slot");
        let launch = state
            .local_for_launch_with(
                &checks,
                Arc::clone(&check),
                tokio::time::Instant::now() + Duration::from_millis(500),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(submitted.load(std::sync::atomic::Ordering::SeqCst), 2);
        assert!(
            launch.shell("/mnt/dead/zsh").is_some(),
            "checked again, and answering now"
        );
    }

    #[tokio::test]
    async fn healthy_shells_beyond_the_pool_cap_keep_the_saved_default() {
        let memory = Arc::new(MemoryStateStore::default());
        let paths: Vec<_> = (0..12).map(|i| format!("/bin/shell{i}")).collect();
        let stored = inventory(
            CheckStatus::Found,
            paths.iter().map(|path| shell(path, false)).collect(),
            Some(&paths[11]),
        );
        tauminus_store::preflight::StateInventory::new(Arc::clone(&memory) as Arc<dyn StateStore>)
            .put(&HostRef::Local, &stored, 1)
            .await
            .unwrap();
        let state = cache_over(&memory);
        let checks = Arc::new(ShellChecks::new(4));
        let check: Arc<PathCheck> = Arc::new(|_| Some(true));
        let launch = state
            .local_for_launch_with(
                &checks,
                check,
                tokio::time::Instant::now() + Duration::from_secs(2),
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(launch.launch_shells().len(), paths.len());
        assert_eq!(
            launch.default_launch().map(|s| s.path.as_str()),
            Some(paths[11].as_str())
        );
        assert_eq!(checks.outstanding(), 0);
    }

    #[tokio::test]
    async fn simultaneous_requests_keep_their_shared_healthy_shell() {
        let checks = Arc::new(ShellChecks::new(4));
        let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&active);
        let (started, entered) = tokio::sync::oneshot::channel();
        let started = std::sync::Mutex::new(Some(started));
        let (release, blocked) = std::sync::mpsc::channel();
        let blocked = std::sync::Mutex::new(blocked);
        let check: Arc<PathCheck> = Arc::new(move |_| {
            assert_eq!(counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst), 0);
            if let Some(started) = started.lock().unwrap().take() {
                started.send(()).unwrap();
                blocked
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(2))
                    .unwrap();
            }
            counter.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            Some(true)
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        let (first, second, ()) = tokio::join!(
            checks.run(vec!["/bin/shared".into()], &check, deadline),
            checks.run(vec!["/bin/shared".into()], &check, deadline),
            async {
                entered.await.unwrap();
                // Both requests have polled while the first check owns this path.
                tokio::task::yield_now().await;
                release.send(()).unwrap();
            },
        );
        assert_eq!(first, vec![Some(true)]);
        assert_eq!(second, vec![Some(true)]);
        assert_eq!(active.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// Several blocked paths cannot take more than the cap of the shared pool.
    #[tokio::test]
    async fn blocked_checks_are_capped_across_paths() {
        let checks = Arc::new(ShellChecks::new(3));
        let (release, blocked) = std::sync::mpsc::channel::<()>();
        let blocked = std::sync::Mutex::new(blocked);
        let submitted = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&submitted);
        let check: Arc<PathCheck> = Arc::new(move |_: &str| {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _ = blocked
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .recv_timeout(Duration::from_secs(5));
            Some(true)
        });
        let paths: Vec<String> = (0..8).map(|i| format!("/mnt/dead/s{i}")).collect();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(100);
        let answers = checks.run(paths, &check, deadline).await;
        assert!(answers.iter().all(Option::is_none));
        assert_eq!(checks.outstanding(), 3);
        drop(release);
    }
}
