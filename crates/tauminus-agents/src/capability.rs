// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The capability matrix (spec 9.1-R5, ADR 0036): per agent CLI, what
//! Tauminus can use of it on a host. A missing capability is unavailable with
//! its reason, never faked. The values are what this build supports, measured
//! in spike `M5-01` for Claude Code and Codex on POSIX hosts (ADR 0037); the
//! other CLIs, and Claude Code hooks on a Windows host, are not measured yet.

use tauminus_domain::OsFamily;
use tauminus_domain::agent_launch::AgentCli;
use tauminus_domain::agent_product::{AgentProduct, Fact, Os, Permit, Platform};
use tauminus_domain::agent_status::Source;

/// Whether a capability can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    Available,
    /// Available on some hosts only, for a host whose OS is not known yet.
    /// The reason names the condition.
    Limited(&'static str),
    /// The CLI has it, and it runs only after the user's yes.
    NeedsConsent(&'static str),
    Unavailable(&'static str),
}

/// What Tauminus can use of one agent CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    pub cli: AgentCli,
    /// Starting it in a terminal with a launch plan.
    pub launch: Support,
    /// The strongest status source a launch has without anyone's yes. With
    /// [`Source::Process`] alone, the status stays Unknown for the whole run
    /// (ADR 0037).
    pub status: Source,
    /// What limits the status source: why it is not the agent's own
    /// hooks, or what the hooks need.
    pub status_note: Option<&'static str>,
    /// Structured events for a chat view (ADR 0036, spec 28).
    pub structured: Support,
    /// Resuming a conversation by its own reference (spec 9.1).
    pub resume: Support,
    /// A hook that runs before each tool call and can block it (ADR 0038).
    pub pre_tool_hook: Support,
}

const NOT_MEASURED: &str = "not measured for this agent yet";
const CUSTOM: &str = "a custom command is not a known agent";

/// What can be used of `cli` on a host of `family`, or on any host when the
/// family is not known yet: then a capability that depends on it is
/// [`Support::Limited`]. O(1).
#[must_use]
pub fn capabilities(cli: AgentCli, family: Option<OsFamily>) -> Capabilities {
    match cli {
        AgentCli::ClaudeCode => claude_code(family),
        AgentCli::Codex => Capabilities {
            cli,
            launch: Support::Available,
            status: Source::Osc7501,
            status_note: Some(
                "Codex runs per-run hooks only with a flag that needs your yes for this host and folder",
            ),
            structured: Support::Available,
            resume: Support::Available,
            pre_tool_hook: Support::NeedsConsent(
                "Codex runs per-run hooks only with --dangerously-bypass-hook-trust, which also runs the hooks of your user and project settings",
            ),
        },
        AgentCli::OpenCode | AgentCli::GeminiCli => Capabilities {
            cli,
            launch: Support::Available,
            status: Source::Process,
            status_note: Some("no hook, status report or screen rule is known for this agent yet"),
            structured: Support::Unavailable(NOT_MEASURED),
            resume: Support::Unavailable(NOT_MEASURED),
            pre_tool_hook: Support::Unavailable(NOT_MEASURED),
        },
        AgentCli::Custom => Capabilities {
            cli,
            launch: Support::Available,
            status: Source::Process,
            status_note: Some("a custom command reports nothing but its process"),
            structured: Support::Unavailable(CUSTOM),
            resume: Support::Unavailable(CUSTOM),
            pre_tool_hook: Support::Unavailable(CUSTOM),
        },
    }
}

/// Claude Code takes its hooks through `--settings` on a POSIX host only:
/// on a Windows host they are not measured, so a launch there plans none.
fn claude_code(family: Option<OsFamily>) -> Capabilities {
    let (status, status_note, pre_tool_hook) = match family {
        Some(OsFamily::Posix) => (
            Source::Hook,
            "hooks report only once the status hook is installed on the host; until then, OSC 7501 and screen rules",
            Support::Available,
        ),
        Some(OsFamily::Windows) => (
            Source::Osc7501,
            "hooks on a Windows host are not measured yet, so OSC 7501 and screen rules report",
            Support::Unavailable("not measured on a Windows host yet"),
        ),
        None => (
            Source::Hook,
            "hooks report on a POSIX host only, once the status hook is installed there; otherwise OSC 7501 and screen rules",
            Support::Limited("POSIX hosts only; not measured on a Windows host yet"),
        ),
    };
    Capabilities {
        cli: AgentCli::ClaudeCode,
        launch: Support::Available,
        status,
        status_note: Some(status_note),
        structured: Support::Available,
        resume: Support::Available,
        pre_tool_hook,
    }
}

/// Every agent's capabilities on a host of `family`, in [`AgentCli::ALL`]
/// order.
#[must_use]
pub fn matrix(family: Option<OsFamily>) -> [Capabilities; AgentCli::ALL.len()] {
    AgentCli::ALL.map(|cli| capabilities(cli, family))
}

/// The system a host runs, as far as its checks know: the catalog states
/// support for Windows, macOS and Linux only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostSystem {
    /// No check has named it yet.
    NotKnown,
    Known(Platform),
    /// A system the catalog states nothing for, such as FreeBSD.
    Other,
}

/// What Tauminus can tell and do about one catalog product on a host (#1059),
/// each fact apart: whether its vendor supports the host's system, which
/// status sources Tauminus reads from it there, whether Tauminus can launch
/// it and whether it compares a copy with its releases. Nothing here is a
/// grant, and none of it comes from what a host has installed: that is the
/// inventory's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProductSupport {
    pub product: AgentProduct,
    /// Native support on the host's system, as the vendor states it.
    pub platform: Support,
    /// The status sources read beyond the process on this host, or why none
    /// is known. A source the capability matrix does not read on the host's
    /// family (Claude Code's hooks on Windows) is left out.
    pub status: Result<Vec<Source>, &'static str>,
    /// What limits those sources on this host, as [`Capabilities::status_note`].
    pub status_note: Option<&'static str>,
    /// Starting it in a terminal: only a product with a launch adapter.
    pub launch: Support,
    /// Comparing an installed copy with its release channel.
    pub update: Support,
}

const NO_ADAPTER: &str = "Tauminus recognizes this agent but cannot start it";
const NO_RELEASE_CHECK: &str = "Tauminus does not compare this agent with its releases";

/// What [`ProductSupport`] says of `product` on a host running `system`. A
/// launch adapter's status sources and launch follow [`capabilities`] for the
/// host's family, so the two answers never disagree. O(n) in the product's
/// status sources.
#[must_use]
pub fn product_support(product: AgentProduct, system: HostSystem) -> ProductSupport {
    let profile = product.profile();
    let family = match system {
        HostSystem::Known(Platform::Windows) => Some(OsFamily::Windows),
        HostSystem::Known(Platform::MacOs | Platform::Linux) => Some(OsFamily::Posix),
        HostSystem::NotKnown | HostSystem::Other => None,
    };
    let adapter = profile
        .launch
        .filter(|_| profile.permits.launch == Permit::Supported)
        .map(|cli| capabilities(cli, family));
    let launch = adapter.map_or(Support::Unavailable(NO_ADAPTER), |caps| caps.launch);
    let update =
        if profile.permits.update == Permit::Supported && profile.keys.release_package.is_some() {
            Support::Available
        } else {
            Support::Unavailable(NO_RELEASE_CHECK)
        };
    let status = match profile.status {
        Fact::Known(sources) => Ok(sources
            .iter()
            .copied()
            .filter(|&source| {
                source != Source::Hook || adapter.is_none_or(|caps| caps.status == Source::Hook)
            })
            .collect()),
        Fact::Unknown => Err(NOT_MEASURED),
    };
    ProductSupport {
        product,
        platform: platform_support(product, system),
        status,
        status_note: adapter.and_then(|caps| caps.status_note),
        launch,
        update,
    }
}

/// Every catalog product's [`ProductSupport`], in catalog order.
#[must_use]
pub fn catalog_support(system: HostSystem) -> [ProductSupport; AgentProduct::ALL.len()] {
    AgentProduct::ALL.map(|product| product_support(product, system))
}

/// Each reason reads as a sentence on its own, so a view prints it without a
/// prefix that would misstate it.
fn platform_support(product: AgentProduct, system: HostSystem) -> Support {
    let platform = match system {
        HostSystem::Known(platform) => platform,
        HostSystem::Other => {
            return Support::Unavailable(
                "its vendor states support for Windows, macOS and Linux only, not this system",
            );
        }
        HostSystem::NotKnown => {
            return Support::Limited(
                if Platform::ALL
                    .into_iter()
                    .all(|p| product.on(p) == Os::Supported)
                {
                    "its vendor supports Windows, macOS and Linux; this host's system is not known yet"
                } else {
                    "its vendor supports some systems only; this host's system is not known yet"
                },
            );
        }
    };
    match (product.on(platform), platform) {
        (Os::Supported, _) => Support::Available,
        (Os::Unsupported, Platform::Windows) => {
            Support::Unavailable("its vendor does not support Windows; WSL is a Linux host")
        }
        (Os::Unsupported, Platform::MacOs) => {
            Support::Unavailable("its vendor does not support macOS")
        }
        (Os::Unsupported, Platform::Linux) => {
            Support::Unavailable("its vendor does not support Linux")
        }
        (Os::Unknown, Platform::Windows) => {
            Support::Unavailable("its vendor does not state native Windows support")
        }
        (Os::Unknown, Platform::MacOs) => {
            Support::Unavailable("its vendor does not state macOS support")
        }
        (Os::Unknown, Platform::Linux) => {
            Support::Unavailable("its vendor does not state Linux support")
        }
    }
}

#[cfg(test)]
mod tests {
    use tauminus_domain::agent_product::{AgentProduct, Fact, Key, Permit};

    use super::*;
    use crate::launch::supervised_args;
    use crate::rules::{BUILT_IN, RuleSet};

    const FAMILIES: [Option<OsFamily>; 3] = [None, Some(OsFamily::Posix), Some(OsFamily::Windows)];

    /// Each product's facts stand apart: a detection-only product is never
    /// launchable or compared with its releases, a launchable one has the
    /// matrix's launch support, and an unsupported or unstated system is
    /// unavailable with its reason, never inferred from anything installed.
    #[test]
    fn product_support_keeps_platform_status_launch_and_update_apart() {
        let systems = [
            HostSystem::NotKnown,
            HostSystem::Other,
            HostSystem::Known(Platform::Windows),
            HostSystem::Known(Platform::MacOs),
            HostSystem::Known(Platform::Linux),
        ];
        for system in systems {
            let rows = catalog_support(system);
            assert_eq!(rows.len(), AgentProduct::ALL.len());
            for (row, product) in rows.iter().zip(AgentProduct::ALL) {
                assert_eq!(row.product, product);
                let profile = product.profile();
                if let Some(cli) = profile.launch {
                    assert_eq!(
                        row.launch,
                        capabilities(cli, family_of(system)).launch,
                        "{product:?}"
                    );
                } else {
                    assert_eq!(row.launch, Support::Unavailable(NO_ADAPTER), "{product:?}");
                    assert_eq!(row.update, Support::Unavailable(NO_RELEASE_CHECK));
                }
                assert_eq!(row.status.is_ok(), profile.status.known().is_some());
                // Never an unexplained answer: Available only where the vendor
                // supports the known system, and every other answer has a reason.
                match (system, &row.platform) {
                    (HostSystem::Known(p), Support::Available) => {
                        assert_eq!(product.on(p), Os::Supported);
                    }
                    (HostSystem::Known(p), Support::Unavailable(reason)) => {
                        assert_ne!(product.on(p), Os::Supported);
                        assert!(reason.starts_with("its vendor"), "{reason}");
                    }
                    (HostSystem::NotKnown, Support::Limited(reason)) => {
                        assert!(reason.ends_with("not known yet"), "{reason}");
                    }
                    (HostSystem::Other, Support::Unavailable(reason)) => {
                        assert!(reason.ends_with("not this system"), "{reason}");
                    }
                    (_, other) => panic!("{product:?} {system:?}: {other:?}"),
                }
            }
        }
        let auggie = product_support(AgentProduct::Auggie, HostSystem::Known(Platform::Windows));
        assert!(matches!(auggie.platform, Support::Unavailable(r) if r.contains("WSL")));
        let claude = product_support(AgentProduct::ClaudeCode, HostSystem::Other);
        assert!(matches!(claude.platform, Support::Unavailable(_)));
        assert_eq!(claude.update, Support::Available);
        // A vendor that leaves a system unstated is not said to exclude it.
        assert_eq!(
            product_support(AgentProduct::Cline, HostSystem::Known(Platform::Windows)).platform,
            Support::Unavailable("its vendor does not state native Windows support")
        );
    }

    fn family_of(system: HostSystem) -> Option<OsFamily> {
        match system {
            HostSystem::Known(Platform::Windows) => Some(OsFamily::Windows),
            HostSystem::Known(_) => Some(OsFamily::Posix),
            HostSystem::NotKnown | HostSystem::Other => None,
        }
    }

    /// The products view and the capability matrix answer one host the same
    /// way: a source the matrix does not read on a family is never claimed
    /// there, and the matrix's own source and note are carried.
    #[test]
    fn product_status_sources_follow_the_matrix_on_each_family() {
        for system in [
            HostSystem::NotKnown,
            HostSystem::Known(Platform::Windows),
            HostSystem::Known(Platform::Linux),
        ] {
            for product in AgentProduct::ALL {
                let row = product_support(product, system);
                let Some(cli) = product.profile().launch else {
                    assert_eq!(row.status_note, None);
                    continue;
                };
                let caps = capabilities(cli, family_of(system));
                assert_eq!(row.status_note, caps.status_note, "{product:?} {system:?}");
                let sources = row.status.clone().unwrap_or_default();
                assert_eq!(
                    sources.contains(&Source::Hook),
                    caps.status == Source::Hook,
                    "{product:?} {system:?}"
                );
                assert!(
                    caps.status == Source::Process || sources.contains(&caps.status),
                    "{product:?} {system:?}: {sources:?} lacks {:?}",
                    caps.status
                );
            }
        }
        let windows = product_support(
            AgentProduct::ClaudeCode,
            HostSystem::Known(Platform::Windows),
        );
        assert_eq!(windows.status, Ok(vec![Source::Screen, Source::Osc7501]));
        assert!(
            windows
                .status_note
                .is_some_and(|n| n.contains("not measured"))
        );
    }

    /// The catalog's permits are declarations this test holds the matrix and
    /// the launch adapter to: what they use must be permitted, so turning a
    /// permit off fails this test until the code stops using it.
    #[test]
    fn the_matrix_and_launch_adapter_stay_inside_the_catalog_permits() {
        for cli in AgentCli::ALL {
            let Some(product) = AgentProduct::for_cli(cli) else {
                assert_eq!(cli, AgentCli::Custom);
                continue;
            };
            let permits = product.profile().permits;
            for family in FAMILIES {
                let caps = capabilities(cli, family);
                if !matches!(caps.launch, Support::Unavailable(_)) {
                    assert_eq!(permits.launch, Permit::Supported, "{cli:?}");
                }
                if !matches!(caps.pre_tool_hook, Support::Unavailable(_)) {
                    assert_eq!(permits.hooks, Permit::Supported, "{cli:?}");
                }
            }
            if !supervised_args(cli).is_empty() {
                assert_eq!(permits.supervised, Permit::Supported, "{cli:?}");
            }
        }
    }

    /// Every status source a launch can have beyond its process is one the
    /// catalog lists for the product, and a product with a built-in screen
    /// rule set lists screen rules.
    #[test]
    fn status_sources_and_rule_sets_agree_with_the_catalog() {
        for cli in AgentCli::ALL {
            let Some(product) = AgentProduct::for_cli(cli) else {
                continue;
            };
            let listed = product.profile().status.known().unwrap_or_default();
            for family in FAMILIES {
                let status = capabilities(cli, family).status;
                assert!(
                    status == Source::Process || listed.contains(&status),
                    "{cli:?} {family:?}"
                );
            }
        }
        let mut rule_sets = Vec::new();
        for src in BUILT_IN {
            let set = RuleSet::parse(src).unwrap();
            let product = AgentProduct::from_key(Key::RuleSet, set.agent())
                .unwrap_or_else(|| panic!("{} has no product", set.agent()));
            assert!(
                matches!(product.profile().status, Fact::Known(s) if s.contains(&Source::Screen)),
                "{product:?}"
            );
            // A launched pane's screen tap is keyed by its adapter's id.
            if product.profile().launch.is_some() {
                assert_eq!(product.key(Key::LaunchAdapter), Some(set.agent()));
            }
            rule_sets.push(product);
        }
        let with_screen: Vec<_> = AgentProduct::ALL
            .into_iter()
            .filter(|p| matches!(p.profile().status, Fact::Known(s) if s.contains(&Source::Screen)))
            .collect();
        assert_eq!(rule_sets, with_screen);
    }
}
