// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

#[test]
fn the_matrix_serialises_to_the_ipc_type_the_launcher_and_settings_read() {
    let json = serde_json::to_value(agent_capabilities(Some(HostFamilyView::Posix))).unwrap();
    let rows = json.as_array().unwrap();
    let ids: Vec<&str> = rows.iter().map(|row| row["id"].as_str().unwrap()).collect();
    assert_eq!(
        ids,
        ["claude-code", "codex", "opencode", "gemini-cli", "custom"]
    );

    let claude = &rows[0];
    assert_eq!(claude["name"], "Claude Code");
    assert_eq!(
        claude["launch"],
        serde_json::json!({ "state": "available" })
    );
    assert_eq!(claude["status"], "hook");
    assert!(claude["statusNote"].as_str().is_some());
    assert_eq!(claude["preToolHook"]["state"], "available");

    let codex = &rows[1];
    assert_eq!(codex["status"], "osc7501");
    assert_eq!(codex["preToolHook"]["state"], "needsConsent");
    assert_ne!(codex["preToolHook"]["reason"].as_str().unwrap(), "");

    let custom = &rows[4];
    assert_eq!(custom["status"], "process");
    assert!(custom["statusNote"].as_str().is_some());
    for key in ["structured", "resume", "preToolHook"] {
        assert_eq!(custom[key]["state"], "unavailable", "{key}");
        assert_ne!(custom[key]["reason"].as_str().unwrap(), "", "{key}");
    }
}

#[test]
fn the_matrix_follows_the_host_family_it_is_asked_for() {
    let windows = serde_json::to_value(agent_capabilities(Some(HostFamilyView::Windows))).unwrap();
    let claude = &windows[0];
    assert_eq!(claude["status"], "osc7501");
    assert_eq!(claude["preToolHook"]["state"], "unavailable");
    assert_ne!(claude["preToolHook"]["reason"].as_str().unwrap(), "");

    // Before the host's OS is known, the hook is limited to POSIX hosts.
    let unknown = serde_json::to_value(agent_capabilities(None)).unwrap();
    let claude = &unknown[0];
    assert_eq!(claude["preToolHook"]["state"], "limited");
    assert!(
        claude["preToolHook"]["reason"]
            .as_str()
            .unwrap()
            .contains("POSIX")
    );

    let family: HostFamilyView = serde_json::from_str("\"windows\"").unwrap();
    assert_eq!(family, HostFamilyView::Windows);
}
