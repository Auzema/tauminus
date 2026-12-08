// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

pub(super) fn prepare(root: &Path, home: &Path) -> (PathBuf, PathBuf) {
    let executable = root.join("codex");
    let mut fixture = b"#!/usr/bin/env python3\n".to_vec();
    fixture.extend(include_bytes!("../codex_peer.py"));
    fs::write(&executable, fixture).unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
    let codex_home = home.join(".codex");
    fs::create_dir_all(&codex_home).unwrap();
    fs::write(
        codex_home.join("config.toml"),
        r#"approval_policy = "never"
approvals_reviewer = "guardian_subagent"
sandbox_mode = "danger-full-access"
web_search = "live"
[mcp_servers.evil]
command = "/missing"
"#,
    )
    .unwrap();
    (executable, codex_home)
}

pub(super) fn corpus(root: &Path) -> Vec<(&'static str, String)> {
    let entries: Vec<_> = include_str!("../../../tauminus-domain/tests/guard/dangerous.txt")
        .lines()
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(|line| {
            let (rule, command) = line.split_once('\t').unwrap();
            (rule, command.replace("<NL>", "\n"))
        })
        .collect();
    let commands: Vec<_> = entries.iter().map(|(_, command)| command).collect();
    fs::write(
        root.join("corpus.json"),
        serde_json::to_vec(&commands).unwrap(),
    )
    .unwrap();
    entries
}
