// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The capability matrix (spec 9.1-R5, ADR 0036): per agent CLI, what
//! Tauminus can use of it on a host. A missing capability is unavailable with
//! its reason, never faked. The values are what this build supports, measured
//! in spike `M5-01` for Claude Code and Codex on POSIX hosts (ADR 0037); the
//! other CLIs, and Claude Code hooks on a Windows host, are not measured yet.

use tauminus_domain::OsFamily;
use tauminus_domain::agent_launch::AgentCli;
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

/// Whether this build can enforce a complete guarded launch (ADR 0045).
/// A status or command hook by itself does not establish that all tools are held.
#[must_use]
pub fn guarded_launch(cli: AgentCli, family: Option<OsFamily>) -> Support {
    match cli {
        AgentCli::Codex => match family {
            Some(OsFamily::Posix) => Support::Available,
            Some(OsFamily::Windows) => {
                Support::Unavailable("Codex guarded launch is not supported on Windows hosts yet.")
            }
            None => {
                Support::Limited("POSIX guarded hosts only; not measured on Windows hosts yet.")
            }
        },
        AgentCli::ClaudeCode => {
            Support::Unavailable(tauminus_app::guard_broker::launch::CLAUDE_GUARD_UNAVAILABLE)
        }
        AgentCli::OpenCode => {
            Support::Unavailable("OpenCode has no verified tool-call guard integration.")
        }
        AgentCli::GeminiCli => {
            Support::Unavailable("Gemini CLI has no verified tool-call guard integration.")
        }
        AgentCli::Custom => {
            Support::Unavailable("A custom command cannot enforce the host's guard policy.")
        }
    }
}

/// Every agent's capabilities on a host of `family`, in [`AgentCli::ALL`]
/// order.
#[must_use]
pub fn matrix(family: Option<OsFamily>) -> [Capabilities; AgentCli::ALL.len()] {
    AgentCli::ALL.map(|cli| capabilities(cli, family))
}
