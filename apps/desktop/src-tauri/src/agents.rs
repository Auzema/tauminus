// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The capability matrix of the agent CLIs over IPC (spec 9.1-R5): what
//! the launcher and Settings show for each agent. A missing capability
//! comes with its reason.

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_agents::{Capabilities, Support, matrix};
use tauminus_domain::OsFamily;
use tauminus_domain::agent_status::Source;

#[cfg(test)]
mod tests;

/// Whether a capability can be used, and why not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(tag = "state", rename_all = "camelCase")]
pub(crate) enum SupportView {
    Available,
    /// Available on some hosts only; the reason names which.
    Limited {
        reason: String,
    },
    /// Needs the user's yes first.
    NeedsConsent {
        reason: String,
    },
    Unavailable {
        reason: String,
    },
}

impl From<Support> for SupportView {
    fn from(support: Support) -> Self {
        match support {
            Support::Available => Self::Available,
            Support::Limited(reason) => Self::Limited {
                reason: reason.to_owned(),
            },
            Support::NeedsConsent(reason) => Self::NeedsConsent {
                reason: reason.to_owned(),
            },
            Support::Unavailable(reason) => Self::Unavailable {
                reason: reason.to_owned(),
            },
        }
    }
}

/// The strongest status source a launch has. With `process` alone the
/// status stays Unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StatusSourceView {
    Hook,
    Osc7501,
    Screen,
    Process,
}

impl From<Source> for StatusSourceView {
    fn from(source: Source) -> Self {
        match source {
            Source::Hook => Self::Hook,
            Source::Osc7501 => Self::Osc7501,
            Source::Screen => Self::Screen,
            // Weak evidence never holds a status, so it is never a launch's
            // source; it says as little as the process.
            Source::Weak | Source::Process => Self::Process,
        }
    }
}

/// One agent CLI's row of the matrix.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AgentCapabilitiesView {
    /// `claude-code`, `codex`, `opencode`, `gemini-cli` or `custom`.
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) launch: SupportView,
    pub(crate) status: StatusSourceView,
    /// What limits the status source.
    pub(crate) status_note: Option<String>,
    pub(crate) structured: SupportView,
    pub(crate) resume: SupportView,
    pub(crate) pre_tool_hook: SupportView,
}

impl From<Capabilities> for AgentCapabilitiesView {
    fn from(caps: Capabilities) -> Self {
        Self {
            id: caps.cli.id().to_owned(),
            name: caps.cli.name().to_owned(),
            launch: caps.launch.into(),
            status: caps.status.into(),
            status_note: caps.status_note.map(str::to_owned),
            structured: caps.structured.into(),
            resume: caps.resume.into(),
            pre_tool_hook: caps.pre_tool_hook.into(),
        }
    }
}

/// The OS of the host an agent would run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum HostFamilyView {
    Posix,
    Windows,
}

impl From<HostFamilyView> for OsFamily {
    fn from(family: HostFamilyView) -> Self {
        match family {
            HostFamilyView::Posix => Self::Posix,
            HostFamilyView::Windows => Self::Windows,
        }
    }
}

/// Every agent CLI's capabilities on a host of `family`, in the order the
/// launcher lists them. Without a family (the host's OS is not known yet),
/// a capability that depends on it is `limited` with the condition.
#[tauri::command]
#[specta::specta]
pub(crate) fn agent_capabilities(family: Option<HostFamilyView>) -> Vec<AgentCapabilitiesView> {
    matrix(family.map(Into::into))
        .into_iter()
        .map(Into::into)
        .collect()
}
