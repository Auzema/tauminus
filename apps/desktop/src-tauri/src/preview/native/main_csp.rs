// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    App, Fixture, Manager as _, Value, Wry, channel, native_app, on_private_display, pump,
};
use std::time::{Duration, Instant};

/// Read the result on the GUI thread while the webview processes events.
pub(super) fn wait_for_value(app: &mut App<Wry>, expression: &str) -> Value {
    let main = app.get_webview("main").unwrap();
    let (send, replies) = channel();
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        let send = send.clone();
        main.eval_with_callback(expression, move |result| {
            let _ = send.send(result);
        })
        .unwrap();
        pump(app, 100);
        for reply in replies.try_iter() {
            if let Ok(value) = serde_json::from_str::<Value>(&reply)
                && !value.is_null()
            {
                return value;
            }
        }
    }
    panic!("main webview did not produce a value for {expression}");
}

/// Build apps/desktop/dist first, then run this test with
/// --features tauri/custom-protocol -- --ignored --test-threads=1.
#[test]
#[ignore = "needs packaged assets, WebKitGTK and Xvfb"]
fn packaged_main_blocks_an_http_fetch() {
    on_private_display(
        "preview::native::main_csp::packaged_main_blocks_an_http_fetch",
        |dir| {
            let fixture = Fixture::start(vec![]);
            let origin = format!("http://127.0.0.1:{}", fixture.port);
            let url = format!("{origin}/csp-fetch");
            let mut app = native_app(dir);
            let main = app.get_webview("main").unwrap();

            // Stay on the shipped entry document. Neither the fixture nor the
            // test supplies a policy to this page.
            assert_eq!(
                wait_for_value(
                    &mut app,
                    "document.readyState === 'complete' && document.getElementById('root') ? location.href : null"
                ),
                "tauri://localhost/"
            );
            main.eval(format!(
                r"
            document.addEventListener('securitypolicyviolation', event => {{
                if (event.effectiveDirective === 'connect-src' &&
                    new URL(event.blockedURI, location.href).origin === '{origin}') {{
                    document.documentElement.dataset.violation =
                        event.disposition + ' ' + new URL(event.blockedURI).origin;
                }}
            }});
            fetch('{url}').then(
                () => {{ document.documentElement.dataset.fetchResult = 'delivered'; }},
                error => {{ document.documentElement.dataset.fetchResult = error.name; }}
            );"
            ))
            .unwrap();
            assert_eq!(
                wait_for_value(
                    &mut app,
                    "document.documentElement.dataset.fetchResult ?? null"
                ),
                "TypeError"
            );
            assert_eq!(
                wait_for_value(
                    &mut app,
                    "document.documentElement.dataset.violation ?? null"
                ),
                format!("enforce {origin}")
            );
            assert!(fixture.hits("/csp-fetch").is_empty());

            // The same engine and receiver must complete the identical fetch
            // from a regular document served by the fixture.
            main.navigate(format!("{origin}/csp-control").parse().unwrap())
                .unwrap();
            assert_eq!(
                wait_for_value(
                    &mut app,
                    "document.readyState === 'complete' && location.pathname === '/csp-control' ? location.origin : null"
                ),
                origin
            );
            main.eval(format!("fetch('{url}').then(r => {{ document.documentElement.dataset.control = String(r.status); }});")).unwrap();
            assert_eq!(
                wait_for_value(&mut app, "document.documentElement.dataset.control ?? null"),
                "200"
            );
            assert_eq!(fixture.hits("/csp-fetch").len(), 1);
        },
    );
}

/// Both supported desktop transports deliver an ordinary read, including the
/// first independent invoke after the engine reports an unavailable protocol.
#[test]
#[ignore = "needs packaged assets, WebKitGTK and Xvfb"]
fn packaged_main_completes_protocol_and_fallback_invokes() {
    on_private_display(
        "preview::native::main_csp::packaged_main_completes_protocol_and_fallback_invokes",
        |dir| {
            let mut app = native_app(dir);
            let main = app.get_webview("main").unwrap();
            wait_for_value(
                &mut app,
                "document.readyState === 'complete' && document.getElementById('root') ? location.href : null",
            );
            main.eval(
                r"
              (async () => {
                const invoke = window.__TAURI_INTERNALS__.invoke;
                const before = await invoke('local_home');
                const fetch = window.fetch.bind(window);
                let lost = 0;
                window.fetch = (input, init) => {
                  if (String(input).endsWith('/local_home') && init?.method === 'POST') {
                    lost += 1;
                    return Promise.reject(new TypeError('fixture transport unavailable'));
                  }
                  return fetch(input, init);
                };
                let rejected = false;
                try { await invoke('local_home'); } catch { rejected = true; }
                const after = await invoke('local_home');
                window.fetch = fetch;
                window.__transportResult = [before === after, rejected, lost];
              })().catch(() => { window.__transportResult = false; });",
            )
            .unwrap();
            assert_eq!(
                wait_for_value(&mut app, "window.__transportResult ?? null"),
                serde_json::json!([true, true, 1])
            );
        },
    );
}
