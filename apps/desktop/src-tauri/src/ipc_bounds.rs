// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Universal pre-dispatch IPC payload bounds.
//!
//! Every IPC invocation passes through [`check_invoke_body`] after Tauri reads the body and before
//! Specta deserializes command arguments, so oversized strings, raw binary
//! bodies, and deeply nested JSON payloads are rejected uniformly at the
//! boundary without echoing attacker-controlled input.

mod fallback;
mod ingress;
pub(crate) use fallback::{attach, configure};
pub(crate) use ingress::read_body;

use serde_json::Value;
use tauri::ipc::InvokeBody;

use crate::ipc::{CommandError, ErrorCode};

/// Maximum nesting depth for JSON objects and arrays in an IPC payload.
pub(crate) const MAX_JSON_DEPTH: usize = 64;

/// Default maximum byte length for any JSON string (or object key) in an IPC
/// payload. Strictly below 10 MiB.
pub(crate) const MAX_STRING_BYTES: usize = 1024 * 1024;

// A managed Raw send wraps one complete prepared batch without a trailing Enter.
const RAW_NOTE_FRAME_BYTES: usize =
    crate::agents::chat::MAX_INPUT_BYTES + "\x1b[200~".len() + "\x1b[201~".len();
const RAW_NOTE_METADATA_BYTES: usize = 4096;

/// Maximum byte length for strings sent to `clipboard_write_text`, matching
/// its documented ceiling (`clipboard::MAX_TEXT`, 8 MiB, strictly below 10 MiB).
pub(crate) const MAX_CLIPBOARD_STRING_BYTES: usize = crate::clipboard::MAX_TEXT;

/// Maximum byte length for the serialized start screen sent to
/// `recording_start`, matching `tauminus_app::recording::MAX_INITIAL` (4 MiB,
/// strictly below 10 MiB).
pub(crate) const MAX_RECORDING_INITIAL_STRING_BYTES: usize = tauminus_app::recording::MAX_INITIAL;

/// Default maximum total byte length across all JSON strings and object keys
/// in an IPC payload (2 MiB).
pub(crate) const MAX_TOTAL_STRING_BYTES: usize = 2 * 1024 * 1024;

/// Total string byte ceiling for Git commands with index or rollback path selections: `git_changes`
/// accepts up to 20,000 paths and 8 MiB of path bytes (plus JSON keys).
pub(crate) const MAX_GIT_STAGE_TOTAL_BYTES: usize = 8 * 1024 * 1024 + 64 * 1024;

/// Total string byte ceiling for `recording_save_bookmarks`: the domain allows
/// up to 1,000 bookmarks of up to 4,096 bytes each (plus JSON keys).
pub(crate) const MAX_RECORDING_BOOKMARKS_TOTAL_BYTES: usize = 4 * 1024 * 1024 + 256 * 1024;

/// Maximum total number of elements across all JSON arrays in an IPC payload.
pub(crate) const MAX_ARRAY_ITEMS: usize = 65_536;

/// Raw binary ceiling for `fs_write` and `inspector_write` (matching their
/// `MAX_EDIT_BYTES * 3` file-edit ceiling).
const MAX_EDIT_RAW_BYTES: usize = 30 * 1024 * 1024;

/// Per-command single-string limits for handlers whose documented contracts
/// legitimately exceed the 1 MiB default:
/// - `clipboard_write_text`: 8 MiB (`clipboard::MAX_TEXT`, < 10 MiB).
/// - `recording_start`: 4 MiB (`tauminus_app::recording::MAX_INITIAL`, < 10 MiB).
fn max_string_bytes(command: &str) -> usize {
    match command {
        "session_write_reply" => 32,
        "agent_chat_send" | "agent_chat_raw_note_receipt" => crate::agents::chat::MAX_INPUT_BYTES,
        "clipboard_write_text" => MAX_CLIPBOARD_STRING_BYTES,
        "recording_start" => MAX_RECORDING_INITIAL_STRING_BYTES,
        _ => MAX_STRING_BYTES,
    }
}

/// Per-command total string byte limits matching handler contracts that can
/// legitimately exceed the 2 MiB default:
/// - `clipboard_write_text`: 8 MiB + 64 KiB for JSON keys.
/// - `recording_start`: 4 MiB + 64 KiB for title/keys.
/// - `recording_save_bookmarks`: 1,000 × 4 KiB labels + 256 KiB for keys.
/// - Git commands with path selections: 8 MiB of path bytes (`git_changes`) + 64 KiB.
fn max_total_string_bytes(command: &str) -> usize {
    match command {
        // Include the session key, every supported note ID and both JSON keys.
        "agent_chat_send" | "agent_chat_raw_note_receipt" => {
            crate::agents::chat::MAX_INPUT_BYTES
                + 4096
                + tauminus_domain::diff_notes::MAX_NOTES_PER_PROJECT
                    * (tauminus_app::state::MAX_ID_BYTES + "id".len() + "revision".len())
        }
        "clipboard_write_text" => MAX_CLIPBOARD_STRING_BYTES + 64 * 1024,
        "recording_start" => MAX_RECORDING_INITIAL_STRING_BYTES + 64 * 1024,
        "recording_save_bookmarks" => MAX_RECORDING_BOOKMARKS_TOTAL_BYTES,
        "git_stage" | "git_unstage" | "git_rollback" | "git_select_commit_tree" => {
            MAX_GIT_STAGE_TOTAL_BYTES
        }
        _ => MAX_TOTAL_STRING_BYTES,
    }
}

fn max_raw_bytes(command: &str) -> usize {
    match command {
        "fs_write" | "inspector_write" => MAX_EDIT_RAW_BYTES,
        "recording_save_checkpoints" => crate::recordings::MAX_CHECKPOINTS,
        _ => 0,
    }
}

// Only the top-level paste may use the extra bytes. The command verifies the
// live Raw turn and compares the contents with the saved project batch.
fn check_user_send(args: &Value) -> Result<(), CommandError> {
    if let Some(data) = args["data"].as_str()
        && data.len() > MAX_STRING_BYTES
        && data.len() <= RAW_NOTE_FRAME_BYTES
        && data.starts_with("\x1b[200~")
        && data.ends_with("\x1b[201~")
        && let Some([guard]) = args["guards"].as_array().map(Vec::as_slice)
        && let Some(session) = args["session"].as_u64()
        && guard["session"].as_u64() == Some(session)
        && let Some(conversation) = guard["rawNoteConversation"].as_str()
        && !conversation.is_empty()
    {
        return check_json_value(args, data.len(), data.len() + RAW_NOTE_METADATA_BYTES);
    }
    check_json_value(args, MAX_STRING_BYTES, MAX_TOTAL_STRING_BYTES)
}

/// Validates an IPC request body against universal size and nesting bounds
/// before command argument deserialization.
pub(crate) fn check_invoke_body(command: &str, body: &InvokeBody) -> Result<(), CommandError> {
    match body {
        InvokeBody::Json(value) if !value.is_object() => Err(CommandError::new(
            ErrorCode::InvalidArgument,
            "IPC arguments must be an object",
        )),
        InvokeBody::Json(value) if command == "agent_write_user_send" => check_user_send(value),
        InvokeBody::Json(value) => check_json_value(
            value,
            max_string_bytes(command),
            max_total_string_bytes(command),
        ),
        InvokeBody::Raw(bytes) => {
            let limit = max_raw_bytes(command);
            if bytes.len() > limit {
                return Err(CommandError::new(
                    ErrorCode::LimitReached,
                    format!("IPC raw payload exceeds {limit} bytes"),
                ));
            }
            Ok(())
        }
    }
}

fn check_json_value(
    root: &Value,
    max_string: usize,
    max_total_string: usize,
) -> Result<(), CommandError> {
    let mut budget = JsonBudget {
        max_string,
        remaining_string_bytes: max_total_string,
        max_total_string,
        remaining_items: MAX_ARRAY_ITEMS,
    };
    budget.check(root, 0)
}

struct JsonBudget {
    max_string: usize,
    remaining_string_bytes: usize,
    max_total_string: usize,
    remaining_items: usize,
}

impl JsonBudget {
    fn string(&mut self, value: &str, kind: &str) -> Result<(), CommandError> {
        if value.len() > self.max_string {
            return Err(CommandError::new(
                ErrorCode::InvalidArgument,
                format!("IPC payload {kind} exceeds {} bytes", self.max_string),
            ));
        }
        self.remaining_string_bytes = self
            .remaining_string_bytes
            .checked_sub(value.len())
            .ok_or_else(|| {
                CommandError::new(
                    ErrorCode::InvalidArgument,
                    format!(
                        "IPC payload total string size exceeds {} bytes",
                        self.max_total_string
                    ),
                )
            })?;
        Ok(())
    }

    // Visit siblings one at a time. Only the bounded nesting depth occupies the
    // call stack, regardless of the number of entries in the parsed request.
    fn check(&mut self, value: &Value, depth: usize) -> Result<(), CommandError> {
        if depth == MAX_JSON_DEPTH && (value.is_array() || value.is_object()) {
            return Err(CommandError::new(
                ErrorCode::InvalidArgument,
                format!("IPC JSON payload exceeds maximum nesting depth of {MAX_JSON_DEPTH}"),
            ));
        }
        match value {
            Value::String(text) => self.string(text, "string")?,
            Value::Array(items) => {
                self.remaining_items =
                    self.remaining_items
                        .checked_sub(items.len())
                        .ok_or_else(|| {
                            CommandError::new(
                                ErrorCode::InvalidArgument,
                                format!("IPC payload array item count exceeds {MAX_ARRAY_ITEMS}"),
                            )
                        })?;
                for item in items {
                    self.check(item, depth + 1)?;
                }
            }
            Value::Object(entries) => {
                for (key, item) in entries {
                    self.string(key, "key")?;
                    self.check(item, depth + 1)?;
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn nested_array(depth: usize) -> Value {
        let mut value = Value::Null;
        for _ in 0..depth {
            value = Value::Array(vec![value]);
        }
        value
    }

    fn nested_object(depth: usize) -> Value {
        let mut value = Value::Null;
        for _ in 0..depth {
            let mut map = serde_json::Map::new();
            map.insert("n".to_owned(), value);
            value = Value::Object(map);
        }
        value
    }

    #[test]
    fn counts_keys_and_values_across_siblings_with_a_small_byte_budget() {
        let value = json!({ "a": ["bc", {"d": "é"}], "z": true });
        assert!(check_json_value(&value, 2, 7).is_ok());
        assert!(check_json_value(&value, 2, 6).is_err());
    }

    #[test]
    fn accepts_small_json_and_raw_payloads() {
        let body =
            InvokeBody::Json(json!({ "id": "host-1", "data": "hello", "nested": [1, true] }));
        assert!(check_invoke_body("session_write", &body).is_ok());
        assert!(check_invoke_body("fs_write", &InvokeBody::Raw(vec![0u8; 1024])).is_ok());
    }

    #[test]
    fn raw_frame_and_metadata_are_bounded_before_dispatch() {
        let command = "agent_write_user_send";
        let request = tauri::http::Request::builder()
            .uri(format!("ipc://localhost/{command}"))
            .header("content-type", "application/json");
        let input = |size| {
            json!({
                "session":1,"data":format!("\x1b[200~{}\x1b[201~", "x".repeat(size)),
                "guards":[{"session":1,"epoch":0,"seen":null,"rawNoteConversation":"conversation"}],
                "confirmed":null,"offerConfirmation":null
            })
        };
        let limit = crate::agents::chat::MAX_INPUT_BYTES;
        let mut args = input(limit);
        let wire = serde_json::to_vec(&args).unwrap();
        let (bytes, _receipt) = read_body(&request, &mut wire.as_slice(), None).unwrap();
        let body = InvokeBody::Json(serde_json::from_slice(&bytes).unwrap());
        assert!(check_invoke_body(command, &body).is_ok());
        assert!(check_invoke_body("agent_write_input", &body).is_err());
        assert!(check_invoke_body("session_write", &body).is_err());

        let over = input(limit + 1);
        let wire = serde_json::to_vec(&over).unwrap();
        assert!(read_body(&request, &mut wire.as_slice(), Some(wire.len())).is_err());
        assert!(check_invoke_body(command, &InvokeBody::Json(over)).is_err());
        args["extra"] = json!("x".repeat(RAW_NOTE_METADATA_BYTES));
        assert!(check_invoke_body(command, &InvokeBody::Json(args)).is_err());
    }

    #[test]
    fn ordinary_user_sends_keep_the_original_string_and_total_limits() {
        let check = |args| check_invoke_body("agent_write_user_send", &InvokeBody::Json(args));
        let text = "x".repeat(MAX_STRING_BYTES);
        assert!(check(json!({"data":text})).is_ok());
        assert!(check(json!({"data":format!("{text}x")})).is_err());
        assert!(check(json!({"data":text,"other":text})).is_err());
        let extra = "x".repeat(MAX_TOTAL_STRING_BYTES - MAX_STRING_BYTES - "dataother".len());
        assert!(check(json!({"data":text,"other":extra})).is_ok());
        assert!(check(json!({"data":text,"other":format!("{extra}x")})).is_err());
        let mut args = json!({
            "session":1,"data":format!("\x1b[200~{text}\x1b[201~"),
            "guards":[{"session":1,"epoch":0,"seen":null}]
        });
        assert!(check(args.clone()).is_err());
        args["guards"][0]["rawNoteConversation"] = json!("conversation");
        args["guards"][0]["session"] = json!(2);
        assert!(check(args.clone()).is_err());
        args["guards"][0]["session"] = json!(1);
        args["data"] = json!(format!("{text}x"));
        assert!(check(args).is_err());
    }

    #[test]
    fn accepts_a_complete_diff_note_batch_only_for_the_chat_sender() {
        let limit = crate::agents::chat::MAX_INPUT_BYTES;
        let versions: Vec<_> = (0..tauminus_domain::diff_notes::MAX_NOTES_PER_PROJECT)
            .map(|i| {
                let id = format!("{i:0width$x}", width = tauminus_app::state::MAX_ID_BYTES);
                json!({"id": id, "revision": u32::MAX})
            })
            .collect();
        let payload = InvokeBody::Json(json!({
            "text": "a".repeat(limit),
            "generation": "g",
            "key": {"name": "k"},
            "noteVersions": versions
        }));
        assert!(check_invoke_body("agent_chat_send", &payload).is_ok());
        assert!(check_invoke_body("session_write", &payload).is_err());
        let over = InvokeBody::Json(json!({"text":"a".repeat(limit+1)}));
        assert!(check_invoke_body("agent_chat_send", &over).is_err());
    }

    #[test]
    fn enforces_json_nesting_depth_limit() {
        assert!(
            check_json_value(
                &nested_array(MAX_JSON_DEPTH),
                MAX_STRING_BYTES,
                MAX_TOTAL_STRING_BYTES
            )
            .is_ok()
        );

        let over_array = nested_array(MAX_JSON_DEPTH + 1);
        let err =
            check_json_value(&over_array, MAX_STRING_BYTES, MAX_TOTAL_STRING_BYTES).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        assert!(
            err.message.contains(&MAX_JSON_DEPTH.to_string()),
            "{}",
            err.message
        );

        let over_object = InvokeBody::Json(nested_object(MAX_JSON_DEPTH + 1));
        let err = check_invoke_body("hosts_list", &over_object).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        assert!(
            err.message.contains(&MAX_JSON_DEPTH.to_string()),
            "{}",
            err.message
        );
    }

    #[test]
    fn enforces_default_string_limit_without_echoing_input() {
        let at_limit = InvokeBody::Json(json!({ "data": "a".repeat(MAX_STRING_BYTES) }));
        assert!(check_invoke_body("session_write", &at_limit).is_ok());

        let sentinel = "SECRET_SENTINEL_MARKER";
        let mut oversized = String::with_capacity(MAX_STRING_BYTES + 1);
        oversized.push_str(sentinel);
        oversized.extend(std::iter::repeat_n(
            'x',
            MAX_STRING_BYTES + 1 - sentinel.len(),
        ));
        let over_limit = InvokeBody::Json(json!({ "data": oversized }));
        let err = check_invoke_body("session_write", &over_limit).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        assert!(
            err.message.contains(&MAX_STRING_BYTES.to_string()),
            "{}",
            err.message
        );
        assert!(
            !err.message.contains(sentinel),
            "error must not echo oversized input"
        );
    }

    #[test]
    fn allows_clipboard_write_text_up_to_8_mib_and_rejects_10_mib() {
        let eight_mib = InvokeBody::Json(json!({ "text": "c".repeat(MAX_CLIPBOARD_STRING_BYTES) }));
        assert!(check_invoke_body("clipboard_write_text", &eight_mib).is_ok());

        let over_eight =
            InvokeBody::Json(json!({ "text": "c".repeat(MAX_CLIPBOARD_STRING_BYTES + 1) }));
        let err = check_invoke_body("clipboard_write_text", &over_eight).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        assert!(
            err.message
                .contains(&MAX_CLIPBOARD_STRING_BYTES.to_string()),
            "{}",
            err.message
        );

        let ten_mib = InvokeBody::Json(json!({ "text": "c".repeat(10 * 1024 * 1024) }));
        let err = check_invoke_body("clipboard_write_text", &ten_mib).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
    }

    #[test]
    fn checkpoints_accept_large_binary_snapshots() {
        let body = InvokeBody::Raw(vec![b'x'; 11 * 1024 * 1024]);
        assert!(check_invoke_body("recording_save_checkpoints", &body).is_ok());
        assert_eq!(
            max_raw_bytes("recording_save_checkpoints"),
            crate::recordings::MAX_CHECKPOINTS
        );
    }

    #[test]
    fn allows_recording_start_initial_up_to_max_initial() {
        let two_mib = InvokeBody::Json(json!({ "initial": "r".repeat(2 * 1024 * 1024) }));
        assert!(check_invoke_body("recording_start", &two_mib).is_ok());

        let over_limit = InvokeBody::Json(json!({
            "initial": "r".repeat(MAX_RECORDING_INITIAL_STRING_BYTES + 1)
        }));
        let err = check_invoke_body("recording_start", &over_limit).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        assert!(
            err.message
                .contains(&MAX_RECORDING_INITIAL_STRING_BYTES.to_string()),
            "{}",
            err.message
        );
    }

    #[test]
    fn allows_large_git_stage_and_bookmarks_totals_up_to_their_caps() {
        let one_mib = "p".repeat(MAX_STRING_BYTES);
        let stage_ok = InvokeBody::Json(json!({ "paths": vec![one_mib.clone(); 3] }));
        assert!(check_invoke_body("git_stage", &stage_ok).is_ok());
        assert!(check_invoke_body("git_unstage", &stage_ok).is_ok());

        let stage_over = InvokeBody::Json(json!({ "paths": vec![one_mib.clone(); 9] }));
        let err = check_invoke_body("git_stage", &stage_over).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);

        let bookmarks_ok = InvokeBody::Json(json!({ "bookmarks": vec![one_mib.clone(); 3] }));
        assert!(check_invoke_body("recording_save_bookmarks", &bookmarks_ok).is_ok());

        let bookmarks_over = InvokeBody::Json(json!({ "bookmarks": vec![one_mib; 5] }));
        let err = check_invoke_body("recording_save_bookmarks", &bookmarks_over).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
    }

    #[test]
    fn enforces_total_string_bytes_limit_across_array_elements() {
        let one_mib = "s".repeat(MAX_STRING_BYTES);
        let body = InvokeBody::Json(json!({
            "items": vec![one_mib; 9]
        }));
        let err = check_invoke_body("hosts_list", &body).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        assert!(
            err.message.contains(&MAX_TOTAL_STRING_BYTES.to_string()),
            "{}",
            err.message
        );
    }

    #[test]
    fn terminal_reply_is_limited_to_one_short_report() {
        let valid = InvokeBody::Json(json!({"id":1,"data":"\u{1b}[?65535;65535R"}));
        assert!(check_invoke_body("session_write_reply", &valid).is_ok());
        let too_long = InvokeBody::Json(json!({"id":1,"data":"x".repeat(33)}));
        assert!(check_invoke_body("session_write_reply", &too_long).is_err());
        assert!(check_invoke_body("session_write", &too_long).is_ok());
    }

    #[test]
    fn enforces_total_array_items_limit() {
        let body = InvokeBody::Json(json!({
            "data": vec![0u8; MAX_ARRAY_ITEMS + 1]
        }));
        let err = check_invoke_body("session_write_bytes", &body).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidArgument);
        assert!(
            err.message.contains(&MAX_ARRAY_ITEMS.to_string()),
            "{}",
            err.message
        );
    }

    #[test]
    fn enforces_raw_body_limit() {
        assert!(check_invoke_body("hosts_list", &InvokeBody::Raw(vec![0])).is_err());
        assert_eq!(max_raw_bytes("hosts_list"), 0);
        assert_eq!(
            max_raw_bytes("recording_save_checkpoints"),
            crate::recordings::MAX_CHECKPOINTS
        );

        let over_edit = InvokeBody::Raw(vec![0u8; MAX_EDIT_RAW_BYTES + 1]);
        let edit_err = check_invoke_body("fs_write", &over_edit).unwrap_err();
        assert_eq!(edit_err.code, ErrorCode::LimitReached);
    }
}
