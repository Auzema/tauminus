// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! One Claude SDK process. Only assistant text from its resumed session reaches the view.
use std::process::Stdio;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

#[cfg(target_os = "linux")]
pub(super) mod acp;

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::process::ChildStdin;
use tokio::sync::{mpsc, oneshot, watch};

use super::{ChatEvent, Prepared};

const LINE_LIMIT: usize = 512 * 1024;
const ASSISTANT_LIMIT: usize = 64 * 1024;
const MAX_REPLAY_FRAME: usize = 4 * 1024 * 1024;

pub(super) fn valid_input(text: &str) -> bool {
    !text.trim().is_empty()
        && text.len() <= super::MAX_INPUT_BYTES
        && serde_json::to_string(text).is_ok_and(|encoded| encoded.len() <= MAX_REPLAY_FRAME - 4096)
}
const END_OF_STREAM: &str = "Claude Code ended the chat.";
const IO_WAIT: Duration = Duration::from_secs(5);
type Answer = oneshot::Sender<Result<super::delivery::Receipt, &'static str>>;
struct Pending {
    id: String,
    text: String,
    displayed: usize,
    emissions: usize,
    answer: Option<Answer>,
}

impl Pending {
    fn matches_replay(&self, msg: &Value, conversation: &str) -> bool {
        msg["type"] == "user"
            && msg["isReplay"] == true
            && msg["session_id"] == conversation
            && msg["uuid"] == self.id
            && msg["message"]["role"] == "user"
            && msg["message"]["content"] == self.text
    }

    fn permits_large_frame(&self, msg: &Value, conversation: &str) -> bool {
        self.answer.is_some() && self.matches_replay(msg, conversation)
    }

    fn assistant_text(&mut self, content: &Value) -> Result<Option<String>, &'static str> {
        let blocks = content.as_array().ok_or("Invalid Claude Code message.")?;
        let mut frame = String::new();
        for block in blocks {
            if block["type"] == "text"
                && let Some(text) = block["text"].as_str()
            {
                self.displayed = self.displayed.saturating_add(text.len());
                if self.displayed > ASSISTANT_LIMIT {
                    return Err("Claude Code returned too much text.");
                }
                frame.push_str(text);
            }
        }
        if frame.is_empty() {
            return Ok(None);
        }
        self.emissions += 1;
        if self.emissions > 128 {
            return Err("Claude Code returned too many messages for one turn.");
        }
        Ok(Some(frame))
    }
}

pub(super) fn batch_id(
    project: &tauminus_domain::ProjectId,
    conversation: &str,
    versions: &mut [crate::diff_notes::DiffNoteVersionSpec],
) -> Result<String, crate::ipc::CommandError> {
    use sha2::{Digest, Sha256};
    let invalid = || {
        crate::ipc::CommandError::new(
            crate::ipc::ErrorCode::InvalidArgument,
            "Invalid diff-note versions.",
        )
    };
    if versions.is_empty() || versions.len() > tauminus_domain::diff_notes::MAX_NOTES_PER_PROJECT {
        return Err(invalid());
    }
    versions.sort_unstable_by(|a, b| a.id.cmp(&b.id));
    if versions.windows(2).any(|w| w[0].id == w[1].id) {
        return Err(invalid());
    }
    let mut hash = Sha256::new();
    hash.update(b"tauminus:claude:diff-notes:v1\0");
    for field in [project.as_str(), conversation] {
        hash.update((field.len() as u64).to_be_bytes());
        hash.update(field.as_bytes());
    }
    for version in versions {
        if tauminus_app::state::check_key("diff note id", &version.id).is_err()
            || version.revision == 0
        {
            return Err(invalid());
        }
        hash.update((version.id.len() as u64).to_be_bytes());
        hash.update(version.id.as_bytes());
        hash.update(version.revision.to_be_bytes());
    }
    let digest = hash.finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    Ok(uuid(bytes, 8))
}

fn uuid(mut bytes: [u8; 16], version: u8) -> String {
    bytes[6] = bytes[6] & 0x0f | (version << 4);
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let n = u128::from_be_bytes(bytes);
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        n >> 96,
        n >> 80 & 0xffff,
        n >> 64 & 0xffff,
        n >> 48 & 0xffff,
        n & 0xffff_ffff_ffff
    )
}

enum Submission {
    Write {
        id: String,
        text: String,
        lease: Option<super::delivery::Lease>,
    },
    Confirmed(super::delivery::Receipt),
}

impl Submission {
    async fn prepare(
        context: &std::sync::Arc<Prepared>,
        conversation: &str,
        batch: Option<super::delivery::Request>,
        text: String,
        sdk_writer: Option<super::delivery::Writer>,
    ) -> Result<Self, &'static str> {
        let Some(request) = batch else {
            return Ok(Self::Write {
                id: uuid(rand::random(), 4),
                text,
                lease: None,
            });
        };
        let target = std::sync::Arc::clone(context);
        let session = conversation.to_owned();
        tokio::task::spawn_blocking(move || {
            match super::delivery::reconcile(&target, &session, request, sdk_writer)? {
                super::delivery::Decision::Confirmed(receipt) => Ok(Self::Confirmed(receipt)),
                super::delivery::Decision::Write(id, lease) => Ok(Self::Write {
                    id,
                    text,
                    lease: Some(lease),
                }),
            }
        })
        .await
        .map_err(|_| "The saved conversation could not be checked.")?
    }
}

pub(super) struct Peer {
    input: mpsc::Sender<(String, Option<super::delivery::Request>, Answer)>,
    returning: watch::Sender<bool>,
    #[cfg(all(test, target_os = "linux"))]
    awaiting_result: watch::Receiver<bool>,
    stop: watch::Sender<bool>,
    reaped: watch::Receiver<bool>,
    /// An ACP prompt refuses another prompt until its reply completes.
    /// A Claude Code prompt queues behind the current turn.
    busy: Option<Arc<AtomicBool>>,
}

impl Peer {
    pub(super) fn start(
        context: std::sync::Arc<Prepared>,
        conversation: &str,
        generation: String,
        mut retired: watch::Receiver<()>,
        events: impl Fn(ChatEvent) -> bool + Send + Sync + 'static,
    ) -> Result<Self, &'static str> {
        let mut child = spawn_sdk(&context, conversation)?;
        let sdk_writer = super::delivery::capture_writer(child.id());
        let mut stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let conversation = conversation.to_owned();
        let (input, mut receiver) =
            mpsc::channel::<(String, Option<super::delivery::Request>, Answer)>(1);
        let (returning, mut raw_requested) = watch::channel(false);
        #[cfg(all(test, target_os = "linux"))]
        let (waiting, awaiting_result) = watch::channel(false);
        let (stop, mut stopped) = watch::channel(false);
        let (receipt, reaped) = watch::channel(false);
        tokio::spawn(async move {
            let emit = |kind, text| events(ChatEvent::new(&generation, kind, text));
            let mut output = BufReader::new(stdout);
            let mut frame = Vec::new();
            let mut batch_lease = None;
            let run = async {
                initialize(&mut stdin, &mut output, &conversation, &generation).await?;
                let mut pending: Option<Pending> = None;
                let deadline = tokio::time::sleep(Duration::ZERO);
                tokio::pin!(deadline);
                loop {
                    let returning = *raw_requested.borrow_and_update();
                    if returning && pending.is_none() {
                        return Ok(());
                    }
                    #[cfg(all(test, target_os = "linux"))]
                    if returning {
                        waiting.send_replace(true);
                    }
                    tokio::select! {
                        biased;
                        _ = raw_requested.changed(), if !returning => {},
                        message = receiver.recv(), if pending.is_none() => {
                            let Some((text, batch, answer)) = message else { return Ok(()) };
                            let (id,text,lease) = match Submission::prepare(&context, &conversation, batch, text, sdk_writer.clone()).await {
                                Ok(Submission::Write { id,text,lease }) => (id,text,lease),
                                Ok(Submission::Confirmed(receipt)) => {
                                    let _ = answer.send(Ok(receipt));
                                    continue;
                                }
                                Err(reason) => {
                                    let _ = answer.send(Err(reason));
                                    continue;
                                }
                            };
                            if *raw_requested.borrow() { return Ok(()); }
                            batch_lease = lease;
                            let message = json!({"type":"user","uuid":id,"session_id":conversation,"parent_tool_use_id":null,"message":{"role":"user","content":text}});
                            write(&mut stdin, &message).await?;
                            pending = Some(Pending { id, text, answer: Some(answer), displayed: 0, emissions: 0 });
                            deadline.as_mut().reset(tokio::time::Instant::now() + Duration::from_secs(300));
                        }
                        () = &mut deadline, if pending.is_some() => return Err("Claude Code did not finish the turn before the deadline."),
                        msg = read(&mut output, &mut frame, if pending.as_ref().is_some_and(|turn| turn.answer.is_some()) { MAX_REPLAY_FRAME } else { LINE_LIMIT }) => {
                            if matches!(msg, Err(END_OF_STREAM)) && pending.is_none() && frame.is_empty() { return Ok(()); }
                            let (msg, large) = msg?;
                            if large && !pending.as_ref().is_some_and(|p|p.permits_large_frame(&msg,&conversation)) {
                                return Err("The chat output exceeded its size limit.");
                            }
                            if !dispatch(&msg, &conversation, &mut pending, &emit)? {
                                return Ok(());
                            }
                            if pending.is_none() { drop(batch_lease.take()); }
                        }
                    }
                }
            };
            let result: Result<(), &'static str> = tokio::select! {
                biased;
                _ = stopped.changed() => Ok(()),
                _ = retired.changed() => Ok(()),
                result = run => result,
            };
            drop(stdin);
            let _ = child.start_kill();
            let exited = child.wait().await.is_ok();
            drop(batch_lease);
            if let Err(reason) = result {
                emit(super::EventKind::Error, reason.to_owned());
            }
            emit(super::EventKind::Closed, String::new());
            if exited {
                receipt.send_replace(true);
            }
        });
        Ok(Self {
            input,
            returning,
            #[cfg(all(test, target_os = "linux"))]
            awaiting_result,
            stop,
            reaped,
            busy: None,
        })
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn busy(&self) -> bool {
        self.busy
            .as_ref()
            .is_some_and(|busy| busy.load(Ordering::Acquire))
    }

    pub(super) fn send(
        &self,
        text: String,
        batch: Option<super::delivery::Request>,
    ) -> Result<oneshot::Receiver<Result<super::delivery::Receipt, &'static str>>, &'static str>
    {
        if *self.returning.borrow() {
            return Err("The chat is busy or closed.");
        }
        let (answer, received) = oneshot::channel();
        if let Some(busy) = &self.busy
            && busy.swap(true, Ordering::AcqRel)
        {
            return Err("The chat is busy.");
        }
        let sent = self.input.try_send((text, batch, answer));
        if sent.is_err()
            && let Some(busy) = &self.busy
        {
            busy.store(false, Ordering::Release);
        }
        sent.map_err(|_| "The chat is busy or closed.")?;
        Ok(received)
    }

    pub(super) async fn stop(&self) -> Result<(), &'static str> {
        self.stop.send_replace(true);
        Self::wait_for_exit(self.reaped.clone(), Duration::from_secs(8)).await
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn raw_requested(&self) -> watch::Receiver<bool> {
        self.awaiting_result.clone()
    }

    pub(super) fn stop_for_raw(&self) -> impl Future<Output = Result<(), &'static str>> + use<> {
        self.returning.send_replace(true);
        // A written turn keeps its five-minute deadline while Raw waits for the result.
        Self::wait_for_exit(self.reaped.clone(), Duration::from_secs(325))
    }

    async fn wait_for_exit(
        mut reaped: watch::Receiver<bool>,
        limit: Duration,
    ) -> Result<(), &'static str> {
        tokio::time::timeout(limit, reaped.wait_for(|done| *done))
            .await
            .ok()
            .and_then(Result::ok)
            .map(|_| ())
            .ok_or("The chat process has not confirmed its exit.")
    }
}

fn spawn_sdk(
    context: &Prepared,
    conversation: &str,
) -> Result<tokio::process::Child, &'static str> {
    context
        .command()
        .current_dir(context.directory())
        .args([
            "--print",
            "--verbose",
            "--resume",
            conversation,
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--replay-user-messages",
            "--safe-mode",
            "--tools",
            "",
            "--strict-mcp-config",
            "--disable-slash-commands",
            "--permission-mode",
            "dontAsk",
            "--permission-prompts",
            "none",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| "Claude Code could not start.")
}

async fn initialize(
    stdin: &mut ChildStdin,
    output: &mut (impl AsyncBufRead + Unpin),
    conversation: &str,
    generation: &str,
) -> Result<(), &'static str> {
    let hello = json!({"type":"control_request","request_id":generation,"request":{"subtype":"initialize"}});
    write(stdin, &hello).await?;
    let mut frame = Vec::new();
    tokio::time::timeout(Duration::from_secs(15), async {
        for _ in 0..128 {
            let (msg, _) = read(output, &mut frame, LINE_LIMIT).await?;
            verify(&msg, conversation)?;
            if msg["type"] == "control_response" && msg["response"]["request_id"] == generation {
                return if msg["response"]["subtype"] == "success" {
                    Ok(())
                } else {
                    Err("Claude Code refused the conversation.")
                };
            }
        }
        Err("Claude Code did not acknowledge the conversation.")
    })
    .await
    .map_err(|_| "Claude Code did not acknowledge the conversation.")?
}

fn dispatch(
    msg: &Value,
    conversation: &str,
    pending: &mut Option<Pending>,
    emit: &impl Fn(super::EventKind, String) -> bool,
) -> Result<bool, &'static str> {
    verify(msg, conversation)?;
    match msg["type"].as_str() {
        Some("user") if msg["isReplay"] == true && msg["session_id"] == conversation => {
            if let Some(turn) = pending.as_mut()
                && turn.matches_replay(msg, conversation)
                && let Some(answer) = turn.answer.take()
            {
                let _ = answer.send(Ok(None));
            }
        }
        Some("assistant")
            if pending.is_some()
                && msg["session_id"] == conversation
                && msg["message"]["role"] == "assistant" =>
        {
            let turn = pending.as_mut().expect("current assistant turn");
            if let Some(text) = turn.assistant_text(&msg["message"]["content"])?
                && !emit(super::EventKind::Assistant, text)
            {
                return Ok(false);
            }
        }
        Some("result") if msg["session_id"] == conversation => {
            if let Some(turn) = pending.take() {
                if let Some(answer) = turn.answer {
                    let _ = answer.send(Err("Claude Code did not acknowledge the input."));
                    return Err("Claude Code did not acknowledge the input.");
                }
                if (msg["subtype"] != "success" || msg["is_error"] != false)
                    && !emit(
                        super::EventKind::TurnError,
                        "Claude Code accepted the message but could not complete its reply.".into(),
                    )
                {
                    return Ok(false);
                }
            }
        }
        Some("control_request") => {
            return Err("This conversation requires an interactive CLI approval.");
        }
        _ => {}
    }
    Ok(true)
}

async fn write(stdin: &mut ChildStdin, message: &Value) -> Result<(), &'static str> {
    let mut line = serde_json::to_vec(message).map_err(|_| "Invalid Claude Code message.")?;
    line.push(b'\n');
    tokio::time::timeout(IO_WAIT, async {
        stdin.write_all(&line).await?;
        stdin.flush().await
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or("Claude Code did not accept the message.")
}

fn verify(message: &Value, conversation: &str) -> Result<(), &'static str> {
    if message
        .get("session_id")
        .is_some_and(|id| id != conversation)
    {
        Err("Claude Code returned a different conversation.")
    } else {
        Ok(())
    }
}

/// Kept across select cancellations. No unbounded line allocation or stderr forwarding.
async fn read(
    input: &mut (impl AsyncBufRead + Unpin),
    frame: &mut Vec<u8>,
    limit: usize,
) -> Result<(Value, bool), &'static str> {
    loop {
        let chunk = input
            .fill_buf()
            .await
            .map_err(|_| "The chat output could not be read.")?;
        if chunk.is_empty() {
            return Err(END_OF_STREAM);
        }
        let end = chunk.iter().position(|byte| *byte == b'\n');
        let length = end.unwrap_or(chunk.len());
        if frame.len().saturating_add(length) > limit {
            return Err("The chat output exceeded its size limit.");
        }
        frame.extend_from_slice(&chunk[..length]);
        input.consume(length + usize::from(end.is_some()));
        if end.is_some() {
            let msg: Value =
                serde_json::from_slice(frame).map_err(|_| "Invalid Claude Code output.")?;
            let large = frame.len() > LINE_LIMIT;
            frame.clear();
            return Ok((msg, large));
        }
    }
}

#[cfg(test)]
#[test]
fn batch_uuid_follows_the_project_conversation_and_exact_note_revisions() {
    use crate::diff_notes::DiffNoteVersionSpec;
    use tauminus_domain::ProjectId;
    let id = |project, conversation, notes: &[(&str, u32)]| {
        batch_id(
            &ProjectId::parse(project).unwrap(),
            conversation,
            &mut notes
                .iter()
                .map(|&(id, revision)| DiffNoteVersionSpec {
                    id: id.to_owned(),
                    revision,
                })
                .collect::<Vec<_>>(),
        )
    };
    let full = "n".repeat(tauminus_app::state::MAX_ID_BYTES);
    assert!(id("project-a", "conversation-a", &[(&full, 1)]).is_ok());
    assert!(id("project-a", "conversation-a", &[(&format!("{full}x"), 1)]).is_err());
    assert!(id("project-a", "conversation-a", &[(" ", 1)]).is_err());
    assert!(id("project-a", "conversation-a", &[("a\0b", 1)]).is_err());
    let original = id("project-a", "conversation-a", &[("a", 1), ("b", 2)]).unwrap();
    assert_eq!(
        original,
        id("project-a", "conversation-a", &[("b", 2), ("a", 1)]).unwrap()
    );
    assert_ne!(
        original,
        id("project-b", "conversation-a", &[("a", 1), ("b", 2)]).unwrap()
    );
    assert_ne!(
        original,
        id("project-a", "conversation-b", &[("a", 1), ("b", 2)]).unwrap()
    );
    assert_ne!(
        original,
        id("project-a", "conversation-a", &[("a", 2), ("b", 2)]).unwrap()
    );
    assert!(id("project-a", "conversation-a", &[("a", 1), ("a", 2)]).is_err());
}

#[cfg(test)]
#[tokio::test]
async fn large_frames_require_the_exact_pending_replay() {
    let text = "a".repeat(LINE_LIMIT);
    let (answer, _) = oneshot::channel();
    let mut turn = Pending {
        id: "sent".into(),
        text: text.clone(),
        answer: Some(answer),
        displayed: 0,
        emissions: 0,
    };
    let replay = json!({"type":"user","session_id":"owned","uuid":"sent","isReplay":true,"message":{"role":"user","content":text}});
    for (key, value, allowed) in [
        ("type", json!("user"), true),
        ("uuid", json!("other"), false),
        ("session_id", json!("other"), false),
        ("type", json!("assistant"), false),
    ] {
        let mut m = replay.clone();
        m[key] = value;
        let mut bytes = serde_json::to_vec(&m).unwrap();
        bytes.push(b'\n');
        assert!(
            read(&mut &bytes[..], &mut Vec::new(), LINE_LIMIT)
                .await
                .is_err()
        );
        let (m, large) = read(&mut &bytes[..], &mut Vec::new(), MAX_REPLAY_FRAME)
            .await
            .unwrap();
        assert!(large);
        assert_eq!(turn.permits_large_frame(&m, "owned"), allowed);
    }
    let mut wrong = replay.clone();
    wrong["message"]["content"] = json!("other");
    assert!(!turn.permits_large_frame(&wrong, "owned"));
    turn.answer.take();
    assert!(!turn.permits_large_frame(&replay, "owned"));
    assert!(valid_input(&"x".repeat(super::MAX_INPUT_BYTES)));
    assert!(!valid_input(&"x".repeat(super::MAX_INPUT_BYTES + 1)));
    assert!(!valid_input(&"\u{1}".repeat(super::MAX_INPUT_BYTES)));
}

#[cfg(test)]
#[test]
fn a_result_or_mismatched_replay_cannot_acknowledge_the_submitted_text() {
    let (answer, mut receipt) = oneshot::channel();
    let mut pending = Some(Pending {
        id: "owned-message".into(),
        text: "submitted notes".into(),
        answer: Some(answer),
        displayed: 0,
        emissions: 0,
    });
    let event = |_, _| true;
    for (session, id, body, role) in [
        ("other", "owned-message", "submitted notes", "user"),
        ("owned", "other", "submitted notes", "user"),
        ("owned", "owned-message", "other", "user"),
        ("owned", "owned-message", "submitted notes", "assistant"),
    ] {
        let line = json!({"type":"user","session_id":session,"uuid":id,"isReplay":true,
            "message":{"role":role,"content":body}});
        let _ = dispatch(&line, "owned", &mut pending, &event);
        assert!(matches!(
            receipt.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
    }
    assert!(
        dispatch(
            &json!({"type":"result","session_id":"owned","is_error":false,"subtype":"success"}),
            "owned",
            &mut pending,
            &event
        )
        .is_err()
    );
    assert!(receipt.try_recv().unwrap().is_err());
}

#[cfg(test)]
#[test]
fn a_turn_caps_tiny_response_frames_and_ignores_empty_frames() {
    let mut turn = Pending {
        id: "message".into(),
        text: "text".into(),
        answer: None,
        displayed: 0,
        emissions: 0,
    };
    for _ in 0..128 {
        assert_eq!(
            turn.assistant_text(&json!([{"type":"text","text":""}]))
                .unwrap(),
            None
        );
        assert_eq!(turn.assistant_text(&json!([{"type":"text","text":"a"},{"type":"tool_use","name":"private"},{"type":"text","text":"b"}])).unwrap().as_deref(),Some("ab"));
    }
    assert!(
        turn.assistant_text(&json!([{"type":"text","text":"x"}]))
            .is_err()
    );
}
