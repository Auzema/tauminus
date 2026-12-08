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
#[cfg(all(test, target_os = "linux"))]
#[test]
fn native_file_moves_capture_publish_and_restore_without_replacing_a_name() {
    let fixture = r#"import os, pathlib, subprocess, sys, tempfile
helper = sys.stdin.read()
with tempfile.TemporaryDirectory() as folder:
    root = pathlib.Path(folder)
    nonce = "89ab" * 8
    (root / "marker").write_text(nonce)
    def move(source, to, marker_value=nonce):
        args = ["move-file", str(root / to), source, "marker", marker_value]
        outcome = subprocess.run([sys.executable, "-c", helper,
                                  *(os.fsencode(arg).hex() for arg in args)],
                                 check=True, capture_output=True, text=True)
        return outcome.stdout.splitlines()[1]
    (root / "target").write_bytes(b"original")
    (root / "stage").write_bytes(b"incoming")
    assert move("target", "aside", "0" * 32) == "CHANGED"
    assert move("stage", "target") == "EXISTS"
    assert (root / "stage").read_bytes() == b"incoming"
    assert move("target", "aside") == "OK"
    assert move("aside", "target") == "OK"
    assert (root / "target").read_bytes() == b"original"
    assert move("target", "aside") == "OK"
    assert move("stage", "target") == "OK"
    assert move("aside", "target") == "EXISTS"
    assert (root / "target").read_bytes() == b"incoming"
    assert (root / "aside").read_bytes() == b"original"
"#;
    use std::io::Write as _;
    use std::process::{Command, Stdio};
    let mut python = Command::new("python3")
        .args(["-c", fixture])
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    python
        .stdin
        .take()
        .unwrap()
        .write_all(HELPER.as_bytes())
        .unwrap();
    assert!(python.wait().unwrap().success());
}

const PROBE: &str = r#"import ctypes, sys
lib = ctypes.CDLL(None)
supported = (sys.platform.startswith("linux") and hasattr(lib, "renameat2")) or (sys.platform == "darwin" and hasattr(lib, "renameatx_np"))
print("__TAUMINUS_DIR_BEGIN__")
print("OK" if supported else "UNSUPPORTED")
print("__TAUMINUS_DIR_END__")"#;

/// A channel may finish before its exit status or framed reply arrives.
fn directory_reply(
    capture: &crate::connection::ExecCapture,
    closed: impl FnOnce() -> bool,
) -> Result<&str, SftpError> {
    framed_token(capture, "__TAUMINUS_DIR_BEGIN__", "__TAUMINUS_DIR_END__")
        .map_err(|_| if closed() { SftpError::Closed } else { SftpError::Server("The server did not confirm the file operation. Check the destination before retrying.".into()) })
}

#[cfg(test)]
#[test]
fn an_incomplete_move_reply_reconnects_only_when_transport_closed() {
    let partial = crate::connection::ExecCapture {
        stdout: b"__TAUMINUS_DIR_BEGIN__\n".to_vec(),
        exit_status: None,
        signaled: false,
    };
    assert!(matches!(
        directory_reply(&partial, || true),
        Err(SftpError::Closed)
    ));
    assert!(matches!(
        directory_reply(&partial, || false),
        Err(SftpError::Server(_))
    ));
    let done = crate::connection::ExecCapture {
        stdout: b"__TAUMINUS_DIR_BEGIN__\nOK\n__TAUMINUS_DIR_END__\n".to_vec(),
        exit_status: Some(0),
        signaled: false,
    };
    assert!(matches!(directory_reply(&done, || true), Ok("OK")));
}

async fn cached_helper(
    cell: &tokio::sync::OnceCell<bool>,
    probe: impl Future<Output = Result<bool, String>>,
) -> bool {
    cell.get_or_try_init(|| probe)
        .await
        .copied()
        .unwrap_or(false)
}

#[cfg(test)]
#[tokio::test]
async fn a_helper_probe_timeout_is_retried_without_reconnecting() {
    let cell = tokio::sync::OnceCell::new();
    assert!(!cached_helper(&cell, async { Err("remote command timed out".into()) }).await);
    assert!(cell.get().is_none());
    assert!(cached_helper(&cell, async { Ok(true) }).await);
    assert!(
        cached_helper(&cell, async {
            panic!("confirmed capability was probed again")
        })
        .await
    );
}

impl Sftp {
    fn transfer_transport_closed(&self) -> bool {
        *self.closed_rx.borrow()
            || self
                .connection
                .as_ref()
                .is_some_and(|link| *link.closed_watch().borrow())
    }

    async fn has_directory_helper(&self) -> bool {
        cached_helper(&self.directory_helper, async {
            let Some(connection) = &self.connection else {
                return Ok(false);
            };
            let result = connection
                .exec_capture(
                    &python_command(&HEXLOWER.encode(PROBE.as_bytes()), &[]),
                    Duration::from_secs(5),
                    2048,
                )
                .await?;
            Ok(framed_token(&result, "__TAUMINUS_DIR_BEGIN__", "__TAUMINUS_DIR_END__") == Ok("OK"))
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
        let checking_move = matches!(args[0], "move-file" | "probe-file");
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
            .map_err(|error| {
                if self.transfer_transport_closed() || error == "SSH connection closed" {
                    SftpError::Closed
                } else {
                    SftpError::Server(error)
                }
            })?
            .ok_or(SftpError::Cancelled)?;
        let reply = directory_reply(&result, || self.transfer_transport_closed())?;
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
                "Permission denied when writing the destination".into(),
            )),
            "UNSUPPORTED" if checking_move => Ok(reply.into()),
            "UNSUPPORTED" => Err(SftpError::Server(
                "The server does not support an exclusive move at this destination".into(),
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
                    "Remote file operation failed with OS error {}",
                    &reply[3..]
                )))
            }
            _ => Err(SftpError::Server(
                "The server could not prepare or publish the copied directory".into(),
            )),
        }
    }

    pub(super) async fn require_exclusive_move(&self) -> Result<(), SftpError> {
        if !self.has_directory_helper().await {
            if self.transfer_transport_closed() {
                return Err(SftpError::Closed);
            }
            return Err(SftpError::Server(
                "This server cannot move a file without replacing an existing name. Choose a destination that supports exclusive file moves.".into(),
            ));
        }
        Ok(())
    }

    /// Both names are beside a fresh SFTP marker. The helper verifies that
    /// marker through its pinned parent before calling the OS no-replace move.
    pub(super) async fn move_exclusive(&self, from: &str, to: &str) -> Result<(), SftpError> {
        if self.try_move_exclusive(from, to).await? {
            Ok(())
        } else {
            Err(SftpError::Server(
                "The server cannot move the file exclusively at this destination".into(),
            ))
        }
    }

    pub(super) async fn try_move_exclusive(&self, from: &str, to: &str) -> Result<bool, SftpError> {
        if !self.has_directory_helper().await {
            return if self.transfer_transport_closed() {
                Err(SftpError::Closed)
            } else {
                Ok(false)
            };
        }
        let source = from.rsplit('/').next().ok_or(SftpError::Changed)?;
        if tauminus_domain::remote_parent(from) != tauminus_domain::remote_parent(to)
            || !from.starts_with('/')
        {
            return Err(SftpError::Changed);
        }
        self.file_move_request("move-file", to, source).await
    }

    pub(super) async fn can_replace_in(&self, parent: &str) -> bool {
        if !self.has_directory_helper().await {
            return false;
        }
        let target = tauminus_domain::remote_join(parent, ".tauminus-probe");
        self.file_move_request("probe-file", &target, "")
            .await
            .unwrap_or(false)
    }

    async fn file_move_request(
        &self,
        action: &str,
        to: &str,
        source: &str,
    ) -> Result<bool, SftpError> {
        use rand::RngExt;
        use russh_sftp::protocol::{FileAttributes, OpenFlags};
        use tauminus_domain::{remote_join, remote_parent};

        let parent = remote_parent(to).ok_or(SftpError::Changed)?;
        if !to.starts_with('/') {
            return Err(SftpError::Changed);
        }
        let marker_name = format!(".tauminus-move-{:032x}", rand::rng().random::<u128>());
        let marker = remote_join(parent, &marker_name);
        let nonce = format!("{:032x}", rand::rng().random::<u128>());
        let file = self
            .raw
            .open(
                marker.as_str(),
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                FileAttributes {
                    permissions: Some(0o600),
                    ..FileAttributes::default()
                },
            )
            .await
            .map_err(super::server_error)?;
        let guard = super::transfer::OpenGuard::new(self, Some(&marker));
        guard.set_handle(&file.handle);
        self.raw
            .write(file.handle.as_str(), 0, nonce.as_bytes().to_vec())
            .await
            .map_err(super::server_error)?;
        self.raw
            .close(file.handle.as_str())
            .await
            .map_err(super::server_error)?;
        let result = self
            .directory_request(&[action, to, source, &marker_name, &nonce], None)
            .await;
        let cleanup = self.raw.remove(marker.as_str()).await;
        guard.disarm();
        if let Err(error) = cleanup {
            tracing::warn!(%marker, ?error, "could not remove the exclusive move marker");
        }
        match result?.as_str() {
            "OK" => Ok(true),
            "UNSUPPORTED" => Ok(false),
            _ => Err(SftpError::Changed),
        }
    }

    pub(super) async fn prepare_directory(
        &self,
        destination: &str,
        mode: u32,
        modified: Option<u64>,
        interactive: bool,
    ) -> Result<RemoteCopyDirectory, SftpError> {
        if !self.has_directory_helper().await {
            if interactive {
                if self.transfer_transport_closed() {
                    return Err(SftpError::Closed);
                }
                return Err(SftpError::Server("This server cannot publish a folder without replacing an existing name. Choose another destination or skip this folder.".into()));
            }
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
            interactive,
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
