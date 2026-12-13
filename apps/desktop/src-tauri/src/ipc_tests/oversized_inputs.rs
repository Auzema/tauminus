// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Bindings-driven oversized-input and deep-nesting IPC tests.
//!
//! Parses `apps/desktop/src/ipc/bindings.ts` directly so every command exposed
//! to the webview is automatically exercised with a 10 MiB string payload and
//! verified to be rejected by the pre-dispatch bounds check before
//! deserialization.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};
use tauri::WebviewWindowBuilder;
use tauri::ipc::{CallbackFn, InvokeBody};
use tauri::test::{INVOKE_KEY, get_ipc_response, mock_builder, mock_context, noop_assets};
use tauri::webview::InvokeRequest;

include!("../command_names.rs");

const BINDINGS_PATH: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../src/ipc/bindings.ts");
const TEN_MIB: usize = 10 * 1024 * 1024;

/// Extracts `(command_name -> [json_arg_keys])` from every `__TAURI_INVOKE`
/// call in `apps/desktop/src/ipc/bindings.ts`.
fn parse_bindings(source: &str) -> BTreeMap<String, Vec<String>> {
    let mut commands = BTreeMap::new();
    for chunk in source.split("__TAURI_INVOKE").skip(1) {
        let after_generics = if let Some(rest) = chunk.strip_prefix('<') {
            let Some((_, tail)) = rest.split_once('>') else {
                continue;
            };
            tail
        } else {
            chunk
        };
        let Some(after_open) = after_generics.strip_prefix("(\"") else {
            continue;
        };
        let Some((name, after_name)) = after_open.split_once('"') else {
            continue;
        };
        let Some((call_tail, _)) = after_name.split_once(')') else {
            panic!("unterminated __TAURI_INVOKE call for {name}");
        };
        let keys = if let Some((_, after_brace)) = call_tail.split_once('{') {
            let Some((inside, _)) = after_brace.split_once('}') else {
                panic!("unterminated argument object for {name}");
            };
            inside
                .split(',')
                .map(|entry| entry.split(':').next().unwrap_or(entry).trim())
                .filter(|key| !key.is_empty())
                .map(ToOwned::to_owned)
                .collect()
        } else {
            Vec::new()
        };
        let prev = commands.insert(name.to_owned(), keys);
        assert!(prev.is_none(), "duplicate command in bindings.ts: {name}");
    }
    commands
}

pub(crate) fn bound_commands() -> BTreeMap<String, Vec<String>> {
    parse_bindings(&std::fs::read_to_string(BINDINGS_PATH).expect("read bindings.ts"))
}

fn invoke_json(
    webview: &tauri::WebviewWindow<tauri::test::MockRuntime>,
    cmd: &str,
    body: Value,
) -> Result<Value, Value> {
    get_ipc_response(
        webview,
        InvokeRequest {
            cmd: cmd.into(),
            callback: CallbackFn(0),
            error: CallbackFn(1),
            url: if cfg!(windows) {
                "http://tauri.localhost"
            } else {
                "tauri://localhost"
            }
            .parse()
            .unwrap(),
            body: InvokeBody::Json(body),
            headers: tauri::http::HeaderMap::default(),
            invoke_key: INVOKE_KEY.to_string(),
        },
    )
    .map(|resp| resp.deserialize::<Value>().unwrap())
}

#[test]
fn every_command_rejects_ten_mib_string_input() {
    let source = std::fs::read_to_string(BINDINGS_PATH).expect("read bindings.ts");
    let bindings = parse_bindings(&source);

    let expected: BTreeSet<String> = COMMANDS.iter().map(ToString::to_string).collect();
    let extracted: BTreeSet<String> = bindings.keys().cloned().collect();
    assert_eq!(
        extracted, expected,
        "bindings.ts command set must match command_names.rs 1:1"
    );

    let app = mock_builder()
        .invoke_handler(crate::bounded_invoke_handler(
            crate::specta_builder().invoke_handler(),
        ))
        .build(mock_context(noop_assets()))
        .unwrap();
    let webview = WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
        .build()
        .unwrap();

    let oversized = "x".repeat(TEN_MIB);

    for &command in COMMANDS {
        let malformed = invoke_json(&webview, command, Value::Null).expect_err(command);
        assert_eq!(malformed["code"], "invalid_argument", "{command}");
        assert!(
            malformed["message"].as_str().unwrap().contains("object"),
            "{command}"
        );
        let key = bindings
            .get(command)
            .and_then(|keys| keys.first())
            .map_or("oversized", String::as_str);
        let mut payload = Map::with_capacity(1);
        payload.insert(key.to_owned(), Value::String(oversized.clone()));

        let Err(error) = invoke_json(&webview, command, Value::Object(payload)) else {
            panic!("{command} must reject oversized input");
        };
        assert_eq!(
            error["code"], "invalid_argument",
            "{command} returned unexpected error: {error}"
        );
        let message = error["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("exceeds"),
            "{command} error message should name the bound: {message}"
        );
    }
}

#[test]
fn deeply_nested_json_payload_is_rejected_before_dispatch() {
    let app = mock_builder()
        .invoke_handler(crate::bounded_invoke_handler(
            crate::specta_builder().invoke_handler(),
        ))
        .build(mock_context(noop_assets()))
        .unwrap();
    let webview = WebviewWindowBuilder::new(&app, "main", tauri::WebviewUrl::default())
        .build()
        .unwrap();

    let mut nested = Value::Null;
    for _ in 0..=crate::ipc_bounds::MAX_JSON_DEPTH {
        let mut map = Map::new();
        map.insert("a".to_owned(), nested);
        nested = Value::Object(map);
    }

    let error = invoke_json(&webview, "hosts_list", nested)
        .expect_err("payload nested deeper than MAX_JSON_DEPTH must be rejected");
    assert_eq!(
        error["code"], "invalid_argument",
        "unexpected error: {error}"
    );
    let message = error["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("depth"),
        "error message should name the nesting depth limit: {message}"
    );
}
