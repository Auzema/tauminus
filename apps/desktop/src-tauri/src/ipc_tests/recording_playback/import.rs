// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::path::PathBuf;
use std::sync::Mutex;

use serde_json::json;
use tauri::test::{MockRuntime, mock_builder};
use tauri::{AppHandle, Manager as _};

use super::{call, recording_app_with};
use crate::ipc::CommandError;
use crate::recordings::RecordingPicker;

struct Selection(Mutex<Option<PathBuf>>);

#[expect(
    clippy::unnecessary_wraps,
    reason = "RecordingPicker takes the native picker's fallible signature"
)]
fn choose(app: &AppHandle<MockRuntime>) -> Result<Option<PathBuf>, CommandError> {
    Ok(app.state::<Selection>().0.lock().unwrap().take())
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one import checked for every kind of file it refuses"
)]
fn imports_only_valid_output_into_personal_logs_and_keeps_notes_private() {
    let (app, dir, chunks) = recording_app_with(
        "cast-import",
        mock_builder().manage(RecordingPicker(choose)),
    );
    app.manage(Selection(Mutex::default()));
    let input = dir.0.join("selected.cast");
    let import = |cast: &str| {
        std::fs::write(&input, cast).unwrap();
        *app.state::<Selection>().0.lock().unwrap() = Some(input.clone());
        call(&app, "recording_import", json!({}))
    };
    let header = r#"{"version":2,"width":80,"height":24,"timestamp":100,"title":"private title","env":{"OTHER":"private environment"},"host":"other","session":"other","project":"other"}"#;
    let output = format!(
        "{header}\r\n  [ 0.125, \"o\", \"hello\" ]\r\n[0.2,\"m\",\"private marker\"]\n[0.25,\"r\",\"90x30\"]\n[0.5,\"o\",\"world\"]\n[1,\"m\",\"trailing marker\"]"
    );
    assert_eq!(
        call(&app, "recording_import", json!({})).unwrap(),
        json!(null)
    );
    call(
        &app,
        "vault_create",
        json!({"password":"ordinary fixture password"}),
    )
    .unwrap();
    call(&app, "vault_lock", json!({})).unwrap();
    assert_eq!(import(&output).unwrap_err()["code"], "vault_locked");
    call(
        &app,
        "vault_unlock",
        json!({"password":"ordinary fixture password"}),
    )
    .unwrap();
    for invalid in [
        format!("{header}\n[0,\"o\",\"staged\"]\n[1,\"i\",\"not output\"]"),
        format!("{header}\n[1,\"o\",\"staged\"]\n[0,\"o\",\"earlier\"]"),
        format!("{header}\n[0,\"r\",\"invalid\"]"),
        format!("{header}\n[0.1,\"m\",\"marker\"]\n[0,\"o\",\"earlier\"]"),
        r#"{"version":2,"width":1001,"height":24}"#.to_owned(),
        r#"{"version":2,"width":80,"height":501}"#.to_owned(),
        format!("{header}\n[0,\"r\",\"120x501\"]"),
        format!("{header}\n[0,\"r\",\"1001x30\"]"),
        "[2,80,24,null,null]".to_owned(),
        "{\"version\":3}".to_owned(),
    ] {
        assert_eq!(import(&invalid).unwrap_err()["code"], "invalid_argument");
        assert_eq!(call(&app, "recordings_list", json!({})).unwrap(), json!([]));
        for file in std::fs::read_dir(dir.0.join("config/recordings")).unwrap() {
            let path = file.unwrap().path();
            assert!(
                !path.to_string_lossy().ends_with(".sealed"),
                "failed import left an archive"
            );
        }
    }
    let view = import(&output).unwrap();
    let id = &view["id"];
    assert_eq!(view["title"], "Imported recording");
    assert_eq!(view["complete"], true);
    assert_eq!(view["bytes"], 10.0);
    assert_eq!(view["durationMs"], 500.0);
    for field in ["host", "session", "project"] {
        assert!(view[field].is_null());
    }
    let marks = json!([{"atMs":125.0,"label":"","comment":"personal note"}]);
    call(
        &app,
        "recording_save_bookmarks",
        json!({"id":id,"bookmarks":marks}),
    )
    .unwrap();
    let oversized = json!([{"atMs":125.0,"label":"","comment":"x".repeat(4097)}]);
    assert_eq!(
        call(
            &app,
            "recording_save_bookmarks",
            json!({"id":id,"bookmarks":oversized})
        )
        .unwrap_err()["code"],
        "invalid_argument"
    );
    assert_eq!(
        call(&app, "recording_bookmarks", json!({"id":id})).unwrap(),
        marks
    );
    let archive = dir.0.join("config/recordings");
    let raw_id = id.as_str().unwrap();
    for (suffix, private_text) in [
        (".cast.sealed", "private title"),
        (".bookmarks.sealed", "personal note"),
    ] {
        let file = std::fs::read(archive.join(format!("{raw_id}{suffix}"))).unwrap();
        assert_ne!(file, Vec::<u8>::new());
        assert!(
            !file
                .windows(private_text.len())
                .any(|bytes| bytes == private_text.as_bytes())
        );
    }
    let read = || {
        call(
            &app,
            "recording_read",
            json!({"id":id,"onChunk":"__CHANNEL__:22"}),
        )
    };
    assert_eq!(read().unwrap(), json!({"complete":true}));
    let bytes: Vec<u8> = chunks
        .try_iter()
        .flat_map(|(channel, chunk)| {
            assert_eq!(channel, 22);
            chunk.unwrap()
        })
        .collect();
    let exported = String::from_utf8(bytes).unwrap();
    assert!(!exported.contains("private environment"));
    assert!(!exported.contains("private marker"));
    let mut lines = exported
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap());
    let header = lines.next().unwrap();
    assert_eq!(header["title"], "private title");
    assert_eq!(header["width"], 80);
    assert_eq!(header["height"], 24);
    assert_eq!(header["timestamp"], 100);
    assert_eq!(
        lines.collect::<Vec<_>>(),
        [
            json!([0.125, "o", "hello"]),
            json!([0.25, "r", "90x30"]),
            json!([0.5, "o", "world"])
        ]
    );
    let roundtrip = import(&exported).unwrap();
    assert_ne!(roundtrip["id"], *id);
    assert_eq!(roundtrip["bytes"], view["bytes"]);
    assert_eq!(roundtrip["durationMs"], view["durationMs"]);
    call(&app, "vault_lock", json!({})).unwrap();
    let listed = call(&app, "recordings_list", json!({})).unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 2);
    assert!(!listed.to_string().contains("private"));
    assert!(!listed.to_string().contains("personal note"));
    assert_eq!(read().unwrap_err()["code"], "vault_locked");
    assert_eq!(
        call(&app, "recording_bookmarks", json!({"id":id})).unwrap_err()["code"],
        "vault_locked"
    );
    call(
        &app,
        "vault_unlock",
        json!({"password":"ordinary fixture password"}),
    )
    .unwrap();
    assert_eq!(
        call(&app, "recording_bookmarks", json!({"id":id})).unwrap(),
        marks
    );
    call(&app, "recording_delete", json!({"id":id})).unwrap();
    assert_eq!(
        call(&app, "recordings_list", json!({})).unwrap(),
        json!([roundtrip])
    );
}
