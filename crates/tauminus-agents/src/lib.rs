// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Agent adapter (ADR 0037): the headless screen model of agent panes and
//! the screen rules that turn what a pane shows into evidence, and the launch
//! plans and capability matrix of each agent CLI.

pub mod capability;
pub mod config_entry;
pub mod journal;
pub mod launch;
pub mod pane;
pub mod rules;
pub mod screen;
pub mod tap;

pub use capability::{Capabilities, Support, capabilities, matrix};
pub use launch::{HookCommand, LaunchError, LaunchPlan, LaunchRequest, Launcher, Recheck};
pub use rules::{RuleBook, RuleSet, RuleSetError};
pub use screen::{Screen, Tail};
pub use tap::AgentScreens;
