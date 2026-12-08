// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use serde_json::{Value, json};

const HELPER: &str = "/home/a user's tools/tauminus-guard";
const SOCKET: &str = "/run/user/1000/guard socket";
const SPOOL: &str = "/srv/state/guard spool";

fn claude() -> FoundAgent {
    FoundAgent {
        executable: "/usr/bin/claude".into(),
        version: Some("2.1.332".into()),
    }
}

#[test]
fn guard_and_journal_share_one_override_without_changing_the_users_agent_options() {
    let options = ["--model", "sonnet", "--effort", "high"];
    let mut launch = request(AgentCli::ClaudeCode, &options);
    let session = "f5a6b3c0-1234-4567-89ab-0123456789ab";
    launch.conversation = Some(session.into());
    launch.hook = Some(HookCommand::new("/opt/status", &[]).unwrap());
    let plan = plan_guarded_claude(&claude(), &launch, HELPER, SOCKET, SPOOL).unwrap();
    assert_eq!(plan.status, Source::Hook);
    assert_eq!(
        plan.env,
        [
            ("TAUMINUS_AGENT", AGENT.into()),
            ("TAUMINUS_SESSION", SESSION.into())
        ]
    );
    assert_eq!(
        argv(&plan)[..6],
        [
            "/usr/bin/claude",
            "--permission-mode",
            "default",
            "--session-id",
            session,
            "--settings"
        ]
    );
    assert_eq!(plan.argv[7..], options);
    let settings: Value = serde_json::from_str(&plan.argv[6]).unwrap();
    assert_eq!(settings["disableAllHooks"], false);
    assert_eq!(settings["disableAutoMode"], "disable");
    assert_eq!(settings["permissions"]["defaultMode"], "default");
    assert_eq!(
        settings["permissions"]["disableBypassPermissionsMode"],
        "disable"
    );
    assert_eq!(
        settings["permissions"]["ask"],
        json!(["Edit", "Write", "NotebookEdit", "mcp__*"])
    );
    let hooks = &settings["hooks"];
    let journal = json!({"hooks": [{"type": "command", "command": "'/opt/status'"}]});
    for event in CLAUDE_HOOK_EVENTS {
        assert_eq!(hooks[event][0], journal, "{event}");
    }
    let check = json!({"type": "command", "command": HELPER,
        "args": ["check", "--socket", SOCKET, "--spool", SPOOL], "onFailure": "block", "timeout": 330});
    assert_eq!(
        hooks["PreToolUse"][1],
        json!({"matcher":"Bash|Monitor|PowerShell", "hooks":[check]})
    );
    assert_eq!(
        hooks["PreSkillShellCommand"],
        json!([{"matcher":"Bash|PowerShell", "hooks":[check]}])
    );
    let mut probe = check;
    probe["args"].as_array_mut().unwrap().push(json!("--probe"));
    assert_eq!(hooks["SessionStart"][1], json!({"hooks":[probe]}));
}

#[test]
fn guarded_candidate_uses_only_a_supported_cli_and_absolute_host_paths() {
    let mut launch = request(AgentCli::ClaudeCode, &[]);
    let mut found = claude();
    for version in [None, Some("unknown"), Some("2.1.331"), Some("2.1.332-rc.1")] {
        found.version = version.map(str::to_owned);
        assert_eq!(
            plan_guarded_claude(&found, &launch, HELPER, SOCKET, SPOOL),
            Err(LaunchError::UnsupportedClaudeVersion)
        );
    }
    found.version = Some("2.2.0".into());
    let plan = plan_guarded_claude(&found, &launch, HELPER, SOCKET, SPOOL).unwrap();
    assert_eq!(plan.status, Source::Osc7501);
    for (helper, socket, spool) in [
        ("", SOCKET, SPOOL),
        (HELPER, "./socket", SPOOL),
        (HELPER, SOCKET, "/"),
    ] {
        assert_eq!(
            plan_guarded_claude(&found, &launch, helper, socket, spool),
            Err(LaunchError::BadGuardPaths)
        );
    }
    found.executable = "claude".into();
    assert_eq!(
        plan_guarded_claude(&found, &launch, HELPER, SOCKET, SPOOL),
        Err(LaunchError::BadExecutable)
    );
    launch.family = OsFamily::Windows;
    assert_eq!(
        plan_guarded_claude(&claude(), &launch, HELPER, SOCKET, SPOOL),
        Err(LaunchError::NotPosixClaude)
    );
    launch = request(AgentCli::Codex, &[]);
    assert_eq!(
        plan_guarded_claude(&claude(), &launch, HELPER, SOCKET, SPOOL),
        Err(LaunchError::NotPosixClaude)
    );
}

#[test]
fn the_guarded_candidate_refuses_arguments_that_disable_or_replace_its_hooks() {
    for (argument, flag) in [
        ("--bare", "--bare"),
        ("--bare=1", "--bare"),
        ("--setting-sources", "--setting-sources"),
        ("--safe-mode", "--safe-mode"),
        ("--settings", "--settings"),
        ("--permission-mode", "--permission-mode"),
        ("--allowed-tools", "--allowed-tools"),
        (
            "--dangerously-skip-permissions",
            "--dangerously-skip-permissions",
        ),
        (
            "--allow-dangerously-skip-permissions",
            "--allow-dangerously-skip-permissions",
        ),
    ] {
        let request = request(AgentCli::ClaudeCode, &[argument]);
        assert_eq!(
            plan_guarded_claude(&claude(), &request, HELPER, SOCKET, SPOOL),
            Err(LaunchError::Reserved {
                cli: AgentCli::ClaudeCode,
                flag: flag.into()
            })
        );
    }
}
