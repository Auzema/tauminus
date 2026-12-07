// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    Sftp,
    project_fs::stage_privacy::{framed_token, python_command},
};
use data_encoding::HEXLOWER;
use std::time::Duration;
use tauminus_app::ports::{RemoteCopyDirectory, SftpError};

const HELPER: &str = include_str!("copy_directory.py");

#[cfg(all(test, target_os = "linux"))]
#[test]
fn staging_reports_exhausted_storage_separately_from_a_denied_create() {
    let fixture = r#"import errno, os, sys, tempfile
from unittest.mock import patch
helper = sys.stdin.read()
with tempfile.TemporaryDirectory() as target:
    path = os.fsencode(target + '/copy')
    sys.argv = ['helper', b'prepare'.hex(), path.hex()]
    for code in (errno.ENOSPC, errno.EDQUOT, errno.EACCES):
        with patch('ctypes.CDLL'), patch('os.mkdir', side_effect=OSError(code, os.strerror(code))):
            exec(helper, {})
"#;
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let mut python = Command::new("python3")
        .args(["-c", fixture])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    python
        .stdin
        .take()
        .unwrap()
        .write_all(HELPER.as_bytes())
        .unwrap();
    let output = python.wait_with_output().unwrap();
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout).unwrap();
    let replies: Vec<_> = stdout
        .lines()
        .filter(|line| !line.starts_with("__"))
        .collect();
    assert_eq!(replies, ["DISK_FULL", "DISK_FULL", "DENIED"]);
}
const PROBE: &str = r#"import ctypes, sys
lib = ctypes.CDLL(None)
supported = (sys.platform.startswith("linux") and hasattr(lib, "renameat2")) or (sys.platform == "darwin" and hasattr(lib, "renameatx_np"))
print("__TAUMINUS_DIR_BEGIN__")
print("OK" if supported else "UNSUPPORTED")
print("__TAUMINUS_DIR_END__")"#;

impl Sftp {
    async fn has_directory_helper(&self) -> bool {
        *self
            .directory_helper
            .get_or_init(|| async {
                let Some(connection) = &self.connection else {
                    return false;
                };
                let Ok(result) = connection
                    .exec_capture(
                        &python_command(&HEXLOWER.encode(PROBE.as_bytes()), &[]),
                        Duration::from_secs(5),
                        2048,
                    )
                    .await
                else {
                    return false;
                };
                framed_token(&result, "__TAUMINUS_DIR_BEGIN__", "__TAUMINUS_DIR_END__") == Ok("OK")
            })
            .await
    }

    pub(super) async fn directory_request(
        &self,
        args: &[&str],
        stop: Option<&tokio::sync::watch::Receiver<()>>,
    ) -> Result<String, SftpError> {
        let connection = self.connection.as_ref().ok_or(SftpError::Closed)?;
        let destination = args[1];
        let encoded: Vec<_> = args.iter().map(|s| HEXLOWER.encode(s.as_bytes())).collect();
        let args: Vec<_> = encoded.iter().map(String::as_str).collect();
        let command = python_command(&HEXLOWER.encode(HELPER.as_bytes()), &args);
        let result = connection
            .exec_capture_if(
                || {
                    if stop.is_some_and(|rx| rx.has_changed().unwrap_or(true)) {
                        None
                    } else {
                        Some(command.as_str())
                    }
                },
                Duration::from_secs(20),
                32 * 1024,
            )
            .await
            .map_err(SftpError::Server)?
            .ok_or(SftpError::Cancelled)?;
        let reply = framed_token(&result, "__TAUMINUS_DIR_BEGIN__", "__TAUMINUS_DIR_END__")
            .map_err(|_| {
                SftpError::Server("Cannot verify safe directory publication on this server".into())
            })?;
        match reply {
            "HAS_CONTENTS" => Err(SftpError::Server(
                "Completed child files are still present".into(),
            )),
            "EXISTS" => Err(SftpError::Exists(destination.into())),
            "CHANGED" => Err(SftpError::Changed),
            "DISK_FULL" => Err(SftpError::Server(
                "The destination disk is full or its storage quota was reached".into(),
            )),
            "DENIED" => Err(SftpError::Server(
                "Permission denied when writing the destination directory".into(),
            )),
            "UNSUPPORTED" => Err(SftpError::Server(
                "The server does not support exclusive directory publication".into(),
            )),
            "NO_STAGE" => Err(SftpError::Server(
                "No protected staging location on the destination filesystem".into(),
            )),
            "OK" => Ok(reply.into()),
            _ if reply.starts_with("READY ") => Ok(reply.into()),
            _ if reply
                .strip_prefix("IO ")
                .and_then(|n| n.parse::<i32>().ok())
                .is_some() =>
            {
                Err(SftpError::Server(format!(
                    "Remote directory operation failed with OS error {}",
                    &reply[3..]
                )))
            }
            _ => Err(SftpError::Server(
                "The server could not prepare or publish the copied directory".into(),
            )),
        }
    }

    pub(super) async fn prepare_directory(
        &self,
        destination: &str,
        mode: u32,
        modified: Option<u64>,
    ) -> Result<RemoteCopyDirectory, SftpError> {
        if !self.has_directory_helper().await {
            return self
                .prepare_sftp_directory(destination, mode, modified)
                .await;
        }
        let result = self
            .directory_request(&["prepare", destination], None)
            .await?;
        let mut fields = result.split_ascii_whitespace();
        let malformed = || SftpError::Server("Invalid directory staging receipt".into());
        let (Some("READY"), Some(encoded), Some(identity), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err(malformed());
        };
        let work_path = String::from_utf8(
            HEXLOWER
                .decode(encoded.as_bytes())
                .map_err(|_| malformed())?,
        )
        .map_err(|_| malformed())?;
        if !work_path.starts_with('/')
            || !work_path.ends_with("/contents")
            || work_path.len() > 4096
        {
            return Err(malformed());
        }
        // Refuse incompatible shell and SFTP namespaces before returning a path for child uploads.
        let receipt = RemoteCopyDirectory {
            destination: destination.into(),
            work_path,
            identity: tauminus_app::ports::DirectoryIdentity::Native(identity.into()),
            mode,
            modified,
        };
        if let Err(error) = self
            .raw
            .lstat(&receipt.work_path)
            .await
            .map_err(super::server_error)
            .and_then(|a| {
                if a.attrs.is_dir() {
                    Ok(())
                } else {
                    Err(SftpError::Changed)
                }
            })
        {
            use tauminus_app::ports::SftpPort;
            self.discard_empty_directory(&receipt).await?;
            return Err(error);
        }
        Ok(receipt)
    }

    pub(super) async fn finish_directory(
        &self,
        dir: &RemoteCopyDirectory,
        stop: Option<&tokio::sync::watch::Receiver<()>>,
    ) -> Result<(), SftpError> {
        let tauminus_app::ports::DirectoryIdentity::Native(identity) = &dir.identity else {
            return self.publish_sftp_directory(dir, stop).await;
        };
        let modified = dir.modified.map_or_else(|| "-".into(), |m| m.to_string());
        match self
            .directory_request(
                &[
                    "publish",
                    &dir.destination,
                    &dir.work_path,
                    identity,
                    &dir.mode.to_string(),
                    &modified,
                ],
                stop,
            )
            .await?
            .as_str()
        {
            "OK" => Ok(()),
            _ => Err(SftpError::Changed),
        }
    }
}
