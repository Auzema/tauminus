// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! An OpenCode launch selector cannot identify the route the user is still viewing.
use std::fs::{self, File};
use std::io::Read as _;
use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tauminus_app::ports::{HandoffChild, TerminalEvent};
use tauminus_domain::LocalShell;
use tokio::sync::{mpsc, watch};

use super::Prepared;

pub(super) const UNCONFIRMED: &str = "Open a saved OpenCode conversation in this project. Finish the reply, close any dialog and leave the prompt empty before switching to chat.";

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(super) struct Turn {
    pub(super) session: String,
    pub(super) user: String,
    pub(super) assistant: String,
    pub(super) user_hash: String,
    pub(super) assistant_hash: String,
}

#[derive(Deserialize)]
struct Receipt {
    pid: u32,
    fd: u32,
    directory: PathBuf,
    #[serde(flatten)]
    turn: Turn,
}

pub(super) fn id(value: &str, prefix: &str) -> bool {
    value.strip_prefix(prefix).is_some_and(|suffix| {
        (1..=64).contains(&suffix.len()) && suffix.bytes().all(|b| b.is_ascii_alphanumeric())
    })
}

pub(super) struct Bridge(tempfile::TempDir);

impl Bridge {
    pub(super) fn new(raw: &LocalShell) -> Option<Self> {
        if std::env::var_os("OPENCODE_TUI_CONFIG").is_some()
            || raw.env.iter().any(|(key, _)| key == "OPENCODE_TUI_CONFIG")
        {
            return None;
        }
        let dir = tempfile::Builder::new()
            .prefix("tauminus-opencode-")
            .tempdir()
            .ok()?;
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).ok()?;
        let plugin = dir.path().join("route.mjs");
        let url = tauri::Url::from_file_path(&plugin).ok()?;
        fs::write(plugin, include_str!("opencode-route.mjs")).ok()?;
        let config = serde_json::json!({"plugin": [url.as_str()]});
        fs::write(dir.path().join("tui.json"), config.to_string()).ok()?;
        Some(Self(dir))
    }

    pub(super) fn attach(&self, raw: &mut LocalShell) {
        let config = self.0.path().join("tui.json");
        raw.env.push((
            "OPENCODE_TUI_CONFIG".into(),
            config.to_string_lossy().into_owned(),
        ));
    }

    pub(super) async fn resumed(
        &self,
        context: &Arc<Prepared>,
        expected: &Turn,
        child: Arc<dyn HandoffChild>,
        reaped: watch::Receiver<bool>,
        events: &mut mpsc::Receiver<TerminalEvent>,
    ) -> bool {
        let check = tokio::time::timeout(Duration::from_secs(12), async {
            while !*reaped.borrow() {
                let Some(proof) = self.request("restore", Some(expected)).await else {
                    continue;
                };
                if proof.turn() != expected {
                    return false;
                }
                let context = Arc::clone(context);
                return tauri::async_runtime::spawn_blocking(move || {
                    let mut verified = false;
                    child.end_if(&mut |pid| {
                        verified = proof.held_by(pid, &context);
                        false // The kernel returns control to this verified PTY.
                    });
                    verified
                })
                .await
                .unwrap_or(false);
            }
            false
        });
        hold_startup_output(events, async { check.await.unwrap_or(false) }).await
    }

    pub(super) async fn probe(&self, hold: bool) -> Option<Probe> {
        self.request(if hold { "hold" } else { "peek" }, None).await
    }

    async fn request(&self, kind: &str, expected: Option<&Turn>) -> Option<Probe> {
        let nonce = format!("{:032x}", rand::random::<u128>());
        let files = Request {
            ask: self.0.path().join(format!("{kind}-{nonce}")),
            reply: self.0.path().join(format!("reply-{nonce}")),
        };
        let mut pending = tempfile::NamedTempFile::new_in(self.0.path()).ok()?;
        if let Some(turn) = expected {
            serde_json::to_writer(&mut pending, &turn.assistant).ok()?;
        }
        pending.persist_noclobber(&files.ask).ok()?;
        tokio::time::timeout(Duration::from_millis(900), async {
            loop {
                if let Some((receipt, source)) = read_receipt(&files.reply) {
                    return Probe {
                        _request: files,
                        receipt,
                        source,
                    };
                }
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
        })
        .await
        .ok()
    }
}

/// The TUI can block writing its first screen before its route verifier runs.
/// Keep those bytes private until the exact resumed conversation is confirmed.
pub(super) async fn hold_startup_output(
    events: &mut mpsc::Receiver<TerminalEvent>,
    verified: impl Future<Output = bool>,
) -> bool {
    const MAX_STARTUP_BYTES: usize = 256 * 1024;
    tokio::pin!(verified);
    let mut startup = Vec::new();
    loop {
        tokio::select! {
            biased;
            ok = &mut verified => {
                if !ok { return false; }
                break;
            }
            event = events.recv() => {
                let Some(TerminalEvent::Output(bytes)) = event else { return false; };
                if bytes.len() > MAX_STARTUP_BYTES - startup.len() { return false; }
                startup.extend_from_slice(&bytes);
            }
        }
    }
    if !startup.is_empty() {
        let (send, replay) = mpsc::channel(1);
        let mut live = std::mem::replace(events, replay);
        tokio::spawn(async move {
            if send.send(TerminalEvent::Output(startup)).await.is_err() {
                return;
            }
            while let Some(event) = live.recv().await {
                if send.send(event).await.is_err() {
                    break;
                }
            }
        });
    }
    true
}

struct Request {
    ask: PathBuf,
    reply: PathBuf,
}

impl Drop for Request {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.ask);
        let _ = fs::remove_file(&self.reply);
    }
}

fn read_receipt(path: &Path) -> Option<(Receipt, File)> {
    let file = File::options()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut data = Vec::new();
    (&file).take(8193).read_to_end(&mut data).ok()?;
    if data.len() > 8192 {
        return None;
    }
    let receipt: Receipt = serde_json::from_slice(&data).ok()?;
    (id(&receipt.turn.session, "ses_")
        && id(&receipt.turn.user, "msg_")
        && id(&receipt.turn.assistant, "msg_")
        && receipt.turn.user != receipt.turn.assistant)
        .then_some((receipt, file))
}

pub(super) struct Probe {
    _request: Request,
    receipt: Receipt,
    source: File,
}

impl Probe {
    pub(super) fn turn(&self) -> &Turn {
        &self.receipt.turn
    }

    pub(super) fn project(&self, context: &Prepared) -> bool {
        same(&context.project_directory, &self.receipt.directory)
    }

    // With the PTY suspended, the held descriptor pins the synchronous callback
    // that saw this route and both text hashes. A stale receipt cannot qualify.
    pub(super) fn held_by(&self, pid: u32, context: &Prepared) -> bool {
        let proc = PathBuf::from(format!("/proc/{pid}"));
        self.receipt.pid == pid
            && self.project(context)
            && same(&context.program_file, &proc.join("exe"))
            && same(&context.project_directory, &proc.join("cwd"))
            && same(&context.project_directory, &context.folder)
            && same(
                &self.source,
                &proc.join("fd").join(self.receipt.fd.to_string()),
            )
    }
}

fn same(held: &File, path: &Path) -> bool {
    held.metadata()
        .ok()
        .zip(fs::metadata(path).ok())
        .is_some_and(|(a, b)| a.dev() == b.dev() && a.ino() == b.ino())
}
