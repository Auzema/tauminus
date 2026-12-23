// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The agent CLI installations a host check found, grouped by installation
//! (epic #1042, W4 C1, issue #1057). No I/O.
//!
//! The explicit host check lists every file on the scanned host's `PATH` that
//! bears a catalog command name ([`commands`]) and reads bounded local
//! metadata next to it, without starting it: where a link or an npm shim
//! leads, the `package.json` of the npm package it lands in, the first line
//! of the file it lands on, and on Windows the version resource of a native
//! program. Each such file is a [`PathMatch`]. [`resolve`] turns them into
//! [`AgentInstall`]s:
//!
//! - Matches that lead to the same installation (the same npm package, the
//!   same Homebrew keg or `WinGet` package, else the same file) are one
//!   install, with every path to it kept in `PATH` order, as long as their
//!   command names share a candidate product. A multi-call launcher that
//!   several products' commands lead to (Volta, mise, snap) is one install
//!   per product. Different targets are different installs, even of the
//!   same product and version.
//! - A command name is only a candidate. An install names a product only
//!   with evidence beyond the name ([`Evidence`]); otherwise it stays
//!   [`Identity::Inconclusive`] with the candidates. A shim whose target was
//!   not followed, or a file the catalog has no entry point for, is never
//!   proof of a product by itself, with one exception: a launcher the
//!   catalog lists at the vendor installer's own folder
//!   ([`EntryKind::Launcher`]) is that product, by its own path.
//! - The install source is known only where the metadata names a catalog
//!   install source of that product ([`InstallSource`]); otherwise unknown.
//!   The version says where it came from ([`VersionFrom`]), or is unknown.
//!
//! The inventory is a fact about one host under one login: it lives in that
//! host's [`crate::preflight::HostInventory`] and is dropped with it when the
//! host is repointed. It is read only by an explicit check, never from
//! terminal input, and is separate from foreground observation.
//!
//! Contract for the update advice (#1058), IPC (#1059) and Settings (#1060):
//! an install's `source` and `version` are what this host's metadata proved,
//! and either may be unknown. A source names where the vendor publishes
//! what is installed, not the tool that placed it: an npm package installed
//! globally by npm, pnpm or Bun is `Npm` alike, and a Homebrew keg is its
//! formula or cask even when an npm package lies inside it. That holds under
//! the prefixes the check trusts (`/opt/homebrew`, `/usr/local`,
//! `/home/linuxbrew/.linuxbrew`) for a keg or cask the catalog lists; one
//! elsewhere, or a Nix store copy, has an unknown source and is never `Npm`
//! ([`store_managed`]). Node's own keg (`node`, `node@22`) holds npm's global
//! packages, which stay `Npm`. A Python console script matching an entry
//! point confirms no product on its own; one in a uv tool environment
//! (`uv/tools/<package>/`) is that `PyPI` package's, as the environment's
//! folder names it. A stale install
//! (its `observed_ms` older than the inventory's `checked_ms`) is the last
//! known state of a check that did not conclude. An inconclusive install
//! names no product and grants nothing.

use crate::OsFamily;
use crate::agent_product::{AgentProduct, EntryKind, Fact, InstallSource, candidates};
use crate::preflight::CheckStatus;

/// The most `PATH` matches one check reads. A host with more fails the check
/// rather than listing part of them as if it were all.
pub const MAX_MATCHES: usize = 128;

/// What the check could tell about where a `PATH` entry leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetState {
    /// The entry is the program: no link or shim to follow. Its target is
    /// the same file by its canonical path, when the check could tell.
    Itself,
    /// A link or shim followed to an existing file.
    Resolved,
    /// A link or shim whose target does not exist.
    Missing,
    /// The target, or the entry itself, could not be read.
    Denied,
    /// A shim or link the check could not follow.
    Unknown,
}

impl TargetState {
    /// Whether the target is a file the check could read.
    #[must_use]
    pub const fn readable(self) -> bool {
        matches!(self, Self::Itself | Self::Resolved)
    }
}

/// The `name` and `version` of the npm `package.json` a target lies in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageMeta {
    pub name: String,
    /// A plain version, or `None` when the file has none the parser accepts.
    pub version: Option<String>,
}

/// The product name and version a Windows program's version resource gives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileMeta {
    pub product: String,
    pub version: Option<String>,
}

/// One file on the scanned `PATH` that bears a catalog command name, with the
/// metadata the check read next to it. Every string already passed the
/// check's own filters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathMatch {
    /// The catalog command looked up, lower case, without an extension.
    pub command: String,
    /// The file on `PATH`.
    pub path: String,
    /// Where the entry leads: the path itself for a program file, the link or
    /// shim target otherwise, `None` when it could not be read.
    pub target: Option<String>,
    pub state: TargetState,
    /// What runs the target, from its first line or the shim that starts it.
    pub runner: Option<EntryKind>,
    /// The `package.json` of the npm package the target lies in, when read.
    pub package: Option<PackageMeta>,
    /// The Windows version resource of a native target, when it has one.
    pub file: Option<FileMeta>,
}

/// The existing explicit version check of a product's probe group, for the
/// path it ran (`claude --version` and the like).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExplicitCheck<'a> {
    pub product: AgentProduct,
    pub path: &'a str,
    /// The version its banner gave, when it gave one.
    pub version: Option<&'a str>,
    /// Whether that banner names the product (`2.1.0 (Claude Code)`). A
    /// bare version, which some products print, proves only that some
    /// program printed a version: it can give a confirmed install its
    /// version, never its identity.
    pub names_product: bool,
}

/// What, beyond the command name, ties an install to a product.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// The target is one of the product's catalog entry points, run the way
    /// the catalog says.
    EntryPoint,
    /// The target lies in a Homebrew keg or cask, a `WinGet` package, or a
    /// uv tool environment of a `PyPI` package, that the catalog lists for the
    /// product.
    InstallPath,
    /// A Windows version resource names the product.
    FileMetadata,
    /// The product's own explicit version check ran this path and answered.
    VersionCommand,
}

/// Which product an install is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Identity {
    Confirmed {
        product: AgentProduct,
        by: Evidence,
    },
    /// Only command names matched: every product they could be, in catalog
    /// order. Never a product.
    Inconclusive {
        candidates: Vec<AgentProduct>,
    },
}

impl Identity {
    /// The product, when evidence confirms one.
    #[must_use]
    pub fn product(&self) -> Option<AgentProduct> {
        match self {
            Self::Confirmed { product, .. } => Some(*product),
            Self::Inconclusive { .. } => None,
        }
    }
}

/// Where an install's version was read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionFrom {
    /// The `package.json` of the npm package that is the install source.
    PackageMetadata,
    /// The Homebrew keg or cask directory, or the release directory of the
    /// vendor's installer, that is the install source.
    InstallPath,
    /// The explicit version check of the product (its banner).
    VersionCommand,
    /// A Windows version resource.
    FileMetadata,
}

/// A version and where it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Versioned {
    pub version: String,
    pub from: VersionFrom,
}

/// One installation on a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInstall {
    pub identity: Identity,
    /// The file the first path leads to, when it could be read.
    pub target: Option<String>,
    pub state: TargetState,
    /// Every `PATH` entry that leads to this install, in `PATH` order. The
    /// first is the one a shell runs by that name.
    pub paths: Vec<String>,
    /// Where each of `paths` leads, one for each, in the same order: the
    /// file the check read there (the link or shim target, or the program
    /// itself), or `None` where its target was missing, denied or not
    /// followed. `target` is the best-read entry's; a grant for one entry
    /// binds that entry's own ([`AgentInstall::target_of`], #1136).
    pub entry_targets: Vec<Option<String>>,
    /// The catalog install source the metadata proved, else unknown.
    pub source: Fact<InstallSource>,
    /// `None`: the version is unknown.
    pub version: Option<Versioned>,
    /// When this install was last read. Older than the inventory's
    /// `checked_ms` means stale: kept from a check that did conclude.
    pub observed_ms: Option<i64>,
}

impl AgentInstall {
    /// The file the entry `path`, one of `paths`, leads to, when the check
    /// read it there. Never another entry's target: two shims of one
    /// package can lead to different files (#1136).
    #[must_use]
    pub fn target_of(&self, path: &str, family: OsFamily) -> Option<&str> {
        if self.entry_targets.len() != self.paths.len() {
            return None;
        }
        self.paths
            .iter()
            .zip(&self.entry_targets)
            .find(|(entry, _)| same_path(entry, path, family))
            .and_then(|(_, target)| target.as_deref())
    }
}

/// The agent CLI installations of one host, as its last check left them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentInventory {
    /// `Found` or `NotFound` for a check that concluded; `Failed` or
    /// `Unsupported` keep the installs of the last one that did.
    pub status: CheckStatus,
    pub reason: Option<String>,
    pub checked_ms: i64,
    /// When the installs were last read in full.
    pub observed_ms: Option<i64>,
    pub installs: Vec<AgentInstall>,
}

impl AgentInventory {
    /// The installs evidence ties to `product`.
    pub fn installs_of(&self, product: AgentProduct) -> impl Iterator<Item = &AgentInstall> {
        self.installs
            .iter()
            .filter(move |install| install.identity.product() == Some(product))
    }

    /// Whether `install` was not read by the last check.
    #[must_use]
    pub fn is_stale(&self, install: &AgentInstall) -> bool {
        install.observed_ms != Some(self.checked_ms)
    }
}

/// Every catalog command, once, in catalog order: the names the check looks
/// up on `PATH`. Each is lower-case ASCII letters, digits and hyphens.
#[must_use]
pub fn commands() -> Vec<&'static str> {
    let mut all: Vec<&'static str> = Vec::new();
    for product in AgentProduct::ALL {
        for alias in product.profile().aliases {
            if !all.contains(&alias.command) {
                all.push(alias.command);
            }
        }
    }
    all
}

/// Groups `PATH` matches into installs and names each one's product, source
/// and version. `explicit` are this check's own explicit version checks; a
/// check from an earlier run must not be passed. O(m² + m·c) for m matches
/// and c catalog entries; m is at most [`MAX_MATCHES`].
#[must_use]
pub fn resolve(
    matches: &[PathMatch],
    explicit: &[ExplicitCheck<'_>],
    family: OsFamily,
) -> Vec<AgentInstall> {
    let mut groups: Vec<(String, Vec<AgentProduct>, Vec<&PathMatch>)> = Vec::new();
    for found in matches {
        let key = install_key(found, family);
        let products: Vec<_> = candidates(&found.command).map(|c| c.product).collect();
        // One launcher that commands of unrelated products lead to is not one install.
        let group = groups
            .iter_mut()
            .find(|(k, names, _)| *k == key && products.iter().any(|p| names.contains(p)));
        match group {
            Some((_, names, members)) => {
                for product in products {
                    if !names.contains(&product) {
                        names.push(product);
                    }
                }
                if !members
                    .iter()
                    .any(|m| same_path(&m.path, &found.path, family))
                {
                    members.push(found);
                }
            }
            None => groups.push((key, products, vec![found])),
        }
    }
    groups
        .into_iter()
        .map(|(_, _, members)| install(&members, explicit, family))
        .collect()
}

fn install(
    members: &[&PathMatch],
    explicit: &[ExplicitCheck<'_>],
    family: OsFamily,
) -> AgentInstall {
    // The member the check read best decides the target: a readable one first.
    let best = members
        .iter()
        .copied()
        .min_by_key(|m| state_rank(m.state))
        .unwrap_or(members[0]);
    let paths: Vec<String> = members.iter().map(|m| m.path.clone()).collect();
    // Each entry's own target, only where the check could read it.
    let entry_targets: Vec<Option<String>> = members
        .iter()
        .map(|m| m.target.clone().filter(|_| m.state.readable()))
        .collect();
    let mut names: Vec<AgentProduct> = Vec::new();
    for m in members {
        for candidate in candidates(&m.command) {
            if !names.contains(&candidate.product) {
                names.push(candidate.product);
            }
        }
    }
    names.sort();
    let ran = |product: AgentProduct| {
        explicit.iter().find(|check| {
            check.product == product && paths.iter().any(|p| same_path(p, check.path, family))
        })
    };
    let target = best.target.as_deref().filter(|_| best.state.readable());
    let (identity, source, from_source) = identify(best, target, &names, &ran);
    let product = identity.product();
    let version = from_source
        .or_else(|| {
            let check = ran(product?)?;
            Some(Versioned {
                version: check.version?.to_owned(),
                from: VersionFrom::VersionCommand,
            })
        })
        .or_else(|| {
            // Only a resource that names the product gives its version.
            let file = best
                .file
                .as_ref()
                .filter(|file| product.is_some_and(|p| p.name() == file.product))?;
            Some(Versioned {
                version: file.version.clone()?,
                from: VersionFrom::FileMetadata,
            })
        });
    AgentInstall {
        identity,
        target: best.target.clone(),
        state: best.state,
        paths,
        entry_targets,
        source,
        version,
        observed_ms: None,
    }
}

/// The identity, source and source-bound version of an install, by the
/// strongest evidence its metadata gives.
fn identify<'a>(
    best: &PathMatch,
    target: Option<&str>,
    names: &[AgentProduct],
    ran: &dyn Fn(AgentProduct) -> Option<&'a ExplicitCheck<'a>>,
) -> (Identity, Fact<InstallSource>, Option<Versioned>) {
    let confirmed = |product, by| Identity::Confirmed { product, by };
    // A vendor launcher the check did not follow is named by its own path: the folder is
    // the vendor installer's, and nothing else of that product's lies there.
    if target.is_none()
        && best.state == TargetState::Unknown
        && let [product] = launchers(&best.path, names)[..]
    {
        let vendor = product
            .profile()
            .installs
            .iter()
            .any(|install| install.source == InstallSource::Vendor);
        let source = if vendor {
            Fact::Known(InstallSource::Vendor)
        } else {
            Fact::Unknown
        };
        return (confirmed(product, Evidence::EntryPoint), source, None);
    }
    // A Python console script names no package: any one of that name in a virtual
    // environment matches it. Such a match stays a candidate, never proof.
    if let (Some(target), Some(runner)) = (target, best.runner)
        && runner != EntryKind::Python
    {
        let products: Vec<_> = crate::agent_product::by_entry_point(target, runner).collect();
        if let [product] = products[..] {
            let released = product
                .profile()
                .entry_points
                .known()
                .unwrap_or_default()
                .iter()
                .filter(|entry| entry.kind == runner)
                .find_map(|entry| entry.version(target));
            let (source, version) = match released {
                Some(release) => vendor_source(product, release),
                // A Homebrew formula may install an npm package in its keg: the keg is the
                // source, whatever package lies inside it. A keg-only Node's own global
                // packages are npm's.
                None if in_brew_room(target) && !in_node_keg(target) => {
                    install_path(target, &[product])
                        .map_or((Fact::Unknown, None), |(_, source, version)| {
                            (source, version)
                        })
                }
                // The Nix store, or a keg under a prefix the check does not trust: the
                // store manages the copy, and its source is not known.
                None if store_managed(target) => (Fact::Unknown, None),
                // A WinGet package's own folder holding the entry point
                // names its package as the source.
                None => install_path(target, &[product])
                    .filter(|(_, source, _)| {
                        matches!(source, Fact::Known(InstallSource::WinGet(_)))
                    })
                    .map_or_else(
                        || npm_source(product, target, best.package.as_ref()),
                        |(_, source, version)| (source, version),
                    ),
            };
            return (confirmed(product, Evidence::EntryPoint), source, version);
        }
    }
    if let Some(target) = target
        && let Some((product, source, version)) = install_path(target, names)
    {
        return (confirmed(product, Evidence::InstallPath), source, version);
    }
    if let Some(file) = best.file.as_ref().filter(|_| best.state.readable()) {
        let by_resource: Vec<_> = names
            .iter()
            .copied()
            .filter(|p| p.name() == file.product)
            .collect();
        if let [product] = by_resource[..] {
            return (
                confirmed(product, Evidence::FileMetadata),
                Fact::Unknown,
                None,
            );
        }
    }
    // The check must have answered with the product's banner: a path it ran without one
    // proves nothing.
    let checked: Vec<_> = names
        .iter()
        .copied()
        .filter(|&p| ran(p).is_some_and(|check| check.names_product && check.version.is_some()))
        .collect();
    if let [product] = checked[..] {
        return (
            confirmed(product, Evidence::VersionCommand),
            Fact::Unknown,
            None,
        );
    }
    (
        Identity::Inconclusive {
            candidates: names.to_vec(),
        },
        Fact::Unknown,
        None,
    )
}

/// The npm source of a target that is `product`'s entry point: known only
/// when the package's own `package.json` names the package the entry point
/// lies in, the catalog lists that package for the product, and the package
/// is not nested inside another one (whose own channel would decide its
/// version). Its version then comes from that file.
fn npm_source(
    product: AgentProduct,
    target: &str,
    package: Option<&PackageMeta>,
) -> (Fact<InstallSource>, Option<Versioned>) {
    let Some(name) = npm_package(target) else {
        return (Fact::Unknown, None);
    };
    let listed = product
        .profile()
        .installs
        .iter()
        .find_map(|i| match i.source {
            InstallSource::Npm(listed) if listed == name => Some(i.source),
            _ => None,
        });
    match (listed, package) {
        (Some(source), Some(meta)) if meta.name == name && !nested_package(target) => (
            Fact::Known(source),
            meta.version.clone().map(|version| Versioned {
                version,
                from: VersionFrom::PackageMetadata,
            }),
        ),
        _ => (Fact::Unknown, None),
    }
}

/// The source of a target in a versioned entry point: the product's own
/// installer (where the catalog lists one), with the release the layout
/// names as its version.
fn vendor_source(product: AgentProduct, release: &str) -> (Fact<InstallSource>, Option<Versioned>) {
    let vendor = product
        .profile()
        .installs
        .iter()
        .any(|install| install.source == InstallSource::Vendor);
    (
        if vendor {
            Fact::Known(InstallSource::Vendor)
        } else {
            Fact::Unknown
        },
        Some(Versioned {
            version: release.to_owned(),
            from: VersionFrom::InstallPath,
        }),
    )
}

/// The npm package a path lies in: the components after its last
/// `node_modules`, one or, for a scope, two.
fn npm_package(path: &str) -> Option<String> {
    let parts: Vec<&str> = path.split(['/', '\\']).collect();
    let at = parts.iter().rposition(|p| *p == "node_modules")?;
    let first = parts.get(at + 1)?;
    if first.starts_with('@') {
        let second = parts.get(at + 2)?;
        // A package has a file below it: `@scope/name` alone is a directory.
        parts.get(at + 3)?;
        Some(format!("{first}/{second}"))
    } else {
        parts.get(at + 2)?;
        Some((*first).to_owned())
    }
}

/// Whether the package a path lies in sits inside another package's
/// `node_modules`, so that the outer package's channel decides its version.
/// Only a package path between the two `node_modules` counts: one name, or
/// a scope and a name, neither starting with a dot. So a package manager's
/// own store (pnpm's `.pnpm`, Bun's `.bun`, Yarn's `.store`) or a prefix
/// under a folder named `node_modules` is not nesting. The one
/// rule for this: the update advice's npm source (`agent_release::npm_source_at`)
/// follows it too, so a nested copy is npm's in neither.
#[must_use]
pub fn nested_package(path: &str) -> bool {
    let parts: Vec<&str> = path.split(['/', '\\']).collect();
    let mut at = parts
        .iter()
        .enumerate()
        .filter(|(_, p)| **p == "node_modules")
        .map(|(i, _)| i)
        .rev();
    let (Some(last), Some(before)) = (at.next(), at.next()) else {
        return false;
    };
    let named = |part: &&str| !part.is_empty() && !part.starts_with('.');
    match &parts[before + 1..last] {
        [name] => named(name) && !name.starts_with('@'),
        [scope, name] => scope.starts_with('@') && scope.len() > 1 && named(name),
        _ => false,
    }
}

/// The Homebrew prefixes whose Cellar and Caskroom the check trusts, as the
/// install facts read does.
const BREW_PREFIXES: [&str; 3] = [
    "/opt/homebrew/",
    "/usr/local/",
    "/home/linuxbrew/.linuxbrew/",
];

/// Whether `target` lies in a trusted Homebrew Cellar or Caskroom.
fn in_brew_room(target: &str) -> bool {
    BREW_PREFIXES.iter().any(|prefix| {
        target
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with("Cellar/") || rest.starts_with("Caskroom/"))
    })
}

/// A store that manages a copy, whatever package lies inside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Store {
    /// The Nix store (`/nix/store/...`).
    Nix,
    /// A Homebrew keg (`.../Cellar/<keg>/...`) other than Node's own.
    HomebrewKeg,
    /// A Homebrew cask (`.../Caskroom/<cask>/...`).
    HomebrewCask,
}

/// The store that manages the copy at `target`, under any prefix: the Nix
/// store, a Homebrew cask (`.../Caskroom/<cask>/...`), or a Homebrew keg
/// (`.../Cellar/<keg>/...`) other than Node's own (`node`, `node@22`), whose
/// global `node_modules` a keg-only Node's npm installs into. Such a copy is
/// never npm's, even when an npm package lies inside it, so its release is
/// the store's, not the registry's. This is the one rule for it: the
/// inventory's sources, the update advice's npm source
/// (`agent_release::npm_source_at`) and the layout a dependency row shows
/// all follow it. The first `Cellar` or `Caskroom` component decides.
#[must_use]
pub fn managing_store(target: &str) -> Option<Store> {
    if target.starts_with("/nix/store/") {
        return Some(Store::Nix);
    }
    let parts: Vec<&str> = target.split('/').collect();
    let (room, name) = parts.windows(2).find_map(|pair| match pair {
        [room @ ("Cellar" | "Caskroom"), name] => Some((*room, *name)),
        _ => None,
    })?;
    if name.is_empty() {
        return None;
    }
    match room {
        "Caskroom" => Some(Store::HomebrewCask),
        _ if name == "node" || name.starts_with("node@") => None,
        _ => Some(Store::HomebrewKeg),
    }
}

/// Whether a store manages the copy at `target` ([`managing_store`]).
#[must_use]
pub fn store_managed(target: &str) -> bool {
    managing_store(target).is_some()
}

/// Whether `target` lies in a Homebrew Node keg (`node`, `node@22`), whose
/// global `node_modules` a keg-only Node's npm installs into.
fn in_node_keg(target: &str) -> bool {
    BREW_PREFIXES.iter().any(|prefix| {
        target
            .strip_prefix(prefix)
            .and_then(|rest| rest.strip_prefix("Cellar/"))
            .and_then(|rest| rest.split('/').next())
            .is_some_and(|keg| keg == "node" || keg.starts_with("node@"))
    })
}

/// The product whose catalog Homebrew formula or cask, or `WinGet` package,
/// holds `target`, among `names`. A Homebrew version comes from the keg or
/// cask directory.
fn install_path(
    target: &str,
    names: &[AgentProduct],
) -> Option<(AgentProduct, Fact<InstallSource>, Option<Versioned>)> {
    let found: Vec<_> = names
        .iter()
        .filter_map(|&product| {
            product.profile().installs.iter().find_map(|install| {
                let version = match install.source {
                    InstallSource::HomebrewFormula(name) => {
                        keg_version(brew(target, "Cellar", name)?)
                    }
                    InstallSource::HomebrewCask(name) => {
                        keg_version(brew(target, "Caskroom", name)?)
                    }
                    InstallSource::WinGet(id) => winget(target, id).then_some(None)?,
                    InstallSource::PyPi(name) => uv_tool(target, name).then_some(None)?,
                    _ => return None,
                };
                let version = version.map(|version| Versioned {
                    version,
                    from: VersionFrom::InstallPath,
                });
                Some((product, Fact::Known(install.source), version))
            })
        })
        .collect();
    match <[_; 1]>::try_from(found) {
        Ok([one]) => Some(one),
        Err(_) => None,
    }
}

/// The version directory when `target` lies in `<prefix><room>/<name>/<version>/`,
/// where `name` is the last component of the formula or cask (`tap/omp`
/// installs `omp`).
fn brew<'a>(target: &'a str, room: &str, name: &str) -> Option<&'a str> {
    let short = name.rsplit('/').next()?;
    let rest = BREW_PREFIXES.iter().find_map(|prefix| {
        target
            .strip_prefix(prefix)?
            .strip_prefix(room)?
            .strip_prefix('/')
    })?;
    let mut parts = rest.split('/');
    (parts.next()? == short).then_some(())?;
    let version = parts.next()?;
    parts.next()?;
    Some(version)
}

/// A keg or cask directory's version, when it is a plain one.
fn keg_version(directory: &str) -> Option<String> {
    plain_version(directory).then(|| directory.to_owned())
}

/// The candidate products with a launcher at the end of `path`
/// ([`EntryKind::Launcher`]), in catalog order.
fn launchers(path: &str, names: &[AgentProduct]) -> Vec<AgentProduct> {
    crate::agent_product::by_entry_point(path, EntryKind::Launcher)
        .filter(|product| names.contains(product))
        .collect()
}

/// Whether `target` lies in the uv tool environment of the `PyPI` package
/// `name`: `.../uv/tools/<name>/...`, the folder named as `PyPI` normalizes
/// the package's name. uv puts it under `%APPDATA%\uv\tools` on Windows
/// and `~/.local/share/uv/tools` elsewhere.
fn uv_tool(target: &str, name: &str) -> bool {
    let parts: Vec<&str> = target.split(['/', '\\']).collect();
    parts.windows(4).any(|w| {
        w[0].eq_ignore_ascii_case("uv")
            && w[1].eq_ignore_ascii_case("tools")
            && pypi_normal(w[2]) == pypi_normal(name)
            && !w[3].is_empty()
    })
}

/// A `PyPI` project name as the index compares it: lower case, with every
/// run of `-`, `_` and `.` one `-`.
fn pypi_normal(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '-' | '_' | '.') {
            if !out.ends_with('-') {
                out.push('-');
            }
        } else {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}

/// Whether `target` lies in a `WinGet` package directory of `id`:
/// `...\Microsoft\WinGet\Packages\<id>_<source>\`.
fn winget(target: &str, id: &str) -> bool {
    let parts: Vec<&str> = target.split(['/', '\\']).collect();
    parts.windows(4).any(|w| {
        w[0].eq_ignore_ascii_case("Microsoft")
            && w[1].eq_ignore_ascii_case("WinGet")
            && w[2].eq_ignore_ascii_case("Packages")
            && w[3]
                .get(..id.len() + 1)
                .is_some_and(|head| head.eq_ignore_ascii_case(&format!("{id}_")))
    })
}

/// A dotted version of two to four numbers with an optional pre-release or
/// build suffix of letters, digits, dots, hyphens and pluses: the shape a
/// keg directory holds.
fn plain_version(text: &str) -> bool {
    let core_end = text.find(['-', '+']).unwrap_or(text.len());
    let core: Vec<&str> = text[..core_end].split('.').collect();
    text.len() <= 64
        && (2..=4).contains(&core.len())
        && core
            .iter()
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && text[core_end..]
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
}

/// What one installation is keyed by: the npm package, Homebrew keg or cask
/// version, or `WinGet` package its target lies in; else the target; else,
/// when the target is unknown, the path itself.
fn install_key(found: &PathMatch, family: OsFamily) -> String {
    let Some(target) = found.target.as_deref() else {
        // A vendor's launchers in its own folder (`cursor-agent` and `agent`, each a `.cmd`
        // and a `.ps1`) start one installation.
        let path = normal(&found.path, family);
        let launcher = found.state == TargetState::Unknown
            && crate::agent_product::by_entry_point(&found.path, EntryKind::Launcher)
                .next()
                .is_some();
        return match path.rsplit_once('/') {
            Some((folder, _)) if launcher => format!("{folder}/<launchers>"),
            _ => path,
        };
    };
    let normal_target = normal(target, family);
    let parts: Vec<&str> = normal_target.split('/').collect();
    // How many components after the marker name the installation.
    let root = |at: usize, depth: usize| (parts.len() > at + depth).then_some(at + depth);
    let brewed = BREW_PREFIXES.iter().any(|p| normal_target.starts_with(p));
    let cut = if let Some(at) = parts.iter().rposition(|p| *p == "node_modules") {
        // `node_modules/<name>` or `node_modules/@<scope>/<name>`.
        let scoped = parts.get(at + 1).is_some_and(|p| p.starts_with('@'));
        root(at, if scoped { 3 } else { 2 })
    } else if let Some(at) = parts
        .iter()
        .position(|p| brewed && (*p == "Cellar" || *p == "Caskroom"))
    {
        // `Cellar/<name>/<version>`, `Caskroom/<name>/<version>`.
        root(at, 3)
    } else if let Some(at) = parts
        .windows(2)
        .position(|w| w[0].eq_ignore_ascii_case("winget") && w[1].eq_ignore_ascii_case("packages"))
    {
        // `WinGet/Packages/<id>_<source>`.
        root(at + 1, 2)
    } else if let Some(at) = parts
        .windows(2)
        .position(|w| w[0].eq_ignore_ascii_case("uv") && w[1].eq_ignore_ascii_case("tools"))
    {
        // `uv/tools/<package>`.
        root(at, 3)
    } else {
        None
    };
    cut.map_or(normal_target.clone(), |cut| parts[..cut].join("/"))
}

/// A path as the check compares it: on Windows with `/` and in lower case,
/// as its file systems compare names, and on both with repeated separators
/// collapsed, as a shell that joins a `PATH` entry ending in `/` with a name
/// spells it (`/bin//claude`).
fn normal(path: &str, family: OsFamily) -> String {
    let path = match family {
        OsFamily::Windows => path.replace('\\', "/").to_lowercase(),
        OsFamily::Posix => path.to_owned(),
    };
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if !(c == '/' && out.ends_with('/')) {
            out.push(c);
        }
    }
    out
}

/// Whether two spellings name the same path on `family`, as the inventory
/// groups them: separators and case on Windows, doubled separators on both.
#[must_use]
pub fn same_path(a: &str, b: &str, family: OsFamily) -> bool {
    normal(a, family) == normal(b, family)
}

fn state_rank(state: TargetState) -> u8 {
    match state {
        TargetState::Itself | TargetState::Resolved => 0,
        TargetState::Denied => 1,
        TargetState::Missing => 2,
        TargetState::Unknown => 3,
    }
}

#[cfg(test)]
mod tests;
