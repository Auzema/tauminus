// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One private, launch-scoped receiver for the CLI's documented `Stop` and
//! `UserPromptSubmit` hooks.
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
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

// A UserPromptSubmit report: the CLI starts a turn for a submitted prompt.
struct Start {
    conversation: String,
    prompt: Option<String>,
    cwd: PathBuf,
    transcript: PathBuf,
}

// A start report whose content was too large or late to read is still a start.
enum Hook {
    Start(Option<Start>),
    Stop(Receipt),
}

#[derive(Default)]
struct Receipts {
    handoff: Vec<Receipt>,
    latest: Option<Receipt>,
    // A replay may arrive during any later submission on this socket.
    seen: HashMap<String, [u8; 32]>,
    // Prompts the CLI reported starting, and the latest of them.
    started: HashSet<String>,
    current: Option<String>,
}

impl Receipts {
    fn start(&mut self, value: Option<Start>, expected: &str, input: &tauminus_app::ChatInput) {
        let Some(value) = value else {
            // An unread start is the latest start: a Stop for any earlier
            // prompt cannot end it.
            self.current = None;
            input.prompt_started();
            return;
        };
        if value.conversation != expected
            || self.latest.as_ref().is_some_and(|previous| {
                previous.cwd != value.cwd || previous.transcript != value.transcript
            })
        {
            input.invalidate_raw_turn();
        }
        if let Some(prompt) = &value.prompt {
            // A replayed start reports no new turn.
            if self.started.contains(prompt) {
                return;
            }
            if self.started.len() >= 65_536 {
                input.invalidate_raw_turn();
                return;
            }
            self.started.insert(prompt.clone());
        }
        self.current = value.prompt;
        input.prompt_started();
    }

    fn record(&mut self, mut value: Receipt, expected: &str, input: &tauminus_app::ChatInput) {
        if value.conversation != expected {
            input.invalidate_raw_turn();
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
            // A replay contributes provenance, but no extra submitted prompt.
            if let Some(original) = self.handoff.iter_mut().find(|r| r.prompt == value.prompt) {
                original
                    .ancestors
                    .retain(|owner| value.ancestors.contains(owner));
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
        if self.handoff.len() <= tauminus_app::CHAT_TURN_LIMIT {
            self.handoff.push(value.clone());
        }
        // The CLI runs one turn at a time. A Stop for a prompt that started
        // before the latest start ends that earlier turn only.
        let earlier =
            self.started.contains(&value.prompt) && self.current.as_ref() != Some(&value.prompt);
        self.latest = Some(value);
        if earlier {
            input.acknowledge_earlier();
        } else {
            input.acknowledge();
        }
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
        let hook = |path: &str| {
            let command = format!(
                "exec /usr/bin/curl -q --silent --max-time 2 --noproxy '*' --unix-socket '{}' --data-binary @- http://localhost/{path}",
                socket.display()
            );
            serde_json::json!([{"hooks":[{"type":"command","command":command,"timeout":3}]}])
        };
        // The receiver answers 204 with no body, so the hook adds no context
        // to a submitted prompt.
        let options =
            serde_json::json!({"hooks":{"Stop":hook("stop"),"UserPromptSubmit":hook("start")}});
        raw.args
            .extend(["--settings".to_owned(), options.to_string()]);
        let receipt = Arc::new(Mutex::new(Receipts::default()));
        let store = Arc::clone(&receipt);
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut start = false;
                let received = tokio::time::timeout(
                    Duration::from_secs(2),
                    receive(&mut stream, &curl, &mut start),
                )
                .await;
                {
                    let mut stored = store.lock().unwrap_or_else(PoisonError::into_inner);
                    match received {
                        Ok(Some(Hook::Start(value))) => stored.start(value, &conversation, &input),
                        Ok(Some(Hook::Stop(stop))) => stored.record(stop, &conversation, &input),
                        // The CLI's own start report: notes wait for the next Stop.
                        _ if start => stored.start(None, &conversation, &input),
                        _ => input.invalidate_raw_turn(),
                    }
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
    prompt_id: Option<String>,
    cwd: PathBuf,
    transcript_path: PathBuf,
    last_assistant_message: Option<String>,
}

// Sets `start` once an authenticated helper has begun a start report.
async fn receive(stream: &mut UnixStream, curl: &File, start: &mut bool) -> Option<Hook> {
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
    let mut io = BufReader::new(stream);
    let mut head = String::new();
    let mut content = None;
    for index in 0..24 {
        head.clear();
        if (&mut io).take(2049).read_line(&mut head).await.ok()? == 0 || head.len() > 2048 {
            return None;
        }
        if index == 0 {
            match head.as_str() {
                "POST /stop HTTP/1.1\r\n" => {}
                "POST /start HTTP/1.1\r\n" => *start = true,
                _ => return None,
            }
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
    if head != "\r\n" {
        return None;
    }
    if length > 128 * 1024 {
        // A long prompt is only drained: its start needs no content.
        if !*start {
            return None;
        }
        let mut body = (&mut io).take(u64::try_from(length).ok()?);
        tokio::io::copy(&mut body, &mut tokio::io::sink())
            .await
            .ok()?;
        return Some(Hook::Start(None));
    }
    let mut bytes = vec![0; length];
    io.read_exact(&mut bytes).await.ok()?;
    let e: Event = serde_json::from_slice(&bytes).ok()?;
    if !tauminus_agents::launch::is_conversation_uuid(&e.session_id)
        || (e.hook_event_name == "Stop") == *start
    {
        return None;
    }
    let prompt = e
        .prompt_id
        .filter(|id| tauminus_agents::launch::is_conversation_uuid(id));
    match e.hook_event_name.as_str() {
        "UserPromptSubmit" => Some(Hook::Start(Some(Start {
            conversation: e.session_id,
            prompt,
            cwd: e.cwd,
            transcript: e.transcript_path,
        }))),
        "Stop" => {
            let assistant = e.last_assistant_message.filter(|m| !m.is_empty())?;
            Some(Hook::Stop(Receipt {
                ancestors,
                conversation: e.session_id,
                prompt: prompt?,
                cwd: e.cwd,
                transcript: e.transcript_path,
                assistant: Sha256::digest(assistant.as_bytes()).into(),
            }))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONVERSATION: &str = "4f8a2b8e-58c1-4b5e-9d55-2f6b8a1c0d11";
    const FIRST: &str = "0b6f7f0e-3a9c-4c4e-8f1d-6a2d5e7c9b10";
    const SECOND: &str = "7c1e9a54-2d3b-4f6a-9e8c-1b5d0a3f6e22";

    fn start(prompt: Option<&str>) -> Start {
        Start {
            conversation: CONVERSATION.into(),
            prompt: prompt.map(Into::into),
            cwd: "/project".into(),
            transcript: "/transcript.jsonl".into(),
        }
    }

    fn stop(prompt: &str) -> Receipt {
        Receipt {
            ancestors: Vec::new(),
            conversation: CONVERSATION.into(),
            prompt: prompt.into(),
            cwd: "/project".into(),
            transcript: "/transcript.jsonl".into(),
            assistant: [1; 32],
        }
    }

    #[test]
    fn a_late_stop_never_ends_a_later_turn() {
        // The later start is read, has no prompt id, or could not be read.
        for later in [Some(start(Some(SECOND))), Some(start(None)), None] {
            let input = tauminus_app::ChatInput::default();
            let mut receipts = Receipts::default();
            receipts.start(Some(start(Some(FIRST))), CONVERSATION, &input);
            receipts.start(later, CONVERSATION, &input);
            receipts.record(stop(FIRST), CONVERSATION, &input);
            assert!(input.raw_turn().is_none());
            // A replayed start for the first prompt reports no new turn.
            receipts.start(Some(start(Some(FIRST))), CONVERSATION, &input);
            receipts.record(stop(SECOND), CONVERSATION, &input);
            assert!(input.raw_turn().is_some());
        }
    }

    #[test]
    fn a_start_from_another_conversation_invalidates() {
        let input = tauminus_app::ChatInput::default();
        let mut receipts = Receipts::default();
        receipts.start(Some(start(Some(FIRST))), FIRST, &input);
        receipts.record(stop(FIRST), CONVERSATION, &input);
        assert!(input.raw_turn().is_none());
    }
}
