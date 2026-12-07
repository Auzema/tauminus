// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt::Write as _;
use std::sync::Arc;
use std::time::Duration;

use tauminus_app::ports::{BoxFuture, FsError, HostAction, Transport};
use tauminus_domain::{HostPath, OsFamily};
use tokio::sync::Mutex;

use super::cannot_replace;
use crate::connection::{Connection, ExecCapture};

pub(super) const REMOTE_OS_COMMAND: &str = r#"sh -c 'printf "%s\n" "__TAUMINUS_OS_BEGIN__"; PATH=/usr/bin:/bin uname -s; rc=$?; printf "%s\n" "__TAUMINUS_OS_END__"; exit "$rc"'"#;
pub(super) const ACL_SCRIPT: &str = include_str!("stage_acl.py");

pub(crate) trait StageExec: Send + Sync {
    fn exec<'a>(&'a self, command: &'a str) -> BoxFuture<'a, Result<ExecCapture, String>>;
}

impl StageExec for Connection {
    fn exec<'a>(&'a self, command: &'a str) -> BoxFuture<'a, Result<ExecCapture, String>> {
        Box::pin(self.exec_capture(command, Duration::from_secs(10), 64 * 1024))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RemoteOs {
    Linux,
    Darwin,
}

impl RemoteOs {
    pub(super) fn checks_acl(self, mode: Option<u32>) -> bool {
        self == Self::Darwin || mode.is_some_and(|mode| mode & 0o077 != 0)
    }

    fn arg(self) -> &'static str {
        match self {
            Self::Linux => "linux",
            Self::Darwin => "darwin",
        }
    }
}

#[derive(Default)]
pub(super) struct StagePrivacy {
    exec: Option<Arc<dyn StageExec>>,
    cached_os: Mutex<Option<RemoteOs>>,
}

impl std::fmt::Debug for StagePrivacy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StagePrivacy")
            .field("has_exec", &self.exec.is_some())
            .finish_non_exhaustive()
    }
}

impl StagePrivacy {
    pub(super) const fn new(exec: Option<Arc<dyn StageExec>>) -> Self {
        Self {
            exec,
            cached_os: Mutex::const_new(None),
        }
    }

    async fn remote_os(&self) -> Result<RemoteOs, &'static str> {
        let mut cached = self.cached_os.lock().await;
        if let Some(os) = *cached {
            return Ok(os);
        }
        let os = parse_remote_os(&self.exec(REMOTE_OS_COMMAND).await?)?;
        *cached = Some(os);
        Ok(os)
    }

    async fn exec(&self, command: &str) -> Result<ExecCapture, &'static str> {
        self.exec
            .as_ref()
            .ok_or("remote exec is unavailable")?
            .exec(command)
            .await
            .map_err(|_| "remote exec failed")
    }

    async fn verdict(&self, command: &str) -> Result<String, &'static str> {
        let capture = self.exec(command).await?;
        Ok(framed_token(
            &capture,
            "__TAUMINUS_PROBE_BEGIN__",
            "__TAUMINUS_PROBE_END__",
        )?
        .to_owned())
    }

    /// What [`Self::check_parent`] and the stage's nonce check run for a stage
    /// at `path` with `mode`, said before it runs: the actions before the file
    /// is created, and the ones after it is created and before its bytes are
    /// written. The commands are built by the code that builds the real ones,
    /// with the script and the hex arguments named instead of spelled out.
    /// Runs nothing. O(length of `path`).
    pub(super) fn disclosed(
        &self,
        path: &str,
        mode: Option<u32>,
        nonce_len: usize,
    ) -> (Vec<HostAction>, Vec<HostAction>) {
        // With no exec the check refuses the stage before anything is sent.
        if self.exec.is_none() {
            return (Vec::new(), Vec::new());
        }
        // A lock held now is a lookup in flight: said as not known yet.
        let cached = self.cached_os.try_lock().ok().and_then(|os| *os);
        let mut before = Vec::new();
        if cached.is_none() {
            before.push(HostAction::new(Transport::Exec, REMOTE_OS_COMMAND));
        }
        let (os, when) = match cached {
            Some(os) if os.checks_acl(mode) => (os.arg(), None),
            Some(_) => return (before, Vec::new()),
            None if mode.is_some_and(|mode| mode & 0o077 != 0) => ("<linux or darwin>", None),
            None => (RemoteOs::Darwin.arg(), Some("only on a macOS host")),
        };
        let parent = match path.rsplit_once('/') {
            Some(("", _)) => "/",
            Some((parent, _)) => parent,
            None => path,
        };
        let script = "<stage_acl.py as hex>";
        let only = |action: HostAction| match when {
            Some(when) => action.when(when),
            None => action,
        };
        before.push(only(HostAction::new(
            Transport::Exec,
            acl_words(script, os, &format!("<{parent} as hex>"), None),
        )));
        let after = vec![
            only(HostAction::new(
                Transport::Sftp,
                format!("write {nonce_len} random bytes to {path}"),
            )),
            only(HostAction::new(
                Transport::Exec,
                acl_words(
                    script,
                    os,
                    &format!("<{path} as hex>"),
                    Some("<the random bytes as hex>"),
                ),
            )),
            only(HostAction::new(
                Transport::Sftp,
                format!("truncate {path} to 0 bytes"),
            )),
        ];
        (before, after)
    }

    pub(super) async fn check_parent(
        &self,
        path: &str,
        mode: Option<u32>,
    ) -> Result<RemoteOs, FsError> {
        let os = self.remote_os().await.map_err(|_| {
            cannot_replace(
                path,
                "cannot verify that the remote host keeps staged files private",
            )
        })?;
        if os.checks_acl(mode) {
            let parent = HostPath::parse(OsFamily::Posix, path)
                .ok()
                .and_then(|entry| entry.parent())
                .ok_or_else(|| cannot_replace(path, "cannot determine remote parent directory"))?;
            match self
                .verdict(&acl_command(os, parent.as_str(), None))
                .await
                .as_deref()
            {
                Ok("OK_ABSENT") => {}
                Ok("ERR_HAS_ACL") => {
                    return Err(cannot_replace(
                        path,
                        "remote parent directory has an inheritable access control list that can expose staged files",
                    ));
                }
                _ => {
                    return Err(cannot_replace(
                        path,
                        "cannot verify remote parent directory access control list",
                    ));
                }
            }
        }
        Ok(os)
    }

    pub(super) async fn check_stage_nonce_acl(
        &self,
        path: &str,
        os: RemoteOs,
        nonce: &[u8],
    ) -> Result<(), FsError> {
        match self
            .verdict(&acl_command(os, path, Some(nonce)))
            .await
            .as_deref()
        {
            Ok("OK_ABSENT") => Ok(()),
            Ok("ERR_HAS_ACL") => Err(cannot_replace(
                path,
                "remote staged file has an access control list",
            )),
            Ok("ERR_MISMATCH") => Err(cannot_replace(
                path,
                "remote staged file changed during privacy verification",
            )),
            _ => Err(cannot_replace(
                path,
                "cannot verify remote staged file access control list",
            )),
        }
    }
}

pub(super) fn hex(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(result, "{byte:02x}").expect("formatting a String cannot fail");
    }
    result
}

pub(super) fn acl_command(os: RemoteOs, path: &str, nonce: Option<&[u8]>) -> String {
    let nonce = nonce.map(hex);
    acl_words(
        &hex(ACL_SCRIPT.as_bytes()),
        os.arg(),
        &hex(path.as_bytes()),
        nonce.as_deref(),
    )
}

/// The ACL check's command from its words: the script and the path as hex,
/// and the nonce as hex for a check of the stage itself.
fn acl_words(script: &str, os: &str, path: &str, nonce: Option<&str>) -> String {
    if let Some(nonce) = nonce {
        python_command(script, &[os, "stage", path, nonce])
    } else {
        python_command(script, &[os, "parent", path])
    }
}

pub(crate) fn python_command(script_hex: &str, args: &[&str]) -> String {
    // The outer shell sees a fixed POSIX script and arguments restricted to plain ASCII.
    format!(
        r#"sh -c 'PATH=/usr/bin:/bin; export PATH; exec python3 -I -c "import sys;exec(bytes.fromhex(sys.argv.pop(1)))" "$@"' sh {} {}"#,
        script_hex,
        args.join(" ")
    )
}

pub(crate) fn framed_token<'a>(
    capture: &'a ExecCapture,
    begin: &str,
    end: &str,
) -> Result<&'a str, &'static str> {
    if capture.exit_status != Some(0) || capture.signaled {
        return Err("remote command did not exit successfully");
    }
    let stdout = std::str::from_utf8(&capture.stdout).map_err(|_| "remote output is not UTF-8")?;
    let mut lines = stdout.lines().skip_while(|line| *line != begin);
    let (Some(_), Some(token), Some(last)) = (lines.next(), lines.next(), lines.next()) else {
        return Err("incomplete remote output");
    };
    if last != end
        || token == begin
        || token == end
        || stdout
            .lines()
            .filter(|line| *line == begin || *line == end)
            .count()
            != 2
    {
        return Err("invalid remote output framing");
    }
    Ok(token)
}

pub(super) fn parse_remote_os(capture: &ExecCapture) -> Result<RemoteOs, &'static str> {
    match framed_token(capture, "__TAUMINUS_OS_BEGIN__", "__TAUMINUS_OS_END__")? {
        "Linux" => Ok(RemoteOs::Linux),
        "Darwin" => Ok(RemoteOs::Darwin),
        _ => Err("unrecognized remote operating system"),
    }
}
