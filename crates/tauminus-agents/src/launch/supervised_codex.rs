// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Supervised Codex (27-R7): the measured Codex releases run under the
//! helper's `codex-supervised` mode, which holds every approval for the user.

use super::{AgentCli, FoundAgent, LaunchError, LaunchPlan, LaunchRequest, OsFamily, build_plan};
use tauminus_domain::{
    HostPath,
    agent_launch::{
        AgentMode, SUPERVISED_CODEX_VERSIONS, first_disallowed_codex_arg, is_plain_path,
    },
};

/// Plans the supervised TUI for a measured Codex release. The caller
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
    // The local PTY execs the verified native path directly, including spaces.
    // SSH uses plain POSIX paths.
    let valid = if local {
        HostPath::parse(request.family, helper)
            .is_ok_and(|path| !path.is_network() && path.file_name().is_some())
    } else {
        plain(helper)
    };
    if !valid {
        return Err(LaunchError::SupervisedCodexHelper);
    }
    if first_disallowed_codex_arg(request.args.iter().map(String::as_str)).is_some() {
        return Err(LaunchError::UnsupportedCodexArguments);
    }
    build_plan(
        helper,
        request,
        &["codex-supervised", "--codex", &found.executable, "--"],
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
    if request.mode != AgentMode::Supervised {
        return Err(LaunchError::NoRevocableMode);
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
    } else if !plain(&found.executable) {
        return Err(LaunchError::BadCodexExecutable);
    }
    Ok(())
}

fn plain(path: &str) -> bool {
    is_plain_path(path)
        && HostPath::parse(OsFamily::Posix, path).is_ok_and(|path| path.file_name().is_some())
}
