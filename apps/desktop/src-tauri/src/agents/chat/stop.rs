// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One private, launch-scoped receiver for the CLI's documented Stop hook.
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::MetadataExt as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt as _, AsyncReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{UnixListener, UnixStream};

#[derive(Clone)]
pub(super) struct Receipt {
    pub ancestors: Vec<(u32, String)>,
    pub conversation: String,
    pub prompt: String,
    pub cwd: PathBuf,
    pub transcript: PathBuf,
    pub assistant: [u8; 32],
}

pub(super) struct Stop {
    _dir: tempfile::TempDir,
    task: tokio::task::JoinHandle<()>,
    receipt: Arc<Mutex<Receipts>>,
}

#[derive(Default)]
struct Receipts {
    handoff: Vec<Receipt>,
    latest: Option<Receipt>,
    // A replay may arrive during any later submission on this socket.
    seen: HashMap<String, [u8; 32]>,
}

impl Receipts {
    fn record(&mut self, mut value: Receipt, expected: &str, input: &tauminus_app::ChatInput) {
        if value.conversation != expected {
            input.invalidate_raw_turn();
        }
        if self.handoff.len() <= tauminus_app::CHAT_TURN_LIMIT {
            if let Some(recorded) = self.handoff.iter_mut().find(|r| r.prompt == value.prompt) {
                // A replay can narrow the evidence for its prompt, but cannot add a turn.
                let matches = recorded.conversation == value.conversation
                    && recorded.cwd == value.cwd
                    && recorded.transcript == value.transcript
                    && recorded.assistant == value.assistant;
                recorded
                    .ancestors
                    .retain(|owner| matches && value.ancestors.contains(owner));
            } else {
                self.handoff.push(value.clone());
            }
        }
        if let Some(previous) = &self.latest {
            if previous.cwd != value.cwd || previous.transcript != value.transcript {
                input.invalidate_raw_turn();
            }
            // An inspection of the live CLI must authenticate every contributing
            // callback, including an earlier Stop received during an overlap.
            value
                .ancestors
                .retain(|owner| previous.ancestors.contains(owner));
        }
        if let Some(assistant) = self.seen.get(&value.prompt) {
            if assistant != &value.assistant {
                input.invalidate_raw_turn();
            }
            self.latest = Some(value);
            input.replay_stop();
            return;
        }
        // Refuse further evidence if this launch exhausts its replay ledger.
        if self.seen.len() >= 65_536 {
            input.invalidate_raw_turn();
            return;
        }
        self.seen.insert(value.prompt.clone(), value.assistant);
        self.latest = Some(value);
        input.acknowledge();
    }
}

impl Drop for Stop {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(super) fn process(pid: u32) -> Option<(u32, String)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<_> = stat.rsplit_once(')')?.1.split_ascii_whitespace().collect();
    Some((fields.get(1)?.parse().ok()?, fields.get(19)?.to_string()))
}

impl Stop {
    pub(super) fn install(
        raw: &mut tauminus_domain::LocalShell,
        input: Arc<tauminus_app::ChatInput>,
        conversation: String,
    ) -> Option<Self> {
        let curl = File::open("/usr/bin/curl").ok()?;
        let dir = tempfile::Builder::new()
            .prefix("tauminus-chat-")
            .tempdir_in("/tmp")
            .ok()?;
        let socket = dir.path().join("stop.sock");
        let listener = UnixListener::bind(&socket).ok()?;
        // Fixed system helper, no shell expansion of user data or URLs. All
        // event bytes go to the private Unix socket. No model request is made.
        let command = format!(
            "exec /usr/bin/curl -q --silent --max-time 2 --noproxy '*' --unix-socket '{}' --data-binary @- http://localhost/stop",
            socket.display()
        );
        let options = serde_json::json!({"hooks":{"Stop":[{"hooks":[{"type":"command","command":command,"timeout":3}]}]}});
        raw.args
            .extend(["--settings".to_owned(), options.to_string()]);
        let receipt = Arc::new(Mutex::new(Receipts::default()));
        let store = Arc::clone(&receipt);
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                if let Ok(Some(value)) =
                    tokio::time::timeout(Duration::from_secs(2), receive(&mut stream, &curl)).await
                {
                    let mut stored = store.lock().unwrap_or_else(PoisonError::into_inner);
                    stored.record(value, &conversation, &input);
                } else {
                    input.invalidate_raw_turn();
                }
                let _ = stream
                    .write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n")
                    .await;
            }
        });
        Some(Self {
            _dir: dir,
            task,
            receipt,
        })
    }

    pub(super) fn raw_turn(
        &self,
        input: &tauminus_app::ChatInput,
        verify: impl FnOnce(&Receipt) -> bool,
    ) -> Option<u64> {
        let stored = self.receipt.lock().unwrap_or_else(PoisonError::into_inner);
        let epoch = input.raw_turn()?;
        match &stored.latest {
            None if epoch == 0 => Some(epoch),
            Some(receipt) if verify(receipt) => Some(epoch),
            _ => None,
        }
    }

    pub(super) fn receipts(&self) -> Vec<Receipt> {
        self.receipt
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .handoff
            .clone()
    }
}

#[derive(Deserialize)]
struct Event {
    hook_event_name: String,
    session_id: String,
    prompt_id: String,
    cwd: PathBuf,
    transcript_path: PathBuf,
    last_assistant_message: String,
}

async fn receive(stream: &mut UnixStream, curl: &File) -> Option<Receipt> {
    let pid = u32::try_from(stream.peer_cred().ok()?.pid()?).ok()?;
    let actual = std::fs::metadata(format!("/proc/{pid}/exe")).ok()?;
    let executable = curl.metadata().ok()?;
    if (actual.dev(), actual.ino()) != (executable.dev(), executable.ino()) {
        return None;
    }
    let mut ancestors = Vec::new();
    let mut current = pid;
    // The CLI launches the hook directly or via its command shell.
    for _ in 0..4 {
        let (parent, ticks) = process(current)?;
        ancestors.push((current, ticks));
        if parent <= 1 {
            break;
        }
        current = parent;
    }
    let mut io = BufReader::new(stream.take(140 * 1024));
    let mut head = String::new();
    let mut content = None;
    for index in 0..24 {
        head.clear();
        if (&mut io).take(2049).read_line(&mut head).await.ok()? == 0 || head.len() > 2048 {
            return None;
        }
        if index == 0 && head != "POST /stop HTTP/1.1\r\n" {
            return None;
        }
        if head == "\r\n" {
            break;
        }
        if let Some((key, val)) = head.split_once(':')
            && key.eq_ignore_ascii_case("Content-Length")
        {
            if content.is_some() {
                return None;
            }
            content = Some(val.trim().parse::<usize>().ok()?);
        }
    }
    let length = content?;
    if head != "\r\n" || length > 128 * 1024 {
        return None;
    }
    let mut bytes = vec![0; length];
    io.read_exact(&mut bytes).await.ok()?;
    let e: Event = serde_json::from_slice(&bytes).ok()?;
    if e.hook_event_name != "Stop"
        || !tauminus_agents::launch::is_conversation_uuid(&e.session_id)
        || !tauminus_agents::launch::is_conversation_uuid(&e.prompt_id)
        || e.last_assistant_message.is_empty()
    {
        return None;
    }
    Some(Receipt {
        ancestors,
        conversation: e.session_id,
        prompt: e.prompt_id,
        cwd: e.cwd,
        transcript: e.transcript_path,
        assistant: Sha256::digest(e.last_assistant_message.as_bytes()).into(),
    })
}
