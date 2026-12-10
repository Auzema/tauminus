// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{SecretFlowCanaries, app_with_builder_in, call};
use crate::vault::key_export::ExportPicker;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use tauri::{
    Manager as _,
    test::{MockRuntime, mock_builder},
};

#[derive(Default)]
struct Destination {
    path: Mutex<Option<PathBuf>>,
    questions: Mutex<Vec<String>>,
    consent: std::sync::atomic::AtomicBool,
    choices: std::sync::atomic::AtomicUsize,
    relock: std::sync::atomic::AtomicBool,
    second_writer: Mutex<Option<(PathBuf, PathBuf)>>,
}

fn confirmation(app: &tauri::AppHandle<MockRuntime>, name: &str) -> bool {
    let target = app.state::<Destination>();
    target.questions.lock().unwrap().push(name.to_owned());
    target.consent.load(std::sync::atomic::Ordering::SeqCst)
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "fixture implements the native file picker signature"
)]
fn selection(
    app: &tauri::AppHandle<MockRuntime>,
) -> Result<Option<PathBuf>, crate::ipc::CommandError> {
    let target = app.state::<Destination>();
    target
        .choices
        .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Some((config, exported_fixture)) = target.second_writer.lock().unwrap().take() {
        commit_second_window_change(config, &exported_fixture);
    }
    if target.relock.load(std::sync::atomic::Ordering::SeqCst) {
        let vault = app.state::<std::sync::Arc<tauminus_app::vault::Vault>>();
        tauri::async_runtime::block_on(vault.lock());
    }
    Ok(target.path.lock().unwrap().take())
}

const MASTER: &str = "private export disposable master";
const SECOND_WRITER: &str = "TAUMINUS_R2_SYNTHETIC_SECOND_WRITER";
const WRITER_LOG_RECEIPT: &str = "synthetic second writer tracing active";
const EXPORT_LOG_RECEIPT: &str = "synthetic export tracing active";

fn require_log_receipt(output: &std::process::Output, receipt: &str) {
    assert!(
        [&output.stdout, &output.stderr]
            .into_iter()
            .any(|stream| stream
                .windows(receipt.len())
                .any(|part| part == receipt.as_bytes())),
        "missing packaged logger receipt"
    );
}

#[expect(
    clippy::disallowed_methods,
    reason = "the fixture waits for the other vault process to finish saving"
)]
fn commit_second_window_change(config: PathBuf, exported_fixture: &Path) {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "ipc_tests::identity_key_export::private_key_export_second_writer_fixture",
            "--nocapture",
        ])
        .env(SECOND_WRITER, config)
        .env("TAUMINUS_LOG", "trace")
        .output()
        .unwrap();
    require_log_receipt(&output, WRITER_LOG_RECEIPT);
    SecretFlowCanaries(vec![MASTER, "BEGIN OPENSSH PRIVATE KEY"]).check_output(&output);
    check_process_key_body(&output, exported_fixture);
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed;")
    );
}

#[test]
fn private_key_export_second_writer_fixture() {
    let Some(path) = std::env::var_os(SECOND_WRITER) else {
        return;
    };
    crate::init_logging();
    tracing::trace!("{WRITER_LOG_RECEIPT}");
    let file = tauminus_store::vault::VaultFile::new(PathBuf::from(path).join("vault.json"));
    let mut vault = file.open_with_password(MASTER.as_bytes()).unwrap();
    vault.put("synthetic-second-window", vec![1]).unwrap();
    vault.save(&file).unwrap();
}

#[expect(
    clippy::disallowed_methods,
    reason = "capture the real export process through exit on every desktop platform"
)]
fn check_export_process(canaries: &SecretFlowCanaries) {
    let destination = tempfile::tempdir().unwrap();
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "ipc_tests::identity_key_export::private_key_export_requires_the_current_password_and_a_new_destination", "--nocapture"])
        .env("TAUMINUS_PRIVATE_EXPORT_TEST_DIR", destination.path())
        .env("TAUMINUS_LOG", "trace")
        .output().unwrap();
    require_log_receipt(&output, EXPORT_LOG_RECEIPT);
    canaries.check_output(&output);
    // The streams may contain a regression. Never echo them in a test failure.
    assert!(
        output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed;"),
        "export child failed: {}",
        output.status
    );
    let exported = destination.path().join(exported_filename());
    check_process_key_body(&output, &exported);
    // Windows readers cannot read every SQLite file while its owning process
    // holds byte-range locks. Inspect the disposable profile through shutdown.
    let profile = destination.path().join("profile");
    assert!(profile.join("config/settings.json").is_file());
    let key = zeroize::Zeroizing::new(std::fs::read_to_string(exported).unwrap());
    visit_profile_files(&profile, |contents| {
        canaries.check("synthetic profile file", contents);
        assert_no_key_body(contents, &key);
    });
}

fn exported_filename() -> &'static std::ffi::OsStr {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        std::ffi::OsStr::from_bytes(b"fixture-\xff.key")
    }
    #[cfg(not(unix))]
    std::ffi::OsStr::new("fixture.key")
}

fn check_process_key_body(output: &std::process::Output, exported_fixture: &Path) {
    let key = zeroize::Zeroizing::new(std::fs::read_to_string(exported_fixture).unwrap());
    for stream in [&output.stdout, &output.stderr] {
        assert_no_key_body(stream, &key);
    }
}

fn assert_no_key_body(bytes: &[u8], pem: &str) {
    assert!(
        !contains_key_body(bytes, pem),
        "private key body in receiver output"
    );
}

fn visit_profile_files(root: &Path, mut inspect: impl FnMut(&[u8])) {
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt as _;
                use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
                if entry.metadata().unwrap().file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    continue;
                }
            }
            if kind.is_dir() {
                directories.push(entry.path());
            } else if kind.is_file() {
                let contents = zeroize::Zeroizing::new(std::fs::read(entry.path()).unwrap());
                inspect(&contents);
            }
        }
    }
}

fn contains_key_body(bytes: &[u8], pem: &str) -> bool {
    let mut lines = pem
        .lines()
        .filter(|line| !line.starts_with('-') && line.len() >= 16)
        .peekable();
    assert!(lines.peek().is_some(), "synthetic key had no body lines");
    lines.any(|line| {
        bytes
            .windows(line.len())
            .any(|chunk| chunk == line.as_bytes())
    })
}

#[test]
fn private_key_export_scanner_detects_a_body_only_marker() {
    const SYNTHETIC: &str =
        "-----BEGIN FIXTURE-----\nVGhpcyBpcyBhIHRlc3QgbWFya2Vy\n-----END FIXTURE-----";
    assert!(contains_key_body(
        b"fixture: VGhpcyBpcyBhIHRlc3QgbWFya2Vy end",
        SYNTHETIC
    ));
    assert!(!contains_key_body(b"1 passed; 0 failed", SYNTHETIC));
    let profile = tempfile::tempdir().unwrap();
    let nested = profile.path().join("sync").join("state");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(nested.join("record"), b"VGhpcyBpcyBhIHRlc3QgbWFya2Vy").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&nested, profile.path().join("linked-directory")).unwrap();
    let mut matched = 0;
    visit_profile_files(profile.path(), |bytes| {
        matched += usize::from(contains_key_body(bytes, SYNTHETIC));
    });
    assert_eq!(matched, 1);
}

fn seed_export_profile(
    profile: &Path,
    canaries: SecretFlowCanaries,
    selected_key: &str,
) -> (tauri::App<MockRuntime>, Value, Value) {
    let app = app_with_builder_in(
        profile,
        |_| {},
        mock_builder()
            .manage(ExportPicker::<MockRuntime> {
                confirm: confirmation,
                choose: selection,
            })
            .manage(Destination::default()),
    );
    app.manage(canaries);
    call(&app, "vault_create", json!({"password": MASTER})).unwrap();
    let id = call(
        &app,
        "identity_save",
        json!({"identity":{"name":"Fixture SSH","privateKey":selected_key}}),
    )
    .unwrap();
    call(
        &app,
        "identity_save",
        json!({"identity":{"name":"Fixture SSH","generate":"ed25519"}}),
    )
    .unwrap();
    let login = call(
        &app,
        "identity_save",
        json!({"identity":{"name":"Login only","user":"fixture"}}),
    )
    .unwrap();
    call(
        &app,
        "settings_set",
        json!({"id":"appearance.theme","value":{"text":"dark"}}),
    )
    .unwrap();
    (app, id, login)
}

fn check_export_dialog(
    chooser: &Destination,
    path: &Path,
    public_key: &str,
    export: impl Fn() -> Result<Value, Value>,
) -> zeroize::Zeroizing<String> {
    chooser
        .consent
        .store(false, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(export().unwrap(), false);
    assert_eq!(chooser.choices.load(std::sync::atomic::Ordering::SeqCst), 0);
    chooser
        .consent
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(export().unwrap(), false);
    assert!(!path.exists());
    std::fs::write(path, b"keep the old file").unwrap();
    *chooser.path.lock().unwrap() = Some(path.to_path_buf());
    let collision = export().unwrap_err();
    assert!(!collision.to_string().contains("fixture"));
    assert_eq!(std::fs::read(path).unwrap(), b"keep the old file");
    std::fs::remove_file(path).unwrap();
    *chooser.path.lock().unwrap() = Some(path.to_path_buf());
    assert_eq!(export().unwrap(), true);
    let bytes = zeroize::Zeroizing::new(std::fs::read_to_string(path).unwrap());
    assert_eq!(
        tauminus_ssh::public_key_line(&bytes, None).unwrap(),
        public_key
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(path.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    }
    bytes
}

#[test]
fn private_key_export_requires_the_current_password_and_a_new_destination() {
    let canaries = SecretFlowCanaries(vec![
        MASTER,
        "incorrect fixture password",
        "another incorrect password",
        "BEGIN OPENSSH PRIVATE KEY",
    ]);
    let Some(export_dir) = std::env::var_os("TAUMINUS_PRIVATE_EXPORT_TEST_DIR") else {
        check_export_process(&canaries);
        return;
    };
    crate::init_logging();
    tracing::trace!("{EXPORT_LOG_RECEIPT}");
    let profile = Path::new(&export_dir).join("profile");
    let selected_key = tauminus_ssh::generate_key(tauminus_domain::KeyKind::Ed25519, "fixture")
        .unwrap()
        .private_key;
    let (app, id, login) = seed_export_profile(&profile, canaries, selected_key.as_str());
    let listed = call(&app, "identities_list", json!({})).unwrap();
    let identities = listed.as_array().unwrap();
    assert_eq!(identities.len(), 3);
    let public = &identities.iter().find(|item| item["id"] == id).unwrap()["publicKey"];
    let other = &identities
        .iter()
        .find(|item| item["id"] != id && item["id"] != login)
        .unwrap()["publicKey"];
    assert_ne!(public, other);
    let replies = std::cell::RefCell::new(Vec::new());
    let export = |password: &str, key: &Value| {
        let reply = call(
            &app,
            "identity_export_private_key",
            json!({"id":id,"name":"Fixture SSH","publicKey":key,"password":password}),
        );
        let value = match &reply {
            Ok(value) | Err(value) => value,
        };
        replies
            .borrow_mut()
            .push(serde_json::to_vec(value).unwrap());
        reply
    };
    let chooser = app.state::<Destination>();
    let path = PathBuf::from(export_dir).join(exported_filename());
    chooser
        .consent
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let existing = profile.join("existing");
    std::fs::write(&existing, b"keep the old file").unwrap();
    *chooser.path.lock().unwrap() = Some(path.clone());
    assert_eq!(
        export("incorrect fixture password", public).unwrap_err()["code"],
        "wrong_password"
    );
    assert!(!path.exists());
    *chooser.path.lock().unwrap() = Some(existing.clone());
    assert!(export("another incorrect password", public).is_err());
    assert_eq!(std::fs::read(&existing).unwrap(), b"keep the old file");
    assert!(export(MASTER, other).is_err());
    let keyless = call(
        &app,
        "identity_export_private_key",
        json!({"id":login,"name":"Login only","publicKey":null,"password":MASTER}),
    )
    .unwrap_err();
    assert_eq!(keyless["code"], "invalid_argument");
    replies
        .borrow_mut()
        .push(serde_json::to_vec(&keyless).unwrap());
    assert_eq!(std::fs::read(&existing).unwrap(), b"keep the old file");
    *chooser.path.lock().unwrap() = None;
    assert!(chooser.questions.lock().unwrap().is_empty());
    assert_eq!(chooser.choices.load(std::sync::atomic::Ordering::SeqCst), 0);
    let bytes = check_export_dialog(&chooser, &path, public.as_str().unwrap(), || {
        export(MASTER, public)
    });
    assert!(
        bytes.as_bytes() == selected_key.as_bytes(),
        "selected file differs from the original synthetic key"
    );
    let after_change = profile.join("after-second-window.key");
    *chooser.path.lock().unwrap() = Some(after_change.clone());
    *chooser.second_writer.lock().unwrap() = Some((profile.join("config"), path.clone()));
    assert_eq!(export(MASTER, public).unwrap_err()["code"], "store_failed");
    assert!(!after_change.exists());
    call(&app, "vault_unlock", json!({"password": MASTER})).unwrap();
    let after_lock = profile.join("after-lock.key");
    *chooser.path.lock().unwrap() = Some(after_lock.clone());
    chooser
        .relock
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(export(MASTER, public).unwrap_err()["code"], "vault_locked");
    assert!(!after_lock.exists());
    assert_eq!(export(MASTER, public).unwrap_err()["code"], "vault_locked");
    assert_eq!(
        chooser.questions.lock().unwrap().as_slice(),
        vec![format!("Fixture SSH ({})", id.as_str().unwrap()); 6]
    );
    for reply in replies.into_inner() {
        assert_no_key_body(&reply, &bytes);
    }
}
