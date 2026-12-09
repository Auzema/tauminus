// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::shown;

#[test]
fn release_text_keeps_its_lines_and_loses_what_could_mislead() {
    assert_eq!(shown("fix\n\u{1b}[31mred\u{202e}x", 100), "fix\n[31mredx");
    assert_eq!(shown("abcdef", 3), "abc…");
    assert_eq!(shown("abc", 3), "abc");
    // Only what is kept counts toward the cut.
    assert_eq!(shown("abc\u{1b}", 3), "abc");
}

#[test]
fn a_download_comes_from_the_project_s_releases() {
    let url = |s: &str| tauri::Url::parse(s).unwrap();
    assert!(
        super::check_release_source(&url(
            "https://github.com/KKloudTarus/tauminus/releases/download/v1/x.AppImage"
        ))
        .is_ok()
    );
    assert!(super::check_release_source(&url("http://127.0.0.1:8099/x")).is_err());
}

#[test]
fn webview_capability_holds_no_updater_plugin_permission() {
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/capabilities/main.json"
    ))
    .unwrap();
    let cap: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let perms = cap["permissions"].as_array().unwrap();
    for perm in perms {
        let name = perm.as_str().unwrap();
        assert!(
            !name.starts_with("updater:"),
            "webview capability must not grant plugin updater permission: {name}"
        );
    }
    assert!(perms.iter().any(|p| p == "allow-update-version"));
    assert!(perms.iter().any(|p| p == "allow-update-check"));
    assert!(perms.iter().any(|p| p == "allow-update-install"));
    assert!(perms.iter().any(|p| p == "allow-update-postpone"));
    assert!(perms.iter().any(|p| p == "allow-update-restart"));
}

/// The check and download the app runs, against a local server. Debug
/// builds only: release builds refuse its plain HTTP, as they should. The
/// client heeds `HTTP_PROXY`, so a proxy set without `NO_PROXY=127.0.0.1`
/// fails these tests.
#[cfg(debug_assertions)]
mod signed {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use serde_json::{Value, json};
    use tauri::Manager;
    use tauri::ipc::Channel;
    use tauri::test::{MockRuntime, mock_builder, mock_context, noop_assets};

    use super::super::{
        CommandError, ErrorCode, PostponedOutcome, ReadyUpdate, StagedManifest, StartupError,
        Updates, WATCH, apply_postponed_from_dir, apply_postponed_with_verifier, download,
        install_with_options, is_newer_version, persist_staged_files, postpone_ready,
        recheck_staged_without_launching, retry_recovered_update, update_check, update_install,
        update_restart, update_version, windows_installer_command,
    };

    /// A bundle and its signatures, made with the test key in
    /// `xtask/tests/fixtures`, which signs nothing anyone installs.
    fn fixture(name: &str) -> Vec<u8> {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/update")
            .join(name);
        std::fs::read(path).unwrap()
    }

    fn text(name: &str) -> String {
        String::from_utf8(fixture(name)).unwrap()
    }

    /// The app's own updater settings, from `tauri.conf.json`.
    fn app_settings() -> Value {
        let conf: Value = serde_json::from_slice(
            &std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/tauri.conf.json")).unwrap(),
        )
        .unwrap();
        conf["plugins"]["updater"].clone()
    }

    /// Serves `latest.json`, announcing 99.0.0 with `signature`, and `bundle`,
    /// over HTTP on 127.0.0.1 until the test process ends. Returns the
    /// `latest.json` URL.
    fn serve(bundle: Vec<u8>, signature: &str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let latest = json!({
            "version": "99.0.0",
            "notes": "",
            "pub_date": "2026-10-27T00:00:00Z",
            "platforms": {
                "tauminus-test": { "url": format!("{base}/bundle?token=fixture-private-update"), "signature": signature },
            },
        })
        .to_string()
        .into_bytes();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    request.push(byte[0]);
                }
                let body = if request.starts_with(b"GET /latest.json ") {
                    &latest
                } else {
                    &bundle
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(body);
            }
        });
        format!("{base}/latest.json")
    }

    fn updater_app(settings: Value) -> tauri::App<MockRuntime> {
        let mut context = mock_context(noop_assets());
        context
            .config_mut()
            .plugins
            .0
            .insert("updater".into(), settings);
        let app = mock_builder()
            .invoke_handler(crate::bounded_invoke_handler(crate::invoke_handler()))
            .plugin(
                tauri_plugin_updater::Builder::new()
                    .target("tauminus-test")
                    .build(),
            )
            .build(context)
            .unwrap();
        app.manage(Updates::default());
        app
    }

    #[test]
    fn rejected_release_source_returns_only_the_public_error() {
        let mut settings = app_settings();
        settings["endpoints"] = json!([serve(Vec::new(), &text("bundle-99.0.0.sig"))]);
        let app = updater_app(settings);
        let updates = app.state::<Updates>();
        updates.0.lock().unwrap().require_release_origin = true;
        let refusal = crate::ipc_tests::call(&app, "update_check", json!({})).unwrap_err();
        assert_eq!(
            refusal,
            json!({
                "code": "protocol_error",
                "message": "the update names a download outside the project's releases",
                "class": null
            })
        );
        assert!(updates.0.lock().unwrap().pending.is_none());
    }

    /// Checks for an update the way the app does, with the app's updater
    /// settings except the endpoint and, unless `app_key`, the public key,
    /// then downloads it: the bytes `update_install` would install, or why
    /// there are none.
    async fn fetch(
        bundle: Vec<u8>,
        signature: &str,
        app_key: bool,
    ) -> Result<Vec<u8>, CommandError> {
        let mut settings = app_settings();
        settings["endpoints"] = json!([serve(bundle, &text(signature))]);
        if !app_key {
            settings["pubkey"] = json!(text("signer.key.pub").trim());
        }
        let app = updater_app(settings);
        let found = update_check::<MockRuntime>(app.handle().clone(), app.state())
            .await
            .unwrap();
        assert_eq!(
            found.update.map(|view| view.version).as_deref(),
            Some("99.0.0")
        );
        let update = app
            .state::<Updates>()
            .0
            .lock()
            .unwrap()
            .pending
            .take()
            .unwrap();
        download(update, Channel::new(|_| Ok(())))
            .await
            .map(|(_, bytes)| bytes)
            .map_err(|(_, err)| err)
    }

    /// Why the bundle was not handed on; a bundle that was fails the test.
    fn refusal(fetched: Result<Vec<u8>, CommandError>) -> String {
        let error = fetched.expect_err("the bundle would have installed");
        format!("{error:?}")
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_bundle_installs_only_as_it_was_signed_for_its_version() {
        let bundle = fixture("bundle");
        let started = Instant::now();
        assert_eq!(
            fetch(bundle.clone(), "bundle-99.0.0.sig", false)
                .await
                .unwrap(),
            bundle
        );
        // The bytes are handed on when they arrive, not at the next stall check.
        assert!(started.elapsed() < WATCH, "{:?}", started.elapsed());

        let mut tampered = bundle.clone();
        tampered[0] ^= 1;
        let refused = refusal(fetch(tampered, "bundle-99.0.0.sig", false).await);
        assert!(
            refused.contains("signature verification failed"),
            "{refused}"
        );

        // Signed for 98.0.0, announced as 99.0.0: an older bundle passed off
        // as the new one.
        let refused = refusal(fetch(bundle.clone(), "bundle-98.0.0.sig", false).await);
        assert!(refused.contains("signed for version 98.0.0"), "{refused}");

        // `requireSignedVersion` in tauri.conf.json refuses a signature that
        // names no version.
        let refused = refusal(fetch(bundle.clone(), "bundle-unversioned.sig", false).await);
        assert!(
            refused.contains("does not specify the version"),
            "{refused}"
        );

        // The app's own key did not make the test signature.
        let refused = refusal(fetch(bundle, "bundle-99.0.0.sig", true).await);
        assert!(refused.contains("different key"), "{refused}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn update_restart_refuses_when_no_update_is_ready() {
        let context = mock_context(noop_assets());
        let app = mock_builder().build(context).unwrap();
        app.manage(Updates::default());
        let err = update_restart::<MockRuntime>(app.handle().clone(), app.state())
            .await
            .expect_err("must refuse to restart when no update is installed");
        assert_eq!(err.code, ErrorCode::NotFound);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failed_install_keeps_pending_update_for_retry() {
        let mut tampered = fixture("bundle");
        tampered[0] ^= 1;
        let mut settings = app_settings();
        settings["endpoints"] = json!([serve(tampered, &text("bundle-99.0.0.sig"))]);
        settings["pubkey"] = json!(text("signer.key.pub").trim());
        let mut context = mock_context(noop_assets());
        context
            .config_mut()
            .plugins
            .0
            .insert("updater".into(), settings);
        let app = mock_builder()
            .plugin(
                tauri_plugin_updater::Builder::new()
                    .target("tauminus-test")
                    .build(),
            )
            .build(context)
            .unwrap();
        app.manage(Updates::default());
        let found = update_check::<MockRuntime>(app.handle().clone(), app.state())
            .await
            .unwrap();
        assert_eq!(found.update.map(|v| v.version).as_deref(), Some("99.0.0"));

        let err = update_install(app.state(), Channel::new(|_| Ok(())))
            .await
            .expect_err("tampered bundle must be rejected");
        assert_eq!(err.code, ErrorCode::ProtocolError);
        // The pending update is restored so Retry can run without re-checking,
        // and nothing is marked ready to restart.
        let updates = app.state::<Updates>();
        let state = updates.0.lock().unwrap();
        assert!(state.pending.is_some());
        assert!(state.ready.is_none());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn staged_download_defers_install_until_confirmed_restart() {
        let bundle = fixture("bundle");
        let mut settings = app_settings();
        settings["endpoints"] = json!([serve(bundle.clone(), &text("bundle-99.0.0.sig"))]);
        settings["pubkey"] = json!(text("signer.key.pub").trim());
        let mut context = mock_context(noop_assets());
        context
            .config_mut()
            .plugins
            .0
            .insert("updater".into(), settings);
        let app = mock_builder()
            .plugin(
                tauri_plugin_updater::Builder::new()
                    .target("tauminus-test")
                    .build(),
            )
            .build(context)
            .unwrap();
        app.manage(Updates::default());
        let found = update_check::<MockRuntime>(app.handle().clone(), app.state())
            .await
            .unwrap();
        assert_eq!(found.update.map(|v| v.version).as_deref(), Some("99.0.0"));

        // Windows stages the verified bundle without launching the installer.
        install_with_options(
            &app.state::<Updates>(),
            Channel::new(|_| Ok(())),
            Duration::from_secs(5),
            Duration::from_millis(50),
            true,
        )
        .await
        .unwrap();

        let updates = app.state::<Updates>();
        let state = updates.0.lock().unwrap();
        assert!(state.pending.is_none());
        match &state.ready {
            Some(ReadyUpdate::Staged { update, bytes, .. }) => {
                assert_eq!(update.version, "99.0.0");
                assert_eq!(bytes, &bundle);
            }
            _ => panic!("expected staged verified update waiting for Restart now"),
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn later_persists_staged_update_and_applies_on_offline_relaunch() {
        let bundle = fixture("bundle");
        let pubkey = text("signer.key.pub");
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-later-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);

        // Session 1: check, download (staged on Windows), and choose Later.
        {
            let mut settings = app_settings();
            settings["endpoints"] = json!([serve(bundle.clone(), &text("bundle-99.0.0.sig"))]);
            settings["pubkey"] = json!(pubkey.trim());
            let mut context = mock_context(noop_assets());
            context
                .config_mut()
                .plugins
                .0
                .insert("updater".into(), settings);
            let app = mock_builder()
                .plugin(
                    tauri_plugin_updater::Builder::new()
                        .target("tauminus-test")
                        .build(),
                )
                .build(context)
                .unwrap();
            let updates = Updates::default();
            updates.set_staging_dir(staging_dir.clone());
            app.manage(updates);

            let found = update_check::<MockRuntime>(app.handle().clone(), app.state())
                .await
                .unwrap();
            assert_eq!(found.update.map(|v| v.version).as_deref(), Some("99.0.0"));

            install_with_options(
                &app.state::<Updates>(),
                Channel::new(|_| Ok(())),
                Duration::from_secs(5),
                Duration::from_millis(50),
                true,
            )
            .await
            .unwrap();

            // User chooses Later: persists postponed=true to disk and app keeps running.
            postpone_ready(&app.state::<Updates>()).unwrap();
            assert!(staging_dir.join("staged.json").exists());
            let saved: StagedManifest =
                serde_json::from_slice(&std::fs::read(staging_dir.join("staged.json")).unwrap())
                    .unwrap();
            assert!(staging_dir.join(&saved.bundle_file).exists());
            // App exits (dropped here).
        }

        // Session 2: offline relaunch (zero network calls) reverifies and applies the bundle.
        let saved_before: StagedManifest =
            serde_json::from_slice(&std::fs::read(staging_dir.join("staged.json")).unwrap())
                .unwrap();
        let mut applied_bytes: Option<Vec<u8>> = None;
        let outcome = apply_postponed_from_dir(
            &staging_dir,
            "0.14.0",
            pubkey.trim(),
            None,
            |manifest, bytes| {
                assert_eq!(manifest.version, "99.0.0");
                assert!(!manifest.postponed);
                applied_bytes = Some(bytes.to_vec());
                Ok(())
            },
        );
        assert_eq!(outcome, PostponedOutcome::Applied("99.0.0".to_owned()));
        assert_eq!(applied_bytes.as_deref(), Some(bundle.as_slice()));
        assert!(!staging_dir.join("staged.json").exists());
        assert!(!staging_dir.join(&saved_before.bundle_file).exists());

        // Subsequent launch finds nothing left to apply.
        let again =
            apply_postponed_from_dir(&staging_dir, "99.0.0", pubkey.trim(), None, |_, _| {
                panic!("must not reapply after cleanup")
            });
        assert_eq!(again, PostponedOutcome::None);
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[test]
    fn semver_precedence_and_numeric_prerelease_offline_relaunch() {
        assert_eq!(is_newer_version("0.15.0-2", "0.15.0-1"), Ok(true));
        assert_eq!(is_newer_version("0.15.0-10", "0.15.0-2"), Ok(true));
        assert_eq!(is_newer_version("0.15.0", "0.15.0-2"), Ok(true));
        assert_eq!(is_newer_version("0.15.0-1", "0.15.0-2"), Ok(false));
        assert_eq!(is_newer_version("0.15.0-2", "0.15.0-2"), Ok(false));
        assert!(is_newer_version("not-a-semver", "0.15.0").is_err());

        // Offline relaunch from 0.15.0-1 to 0.15.0-2 must apply, not discard.
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-pre-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);
        std::fs::create_dir_all(&staging_dir).unwrap();
        let manifest = StagedManifest {
            version: "0.15.0-2".to_owned(),
            current_version: "0.15.0-1".to_owned(),
            target: "windows-x86_64".to_owned(),
            signature: "test-sig".to_owned(),
            download_url: "https://github.com/KKloudTarus/tauminus/releases/download/v0.15.0-2/tauminus_0.15.0-2_x64-setup.exe".to_owned(),
            postponed: true,
            bundle_file: "staged.bin".to_owned(),
        };
        std::fs::write(
            staging_dir.join("staged.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(staging_dir.join("staged.bin"), b"verified-installer").unwrap();

        let mut applied_version: Option<String> = None;
        let outcome = apply_postponed_with_verifier(
            &staging_dir,
            "0.15.0-1",
            None,
            |_, _| Ok(()),
            |m, bytes| {
                assert_eq!(bytes, b"verified-installer");
                applied_version = Some(m.version.clone());
                Ok(())
            },
        );
        assert_eq!(outcome, PostponedOutcome::Applied("0.15.0-2".to_owned()));
        assert_eq!(applied_version.as_deref(), Some("0.15.0-2"));
        assert!(!staging_dir.join("staged.json").exists());
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn failed_postponed_launch_keeps_recoverable_bundle_without_looping_and_allows_offline_retry()
     {
        let bundle = fixture("bundle");
        let pubkey = text("signer.key.pub");
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-recover-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);

        // Session 1: download, stage, and choose Later.
        {
            let mut settings = app_settings();
            settings["endpoints"] = json!([serve(bundle.clone(), &text("bundle-99.0.0.sig"))]);
            settings["pubkey"] = json!(pubkey.trim());
            let mut context = mock_context(noop_assets());
            context
                .config_mut()
                .plugins
                .0
                .insert("updater".into(), settings);
            let app = mock_builder()
                .plugin(
                    tauri_plugin_updater::Builder::new()
                        .target("tauminus-test")
                        .build(),
                )
                .build(context)
                .unwrap();
            let updates = Updates::default();
            updates.set_staging_dir(staging_dir.clone());
            app.manage(updates);

            let _ = update_check::<MockRuntime>(app.handle().clone(), app.state())
                .await
                .unwrap();
            install_with_options(
                &app.state::<Updates>(),
                Channel::new(|_| Ok(())),
                Duration::from_secs(5),
                Duration::from_millis(50),
                true,
            )
            .await
            .unwrap();
            postpone_ready(&app.state::<Updates>()).unwrap();
        }

        // Session 2: offline relaunch fails to spawn the installer.
        let updates = Updates::default();
        updates.set_staging_dir(staging_dir.clone());
        let outcome = apply_postponed_from_dir(
            &staging_dir,
            "0.14.0",
            pubkey.trim(),
            Some(&updates),
            |_, _| Err("temp dir unavailable".to_owned()),
        );
        assert_eq!(
            outcome,
            PostponedOutcome::LaunchFailed {
                version: "99.0.0".to_owned(),
                error: "temp dir unavailable".to_owned(),
            }
        );
        // Staged files remain on disk, with postponed disarmed so it will not auto-loop.
        let saved: StagedManifest =
            serde_json::from_slice(&std::fs::read(staging_dir.join("staged.json")).unwrap())
                .unwrap();
        assert!(!saved.postponed);
        assert!(staging_dir.join(&saved.bundle_file).exists());

        // Session 3 (another restart): does NOT auto-launch, but recovers for explicit retry.
        let updates_next = Updates::default();
        updates_next.set_staging_dir(staging_dir.clone());
        let recovered = apply_postponed_from_dir(
            &staging_dir,
            "0.14.0",
            pubkey.trim(),
            Some(&updates_next),
            |_, _| panic!("must not auto-launch after a failed launch"),
        );
        assert_eq!(recovered, PostponedOutcome::Recovered("99.0.0".to_owned()));

        // Explicit offline Retry succeeds and cleans up the staged files.
        let mut retried_bytes: Option<Vec<u8>> = None;
        retry_recovered_update(&updates_next, pubkey.trim(), |manifest, bytes| {
            assert_eq!(manifest.version, "99.0.0");
            retried_bytes = Some(bytes.to_vec());
            Ok(())
        })
        .unwrap();
        assert_eq!(retried_bytes.as_deref(), Some(bundle.as_slice()));
        assert!(!staging_dir.join("staged.json").exists());
        assert!(!staging_dir.join(&saved.bundle_file).exists());
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[test]
    fn failed_disarm_stops_before_launching_and_keeps_recoverable_bundle() {
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-disarm-fail-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);
        std::fs::create_dir_all(&staging_dir).unwrap();

        let manifest = StagedManifest {
            version: "99.0.0".to_owned(),
            current_version: "0.14.0".to_owned(),
            target: "windows-x86_64".to_owned(),
            signature: "test-sig".to_owned(),
            download_url: "https://github.com/KKloudTarus/tauminus/releases/download/v99.0.0/tauminus_99.0.0_x64-setup.exe".to_owned(),
            postponed: true,
            bundle_file: "staged.bin".to_owned(),
        };
        std::fs::write(
            staging_dir.join("staged.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(staging_dir.join("staged.bin"), b"verified-installer").unwrap();
        // Blocking `staged.tmp` with a directory makes `persist_manifest_only` fail.
        std::fs::create_dir(staging_dir.join("staged.tmp")).unwrap();

        let updates = Updates::default();
        updates.set_staging_dir(staging_dir.clone());
        let outcome = apply_postponed_with_verifier(
            &staging_dir,
            "0.14.0",
            Some(&updates),
            |_, _| Ok(()),
            |_, _| panic!("must not launch installer when disarm cannot be persisted"),
        );
        match outcome {
            PostponedOutcome::LaunchFailed { version, error } => {
                assert_eq!(version, "99.0.0");
                assert!(
                    error.contains("could not disarm postponed update"),
                    "{error}"
                );
            }
            other => panic!("expected LaunchFailed, got {other:?}"),
        }
        let state = updates.0.lock().unwrap();
        match &state.ready {
            Some(ReadyUpdate::Recovered { manifest, .. }) => {
                assert!(
                    manifest.postponed,
                    "postponed flag must remain true when disarm write fails"
                );
            }
            _ => panic!("expected Recovered update"),
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[test]
    fn http_error_variant_maps_to_protocol_error_not_offline() {
        let err = super::super::failed(&tauri_plugin_updater::Error::Network(
            "Download request failed with status: 404 Not Found".to_owned(),
        ));
        assert_eq!(err.code, ErrorCode::ProtocolError);
        assert!(err.message.contains("404"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_update_restart_on_recovered_update_never_panics_or_loses_state() {
        let context = mock_context(noop_assets());
        let app = mock_builder().build(context).unwrap();
        let updates = Updates::default();
        let manifest = StagedManifest {
            version: "99.0.0".to_owned(),
            current_version: "0.14.0".to_owned(),
            target: "windows-x86_64".to_owned(),
            signature: "test-sig".to_owned(),
            download_url: "https://github.com/KKloudTarus/tauminus/releases/download/v99.0.0/tauminus_99.0.0_x64-setup.exe".to_owned(),
            postponed: false,
            bundle_file: "staged.bin".to_owned(),
        };
        updates.0.lock().unwrap().ready = Some(ReadyUpdate::Recovered {
            manifest,
            bytes: b"verified-installer".to_vec(),
            error: Some("previous launch failed".to_owned()),
        });
        app.manage(updates);

        // Two rapid concurrent Restart now calls must never hit unreachable!().
        let (first, second) = tokio::join!(
            update_restart::<MockRuntime>(app.handle().clone(), app.state()),
            update_restart::<MockRuntime>(app.handle().clone(), app.state()),
        );
        assert!(first.is_err());
        assert!(second.is_err());
        // The recovered update is still intact when pubkey is missing in mock context.
        let store = app.state::<Updates>();
        let state = store.0.lock().unwrap();
        assert!(matches!(state.ready, Some(ReadyUpdate::Recovered { .. })));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn explicit_retry_disarms_postponed_flag_and_halts_if_disarm_fails() {
        let bundle = fixture("bundle");
        let pubkey = text("signer.key.pub");
        let signature = text("bundle-99.0.0.sig");
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-explicit-disarm-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);
        std::fs::create_dir_all(&staging_dir).unwrap();

        let manifest = StagedManifest {
            version: "99.0.0".to_owned(),
            current_version: "0.14.0".to_owned(),
            target: "windows-x86_64".to_owned(),
            signature: signature.trim().to_owned(),
            download_url: "https://github.com/KKloudTarus/tauminus/releases/download/v99.0.0/tauminus_99.0.0_x64-setup.exe".to_owned(),
            postponed: false,
            bundle_file: "staged.bin".to_owned(),
        };
        std::fs::write(
            staging_dir.join("staged.json"),
            serde_json::to_vec(&manifest).unwrap(),
        )
        .unwrap();
        std::fs::write(staging_dir.join("staged.bin"), &bundle).unwrap();

        let updates = Updates::default();
        updates.set_staging_dir(staging_dir.clone());
        updates.0.lock().unwrap().ready = Some(ReadyUpdate::Recovered {
            manifest,
            bytes: bundle.clone(),
            error: None,
        });

        // User chooses Later on the recovered update, arming `postponed = true` on disk.
        postpone_ready(&updates).unwrap();
        let armed: StagedManifest =
            serde_json::from_slice(&std::fs::read(staging_dir.join("staged.json")).unwrap())
                .unwrap();
        assert!(armed.postponed);

        // If disarm cannot be written, explicit Retry stops before launching and retains the package.
        std::fs::create_dir(staging_dir.join("staged.tmp")).unwrap();
        let err = retry_recovered_update(&updates, pubkey.trim(), |_, _| {
            panic!("must not launch when disarm fails on explicit retry")
        })
        .expect_err("disarm failure must fail explicit retry");
        assert_eq!(err.code, ErrorCode::StoreFailed);
        assert!(err.message.contains("could not disarm postponed update"));
        assert!(matches!(
            updates.0.lock().unwrap().ready,
            Some(ReadyUpdate::Recovered { .. })
        ));

        // Once writable again, explicit Retry disarms `postponed = false` on disk BEFORE launch.
        std::fs::remove_dir(staging_dir.join("staged.tmp")).unwrap();
        retry_recovered_update(&updates, pubkey.trim(), |m, bytes| {
            assert!(!m.postponed);
            assert_eq!(bytes, bundle.as_slice());
            let on_disk: StagedManifest =
                serde_json::from_slice(&std::fs::read(staging_dir.join("staged.json")).unwrap())
                    .unwrap();
            assert!(
                !on_disk.postponed,
                "staged.json must be disarmed on disk before launching installer"
            );
            Ok(())
        })
        .unwrap();
        assert!(!staging_dir.join("staged.json").exists());
        assert!(!staging_dir.join("staged.bin").exists());
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn staged_update_restart_halts_and_retains_bundle_when_disarm_fails() {
        let bundle = fixture("bundle");
        let pubkey = text("signer.key.pub");
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-staged-disarm-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);

        let mut settings = app_settings();
        settings["endpoints"] = json!([serve(bundle, &text("bundle-99.0.0.sig"))]);
        settings["pubkey"] = json!(pubkey.trim());
        let mut context = mock_context(noop_assets());
        context
            .config_mut()
            .plugins
            .0
            .insert("updater".into(), settings);
        let app = mock_builder()
            .plugin(
                tauri_plugin_updater::Builder::new()
                    .target("tauminus-test")
                    .build(),
            )
            .build(context)
            .unwrap();
        let updates = Updates::default();
        updates.set_staging_dir(staging_dir.clone());
        app.manage(updates);

        let _ = update_check::<MockRuntime>(app.handle().clone(), app.state())
            .await
            .unwrap();
        install_with_options(
            &app.state::<Updates>(),
            Channel::new(|_| Ok(())),
            Duration::from_secs(5),
            Duration::from_millis(50),
            true,
        )
        .await
        .unwrap();
        postpone_ready(&app.state::<Updates>()).unwrap();

        // Block `staged.tmp` so disarming fails when the user clicks Restart now.
        std::fs::create_dir(staging_dir.join("staged.tmp")).unwrap();
        let err = update_restart::<MockRuntime>(app.handle().clone(), app.state())
            .await
            .expect_err("staged Restart now must halt when disarm write fails");
        assert_eq!(err.code, ErrorCode::StoreFailed);
        assert!(err.message.contains("could not disarm postponed update"));
        let store = app.state::<Updates>();
        let state = store.0.lock().unwrap();
        assert!(matches!(state.ready, Some(ReadyUpdate::Staged { .. })));
        drop(state);
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[test]
    fn windows_installer_command_preserves_relaunch_for_nsis_and_msi() {
        let nsis_manifest = StagedManifest {
            version: "0.15.0".to_owned(),
            current_version: "0.14.0".to_owned(),
            target: "windows-x86_64".to_owned(),
            signature: String::new(),
            download_url: "https://github.com/KKloudTarus/tauminus/releases/download/v0.15.0/Tauminus_0.15.0_x64-setup.exe".to_owned(),
            postponed: true,
            bundle_file: "staged.bin".to_owned(),
        };
        let (nsis_prog, nsis_args) = windows_installer_command(
            &nsis_manifest,
            std::path::Path::new("C:\\Temp\\tauminus.exe"),
        );
        assert_eq!(nsis_prog, "C:\\Temp\\tauminus.exe");
        assert_eq!(nsis_args, vec!["/P", "/UPDATE", "/R"]);

        let msi_manifest = StagedManifest {
            download_url: "https://github.com/KKloudTarus/tauminus/releases/download/v0.15.0/Tauminus_0.15.0_x64_en-US.msi".to_owned(),
            ..nsis_manifest
        };
        let (msi_prog, msi_args) = windows_installer_command(
            &msi_manifest,
            std::path::Path::new("C:\\Temp\\tauminus.msi"),
        );
        assert_eq!(msi_prog, "msiexec.exe");
        assert_eq!(
            msi_args,
            vec![
                "/i",
                "C:\\Temp\\tauminus.msi",
                "/passive",
                "/promptrestart",
                "AUTOLAUNCHAPP=True",
            ]
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn tampered_staged_bundle_is_rejected_on_offline_relaunch() {
        let bundle = fixture("bundle");
        let pubkey = text("signer.key.pub");
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-tamper-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);

        {
            let mut settings = app_settings();
            settings["endpoints"] = json!([serve(bundle.clone(), &text("bundle-99.0.0.sig"))]);
            settings["pubkey"] = json!(pubkey.trim());
            let mut context = mock_context(noop_assets());
            context
                .config_mut()
                .plugins
                .0
                .insert("updater".into(), settings);
            let app = mock_builder()
                .plugin(
                    tauri_plugin_updater::Builder::new()
                        .target("tauminus-test")
                        .build(),
                )
                .build(context)
                .unwrap();
            let updates = Updates::default();
            updates.set_staging_dir(staging_dir.clone());
            app.manage(updates);

            let _ = update_check::<MockRuntime>(app.handle().clone(), app.state())
                .await
                .unwrap();
            install_with_options(
                &app.state::<Updates>(),
                Channel::new(|_| Ok(())),
                Duration::from_secs(5),
                Duration::from_millis(50),
                true,
            )
            .await
            .unwrap();
            postpone_ready(&app.state::<Updates>()).unwrap();
        }

        // Tamper with the persisted bundle on disk before relaunch.
        let saved: StagedManifest =
            serde_json::from_slice(&std::fs::read(staging_dir.join("staged.json")).unwrap())
                .unwrap();
        let mut tampered = bundle;
        tampered[0] ^= 1;
        std::fs::write(staging_dir.join(&saved.bundle_file), &tampered).unwrap();

        let updates_relaunch = Updates::default();
        updates_relaunch.set_staging_dir(staging_dir.clone());
        let outcome = apply_postponed_from_dir(
            &staging_dir,
            "0.14.0",
            pubkey.trim(),
            Some(&updates_relaunch),
            |_, _| panic!("tampered staged bundle must never run"),
        );
        match outcome {
            PostponedOutcome::Rejected(reason) => {
                assert!(reason.contains("signature verification failed"), "{reason}");
            }
            other => panic!("expected rejection, got {other:?}"),
        }
        assert!(
            matches!(
                updates_relaunch.0.lock().unwrap().startup_error.as_ref(),
                Some(StartupError::Rejected(msg)) if msg.contains("signature verification failed")
            ),
            "startup rejection must be surfaced to Settings"
        );
        assert!(!staging_dir.join("staged.json").exists());
        assert!(!staging_dir.join("staged.bin").exists());
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[test]
    fn failed_postpone_write_retains_in_memory_flag_and_error() {
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-postpone-fail-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);
        std::fs::create_dir_all(&staging_dir).unwrap();
        std::fs::create_dir(staging_dir.join("staged.tmp")).unwrap();

        let manifest = StagedManifest {
            version: "99.0.0".to_owned(),
            current_version: "0.14.0".to_owned(),
            target: "windows-x86_64".to_owned(),
            signature: "test-sig".to_owned(),
            download_url: "https://github.com/KKloudTarus/tauminus/releases/download/v99.0.0/tauminus_99.0.0_x64-setup.exe".to_owned(),
            postponed: false,
            bundle_file: "staged.bin".to_owned(),
        };
        let updates = Updates::default();
        updates.set_staging_dir(staging_dir.clone());
        updates.0.lock().unwrap().ready = Some(ReadyUpdate::Recovered {
            manifest,
            bytes: b"verified-installer".to_vec(),
            error: Some("previous launch failed".to_owned()),
        });

        let err = postpone_ready(&updates).expect_err("failed write must fail postpone");
        assert_eq!(err.code, ErrorCode::StoreFailed);
        let state = updates.0.lock().unwrap();
        match &state.ready {
            Some(ReadyUpdate::Recovered {
                manifest, error, ..
            }) => {
                assert!(!manifest.postponed, "postponed flag must remain false");
                assert_eq!(error.as_deref(), Some("previous launch failed"));
            }
            _ => panic!("expected Recovered update"),
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[test]
    fn unreadable_staged_manifest_preserves_files_and_surfaces_startup_error() {
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-read-err-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);
        std::fs::create_dir_all(&staging_dir).unwrap();
        // Making `staged.json` a directory triggers a non-NotFound read error on all OSes.
        std::fs::create_dir(staging_dir.join("staged.json")).unwrap();
        std::fs::write(staging_dir.join("staged.bin"), b"staged-bytes").unwrap();

        let updates = Updates::default();
        updates.set_staging_dir(staging_dir.clone());
        let outcome = apply_postponed_from_dir(
            &staging_dir,
            "0.14.0",
            text("signer.key.pub").trim(),
            Some(&updates),
            |_, _| panic!("must not launch when manifest cannot be read"),
        );
        match outcome {
            PostponedOutcome::Rejected(reason) => {
                assert!(
                    reason.contains("Could not read the staged update manifest"),
                    "{reason}"
                );
                assert!(
                    reason.contains("may still launch on a later start"),
                    "{reason}"
                );
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
        // Staged files are preserved and the error is surfaced to Settings.
        assert!(staging_dir.join("staged.json").exists());
        assert!(staging_dir.join("staged.bin").exists());
        assert!(matches!(
            updates.0.lock().unwrap().startup_error.as_ref(),
            Some(StartupError::UnresolvedRead(msg)) if msg.contains("may still launch on a later start")
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[test]
    fn invalid_bundle_file_path_is_rejected_without_touching_external_files() {
        let base_dir = std::env::temp_dir().join(format!(
            "tauminus-update-traversal-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let staging_dir = base_dir.join("updates");
        let _ = std::fs::remove_dir_all(&base_dir);
        std::fs::create_dir_all(&staging_dir).unwrap();
        let outside = base_dir.join("outside-secret.txt");
        std::fs::write(&outside, b"do-not-delete").unwrap();

        let bad_manifest = StagedManifest {
            version: "99.0.0".to_owned(),
            current_version: "0.14.0".to_owned(),
            target: "windows-x86_64".to_owned(),
            signature: "sig".to_owned(),
            download_url:
                "https://github.com/KKloudTarus/tauminus/releases/download/v99.0.0/tauminus.exe"
                    .to_owned(),
            postponed: true,
            bundle_file: "../outside-secret.txt".to_owned(),
        };
        std::fs::write(
            staging_dir.join("staged.json"),
            serde_json::to_vec(&bad_manifest).unwrap(),
        )
        .unwrap();

        let updates = Updates::default();
        updates.set_staging_dir(staging_dir.clone());
        let outcome = apply_postponed_from_dir(
            &staging_dir,
            "0.14.0",
            text("signer.key.pub").trim(),
            Some(&updates),
            |_, _| panic!("must not launch invalid bundle path"),
        );
        match outcome {
            PostponedOutcome::Rejected(reason) => {
                assert!(reason.contains("invalid bundle path"), "{reason}");
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
        assert!(!staging_dir.join("staged.json").exists());
        assert!(
            outside.exists(),
            "external file outside staging dir must never be deleted"
        );
        let _ = std::fs::remove_dir_all(&base_dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn completed_startup_rejection_is_preserved_across_update_version_calls() {
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-keep-reject-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);
        std::fs::create_dir_all(&staging_dir).unwrap();
        // Corrupt manifest -> startup rejects & removes it.
        std::fs::write(staging_dir.join("staged.json"), b"{not json").unwrap();

        let mut settings = app_settings();
        settings["pubkey"] = json!(text("signer.key.pub").trim());
        let mut context = mock_context(noop_assets());
        context
            .config_mut()
            .plugins
            .0
            .insert("updater".into(), settings);
        let app = mock_builder().build(context).unwrap();
        let updates = Updates::default();
        updates.set_staging_dir(staging_dir.clone());
        let outcome = apply_postponed_from_dir(
            &staging_dir,
            "0.14.0",
            text("signer.key.pub").trim(),
            Some(&updates),
            |_, _| panic!("corrupt manifest must not launch"),
        );
        assert!(matches!(outcome, PostponedOutcome::Rejected(_)));
        app.manage(updates);

        // First ordinary `update_version` call must NOT clear the completed rejection.
        let status = update_version::<MockRuntime>(app.handle().clone(), app.state());
        assert!(
            status
                .startup_error
                .as_deref()
                .is_some_and(|m| m.contains("corrupt"))
        );
        assert!(!status.startup_unresolved);
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[test]
    fn failed_replacement_manifest_preserves_previous_staged_pair() {
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-atomic-pair-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);
        std::fs::create_dir_all(&staging_dir).unwrap();

        let old_manifest = StagedManifest {
            version: "98.0.0".to_owned(),
            current_version: "0.14.0".to_owned(),
            target: "windows-x86_64".to_owned(),
            signature: text("bundle-98.0.0.sig").trim().to_owned(),
            download_url:
                "https://github.com/KKloudTarus/tauminus/releases/download/v98.0.0/tauminus.exe"
                    .to_owned(),
            postponed: true,
            bundle_file: "staged-98.0.0-old.bin".to_owned(),
        };
        let old_bytes = b"old-verified-bundle";
        persist_staged_files(&staging_dir, &old_manifest, old_bytes).unwrap();

        // Block `staged.tmp` so writing the replacement `staged.json` fails.
        std::fs::create_dir(staging_dir.join("staged.tmp")).unwrap();
        let new_manifest = StagedManifest {
            version: "99.0.0".to_owned(),
            bundle_file: "staged-99.0.0-new.bin".to_owned(),
            ..old_manifest.clone()
        };
        let err = persist_staged_files(&staging_dir, &new_manifest, b"new-bundle")
            .expect_err("manifest commit failure must error");
        assert_eq!(err.code, ErrorCode::StoreFailed);

        // The old manifest and old bundle bytes are completely intact, and the orphan new bundle was cleaned up.
        assert!(!staging_dir.join(&new_manifest.bundle_file).exists());
        let preserved_manifest: StagedManifest =
            serde_json::from_slice(&std::fs::read(staging_dir.join("staged.json")).unwrap())
                .unwrap();
        assert_eq!(preserved_manifest, old_manifest);
        assert_eq!(
            std::fs::read(staging_dir.join(&old_manifest.bundle_file)).unwrap(),
            old_bytes
        );
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[test]
    fn recheck_staged_without_launching_recovers_postponed_update_after_transient_read_error() {
        let bundle = fixture("bundle");
        let pubkey = text("signer.key.pub");
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-recheck-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);
        std::fs::create_dir_all(&staging_dir).unwrap();

        let manifest = StagedManifest {
            version: "99.0.0".to_owned(),
            current_version: "0.14.0".to_owned(),
            target: "tauminus-test".to_owned(),
            signature: text("bundle-99.0.0.sig").trim().to_owned(),
            download_url:
                "https://github.com/KKloudTarus/tauminus/releases/download/v99.0.0/tauminus.exe"
                    .to_owned(),
            postponed: true,
            bundle_file: "staged-99.0.0.bin".to_owned(),
        };
        persist_staged_files(&staging_dir, &manifest, &bundle).unwrap();

        let updates = Updates::default();
        updates.set_staging_dir(staging_dir.clone());
        updates.0.lock().unwrap().startup_error = Some(StartupError::UnresolvedRead(
            "Could not read the staged update manifest; any postponed update may still launch on a later start."
                .to_owned(),
        ));

        let outcome =
            recheck_staged_without_launching(&staging_dir, "0.14.0", pubkey.trim(), &updates);
        assert_eq!(outcome, PostponedOutcome::Recovered("99.0.0".to_owned()));
        let state = updates.0.lock().unwrap();
        assert!(state.startup_error.is_none());
        match &state.ready {
            Some(ReadyUpdate::Recovered {
                manifest: recovered,
                ..
            }) => {
                assert!(recovered.postponed);
                assert_eq!(recovered.version, "99.0.0");
            }
            _ => panic!("expected Recovered postponed update"),
        }
        drop(state);
        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn stalled_download_preserves_pending_for_retry_without_recheck() {
        let bundle = fixture("bundle");
        let signature = text("bundle-99.0.0.sig");
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let latest = json!({
            "version": "99.0.0",
            "notes": "",
            "pub_date": "2026-10-27T00:00:00Z",
            "platforms": {
                "tauminus-test": { "url": format!("{base}/bundle"), "signature": signature },
            },
        })
        .to_string()
        .into_bytes();
        let bundle_attempts = Arc::new(AtomicUsize::new(0));
        let attempts_server = Arc::clone(&bundle_attempts);
        let bundle_server = bundle.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut request = Vec::new();
                let mut byte = [0u8; 1];
                while !request.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or(0) == 1 {
                    request.push(byte[0]);
                }
                if request.starts_with(b"GET /latest.json ") {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        latest.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(&latest);
                } else {
                    let attempt = attempts_server.fetch_add(1, Ordering::SeqCst);
                    if attempt == 0 {
                        // First attempt stalls without sending any bytes.
                        std::thread::sleep(Duration::from_secs(2));
                    } else {
                        let head = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            bundle_server.len()
                        );
                        let _ = stream.write_all(head.as_bytes());
                        let _ = stream.write_all(&bundle_server);
                    }
                }
            }
        });

        let mut settings = app_settings();
        settings["endpoints"] = json!([format!("{base}/latest.json")]);
        settings["pubkey"] = json!(text("signer.key.pub").trim());
        let mut context = mock_context(noop_assets());
        context
            .config_mut()
            .plugins
            .0
            .insert("updater".into(), settings);
        let app = mock_builder()
            .plugin(
                tauri_plugin_updater::Builder::new()
                    .target("tauminus-test")
                    .build(),
            )
            .build(context)
            .unwrap();
        app.manage(Updates::default());

        let found = update_check::<MockRuntime>(app.handle().clone(), app.state())
            .await
            .unwrap();
        assert_eq!(found.update.map(|v| v.version).as_deref(), Some("99.0.0"));

        // First download stalls and is aborted by the watchdog.
        let err = install_with_options(
            &app.state::<Updates>(),
            Channel::new(|_| Ok(())),
            Duration::from_millis(120),
            Duration::from_millis(25),
            true,
        )
        .await
        .expect_err("stalled download must fail");
        assert_eq!(err.code, ErrorCode::ConnectFailed);
        assert!(err.message.contains("download stopped"), "{}", err.message);
        {
            let updates = app.state::<Updates>();
            let state = updates.0.lock().unwrap();
            assert!(
                state.pending.is_some(),
                "pending update must be preserved for Retry"
            );
            assert!(state.ready.is_none());
        }

        // Retry succeeds WITHOUT calling update_check again.
        install_with_options(
            &app.state::<Updates>(),
            Channel::new(|_| Ok(())),
            Duration::from_secs(5),
            Duration::from_millis(25),
            true,
        )
        .await
        .unwrap();
        assert_eq!(bundle_attempts.load(Ordering::SeqCst), 2);
        let updates = app.state::<Updates>();
        let state = updates.0.lock().unwrap();
        assert!(matches!(state.ready, Some(ReadyUpdate::Staged { .. })));
    }

    #[test]
    fn malformed_staged_manifest_version_is_rejected_on_startup_and_recheck() {
        let staging_dir = std::env::temp_dir().join(format!(
            "tauminus-update-bad-ver-{}-{}",
            std::process::id(),
            Instant::now().elapsed().as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&staging_dir);
        std::fs::create_dir_all(&staging_dir).unwrap();

        let bad_manifest = StagedManifest {
            version: "not-a-valid-version".to_owned(),
            current_version: "0.14.0".to_owned(),
            target: "windows-x86_64".to_owned(),
            signature: "sig".to_owned(),
            download_url:
                "https://github.com/KKloudTarus/tauminus/releases/download/v99.0.0/tauminus.exe"
                    .to_owned(),
            postponed: true,
            bundle_file: "staged.bin".to_owned(),
        };
        let manifest_bytes = serde_json::to_vec(&bad_manifest).unwrap();

        // 1) Startup path rejects malformed version instead of treating it as AlreadyInstalled.
        std::fs::write(staging_dir.join("staged.json"), &manifest_bytes).unwrap();
        std::fs::write(staging_dir.join("staged.bin"), b"payload").unwrap();
        let startup_updates = Updates::default();
        startup_updates.set_staging_dir(staging_dir.clone());
        let outcome = apply_postponed_with_verifier(
            &staging_dir,
            "0.14.0",
            Some(&startup_updates),
            |_, _| Ok(()),
            |_, _| panic!("must not launch with malformed version"),
        );
        match outcome {
            PostponedOutcome::Rejected(reason) => {
                assert!(reason.contains("invalid version"), "{reason}");
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
        assert!(matches!(
            startup_updates.0.lock().unwrap().startup_error.as_ref(),
            Some(StartupError::Rejected(msg)) if msg.contains("invalid version")
        ));
        assert!(!staging_dir.join("staged.json").exists());
        assert!(!staging_dir.join("staged.bin").exists());

        // 2) Local Retry recheck path also rejects malformed version and records StartupError::Rejected.
        std::fs::write(staging_dir.join("staged.json"), &manifest_bytes).unwrap();
        std::fs::write(staging_dir.join("staged.bin"), b"payload").unwrap();
        let recheck_updates = Updates::default();
        recheck_updates.set_staging_dir(staging_dir.clone());
        recheck_updates.0.lock().unwrap().startup_error =
            Some(StartupError::UnresolvedRead("temporary lock".to_owned()));
        let recheck = recheck_staged_without_launching(
            &staging_dir,
            "0.14.0",
            text("signer.key.pub").trim(),
            &recheck_updates,
        );
        match recheck {
            PostponedOutcome::Rejected(reason) => {
                assert!(reason.contains("invalid version"), "{reason}");
            }
            other => panic!("expected Rejected, got {other:?}"),
        }
        assert!(matches!(
            recheck_updates.0.lock().unwrap().startup_error.as_ref(),
            Some(StartupError::Rejected(msg)) if msg.contains("invalid version")
        ));
        assert!(!staging_dir.join("staged.json").exists());
        assert!(!staging_dir.join("staged.bin").exists());

        let _ = std::fs::remove_dir_all(&staging_dir);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn update_version_reports_running_package_version() {
        let context = mock_context(noop_assets());
        let expected = context.package_info().version.to_string();
        let app = mock_builder().build(context).unwrap();
        app.manage(Updates::default());
        let status = update_version::<MockRuntime>(app.handle().clone(), app.state());
        assert_eq!(status.current, expected);
        assert!(status.ready.is_none());
    }
}
