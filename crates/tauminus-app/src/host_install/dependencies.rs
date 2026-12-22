// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Explicit host dependency checks and update reviews (spec 22.3).
//!
//! An agent CLI's row keeps three things apart: what the host has (the probe, and the
//! install source the facts read resolved for it, until host inventory resolves sources
//! itself), which release read can judge that copy (`agent_release`), and install
//! support, which agent CLIs never get: their rows carry no action.

use super::*;
use crate::inventory::{MAX_OUTPUT, RuntimeState};
use crate::ports::ExecRequest;
use crate::state::StateError;
use tauminus_domain::agent_product::{AgentProduct, Fact, InstallSource, Key};
use tauminus_domain::agent_release::{
    self, Advice, ChannelRead, CliPackage, Installation, InstalledVersion, Provenance,
};
use tauminus_domain::preflight::{LatestRelease, ProbeResult, TmuxPackage};

/// One registry answer of a dependency check: the product, the package asked for, and
/// the answer or why there is none.
type Answer = (AgentProduct, CliPackage, Result<String, String>);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Update {
    pub(super) installed: String,
    pub(super) candidate: String,
    pub(super) sessions: Vec<String>,
    // A newly created session with the same name still requires another review.
    identities: Vec<(String, String, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DependencyStatus {
    /// The host has not been checked for it yet.
    NotChecked,
    NotInstalled,
    /// Found, with no way yet to tell whether a newer version exists.
    Installed,
    UpToDate,
    UpdateAvailable,
    Unsupported,
    CheckFailed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DependencyAction {
    Install,
    Update,
}

#[derive(Debug, PartialEq, Eq)]
pub struct HostDependency {
    pub id: &'static str,
    pub status: DependencyStatus,
    pub version: Option<String>,
    pub available_version: Option<String>,
    pub source: Option<String>,
    pub permission: Option<String>,
    pub compatibility: Option<String>,
    pub reason: Option<String>,
    pub instructions: Option<String>,
    pub checked_ms: Option<i64>,
    pub action: Option<DependencyAction>,
}

/// The runtime rows, then one row per agent CLI the host check probes, in catalog order.
pub fn dependencies(inventory: &HostInventory) -> Vec<HostDependency> {
    let runtimes = ["tmux", "herdr"].map(|id| dependency(inventory, id));
    let agents = agent_release::probed_clis()
        .map(|(product, cli)| agent_dependency(inventory, product, cli));
    runtimes.into_iter().chain(agents).collect()
}

/// What a probe says of the program it looks for, `found` or not.
fn probe_status(probe: Option<&ProbeResult>, found: bool) -> DependencyStatus {
    use DependencyStatus as S;
    match probe.map(|p| p.status) {
        None => S::NotChecked,
        Some(CheckStatus::Failed) => S::CheckFailed,
        Some(CheckStatus::Unsupported) => S::Unsupported,
        Some(CheckStatus::NotFound | CheckStatus::Found) if !found => S::NotInstalled,
        Some(CheckStatus::NotFound | CheckStatus::Found) => S::Installed,
    }
}

/// The probe's reason, except a clean negative probe's, which says what the state
/// already says.
fn probe_reason(probe: Option<&ProbeResult>, status: DependencyStatus) -> Option<String> {
    let reason = probe.and_then(|p| p.reason.clone());
    let clean = status == DependencyStatus::NotInstalled
        && reason.as_deref() == Some(crate::preflight::Reason::NotInstalled.message());
    reason.filter(|_| !clean)
}

fn dependency(inventory: &HostInventory, id: &'static str) -> HostDependency {
    use DependencyStatus as S;
    let name = if id == "herdr" { "herdr-core" } else { id };
    let probe = inventory.probe("runtimes");
    let binary = probe.and_then(|p| p.data.iter().find(|d| d.name == name));
    let version = binary.and_then(|d| d.version.clone());
    let status = probe_status(probe, binary.is_some());
    let mut row = HostDependency {
        id,
        status,
        version,
        available_version: None,
        permission: None,
        source: binary.map(|d| d.path.clone()),
        reason: probe_reason(probe, status),
        checked_ms: probe.map(|p| p.checked_ms),
        compatibility: None,
        action: None,
        instructions: Some(
            if id == "herdr" {
                MANUAL_HERDR
            } else {
                MANUAL_GENERIC
            }
            .to_owned(),
        ),
    };
    if id == "herdr" {
        row.compatibility =
            Some("Requires Herdr core protocol generation 1, version 0.1.22 or later.".into());
        if binary.is_some() && !matches!(status, S::CheckFailed) {
            row.status = S::Unsupported;
            row.reason = Some(Refusal::HerdrUnsupported.message().into());
        }
        return row;
    }
    tmux_dependency(inventory, row)
}

/// Where to read how `product` updates. A product without its own line gets a generic
/// one that names it.
fn agent_instructions(product: AgentProduct) -> String {
    match product {
        AgentProduct::ClaudeCode => "Check the Claude Code installation method on this host. Follow the matching update instructions at https://code.claude.com/docs/en/setup.".to_owned(),
        AgentProduct::Codex => "Check how Codex CLI was installed on this host. Follow the matching instructions at https://developers.openai.com/codex/cli/.".to_owned(),
        AgentProduct::OpenCode => "Check the OpenCode installation method on this host, then follow its instructions at https://opencode.ai/docs/.".to_owned(),
        AgentProduct::GeminiCli => "Use the Gemini CLI instructions for the installation method on this host at https://geminicli.com/docs/get-started/installation/.".to_owned(),
        other => format!(
            "Check how {} was installed on this host and update it through that method.",
            other.name()
        ),
    }
}

/// An agent CLI's row, under its probe group `cli`: what the probe found, the package
/// layout the facts read named for it, and what its verified release channel says.
/// Never an action: Tauminus installs and updates no agent CLI.
fn agent_dependency(
    inventory: &HostInventory,
    product: AgentProduct,
    cli: &'static str,
) -> HostDependency {
    let probe = inventory.probe(cli);
    let binary = probe.and_then(|p| p.data.iter().find(|d| d.name == cli));
    let status = probe_status(probe, binary.is_some());
    let mut row = HostDependency {
        id: cli,
        status,
        version: binary.and_then(|d| d.version.clone()),
        available_version: None,
        // A CLI whose package was not identified keeps only its path as the source.
        source: binary.map(|d| d.path.clone()),
        permission: None,
        compatibility: None,
        reason: probe_reason(probe, status),
        instructions: Some(agent_instructions(product)),
        checked_ms: probe.map(|p| p.checked_ms),
        action: None,
    };
    if let Some((_, manager)) = inventory
        .agent_sources
        .get(cli)
        .filter(|(path, _)| binary.is_some_and(|d| d.path == *path))
    {
        row.source = Some(manager.clone());
        row.instructions = Some(format!(
            "Use the {} that provides {} on this host. {}",
            manager,
            cli,
            row.instructions.as_deref().unwrap_or("")
        ));
    }
    // Only a read from the check that found this very copy applies: a copy found since,
    // by a connect check, has not been compared with any release yet.
    if row.status == DependencyStatus::Installed
        && let Some(latest) = inventory.agent_latest.get(cli)
        && probe.is_some_and(|p| p.checked_ms == latest.checked_ms)
        && binary.is_some_and(|d| latest.path.as_deref() == Some(d.path.as_str()))
    {
        release_advice(&mut row, product, latest);
    }
    row
}

/// The install source of the copy of `cli` the facts read resolved to its file, by the
/// same rule as the layout its row shows ([`facts::agent_layout`]): npm only for a
/// Node package, so a store copy and one with no known layout are unknown and go
/// uncompared. Host inventory (#1057) takes this over.
fn inspected_source(facts: &HostFacts, product: AgentProduct, cli: &str) -> Fact<InstallSource> {
    match facts.agent_targets.get(cli) {
        Some(target) if facts::agent_layout(product, target) == Some(facts::NODE_PACKAGE) => {
            agent_release::npm_source_at(product, target)
        }
        _ => Fact::Unknown,
    }
}

/// What each CLI keeps of the registry's answers: only the answer for the package its
/// copy came from, on the channel the catalog verified. A copy from another source or
/// package (a native installer, Nix, Homebrew, `@opencode/cli` for `OpenCode`), one whose
/// source is unknown, and one the facts read did not resolve to its file (a space in its
/// path, for one) keep nothing, and lose their earlier read. With no facts read (Windows)
/// no source is known, so no answer is kept.
fn latest_releases(
    answers: Vec<Answer>,
    facts: Option<&HostFacts>,
    at: i64,
) -> Vec<(String, Option<LatestRelease>)> {
    answers
        .into_iter()
        .filter_map(|(product, package, answer)| {
            let cli = product.key(Key::ProbeGroup)?;
            // The copy the read resolved, if any.
            let path = facts.and_then(|f| f.agent_inspected.get(cli));
            let source = match (facts, path) {
                (Some(facts), Some(_)) => inspected_source(facts, product, cli),
                _ => Fact::Unknown,
            };
            let copy = Installation::from_source(product, source, None);
            if agent_release::release_lookup(&copy) != Some(package) {
                return Some((cli.to_owned(), None));
            }
            let (version, failed) = match answer.as_deref().map(agent_release::release) {
                Ok(Some(version)) => (Some(version.to_owned()), None),
                Ok(None) => (None, Some("the registry gave no plain version".to_owned())),
                Err(why) => (None, Some(why.to_owned())),
            };
            let read = LatestRelease {
                version,
                failed,
                checked_ms: at,
                path: path.cloned(),
                package: Some(package.name.to_owned()),
            };
            Some((cli.to_owned(), Some(read)))
        })
        .collect()
}

/// Drops the earlier read of every CLI this check read for. Its own answers are saved by
/// `verify_releases` once the link each was read through is verified, so the stored
/// inventory never holds an answer that was not, even while the check runs. No reads
/// (`None`) change nothing.
fn record_releases(
    inventory: &mut HostInventory,
    releases: Option<&[(String, Option<LatestRelease>)]>,
) {
    for (cli, _) in releases.into_iter().flatten() {
        inventory.agent_latest.remove(cli);
    }
}

/// An installed CLI against the newest release of the package its copy was matched to
/// when the check kept the read. A read without a package, or with one the catalog no
/// longer verifies for the product, says nothing.
fn release_advice(row: &mut HostDependency, product: AgentProduct, latest: &LatestRelease) {
    let Some(package) = latest.package.as_deref() else {
        return;
    };
    let version = row.version.clone().map(|text| InstalledVersion {
        text,
        provenance: Provenance::Reported,
    });
    let copy = Installation::from_source(
        product,
        agent_release::npm_source(product, package),
        version,
    );
    let latest = match (&latest.version, &latest.failed) {
        (Some(newest), _) => Ok(newest.as_str()),
        (None, Some(why)) => Err(why.as_str()),
        (None, None) => return,
    };
    match agent_release::advise(&copy, &ChannelRead { package, latest }) {
        Advice::UpdateAvailable(newest) => {
            row.status = DependencyStatus::UpdateAvailable;
            row.available_version = Some(newest.to_owned());
        }
        Advice::UpToDate => row.status = DependencyStatus::UpToDate,
        Advice::ReadFailed(why) => {
            row.reason = Some(format!("Could not read the newest release: {why}."));
        }
        // Newer than the registry's newest is not proof of being current: it stays
        // Installed, so a wrong answer never reads as reassurance.
        Advice::Inconclusive | Advice::Unmatched => {}
    }
}

fn tmux_dependency(inventory: &HostInventory, mut row: HostDependency) -> HostDependency {
    use DependencyStatus as S;
    let mut status = row.status;
    let probe = inventory.probe("runtimes");
    let installed = probe.is_some_and(|p| p.data.iter().any(|d| d.name == "tmux"));
    row.compatibility = match verdict(inventory) {
        // Only a problem is worth a line: a tmux that meets the minimum says nothing.
        Verified::Current(_) => None,
        Verified::TooOld(_) => Some("Control mode requires tmux 3.2 or later.".into()),
        _ => Some("Control mode requires tmux 3.2 or later; compatibility unverified.".into()),
    };
    let Some(package) = &inventory.tmux_package else {
        return row;
    };
    row.source = package.source.clone().or(row.source);
    row.permission.clone_from(&package.permission);
    row.available_version.clone_from(&package.candidate);
    row.instructions = package.instructions.clone().or(row.instructions);
    row.checked_ms = row.checked_ms.max(Some(package.checked_ms));
    let package_current = probe.is_some_and(|p| p.checked_ms == package.checked_ms);
    if !package_current && !package.failed && status != S::CheckFailed {
        // An ordinary preflight observed the binary again without querying the manager.
        // Its newer timestamp cannot make the old manager, authority or candidate current.
        row.checked_ms = Some(package.checked_ms);
        row.reason = Some(
            "Check dependencies again to verify the package source and available version.".into(),
        );
    }
    if package.failed || status == S::CheckFailed {
        if row.version.is_none() {
            row.version.clone_from(&package.last_version);
        }
        status = S::CheckFailed;
        row.reason = row.reason.or_else(|| package.reason.clone());
    } else if package_current {
        row.reason.clone_from(&package.reason);
        if installed {
            status = match package.newer {
                Some(true) => S::UpdateAvailable,
                Some(false) if matches!(verdict(inventory), Verified::TooOld(_)) => S::Unsupported,
                Some(false) if matches!(verdict(inventory), Verified::Current(_)) => S::UpToDate,
                _ if package.reason.is_some() => S::Unsupported,
                _ => S::Installed,
            };
            // Checked just now and still no answer: another check would not tell either.
            if status == S::Installed {
                row.reason = Some("Could not tell whether a newer tmux exists.".into());
            }
        }
        if package.reason.is_none() {
            row.action = match status {
                S::NotInstalled => Some(DependencyAction::Install),
                S::UpdateAvailable => Some(DependencyAction::Update),
                _ => None,
            };
        }
    }
    row.status = status;
    if let Some(server) = &package.server_version {
        show_server(
            &mut row,
            server,
            matches!(verdict(inventory), Verified::Current(_)),
        );
    }
    row
}

fn show_server(row: &mut HostDependency, server: &str, binary_current: bool) {
    // Both meet the minimum: the facts line already gives the version.
    if binary_current && TmuxVersion::parse(server).is_some_and(|v| v >= TmuxVersion::MIN) {
        return;
    }
    let binary = row.version.as_deref().unwrap_or("unknown");
    row.compatibility = Some(format!(
        "Installed tmux {binary}. Running server {server}. Control mode requires tmux 3.2 or later."
    ));
    if TmuxVersion::parse(server).is_some_and(|v| v < TmuxVersion::MIN)
        && row.status == DependencyStatus::UpToDate
    {
        row.status = DependencyStatus::Unsupported;
        row.reason = Some("The package is current. The running server predates tmux 3.2; its sessions are still active.".into());
    }
}

fn checks_candidate(manager: PackageManager) -> bool {
    matches!(
        manager,
        PackageManager::Apt | PackageManager::Dnf | PackageManager::Yum | PackageManager::Zypper
    )
}

pub(super) fn update_instructions(facts: &HostFacts) -> &'static str {
    if facts.bad_path || facts.tmux.iter().any(|copy| !copy.owned) {
        return "Use the installer or package source that supplied this tmux binary.";
    }
    match facts::pick_manager(facts).map(|(manager, _)| manager) {
        Ok(PackageManager::Apt) => {
            "With the host administrator's permission, run apt-get update followed by apt-get install --only-upgrade tmux."
        }
        Ok(PackageManager::Dnf) => "Run dnf upgrade tmux with the host administrator's permission.",
        Ok(PackageManager::Yum) => "Run yum upgrade tmux with the host administrator's permission.",
        Ok(PackageManager::Zypper) => {
            "Run zypper update tmux with the host administrator's permission."
        }
        Ok(PackageManager::Pacman) => {
            "Update tmux as part of the host's normal full Arch Linux upgrade."
        }
        _ => "Update tmux through its original install source on this host.",
    }
}

fn package_facts(facts: &HostFacts, at: i64) -> TmuxPackage {
    let chosen = facts::pick_manager(facts).ok().map(|(m, _)| m);
    let manual = facts.tmux.iter().any(|t| !t.owned) || facts.bad_path;
    let packaged = chosen.is_some_and(checks_candidate)
        && !manual
        && facts.tmux.len() == 1
        && matches!(facts.tmux[0].path.as_str(), "/bin/tmux" | "/usr/bin/tmux")
        && facts.installed.is_some();
    let refusal = decide(facts, InstallRuntime::Tmux, false).err();
    // A packaged copy whose comparison with the candidate was inconclusive is not refused:
    // it reads Installed, with why no update can be named, and offers no Update.
    let reason = refusal.map(|r| r.message().to_owned()).or_else(|| {
        (!facts.tmux.is_empty() && !packaged).then(||
            "No verified package update method and candidate are available for this installation.".into())
    });
    TmuxPackage {
        last_version: None,
        server_version: None,
        source: if manual {
            Some("Manual installation".into())
        } else if packaged || facts.tmux.is_empty() {
            chosen.map(|m| m.program().to_owned())
        } else {
            None
        },
        permission: chosen.map(|_| "Root or passwordless sudo".into()),
        candidate: (packaged || facts.tmux.is_empty())
            .then(|| facts.candidate.clone())
            .flatten(),
        installed: packaged.then(|| facts.installed.clone()).flatten(),
        newer: packaged.then_some(facts.newer).flatten(),
        instructions: Some(
            if !facts.tmux.is_empty() || manual {
                update_instructions(facts)
            } else {
                facts::manual_for(facts).unwrap_or(MANUAL_GENERIC)
            }
            .to_owned(),
        ),
        reason,
        failed: false,
        checked_ms: at,
    }
}

/// Stores the package layout the facts read named for each probed agent CLI whose probe
/// answered in this check, and forgets the layout of one it named none for.
pub(super) fn record_agent_sources(
    inventory: &mut HostInventory,
    result: &Result<HostFacts, Refusal>,
) {
    let Ok(facts) = result else {
        return;
    };
    for (_, cli) in agent_release::probed_clis() {
        if inventory
            .probe(cli)
            .is_some_and(|p| matches!(p.status, CheckStatus::Found | CheckStatus::NotFound))
        {
            if let Some(source) = facts.agent_sources.get(cli) {
                inventory
                    .agent_sources
                    .insert(cli.to_owned(), source.clone());
            } else {
                inventory.agent_sources.remove(cli);
            }
        }
    }
}

pub(super) fn record_package(
    inventory: &mut HostInventory,
    result: &Result<HostFacts, Refusal>,
    at: i64,
) {
    match result {
        Ok(facts) => {
            if inventory
                .probe("runtimes")
                .is_some_and(|p| p.status == CheckStatus::Failed)
            {
                let package = inventory
                    .tmux_package
                    .get_or_insert_with(TmuxPackage::default);
                package.failed = true;
                package.checked_ms = at;
            } else {
                let mut package = package_facts(facts, at);
                // A known package installation with a broken/unreadable policy cache is a
                // failed check. Keep the last package facts along with the executable facts.
                if facts::pick_manager(facts).is_ok_and(|(m, _)| checks_candidate(m))
                    && facts.tmux.len() == 1
                    && facts.tmux[0].owned
                    && facts.candidate.is_none()
                {
                    package = inventory.tmux_package.clone().unwrap_or(package);
                    package.reason = Some("The package candidate could not be read from the host's cached repositories.".into());
                    package.failed = true;
                    package.checked_ms = at;
                }
                if !package.failed {
                    package.last_version = inventory
                        .probe("runtimes")
                        .and_then(|p| p.data.iter().find(|d| d.name == "tmux"))
                        .and_then(|d| d.version.clone());
                }
                inventory.tmux_package = Some(package);
            }
        }
        Err(Refusal::NoMethod) => {
            inventory.tmux_package = Some(TmuxPackage {
                reason: Some(Refusal::NoMethod.message().into()),
                checked_ms: at,
                ..Default::default()
            });
        }
        Err(reason) => {
            let package = inventory
                .tmux_package
                .get_or_insert_with(TmuxPackage::default);
            package.failed = true;
            package.checked_ms = at;
            package.reason = Some(reason.message().into());
        }
    }
}

struct Check<'a>(&'a HostInstalls, &'a HostRef);
impl Drop for Check<'_> {
    fn drop(&mut self) {
        if let Some(slot) = locked(&self.0.slots).get_mut(self.1) {
            slot.checking = false;
        }
    }
}

impl HostInstalls {
    pub async fn dependency_inventory(&self, host: &HostRef) -> Result<HostInventory, StateError> {
        self.preflight.inventory_get(host).await
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one check, step by step under one slot"
    )]
    pub async fn check_dependencies(&self, host: &HostRef) -> Result<HostInventory, Refusal> {
        // Resolve the endpoint outside the slot lock. A newly offered plan which won
        // that race belongs to another review and must not be withdrawn.
        let before = locked(&self.slots).get(host).and_then(|s| s.plan.clone());
        let attempted = self
            .preflight
            .current_binding(host)
            .await
            .ok_or(Refusal::HostChanged)?;
        {
            let mut slots = locked(&self.slots);
            let slot = slots.entry(host.clone()).or_insert_with(Slot::new);
            if slot.checking || slot.phase.holds_slot() {
                return Err(Refusal::InProgress);
            }
            if let Phase::Offered { binding, .. } = &slot.phase {
                if !before
                    .as_ref()
                    .zip(slot.plan.as_ref())
                    .is_some_and(|(old, new)| Arc::ptr_eq(old, new))
                    || binding == &attempted
                        && slot.plan.as_ref().is_some_and(|p| {
                            self.clock.unix_ms().saturating_sub(p.built_ms) <= PLAN_TTL_MS
                        })
                {
                    return Err(Refusal::InProgress);
                }
                slot.phase.apply(Event::Cancel)?;
                slot.plan = None;
            }
            slot.checking = true;
        }
        let _check = Check(self, host);
        let at = i64::try_from(self.clock.unix_ms()).unwrap_or(i64::MAX);
        let Ok(lease) = self.leases.lease(host).await else {
            return self
                .preflight
                .failed(
                    host,
                    crate::preflight::Reason::NotConnected,
                    at,
                    Ok(attempted),
                )
                .await
                .map_err(|_| Refusal::ProbeFailed);
        };
        if lease.binding != attempted {
            return Err(Refusal::HostChanged);
        }
        let (result, answers) = self.read_sources(host, &lease).await;
        // A Posix host whose facts were not read, or whose read could not trust its own
        // tools (`bootstrap bad`, which stops before the agent paths), stores nothing of this
        // check's reads: its install sources, and so which answers apply, are unknown. The
        // earlier reads stay stored but no longer match a probe, so no row uses them.
        let sources_read = result.as_ref().is_ok_and(|facts| facts.bootstrap_ok);
        let releases = answers
            .filter(|_| lease.family != OsFamily::Posix || sources_read)
            .map(|answers| latest_releases(answers, result.as_ref().ok(), at));
        let probe_server = result.as_ref().is_ok_and(|facts| !facts.tmux.is_empty());
        let server = if probe_server {
            run::checked_server(host, &lease).await
        } else {
            None
        };
        let binding = lease.binding.clone();
        let inventory = self
            .preflight
            .run_gated(
                host,
                lease.family,
                at,
                lease.binding.clone(),
                &*lease.exec,
                &|inventory| {
                    let prior_server = inventory
                        .tmux_package
                        .as_ref()
                        .and_then(|p| p.server_version.clone());
                    record_agent_sources(inventory, &result);
                    record_package(inventory, &result, at);
                    record_releases(inventory, releases.as_deref());
                    if let Some(package) = inventory.tmux_package.as_mut() {
                        if let Some(server) = &server {
                            package.server_version = server.running().map(str::to_owned);
                        } else if probe_server {
                            package.server_version = prior_server;
                            package.failed = true;
                            package.reason =
                                Some("Could not verify the running tmux server.".into());
                        }
                    }
                    true
                },
            )
            .await
            .map(|(inventory, _)| inventory)
            .map_err(|_| Refusal::ProbeFailed)?;
        let first = result.as_ref().ok();
        Ok(self
            .verify_releases(
                host,
                &lease,
                first,
                releases.as_deref(),
                binding,
                at,
                inventory,
            )
            .await)
    }

    /// The host's facts, read while npm is asked for every checked package's newest
    /// release: the requests need nothing from the host.
    async fn read_sources(
        &self,
        host: &HostRef,
        lease: &InstallLease,
    ) -> (Result<HostFacts, Refusal>, Option<Vec<Answer>>) {
        let facts = async {
            if lease.family == OsFamily::Posix {
                self.read_facts(host, lease).await
            } else {
                Err(Refusal::NoMethod)
            }
        };
        tokio::join!(facts, self.npm_answers())
    }

    /// An answer read through a link is kept only for the copy that link still leads to.
    /// The probe that read the version ran after the facts read, so the answer must be for
    /// the executable that probe found (a later copy on PATH is another file), and the
    /// link is resolved again now, after the probe: an answer whose target changed, or
    /// can't be read, is dropped. Only then is it saved, under the writer lock, to the
    /// check's own stored row. Only a check holding such an answer pays for the second read.
    #[expect(
        clippy::too_many_arguments,
        reason = "the check's own host, lease, reads, binding and time"
    )]
    async fn verify_releases(
        &self,
        host: &HostRef,
        lease: &InstallLease,
        first: Option<&HostFacts>,
        releases: Option<&[(String, Option<LatestRelease>)]>,
        binding: Option<String>,
        at: i64,
        inventory: HostInventory,
    ) -> HostInventory {
        let (Some(first), Some(releases)) = (first, releases) else {
            return inventory;
        };
        let found = |inventory: &HostInventory, cli: &str, path: &str| {
            inventory
                .probe(cli)
                .filter(|p| p.checked_ms == at)
                .and_then(|p| p.data.iter().find(|d| d.name == cli))
                .is_some_and(|d| d.path == path)
        };
        let pending: Vec<(String, LatestRelease)> = releases
            .iter()
            .filter_map(|(cli, read)| {
                let read = read.as_ref()?;
                let path = read.path.as_deref()?;
                found(&inventory, cli, path).then(|| (cli.clone(), read.clone()))
            })
            .collect();
        if pending.is_empty() {
            return inventory;
        }
        let again = self.read_facts(host, lease).await.ok();
        let verified: Vec<(String, LatestRelease)> = pending
            .into_iter()
            .filter(|(cli, _)| {
                let before = first.agent_targets.get(cli);
                let after = again.as_ref().and_then(|f| f.agent_targets.get(cli));
                before.is_some() && before == after
            })
            .collect();
        if verified.is_empty() {
            return inventory;
        }
        let add = |inventory: &mut HostInventory| {
            for (cli, read) in &verified {
                if read
                    .path
                    .as_deref()
                    .is_some_and(|path| found(inventory, cli, path))
                {
                    inventory.agent_latest.insert(cli.clone(), read.clone());
                }
            }
        };
        // Not saved (the host changed, the write failed): the caller gets what is stored.
        self.preflight
            .amend(host, binding.as_deref(), &add, at)
            .await
            .unwrap_or(inventory)
    }

    /// The newest release of every package in `agent_release::checked_packages`, one
    /// request each on every check, whatever the host has, so the requests never tell
    /// which CLIs it has, and a catalog product without a release package adds none. They
    /// need nothing from the host, so they run at once while it is read. `None` when no
    /// registry is wired.
    async fn npm_answers(&self) -> Option<Vec<Answer>> {
        let registry = self.releases.as_ref()?;
        let mut asks = tokio::task::JoinSet::new();
        let mut answers: Vec<Answer> = Vec::new();
        let mut tasks = Vec::new();
        for (product, package) in agent_release::checked_packages() {
            let registry = Arc::clone(registry);
            let task = asks.spawn(async move { registry.latest(&package).await });
            tasks.push(task.id());
            answers.push((
                product,
                package,
                Err("the request did not finish".to_owned()),
            ));
        }
        while let Some(joined) = asks.join_next_with_id().await {
            // A request whose task stopped keeps its failed answer, and the row says so.
            if let Ok((id, answer)) = joined
                && let Some(at) = tasks.iter().position(|task| *task == id)
            {
                answers[at].2 = answer;
            }
        }
        Some(answers)
    }

    pub(super) async fn review_update(
        &self,
        host: &HostRef,
        lease: &InstallLease,
        facts: &HostFacts,
        inventory: &HostInventory,
        manager: PackageManager,
    ) -> Result<Update, Refused> {
        let cached = inventory.tmux_package.as_ref().ok_or(Refusal::NeedsCheck)?;
        let mut now = package_facts(facts, cached.checked_ms);
        now.last_version.clone_from(&cached.last_version);
        now.server_version.clone_from(&cached.server_version);
        if !checks_candidate(manager) || now.reason.is_some() {
            return Err(Refused {
                refusal: Refusal::NoMethod,
                manual: now.instructions,
            });
        }
        if &now != cached || dependency(inventory, "tmux").action != Some(DependencyAction::Update)
        {
            return Err(Refusal::NeedsCheck.into());
        }
        let scanner = self.scanner.as_ref().ok_or(Refusal::ProbeFailed)?;
        let mut request = ExecRequest::new(scanner.argv(lease.family).ok_or(Refusal::NoMethod)?);
        request.max_output = MAX_OUTPUT;
        request.live_only = true;
        let output = tokio::time::timeout(
            crate::inventory::SCAN_TIMEOUT,
            lease.exec.run(host, request),
        )
        .await
        .map_err(|_| Refusal::ProbeFailed)?
        .map_err(|_| Refusal::ProbeFailed)?;
        if output.truncated
            || output.stopped_at_cap
            || output.post_pin_error.is_some()
            || output.stdout.len() > MAX_OUTPUT
        {
            return Err(Refusal::ProbeFailed.into());
        }
        let scan = scanner
            .parse(host, lease.family, &output)
            .map_err(|_| Refusal::ProbeFailed)?;
        if scan.skipped > 0
            || !scan.runtimes.iter().any(|r| {
                r.kind == tauminus_domain::RuntimeKind::Tmux
                    && matches!(r.state, RuntimeState::Running | RuntimeState::NotRunning)
            })
        {
            return Err(Refusal::ProbeFailed.into());
        }
        let mut sessions = Vec::new();
        let mut identities = Vec::new();
        for record in scan.sessions {
            sessions.push(record.session.name);
            let key = record.session.key;
            if &key.host != host || key.kind() != tauminus_domain::RuntimeKind::Tmux {
                return Err(Refusal::ProbeFailed.into());
            }
            identities.push((
                key.instance.as_str().to_owned(),
                key.runtime_id.as_str().to_owned(),
                record.witness,
            ));
        }
        sessions.sort();
        identities.sort();
        Ok(Update {
            installed: now.installed.ok_or(Refusal::NeedsCheck)?,
            candidate: now.candidate.ok_or(Refusal::NeedsCheck)?,
            sessions,
            identities,
        })
    }
}
