// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::*;

pub(super) const ANDROID: &str = "List of devices attached\n\
    emulator-5554 device product:sdk model:SDK transport_id:3\n\
    emulator-5556 offline transport_id:4\n\
    192.0.2.1:5555 device model:SDK transport_id:5\n\
    R58N0ABC device usb:1-2 transport_id:6\n\
    emulator-5558 device usb:1-3 transport_id:7\n\
    emulator-5560 unauthorized transport_id:8\n\
    emulator-5562 device model:SDK\n";
const IOS_ID: &str = "12345678-1234-4321-ABCD-ABCDEF123456";
const PIXEL: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

#[test]
fn adb_uses_its_default_local_socket_and_ignores_inherited_server_settings() {
    let cmd = command(LocalDeviceViewPlatform::Android, Path::new("adb"));
    let cmd = cmd.as_std();
    // ADB treats an explicit numeric -H as a remote server and refuses to
    // start a daemon when an emulator has outlived the previous local daemon.
    assert_eq!(cmd.get_args().count(), 0);
    for variable in [
        "ADB_SERVER_SOCKET",
        "ANDROID_ADB_SERVER_ADDRESS",
        "ANDROID_ADB_SERVER_PORT",
        "ANDROID_SERIAL",
    ] {
        assert!(
            cmd.get_envs()
                .any(|(key, value)| key == variable && value.is_none()),
            "inherited {variable} must be removed"
        );
    }
}

fn simulators() -> String {
    let device =
        serde_json::json!({"name":"iPhone", "udid":IOS_ID, "state":"Booted", "isAvailable":true});
    let mut off = device.clone();
    off["state"] = "Shutdown".into();
    let mut unavailable = device.clone();
    unavailable["isAvailable"] = false.into();
    let mut invalid = device.clone();
    invalid["udid"] = "-other".into();
    serde_json::json!({"devices":{
        "com.apple.CoreSimulator.SimRuntime.iOS-18-5": [device.clone(), off, unavailable, invalid],
        "com.apple.CoreSimulator.SimRuntime.tvOS-18-5": [device]
    }})
    .to_string()
}

#[test]
fn simctl_offers_only_booted_available_ios_devices_with_udids() {
    assert_eq!(
        ios_devices(simulators().as_bytes()).unwrap(),
        [LocalDeviceViewTarget {
            platform: LocalDeviceViewPlatform::Ios,
            name: "iPhone".into(),
            id: IOS_ID.into(),
        }]
    );
}

#[test]
fn image_requires_a_complete_png_and_bounded_dimensions() {
    let mut bytes = STANDARD.decode(PIXEL).unwrap();
    assert!(png(&bytes));
    let bad_crc = STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+j4wAAAABJRU5ErkJggg==").unwrap();
    assert!(!png(&bad_crc));
    assert!(!png(&bytes[..bytes.len() - 1]));
    bytes[16..24].fill(0xff);
    assert!(!png(&bytes));
}

#[cfg(unix)]
mod process {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let path = std::env::temp_dir()
                .join(format!("tauminus-device-view-{:x}", rand::random::<u128>()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn tool(&self, script: &str) -> PathBuf {
            let path = self.0.join("tool");
            fs::write(
                &path,
                format!("#!/bin/sh\nset -eu\ncd \"$(dirname \"$0\")\"\n{script}\n"),
            )
            .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            path
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn command_line_tools_without_simctl_leave_the_ios_provider_unavailable() {
        let fixture = Fixture::new();
        let xcrun = fixture.tool(r#"[ "$*" = "--find simctl" ] && exit 72; exit 2"#);
        assert!(!simctl_installed(&xcrun).await);
        let xcrun = fixture.tool(r#"[ "$*" = "--find simctl" ] && echo /fixture/simctl"#);
        assert!(simctl_installed(&xcrun).await);
    }

    #[tokio::test]
    async fn simctl_capture_reads_only_the_selected_booted_device_stdout() {
        let fixture = Fixture::new();
        fs::write(fixture.0.join("devices"), simulators()).unwrap();
        fs::write(fixture.0.join("png"), STANDARD.decode(PIXEL).unwrap()).unwrap();
        let path = fixture.tool(&format!(
            r#"
case "$*" in
    "simctl list devices booted --json") cat devices ;;
    "simctl io {IOS_ID} screenshot --type=png -") cat png ;;
    *) exit 2 ;;
esac"#
        ));
        let platform = LocalDeviceViewPlatform::Ios;
        assert_eq!(capture(platform, &path, IOS_ID).await.unwrap(), PIXEL);
        fs::write(fixture.0.join("png"), "not an image").unwrap();
        assert_eq!(
            capture(platform, &path, IOS_ID).await.unwrap_err().code,
            ErrorCode::ProtocolError
        );
        fs::write(fixture.0.join("devices"), r#"{"devices":{}}"#).unwrap();
        assert_eq!(
            capture(platform, &path, IOS_ID).await.unwrap_err().code,
            ErrorCode::NotFound
        );
    }

    #[tokio::test]
    async fn timed_out_and_oversized_helpers_are_reaped() {
        for (script, deadline, expected) in [
            (
                "echo $$ > pid; exec sleep 20",
                Duration::from_millis(300),
                ErrorCode::TimedOut,
            ),
            (
                "echo $$ > pid; printf 123456789; exec sleep 20",
                Duration::from_secs(3),
                ErrorCode::LimitReached,
            ),
        ] {
            let fixture = Fixture::new();
            let path = fixture.tool(script);
            let cmd = command(LocalDeviceViewPlatform::Android, &path);
            assert_eq!(output(cmd, 8, deadline).await.unwrap_err().code, expected);
            let pid = fs::read_to_string(fixture.0.join("pid")).unwrap();
            let status = std::process::Command::new("kill")
                .args(["-0", pid.trim()])
                .stderr(Stdio::null())
                .status()
                .unwrap();
            assert!(!status.success(), "the helper remained alive after failure");
        }
    }
}
