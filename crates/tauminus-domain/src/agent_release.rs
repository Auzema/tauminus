// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Update advice for an installed agent CLI (spec 22.3, epic #1042 W4). No
//! I/O.
//!
//! Three questions are kept apart:
//!
//! - What is installed: an [`Installation`], one copy of a product with the
//!   install source host inventory found for it, the channel it follows, and
//!   its version. Host inventory fills it in once the follow-up on #1042
//!   wires it (<https://github.com/KKloudTarus/tauminus/issues/1042#issuecomment-7953123668>);
//!   a fact it could not verify is [`Fact::Unknown`].
//! - Which registry read can judge that copy: [`release_lookup`]. Only the
//!   product's release package on its npm `latest` channel is ever read, and
//!   [`checked_packages`] is the whole, fixed set an automatic check asks
//!   for, whatever a host has.
//! - What to tell the user: [`advise`]. A copy whose source, package, channel
//!   or version is unknown or does not match the read gets no comparison,
//!   rather than one against another channel's releases.
//!
//! Advice is a status, never an action: Tauminus installs and updates no
//! agent CLI.
//!
//! The installed version is the CLI's own `--version` text ("2.1.4 (Claude
//! Code)", "codex-cli 0.9.0"), or any other version the inventory records
//! ([`Versioned`]), such as a package manifest's. Only its
//! leading release numbers are compared, so a wording around them changes
//! nothing. A text with no numbers, or a registry answer that is not a plain
//! version, compares as unknown rather than as newer or older.

use std::cmp::Ordering;

use crate::agent_inventory::{Versioned, nested_package, store_managed};
use crate::agent_product::{AgentProduct, Channel, Fact, InstallSource, Key};

/// The one channel a release read follows: an npm package's `latest` tag.
const READ_TAG: &str = "latest";

/// The longest version a registry answer may give.
pub const MAX_RELEASE: usize = 64;

/// The npm package whose newest release an installed CLI follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CliPackage {
    pub name: &'static str,
}

/// What update advice needs to know about one installed copy of a product,
/// as host inventory resolved it. A shim or a command name alone proves
/// neither the source nor the channel: those stay unknown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installation {
    pub product: AgentProduct,
    /// Where this copy came from. Always one of the product's catalog
    /// sources when known.
    pub source: Fact<InstallSource>,
    /// The channel this copy follows: the catalog's for its source (see
    /// [`Installation::from_source`]) unless inventory knows another, such as
    /// an npm copy installed from a `next` tag.
    pub channel: Fact<Channel>,
    /// `None` when no version could be read. It says where it was read, as
    /// the inventory records it; every kind compares the same way, by its
    /// leading release numbers.
    pub version: Option<Versioned>,
}

impl Installation {
    /// A copy from `source`, following the channel the catalog records for
    /// that source: unknown when the source is, or when the catalog lists no
    /// such source or no channel for it.
    #[must_use]
    pub fn from_source(
        product: AgentProduct,
        source: Fact<InstallSource>,
        version: Option<Versioned>,
    ) -> Self {
        let channel = source
            .known()
            .map_or(Fact::Unknown, |source| catalog_channel(product, source));
        Self {
            product,
            source,
            channel,
            version,
        }
    }
}

/// The channel the catalog records for `product` installed from `source`:
/// unknown when it lists no such source, or no channel for it.
fn catalog_channel(product: AgentProduct, source: InstallSource) -> Fact<Channel> {
    product
        .profile()
        .installs
        .iter()
        .find(|install| install.source == source)
        .map_or(Fact::Unknown, |install| install.channel)
}

/// The npm source of `product` named `package`: unknown when the catalog
/// lists no such npm source for it. A stored package name maps back to the
/// catalog this way, so a name the catalog no longer lists judges nothing.
#[must_use]
pub fn npm_source(product: AgentProduct, package: &str) -> Fact<InstallSource> {
    product
        .profile()
        .installs
        .iter()
        .find_map(|install| match install.source {
            InstallSource::Npm(name) if name == package => Some(install.source),
            _ => None,
        })
        .map_or(Fact::Unknown, Fact::Known)
}

/// The npm source whose package `path` belongs to, read from the product's
/// catalog entry points: `path` must end with one of them, and that entry
/// point must lie in `node_modules/<package>/` of one of the product's npm
/// sources. Any other path, an unknown entry point included, gives unknown.
/// So does a copy a store manages ([`store_managed`]: the Nix store, a
/// Homebrew keg or cask), which wraps such a file but follows its own
/// channel, and a package nested in another package's `node_modules`
/// ([`nested_package`]), which follows the outer package: the inventory
/// names neither npm's by the same rules. O(e·n) for e entry points and a
/// path of n bytes.
#[must_use]
pub fn npm_source_at(product: AgentProduct, path: &str) -> Fact<InstallSource> {
    if store_managed(path) || nested_package(path) {
        return Fact::Unknown;
    }
    let profile = product.profile();
    let Some(entries) = profile.entry_points.known() else {
        return Fact::Unknown;
    };
    entries
        .iter()
        .filter(|entry| entry.matches(path))
        .find_map(|entry| {
            let rest = entry.path.strip_prefix("node_modules/")?;
            profile
                .installs
                .iter()
                .find_map(|install| match install.source {
                    InstallSource::Npm(name)
                        if rest
                            .strip_prefix(name)
                            .is_some_and(|tail| tail.starts_with('/')) =>
                    {
                        Some(install.source)
                    }
                    _ => None,
                })
        })
        .map_or(Fact::Unknown, Fact::Known)
}

/// The registry read that can judge `installation`, if any: its product's
/// release package, only when the copy comes from that very package and
/// follows its `latest` tag, as the catalog verified. Another package of
/// the same product (`@opencode/cli` against `opencode-ai`), a
/// vendor installer, Homebrew, `WinGet`, or an unknown source or channel
/// gets none.
#[must_use]
pub fn release_lookup(installation: &Installation) -> Option<CliPackage> {
    let package = installation.product.profile().keys.release_package?;
    let source = InstallSource::Npm(package);
    let latest = Fact::Known(Channel::NpmTag(READ_TAG));
    let follows = installation.source == Fact::Known(source)
        && installation.channel == latest
        && catalog_channel(installation.product, source) == latest;
    follows.then_some(CliPackage { name: package })
}

/// Every package an automatic dependency check asks for, with its product,
/// in catalog order: one per product whose catalog names a release package.
/// Fixed by the catalog, so it never depends on what a host has, and a
/// product added without a release package adds no request.
pub fn checked_packages() -> impl Iterator<Item = (AgentProduct, CliPackage)> {
    AgentProduct::ALL.into_iter().filter_map(|product| {
        let package = product.profile().keys.release_package?;
        let copy = Installation::from_source(product, npm_source(product, package), None);
        Some(product).zip(release_lookup(&copy))
    })
}

/// The products whose copies the host check probes, by probe group
/// ([`Key::ProbeGroup`]), in catalog order.
pub fn probed_clis() -> impl Iterator<Item = (AgentProduct, &'static str)> {
    AgentProduct::ALL
        .into_iter()
        .filter_map(|product| Some(product).zip(product.key(Key::ProbeGroup)))
}

/// One registry read: the package asked for and its newest release, or why
/// it could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelRead<'a> {
    pub package: &'a str,
    pub latest: Result<&'a str, &'a str>,
}

/// What a dependency check may say about an installed copy's version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Advice<'a> {
    /// No verified channel judges this copy: its source, package or channel
    /// is unknown, or is not the one read. Nothing is said about releases.
    Unmatched,
    /// The copy's channel could not be read, and why.
    ReadFailed(&'a str),
    /// The installed version is unknown, cannot be ordered against the
    /// release, or is newer than it. Never read as reassurance.
    Inconclusive,
    UpToDate,
    /// The newer release.
    UpdateAvailable(&'a str),
}

/// `installation` against `read`. The read counts only when it is the one
/// [`release_lookup`] names for this copy.
#[must_use]
pub fn advise<'a>(installation: &Installation, read: &ChannelRead<'a>) -> Advice<'a> {
    if release_lookup(installation).is_none_or(|package| package.name != read.package) {
        return Advice::Unmatched;
    }
    let latest = match read.latest {
        Ok(latest) => latest,
        Err(why) => return Advice::ReadFailed(why),
    };
    let standing = installation
        .version
        .as_ref()
        .and_then(|have| compare(&have.version, latest));
    match standing {
        Some(Ordering::Less) => Advice::UpdateAvailable(latest),
        Some(Ordering::Equal) => Advice::UpToDate,
        Some(Ordering::Greater) | None => Advice::Inconclusive,
    }
}

/// A registry's answer when it is a plain version: a digit first, at most
/// [`MAX_RELEASE`] bytes of letters, digits, `.`, `+` and `-`.
#[must_use]
pub fn release(text: &str) -> Option<&str> {
    let text = text.trim();
    (!text.is_empty()
        && text.len() <= MAX_RELEASE
        && text.starts_with(|c: char| c.is_ascii_digit())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+.-".contains(&b)))
    .then_some(text)
}

/// The release numbers at the start of the first run of digits and dots, and
/// whether a pre-release tag (`-` right after them) follows: "2.1.4 (Claude
/// Code)" and "codex-cli 2.1.4" both give `([2, 1, 4], false)`, "2.1.5-beta.1"
/// gives `([2, 1, 5], true)`.
fn numbers(text: &str) -> Option<(Vec<u64>, bool)> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let run = &text[start..];
    let end = run
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(run.len());
    let parts = run[..end]
        .split('.')
        .filter(|part| !part.is_empty())
        .map(|part| part.parse().ok())
        .collect::<Option<Vec<u64>>>()
        .filter(|parts| !parts.is_empty())?;
    Some((parts, run[end..].starts_with('-')))
}

/// How `installed` stands against `latest`: `Less` when a newer release
/// exists. Missing trailing numbers count as zero, and a pre-release comes
/// before the release of the same numbers. `None` when either has no release
/// numbers, or both are pre-releases, which are not ordered against each
/// other.
#[must_use]
pub fn compare(installed: &str, latest: &str) -> Option<Ordering> {
    let ((a, a_pre), (b, b_pre)) = (numbers(installed)?, numbers(latest)?);
    // Two pre-releases are not ordered here, whatever their numbers.
    if a_pre && b_pre {
        return None;
    }
    let len = a.len().max(b.len());
    let at = |v: &[u64], i: usize| v.get(i).copied().unwrap_or(0);
    match (0..len)
        .map(|i| at(&a, i).cmp(&at(&b, i)))
        .find(|o| o.is_ne())
    {
        Some(order) => Some(order),
        // A pre-release is older than its release: `false` (release) sorts after.
        None => Some(b_pre.cmp(&a_pre)),
    }
}

#[cfg(test)]
mod tests;
