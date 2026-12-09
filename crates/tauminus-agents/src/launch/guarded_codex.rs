// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    AgentCli, FoundAgent, LaunchError, LaunchPlan, LaunchRequest, OsFamily, build_plan, check_args,
};
use tauminus_domain::{
    HostPath,
    agent_launch::{AgentMode, first_disallowed_guarded_codex_arg, is_plain_path},
};

/// Checks preset arguments before the desktop starts the guard broker.
///
/// # Errors
/// Rejects options and subcommands that the guarded terminal cannot use.
pub fn check_guarded_codex_args(args: &[String]) -> Result<(), LaunchError> {
    check_args(AgentCli::Codex, args)?;
    check_remote_args(args)
}

fn check_remote_args(args: &[String]) -> Result<(), LaunchError> {
    match first_disallowed_guarded_codex_arg(args.iter().map(String::as_str)) {
        Some("--no-daemon") => Err(LaunchError::GuardedCodexNoDaemon),
        Some(flag) => Err(LaunchError::Reserved {
            cli: AgentCli::Codex,
            flag: flag.to_owned(),
        }),
        None => Ok(()),
    }
}

/// Plans the app-server proxy for the measured Codex CLI release.
///
/// # Errors
/// Rejects other CLIs, versions and platforms, invalid paths and reserved arguments.
pub fn plan_guarded_codex(
    found: &FoundAgent,
    request: &LaunchRequest,
    helper: &str,
    socket: &str,
    spool: &str,
) -> Result<LaunchPlan, LaunchError> {
    if request.cli != AgentCli::Codex || request.family != OsFamily::Posix {
        return Err(LaunchError::NotPosixCodex);
    }
    if request.mode != AgentMode::Supervised {
        return Err(LaunchError::NoRevocableMode);
    }
    if found.version.as_deref() != Some("0.172.0") {
        return Err(LaunchError::UnsupportedCodexVersion);
    }
    if !plain(&found.executable) {
        return Err(LaunchError::BadExecutable);
    }
    if ![helper, socket, spool].into_iter().all(plain) {
        return Err(LaunchError::BadGuardPaths);
    }
    let mut plan = build_plan(&found.executable, request, None)?;
    check_remote_args(&request.args)?;
    plan.argv = [
        helper,
        "codex",
        "--socket",
        socket,
        "--spool",
        spool,
        "--codex",
        &found.executable,
        "--",
    ]
    .into_iter()
    .map(str::to_owned)
    .chain(request.args.iter().cloned())
    .collect();
    Ok(plan)
}

fn plain(path: &str) -> bool {
    is_plain_path(path)
        && HostPath::parse(OsFamily::Posix, path).is_ok_and(|path| path.file_name().is_some())
}
