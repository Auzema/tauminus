// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    InspectorReadScope, RECONNECT_TO_PREVIEW, ResolvedPreview, resolve_preview, unavailable,
};
use crate::ipc::{CommandError, ErrorCode};
use std::{sync::Arc, time::Duration};
use tauminus_app::ports::{TerminalEvent, TerminalInput, TerminalStream};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

const PROBE: &str = r#"case "$(uname -s)" in Darwin) printf native;; Linux) case "$(tar --version 2>/dev/null)" in *"GNU tar"*) printf native;; *) uname -m;; esac;; *) exit 1;; esac"#;
const LOCATIONS: &str = include_str!("../../../src/app/pager-location.sh");
const INSTALL: &str = include_str!("pager-install.sh");
fn packaged_reader(arch: &str) -> Option<&'static [u8]> {
    macro_rules! reader {
        ($arch:literal) => {
            include_bytes!(concat!(
                "../../../src/app/pager-native/linux-",
                $arch,
                ".bin"
            ))
        };
    }
    Some(match arch {
        "x86_64" => reader!("x86_64"),
        "i386" | "i486" | "i586" | "i686" => reader!("x86"),
        "aarch64" => reader!("aarch64"),
        "armv7l" | "armv8l" => reader!("armv7"),
        "armv6l" => reader!("armhf"),
        "riscv64" => reader!("riscv64"),
        "ppc64le" => reader!("ppc64le"),
        "s390x" => reader!("s390x"),
        "loongarch64" => reader!("loongarch64"),
        _ => return None,
    })
}

struct ProbeStream(TerminalStream);

impl Drop for ProbeStream {
    fn drop(&mut self) {
        self.0.terminator.kill();
    }
}

fn shell_word(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

async fn probe(current: &ResolvedPreview, script: &str) -> Result<String, CommandError> {
    exchange(current, script, None).await
}

pub(super) async fn upload_temp(current: &ResolvedPreview) -> Result<String, CommandError> {
    probe(current, r#"printf '%s' "${TMPDIR:-/tmp}""#)
        .await
        .map_err(|e| {
            unavailable(format!(
                "Could not read the host temporary folder: {}",
                e.message
            ))
        })
}

async fn exchange(
    current: &ResolvedPreview,
    script: &str,
    asset: Option<&'static [u8]>,
) -> Result<String, CommandError> {
    let output = tokio::time::timeout(Duration::from_secs(10), async {
        if let Some(connection) = &current.connection {
            let command = format!("sh -c {}", shell_word(script));
            let stream = connection
                .open_stdout_control(&command)
                .await
                .map_err(unavailable)?;
            let mut stream = ProbeStream(stream);
            if let Some(bytes) = asset {
                stream
                    .0
                    .input
                    .send(TerminalInput::Data(bytes.to_vec()))
                    .await
                    .map_err(unavailable)?;
            }
            let mut data = Vec::new();
            while let Some(event) = stream.0.events.recv().await {
                match event {
                    TerminalEvent::Output(bytes) if bytes.len() <= 8192 - data.len() => {
                        data.extend(bytes);
                    }
                    TerminalEvent::Exited { code: Some(0) } => return Ok(data),
                    _ => break,
                }
            }

            return Err(unavailable("The pager host probe failed."));
        }
        local_exchange(script, asset).await
    })
    .await
    .map_err(|_| unavailable("The pager host probe timed out."))??;
    String::from_utf8(output).map_err(unavailable)
}

async fn local_exchange(script: &str, asset: Option<&[u8]>) -> Result<Vec<u8>, CommandError> {
    use std::process::Stdio;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut child = tokio::process::Command::new("sh")
        .args(["-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(unavailable)?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| unavailable("Missing pager input."))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| unavailable("Missing pager output."))?;
    let write = async move {
        if let Some(bytes) = asset {
            stdin.write_all(bytes).await.map_err(unavailable)?;
        }
        stdin.shutdown().await.map_err(unavailable)
    };
    let read = async move {
        let mut data = Vec::new();
        stdout
            .take(8193)
            .read_to_end(&mut data)
            .await
            .map_err(unavailable)?;
        if data.len() > 8192 {
            return Err(unavailable("Pager output exceeded the limit."));
        }
        Ok(data)
    };
    let ((), data) = tokio::try_join!(write, read)?;
    if !child.wait().await.map_err(unavailable)?.success() {
        return Err(unavailable("The local pager probe failed."));
    }
    Ok(data)
}

async fn checked<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    id: &str,
    scope: &InspectorReadScope,
) -> Result<ResolvedPreview, CommandError> {
    let current = resolve_preview(app, id, RECONNECT_TO_PREVIEW).await?;
    scope.check(&current.scope, &current.context)?;
    Ok(current)
}

async fn verify(current: &ResolvedPreview, digest: &str) -> Result<bool, CommandError> {
    let command = format!(
        "{LOCATIONS}\nif locate_reader {digest} >/dev/null; then printf ready; else printf missing; fi"
    );
    match probe(current, &command).await?.as_str() {
        "missing" => Ok(false),
        "ready" => Ok(true),
        _ => Err(unavailable("Cannot verify the pager reader.")),
    }
}

/// Prepares the fixed, read-only pager helper for the currently selected project.
#[tauri::command]
#[specta::specta]
pub(crate) async fn inspector_prepare_pager<R: tauri::Runtime>(
    project_id: String,
    scope: InspectorReadScope,
    app: tauri::AppHandle<R>,
) -> Result<Option<String>, CommandError> {
    let current = checked(&app, &project_id, &scope).await?;
    if current.scope.root.family() == tauminus_domain::OsFamily::Windows
        || (current.connection.is_none() && !cfg!(target_os = "linux"))
    {
        return Ok(None);
    }
    let arch = probe(&current, PROBE).await?;
    if arch.trim() == "native" {
        return Ok(None);
    }
    let bytes = packaged_reader(arch.trim())
        .ok_or_else(|| unavailable("This host architecture has no packaged pager reader."))?;
    let digest = tauminus_app::project_files::sha256_hex(bytes);
    if verify(&current, &digest).await? {
        return Ok(Some(digest));
    }
    let target = scope.host.as_deref().unwrap_or("this computer");
    let question = format!(
        "Install the read-only terminal pager helper on {target}? It will be saved in your home directory, or in a private directory under /tmp or /var/tmp if your home cannot run it."
    );
    let dialog = app.clone();
    let approved = tauri::async_runtime::spawn_blocking(move || {
        dialog
            .dialog()
            .message(question)
            .title("Install terminal pager reader")
            .buttons(MessageDialogButtons::OkCancelCustom(
                "Install".into(),
                "Cancel".into(),
            ))
            .blocking_show()
    })
    .await
    .map_err(unavailable)?;
    if !approved {
        return Err(CommandError::new(
            ErrorCode::Cancelled,
            "Pager helper installation cancelled.",
        ));
    }
    let latest = checked(&app, &project_id, &scope).await?;
    if let (Some(before), Some(after)) = (&current.connection, &latest.connection)
        && !Arc::ptr_eq(before, after)
    {
        return Err(unavailable("The SSH connection changed."));
    }
    let script = install_script(&digest, bytes.len());
    exchange(&latest, &script, Some(bytes)).await?;
    if !verify(&latest, &digest).await? {
        return Err(unavailable("The pager reader was not published."));
    }
    Ok(Some(digest))
}

// Both preparation and execution use the same directory and digest checks.
fn install_script(digest: &str, size: usize) -> String {
    format!("{LOCATIONS}\nset -- {digest} {size}\n{INSTALL}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn installation_converges_without_overwriting_existing_files() {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, MetadataExt};
        use std::process::{Command, Stdio};
        let temp = std::env::temp_dir().join(format!(
            "tauminus-pager-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&temp)
            .unwrap();
        let home = temp.to_str().unwrap();
        // A test-only reader keeps an existing production cache out of this test.
        let bytes = b"#!/bin/sh\nexit 1\n";
        let digest = "275239824e00e61b0a220e61a41791c7e9b4bd726f8b0c27077a338f8131c9dc";
        let script = install_script(digest, bytes.len());
        let start = || {
            let mut child = Command::new("sh")
                .arg("-c")
                .arg(&script)
                .env("HOME", home)
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            child.stdin.take().unwrap().write_all(bytes).unwrap();
            child
        };
        let mut first = start();
        let mut second = start();
        assert!(first.wait().unwrap().success());
        assert!(second.wait().unwrap().success());
        let path = temp.join(format!(".tauminus-pager-{digest}"));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::metadata(&path).unwrap().mode() & 0o777, 0o700);
        std::fs::write(&path, b"preserve existing file").unwrap();
        assert!(!start().wait().unwrap().success());
        assert_eq!(std::fs::read(&path).unwrap(), b"preserve existing file");
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(temp).unwrap();
    }
}
