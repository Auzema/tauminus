// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a host has of the agent CLIs, against the newest release of each (spec 22.3).
//!
//! A row keeps two things apart: what the host has (the probe, and the install source the
//! facts read resolved for it, until host inventory resolves sources itself), and which
//! release read can judge that copy (`agent_release`).

use super::{Arc, HostFacts, HostInstalls, HostRef, InstallLease, Mutex, OsFamily, Refusal, facts};
use crate::state::StateError;
use std::collections::HashSet;
use std::sync::PoisonError;
use tauminus_domain::agent_inventory::{VersionFrom, Versioned};
use tauminus_domain::agent_product::{AgentProduct, Fact, InstallSource, Key};
use tauminus_domain::agent_release::{self, Advice, ChannelRead, CliPackage, Installation};
use tauminus_domain::preflight::{CheckStatus, HostInventory, LatestRelease, ProbeResult};

/// One registry answer of a dependency check: the product, the package asked for, and
/// the answer or why there is none.
type Answer = (AgentProduct, CliPackage, Result<String, String>);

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

#[derive(Debug, PartialEq, Eq)]
pub struct HostDependency {
    pub id: &'static str,
    pub status: DependencyStatus,
    pub version: Option<String>,
    pub available_version: Option<String>,
    pub source: Option<String>,
    pub reason: Option<String>,
    pub instructions: Option<String>,
    pub checked_ms: Option<i64>,
}

/// One row per agent CLI the host check probes, in catalog order.
pub fn dependencies(inventory: &HostInventory) -> Vec<HostDependency> {
    agent_release::probed_clis()
        .map(|(product, cli)| dependency(inventory, product, cli))
        .collect()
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
fn dependency(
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
        reason: probe_reason(probe, status),
        instructions: Some(agent_instructions(product)),
        checked_ms: probe.map(|p| p.checked_ms),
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
/// uncompared. Host inventory takes this over in the follow-up on #1042:
/// <https://github.com/KKloudTarus/tauminus/issues/1042#issuecomment-7953123668>.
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
    // The row's version is what the CLI's own version check printed.
    let version = row.version.clone().map(|version| Versioned {
        version,
        from: VersionFrom::VersionCommand,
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

/// Keeps where each CLI this check probed comes from. A failed read changes nothing.
fn record_sources(inventory: &mut HostInventory, facts: &HostFacts) {
    for (_, id) in agent_release::probed_clis() {
        if !inventory
            .probe(id)
            .is_some_and(|p| matches!(p.status, CheckStatus::Found | CheckStatus::NotFound))
        {
            continue;
        }
        if let Some(source) = facts.agent_sources.get(id) {
            inventory
                .agent_sources
                .insert(id.to_owned(), source.clone());
        } else {
            inventory.agent_sources.remove(id);
        }
    }
}

/// The hosts with a check under way.
pub(super) type Checking = Mutex<HashSet<HostRef>>;

fn checking(hosts: &Checking) -> std::sync::MutexGuard<'_, HashSet<HostRef>> {
    hosts.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Check<'a>(&'a HostInstalls, &'a HostRef);
impl Drop for Check<'_> {
    fn drop(&mut self) {
        checking(&self.0.checking).remove(self.1);
    }
}

impl HostInstalls {
    pub async fn dependency_inventory(&self, host: &HostRef) -> Result<HostInventory, StateError> {
        self.preflight.inventory_get(host).await
    }

    /// Probes the host again and compares its agent CLIs with their newest releases.
    ///
    /// # Errors
    /// [`Refusal::InProgress`] while a check of the host runs, [`Refusal::HostChanged`] when its
    /// endpoint changed, and [`Refusal::ProbeFailed`] when nothing could be stored.
    pub async fn check_dependencies(&self, host: &HostRef) -> Result<HostInventory, Refusal> {
        let attempted = self
            .preflight
            .current_binding(host)
            .await
            .ok_or(Refusal::HostChanged)?;
        if !checking(&self.checking).insert(host.clone()) {
            return Err(Refusal::InProgress);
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
        let sources_read = result.as_ref().is_some_and(|facts| !facts.bootstrap_bad);
        let releases = answers
            .filter(|_| lease.family != OsFamily::Posix || sources_read)
            .map(|answers| latest_releases(answers, result.as_ref(), at));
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
                    if let Some(facts) = &result {
                        record_sources(inventory, facts);
                    }
                    record_releases(inventory, releases.as_deref());
                    true
                },
            )
            .await
            .map(|(inventory, _)| inventory)
            .map_err(|_| Refusal::ProbeFailed)?;
        let first = result.as_ref();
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
    ) -> (Option<HostFacts>, Option<Vec<Answer>>) {
        let facts = async {
            if lease.family == OsFamily::Posix {
                self.read_facts(host, lease).await
            } else {
                None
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
        let again = self.read_facts(host, lease).await;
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
}
