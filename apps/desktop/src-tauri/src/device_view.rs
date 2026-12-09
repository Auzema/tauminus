// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! On-demand snapshots of local emulators (14.3-R4). The main webview can request a
//! listed target, never a program, host, shell command, or destination file.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use specta::Type;
use tokio::io::AsyncReadExt as _;
use tokio::process::Command;
use tokio::sync::Semaphore;

use crate::ipc::{CommandError, ErrorCode};

const LIST_LIMIT: usize = 1024 * 1024;
const PNG_LIMIT: usize = 24 * 1024 * 1024;
const TOOL_TIMEOUT: Duration = Duration::from_secs(8);
static SLOTS: Semaphore = Semaphore::const_new(2);

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "lowercase")]
pub(crate) enum LocalDeviceViewPlatform {
    Android,
    Ios,
}

#[derive(Debug, PartialEq, Eq, Serialize, Type)]
pub(crate) struct LocalDeviceViewTarget {
    platform: LocalDeviceViewPlatform,
    id: String,
    name: String,
}

fn unavailable() -> CommandError {
    CommandError::new(
        ErrorCode::Unavailable,
        "The local emulator tool did not respond successfully.",
    )
}

fn missing() -> CommandError {
    CommandError::new(
        ErrorCode::NotFound,
        "The selected emulator is no longer available.",
    )
}

fn slot() -> Result<tokio::sync::SemaphorePermit<'static>, CommandError> {
    SLOTS.try_acquire().map_err(|_| {
        CommandError::new(ErrorCode::Busy, "A device view request is already running.")
    })
}

async fn tool(platform: LocalDeviceViewPlatform) -> Option<PathBuf> {
    if platform == LocalDeviceViewPlatform::Ios {
        if !cfg!(target_os = "macos") {
            return None;
        }
        let path = PathBuf::from("/usr/bin/xcrun");
        return simctl_installed(&path).await.then_some(path);
    }
    let name = if cfg!(windows) { "adb.exe" } else { "adb" };
    let mut dirs = Vec::new();
    for key in ["ANDROID_HOME", "ANDROID_SDK_ROOT"] {
        if let Some(root) = std::env::var_os(key) {
            dirs.push(PathBuf::from(root).join("platform-tools"));
        }
    }
    let default = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join("Android/Sdk"))
    } else {
        std::env::var_os("HOME").map(|p| {
            PathBuf::from(p).join(if cfg!(target_os = "macos") {
                "Library/Android/sdk"
            } else {
                "Android/Sdk"
            })
        })
    };
    if let Some(root) = default {
        dirs.push(root.join("platform-tools"));
    }
    if let Some(path) = std::env::var_os("PATH") {
        dirs.extend(std::env::split_paths(&path));
    }
    // Like NativeShellFinder, skip relative PATH entries (including the empty entry).
    for dir in dirs.into_iter().filter(|dir| dir.is_absolute()) {
        let path = dir.join(name);
        if tokio::fs::metadata(&path).await.is_ok_and(|metadata| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
            }
            #[cfg(not(unix))]
            {
                metadata.is_file()
            }
        }) {
            return Some(path);
        }
    }
    None
}

async fn simctl_installed(path: &Path) -> bool {
    let mut cmd = tool_command(path);
    cmd.args(["--find", "simctl"]);
    output(cmd, 4096, TOOL_TIMEOUT)
        .await
        .is_ok_and(|bytes| !bytes.is_empty())
}

fn command(platform: LocalDeviceViewPlatform, executable: &Path) -> Command {
    let mut cmd = tool_command(executable);
    if platform == LocalDeviceViewPlatform::Android {
        // Pin both ends of discovery/capture to the default local server, including when
        // Tauminus inherits environment variables for a remote Android lab.
        cmd.env_remove("ADB_SERVER_SOCKET")
            .env_remove("ANDROID_ADB_SERVER_ADDRESS")
            .env_remove("ANDROID_ADB_SERVER_PORT")
            .env_remove("ANDROID_SERIAL");
    } else {
        cmd.arg("simctl");
    }
    cmd
}

fn tool_command(executable: &Path) -> Command {
    let mut cmd = Command::new(executable);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    cmd
}

async fn output(
    mut cmd: Command,
    limit: usize,
    deadline: Duration,
) -> Result<Vec<u8>, CommandError> {
    let mut child = cmd.spawn().map_err(|_| unavailable())?;
    let stdout = child.stdout.take().ok_or_else(unavailable)?;
    let result = tokio::time::timeout(deadline, async {
        let mut bytes = Vec::new();
        stdout
            .take((limit + 1) as u64)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| unavailable())?;
        if bytes.len() > limit {
            return Err(CommandError::new(
                ErrorCode::LimitReached,
                "Emulator output exceeded the size limit.",
            ));
        }
        if !child.wait().await.map_err(|_| unavailable())?.success() {
            return Err(unavailable());
        }
        Ok(bytes)
    })
    .await
    .unwrap_or_else(|_| {
        Err(CommandError::new(
            ErrorCode::TimedOut,
            "The local emulator tool timed out.",
        ))
    });
    if result.is_err() {
        let _ = child.kill().await; // kills and reaps even when stdout filled before exit
    }
    result
}

mod android;

#[derive(Deserialize)]
struct Simulators {
    devices: std::collections::BTreeMap<String, Vec<Simulator>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Simulator {
    name: String,
    udid: String,
    state: String,
    is_available: bool,
}

fn udid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

fn ios_devices(bytes: &[u8]) -> Result<Vec<LocalDeviceViewTarget>, CommandError> {
    let list: Simulators = serde_json::from_slice(bytes).map_err(|_| unavailable())?;
    Ok(list
        .devices
        .into_iter()
        .filter(|(runtime, _)| runtime.starts_with("com.apple.CoreSimulator.SimRuntime.iOS-"))
        .flat_map(|(_, devices)| devices)
        .filter(|d| d.state == "Booted" && d.is_available && udid(&d.udid))
        .map(|d| LocalDeviceViewTarget {
            platform: LocalDeviceViewPlatform::Ios,
            id: d.udid,
            name: d.name,
        })
        .collect())
}

async fn listed(
    platform: LocalDeviceViewPlatform,
    path: &Path,
) -> Result<Vec<LocalDeviceViewTarget>, CommandError> {
    let mut cmd = command(platform, path);
    match platform {
        LocalDeviceViewPlatform::Android => {
            cmd.args(["devices", "-l"]);
            android::list(
                &output(cmd, LIST_LIMIT, TOOL_TIMEOUT).await?,
                &android::discovery_dirs(),
            )
            .await
        }
        LocalDeviceViewPlatform::Ios => {
            cmd.args(["list", "devices", "booted", "--json"]);
            ios_devices(&output(cmd, LIST_LIMIT, TOOL_TIMEOUT).await?)
        }
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn device_view_list() -> Result<Vec<LocalDeviceViewTarget>, CommandError> {
    let _slot = slot()?;
    let mut devices = Vec::new();
    let mut failed = None;
    for platform in [
        LocalDeviceViewPlatform::Android,
        LocalDeviceViewPlatform::Ios,
    ] {
        if let Some(path) = tool(platform).await {
            match listed(platform, &path).await {
                Ok(list) => devices.extend(list),
                Err(error) => failed = Some(error),
            }
        }
    }
    if devices.is_empty()
        && let Some(error) = failed
    {
        return Err(error);
    }
    Ok(devices)
}

fn png(bytes: &[u8]) -> bool {
    if bytes.len() < 45
        || !bytes.starts_with(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR")
        || !bytes.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82")
    {
        return false;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().expect("IHDR width"));
    let height = u32::from_be_bytes(bytes[20..24].try_into().expect("IHDR height"));
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > 32 * 1024 * 1024 {
        return false;
    }
    // PNG chunk lengths and CRCs cover the tag and data. An IEND-shaped
    // suffix inside truncated or misaligned data is not the end of an image.
    let mut chunks = &bytes[8..];
    let mut has_pixels = false;
    while chunks.len() >= 12 {
        let size = u32::from_be_bytes(chunks[..4].try_into().expect("chunk length")) as usize;
        if size > chunks.len() - 12 {
            return false;
        }
        let (chunk, rest) = chunks.split_at(size + 12);
        let checksum = u32::from_be_bytes(chunk[size + 8..].try_into().expect("CRC length"));
        if crc32fast::hash(&chunk[4..size + 8]) != checksum {
            return false;
        }
        if &chunk[4..8] == b"IEND" {
            return has_pixels && size == 0 && rest.is_empty();
        }
        has_pixels |= &chunk[4..8] == b"IDAT" && size > 0;
        chunks = rest;
    }
    false
}

async fn capture(
    platform: LocalDeviceViewPlatform,
    path: &Path,
    id: &str,
) -> Result<String, CommandError> {
    let bytes = match platform {
        LocalDeviceViewPlatform::Android => {
            android::capture(path, id, &android::discovery_dirs()).await?
        }
        LocalDeviceViewPlatform::Ios => {
            let selected = listed(platform, path)
                .await?
                .into_iter()
                .find(|d| d.id == id)
                .ok_or_else(missing)?;
            let mut cmd = command(platform, path);
            cmd.args(["io", &selected.id, "screenshot", "--type=png", "-"]);
            output(cmd, PNG_LIMIT, TOOL_TIMEOUT).await?
        }
    };
    if !png(&bytes) {
        return Err(CommandError::new(
            ErrorCode::ProtocolError,
            "The emulator did not return a complete screen image.",
        ));
    }
    tokio::task::spawn_blocking(move || STANDARD.encode(bytes))
        .await
        .map_err(|_| unavailable())
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn device_view_capture(
    platform: LocalDeviceViewPlatform,
    id: String,
) -> Result<String, CommandError> {
    if id.is_empty() || id.len() > 80 {
        return Err(CommandError::new(
            ErrorCode::InvalidArgument,
            "Invalid emulator identifier.",
        ));
    }
    let _slot = slot()?;
    let path = tool(platform).await.ok_or_else(missing)?;
    capture(platform, &path, &id).await
}

#[cfg(test)]
mod tests;
