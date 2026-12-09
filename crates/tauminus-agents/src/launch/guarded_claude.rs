// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The guarded Claude Code configuration specified in ADR 0045. Building it
//! does not admit a launch. Admission depends on the CLI's failure guarantees.

use serde_json::{Value, json};

use super::{AgentCli, FoundAgent, LaunchError, LaunchPlan, LaunchRequest, OsFamily, build_plan};
use tauminus_domain::{
    HostPath,
    agent_launch::{AgentMode, is_plain_path},
};

pub(super) struct GuardCheck<'a> {
    helper: &'a str,
    socket: &'a str,
    spool: &'a str,
}

impl GuardCheck<'_> {
    pub(super) fn entries(&self) -> [(&'static str, Value); 3] {
        let mut args = vec!["check", "--socket", self.socket, "--spool", self.spool];
        let hook = |args: &[&str]| {
            json!({
                "type": "command", "command": self.helper, "args": args,
                "onFailure": "block", "timeout": 330
            })
        };
        let check = hook(&args);
        args.push("--probe");
        [
            (
                "PreToolUse",
                json!({"matcher": "Bash|Monitor|PowerShell", "hooks": [&check]}),
            ),
            (
                "PreSkillShellCommand",
                json!({"matcher": "Bash|PowerShell", "hooks": [&check]}),
            ),
            ("SessionStart", json!({"hooks": [hook(&args)]})),
        ]
    }
}

/// Build the candidate argv for the executable and version found together on
/// the host. The helper is the verified install path. The socket and spool
/// are the absolute paths reported by that broker run.
///
/// # Errors
/// Refuses a different CLI or OS, missing or old version, invalid paths,
/// or arguments that conflict with supervised operation.
pub fn plan_guarded_claude(
    found: &FoundAgent,
    request: &LaunchRequest,
    helper: &str,
    socket: &str,
    spool: &str,
) -> Result<LaunchPlan, LaunchError> {
    if request.cli != AgentCli::ClaudeCode || request.family != OsFamily::Posix {
        return Err(LaunchError::NotPosixClaude);
    }
    if request.mode != AgentMode::Supervised {
        return Err(LaunchError::NoRevocableMode);
    }
    if found
        .version
        .as_deref()
        .and_then(|text| semver::Version::parse(text).ok())
        .is_none_or(|version| version < semver::Version::new(2, 1, 332))
    {
        return Err(LaunchError::UnsupportedClaudeVersion);
    }
    if !is_plain_path(&found.executable)
        || !HostPath::parse(OsFamily::Posix, &found.executable)
            .is_ok_and(|p| p.file_name().is_some())
    {
        return Err(LaunchError::BadExecutable);
    }
    for path in [helper, socket, spool] {
        if !HostPath::parse(OsFamily::Posix, path).is_ok_and(|p| p.file_name().is_some()) {
            return Err(LaunchError::BadGuardPaths);
        }
    }
    for word in request.args.iter().take_while(|word| *word != "--") {
        let flag = word.split('=').next().unwrap_or(word);
        if ["--bare", "--safe-mode", "--setting-sources"].contains(&flag) {
            return Err(LaunchError::Reserved {
                cli: request.cli,
                flag: flag.to_owned(),
            });
        }
    }
    build_plan(
        &found.executable,
        request,
        super::supervised_args(AgentCli::ClaudeCode),
        Some(GuardCheck {
            helper,
            socket,
            spool,
        }),
    )
}
