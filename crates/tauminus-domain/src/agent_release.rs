// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Which npm package names the newest release of an agent CLI, and how an
//! installed version compares with it (spec 22.3). No I/O.
//!
//! The installed version is the CLI's own `--version` text, read by the host
//! check ("2.1.4 (Claude Code)", "codex-cli 0.9.0"). Only its leading release
//! numbers are compared, so a wording around them changes nothing. A text with
//! no numbers, or a registry answer that is not a plain version, compares as
//! unknown rather than as newer or older.

use std::cmp::Ordering;

use crate::agent_product::{AgentProduct, Key};

/// The agent CLIs the host check looks for, by their probe group
/// ([`Key::ProbeGroup`]).
pub const AGENT_CLIS: [&str; 4] = ["claude", "codex", "opencode", "gemini"];

/// The longest version a registry answer may give.
pub const MAX_RELEASE: usize = 64;

/// The npm package whose newest release an installed CLI follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CliPackage {
    pub name: &'static str,
}

/// The package a CLI installed from `source` follows, from the product
/// catalog's release package for the probe group `cli`. `source` is the package
/// layout the host check identified ("Node package", "Homebrew Cellar", "Nix
/// store"), or `None` when it identified none. A Nix store or Homebrew formula
/// copy follows its own channel, whose versions npm does not name: none. Any
/// other copy, a native installer's or a Homebrew cask's included, is
/// published with the npm release's version.
#[must_use]
pub fn package_for(cli: &str, source: Option<&str>) -> Option<CliPackage> {
    if matches!(source, Some("Nix store" | "Homebrew Cellar")) {
        return None;
    }
    let product = AgentProduct::from_key(Key::ProbeGroup, cli)?;
    let name = product.profile().keys.release_package?;
    Some(CliPackage { name })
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
mod tests {
    use super::*;

    #[test]
    fn each_cli_follows_its_npm_release_unless_its_store_has_its_own_channel() {
        let name = |cli, source| package_for(cli, source).map(|p| p.name);
        assert_eq!(name("claude", None), Some("@anthropic-ai/claude-code"));
        assert_eq!(name("codex", Some("Node package")), Some("@openai/codex"));
        assert_eq!(name("opencode", None), Some("opencode-ai"));
        assert_eq!(name("gemini", None), Some("@google/gemini-cli"));
        assert_eq!(name("codex", Some("Homebrew Cellar")), None);
        assert_eq!(name("gemini", Some("Nix store")), None);
        assert_eq!(name("tmux", None), None);
        // Probe groups only: a product id is another key space.
        assert_eq!(name("claude-code", None), None);
        assert_eq!(name("hermes", None), None);
    }

    #[test]
    fn the_checked_clis_are_the_catalogs_probe_groups() {
        let groups: Vec<_> = AgentProduct::ALL
            .into_iter()
            .filter_map(|product| product.key(Key::ProbeGroup))
            .collect();
        assert_eq!(groups, AGENT_CLIS);
    }

    #[test]
    fn a_registry_answer_is_kept_only_as_a_plain_version() {
        assert_eq!(release(" 2.1.4\n"), Some("2.1.4"));
        assert_eq!(
            release("1.0.0-beta.2+build.7"),
            Some("1.0.0-beta.2+build.7")
        );
        for bad in [
            "",
            "v2.1.4",
            "2.1.4 rm -rf",
            "2.1.4\u{1b}[31m",
            &"9".repeat(65),
        ] {
            assert_eq!(release(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn versions_compare_by_their_release_numbers_whatever_words_surround_them() {
        assert_eq!(
            compare("2.1.4 (Claude Code)", "2.1.5"),
            Some(Ordering::Less)
        );
        assert_eq!(
            compare("codex-cli 0.10.0", "0.9.9"),
            Some(Ordering::Greater)
        );
        assert_eq!(compare("1.2", "1.2.0"), Some(Ordering::Equal));
        assert_eq!(compare("0.3.12", "0.3.12"), Some(Ordering::Equal));
        assert_eq!(compare("2.10.0", "2.9.0"), Some(Ordering::Greater));
        assert_eq!(compare("dev build", "1.0.0"), None);
        assert_eq!(compare("1.0.0", "latest"), None);
        // A pre-release is older than the release of the same numbers.
        assert_eq!(compare("2.1.5-beta.1", "2.1.5"), Some(Ordering::Less));
        assert_eq!(compare("2.1.5", "2.1.6-rc.1"), Some(Ordering::Less));
        assert_eq!(compare("2.1.5", "2.1.5-rc.1"), Some(Ordering::Greater));
        assert_eq!(compare("0.9.0-preview.0", "0.9.0"), Some(Ordering::Less));
        assert_eq!(
            compare("codex-cli 0.47.0-alpha.2", "0.47.0"),
            Some(Ordering::Less)
        );
        assert_eq!(compare("2.1.4", "2.1.4+build.9"), Some(Ordering::Equal));
        // Two pre-releases of the same numbers: their tags are not compared.
        assert_eq!(compare("1.0.0-beta (build 7)", "1.0.0-beta.2"), None);
        assert_eq!(compare("codex-cli 0.47.0-alpha.2", "0.48.0-beta.1"), None);
        assert_eq!(compare("0.48.0-beta.1", "0.47.0-alpha.2"), None);
    }
}
