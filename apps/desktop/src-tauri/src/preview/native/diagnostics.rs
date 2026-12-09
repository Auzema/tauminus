// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    main_csp::wait_for_value, native_app_with, on_private_display_checked, session_mode::item,
};
use crate::ipc_tests::SecretFlowCanaries;
use std::sync::Arc;
use std::time::Duration;
use tauminus_app::vault::{IdentityInput, Vault};
use tauri::Manager as _;

const HOST_LABEL: &str = "Report fixture host";
const HOST_ADDRESS: &str = "report-host.example.invalid";
const MASTER: &str = "fixture-737-diagnostics-master";
const NAME: &str = "fixture-737-diagnostics-identity";
const USER: &str = "fixture-737-diagnostics-user";
const PASSWORD: &str = "fixture-737-diagnostics-password";
const PRIVATE_KEY: &str = "fixture-737-diagnostics-private-key";
const PASSPHRASE: &str = "fixture-737-diagnostics-passphrase";

fn canaries() -> SecretFlowCanaries {
    SecretFlowCanaries(vec![
        HOST_LABEL,
        HOST_ADDRESS,
        MASTER,
        NAME,
        USER,
        PASSWORD,
        PRIVATE_KEY,
        PASSPHRASE,
    ])
}

fn seed_identity(vault: &Vault) {
    tauri::async_runtime::block_on(async {
        vault.create(MASTER.to_owned().into()).await.unwrap();
        let id = vault
            .save_identity(IdentityInput {
                name: NAME.into(),
                user: Some(USER.into()),
                password: Some(PASSWORD.to_owned().into()),
                private_key: Some(PRIVATE_KEY.to_owned().into()),
                passphrase: Some(PASSPHRASE.to_owned().into()),
                ..IdentityInput::default()
            })
            .await
            .unwrap();
        let identity = vault.peek(&id).await.unwrap().unwrap();
        assert!(identity.name == NAME && identity.user.as_deref() == Some(USER));
        let saved = vault.credentials(&id).await.unwrap();
        for (slot, marker) in [
            (saved.password, PASSWORD),
            (saved.private_key, PRIVATE_KEY),
            (saved.passphrase, PASSPHRASE),
        ] {
            assert!(slot.as_deref().map(String::as_str) == Some(marker));
        }
    });
}

#[test]
#[ignore = "needs packaged assets, WebKitGTK, Xvfb and xclip"]
fn copied_diagnostics_match_the_packaged_report() {
    on_private_display_checked(
        "preview::native::diagnostics::copied_diagnostics_match_the_packaged_report",
        |dir| {
            let markers = canaries();
            let config = dir.join("config");
            std::fs::create_dir_all(&config).unwrap();
            let inventory = serde_json::json!({
                "version": tauminus_store::interchange::HOSTS_VERSION,
                "hosts": [{"id": "report-fixture", "label": HOST_LABEL, "address": HOST_ADDRESS}],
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
            seed_identity(&app.state::<Arc<Vault>>());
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
            markers.check("displayed diagnostics", report.as_bytes());
            assert!(
                report.lines().any(|line| line == "Identities: 1"),
                "the report must count the saved identity"
            );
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
            // xclip's stdout is the actual selection. Inspect both streams before any error replay.
            markers.check_output(&selection);
            assert!(
                selection.status.success(),
                "{}",
                String::from_utf8_lossy(&selection.stderr)
            );
            assert!(
                selection.stdout.as_slice() == report.as_bytes(),
                "copied diagnostics differ from the displayed report"
            );
        },
        |output| canaries().check_output(output),
    );
}
