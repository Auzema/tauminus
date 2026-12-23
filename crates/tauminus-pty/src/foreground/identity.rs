// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! What a process is, by its own evidence, for every native adapter: an
//! observed product's run, something an agent may run below, or another
//! process. The adapters find the image and arguments; the evidence slots
//! (#1061) decide what they prove.

use tauminus_domain::agent_product::evidence::{self, NodeRole, Presence};
use tauminus_domain::agent_product::{
    AgentProduct, EntryKind, by_entry_point, by_entry_point_ignoring_case,
};

/// What a process is, by its own evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Agent(AgentProduct),
    /// Something an agent may run below: a shell, a shim's `cmd.exe`, or
    /// Node running Codex's script, whose native child is the agent.
    Wrapper,
    Other,
}

/// Node with its arguments after the program: the script is the first
/// argument that is not an option.
pub(crate) fn node(arguments: &[String]) -> Kind {
    let Some(at) = arguments.iter().position(|a| !a.starts_with('-')) else {
        return Kind::Other;
    };
    let script = arguments[at].as_str();
    // Windows paths ignore case; Linux paths do not.
    let products: Vec<_> = if cfg!(windows) {
        by_entry_point_ignoring_case(script, EntryKind::Script).collect()
    } else {
        by_entry_point(script, EntryKind::Script).collect()
    };
    match observed(products.into_iter()) {
        Some((product, presence)) => match presence.node {
            // The script is the interactive session.
            NodeRole::Agent => agent(product, &arguments[at + 1..]),
            // It starts a native child, which is the session.
            NodeRole::Launcher => Kind::Wrapper,
            NodeRole::None => Kind::Other,
        },
        None => Kind::Other,
    }
}

/// Whether a process of this file name, lowercase, is a launcher an
/// observed product's slot names: an adapter looks below it.
pub(crate) fn launcher(name: &str) -> bool {
    evidence::observed().any(|(_, presence)| presence.launchers.contains(&name))
}

/// The first of `products` an evidence slot verifies, with its presence.
pub(crate) fn observed(
    mut products: impl Iterator<Item = AgentProduct>,
) -> Option<(AgentProduct, &'static Presence)> {
    products.find_map(|product| {
        evidence::observed().find_map(|(p, presence)| (p == product).then_some((p, presence)))
    })
}

/// A run of `product`, unless its arguments run a one-shot command from
/// its slot. What is not listed is taken as interactive, and the observer
/// still needs a run's own interactive evidence.
pub(crate) fn agent(product: AgentProduct, arguments: &[String]) -> Kind {
    let one_shot = evidence::of(product)
        .and_then(|e| e.presence)
        .is_some_and(|presence| presence.one_shot.matches(arguments));
    if one_shot {
        Kind::Other
    } else {
        Kind::Agent(product)
    }
}
