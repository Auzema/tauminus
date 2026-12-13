// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;
use tauminus_app::guard_broker::Unavailable;

fn login() -> CheckedLogin {
    CheckedLogin {
        binding: "b1".into(),
        endpoint: "dev@web.example:22".into(),
        via: vec!["jump@bastion.example:22".into()],
    }
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tauminus-guard-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_saved_windows_host_explains_the_local_helper_and_offers_no_install() {
    let view = helper_view(
        HelperStatus::Unavailable {
            why: Unavailable::WindowsHost,
            offer: None,
            remove: None,
        },
        Some(&login()),
    );
    let HelperStateView::Unavailable {
        code,
        reason,
        action,
        offer,
        remove,
    } = view
    else {
        panic!("not unavailable");
    };
    assert_eq!(code, "windows-host");
    assert!(reason.contains("on this computer only"));
    assert_eq!(action, None);
    assert_eq!(offer, None);
    assert_eq!(remove, None);
}

#[test]
fn a_failed_file_at_the_helper_path_carries_the_manual_step_and_no_action() {
    let path = "/home/a/.local/share/tauminus/guard/1.2.3/tauminus-guard";
    let HelperStateView::Unavailable {
        code,
        reason,
        action,
        offer,
        remove,
    } = helper_view(
        HelperStatus::Unavailable {
            why: Unavailable::CheckFailed,
            offer: None,
            remove: Some(path.into()),
        },
        Some(&login()),
    )
    else {
        panic!("not unavailable");
    };
    assert_eq!(code, "check-failed");
    assert!(reason.contains("Remove it by hand"), "{reason}");
    assert_eq!((action, offer), (None, None));
    assert_eq!(
        remove,
        Some(RemoveStepView {
            target: "dev@web.example:22".into(),
            via: vec!["jump@bastion.example:22".into()],
            path: path.into(),
            command: format!("rm '{path}'"),
        })
    );
    // With no login to name, no removal is shown.
    let HelperStateView::Unavailable { remove, .. } = helper_view(
        HelperStatus::Unavailable {
            why: Unavailable::CheckFailed,
            offer: None,
            remove: Some(path.into()),
        },
        None,
    ) else {
        panic!("not unavailable");
    };
    assert_eq!(remove, None);
}

#[test]
fn a_server_without_hardlink_names_the_extension_and_offers_nothing() {
    let HelperStateView::Unavailable {
        code,
        reason,
        action,
        offer,
        remove,
    } = helper_view(
        HelperStatus::Unavailable {
            why: Unavailable::PublishUnsupported {
                extension: tauminus_app::guard_broker::HARDLINK,
            },
            offer: None,
            remove: None,
        },
        Some(&login()),
    )
    else {
        panic!("not unavailable");
    };
    assert_eq!(code, "publish-unsupported");
    assert!(
        reason.contains("hardlink@openssh.com") && reason.contains("OpenSSH 5.7"),
        "{reason}"
    );
    assert_eq!((action, offer, remove), (None, None, None));
    let ended = install_view(&InstallOutcome::PublishUnsupported {
        extension: tauminus_app::guard_broker::HARDLINK,
    });
    assert_eq!(ended.kind, "publishUnsupported");
    assert!(!ended.installed);
    assert!(
        ended.message.contains("hardlink@openssh.com") && ended.message.contains("removed"),
        "{}",
        ended.message
    );
}

#[test]
fn a_missing_or_older_helper_names_its_action_and_carries_the_offer() {
    let offer = InstallOffer {
        host: HostId::parse("web").unwrap(),
        version: "1.2.3".into(),
        sha256: "ab".repeat(32),
        size: 2048,
        account: "1000".into(),
        path: "/home/a/.local/share/tauminus/guard/1.2.3/tauminus-guard".into(),
        steps: vec![
            HostAction::new(Transport::Sftp, "mkdir /home/a/.local, mode 0700")
                .when("only if it is missing"),
            HostAction::new(Transport::Exec, "/home/a/x version"),
        ],
        lookups: vec![HostAction::new(Transport::Exec, "uname -sm")],
        digest: "cd".repeat(32),
        update: true,
    };
    for (why, code, action) in [
        (
            Unavailable::NotInstalled,
            "not-installed",
            Some(GuardActionView::Install),
        ),
        (
            Unavailable::TooOld {
                have: "1.2.2".into(),
                need: "1.2.3".into(),
            },
            "too-old",
            Some(GuardActionView::Update),
        ),
        (Unavailable::CheckFailed, "check-failed", None),
        (Unavailable::NoExec, "no-exec", None),
        (Unavailable::Unchecked, "unchecked", None),
    ] {
        let HelperStateView::Unavailable {
            code: got,
            action: got_action,
            offer: got_offer,
            reason,
            remove,
        } = helper_view(
            HelperStatus::Unavailable {
                why,
                offer: Some(Box::new(offer.clone())),
                remove: None,
            },
            Some(&login()),
        )
        else {
            panic!();
        };
        assert_eq!((got.as_str(), got_action), (code, action));
        assert!(!reason.is_empty(), "a reason");
        assert_eq!(remove, None);
        let got_offer = got_offer.unwrap();
        assert_eq!(got_offer.size, 2048);
        assert_eq!(got_offer.digest, "cd".repeat(32));
        assert!(got_offer.update);
        // The steps keep their order, transport and case.
        assert_eq!(
            got_offer.steps,
            [
                HostActionView {
                    transport: TransportView::Sftp,
                    action: "mkdir /home/a/.local, mode 0700".into(),
                    when: Some("only if it is missing".into()),
                },
                HostActionView {
                    transport: TransportView::Exec,
                    action: "/home/a/x version".into(),
                    when: None,
                },
            ]
        );
        assert_eq!(got_offer.lookups.len(), 1);
    }
}

#[test]
fn an_install_result_has_a_fixed_kind_and_a_message() {
    assert_eq!(install_view(&InstallOutcome::Corrupted).kind, "corrupted");
    assert!(
        install_view(&InstallOutcome::Corrupted)
            .message
            .contains("corrupted")
    );
    assert_eq!(install_view(&InstallOutcome::NoExec).kind, "noExec");
    let done = install_view(&InstallOutcome::Installed {
        path: "/x".into(),
        version: "1.2.3".into(),
        recorded: true,
    });
    assert!(done.installed);
    assert_eq!(done.kind, "installed");
}

#[tokio::test]
async fn the_bundled_helpers_are_read_once_per_target_and_capped_at_3_mib() {
    // No folder: no helper, and the guard says so.
    assert!(
        BundledHelpers::new(None)
            .helper(Target::LinuxX86_64)
            .await
            .is_none()
    );
    let dir = temp_dir("bundle");
    let helpers = BundledHelpers::new(Some(dir.clone()));
    assert!(helpers.helper(Target::LinuxX86_64).await.is_none());
    std::fs::write(dir.join("tauminus-guard-x86_64-unknown-linux-musl"), b"abc").unwrap();
    // "No such file" is a fact about the build and was kept: a file that
    // appears later is not read.
    assert!(helpers.helper(Target::LinuxX86_64).await.is_none());
    let fresh = BundledHelpers::new(Some(dir.clone()));
    let bundled = fresh.helper(Target::LinuxX86_64).await.unwrap();
    assert_eq!(bundled.version(), HELPER_VERSION);
    assert_eq!(
        bundled.sha256(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    // Another target has no file.
    assert!(fresh.helper(Target::MacAarch64).await.is_none());
    // Over 3 MiB, and empty: none.
    std::fs::write(
        dir.join("tauminus-guard-aarch64-unknown-linux-musl"),
        vec![0_u8; MAX_HELPER_BYTES + 1],
    )
    .unwrap();
    std::fs::write(dir.join("tauminus-guard-aarch64-apple-darwin"), b"").unwrap();
    assert!(fresh.helper(Target::LinuxAarch64).await.is_none());
    assert!(fresh.helper(Target::MacAarch64).await.is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

#[tokio::test]
async fn a_read_that_failed_is_not_remembered() {
    let dir = temp_dir("failed-read");
    let file = dir.join("tauminus-guard-x86_64-unknown-linux-musl");
    // A folder where the file belongs: it opens and cannot be read.
    std::fs::create_dir(&file).unwrap();
    let helpers = BundledHelpers::new(Some(dir.clone()));
    assert!(helpers.helper(Target::LinuxX86_64).await.is_none());
    std::fs::remove_dir(&file).unwrap();
    std::fs::write(&file, b"abc").unwrap();
    // The failure was not kept: the next ask reads the file.
    assert!(helpers.helper(Target::LinuxX86_64).await.is_some());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_build_without_the_guard_answers_every_command_with_a_store_failure() {
    let error = GuardState(None).ready().err().expect("no guard");
    assert_eq!(
        serde_json::to_value(&error).unwrap()["code"],
        serde_json::to_value(ErrorCode::StoreFailed).unwrap()
    );
}

/// The conf bundles the folder the loader reads, so a packaged app has the
/// helpers the installer offers.
#[test]
fn the_tauri_conf_bundles_the_folder_the_loader_reads() {
    const CONF: &str = include_str!("../../tauri.conf.json");
    let conf: serde_json::Value = serde_json::from_str(CONF).unwrap();
    let resources = conf["bundle"]["resources"]
        .as_object()
        .expect("bundle.resources is a map of source to destination");
    // The files of the folder, into a folder of the same name under the
    // resource directory, which is where `resource_dir().join(BUNDLE_DIR)` looks.
    assert_eq!(
        resources.get(&format!("{BUNDLE_DIR}/*")),
        Some(&serde_json::Value::String(format!("{BUNDLE_DIR}/")))
    );
    // The source folder exists in the repository, so a build with no helpers
    // still has something to bundle.
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(BUNDLE_DIR);
    assert!(folder.join("README.txt").is_file());
    // The loader's file names are those the helper build writes.
    assert_eq!(
        bundled_name(Target::LinuxAarch64),
        "tauminus-guard-aarch64-unknown-linux-musl"
    );
}

/// The release workflow builds the helpers for the four targets and puts them
/// in the folder the conf bundles, before the bundle is made.
#[test]
fn the_release_workflow_puts_the_helpers_in_the_bundled_folder() {
    const FLOW: &str = include_str!("../../../../../.github/workflows/release.yml");
    assert!(FLOW.contains("cargo xtask guard-helper"));
    for target in [
        "x86_64-unknown-linux-musl",
        "aarch64-unknown-linux-musl",
        "x86_64-apple-darwin",
        "aarch64-apple-darwin",
    ] {
        assert!(FLOW.contains(target), "{target}");
    }
    assert!(FLOW.contains(&format!("path: apps/desktop/src-tauri/{BUNDLE_DIR}")));
    assert!(FLOW.contains("needs: guard-helper"));
    assert!(FLOW.contains("pattern: guard-helper-*"));
}

/// The macOS helpers are signed once, in the job that builds them and before
/// it uploads them, so every bundle job ships the same bytes: a bundle job
/// signs nothing and checks the helpers it bundles against the checksums the
/// guard-helper job wrote.
#[test]
fn the_helpers_are_signed_before_upload_and_every_bundle_checks_their_bytes() {
    const FLOW: &str = include_str!("../../../../../.github/workflows/release.yml");
    const CHECK: &str = include_str!("../../../../../ci/check-guard-helpers.sh");
    // A job runs from its key, two spaces in, to the next key at that depth.
    let job = |name: &str| {
        let start = FLOW
            .find(&format!("\n  {name}:\n"))
            .unwrap_or_else(|| panic!("no job {name}"))
            + 1;
        let rest = &FLOW[start..];
        let end = rest
            .match_indices("\n  ")
            .map(|(at, _)| at)
            .find(|&at| rest[at + 3..].starts_with(|c: char| c.is_ascii_lowercase()))
            .unwrap_or(rest.len());
        &rest[..end]
    };
    let helper = job("guard-helper");
    let build = job("build");
    let at = |text: &str, what: &str| {
        text.find(what)
            .unwrap_or_else(|| panic!("{what:?} is missing"))
    };
    // Signed, checked and size-capped, then hashed, then uploaded.
    let sign = at(helper, "codesign --force --options runtime");
    assert!(helper.contains("trap cleanup EXIT"), "the keychain cleanup");
    assert!(helper.contains("3145728"), "the 3 MiB cap");
    assert!(helper.contains("target/guard-helper-dist/tauminus-guard-$target"));
    let sums = at(helper, "name: Write the helper checksums");
    let upload = at(helper, "name: guard-helper-${{ matrix.name }}");
    assert!(
        sign < sums && sums < upload,
        "signed after it was hashed or uploaded"
    );
    // The checksums travel apart from the bundled folder.
    assert!(helper.contains("name: guard-sums-${{ matrix.name }}"));
    // A bundle job never changes a helper, and checks each before tauri runs.
    assert!(!build.contains("codesign"), "a bundle job signs a helper");
    assert!(!build.contains("keychain"), "a bundle job opens a keychain");
    let check = at(
        build,
        "name: Check the guard helpers against their checksums",
    );
    let tauri = at(build, "tauri-apps/tauri-action");
    assert!(at(build, "pattern: guard-sums-*") < check && check < tauri);
    let script = at(
        build,
        "run: bash ci/check-guard-helpers.sh apps/desktop/src-tauri/guard-helper",
    );
    assert!(check < script && script < tauri);
    // The script makes a native helper executable only once its bytes match.
    let compared = at(CHECK, r#"if [ "$got" != "$want" ]; then"#);
    let executable = at(CHECK, r#"chmod 755 "$helper""#);
    assert!(
        compared < executable,
        "a helper made executable before its check"
    );
}
