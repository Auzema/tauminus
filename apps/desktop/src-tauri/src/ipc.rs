// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Wire types between the webview and the use cases. Domain types stay free of
//! serde and specta; these types translate at the boundary.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use specta::Type;
use specta::datatype::DataType;
use tauminus_app::SessionError;
use tauminus_app::ports::{LaunchError, OutputSink, SinkClosed};
use tauminus_domain::{SessionId, TerminalSize};
use tauri::ipc::{Channel, InvokeResponseBody, IpcResponse};

use crate::host_links::ErrorClassView;

/// One batch of terminal output. Sent as raw bytes, so JavaScript receives an
/// `ArrayBuffer` rather than a JSON array of numbers.
#[derive(Debug)]
pub(crate) struct OutputChunk(pub(crate) Vec<u8>);

impl IpcResponse for OutputChunk {
    fn body(self) -> tauri::Result<InvokeResponseBody> {
        Ok(InvokeResponseBody::Raw(self.0))
    }
}

impl Type for OutputChunk {
    fn definition(_: &mut specta::Types) -> DataType {
        DataType::Reference(specta_typescript::define("ArrayBuffer"))
    }
}

/// Terminal screen events share one ordered channel. Output remains binary:
/// eight bytes that say the offset of its first byte in all the session's
/// output, little endian, and then the output.
pub(crate) enum TerminalFrame {
    Bytes {
        at: u64,
        bytes: Vec<u8>,
    },
    Grid(GridSize),
    Gap,
    /// This view must answer nothing the program asks the terminal.
    Answered,
    /// The session's host cannot be reached for now, or can be again.
    Away(bool),
    /// The screen after the first `at` bytes of output.
    Snapshot {
        at: u64,
        snapshot: tauminus_app::ScreenSnapshot,
    },
}

impl IpcResponse for TerminalFrame {
    fn body(self) -> tauri::Result<InvokeResponseBody> {
        match self {
            Self::Bytes { at, bytes } => {
                let mut frame = Vec::with_capacity(size_of::<u64>() + bytes.len());
                frame.extend_from_slice(&at.to_le_bytes());
                frame.extend_from_slice(&bytes);
                Ok(InvokeResponseBody::Raw(frame))
            }
            Self::Grid(grid) => grid.body(),
            Self::Snapshot { at, snapshot } => serde_json::json!({
                "screenSnapshot": snapshot.contents,
                "at": at,
                "size": {"cols": snapshot.size.cols(), "rows": snapshot.size.rows()},
                "utf8Prefix": snapshot.utf8_prefix,
                "above": snapshot.above.map(|above| serde_json::json!({
                    "rows": above.rows,
                    "fresh": above.fresh,
                    "shell": above.shell.map(crate::live_sessions::ShellStateView::from),
                })),
            })
            .body(),
            Self::Answered => Ok(InvokeResponseBody::Json(r#"{"answered":true}"#.into())),
            Self::Away(away) => Ok(InvokeResponseBody::Json(format!(r#"{{"away":{away}}}"#))),
            Self::Gap => Ok(InvokeResponseBody::Json(r#"{"screenGap":true}"#.into())),
        }
    }
}

impl Type for TerminalFrame {
    fn definition(_: &mut specta::Types) -> DataType {
        DataType::Reference(specta_typescript::define(
            "ArrayBuffer | GridSize | { screenGap: true } | { answered: true } | { away: boolean } | { screenSnapshot: string, at: number, size: GridSize, utf8Prefix: number[], above: { rows: string, fresh: boolean, shell: ShellStateView | null } | null }",
        ))
    }
}

/// Sent once when a session ends.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionExit {
    /// `null` when the process ended without an exit status, e.g. by signal.
    pub(crate) exit_code: Option<u32>,
    /// The connection went away before the remote side ended; connecting
    /// again starts a new shell.
    pub(crate) lost: bool,
    /// Total bytes of output sent to this view before the exit, without the
    /// checkpoint it began with.
    // Export a non-null JS number. Serde still sends the full u64 count,
    // including sessions that have already delivered more than 4 GiB.
    #[specta(type = u32)]
    pub(crate) output_bytes: u64,
    /// Checkpoints sent to this view before the exit. A large one reaches
    /// the page after a smaller message on the exit's own channel.
    pub(crate) checkpoints: u32,
}

/// Session id as the webview sees and stores it: its 32 hexadecimal digits,
/// since no JavaScript number holds 128 bits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Type)]
#[specta(transparent)]
pub(crate) struct SessionHandle(#[specta(type = String)] SessionId);

impl From<SessionId> for SessionHandle {
    fn from(id: SessionId) -> Self {
        Self(id)
    }
}

impl From<SessionHandle> for SessionId {
    fn from(handle: SessionHandle) -> Self {
        handle.0
    }
}

impl Serialize for SessionHandle {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.hex())
    }
}

impl<'de> Deserialize<'de> for SessionHandle {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        SessionId::parse(&text)
            .map(Self)
            .ok_or_else(|| serde::de::Error::custom("a session id is 32 hexadecimal digits"))
    }
}

/// Grid size from the webview, validated before it reaches the use case.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, Type)]
pub(crate) struct GridSize {
    pub(crate) cols: u16,
    pub(crate) rows: u16,
}

impl TryFrom<GridSize> for TerminalSize {
    type Error = CommandError;

    fn try_from(size: GridSize) -> Result<Self, Self::Error> {
        Self::new(size.cols, size.rows)
            .map_err(|e| CommandError::new(ErrorCode::InvalidArgument, e.to_string()))
    }
}

/// Stable error codes the view can branch on. Messages are for logs and may
/// change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ErrorCode {
    InvalidArgument,
    NotFound,
    LimitReached,
    LaunchFailed,
    /// Could not reach the host: DNS, refused, timeout, proxy, or network.
    ConnectFailed,
    /// The host key differs from the one on record. Never offered for trust.
    HostKeyChanged,
    HostKeyRevoked,
    AuthFailed,
    /// A password manager did not give an identity's secret: it is locked,
    /// signed out, or its CLI is missing.
    SecretUnavailable,
    /// The user declined a prompt or closed it.
    Cancelled,
    ProtocolError,
    /// The saved hosts could not be read or written.
    StoreFailed,
    /// The vault must be unlocked first.
    VaultLocked,
    WrongPassword,
    /// A system service, such as the OS keychain, is missing.
    Unavailable,
    /// This host cannot do it.
    Unsupported,
    /// The state of the session forbids it, such as a transfer that is
    /// still running.
    NotAllowed,
    /// An automatic editor write was refused by policy before it could replace the file.
    AutoSaveRefused,
    /// Another device changed this saved host: the view shows what a
    /// connect to it now does, and the user accepts it first.
    NeedsReview,
    /// Something like it is running; try again when it ends.
    Busy,
    /// A tunnel's port is held by another listener. The message names the
    /// holder when the OS says, and a free port nearby.
    PortInUse,
    /// This account may not listen at the tunnel's address.
    BindDenied,
    /// The server refused to listen for a remote rule.
    ServerRefused,
    /// The person must confirm first, such as before a preview of a prod
    /// host. Ask, then call again with the confirmation set.
    NeedsConfirmation,
    /// The value changed since the view read it, so a conditional write
    /// saved nothing. Read it again and retry.
    Stale,
    /// The preview is off on this platform until its engine's isolation
    /// checks were run. The message says so.
    UnsupportedPlatform,
    /// A target file or directory already exists and replace was not allowed.
    AlreadyExists,
    /// The transport or filesystem cannot replace the destination atomically
    /// without removing it first or changing ownership / detaching hard links.
    CannotReplace,
    /// The host took longer than the limit to answer. Trying again may work.
    TimedOut,
    /// The session the view asked for is not the one there is now.
    SessionChanged,
    /// The host could not be asked, or its answer cannot be trusted. The tab
    /// keeps its state and offers Retry.
    CheckFailed,
    /// A request was sent and its result is not known. It is never repeated
    /// by itself.
    Unconfirmed,
    Internal,
    NotARepository,
    GitFileAbsent,
    // The saved working directory could not be opened.
    FolderUnavailable,
    // Native launch policy refused the request before starting any process.
    AgentPolicyRejected,
}

#[derive(Debug, Clone, Serialize, Type)]
pub(crate) struct CommandError {
    pub(crate) code: ErrorCode,
    pub(crate) message: String,
    /// For a failed connect, which class of spec 4.3 it is,
    /// so the pane names the real cause rather than one per code.
    #[specta(optional)]
    pub(crate) class: Option<ErrorClassView>,
}

impl CommandError {
    pub(crate) fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            class: None,
        }
    }

    /// The same error, naming the connection error class it belongs to.
    #[must_use]
    pub(crate) fn with_class(mut self, class: impl Into<ErrorClassView>) -> Self {
        self.class = Some(class.into());
        self
    }
}

impl From<SessionError> for CommandError {
    fn from(error: SessionError) -> Self {
        let code = match &error {
            SessionError::NotFound(_) => ErrorCode::NotFound,
            SessionError::ControlChanged | SessionError::ViewReplaced => ErrorCode::SessionChanged,
            SessionError::ScreenCheckpointUnavailable => ErrorCode::Unavailable,
            SessionError::LimitReached { .. } => ErrorCode::LimitReached,
            SessionError::Launch(LaunchError::FolderUnavailable { .. }) => {
                ErrorCode::FolderUnavailable
            }
            SessionError::Launch(_) => ErrorCode::LaunchFailed,
            // Never shown: only taking up kept sessions meets it.
            SessionError::Here(_) => ErrorCode::Internal,
            SessionError::Transferring | SessionError::Watching | SessionError::ControlBusy => {
                ErrorCode::NotAllowed
            }
        };
        // Include the source chain: "failed to start session: failed to start
        // /bin/zsh: No such file or directory".
        let mut message = error.to_string();
        let mut source = std::error::Error::source(&error);
        while let Some(cause) = source {
            message.push_str(": ");
            message.push_str(&cause.to_string());
            source = cause.source();
        }
        Self::new(code, message)
    }
}

/// Delivers a session's output and exit to the webview over two IPC channels.
pub(crate) struct ChannelSink {
    output: Channel<TerminalFrame>,
    exit: Channel<SessionExit>,
    sent: AtomicU64,
    checkpoints: AtomicU32,
    page: u64,
}

impl ChannelSink {
    /// `page` is the page that asked for this view, as the session manager
    /// counted it when the request came: an open that takes longer than the
    /// page lives then ends with it.
    pub(crate) fn new(
        output: Channel<TerminalFrame>,
        exit: Channel<SessionExit>,
        page: u64,
    ) -> Self {
        Self {
            output,
            exit,
            sent: AtomicU64::new(0),
            checkpoints: AtomicU32::new(0),
            page,
        }
    }

    fn report_exit(&self, exit_code: Option<u32>, lost: bool) {
        let _ = self.exit.send(SessionExit {
            exit_code,
            lost,
            output_bytes: self.sent.load(Ordering::Relaxed),
            checkpoints: self.checkpoints.load(Ordering::Relaxed),
        });
    }
}

impl std::fmt::Debug for ChannelSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChannelSink")
            .field("output", &self.output.id())
            .field("exit", &self.exit.id())
            .field("sent", &self.sent)
            .field("checkpoints", &self.checkpoints)
            .field("page", &self.page)
            .finish()
    }
}

impl OutputSink for ChannelSink {
    fn send_output(&self, at: u64, bytes: Vec<u8>) -> Result<(), SinkClosed> {
        let len = bytes.len() as u64;
        self.output
            .send(TerminalFrame::Bytes { at, bytes })
            .map_err(|_| SinkClosed)?;
        // The pump calls output and exit sequentially for each sink.
        self.sent.fetch_add(len, Ordering::Relaxed);
        Ok(())
    }

    fn send_exit(&self, code: Option<u32>) {
        self.report_exit(code, false);
    }

    fn send_lost(&self) {
        self.report_exit(None, true);
    }

    fn send_screen(&self, at: u64, snapshot: tauminus_app::ScreenSnapshot) -> bool {
        let sent = self
            .output
            .send(TerminalFrame::Snapshot { at, snapshot })
            .is_ok();
        if sent {
            self.checkpoints.fetch_add(1, Ordering::Relaxed);
        }
        sent
    }

    fn page(&self) -> Option<u64> {
        Some(self.page)
    }

    fn send_answered(&self) {
        let _ = self.output.send(TerminalFrame::Answered);
    }

    fn send_away(&self, away: bool) {
        let _ = self.output.send(TerminalFrame::Away(away));
    }

    fn send_gap(&self) {
        let _ = self.output.send(TerminalFrame::Gap);
    }

    fn send_grid(&self, size: TerminalSize) {
        let _ = self.output.send(TerminalFrame::Grid(GridSize {
            cols: size.cols(),
            rows: size.rows(),
        }));
    }
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn exit_reports_only_the_bytes_accepted_by_its_output_channel() {
        for (lost, prior) in [(false, 0), (true, u64::from(u32::MAX))] {
            let (send, reports) = std::sync::mpsc::channel();
            let sink = ChannelSink::new(
                Channel::new(|body| match body {
                    InvokeResponseBody::Raw(bytes) if bytes.len() < 16 => Ok(()),
                    _ => Err(std::io::Error::other("output closed").into()),
                }),
                Channel::new(move |body| {
                    let InvokeResponseBody::Json(json) = body else {
                        panic!("expected an exit report");
                    };
                    send.send(serde_json::from_str::<serde_json::Value>(&json).unwrap())
                        .unwrap();
                    Ok(())
                }),
                0,
            );
            // Cross the u32 boundary without allocating gigabytes of output.
            sink.sent.store(prior, Ordering::Relaxed);
            sink.send_output(0, vec![0; 3]).unwrap();
            sink.send_output(3, vec![0; 5]).unwrap();
            assert!(sink.send_output(8, vec![0; 8]).is_err());
            if lost {
                sink.send_lost();
            } else {
                sink.send_exit(Some(3));
            }
            let report = reports.try_recv().unwrap();
            assert_eq!(report["outputBytes"], prior + 8);
            assert_eq!(report["lost"], lost);
            assert_eq!(report["exitCode"], serde_json::json!((!lost).then_some(3)));
        }
    }

    #[test]
    fn a_handle_is_the_ids_32_hex_digits_and_nothing_else() {
        let id = SessionId::new(u128::MAX - 7);
        let json = serde_json::json!("fffffffffffffffffffffffffffffff8");
        assert_eq!(serde_json::to_value(SessionHandle::from(id)).unwrap(), json);
        let read: SessionHandle = serde_json::from_value(json).unwrap();
        assert_eq!(SessionId::from(read), id);
        for wrong in [serde_json::json!(7), "7".into(), "+".repeat(32).into()] {
            assert!(serde_json::from_value::<SessionHandle>(wrong).is_err());
        }
    }

    #[test]
    fn output_carries_the_offset_of_its_first_byte() {
        let frame = TerminalFrame::Bytes {
            at: (3 << 32) + 5,
            bytes: b"hi".to_vec(),
        };
        let Ok(InvokeResponseBody::Raw(raw)) = frame.body() else {
            panic!("output is binary");
        };
        assert_eq!(raw, [5, 0, 0, 0, 3, 0, 0, 0, b'h', b'i']);
    }

    #[test]
    fn grid_size_is_validated() {
        assert!(TerminalSize::try_from(GridSize { cols: 80, rows: 24 }).is_ok());
        let error = TerminalSize::try_from(GridSize { cols: 0, rows: 24 }).unwrap_err();
        assert_eq!(error.code, ErrorCode::InvalidArgument);
    }

    #[test]
    fn session_errors_map_to_stable_codes() {
        let cases = [
            (
                SessionError::NotFound(SessionId::new(1)),
                ErrorCode::NotFound,
            ),
            (
                SessionError::LimitReached { max: 64 },
                ErrorCode::LimitReached,
            ),
            (
                SessionError::Launch(LaunchError::Io(std::io::Error::other("boom"))),
                ErrorCode::LaunchFailed,
            ),
            (
                SessionError::Launch(LaunchError::FolderUnavailable {
                    path: "gone".into(),
                    source: std::io::ErrorKind::NotFound.into(),
                }),
                ErrorCode::FolderUnavailable,
            ),
        ];
        for (error, code) in cases {
            assert_eq!(CommandError::from(error).code, code);
        }
    }

    #[test]
    fn launch_error_message_includes_the_cause() {
        let error = SessionError::Launch(LaunchError::Spawn {
            program: "/bin/zsh".into(),
            source: std::io::Error::from(std::io::ErrorKind::NotFound),
        });
        let message = CommandError::from(error).message;
        assert!(
            message.starts_with("failed to start session: failed to start /bin/zsh"),
            "{message}"
        );
    }

    #[test]
    fn error_serializes_with_snake_case_code() {
        let json = json_body(&CommandError::new(ErrorCode::LimitReached, "x"));
        assert!(json.contains("\"limit_reached\""), "{json}");
    }

    fn json_body(error: &CommandError) -> String {
        IpcResponse::body(error.clone())
            .ok()
            .and_then(|body| match body {
                InvokeResponseBody::Json(json) => Some(json),
                InvokeResponseBody::Raw(_) => None,
            })
            .expect("json body")
    }
}
