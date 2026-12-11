// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    AgentCli, FoundAgent, LaunchError, LaunchPlan, LaunchRequest, OsFamily, build_plan, check_args,
};
use tauminus_domain::{
    HostPath,
    agent_launch::{
        AgentMode, GUARDED_CODEX_VERSIONS, SUPERVISED_CODEX_VERSIONS,
        first_disallowed_guarded_codex_arg, is_plain_path,
    },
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
    if !found
        .version
        .as_deref()
        .is_some_and(|v| GUARDED_CODEX_VERSIONS.contains(&v))
    {
        return Err(LaunchError::UnsupportedCodexVersion);
    }
    if !plain(&found.executable) {
        return Err(LaunchError::BadExecutable);
    }
    if ![helper, socket, spool].into_iter().all(plain) {
        return Err(LaunchError::BadGuardPaths);
    }
    let plan = build_plan(
        helper,
        request,
        &[
            "codex",
            "--socket",
            socket,
            "--spool",
            spool,
            "--codex",
            &found.executable,
            "--",
        ],
        None,
    )?;
    check_remote_args(&request.args)?;
    Ok(plan)
}

/// Plans an unguarded supervised TUI for a measured Codex release. The caller
/// obtains `helper` from the host's verified helper locator.
///
/// # Errors
/// Refuses other releases, platforms, modes, noninteractive arguments and
/// paths that cannot be invoked by their absolute name.
pub fn plan_supervised_codex(
    found: &FoundAgent,
    request: &LaunchRequest,
    helper: &str,
) -> Result<LaunchPlan, LaunchError> {
    check_supervised(found, request, false)?;
    supervised_with_helper(found, request, helper, false)
}

pub(super) fn supervised_with_helper(
    found: &FoundAgent,
    request: &LaunchRequest,
    helper: &str,
    local: bool,
) -> Result<LaunchPlan, LaunchError> {
    // The local PTY execs the absolute path directly. Installed macOS
    // application bundles may live in a path with spaces. SSH uses plain paths.
    let valid = if local {
        HostPath::parse(request.family, helper).is_ok_and(|path| path.file_name().is_some())
    } else {
        plain(helper)
    };
    if !valid {
        return Err(LaunchError::SupervisedCodexHelper);
    }
    if first_disallowed_guarded_codex_arg(request.args.iter().map(String::as_str)).is_some() {
        return Err(LaunchError::UnsupportedCodexArguments);
    }
    build_plan(
        helper,
        request,
        &["codex-supervised", "--codex", &found.executable, "--"],
        None,
    )
}

pub(super) fn check_supervised(
    found: &FoundAgent,
    request: &LaunchRequest,
    local: bool,
) -> Result<(), LaunchError> {
    let version = found.version.as_deref().unwrap_or("unknown");
    if !SUPERVISED_CODEX_VERSIONS.contains(&version) {
        return Err(LaunchError::UnsupportedCodexApproval(version.to_owned()));
    }
    let native_windows = local
        && cfg!(all(windows, target_arch = "x86_64"))
        && request.family == OsFamily::Windows
        && version == "0.175.0";
    if request.cli != AgentCli::Codex || (!native_windows && request.family != OsFamily::Posix) {
        return Err(LaunchError::NotPosixSupervisedCodex);
    }
    if native_windows {
        let path = HostPath::parse(OsFamily::Windows, &found.executable)
            .map_err(|_| LaunchError::BadCodexExecutable)?;
        if path.is_network()
            || !path.file_name().is_some_and(|name| {
                ["codex.exe", "codex.cmd", "codex.ps1"]
                    .iter()
                    .any(|allowed| name.eq_ignore_ascii_case(allowed))
            })
        {
            return Err(LaunchError::BadCodexExecutable);
        }
    }
    if request.mode != AgentMode::Supervised {
        return Err(LaunchError::NoRevocableMode);
    }
    if !native_windows && !plain(&found.executable) {
        return Err(LaunchError::BadCodexExecutable);
    }
    Ok(())
}

fn plain(path: &str) -> bool {
    is_plain_path(path)
        && HostPath::parse(OsFamily::Posix, path).is_ok_and(|path| path.file_name().is_some())
}
