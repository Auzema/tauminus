// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Launch plans (spec 9.1-R1, 9.1-R2, 27-R7, ADR 0037): the argv and the
//! environment that start one agent CLI in supervised mode.
//!
//! A plan is an argv, never a shell line: the runtime that starts it quotes
//! each word for the host's OS, so no user text is read by a shell. The
//! executable comes from the host's inventory (4.5-R3), or from the user
//! for a custom command.
//!
//! # What Tauminus passes
//!
//! At every start, before the user's arguments (27-R7):
//!
//! | Agent | Approval flags | Per-run hooks |
//! |---|---|---|
//! | Claude Code | `--permission-mode default`, and `--session-id <uuid>` for a new conversation | `--settings` with inline JSON, on a POSIX host |
//! | Codex | Version-specific human approval and sandbox settings (ADR 0045) | none: they need the user's yes (ADR 0037) |
//! | Gemini CLI | `--approval-mode default` | none known |
//! | `OpenCode` | none on the command line | none known |
//! | Custom | none | none |
//!
//! A user argument that would set one of these again, or turn approvals
//! off, refuses the launch instead of guessing which value the CLI keeps.
//! Flags that approve tools ahead of time (`--allowedTools`) count as turning
//! approvals off. The check is conservative: a word that looks like one of
//! these flags is refused even where it is the value of another flag.
//! Checking stops at `--`, after which every word is an operand.
//!
//! [`plan_guarded_claude`] composes the shell checks of ADR 0045 with these
//! flags and any status hooks. The capability matrix reports whether the CLI
//! can enforce those checks on a guarded host.
//!
//! # Environment
//!
//! `TAUMINUS_AGENT` with the launch's key, and `TAUMINUS_SESSION` with the
//! runtime session's token when the launch has one. Nothing else: no vault
//! secret, no forwarded agent (spec 27).
//!
//! # Limits
//!
//! At most [`MAX_ARGS`] user arguments and [`MAX_ARG_BYTES`] bytes in all.
//! A hook command is at most [`MAX_HOOK_BYTES`] bytes.

use std::collections::BTreeMap;
use std::sync::Arc;

use tauminus_app::ports::{AgentInventory, FoundAgent, HelperLocator, InventoryError, Located};
use tauminus_domain::agent_launch::{
    AgentCli, AgentMode, LaunchToken, custom_executable, is_plain_path,
};
use tauminus_domain::agent_status::Source;
use tauminus_domain::{HostRef, OsFamily};
use thiserror::Error;

use crate::capability::capabilities;

pub use tauminus_domain::agent_launch::{MAX_ARG_BYTES, MAX_ARGS};
/// Bytes in a hook command, program and arguments together.
pub const MAX_HOOK_BYTES: usize = 1024;

mod guarded_claude;
use guarded_claude::GuardCheck;
pub use guarded_claude::plan_guarded_claude;
mod guarded_codex;
pub use guarded_codex::{check_guarded_codex_args, plan_guarded_codex, plan_supervised_codex};

/// The hook events a Claude Code launch reports to the journal (ADR 0037,
/// spike `M5-01`).
pub const CLAUDE_HOOK_EVENTS: [&str; 9] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "Notification",
    "Stop",
    "SubagentStop",
    "SessionEnd",
];

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LaunchError {
    #[error(
        "The parent program or its arguments changed after confirmation. Review the launch again."
    )]
    ParentChanged,
    #[error("Not installed on {host}")]
    NotInstalled { cli: AgentCli, host: String },
    #[error("the executable is empty or holds a control character")]
    BadExecutable,
    #[error("enter the full path to the custom executable on this host")]
    BadCustomExecutable,
    #[error("at most {MAX_ARGS} arguments")]
    TooManyArgs,
    #[error("the arguments are at most {MAX_ARG_BYTES} bytes in all")]
    ArgsTooLong,
    #[error("an argument cannot hold a NUL character")]
    Nul,
    #[error("{flag} is set by Tauminus for {cli} and cannot be passed")]
    Reserved { cli: AgentCli, flag: String },
    #[error("the hook command is not an absolute plain path, or is too long or holds a NUL")]
    BadHook,
    #[error("the guard needs an absolute helper, socket and spool path on a POSIX host")]
    BadGuardPaths,
    #[error("guarded Claude settings can only be built for Claude Code on a POSIX host")]
    NotPosixClaude,
    #[error("guarded shell hooks require Claude Code 2.1.332 or later on this host")]
    UnsupportedClaudeVersion,
    #[error("guarded Codex can only launch on a POSIX host")]
    NotPosixCodex,
    #[error("guarded Codex requires Codex CLI 0.172.0 or 0.174.0")]
    UnsupportedCodexVersion,
    #[error(
        "Remove --no-daemon from the preset. Guarded Codex uses --remote to connect to the guard helper."
    )]
    GuardedCodexNoDaemon,
    #[error(
        "No verified supervised approval policy for Codex {0}. Choose another agent or run the host check again after updating Codex."
    )]
    UnsupportedCodexApproval(String),
    #[error(
        "Supervised Codex accepts interactive arguments such as --model and resume. To pass an option or subcommand as prompt text, put it after --."
    )]
    UnsupportedCodexArguments,
    #[error(
        "This release of supervised Codex requires a POSIX host. Choose another agent on this host."
    )]
    NotPosixSupervisedCodex,
    #[error(
        "Supervised Codex requires a verified tauminus-guard. Check the helper in Host tools for a saved host, or choose another host or agent."
    )]
    SupervisedCodexHelper,
    #[error(
        "This copy of Tauminus has no verified native helper for supervised Codex. Install a Tauminus release with the helper, or choose another host or agent."
    )]
    LocalSupervisedCodexHelper,
    #[error(
        "Supervised Codex requires an absolute executable path from the host check. Correct the path and run the host check again."
    )]
    BadCodexExecutable,
    #[error(
        "Full access is unavailable because this adapter cannot enforce later host guard changes."
    )]
    NoRevocableMode,
    #[error("this CLI has no approval-mode arguments")]
    NoApprovalMode,
    #[error("the conversation id is not one this agent takes at launch")]
    BadConversation,
    #[error(transparent)]
    Inventory(#[from] InventoryError),
}

/// The command a hook runs: the status hook of the journal (ADR 0037).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookCommand {
    program: String,
    args: Vec<String>,
}

impl HookCommand {
    /// O(n).
    ///
    /// # Errors
    /// [`LaunchError::BadHook`] for a program that is not an absolute plain
    /// path (a relative name or `~/x` would be found through the `PATH` or the
    /// project's folder; see [`is_plain_path`]), a NUL, or a command over
    /// [`MAX_HOOK_BYTES`] as the hook runs it, quotes included.
    pub fn new(program: &str, args: &[&str]) -> Result<Self, LaunchError> {
        if !is_plain_path(program)
            || std::iter::once(program)
                .chain(args.iter().copied())
                .any(|w| w.contains('\0'))
        {
            return Err(LaunchError::BadHook);
        }
        let hook = Self {
            program: program.to_owned(),
            args: args.iter().map(|&a| a.to_owned()).collect(),
        };
        // Bound what the CLI receives: each word adds quotes and a space.
        if hook.posix_line().len() > MAX_HOOK_BYTES {
            return Err(LaunchError::BadHook);
        }
        Ok(hook)
    }

    /// The command as a POSIX shell line, each word in single quotes: the
    /// CLI runs a hook through `sh`.
    fn posix_line(&self) -> String {
        std::iter::once(&self.program)
            .chain(&self.args)
            .map(|word| format!("'{}'", word.replace('\'', r"'\''")))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// What to launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRequest {
    pub cli: AgentCli,
    /// Approval mode for this launch (spec 27-R1, 27-R2, ADR 0038).
    pub mode: AgentMode,
    /// The user's arguments, as words.
    pub args: Vec<String>,
    /// The launch's own key, for `TAUMINUS_AGENT`.
    pub agent: LaunchToken,
    /// The runtime session's token, for `TAUMINUS_SESSION`.
    pub session: Option<LaunchToken>,
    /// The journal hook, where the CLI takes one per run.
    pub hook: Option<HookCommand>,
    /// How the host runs commands.
    pub family: OsFamily,
    /// The executable of a custom command; ignored for the others.
    pub executable: Option<String>,
    /// The conversation id the launch gives the agent's new conversation, for
    /// the CLIs that take one (Claude Code, `--session-id`). It must be a UUID
    /// in lower-case hex, or the plan is refused: nothing else reaches the
    /// command line as an id.
    pub conversation: Option<String>,
}

/// Whether `text` is a UUID in lower-case hex, `8-4-4-4-12`: the shape of a
/// Claude Code conversation id, and the only shape the launch passes to it.
#[must_use]
pub fn is_conversation_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(at, b)| match at {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_digit() || (b'a'..=b'f').contains(&b),
        })
}

/// The argv and environment of one launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchPlan {
    pub cli: AgentCli,
    /// Mode enforced by the arguments in this plan, when the CLI has such flags.
    pub mode: Option<AgentMode>,
    /// The executable first.
    pub argv: Vec<String>,
    pub env: Vec<(&'static str, String)>,
    /// The strongest status source this launch has.
    pub status: Source,
}

/// Approval arguments this adapter supplies at launch in supervised mode. An
/// empty slice means that Tauminus passes no approval setting to this CLI.
#[must_use]
pub fn supervised_args(cli: AgentCli) -> &'static [&'static str] {
    match cli {
        AgentCli::ClaudeCode => &["--permission-mode", "default"],
        AgentCli::Codex => &[
            "--ask-for-approval",
            "untrusted",
            "--sandbox",
            "workspace-write",
        ],
        AgentCli::GeminiCli => &["--approval-mode", "default"],
        AgentCli::OpenCode | AgentCli::Custom => &[],
    }
}

/// Approval arguments this adapter supplies at launch in full-access mode
/// (spec 27-R2, ADR 0038). An empty slice means that Tauminus passes no
/// approval setting to this CLI.
#[must_use]
pub fn full_access_args(cli: AgentCli) -> &'static [&'static str] {
    match cli {
        AgentCli::ClaudeCode => &["--permission-mode", "bypassPermissions"],
        AgentCli::Codex => &["--dangerously-bypass-approvals-and-sandbox"],
        AgentCli::GeminiCli => &["--yolo"],
        AgentCli::OpenCode | AgentCli::Custom => &[],
    }
}

/// Checks whether the adapter can enforce the mode throughout the launch.
pub fn check_mode(host: &HostRef, cli: AgentCli, mode: AgentMode) -> Result<(), LaunchError> {
    if mode == AgentMode::FullAccess {
        if matches!(host, HostRef::Saved(_)) {
            // The saved-host adapters have no per-tool revocation for a running CLI.
            return Err(LaunchError::NoRevocableMode);
        }
        if full_access_args(cli).is_empty() {
            return Err(LaunchError::NoApprovalMode);
        }
    }
    Ok(())
}

/// Builds a plan when the executable alone determines the launch arguments.
/// Supervised Codex needs the version from inventory. Use [`Launcher::plan`]
/// so the adapter can select and verify its approval policy.
///
/// # Errors
/// [`LaunchError`] for arguments over the limits, with a NUL, or setting a
/// flag Tauminus passes, and for an empty executable or one with a control
/// character.
pub fn plan(executable: &str, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
    if request.cli == AgentCli::Codex && request.mode == AgentMode::Supervised {
        return Err(LaunchError::UnsupportedCodexApproval("unknown".into()));
    }
    direct_plan(executable, request)
}

fn direct_plan(executable: &str, request: &LaunchRequest) -> Result<LaunchPlan, LaunchError> {
    let mode_args = match request.mode {
        AgentMode::Supervised => supervised_args(request.cli),
        AgentMode::FullAccess => full_access_args(request.cli),
    };
    build_plan(executable, request, mode_args, None)
}

fn build_plan(
    executable: &str,
    request: &LaunchRequest,
    mode_args: &[&str],
    guard: Option<GuardCheck<'_>>,
) -> Result<LaunchPlan, LaunchError> {
    check_args(request.cli, &request.args)?;
    if let Some(id) = &request.conversation
        && (request.cli != AgentCli::ClaudeCode || !is_conversation_uuid(id))
    {
        return Err(LaunchError::BadConversation);
    }
    if executable.is_empty() || executable.chars().any(char::is_control) {
        return Err(LaunchError::BadExecutable);
    }
    let mut argv = vec![executable.to_owned()];
    let mut status = capabilities(request.cli, Some(request.family)).status;
    argv.extend(mode_args.iter().copied().map(str::to_owned));
    if request.cli == AgentCli::ClaudeCode {
        if let Some(id) = &request.conversation {
            argv.extend(["--session-id".into(), id.clone()]);
        }
        let journal = request
            .hook
            .as_ref()
            .filter(|_| request.family == OsFamily::Posix);
        if journal.is_none() {
            status = Source::Osc7501;
        }
        if journal.is_some() || guard.is_some() {
            argv.extend(["--settings".into(), claude_settings(journal, guard)]);
        }
    }
    argv.extend(request.args.iter().cloned());
    let mut env = vec![("TAUMINUS_AGENT", request.agent.to_string())];
    if let Some(session) = &request.session {
        env.push(("TAUMINUS_SESSION", session.to_string()));
    }
    Ok(LaunchPlan {
        cli: request.cli,
        mode: (!mode_args.is_empty()).then_some(request.mode),
        argv,
        env,
        status,
    })
}

/// Compose journal and guard hooks into the same inline settings argument.
fn claude_settings(journal: Option<&HookCommand>, guard: Option<GuardCheck<'_>>) -> String {
    let mut hooks = BTreeMap::<_, Vec<_>>::new();
    if let Some(hook) = journal {
        let entry =
            serde_json::json!({ "hooks": [{ "type": "command", "command": hook.posix_line() }] });
        for event in CLAUDE_HOOK_EVENTS {
            hooks.entry(event).or_default().push(entry.clone());
        }
    }
    let mut settings = serde_json::json!({});
    if let Some(guard) = guard {
        for (event, entry) in guard.entries() {
            hooks.entry(event).or_default().push(entry);
        }
        settings["disableAllHooks"] = false.into();
        settings["disableAutoMode"] = "disable".into();
        // An ask rule still prompts when a user-level rule allows the edit.
        // Shell tools have their own blocking check (ADR 0045).
        settings["permissions"] = serde_json::json!({
            "defaultMode": "default",
            "disableBypassPermissionsMode": "disable",
            "ask": ["Edit", "Write", "NotebookEdit", "mcp__*"]
        });
    }
    settings["hooks"] = serde_json::json!(hooks);
    settings.to_string()
}

fn check_args(cli: AgentCli, args: &[String]) -> Result<(), LaunchError> {
    use tauminus_domain::agent_launch::{ArgumentError, validate_arg_list};
    validate_arg_list(args).map_err(|why| match why {
        ArgumentError::Count => LaunchError::TooManyArgs,
        ArgumentError::Bytes => LaunchError::ArgsTooLong,
        ArgumentError::Nul => LaunchError::Nul,
    })?;
    match reserved(cli, args) {
        Some(flag) => Err(LaunchError::Reserved { cli, flag }),
        None => Ok(()),
    }
}

/// The flags of one CLI that Tauminus sets or that turn approvals off.
struct Flags {
    long: &'static [&'static str],
    /// Short flags that are reserved.
    short: &'static [char],
    /// Short flags that take a value: the rest of a cluster after one is its
    /// value, not more flags.
    takes_value: &'static [char],
    /// For `-c key=value` and `--config key=value`: reserved key prefixes.
    config: &'static [&'static str],
}

const NONE: Flags = Flags {
    long: &[],
    short: &[],
    takes_value: &[],
    config: &[],
};

fn flags(cli: AgentCli) -> Flags {
    match cli {
        AgentCli::ClaudeCode => Flags {
            long: &[
                "--permission-mode",
                "--session-id",
                "--settings",
                "--dangerously-skip-permissions",
                "--allow-dangerously-skip-permissions",
                "--allowedTools",
                "--allowed-tools",
            ],
            ..NONE
        },
        AgentCli::Codex => Flags {
            long: &[
                "--ask-for-approval",
                "--sandbox",
                "--full-auto",
                "--dangerously-bypass-approvals-and-sandbox",
                "--dangerously-bypass-hook-trust",
                "--yolo",
                "--profile",
            ],
            short: &['a', 's', 'p'],
            takes_value: &['a', 's', 'p', 'c', 'm', 'i', 'C'],
            config: &["approval_policy", "sandbox", "hooks", "profile"],
        },
        AgentCli::GeminiCli => Flags {
            long: &[
                "--approval-mode",
                "--approvalMode",
                "--yolo",
                "--allowed-tools",
                "--allowedTools",
            ],
            short: &['y'],
            takes_value: &['m', 'p', 'i', 'e'],
            ..NONE
        },
        AgentCli::OpenCode | AgentCli::Custom => NONE,
    }
}

/// The first reserved flag among the arguments, as the user wrote it.
fn reserved(cli: AgentCli, args: &[String]) -> Option<String> {
    let flags = flags(cli);
    let mut words = args.iter();
    while let Some(word) = words.next() {
        if word == "--" {
            return None;
        }
        if let Some(long) = word.strip_prefix("--") {
            let (name, value) = match long.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (long, None),
            };
            let name = format!("--{name}");
            if flags.long.contains(&name.as_str()) {
                return Some(name);
            }
            if name == "--config" && !flags.config.is_empty() {
                let value = value.or_else(|| words.clone().next().map(String::as_str));
                if config_reserved(&flags, value) {
                    // The name only: the value can hold a secret.
                    return Some(name);
                }
            }
        } else if let Some(cluster) = word.strip_prefix('-') {
            for (at, letter) in cluster.char_indices() {
                if flags.short.contains(&letter) {
                    return Some(format!("-{letter}"));
                }
                if letter == 'c' && !flags.config.is_empty() {
                    let rest = &cluster[at + 1..];
                    let value = if rest.is_empty() {
                        words.clone().next().map(String::as_str)
                    } else {
                        Some(rest.strip_prefix('=').unwrap_or(rest))
                    };
                    if config_reserved(&flags, value) {
                        return Some("-c".to_owned());
                    }
                }
                if flags.takes_value.contains(&letter) {
                    break;
                }
            }
        }
    }
    None
}

/// Whether a `key=value` override sets a reserved key. A missing value
/// is left to the CLI, which refuses it.
fn config_reserved(flags: &Flags, value: Option<&str>) -> bool {
    value.is_some_and(|value| {
        let key = value.split_once('=').map_or(value, |(key, _)| key);
        // TOML lets a key be quoted or spaced around its dots.
        let key: String = key
            .chars()
            .filter(|c| !matches!(c, '"' | '\'') && !c.is_whitespace())
            .collect();
        flags.config.iter().any(|prefix| key.starts_with(*prefix))
    })
}

/// What checking an agent again found, after a launch failed with not found
/// (9.1-R2). The executable and the arguments are both checked again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recheck {
    /// Found again, and the request plans with it: ready to retry, at the
    /// same place or `moved` to a new executable.
    Ready {
        agent: FoundAgent,
        plan: LaunchPlan,
        moved: bool,
    },
    /// Found again, but the plan is refused: a malformed executable, or
    /// arguments the planner refuses.
    Refused {
        agent: FoundAgent,
        error: LaunchError,
    },
    /// Checked, and the agent is gone from the host.
    NotInstalled(LaunchError),
    /// The check itself failed; the last known facts stay.
    Failed(InventoryError),
    /// A custom command is not in preflight: the user checks its path.
    NotChecked,
}

/// Plans launches from the host's inventory.
#[derive(Clone)]
pub struct Launcher {
    inventory: Arc<dyn AgentInventory>,
    helper: Option<Arc<dyn HelperLocator>>,
}

impl std::fmt::Debug for Launcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Launcher").finish_non_exhaustive()
    }
}

impl Launcher {
    #[must_use]
    pub fn new(inventory: Arc<dyn AgentInventory>) -> Self {
        Self {
            inventory,
            helper: None,
        }
    }

    /// Use this host locator for releases that require the supervised Codex helper.
    #[must_use]
    pub fn with_helper(mut self, helper: Arc<dyn HelperLocator>) -> Self {
        self.helper = Some(helper);
        self
    }

    async fn plan_installed(
        &self,
        host: &HostRef,
        found: &FoundAgent,
        request: &LaunchRequest,
        refresh_helper: bool,
    ) -> Result<LaunchPlan, LaunchError> {
        if request.cli != AgentCli::Codex || request.mode != AgentMode::Supervised {
            return direct_plan(&found.executable, request);
        }
        let version = found.version.as_deref().unwrap_or("unknown");
        let parsed = semver::Version::parse(version)
            .map_err(|_| LaunchError::UnsupportedCodexApproval("unknown".into()))?;
        if parsed.major == 0
            && parsed.minor < 149
            && parsed.pre.is_empty()
            && parsed.build.is_empty()
        {
            if !custom_executable(&found.executable, request.family) {
                return Err(LaunchError::BadCodexExecutable);
            }
            return direct_plan(&found.executable, request);
        }
        guarded_codex::check_supervised(found, request, *host == HostRef::Local)?;
        let locator = self
            .helper
            .as_ref()
            .ok_or(LaunchError::SupervisedCodexHelper)?;
        if refresh_helper {
            // The previous launch reported an executable missing. Re-read the
            // helper on the host, even if the locator still has a cached path.
            locator.forget(host);
        }
        let Located::Verified(helper) = locator.locate(host).await else {
            return Err(match host {
                HostRef::Local => LaunchError::LocalSupervisedCodexHelper,
                HostRef::Saved(_) => LaunchError::SupervisedCodexHelper,
            });
        };
        guarded_codex::supervised_with_helper(found, request, &helper, *host == HostRef::Local)
    }

    /// Use the same inventory entry and preset that the operator approved.
    pub(super) async fn plan_parent(
        &self,
        host: &HostRef,
        request: &LaunchRequest,
        reviewed: &tauminus_app::agents::ReviewedParentLaunch,
        guarded: Option<(&str, &tauminus_app::ports::GuardSession)>,
    ) -> Result<LaunchPlan, LaunchError> {
        check_mode(host, request.cli, request.mode)?;
        if request.cli != reviewed.cli
            || request.mode != reviewed.mode
            || request.args != reviewed.args
            || request.executable.is_some()
            || self.inventory.find(host, request.cli).await?.as_ref() != Some(&reviewed.agent)
        {
            return Err(LaunchError::ParentChanged);
        }
        match guarded {
            Some((helper, guard)) => plan_guarded_codex(
                &reviewed.agent,
                request,
                helper,
                &guard.socket,
                &guard.spool,
            ),
            None => {
                self.plan_installed(host, &reviewed.agent, request, false)
                    .await
            }
        }
    }

    /// Plans from stored inventory and resolves the verified helper on the
    /// host when its Codex release requires one.
    ///
    /// # Errors
    /// [`LaunchError::NotInstalled`] when the agent is absent from the
    /// host's inventory, [`LaunchError::Inventory`] when it cannot be read,
    /// and [`LaunchError`] for an unsupported policy or invalid arguments.
    pub async fn plan(
        &self,
        host: &HostRef,
        host_name: &str,
        request: &LaunchRequest,
    ) -> Result<LaunchPlan, LaunchError> {
        check_mode(host, request.cli, request.mode)?;
        if request.cli == AgentCli::Custom {
            let executable = request.executable.as_deref().unwrap_or_default();
            if !executable.is_empty() && !custom_executable(executable, request.family) {
                return Err(LaunchError::BadCustomExecutable);
            }
            return plan(executable, request);
        }
        match self.inventory.find(host, request.cli).await? {
            Some(found) => self.plan_installed(host, &found, request, false).await,
            None => Err(not_installed(request.cli, host_name)),
        }
    }

    /// Plans the guarded invocation from the host's stored Codex inventory.
    ///
    /// # Errors
    /// Refuses missing inventory and any invocation `plan_guarded_codex` refuses.
    pub async fn plan_guarded(
        &self,
        host: &HostRef,
        host_name: &str,
        request: &LaunchRequest,
        helper: &str,
        guard: &tauminus_app::ports::GuardSession,
    ) -> Result<LaunchPlan, LaunchError> {
        let found = self
            .inventory
            .find(host, request.cli)
            .await?
            .ok_or_else(|| not_installed(request.cli, host_name))?;
        plan_guarded_codex(&found, request, helper, &guard.socket, &guard.spool)
    }

    /// After a launch of `request` failed with not found: checks that one
    /// agent on the host again, once, then plans the request again with what
    /// it found. `tried` is the missing executable, either the CLI or the helper.
    pub async fn recheck(
        &self,
        host: &HostRef,
        host_name: &str,
        request: &LaunchRequest,
        tried: &str,
    ) -> Recheck {
        let cli = request.cli;
        if cli == AgentCli::Custom {
            return Recheck::NotChecked;
        }
        match self.inventory.refresh(host, cli).await {
            Ok(Some(agent)) => {
                if let Err(error) = check_mode(host, cli, request.mode) {
                    return Recheck::Refused { agent, error };
                }
                match self.plan_installed(host, &agent, request, true).await {
                    Ok(plan) => Recheck::Ready {
                        moved: agent.executable != tried
                            && plan.argv.first().is_none_or(|path| path != tried),
                        agent,
                        plan,
                    },
                    Err(error) => Recheck::Refused { agent, error },
                }
            }
            Ok(None) => Recheck::NotInstalled(not_installed(cli, host_name)),
            Err(error) => Recheck::Failed(error),
        }
    }
}

fn not_installed(cli: AgentCli, host: &str) -> LaunchError {
    LaunchError::NotInstalled {
        cli,
        host: host.to_owned(),
    }
}

#[cfg(test)]
mod tests;
