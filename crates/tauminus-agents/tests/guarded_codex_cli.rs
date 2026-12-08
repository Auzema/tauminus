// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(unix)]

use std::{env, fs, path::Path, process::Command};

use tauminus_agents::launch::{LaunchRequest, plan_guarded_codex};
use tauminus_app::ports::FoundAgent;
use tauminus_domain::{
    OsFamily,
    agent_launch::{AgentCli, AgentMode, LaunchToken},
};

#[test]
#[ignore = "requires the official Codex CLI executable, python3"]
#[expect(
    clippy::disallowed_methods,
    reason = "synchronous external CLI fixture"
)]
fn vendor_codex_holds_file_edits_and_sends_shell_commands_to_the_guard() {
    let cli = env::var("TAUMINUS_CODEX_CLI").expect("set TAUMINUS_CODEX_CLI to Codex CLI 0.172.0");
    let version = Command::new(&cli).arg("--version").output().unwrap();
    assert!(version.status.success());
    assert_eq!(
        String::from_utf8(version.stdout).unwrap().trim(),
        "codex-cli 0.172.0"
    );
    let binary_dir = env::current_exe().unwrap();
    let helper = env::var_os("TAUMINUS_GUARD_HELPER").map_or_else(
        || {
            binary_dir
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("tauminus-guard")
        },
        Into::into,
    );
    assert!(
        helper.is_file(),
        "build tauminus-guard or set TAUMINUS_GUARD_HELPER"
    );
    let root = Path::new("/tmp").join(format!("tcm-{:016x}", rand::random::<u64>()));
    fs::create_dir(&root).unwrap();
    let socket = root.join("guard/run/0123456789abcdef-0123456789abcdef.sock");
    let spool =
        root.join("home/.local/state/tauminus/guard-spool/0123456789abcdef-0123456789abcdef.jsonl");
    let plan = plan_guarded_codex(
        &FoundAgent {
            executable: cli,
            version: Some("0.172.0".into()),
        },
        &LaunchRequest {
            cli: AgentCli::Codex,
            mode: AgentMode::Supervised,
            args: vec!["--no-alt-screen".into()],
            agent: LaunchToken::from_bytes([1; 16]),
            session: Some(LaunchToken::from_bytes([2; 16])),
            hook: None,
            family: OsFamily::Posix,
            executable: None,
            conversation: None,
        },
        helper.to_str().unwrap(),
        socket.to_str().unwrap(),
        spool.to_str().unwrap(),
    )
    .unwrap();
    let result = Command::new("python3")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/guarded_codex.py"))
        .arg(&root)
        .arg(tauminus_domain::agent_journal::HELPER_PROTOCOL.to_string())
        .args(plan.argv)
        .env_clear()
        .envs(plan.env)
        .env("PYTHONDONTWRITEBYTECODE", "1")
        .env("PATH", env::var_os("PATH").unwrap())
        .status();
    fs::remove_dir_all(&root).unwrap();
    assert!(result.expect("run official Codex in a PTY").success());
}
