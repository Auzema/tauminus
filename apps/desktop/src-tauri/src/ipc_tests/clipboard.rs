// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;

use serde_json::json;
use tauminus_app::{SessionManager, vault::Vault};
use tauminus_domain::{SessionKind, SessionMeta, clipboard::encode_osc52_payload};
use tauri::{Manager as _, ipc::Channel};

use super::{SecretFlowCanaries, app, attach_terminal, call, save_password_identity, setting};

const MASTER: &str = "fixture-228-clipboard-master";
const PASSWORD: &str = r"fixture-228\clipboard-password";
const PRIVATE_CLIP: &str = "fixture-228-private-selection";

fn clipboard_canaries() -> SecretFlowCanaries {
    SecretFlowCanaries(vec![MASTER, PASSWORD, PRIVATE_CLIP])
}

#[test]
#[ignore = "uses a private Xvfb display and its own OS clipboard"]
fn saved_credentials_stay_private_when_clipboard_access_changes() {
    if clipboard_canaries()
        .checked_child(saved_credentials_stay_private_when_clipboard_access_changes)
    {
        return;
    }
    crate::preview::on_private_display(
        "ipc_tests::clipboard::saved_credentials_stay_private_when_clipboard_access_changes",
        |_| {
            let (app, _scratch) = app("clipboard-secret-flow");
            app.manage(clipboard_canaries());
            let identity = save_password_identity(&app, MASTER, PASSWORD);
            let hosts = call(
                &app,
                "host_save",
                json!({"host":{"label":"Clipboard fixture","address":"example.invalid","settings":{"identity":identity}}}),
            )
            .unwrap();
            let host = hosts["hosts"][0]["id"].as_str().unwrap();
            let saved = tauri::async_runtime::block_on(crate::ssh::login(
                &app.state::<crate::hosts::Hosts>(),
                &app.state::<Arc<Vault>>(),
                &app.state::<crate::sync::Gate>(),
                host,
            ))
            .unwrap()
            .saved();
            let open = || {
                tauri::async_runtime::block_on(async {
                    attach_terminal(
                        &app.state::<Arc<SessionManager>>(),
                        SessionMeta {
                            host: Some(saved.clone()),
                            ..SessionMeta::of(SessionKind::Ssh)
                        },
                        Channel::new(|_| Ok(())),
                    )
                })
            };
            let (first, _first_events, _first_writer) = open();
            let (second, _second_events, _second_writer) = open();
            let read = |id| call(&app, "clipboard_osc52_read", json!({"sessionId":id})).unwrap();
            let payload = encode_osc52_payload("public terminal copy").unwrap();
            let write = |id| {
                call(
                    &app,
                    "clipboard_osc52_write",
                    json!({"sessionId":id,"payload":payload}),
                )
                .unwrap()
            };
            let denied = json!({"kind":"denied","hostId":host});
            let mut os = arboard::Clipboard::new().unwrap();
            os.set_text(PRIVATE_CLIP).unwrap();
            assert_eq!(read(first.get()), denied);
            assert_eq!(write(first.get()), denied);
            assert!(
                os.get_text().unwrap() == PRIVATE_CLIP,
                "denied write changed the selection"
            );

            call(
                &app,
                "clipboard_write_text",
                json!({"text":"public desktop copy"}),
            )
            .unwrap();
            assert_eq!(os.get_text().unwrap(), "public desktop copy");
            call(
                &app,
                "clipboard_allow_session",
                json!({"sessionId":first.get(),"access":"write"}),
            )
            .unwrap();
            assert_eq!(write(first.get()), json!({"kind":"allowed"}));
            assert_eq!(os.get_text().unwrap(), "public terminal copy");
            assert_eq!(
                call(&app, "clipboard_read_text", json!({})).unwrap(),
                "public terminal copy"
            );
            assert_eq!(read(first.get()), denied);
            assert_eq!(write(second.get()), denied);

            let allowed = call(
                &app,
                "clipboard_allow_host",
                json!({"sessionId":first.get(),"access":"read"}),
            )
            .unwrap();
            assert_eq!(allowed["hostId"], host);
            assert_eq!(
                setting(&allowed["settings"], "terminal.clipboard")["value"],
                json!({"text":"both"})
            );
            assert_eq!(
                read(second.get()),
                json!({"kind":"allowed","payload":payload})
            );
            assert_eq!(write(second.get()), json!({"kind":"allowed"}));
            assert_eq!(os.get_text().unwrap(), "public terminal copy");
        },
    );
}

#[test]
#[ignore = "uses a private Xvfb display"]
#[expect(
    clippy::print_stderr,
    reason = "the private-display child must write the control marker to stderr"
)]
fn private_display_stderr_reaches_the_process_check() {
    const MARKER: &str = "fixture-228-private-display-stderr-control";
    let result = std::panic::catch_unwind(|| {
        SecretFlowCanaries(vec![MARKER])
            .checked_child(private_display_stderr_reaches_the_process_check)
    });
    match result {
        Ok(false) => crate::preview::on_private_display(
            "ipc_tests::clipboard::private_display_stderr_reaches_the_process_check",
            |_| eprintln!("{MARKER}"),
        ),
        Ok(true) => panic!("the parent accepted a private-display marker on stderr"),
        // Some xvfb-run versions redirect the child's stderr to their own stdout.
        Err(failure) => assert!(matches!(
            failure.downcast_ref::<String>().map(String::as_str),
            Some("secret in fixture stderr" | "secret in fixture stdout")
        )),
    }
}
