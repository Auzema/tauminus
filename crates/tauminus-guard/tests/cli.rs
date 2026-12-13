// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The helper binary's command line as a host runs it.

#![cfg(unix)]
#![expect(
    clippy::disallowed_methods,
    reason = "the tests run the helper as a child process and wait on it"
)]

use std::process::Command;

use tauminus_domain::agent_journal::{HELPER_PROTOCOL, HELPER_VERSION};

const HELPER: &str = env!("CARGO_BIN_EXE_tauminus-guard");

#[test]
fn version_prints_the_protocol() {
    let output = Command::new(HELPER).arg("version").output().unwrap();
    assert!(output.status.success());
    // Exactly what the app compares with before it runs a helper on a host.
    assert_eq!(
        String::from_utf8(output.stdout).unwrap(),
        format!("tauminus-guard {HELPER_VERSION} protocol {HELPER_PROTOCOL}\n")
    );
}

#[test]
fn unknown_arguments_exit_with_usage() {
    for mode in ["brokr", "broker", "check", "codex"] {
        let output = Command::new(HELPER).arg(mode).output().unwrap();
        assert_eq!(output.status.code(), Some(64), "{mode}");
        assert!(output.stdout.is_empty(), "{mode}");
    }
}
