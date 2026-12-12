// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Session recordings over IPC: start and stop on a pane, list, play back
//! (which needs the vault open), bookmarks, and the player's checkpoints.

mod import;
pub(crate) use import::*;

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::recording::{RecordingError, RecordingScope, Recordings};
use tauminus_domain::{Bookmark, MAX_BOOKMARK_TEXT, RecordingMeta};
use tauri::State;
use tauri::ipc::{Channel, InvokeBody, Request};

use crate::ipc::{CommandError, ErrorCode, GridSize, OutputChunk, SessionHandle};

/// A recording, as the list shows it.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecordingView {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) host: Option<String>,
    pub(crate) project: Option<String>,
    pub(crate) session: Option<String>,
    /// Milliseconds since the Unix epoch, as a JavaScript `Date` takes.
    pub(crate) started_ms: f64,
    pub(crate) duration_ms: f64,
    pub(crate) bytes: f64,
    /// Stopped before the session did: the disk fell behind, or the size
    /// limit was reached.
    pub(crate) truncated: bool,
    /// Ended cleanly; `false` after a crash, or while still recording.
    pub(crate) complete: bool,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "times and sizes stay far below 2^53"
)]
impl From<RecordingMeta> for RecordingView {
    fn from(meta: RecordingMeta) -> Self {
        Self {
            id: meta.id,
            title: meta.title,
            host: meta.host,
            project: meta.project,
            session: meta.session,
            started_ms: meta.started_ms as f64,
            duration_ms: meta.duration_ms as f64,
            bytes: meta.bytes as f64,
            truncated: meta.truncated,
            complete: meta.complete,
        }
    }
}

/// A recording in progress, and the pane's session.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ActiveRecording {
    pub(crate) session: SessionHandle,
    pub(crate) recording: RecordingView,
}

#[derive(Debug, Clone, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BookmarkSpec {
    pub(crate) at_ms: f64,
    pub(crate) label: String,
    pub(crate) comment: String,
}

/// How a playback read ended.
#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ReadDone {
    /// The recording ended cleanly; `false`: it stops where a crash cut it.
    pub(crate) complete: bool,
}

/// Longest title a pane can give its recording.
const MAX_TITLE: usize = 200;
/// Largest set of checkpoints the player may store: an hour of heavy output
/// needs about 13 MiB of them.
pub(crate) const MAX_CHECKPOINTS: usize = 64 * 1024 * 1024;
/// Plain bytes per message sent to the view while playing back: fewer,
/// larger messages share the IPC queue with live panes better.
const READ_CHUNK: usize = 4 * 1024 * 1024;

// WKWebView, WebView2 and the frame receiver can deliver an older POST after
// its page deadline. Order saves by document start and the page's invocation
// counter. One global pair suffices because the main page has one save queue.
struct CheckpointSaves {
    latest: tokio::sync::Mutex<(u64, u64)>,
    waiters: tokio::sync::Semaphore,
}

impl CheckpointSaves {
    const fn new() -> Self {
        Self {
            latest: tokio::sync::Mutex::const_new((0, 0)),
            waiters: tokio::sync::Semaphore::const_new(8),
        }
    }

    async fn turn(
        &self,
        order: Option<(u64, u64)>,
    ) -> Result<tokio::sync::MutexGuard<'_, (u64, u64)>, CommandError> {
        let _waiting = self
            .waiters
            .try_acquire()
            .map_err(|_| CommandError::new(ErrorCode::Busy, "checkpoint save queue is full"))?;
        let mut latest =
            tokio::time::timeout(std::time::Duration::from_secs(120), self.latest.lock())
                .await
                .map_err(|_| {
                    CommandError::new(ErrorCode::Busy, "checkpoint save queue timed out")
                })?;
        if let Some(order) = order {
            if order <= *latest {
                return Err(CommandError::new(
                    ErrorCode::Busy,
                    "a newer checkpoint save was accepted",
                ));
            }
            *latest = order;
        }
        Ok(latest)
    }
}

fn checkpoint_order(headers: &tauri::http::HeaderMap) -> Result<Option<(u64, u64)>, CommandError> {
    let Some(header) = headers.get("x-tauminus-checkpoint-order") else {
        // Older invoke clients retain arrival order.
        return Ok(None);
    };
    let (document, sequence) = header
        .to_str()
        .ok()
        .and_then(|s| s.split_once('-'))
        .and_then(|(document, sequence)| {
            Some((document.parse::<u64>().ok()?, sequence.parse::<u64>().ok()?))
        })
        .filter(|&(document, sequence)| document > 0 && sequence > 0 && sequence < (1 << 53))
        .ok_or_else(|| invalid("invalid checkpoint order"))?;
    // The browser's timeOrigin is an epoch timestamp in microseconds. Reject
    // far-future timestamps before they can advance the process-wide marker.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    if u128::from(document) > now.as_micros() + 1_000_000 {
        return Err(invalid("invalid checkpoint document time"));
    }
    Ok(Some((document, sequence)))
}

impl From<RecordingError> for CommandError {
    fn from(error: RecordingError) -> Self {
        match error {
            RecordingError::Vault(error) => error.into(),
            // The pane's session ended before the recording could start.
            RecordingError::Session(tauminus_app::SessionError::NotFound(_)) => {
                Self::new(ErrorCode::InvalidArgument, "the pane's session has ended")
            }
            RecordingError::Session(error) => error.into(),
            RecordingError::NotFound(_) => Self::new(ErrorCode::NotFound, error.to_string()),
            RecordingError::InvalidCast(_)
            | RecordingError::AlreadyRecording
            | RecordingError::TooMany
            | RecordingError::TooLarge => Self::new(ErrorCode::InvalidArgument, error.to_string()),
            RecordingError::Store(_) => Self::new(ErrorCode::StoreFailed, error.to_string()),
        }
    }
}

fn invalid(message: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::InvalidArgument, message)
}

/// Starts recording a pane's session from now on. Works with the vault
/// locked once the recordings key exists; the very first recording needs
/// the vault open (`vault_locked` otherwise).
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri injects services separately from the wire fields"
)]
pub(crate) async fn recording_start(
    recordings: State<'_, Arc<Recordings>>,
    agents: State<'_, crate::agents::AgentsState>,
    session: SessionHandle,
    size: GridSize,
    title: String,
    host: Option<String>,
    initial: Option<String>,
    project: Option<String>,
    session_key: Option<String>,
) -> Result<RecordingView, CommandError> {
    let title: String = title
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_TITLE)
        .collect();
    if host.as_ref().is_some_and(|h| h.len() > MAX_TITLE) {
        return Err(invalid("the host id is too long"));
    }
    if [project.as_ref(), session_key.as_ref()]
        .into_iter()
        .flatten()
        .any(|s| s.len() > 4096 || s.chars().any(char::is_control))
    {
        return Err(invalid("invalid recording scope"));
    }
    let meta = recordings
        .start_with_origin(
            session.into(),
            size.try_into()?,
            title,
            host,
            initial,
            tauminus_app::recording::timeline::RecordingOrigin {
                project,
                session: session_key,
                agent: agents.sessions.recording_agent(session.into()),
            },
        )
        .await?;
    Ok(meta.into())
}

/// Stops recording a pane; `null` when it was not recording.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn recording_stop(
    recordings: State<'_, Arc<Recordings>>,
    session: SessionHandle,
) -> Option<RecordingView> {
    recordings.stop(session.into()).map(Into::into)
}

/// The panes recording now.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn recordings_active(recordings: State<'_, Arc<Recordings>>) -> Vec<ActiveRecording> {
    recordings
        .recording()
        .into_iter()
        .filter_map(|(session, meta)| {
            Some(ActiveRecording {
                session: SessionHandle::try_from(session).ok()?,
                recording: meta.into(),
            })
        })
        .collect()
}

/// Every recording, newest first. Needs no unlock.
#[tauri::command]
#[specta::specta]
pub(crate) async fn recordings_list(
    recordings: State<'_, Arc<Recordings>>,
) -> Result<Vec<RecordingView>, CommandError> {
    Ok(recordings
        .list()
        .await?
        .into_iter()
        .map(Into::into)
        .collect())
}

/// Sends recording `id`'s asciicast text on `on_chunk`, in order, in
/// pieces of at most 256 KiB. Needs the vault open.
#[tauri::command]
#[specta::specta]
pub(crate) async fn recording_read(
    recordings: State<'_, Arc<Recordings>>,
    id: String,
    on_chunk: Channel<OutputChunk>,
) -> Result<ReadDone, CommandError> {
    // Frames are 64 KiB: gather them into larger messages, and send what
    // is left once the read is done.
    let gathered = Arc::new(std::sync::Mutex::new(Some(Vec::with_capacity(READ_CHUNK))));
    let filling = Arc::clone(&gathered);
    let sending = on_chunk.clone();
    let complete = recordings
        .read(id, move |bytes| {
            let mut pending = filling
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(buffer) = pending.as_mut() else {
                return false;
            };
            buffer.extend_from_slice(bytes);
            if buffer.len() < READ_CHUNK {
                return true;
            }
            let chunk = std::mem::replace(buffer, Vec::with_capacity(READ_CHUNK));
            if sending.send(OutputChunk(chunk)).is_err() {
                *pending = None;
                return false;
            }
            true
        })
        .await?;
    let unavailable = || CommandError::new(ErrorCode::Unavailable, "Recording channel closed");
    let rest = gathered
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
        .ok_or_else(unavailable)?;
    if !rest.is_empty() {
        on_chunk
            .send(OutputChunk(rest))
            .map_err(|_| unavailable())?;
    }
    // Channel delivery is ordered, but the command reply can overtake a binary fetch.
    on_chunk
        .send(OutputChunk(Vec::new()))
        .map_err(|_| unavailable())?;
    Ok(ReadDone { complete })
}

/// The player's saved checkpoints for recording `id`, sent on
/// `on_checkpoints` as one piece; `false` and nothing sent when there are
/// none. Needs the vault open.
#[tauri::command]
#[specta::specta]
pub(crate) async fn recording_checkpoints(
    recordings: State<'_, Arc<Recordings>>,
    id: String,
    on_checkpoints: Channel<OutputChunk>,
) -> Result<bool, CommandError> {
    match recordings.checkpoints(id).await? {
        Some(bytes) => Ok(on_checkpoints.send(OutputChunk(bytes)).is_ok()),
        None => Ok(false),
    }
}

/// Replaces the player's checkpoints for recording `id`. Needs no unlock.
#[tauri::command]
#[specta::specta]
pub(crate) async fn recording_save_checkpoints(
    recordings: State<'_, Arc<Recordings>>,
    request: Request<'_>,
) -> Result<(), CommandError> {
    static SAVES: CheckpointSaves = CheckpointSaves::new();
    let (id, bytes) = match request.body() {
        InvokeBody::Raw(bytes) => {
            let id = request
                .headers()
                .get("x-tauminus-recording-id")
                .and_then(|value| value.to_str().ok())
                .ok_or_else(|| invalid("missing recording ID"))?;
            (id, bytes.as_slice())
        }
        InvokeBody::Json(value) => {
            let id = value
                .get("id")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| invalid("missing recording ID"))?;
            let text = value
                .get("checkpoints")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| invalid("missing checkpoints"))?;
            (id, text.as_bytes())
        }
    };
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(invalid("invalid recording ID"));
    }
    if bytes.len() > MAX_CHECKPOINTS || std::str::from_utf8(bytes).is_err() {
        return Err(invalid("invalid checkpoint size or encoding"));
    }
    let turn = SAVES.turn(checkpoint_order(request.headers())?).await?;
    // Copy only after admission. The detached write owns its turn until the
    // blocking store operation ends, even if the invoke future is dropped.
    let recordings = Arc::clone(recordings.inner());
    let (id, bytes) = (id.to_owned(), bytes.to_vec());
    tokio::spawn(async move {
        let _turn = turn;
        recordings.save_checkpoints(id, bytes).await
    })
    .await
    .map_err(|e| CommandError::new(ErrorCode::StoreFailed, e.to_string()))??;
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn recording_bookmarks(
    recordings: State<'_, Arc<Recordings>>,
    id: String,
) -> Result<Vec<BookmarkSpec>, CommandError> {
    Ok(recordings
        .bookmarks(id)
        .await?
        .into_iter()
        .map(|b| BookmarkSpec {
            #[expect(clippy::cast_precision_loss, reason = "times stay far below 2^53 ms")]
            at_ms: b.at_ms as f64,
            label: b.label,
            comment: b.comment,
        })
        .collect())
}

/// Replaces recording `id`'s bookmarks.
#[tauri::command]
#[specta::specta]
pub(crate) async fn recording_save_bookmarks(
    recordings: State<'_, Arc<Recordings>>,
    id: String,
    bookmarks: Vec<BookmarkSpec>,
) -> Result<(), CommandError> {
    let bookmarks = bookmarks
        .into_iter()
        .map(|b| {
            if !(b.at_ms.is_finite() && b.at_ms >= 0.0) {
                return Err(invalid("a bookmark's time is not a time"));
            }
            if b.label.len() + b.comment.len() > MAX_BOOKMARK_TEXT {
                return Err(invalid("a bookmark is too long"));
            }
            Ok(Bookmark {
                #[expect(
                    clippy::cast_possible_truncation,
                    clippy::cast_sign_loss,
                    reason = "checked finite and not negative"
                )]
                at_ms: b.at_ms as u64,
                label: b.label,
                comment: b.comment,
            })
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(recordings.save_bookmarks(id, bookmarks).await?)
}

/// Deletes recording `id` and everything that goes with it.
#[tauri::command]
#[specta::specta]
pub(crate) async fn recording_delete(
    recordings: State<'_, Arc<Recordings>>,
    id: String,
) -> Result<(), CommandError> {
    Ok(recordings.delete(id).await?)
}

#[derive(Debug, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum RecordingDeleteScope {
    All,
    Host {
        #[serde(deserialize_with = "Option::deserialize")]
        #[specta(type = Option<String>)]
        host: Option<String>,
    },
    Sessions {
        sessions: Vec<String>,
    },
}

#[derive(Debug, Serialize, Type)]
pub(crate) struct RecordingDeleteResult {
    // JSON serializes these counts as non-null numbers. A directory cannot
    // hold 2^53 recording manifests on a supported filesystem.
    #[specta(type = u32)]
    deleted: usize,
    #[specta(type = u32)]
    active: usize,
    #[specta(type = u32)]
    unclassified: usize,
}

/// Deletes recordings in the confirmed scope, including those outside the display list.
#[tauri::command]
#[specta::specta]
pub(crate) async fn recordings_delete_scope(
    recordings: State<'_, Arc<Recordings>>,
    scope: RecordingDeleteScope,
) -> Result<RecordingDeleteResult, CommandError> {
    let scope = match scope {
        RecordingDeleteScope::All => RecordingScope::All,
        RecordingDeleteScope::Host { host } => RecordingScope::Host(host),
        RecordingDeleteScope::Sessions { sessions } => {
            RecordingScope::Sessions(sessions.into_iter().collect())
        }
    };
    let result = recordings.delete_scope(scope).await?;
    Ok(RecordingDeleteResult {
        deleted: result.deleted,
        active: result.active,
        unclassified: result.unclassified,
    })
}

#[cfg(test)]
mod checkpoint_tests {
    use super::*;

    #[tokio::test]
    async fn checkpoint_successor_waits_for_the_store_and_refuses_a_delayed_predecessor() {
        let saves = CheckpointSaves::new();
        let first = saves.turn(Some((10, 1))).await.unwrap();
        let next = saves.turn(Some((10, 3)));
        tokio::pin!(next);
        tokio::select! {
            biased;
            _ = &mut next => panic!("the second save overtook the store write"),
            () = std::future::ready(()) => {}
        }
        drop(first);
        drop(next.await.unwrap());
        assert_eq!(
            saves.turn(Some((10, 2))).await.unwrap_err().code,
            ErrorCode::Busy
        );
        // A reloaded document starts its own counter. Delayed sends from the
        // previous document still precede its first save.
        drop(saves.turn(Some((11, 1))).await.unwrap());
        assert_eq!(
            saves.turn(Some((10, 4))).await.unwrap_err().code,
            ErrorCode::Busy
        );
        drop(saves.turn(None).await.unwrap());
    }
}
