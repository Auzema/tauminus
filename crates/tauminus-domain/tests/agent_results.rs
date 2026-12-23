// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Writes `docs/agent-results.md` from the evidence slots (#1061). Run by
//! `cargo xtask bindings`; `cargo xtask ci` fails when the file is stale.

use std::path::Path;

use tauminus_domain::agent_product::evidence::results_table;

#[test]
fn export_agent_results() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/agent-results.md");
    std::fs::write(path, results_table()).expect("docs/ is writable");
}
