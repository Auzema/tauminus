// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

#![cfg(target_os = "linux")]

use std::{env, fs, process::Command};

use tauminus_agents::launch::yolo_args;
use tauminus_domain::agent_launch::{AgentCli, YOLO_CODEX_VERSIONS};

/// The release in `TAUMINUS_CODEX_VERSION`, at `TAUMINUS_CODEX_CLI`, shows Full
/// Access with the planner's YOLO arguments in its own `/status`, offline
/// (#1040). Run it before adding a release to [`YOLO_CODEX_VERSIONS`].
#[test]
#[ignore = "requires an official Linux Codex executable and Python 3.11+"]
fn codex_yolo_gives_full_access_and_refuses_an_approval_policy() {
    let version = env::var("TAUMINUS_CODEX_VERSION").expect("set TAUMINUS_CODEX_VERSION");
    let codex =
        fs::canonicalize(env::var_os("TAUMINUS_CODEX_CLI").expect("set TAUMINUS_CODEX_CLI"))
            .unwrap();
    let result = Command::new("python3")
        .arg("-B")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/codex_yolo_policy.py"
        ))
        .arg(&version)
        .arg(codex)
        .args(yolo_args(AgentCli::Codex))
        .args(["--", "--model", "gpt-5.2-codex"])
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .status()
        .expect("run the Codex YOLO fixture");
    assert!(result.success(), "Codex YOLO fixture: {result}");
    assert!(
        YOLO_CODEX_VERSIONS.contains(&version.as_str()),
        "{version} passed; add it to YOLO_CODEX_VERSIONS"
    );
}
