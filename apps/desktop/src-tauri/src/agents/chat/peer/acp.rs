// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! `OpenCode`'s Agent Client Protocol. Loading is read-only. Prompts are admitted
//! only after the original PTY has exited and the verified replay is displayed.
use std::collections::{HashMap, VecDeque};
use std::fmt::Write as _;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use std::time::Duration;

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use tokio::io::BufReader;
use tokio::process::ChildStdin;
use tokio::sync::{mpsc, watch};

use super::{ASSISTANT_LIMIT, Answer, MAX_REPLAY_FRAME, Peer, read, write};
use crate::agents::chat::delivery::Request;
use crate::agents::chat::{ChatEvent, ChatLine, EventKind, Prepared, opencode::Turn};

const WRONG: &str = "OpenCode could not confirm the same saved conversation and completed turn.";
const PROTOCOL: &str = "OpenCode returned an unsupported ACP response.";
const LOAD_LIMIT: usize = 16 * 1024 * 1024;

fn text_hash(text: &str) -> String {
    digest_hex(Sha256::new_with_prefix(text.as_bytes()))
}

fn digest_hex(hash: Sha256) -> String {
    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(hex, "{byte:02x}").expect("writing to a string");
    }
    hex
}

struct Wire {
    child: tokio::process::Child,
    input: ChildStdin,
    output: BufReader<tokio::process::ChildStdout>,
    frame: Vec<u8>,
}

impl Wire {
    async fn request(&mut self, id: u64, method: &str, params: Value) -> Result<(), &'static str> {
        write(
            &mut self.input,
            &json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )
        .await
        .map_err(|_| "OpenCode did not accept the ACP request.")
    }

    async fn prompt(
        &mut self,
        id: &mut u64,
        session: &str,
        folder: &std::path::Path,
        turn: &watch::Sender<Turn>,
        text: &str,
    ) -> Result<String, &'static str> {
        *id += 1;
        self.request(
            *id,
            "session/prompt",
            json!({"sessionId":session,"prompt":[{"type":"text","text":text}]}),
        )
        .await?;
        let mut responses = HashMap::<String, String>::new();
        let mut assistant_id = None;
        let reply = self
            .reply(*id, Some(session), |update| {
                if update["sessionUpdate"] == "agent_message_chunk"
                    && update["content"]["type"] == "text"
                {
                    let text = update["content"]["text"].as_str().ok_or(PROTOCOL)?;
                    let message_id = update["messageId"]
                        .as_str()
                        .filter(|id| crate::agents::chat::opencode::id(id, "msg_"))
                        .ok_or(WRONG)?;
                    let response = responses.entry(message_id.to_owned()).or_default();
                    if response.len().saturating_add(text.len()) > ASSISTANT_LIMIT {
                        return Err("OpenCode returned too much text.");
                    }
                    response.push_str(text);
                    assistant_id = Some(message_id.to_owned());
                }
                Ok(())
            })
            .await?;
        if reply["stopReason"] != "end_turn" {
            return Err(
                "OpenCode could not complete this turn. Check the raw CLI before retrying.",
            );
        }
        *id += 1;
        let saved = self.history(*id, session, folder).await?;
        let previous = turn.borrow().clone();
        let latest = saved.completed(session).ok_or(WRONG)?;
        let response = responses.remove(&latest.assistant).ok_or(WRONG)?;
        if latest.user == previous.user
            || latest.assistant == previous.assistant
            || assistant_id.as_deref() != Some(latest.assistant.as_str())
            || latest.user_hash != text_hash(text)
            || saved.text(&latest.assistant) != Some(response.as_str())
        {
            return Err("OpenCode did not confirm the submitted turn in its saved conversation.");
        }
        turn.send_replace(latest);
        Ok(response)
    }

    async fn history(
        &mut self,
        id: u64,
        session: &str,
        folder: &std::path::Path,
    ) -> Result<History, &'static str> {
        self.request(
            id,
            "session/load",
            json!({"sessionId":session,"cwd":folder,"mcpServers":[]}),
        )
        .await?;
        let mut history = History::default();
        self.reply(id, Some(session), |update| history.push(update))
            .await?;
        Ok(history)
    }

    async fn reply(
        &mut self,
        id: u64,
        session: Option<&str>,
        mut update: impl FnMut(&Value) -> Result<(), &'static str>,
    ) -> Result<Value, &'static str> {
        let mut total = 0;
        for _ in 0..8192 {
            let (msg, _) = read(&mut self.output, &mut self.frame, MAX_REPLAY_FRAME)
                .await
                .map_err(|_| "OpenCode ended the ACP connection or exceeded the output limit.")?;
            total += serde_json::to_vec(&msg).map_err(|_| PROTOCOL)?.len();
            if total > LOAD_LIMIT || msg["jsonrpc"] != "2.0" {
                return Err(PROTOCOL);
            }
            if let Some(method) = msg["method"].as_str() {
                let params = &msg["params"];
                if method == "session/update" {
                    // Advertised commands can arrive late from a previous load and contain no chat history.
                    if params["update"]["sessionUpdate"] == "available_commands_update" {
                        continue;
                    }
                    if session.is_none() || params["sessionId"].as_str() != session {
                        return Err(WRONG);
                    }
                    update(&params["update"])?;
                } else if let Some(request) = msg.get("id") {
                    // This client does not grant tool permissions or provide filesystem/terminal methods.
                    let response = if method == "session/request_permission"
                        && session.is_some()
                        && params["sessionId"].as_str() == session
                    {
                        json!({"jsonrpc":"2.0","id":request,"result":{"outcome":{"outcome":"cancelled"}}})
                    } else {
                        json!({"jsonrpc":"2.0","id":request,"error":{"code":-32601,"message":"Method unavailable"}})
                    };
                    write(&mut self.input, &response)
                        .await
                        .map_err(|_| PROTOCOL)?;
                }
            } else if msg["id"].as_u64() == Some(id) && msg.get("error").is_none() {
                return msg
                    .get("result")
                    .filter(|result| result.is_object())
                    .cloned()
                    .ok_or(PROTOCOL);
            } else {
                return Err("OpenCode did not confirm the requested operation.");
            }
        }
        Err(PROTOCOL)
    }
}

#[derive(Default)]
struct History {
    lines: VecDeque<(String, ChatLine)>,
    bytes: usize,
    last_user: Option<String>,
    user_hash: Sha256,
    user_bytes: usize,
    last_assistant: Option<String>,
}

impl History {
    fn text(&self, id: &str) -> Option<&str> {
        self.lines
            .iter()
            .find(|(key, _)| key == id)
            .map(|(_, line)| line.text.as_str())
    }

    fn completed(&self, session: &str) -> Option<Turn> {
        let user = self.last_user.as_ref()?;
        let assistant = self.last_assistant.as_ref()?;
        if !self.lines.iter().any(|(id, line)| line.user && id == user)
            || !self
                .lines
                .back()
                .is_some_and(|(id, line)| !line.user && id == assistant)
        {
            return None;
        }
        Some(Turn {
            session: session.to_owned(),
            user: user.clone(),
            assistant: assistant.clone(),
            user_hash: digest_hex(self.user_hash.clone()),
            assistant_hash: text_hash(self.text(assistant)?),
        })
    }

    fn push(&mut self, update: &Value) -> Result<(), &'static str> {
        let user = match update["sessionUpdate"].as_str() {
            Some("user_message_chunk") => true,
            Some("agent_message_chunk") => false,
            _ => return Ok(()),
        };
        let id = update["messageId"]
            .as_str()
            .filter(|id| crate::agents::chat::opencode::id(id, "msg_"))
            .ok_or(WRONG)?;
        if user {
            if self.last_user.as_deref() != Some(id) {
                self.last_user = Some(id.into());
                self.user_hash = Sha256::new();
                self.user_bytes = 0;
            }
            self.last_assistant = None;
        } else {
            self.last_assistant = Some(id.into());
        }
        if update["content"]["type"] != "text" {
            return Ok(());
        }
        let text = update["content"]["text"].as_str().ok_or(PROTOCOL)?;
        // Verify the whole reviewed batch even when the chat displays only its prefix.
        let text = if user {
            let display_left = ASSISTANT_LIMIT.saturating_sub(self.user_bytes);
            self.user_bytes = self.user_bytes.saturating_add(text.len());
            if self.user_bytes > super::super::MAX_INPUT_BYTES {
                return Err("An OpenCode message exceeds the chat input limit.");
            }
            self.user_hash.update(text.as_bytes());
            &text[..text.floor_char_boundary(display_left)]
        } else {
            text
        };
        if text.is_empty() {
            return Ok(());
        }
        if self
            .lines
            .back()
            .is_none_or(|(prev, line)| prev != id || line.user != user)
        {
            self.lines.push_back((
                id.to_owned(),
                ChatLine {
                    user,
                    text: String::new(),
                },
            ));
        }
        let line = &mut self.lines.back_mut().expect("current message").1.text;
        if line.len().saturating_add(text.len()) > ASSISTANT_LIMIT {
            return Err("An OpenCode message exceeds the chat display limit.");
        }
        line.push_str(text);
        self.bytes += text.len();
        while self.lines.len() > 200 || self.bytes > 256 * 1024 {
            if let Some((_, old)) = self.lines.pop_front() {
                self.bytes -= old.text.len();
            }
        }
        Ok(())
    }
}

pub(in crate::agents::chat) struct Loaded {
    wire: Wire,
    folder: std::path::PathBuf,
    pub(in crate::agents::chat) turn: watch::Sender<Turn>,
    pub(in crate::agents::chat) history: Vec<ChatLine>,
}

impl Loaded {
    pub(in crate::agents::chat) async fn load(
        context: &Prepared,
        turn: &Turn,
    ) -> Result<Self, &'static str> {
        let mut child = context
            .command()
            .arg("acp")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| "OpenCode ACP could not start.")?;
        let mut wire = Wire {
            input: child.stdin.take().expect("piped stdin"),
            output: BufReader::new(child.stdout.take().expect("piped stdout")),
            child,
            frame: Vec::new(),
        };
        let history = tokio::time::timeout(Duration::from_secs(15), async {
            wire.request(
                1,
                "initialize",
                json!({"protocolVersion":1,"clientCapabilities":{}}),
            )
            .await?;
            let init = wire.reply(1, None, |_| Ok(())).await?;
            if init["protocolVersion"] != 1
                || init["agentCapabilities"]["loadSession"] != true
                || init["agentInfo"]["name"] != "OpenCode"
            {
                return Err(PROTOCOL);
            }
            let history = wire.history(2, &turn.session, &context.folder).await?;
            if history.completed(&turn.session).as_ref() != Some(turn) {
                return Err(WRONG);
            }
            Ok(history.lines.into_iter().map(|(_, line)| line).collect())
        })
        .await
        .map_err(|_| "OpenCode timed out while verifying its saved conversation.")??;
        Ok(Self {
            wire,
            folder: context.folder.clone(),
            turn: watch::Sender::new(turn.clone()),
            history,
        })
    }

    pub(in crate::agents::chat) fn start(
        self,
        generation: String,
        mut retired: watch::Receiver<()>,
        events: impl Fn(ChatEvent) -> bool + Send + Sync + 'static,
    ) -> Peer {
        let Self {
            mut wire,
            folder,
            turn,
            ..
        } = self;
        let session = turn.borrow().session.clone();
        // Note batches are reserved in the note store. ACP keeps no delivery journal.
        let (input, mut requests) = mpsc::channel::<(String, Option<Request>, Answer)>(1);
        let (returning, mut raw_requested) = watch::channel(false);
        #[cfg(test)]
        let (_, awaiting_result) = watch::channel(false);
        let (stop, mut stopped) = watch::channel(false);
        let (receipt, reaped) = watch::channel(false);
        let busy = Arc::new(AtomicBool::new(false));
        let running = Arc::clone(&busy);
        tokio::spawn(async move {
            let emit = |kind, text| events(ChatEvent::new(&generation, kind, text));
            let serve = async {
                let mut id = 2;
                loop {
                    // A return to the CLI waits for the prompt in progress, then ends the peer.
                    if *raw_requested.borrow_and_update() {
                        return Ok(());
                    }
                    let (text, answer) = tokio::select! {
                        biased;
                        changed = raw_requested.changed() => {
                            if changed.is_err() {
                                return Ok(());
                            }
                            continue;
                        }
                        message = requests.recv() => match message { Some((text, _, answer)) => (text, answer), None => return Ok(()) },
                        _ = wire.child.wait() => return Err("OpenCode ended the chat."),
                    };
                    let prompt = wire.prompt(&mut id, &session, &folder, &turn, &text);
                    let result = tokio::time::timeout(Duration::from_secs(300), prompt)
                        .await
                        .unwrap_or(Err(
                            "OpenCode timed out. Check the raw CLI before retrying.",
                        ));
                    running.store(false, Ordering::Release);
                    match result {
                        Ok(text) => {
                            let _ = answer.send(Ok(None));
                            if !text.is_empty() && !emit(EventKind::Assistant, text) {
                                return Ok(());
                            }
                        }
                        Err(reason) => {
                            let _ = answer.send(Err(reason));
                            return Err(reason);
                        }
                    }
                }
            };
            let result = tokio::select! {
                biased;
                _ = stopped.changed() => Ok(()),
                _ = retired.changed() => Ok(()),
                result = serve => result,
            };
            let _ = wire.child.start_kill();
            let exited = wire.child.wait().await.is_ok();
            running.store(false, Ordering::Release);
            if let Err(reason) = result {
                emit(EventKind::Error, reason.into());
            }
            emit(EventKind::Closed, String::new());
            // A replacement can publish Restored on this same generation after stop returns.
            if exited {
                receipt.send_replace(true);
            }
        });
        Peer {
            input,
            returning,
            #[cfg(test)]
            awaiting_result,
            stop,
            reaped,
            busy: Some(busy),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn streamed_and_unconfirmed_opencode_deliveries_keep_their_ownership() {
        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path();
        let mut child = tokio::process::Command::new("python3")
            .args(["-u", "-c", include_str!("../tests/acp-delivery.py")])
            .current_dir(folder)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let previous = Turn {
            session: "ses_fixture".into(),
            user: "msg_previous".into(),
            assistant: "msg_previousAnswer".into(),
            user_hash: text_hash("Previous question"),
            assistant_hash: text_hash("Previous answer"),
        };
        let loaded = Loaded {
            wire: Wire {
                input: child.stdin.take().unwrap(),
                output: BufReader::new(child.stdout.take().unwrap()),
                child,
                frame: Vec::new(),
            },
            folder: folder.into(),
            turn: watch::Sender::new(previous.clone()),
            history: Vec::new(),
        };
        let completed = loaded.turn.subscribe();
        let (_owner, retired) = watch::channel(());
        let (events, mut displayed) = mpsc::unbounded_channel();
        let peer = loaded.start("gen".into(), retired, move |event| {
            events.send(event).is_ok()
        });
        let wait = async |name: &str| {
            tokio::time::timeout(Duration::from_secs(30), async {
                while !folder.join(name).exists() {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("ACP fixture did not reach {name}"));
        };
        // A real ACP peer has completed initialization before it receives a large prompt.
        wait("ready").await;
        let reviewed = format!("{}📝tail", "a".repeat(256 * 1024));
        let mut receipt = peer.send(reviewed.clone(), None).unwrap();
        for (arrived, release) in [("streamed", "finish"), ("loading", "saved")] {
            wait(arrived).await;
            assert!(peer.busy());
            assert!(peer.send("Duplicate".into(), None).is_err());
            assert_eq!(*completed.borrow(), previous);
            assert!(matches!(
                receipt.try_recv(),
                Err(tokio::sync::oneshot::error::TryRecvError::Empty)
            ));
            std::fs::write(folder.join(release), []).unwrap();
        }
        tokio::time::timeout(Duration::from_secs(5), receipt)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(!peer.busy());
        assert_eq!(completed.borrow().user_hash, text_hash(&reviewed));
        assert_eq!(completed.borrow().assistant_hash, text_hash("Part two"));
        let reply = tokio::time::timeout(Duration::from_secs(5), displayed.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(reply.kind, EventKind::Assistant));
        assert_eq!(reply.text, "Part two");
        let lost = peer.send("Unconfirmed note".into(), None).unwrap();
        let response = tokio::time::timeout(Duration::from_secs(5), lost)
            .await
            .unwrap()
            .unwrap();
        assert!(response.is_err());
        assert_eq!(
            std::fs::read_to_string(folder.join("accepted")).unwrap(),
            format!("{reviewed}\nUnconfirmed note\n")
        );
    }

    #[test]
    fn a_saved_replay_has_to_match_both_live_message_ids_and_texts() {
        let mut history = History::default();
        for (kind, id, text) in [
            ("user_message_chunk", "msg_21", "Question 2"),
            ("agent_message_chunk", "msg_22", "Saved reply 2"),
        ] {
            history
                .push(&json!({
                    "sessionUpdate": kind, "messageId": id, "content":{"type":"text","text":text}
                }))
                .unwrap();
        }
        let turn = Turn {
            session: "ses_02".into(),
            user: "msg_21".into(),
            assistant: "msg_22".into(),
            user_hash: "6f6cb2379d5b20df39599b65ae7501a6f4c565e7913217e30b492f871872eabd".into(),
            assistant_hash: "eb573ef88f8b9c4ee846d1f210c0b82efd1b79f8ca21fa0be4833e13210c8e49"
                .into(),
        };
        assert_eq!(history.completed("ses_02").as_ref(), Some(&turn));
        assert_ne!(history.completed("ses_other").as_ref(), Some(&turn));
        history
            .push(
                &json!({"sessionUpdate":"agent_message_chunk","messageId":"msg_22",
            "content":{"type":"text","text":" edited"}}),
            )
            .unwrap();
        assert_ne!(history.completed("ses_02").as_ref(), Some(&turn));
        history
            .push(
                &json!({"sessionUpdate":"user_message_chunk","messageId":"msg_23",
            "content":{"type":"text","text":"pending"}}),
            )
            .unwrap();
        assert!(history.completed("ses_02").is_none());
    }
}
