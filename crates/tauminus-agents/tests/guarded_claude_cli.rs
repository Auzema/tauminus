// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(unix)]

use std::{env, fs, path::Path, process::Command};

use tauminus_agents::launch::{LaunchRequest, plan_guarded_claude};
use tauminus_app::ports::FoundAgent;
use tauminus_domain::{
    OsFamily,
    agent_launch::{AgentCli, AgentMode, LaunchToken},
};

// TAUMINUS_CLAUDE_CLI=/absolute/path/to/claude cargo test -p tauminus-agents
// --test guarded_claude_cli -- --ignored --nocapture
#[test]
#[ignore = "requires the official Linux Claude Code 2.1.332 executable, python3, and pwsh"]
#[expect(
    clippy::disallowed_methods,
    reason = "this synchronous fixture checks the external CLI's version before running it"
)]
fn guarded_plan_keeps_file_approval_and_displays_shell_denial() {
    let cli = env::var("TAUMINUS_CLAUDE_CLI").expect("set the path to Claude Code v2.1.332");
    let version = Command::new(&cli)
        .env_clear()
        .arg("--version")
        .output()
        .unwrap();
    assert!(version.status.success());
    let version = String::from_utf8(version.stdout).unwrap();
    assert_eq!(version.split_whitespace().next(), Some("2.1.332"));
    let dir = env::temp_dir().join(format!("tauminus-claude-test-{:x}", rand::random::<u64>()));
    fs::create_dir(&dir).unwrap();
    let request = LaunchRequest {
        cli: AgentCli::ClaudeCode,
        mode: AgentMode::Supervised,
        args: vec![],
        agent: LaunchToken::parse("0123456789abcdef0123456789abcdef").unwrap(),
        session: None,
        hook: None,
        family: OsFamily::Posix,
        executable: None,
        conversation: None,
    };
    let found = FoundAgent {
        executable: cli,
        version: Some("2.1.332".into()),
    };
    let plan = plan_guarded_claude(
        &found,
        &request,
        dir.join("guard").to_str().unwrap(),
        dir.join("socket").to_str().unwrap(),
        dir.join("spool").to_str().unwrap(),
    )
    .unwrap();
    let result = Command::new("python3")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/guarded_claude/terminal.py"))
        .arg(&dir)
        .args(plan.argv)
        .env_clear()
        .envs(plan.env)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .envs(env::var_os("TAUMINUS_TEST_PWSH").map(|path| ("TAUMINUS_TEST_PWSH", path)))
        .status();
    fs::remove_dir_all(dir).unwrap();
    assert!(
        result
            .expect("run offline Claude Code terminal fixture")
            .success()
    );
}
