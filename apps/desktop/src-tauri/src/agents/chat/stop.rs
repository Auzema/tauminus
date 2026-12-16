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

// A start report whose content could not be read in time is still a start.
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
    // Prompts the CLI reported starting, and the latest of them while it
    // runs. Only its own Stop or a later start ends an identified turn.
    started: HashSet<String>,
    current: Option<String>,
}

impl Receipts {
    fn start(&mut self, value: Option<Start>, expected: &str, input: &tauminus_app::ChatInput) {
        let Some(value) = value else {
            // An unread start is the latest start. Only a Stop for a prompt
            // the CLI never identified can end it.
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
        // The CLI runs one turn at a time. A Stop ends the latest turn only
        // when it names that turn's prompt, or when neither that turn nor
        // this Stop's prompt was identified. Otherwise it ends an earlier
        // turn, whose Stop arrived after a later start.
        let latest = match &self.current {
            Some(current) => current == &value.prompt,
            None => !self.started.contains(&value.prompt),
        };
        self.latest = Some(value);
        if latest {
            self.current = None;
            input.acknowledge();
        } else {
            input.acknowledge_earlier();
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

const BODY_LIMIT: usize = 128 * 1024;

// Copies a JSON document, leaving out the content of every string longer than
// `LONG` bytes. The document stays valid, at most `BODY_LIMIT` bytes.
#[derive(Default)]
struct ShortStrings {
    json: Vec<u8>,
    // Where the open string's content starts, and whether it is left out.
    string: Option<(usize, bool)>,
    escaped: bool,
}

impl ShortStrings {
    const LONG: usize = 8 * 1024;

    fn push(&mut self, bytes: &[u8]) -> Option<()> {
        for &byte in bytes {
            let Some((start, left_out)) = &mut self.string else {
                if byte == b'"' {
                    self.string = Some((self.json.len() + 1, false));
                }
                self.json.push(byte);
                continue;
            };
            let closes = !self.escaped && byte == b'"';
            self.escaped = !self.escaped && byte == b'\\';
            if closes {
                self.string = None;
                self.json.push(byte);
            } else if !*left_out {
                self.json.push(byte);
                if self.json.len() - *start > Self::LONG {
                    self.json.truncate(*start);
                    *left_out = true;
                }
            }
            if self.json.len() > BODY_LIMIT {
                return None;
            }
        }
        (self.json.len() <= BODY_LIMIT).then_some(())
    }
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
    let bytes = if *start {
        // The prompt can be any size. Its start needs only the short fields.
        let mut body = (&mut io).take(u64::try_from(length).ok()?);
        let mut short = ShortStrings::default();
        let mut chunk = vec![0; 16 * 1024];
        let mut read = 0;
        while read < length {
            let count = body.read(&mut chunk).await.ok()?;
            if count == 0 {
                return None;
            }
            short.push(&chunk[..count])?;
            read += count;
        }
        short.json
    } else {
        if length > BODY_LIMIT {
            return None;
        }
        let mut bytes = vec![0; length];
        io.read_exact(&mut bytes).await.ok()?;
        bytes
    };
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
        // Either start may have no prompt id. The later one may also be
        // unread. Two starts without ids cannot be told apart.
        let later = || [Some(start(Some(SECOND))), Some(start(None)), None];
        for first in [Some(FIRST), None] {
            for (index, later) in later().into_iter().enumerate() {
                if first.is_none() && index > 0 {
                    continue;
                }
                let input = tauminus_app::ChatInput::default();
                let mut receipts = Receipts::default();
                receipts.start(Some(start(first)), CONVERSATION, &input);
                receipts.start(later, CONVERSATION, &input);
                receipts.record(stop(FIRST), CONVERSATION, &input);
                assert!(input.raw_turn().is_none(), "{first:?} {index}");
                // A replayed start for the first prompt reports no new turn.
                if first.is_some() {
                    receipts.start(Some(start(first)), CONVERSATION, &input);
                }
                receipts.record(stop(SECOND), CONVERSATION, &input);
                assert!(input.raw_turn().is_some(), "{first:?} {index}");
            }
        }
    }

    #[test]
    fn a_late_stop_for_an_unread_prompt_never_ends_an_identified_turn() {
        let input = tauminus_app::ChatInput::default();
        let mut receipts = Receipts::default();
        receipts.start(None, CONVERSATION, &input);
        receipts.start(Some(start(Some(SECOND))), CONVERSATION, &input);
        receipts.record(stop(FIRST), CONVERSATION, &input);
        assert!(input.raw_turn().is_none());
        receipts.record(stop(SECOND), CONVERSATION, &input);
        assert!(input.raw_turn().is_some());
    }

    #[test]
    fn a_long_prompt_keeps_the_start_fields() {
        let prompt = format!("{}\\\"{}", "x".repeat(200_000), "\\u00e9".repeat(5_000));
        let event = serde_json::json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": CONVERSATION,
            "prompt_id": FIRST,
            "cwd": "/project",
            "transcript_path": "/transcript.jsonl",
            "prompt": prompt,
        })
        .to_string();
        let mut short = ShortStrings::default();
        for chunk in event.as_bytes().chunks(4093) {
            short.push(chunk).unwrap();
        }
        assert!(short.json.len() < 1024);
        let event: Event = serde_json::from_slice(&short.json).unwrap();
        assert_eq!(event.prompt_id.as_deref(), Some(FIRST));
        assert_eq!(event.cwd, PathBuf::from("/project"));
        // Too many short strings still exceed the limit.
        let many = serde_json::to_string(&vec!["y".repeat(1024); 256]).unwrap();
        assert!(ShortStrings::default().push(many.as_bytes()).is_none());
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
