// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The OS clipboard, as text, plus session-gated OSC 52 access (spec 8-R5).
//! WebKitGTK refuses `navigator.clipboard` reads, so paste reached no terminal
//! on Linux; the backend reads and writes it on every platform instead.
//! OSC 52 read and write decisions are made here in the backend, never in the
//! view.

use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::clipboard::{ClipboardGate, ClipboardGateError, ReadDecision, WriteDecision};
use tauminus_domain::clipboard::{ClipboardAccess, Osc52Error};
use tauri::State;

use crate::ipc::{CommandError, ErrorCode, SessionHandle};
use crate::settings::{SettingView, view_of};

/// Longest text a paste takes, in bytes. The terminal sends a paste in one
/// write; a larger one is a mistake, not a command.
pub(crate) const MAX_TEXT: usize = 8 * 1024 * 1024;

/// One clipboard for the app's lifetime. On X11 and Wayland the copied text
/// lives as long as the clipboard that set it, so it must not be dropped
/// after each copy.
#[derive(Default)]
pub(crate) struct Clipboard(Arc<Mutex<Option<arboard::Clipboard>>>);

impl Clipboard {
    /// Runs `use_it` on the clipboard, opening it on first use, off the
    /// async workers: X11 answers through a round trip to the server.
    async fn with<T: Send + 'static>(
        &self,
        use_it: impl FnOnce(&mut arboard::Clipboard) -> Result<T, arboard::Error> + Send + 'static,
    ) -> Result<T, CommandError> {
        let shared = Arc::clone(&self.0);
        tauri::async_runtime::spawn_blocking(move || {
            // A panic inside arboard leaves nothing half-written here.
            let mut slot = shared
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.is_none() {
                *slot = Some(arboard::Clipboard::new().map_err(|e| internal(&e.to_string()))?);
            }
            let clipboard = slot.as_mut().ok_or_else(|| internal("no clipboard"))?;
            let result = use_it(clipboard);
            // A failed clipboard, such as one whose X connection dropped,
            // is opened again on the next use.
            if result.is_err() {
                *slot = None;
            }
            result.map_err(|e| internal(&e.to_string()))
        })
        .await
        .map_err(|e| internal(&e.to_string()))?
    }
}

fn internal(message: &str) -> CommandError {
    CommandError::new(ErrorCode::Internal, format!("clipboard: {message}"))
}

impl From<ClipboardGateError> for CommandError {
    fn from(error: ClipboardGateError) -> Self {
        match error {
            ClipboardGateError::Session(err) => err.into(),
            ClipboardGateError::Settings(err) => err.into(),
            ClipboardGateError::Osc52(
                err @ (Osc52Error::PayloadTooLarge
                | Osc52Error::InvalidBase64
                | Osc52Error::InvalidUtf8),
            ) => Self::new(ErrorCode::InvalidArgument, err.to_string()),
            ClipboardGateError::SettingsUnavailable => {
                Self::new(ErrorCode::Unavailable, error.to_string())
            }
            ClipboardGateError::NoSavedHost => {
                Self::new(ErrorCode::InvalidArgument, error.to_string())
            }
        }
    }
}

/// What a read returns to the view: empty for a clipboard with no text, and
/// an error for text over `MAX_TEXT`.
pub(crate) fn readable(read: Result<String, arboard::Error>) -> Result<String, arboard::Error> {
    match read {
        Ok(text) if text.len() > MAX_TEXT => Err(arboard::Error::Unknown {
            description: format!("the text is over {} MiB", MAX_TEXT / 1024 / 1024),
        }),
        Err(arboard::Error::ContentNotAvailable) => Ok(String::new()),
        other => other,
    }
}

/// Which OSC 52 clipboard operation the user is allowing.
#[derive(Debug, Clone, Copy, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ClipboardAccessSpec {
    Write,
    Read,
}

impl From<ClipboardAccessSpec> for ClipboardAccess {
    fn from(value: ClipboardAccessSpec) -> Self {
        match value {
            ClipboardAccessSpec::Write => Self::Write,
            ClipboardAccessSpec::Read => Self::Read,
        }
    }
}

/// Result of an OSC 52 write attempt from a session.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum Osc52WriteOutcomeSpec {
    Allowed,
    Denied {
        #[serde(rename = "hostId")]
        host_id: Option<String>,
    },
}

/// Result of an OSC 52 read query from a session.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum Osc52ReadOutcomeSpec {
    Allowed {
        payload: String,
    },
    Denied {
        #[serde(rename = "hostId")]
        host_id: Option<String>,
    },
}

/// Updated host settings after allowing clipboard access for a saved host.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClipboardHostAllowView {
    pub(crate) host_id: String,
    pub(crate) settings: Vec<SettingView>,
}

/// The clipboard's text, or "" when it holds none.
#[tauri::command]
#[specta::specta]
pub(crate) async fn clipboard_read_text(
    clipboard: State<'_, Clipboard>,
) -> Result<String, CommandError> {
    clipboard.with(|c| readable(c.get_text())).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn clipboard_write_text(
    clipboard: State<'_, Clipboard>,
    text: String,
) -> Result<(), CommandError> {
    if text.len() > MAX_TEXT {
        return Err(CommandError::new(
            ErrorCode::InvalidArgument,
            "clipboard: the text is over 8 MiB",
        ));
    }
    clipboard.with(move |c| c.set_text(text)).await
}

/// Writes an OSC 52 base64 payload (capped at 1 MiB before decode) to the
/// system clipboard only when the session's clipboard policy allows writes.
#[tauri::command]
#[specta::specta]
pub(crate) async fn clipboard_osc52_write(
    clipboard: State<'_, Clipboard>,
    gate: State<'_, Arc<ClipboardGate>>,
    session_id: SessionHandle,
    payload: String,
) -> Result<Osc52WriteOutcomeSpec, CommandError> {
    match gate.check_write(session_id.into(), &payload)? {
        WriteDecision::Allowed(text) => {
            clipboard.with(move |c| c.set_text(text)).await?;
            Ok(Osc52WriteOutcomeSpec::Allowed)
        }
        WriteDecision::Denied { host_id } => Ok(Osc52WriteOutcomeSpec::Denied {
            host_id: host_id.map(|id| id.to_string()),
        }),
    }
}

/// Reads the system clipboard as a base64 payload for an OSC 52 query only
/// when the session's clipboard policy allows reads.
#[tauri::command]
#[specta::specta]
pub(crate) async fn clipboard_osc52_read(
    clipboard: State<'_, Clipboard>,
    gate: State<'_, Arc<ClipboardGate>>,
    session_id: SessionHandle,
) -> Result<Osc52ReadOutcomeSpec, CommandError> {
    match gate.check_read(session_id.into())? {
        ReadDecision::Allowed => {
            let text = clipboard.with(|c| readable(c.get_text())).await?;
            let payload = ClipboardGate::encode_read(&text)?;
            Ok(Osc52ReadOutcomeSpec::Allowed { payload })
        }
        ReadDecision::Denied { host_id } => Ok(Osc52ReadOutcomeSpec::Denied {
            host_id: host_id.map(|id| id.to_string()),
        }),
    }
}

/// Allows OSC 52 clipboard access for this session in memory only.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn clipboard_allow_session(
    gate: State<'_, Arc<ClipboardGate>>,
    session_id: SessionHandle,
    access: ClipboardAccessSpec,
) -> Result<(), CommandError> {
    Ok(gate.allow_session(session_id.into(), access.into())?)
}

/// Persists OSC 52 clipboard access for this session's saved host in settings.
#[tauri::command]
#[specta::specta]
pub(crate) async fn clipboard_allow_host(
    gate: State<'_, Arc<ClipboardGate>>,
    session_id: SessionHandle,
    access: ClipboardAccessSpec,
) -> Result<ClipboardHostAllowView, CommandError> {
    let (host_id, entries) = gate.allow_host(session_id.into(), access.into()).await?;
    Ok(ClipboardHostAllowView {
        host_id: host_id.to_string(),
        settings: entries.iter().map(view_of).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_clipboard_reads_as_no_text() {
        assert_eq!(
            readable(Err(arboard::Error::ContentNotAvailable)).unwrap(),
            ""
        );
        assert_eq!(readable(Ok("ls\n".into())).unwrap(), "ls\n");
    }

    #[test]
    fn oversized_text_and_failures_are_errors() {
        assert!(readable(Ok("x".repeat(MAX_TEXT + 1))).is_err());
        assert!(readable(Err(arboard::Error::ClipboardOccupied)).is_err());
    }
}
