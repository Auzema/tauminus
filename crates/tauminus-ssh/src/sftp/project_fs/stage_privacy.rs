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
/// Why a save stops on a host that cannot check a folder's access control
/// lists, and what the user can do about it. The probe looks only in
/// `/usr/bin` and `/bin`. On macOS only `python3` can answer, and Save as
/// runs the same check, so it is not offered there.
pub(super) const fn no_acl_tool(os: RemoteOs) -> &'static str {
    match os {
        RemoteOs::Linux => {
            "the host has neither python3 nor getfacl in /usr/bin or /bin to confirm that new files in this folder stay private. Install either one there, or use Save as"
        }
        RemoteOs::Darwin => {
            "the host has no python3 in /usr/bin or /bin to confirm that new files in this folder stay private. Install it there"
        }
    }
}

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
                Ok("ERR_NO_TOOL") => return Err(cannot_replace(path, no_acl_tool(os))),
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
            Ok("ERR_NO_TOOL") => Err(cannot_replace(path, no_acl_tool(os))),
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
        acl_probe_command(script, &[os, "stage", path, nonce], true)
    } else {
        acl_probe_command(script, &[os, "parent", path], true)
    }
}

/// What a Linux host without `python3` runs in its place: the same verdicts
/// from `getfacl`, and `ERR_NO_TOOL` when the host has neither. The path
/// arrives as hex and is decoded through octal `printf` escapes, so any byte
/// survives. One line, with no single quote, `!` or doubled backslash, so
/// bash, zsh, fish and tcsh all hand it to `sh` unchanged.
pub(super) const SHELL_ACL_FALLBACK: &str = concat!(
    "shift; os=$1; action=$2; h=$3; nonce=${4-}; v=ERR_LOOKUP; tool=; ",
    "command -v getfacl >/dev/null 2>&1 && tool=1; ",
    r#"if [ "$os" = linux ] && [ -n "$tool" ]; then "#,
    // Each hex pair becomes an octal escape; `\134` is printf's backslash.
    r#"o=; while [ -n "$h" ]; do b=${h%"${h#??}"}; h=${h#??}; o="$o$(printf "\134%03o" "$((0x$b))")"; done; "#,
    // The trailing x keeps a path's final newlines from `$(...)`.
    r#"p=$(printf "$o"; printf x); p=${p%x}; "#,
    // The path is opened once, as `O_NOFOLLOW` opens it in Python, and every
    // later read goes through that descriptor: the mode, the nonce and the
    // ACL all come from one file, however the path changes meanwhile (ADR
    // 0041). The path must still name the opened file and not be a link.
    r#"f=/proc/self/fd/3; "#,
    r#"if [ -L "$p" ]; then if [ "$action" = parent ]; then v=ERR_MISMATCH; fi; "#,
    // The type check narrows the window for a FIFO swap. A swap before open
    // can still block until the 10-second timeout refuses the save.
    r#"elif { [ -f "$p" ] || [ -d "$p" ]; } && command exec 3<"$p" 2>/dev/null; then "#,
    r#"id=$(stat -c %d:%i "$p" 2>/dev/null); if [ -e "$f" ] && [ -n "$id" ] && [ "$id" = "$(stat -L -c %d:%i "$f" 2>/dev/null)" ]; then "#,
    r#"if [ "$action" = parent ]; then "#,
    r#"if [ -d "$f" ]; then a=$(getfacl -c "$f" 2>/dev/null) && v=ACL; else v=ERR_MISMATCH; fi; "#,
    r#"elif [ -f "$f" ] && [ "$(stat -L -c %a:%s "$f" 2>/dev/null)" = "600:$((${#nonce} / 2))" ] && [ "$(od -An -v -tx1 <&3 | tr -d " \n")" = "$nonce" ]; then "#,
    r#"a=$(getfacl -c "$f" 2>/dev/null) && v=ACL; "#,
    r#"else v=ERR_MISMATCH; fi; "#,
    "fi; exec 3<&-; fi; ",
    // Only positive evidence is "no ACL": the listing must hold the owner's
    // `user::` entry. A folder refuses any default entry, which new files
    // inherit; the stage refuses any entry beyond its three mode bits.
    r#"if [ "$v" = ACL ]; then v=ERR_LOOKUP; u=; x=; n=$(printf "\nx"); n=${n%x}; set -f; IFS=$n; "#,
    r#"for l in $a; do case $l in user::*) u=1 ;; group::*|other::*) ;; default:*) x=1 ;; *) [ "$action" = parent ] || x=1 ;; esac; done; "#,
    r#"unset IFS; if [ -n "$x" ]; then v=ERR_HAS_ACL; elif [ -n "$u" ]; then v=OK_ABSENT; fi; fi; "#,
    "else v=ERR_NO_TOOL; fi; ",
    r#"printf "%s\n" __TAUMINUS_PROBE_BEGIN__ "$v" __TAUMINUS_PROBE_END__"#,
);

/// The ACL probe: `python3` runs [`ACL_SCRIPT`] when the host has it and
/// `python` is true, else [`SHELL_ACL_FALLBACK`] answers. Tests pass false
/// to reach the fallback on a host that has `python3`.
pub(super) fn acl_probe_command(script_hex: &str, args: &[&str], python: bool) -> String {
    let python = if python {
        r#"command -v python3 >/dev/null 2>&1 && exec python3 -I -c "import sys;exec(bytes.fromhex(sys.argv.pop(1)))" "$@"; "#
    } else {
        ""
    };
    // The outer shell sees a fixed POSIX script and arguments restricted to plain ASCII.
    format!(
        "sh -c 'PATH=/usr/bin:/bin; export PATH; {python}{SHELL_ACL_FALLBACK}' sh {} {}",
        script_hex,
        args.join(" ")
    )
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
