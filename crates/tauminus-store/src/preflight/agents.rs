// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The stored form of a host's agent CLI inventory. Products are kept by their stable catalog
//! id and install sources by kind and name; both are read back only as the catalog of this
//! build lists them, so a stored row can never name a source the catalog does not hold for
//! that product.

use serde::{Deserialize, Serialize};
use tauminus_app::state::StateError;
use tauminus_domain::agent_inventory::{
    AgentInstall, AgentInventory, Evidence, Identity, MAX_MATCHES, TargetState, VersionFrom,
    Versioned,
};
use tauminus_domain::agent_product::{AgentProduct, Fact, InstallSource};
use tauminus_domain::preflight::CheckStatus;

#[derive(Serialize, Deserialize)]
struct Stored {
    status: String,
    reason: Option<String>,
    checked_ms: i64,
    observed_ms: Option<i64>,
    installs: Vec<Install>,
}

#[derive(Serialize, Deserialize)]
struct Install {
    /// The confirmed product's id, or none for an inconclusive install.
    product: Option<String>,
    evidence: Option<String>,
    /// The candidates of an inconclusive install.
    #[serde(default)]
    candidates: Vec<String>,
    target: Option<String>,
    state: String,
    paths: Vec<String>,
    /// Where each of `paths` leads, one for each. A row saved before these were kept has
    /// none, and reads as one whose entries' targets were not read.
    #[serde(default)]
    entry_targets: Vec<Option<String>>,
    source: Option<Source>,
    version: Option<String>,
    version_from: Option<String>,
    observed_ms: Option<i64>,
}

#[derive(Serialize, Deserialize)]
struct Source {
    kind: String,
    name: Option<String>,
}

fn status_text(status: CheckStatus) -> &'static str {
    match status {
        CheckStatus::Found => "found",
        CheckStatus::NotFound => "notFound",
        CheckStatus::Unsupported => "unsupported",
        CheckStatus::Failed => "failed",
    }
}

fn state_text(state: TargetState) -> &'static str {
    match state {
        TargetState::Itself => "self",
        TargetState::Resolved => "resolved",
        TargetState::Missing => "missing",
        TargetState::Denied => "denied",
        TargetState::Unknown => "unknown",
    }
}

fn evidence_text(evidence: Evidence) -> &'static str {
    match evidence {
        Evidence::EntryPoint => "entryPoint",
        Evidence::InstallPath => "installPath",
        Evidence::FileMetadata => "fileMetadata",
        Evidence::VersionCommand => "versionCommand",
    }
}

fn from_text(from: VersionFrom) -> &'static str {
    match from {
        VersionFrom::PackageMetadata => "packageMetadata",
        VersionFrom::InstallPath => "installPath",
        VersionFrom::VersionCommand => "versionCommand",
        VersionFrom::FileMetadata => "fileMetadata",
    }
}

fn source_parts(source: InstallSource) -> (&'static str, Option<&'static str>) {
    match source {
        InstallSource::Npm(name) => ("npm", Some(name)),
        InstallSource::HomebrewFormula(name) => ("homebrewFormula", Some(name)),
        InstallSource::HomebrewCask(name) => ("homebrewCask", Some(name)),
        InstallSource::PyPi(name) => ("pypi", Some(name)),
        InstallSource::WinGet(id) => ("winget", Some(id)),
        InstallSource::Vendor => ("vendor", None),
    }
}

/// The section as stored. Refused past the limits the decoder holds, so the app never writes
/// a row whose inventory it would drop on reading.
pub(super) fn encode(inventory: &AgentInventory) -> Result<serde_json::Value, StateError> {
    if inventory.installs.len() > MAX_MATCHES
        || inventory.installs.iter().any(|i| {
            i.paths.is_empty()
                || i.paths.len() > MAX_MATCHES
                || i.entry_targets.len() != i.paths.len()
        })
    {
        return Err(StateError::Corrupt(
            "agent inventory over its limits".to_owned(),
        ));
    }
    let installs = inventory
        .installs
        .iter()
        .map(|install| {
            let (product, evidence, candidates) = match &install.identity {
                Identity::Confirmed { product, by } => (
                    Some(product.id().to_owned()),
                    Some(evidence_text(*by).to_owned()),
                    Vec::new(),
                ),
                Identity::Inconclusive { candidates } => (
                    None,
                    None,
                    candidates.iter().map(|p| p.id().to_owned()).collect(),
                ),
            };
            Install {
                product,
                evidence,
                candidates,
                target: install.target.clone(),
                state: state_text(install.state).to_owned(),
                paths: install.paths.clone(),
                entry_targets: install.entry_targets.clone(),
                source: install.source.known().map(|source| {
                    let (kind, name) = source_parts(source);
                    Source {
                        kind: kind.to_owned(),
                        name: name.map(str::to_owned),
                    }
                }),
                version: install.version.as_ref().map(|v| v.version.clone()),
                version_from: install
                    .version
                    .as_ref()
                    .map(|v| from_text(v.from).to_owned()),
                observed_ms: install.observed_ms,
            }
        })
        .collect();
    serde_json::to_value(Stored {
        status: status_text(inventory.status).to_owned(),
        reason: inventory.reason.clone(),
        checked_ms: inventory.checked_ms,
        observed_ms: inventory.observed_ms,
        installs,
    })
    .map_err(|_| StateError::Corrupt("agent inventory".to_owned()))
}

/// The stored section, or `None` when this build cannot read it whole. An install whose
/// product this catalog does not know is dropped; a stored source the catalog does not list
/// for that product reads as unknown.
pub(super) fn decode(value: serde_json::Value) -> Option<AgentInventory> {
    let stored: Stored = serde_json::from_value(value).ok()?;
    if stored.installs.len() > MAX_MATCHES {
        return None;
    }
    let status = [
        CheckStatus::Found,
        CheckStatus::NotFound,
        CheckStatus::Unsupported,
        CheckStatus::Failed,
    ]
    .into_iter()
    .find(|s| status_text(*s) == stored.status)?;
    let mut installs = Vec::new();
    for install in stored.installs {
        if let Read::Install(install) = install_of(install)? {
            installs.push(install);
        }
    }
    Some(AgentInventory {
        status,
        reason: stored.reason,
        checked_ms: stored.checked_ms,
        observed_ms: stored.observed_ms,
        installs,
    })
}

/// One stored install, as this build reads it.
enum Read {
    Install(AgentInstall),
    /// It names no product this build has: dropped alone.
    UnknownProduct,
}

/// `None`: the section is unreadable.
fn install_of(install: Install) -> Option<Read> {
    if install.paths.is_empty() || install.paths.len() > MAX_MATCHES {
        return None;
    }
    let entry_targets = if install.entry_targets.is_empty() {
        vec![None; install.paths.len()]
    } else if install.entry_targets.len() == install.paths.len() {
        install.entry_targets
    } else {
        return None;
    };
    let state = [
        TargetState::Itself,
        TargetState::Resolved,
        TargetState::Missing,
        TargetState::Denied,
        TargetState::Unknown,
    ]
    .into_iter()
    .find(|s| state_text(*s) == install.state)?;
    let identity = match (&install.product, &install.evidence) {
        (Some(id), Some(evidence)) => {
            let by = [
                Evidence::EntryPoint,
                Evidence::InstallPath,
                Evidence::FileMetadata,
                Evidence::VersionCommand,
            ]
            .into_iter()
            .find(|e| evidence_text(*e) == evidence)?;
            let Some(product) = AgentProduct::from_id(id) else {
                return Some(Read::UnknownProduct);
            };
            Identity::Confirmed { product, by }
        }
        (None, None) => {
            let candidates: Vec<_> = install
                .candidates
                .iter()
                .filter_map(|id| AgentProduct::from_id(id))
                .collect();
            if candidates.is_empty() {
                return Some(Read::UnknownProduct);
            }
            Identity::Inconclusive { candidates }
        }
        _ => return None,
    };
    let source = match (identity.product(), &install.source) {
        (Some(product), Some(stored)) => product
            .profile()
            .installs
            .iter()
            .map(|i| i.source)
            .find(|source| {
                let (kind, name) = source_parts(*source);
                kind == stored.kind && name == stored.name.as_deref()
            })
            .map_or(Fact::Unknown, Fact::Known),
        _ => Fact::Unknown,
    };
    let version = match (install.version, install.version_from) {
        (Some(version), Some(from)) => Some(Versioned {
            version,
            from: [
                VersionFrom::PackageMetadata,
                VersionFrom::InstallPath,
                VersionFrom::VersionCommand,
                VersionFrom::FileMetadata,
            ]
            .into_iter()
            .find(|f| from_text(*f) == from)?,
        }),
        (None, None) => None,
        _ => return None,
    };
    Some(Read::Install(AgentInstall {
        identity,
        target: install.target,
        state,
        paths: install.paths,
        entry_targets,
        source,
        version,
        observed_ms: install.observed_ms,
    }))
}
