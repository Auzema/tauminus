// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{main_csp::wait_for_value, native_app_with, on_private_display, session_mode::item};
use std::time::Duration;
use tauri::Manager as _;

#[test]
#[ignore = "needs packaged assets, WebKitGTK, Xvfb and xclip"]
fn copied_diagnostics_match_the_packaged_report() {
    on_private_display(
        "preview::native::diagnostics::copied_diagnostics_match_the_packaged_report",
        |dir| {
            let label = "Report fixture host";
            let address = "report-host.example.invalid";
            let config = dir.join("config");
            std::fs::create_dir_all(&config).unwrap();
            let inventory = serde_json::json!({
                "version": tauminus_store::interchange::HOSTS_VERSION,
                "hosts": [{"id": "report-fixture", "label": label, "address": address}],
            });
            std::fs::write(config.join("hosts.json"), inventory.to_string()).unwrap();
            let mut context = tauri::generate_context!(test = true);
            // Settings reads updater state on startup. Keep the real plugin entirely offline.
            context.config_mut().plugins.0.get_mut("updater").unwrap()["endpoints"] =
                serde_json::json!([]);
            let mut app = native_app_with(dir, context, |app| {
                app.handle()
                    .plugin(tauri_plugin_updater::Builder::new().build())
                    .unwrap();
                assert!(app.manage(crate::update::Updates::default()));
            });
            item(&mut app, "button", "tauminus");
            item(&mut app, "[role=menuitem]", "Settings");
            item(
                &mut app,
                "nav[aria-label='Settings groups'] button",
                "About & diagnostics",
            );
            let buttons = "section[aria-label='About Tauminus'] button";
            item(&mut app, buttons, "View diagnostics");
            let report = wait_for_value(
                &mut app,
                r#"(() => {
                    const about = document.querySelector("section[aria-label='About Tauminus']");
                    const text = about?.querySelector("pre[aria-label='Diagnostics']")?.innerText;
                    return about?.querySelector("time") && text && !text.startsWith("Tauminus version unavailable,")
                        && text.split("\n").includes("Hosts: 1 (1 SSH)") ? text : null;
                })()"#,
            );
            let report = report.as_str().unwrap();
            assert!(!report.contains(label) && !report.contains(address));
            item(&mut app, buttons, "Copy diagnostics");
            assert_eq!(
                wait_for_value(
                    &mut app,
                    r#"document.querySelector("section[aria-label='About Tauminus'] output")?.textContent === "Diagnostics copied." || null"#,
                ),
                true
            );
            // Read the app's selection from another X11 client on the fixture's private display.
            let selection = tauri::async_runtime::block_on(async {
                tokio::time::timeout(
                    Duration::from_secs(10),
                    tokio::process::Command::new("xclip")
                        .args(["-selection", "clipboard", "-target", "UTF8_STRING", "-out"])
                        .kill_on_drop(true)
                        .output(),
                )
                .await
            })
            .expect("timed out reading the private clipboard")
            .expect("xclip reads the private clipboard");
            assert!(
                selection.status.success(),
                "{}",
                String::from_utf8_lossy(&selection.stderr)
            );
            assert_eq!(selection.stdout.as_slice(), report.as_bytes());
        },
    );
}
