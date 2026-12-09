// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(unix)]

use std::{env, fs, path::PathBuf, process::Command};

use tauminus_agents::launch::{LaunchRequest, plan_supervised_codex};
use tauminus_app::ports::FoundAgent;
use tauminus_domain::{
    OsFamily,
    agent_launch::{AgentCli, AgentMode, LaunchToken, SUPERVISED_CODEX_VERSIONS},
};

#[test]
#[ignore = "requires an official Codex executable, the built helper, tmux and Python 3.11+"]
fn supervised_codex_keeps_human_approval_on_fresh_and_resumed_threads() {
    let version = env::var("TAUMINUS_CODEX_VERSION").expect("set TAUMINUS_CODEX_VERSION");
    assert!(
        SUPERVISED_CODEX_VERSIONS.contains(&version.as_str()),
        "{version}"
    );
    let codex =
        fs::canonicalize(env::var_os("TAUMINUS_CODEX_CLI").expect("set TAUMINUS_CODEX_CLI"))
            .unwrap();
    let helper = env::var_os("TAUMINUS_GUARD_HELPER").map_or_else(
        || {
            env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("tauminus-guard")
        },
        PathBuf::from,
    );
    let helper =
        fs::canonicalize(helper).expect("build tauminus-guard or set TAUMINUS_GUARD_HELPER");
    let agent = FoundAgent {
        executable: codex.to_str().unwrap().to_owned(),
        version: Some(version.clone()),
    };
    let request = LaunchRequest {
        cli: AgentCli::Codex,
        mode: AgentMode::Supervised,
        args: Vec::new(),
        agent: LaunchToken::from_bytes([1; 16]),
        session: Some(LaunchToken::from_bytes([2; 16])),
        hook: None,
        family: OsFamily::Posix,
        executable: None,
        conversation: None,
    };
    let plan = plan_supervised_codex(&agent, &request, helper.to_str().unwrap()).unwrap();
    let mut driver = Command::new("python3");
    driver.arg("-B").arg(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/supervised_codex.py"
    ));
    if env::var_os("TAUMINUS_CODEX_MANAGED_FIXTURE").is_some() {
        driver.arg("--managed");
    }
    let result = driver
        .arg(version)
        .args(plan.argv)
        .env_clear()
        .envs(plan.env)
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .status()
        .expect("run the offline TUI fixture");
    assert!(result.success(), "Codex TUI policy fixture: {result}");
}
