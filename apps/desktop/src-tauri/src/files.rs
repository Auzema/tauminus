// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Files over IPC: SFTP sessions to saved hosts, folders on this machine,
//! and the transfers between them.

pub(crate) mod grants;
pub(crate) mod local;
pub(crate) mod recovery;

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::ports::{EntryKind, RemoteEntry, SftpError};
use tauminus_app::settings::SettingsBook;
use tauminus_app::{
    ConflictChoice, Direction, FileVersion, Files, FilesError, ProjectFiles, TransferState,
    TransferStatus,
};
use tauminus_domain::{LocalOs, Start, TransferLimits, local_name, native_transfer_name};
use tauri::State;
use tauri::ipc::Channel;

use self::grants::{TransferAccess, TransferGrants};
use crate::ipc::{CommandError, ErrorCode};
use crate::ssh::{PromptBroker, PromptRequest};

/// Longest path accepted from the view, in bytes.
const MAX_PATH: usize = 4096;
/// Most entries a local listing keeps, as for a remote one.
const MAX_LOCAL_ENTRIES: usize = 100_000;

/// Where uploads keep what a resume needs.
pub(crate) struct UploadState(pub(crate) PathBuf);

/// The user's home folder, if known.
pub(crate) struct Home(pub(crate) Option<PathBuf>);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum EntryKindSpec {
    File,
    Dir,
    Link,
    Other,
    NoAccess,
    /// The server left the type out.
    Unknown,
}

impl From<EntryKind> for EntryKindSpec {
    fn from(kind: EntryKind) -> Self {
        match kind {
            EntryKind::File => Self::File,
            EntryKind::Dir => Self::Dir,
            EntryKind::Link => Self::Link,
            EntryKind::Other => Self::Other,
            EntryKind::NoAccess => Self::NoAccess,
            EntryKind::Unknown => Self::Unknown,
        }
    }
}

/// One entry of a folder, here or on the server.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EntryView {
    /// As the system or the server named it; shown as text only.
    pub(crate) name: String,
    pub(crate) kind: EntryKindSpec,
    /// Bytes; a JS number is exact up to 8 PiB.
    pub(crate) size: f64,
    /// Seconds since the epoch.
    pub(crate) modified: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) digest: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) can_replace: Option<bool>,
    pub(crate) mode: Option<u32>,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "sizes and times above 2^53 do not occur; the view shows them rounded"
)]
fn as_number(value: u64) -> f64 {
    value as f64
}

impl From<RemoteEntry> for EntryView {
    fn from(entry: RemoteEntry) -> Self {
        Self {
            digest: None,
            can_replace: None,
            name: entry.name,
            kind: entry.kind.into(),
            size: as_number(entry.size),
            modified: entry.modified.map(as_number),
            mode: entry.mode,
        }
    }
}

/// A folder's entries and where it is, so the view can go up.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Listing {
    pub(crate) path: String,
    pub(crate) parent: Option<String>,
    pub(crate) entries: Vec<EntryView>,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SftpHandle {
    pub(crate) id: u32,
    /// The login folder, where browsing starts.
    pub(crate) home: String,
}

#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum DirectionSpec {
    Download,
    Upload,
    /// From one host to another, through this machine.
    Copy,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum TransferStatusSpec {
    Queued,
    Transferring,
    Paused,
    Completed,
    Cancelled,
    Skipped,
    Conflict {
        reason: String,
        can_replace: bool,
    },
    /// With the cause, for the row and its tooltip.
    Failed {
        reason: String,
    },
}

/// What a resume of a paused or failed transfer would do.
#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum ResumeSpec {
    /// Continue the part file from this byte.
    From {
        offset: f64,
    },
    /// It must transfer again from the start.
    Again,
    ChooseFile,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TransferView {
    pub(crate) id: u32,
    pub(crate) session: u32,
    pub(crate) direction: DirectionSpec,
    pub(crate) name: String,
    /// Where the bytes come from, and where they go.
    pub(crate) source: String,
    pub(crate) destination: String,
    pub(crate) publication_pending: bool,
    /// The ids of the saved hosts it reaches: its own and, for a host-to-host
    /// copy, the source's.
    pub(crate) hosts: Vec<String>,
    pub(crate) done: f64,
    pub(crate) total: f64,
    pub(crate) resumed_from: f64,
    pub(crate) status: TransferStatusSpec,
    /// What a Transferring item waits for, such as the connection.
    pub(crate) note: Option<String>,
    /// A pause or cancel was asked and the transfer has not stopped yet.
    pub(crate) stopping: bool,
    pub(crate) resume: Option<ResumeSpec>,
    /// Bytes a second and seconds left, once 3 s of data exist.
    pub(crate) speed: Option<f64>,
    pub(crate) seconds_left: Option<f64>,
    /// On a Cancelled row: why its part file was not removed.
    pub(crate) leftover: Option<String>,
    /// Its part files are being removed: `leftover` is final once false.
    pub(crate) cleaning: bool,
    /// Moves on with every change of the row: an acknowledgement names the
    /// one the view handled.
    pub(crate) revision: u32,
}

impl From<TransferState> for TransferView {
    fn from(state: TransferState) -> Self {
        Self {
            id: u32::try_from(state.id).unwrap_or(u32::MAX),
            session: u32::try_from(state.session).unwrap_or(u32::MAX),
            direction: match state.direction {
                Direction::Download => DirectionSpec::Download,
                Direction::Upload => DirectionSpec::Upload,
                Direction::Copy => DirectionSpec::Copy,
            },
            name: state.name,
            source: state.source,
            destination: state.destination,
            publication_pending: state.publication_pending,
            hosts: state
                .hosts
                .iter()
                .map(|host| host.as_str().to_owned())
                .collect(),
            done: as_number(state.progress.done),
            total: as_number(state.progress.total),
            resumed_from: as_number(state.progress.resumed_from),
            status: match state.status {
                TransferStatus::Queued => TransferStatusSpec::Queued,
                TransferStatus::Transferring => TransferStatusSpec::Transferring,
                TransferStatus::Paused => TransferStatusSpec::Paused,
                TransferStatus::Completed => TransferStatusSpec::Completed,
                TransferStatus::Cancelled => TransferStatusSpec::Cancelled,
                TransferStatus::Skipped => TransferStatusSpec::Skipped,
                TransferStatus::Conflict => TransferStatusSpec::Conflict {
                    reason: state.cause.unwrap_or_default(),
                    can_replace: state.conflict_version.is_some(),
                },
                TransferStatus::Failed => TransferStatusSpec::Failed {
                    reason: state.cause.unwrap_or_default(),
                },
            },
            note: state.note,
            stopping: state.stop_requested.is_some(),
            resume: if state.reselect_upload {
                Some(ResumeSpec::ChooseFile)
            } else {
                state.resume.map(|start| match start {
                    Start::Resume { offset } => ResumeSpec::From {
                        offset: as_number(offset),
                    },
                    Start::Fresh => ResumeSpec::Again,
                })
            },
            speed: state.speed.map(as_number),
            seconds_left: state.seconds_left.map(as_number),
            leftover: state.leftover,
            cleaning: state.cleaning,
            revision: u32::try_from(state.revision).unwrap_or(u32::MAX),
        }
    }
}

impl From<FilesError> for CommandError {
    fn from(error: FilesError) -> Self {
        let code = match &error {
            FilesError::Connect(error) => connect_code(error),
            FilesError::NoSession | FilesError::NoTransfer => ErrorCode::NotFound,
            FilesError::Transition(_) | FilesError::ReselectUpload => ErrorCode::NotAllowed,
            FilesError::TooManySessions | FilesError::TooManyTransfers | FilesError::Busy(_) => {
                ErrorCode::LimitReached
            }
            FilesError::Name(..) | FilesError::SameFile(_) => ErrorCode::InvalidArgument,
            FilesError::Sftp(SftpError::Cancelled) => ErrorCode::Cancelled,
            FilesError::Sftp(SftpError::Closed) => ErrorCode::ConnectFailed,
            FilesError::Sftp(SftpError::Exists(_) | SftpError::TooLarge(_)) => {
                ErrorCode::InvalidArgument
            }
            FilesError::Sftp(_) => ErrorCode::LaunchFailed,
        };
        Self::new(code, error.to_string())
    }
}

fn connect_code(error: &tauminus_app::ports::ConnectError) -> ErrorCode {
    use tauminus_app::ports::ConnectError;
    match error {
        ConnectError::HostKeyChanged { .. } => ErrorCode::HostKeyChanged,
        ConnectError::HostKeyRevoked { .. } => ErrorCode::HostKeyRevoked,
        ConnectError::HostKeyRejected { .. } | ConnectError::Cancelled => ErrorCode::Cancelled,
        ConnectError::AuthFailed { .. } => ErrorCode::AuthFailed,
        ConnectError::Secret(_) => ErrorCode::SecretUnavailable,
        ConnectError::Protocol(_) => ErrorCode::ProtocolError,
        ConnectError::Unsupported(_) => ErrorCode::Unsupported,
        _ => ErrorCode::ConnectFailed,
    }
}

fn invalid(error: impl std::fmt::Display) -> CommandError {
    CommandError::new(ErrorCode::InvalidArgument, error.to_string())
}

/// A path from the view: not empty, not huge, no NUL, and no `..` traversal
/// segments on either POSIX or Windows separators.
pub(crate) fn checked(path: &str) -> Result<&str, CommandError> {
    if path.is_empty() || path.len() > MAX_PATH || path.contains('\0') {
        return Err(invalid("the path is empty, too long, or holds a NUL"));
    }
    if path.split(['/', '\\']).any(|segment| segment == "..") {
        return Err(invalid("the path must not contain '..' segments"));
    }
    Ok(path)
}

fn session(id: u32) -> u64 {
    u64::from(id)
}

fn sftp_failed(error: SftpError) -> CommandError {
    CommandError::from(FilesError::Sftp(error))
}

/// Opens SFTP to a saved host, on the connection its forwards share, with
/// any question on `on_prompt`.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri injects services separately from the wire fields"
)]
pub(crate) async fn sftp_open(
    hosts: State<'_, crate::hosts::Hosts>,
    vault: State<'_, Arc<tauminus_app::vault::Vault>>,
    gate: State<'_, crate::sync::Gate>,
    broker: State<'_, Arc<PromptBroker>>,
    files: State<'_, Arc<Files>>,
    host: String,
    on_prompt: Channel<PromptRequest>,
    on_closed: Channel<()>,
) -> Result<SftpHandle, CommandError> {
    let login = crate::ssh::login(&hosts, &vault, &gate, &host).await?;
    let prompter = crate::ssh::prompter(&broker, on_prompt);
    let notify = Box::new(move || {
        let _ = on_closed.send(());
    });
    let id = files.open_observed(&login, prompter, Some(notify)).await?;
    let home = match files.sftp(id)?.canonicalize(".").await {
        Ok(home) => home,
        Err(error) => {
            files.close(id);
            return Err(sftp_failed(error));
        }
    };
    let id = u32::try_from(id)
        .map_err(|_| CommandError::new(ErrorCode::LimitReached, "too many sessions"))?;
    Ok(SftpHandle { id, home })
}

#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn sftp_close(files: State<'_, Arc<Files>>, grants: State<'_, TransferGrants>, id: u32) {
    grants.close(id);
    files.close(session(id));
}

/// A remote folder's entries, at most 100 000.
#[tauri::command]
#[specta::specta]
pub(crate) async fn sftp_list(
    files: State<'_, Arc<Files>>,
    id: u32,
    path: String,
) -> Result<Listing, CommandError> {
    let path = checked(&path)?;
    let sftp = files.sftp(session(id))?;
    let path = sftp.canonicalize(path).await.map_err(sftp_failed)?;
    let entries = sftp.list(&path).await.map_err(sftp_failed)?;
    Ok(Listing {
        parent: tauminus_domain::remote_parent(&path)
            .filter(|p| *p != path)
            .map(str::to_owned),
        entries: entries.into_iter().map(EntryView::from).collect(),
        path,
    })
}

#[derive(Debug, Clone, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum ChangeSpec {
    Mkdir {
        path: String,
    },
    TransferMkdir {
        #[serde(default)]
        interactive: bool,
        parent: String,
        name: String,
        local_source: bool,
        #[serde(default)]
        source_sessions: Vec<u32>,
        mode: Option<u32>,
        #[serde(default)]
        modified: Option<u32>,
    },
    SealDirectory {
        id: u32,
        children: Vec<u32>,
    },
    RemoveFile {
        path: String,
    },
    RemoveDir {
        path: String,
    },
    Rename {
        from: String,
        to: String,
    },
    Chmod {
        path: String,
        mode: u32,
    },
}

/// One change to the server's files.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DirectoryWork {
    pub(crate) id: u32,
    pub(crate) work_path: String,
}

/// One change to the server's files.
#[tauri::command]
#[specta::specta]
pub(crate) async fn sftp_change(
    grants: State<'_, TransferGrants>,
    files: State<'_, Arc<Files>>,
    id: u32,
    change: ChangeSpec,
    plan: u32,
    operation: Option<u32>,
) -> Result<Option<DirectoryWork>, CommandError> {
    let grants = grants.plan(plan)?;
    grants.begin_change(&change, operation)?;
    let result = change_remote(&grants, &files, id, &change).await;
    grants.finish_change(operation, result)
}

async fn change_remote(
    grants: &grants::TransferPlan,
    files: &Arc<Files>,
    id: u32,
    change: &ChangeSpec,
) -> Result<Option<DirectoryWork>, CommandError> {
    let parent_row = check_sftp_change(grants, files, id, change).await?;
    let sftp = || files.sftp(session(id));
    let result = match change {
        ChangeSpec::Mkdir { path } => {
            let path = checked(path)?;
            sftp()?.mkdir(path).await
        }
        ChangeSpec::TransferMkdir {
            interactive,
            parent,
            name,
            source_sessions,
            mode,
            modified,
            ..
        } => {
            if name.is_empty() || matches!(name.as_str(), "." | "..") || name.contains(['/', '\0'])
            {
                return Err(invalid("Expected one remote file name"));
            }
            let path = tauminus_domain::remote_join(checked(parent)?, name);
            let path = checked(&path)?;
            let sources: Vec<_> = source_sessions.iter().copied().map(u64::from).collect();
            let (row, work_path) = files
                .for_destination_stage(parent_row)
                .stage_remote_directory_for_copy(
                    u64::from(id),
                    &sources,
                    name,
                    path,
                    (mode.unwrap_or(0o700), modified.map(u64::from)),
                    *interactive,
                )
                .await?;
            return grants.directory_work(files, row, work_path, None).map(Some);
        }
        ChangeSpec::SealDirectory { .. } => {
            return Err(invalid("Seal the copy through the transfer queue"));
        }
        ChangeSpec::RemoveFile { path } => {
            let path = checked(path)?;
            sftp()?.remove_file(path).await
        }
        ChangeSpec::RemoveDir { path } => {
            let path = checked(path)?;
            sftp()?.remove_dir(path).await
        }
        ChangeSpec::Rename { from, to } => {
            let from = checked(from)?;
            let to = checked(to)?;
            sftp()?.rename(from, to).await
        }
        ChangeSpec::Chmod { path, mode } => {
            let path = checked(path)?;
            if *mode > 0o7777 {
                return Err(invalid("the mode must be at most 7777 in octal"));
            }
            sftp()?.chmod(path, *mode).await
        }
    };
    result.map(|()| None).map_err(sftp_failed)
}

async fn check_sftp_change(
    plan: &grants::TransferPlan,
    files: &Files,
    id: u32,
    change: &ChangeSpec,
) -> Result<Option<u64>, CommandError> {
    match change {
        ChangeSpec::TransferMkdir { parent, name, .. } => {
            checked(name)?;
            return plan
                .remote(files, id, checked(parent)?, TransferAccess::Write)
                .await;
        }
        ChangeSpec::SealDirectory { .. } => {}
        ChangeSpec::Chmod { path, .. } => {
            let path = checked(path)?;
            plan.remote(files, id, path, TransferAccess::Write).await?;
        }
        ChangeSpec::Mkdir { path }
        | ChangeSpec::RemoveFile { path }
        | ChangeSpec::RemoveDir { path } => {
            let path = checked(path)?;
            let parent = tauminus_domain::remote_parent(path)
                .ok_or_else(|| invalid("Missing parent folder"))?;
            plan.remote(files, id, parent, TransferAccess::Write)
                .await?;
        }
        ChangeSpec::Rename { from, to } => {
            let from = checked(from)?;
            let to = checked(to)?;
            for path in [from, to] {
                let parent = tauminus_domain::remote_parent(path)
                    .ok_or_else(|| invalid("Missing parent folder"))?;
                plan.remote(files, id, parent, TransferAccess::Write)
                    .await?;
            }
        }
    }
    Ok(None)
}

/// A folder on this machine. Links are listed as links, not followed.
#[tauri::command]
#[specta::specta]
pub(crate) async fn local_list(path: String) -> Result<Listing, CommandError> {
    let path = PathBuf::from(checked(&path)?);
    tauri::async_runtime::spawn_blocking(move || read_local(&path, MAX_LOCAL_ENTRIES))
        .await
        .map_err(|e| CommandError::new(ErrorCode::Internal, e.to_string()))?
}

/// Checks candidate basenames using the destination's own lookup rules.
#[tauri::command]
#[specta::specta]
pub(crate) async fn transfer_existing_entries(
    grants: State<'_, TransferGrants>,
    files: State<'_, Arc<Files>>,
    id: Option<u32>,
    folder: String,
    names: Vec<String>,
    fingerprint: bool,
    plan: u32,
) -> Result<Vec<EntryView>, CommandError> {
    let grants = grants.plan(plan)?;
    let folder = checked(&folder)?;
    if names.len() > 64 {
        return Err(invalid("Check at most 64 destination names at a time"));
    }
    for name in &names {
        if id.is_some() {
            local_name(name, LocalOs::Unix).map_err(invalid)?;
        } else {
            native_transfer_name(name, LocalOs::current()).map_err(invalid)?;
        }
    }
    let held = if let Some(session) = id {
        grants
            .remote(&files, session, folder, TransferAccess::Write)
            .await?;
        None
    } else {
        Some(grants.folder(&files, folder)?.0)
    };
    let sftp = id.map(|id| files.sftp(session(id))).transpose()?;
    let mut existing = Vec::new();
    let mut supported = None;
    for name in names {
        let entry = if let Some(sftp) = &sftp {
            let path = tauminus_domain::remote_join(folder, &name);
            sftp.snapshot_metadata(checked(&path)?)
                .await
                .map_err(sftp_failed)?
                .map(|metadata| EntryView {
                    digest: None,
                    can_replace: None,
                    name,
                    kind: if metadata.kind == EntryKind::File && metadata.len.is_none() {
                        EntryKindSpec::Unknown
                    } else {
                        metadata.kind.into()
                    },
                    size: metadata.len.map_or(0.0, as_number),
                    modified: metadata.mtime.map(as_number),
                    mode: metadata.mode.map(|mode| mode & 0o7777),
                })
        } else {
            let path = held
                .as_ref()
                .ok_or_else(|| invalid("Missing local destination"))?
                .child(&name);
            match tokio::task::spawn_blocking(move || std::fs::symlink_metadata(path))
                .await
                .map_err(invalid)?
            {
                Ok(metadata) => Some(local_entry_view(name, &metadata)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(sftp_failed(error.into())),
            }
        };
        if let Some(mut entry) = entry {
            let replaceable = if matches!(entry.kind, EntryKindSpec::File) {
                if let Some(known) = supported {
                    known
                } else {
                    let known = if let Some(session) = &sftp {
                        session.replacement_supported(folder).await
                    } else {
                        let folder = held
                            .clone()
                            .ok_or_else(|| invalid("Missing local destination"))?;
                        tokio::task::spawn_blocking(move || {
                            tauminus_pty::local_replacement_supported(&folder)
                        })
                        .await
                        .map_err(invalid)?
                    };
                    supported = Some(known);
                    known
                }
            } else {
                false
            };
            entry.can_replace = Some(replaceable);
            if fingerprint && replaceable {
                attach_fingerprint(&mut entry, folder, held.as_ref(), sftp.as_deref()).await?;
            }
            existing.push(entry);
        }
    }
    Ok(existing)
}

async fn attach_fingerprint(
    entry: &mut EntryView,
    folder: &str,
    held: Option<&tauminus_app::ports::TransferLocalPath>,
    sftp: Option<&dyn tauminus_app::ports::SftpPort>,
) -> Result<(), CommandError> {
    let version = if let Some(sftp) = sftp {
        FileVersion::remote(sftp, &tauminus_domain::remote_join(folder, &entry.name))
            .await
            .ok()
            .flatten()
    } else {
        let path = held
            .ok_or_else(|| invalid("Missing local destination"))?
            .child(&entry.name);
        tokio::task::spawn_blocking(move || {
            FileVersion::read_local_with(&path, tauminus_pty::open_regular_transfer_file)
        })
        .await
        .map_err(invalid)?
        .ok()
        .flatten()
    };
    if let Some(version) = version {
        entry.size = as_number(version.size);
        entry.modified = version.modified.map(as_number);
        entry.mode = version.mode;
        let mut digest = String::with_capacity(64);
        for byte in version.digest {
            use std::fmt::Write as _;
            let _ = write!(digest, "{byte:02x}");
        }
        entry.digest = Some(digest);
    }
    Ok(())
}

/// Inspects only the selected local path without following its final symlink.
#[tauri::command]
#[specta::specta]
pub(crate) async fn local_entry(path: String) -> Result<EntryView, CommandError> {
    let path = PathBuf::from(checked(&path)?);
    tauri::async_runtime::spawn_blocking(move || read_local_entry(&path))
        .await
        .map_err(|e| CommandError::new(ErrorCode::Internal, e.to_string()))?
}

fn read_local_entry(path: &Path) -> Result<EntryView, CommandError> {
    let metadata = path
        .symlink_metadata()
        .map_err(|e| CommandError::new(ErrorCode::NotFound, e.to_string()))?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("The file name cannot be represented as text"))?;
    Ok(local_entry_view(name.to_owned(), &metadata))
}

fn local_entry_view(name: String, metadata: &std::fs::Metadata) -> EntryView {
    let kind = if metadata.file_type().is_symlink() {
        EntryKindSpec::Link
    } else if metadata.is_dir() {
        EntryKindSpec::Dir
    } else if metadata.is_file() {
        EntryKindSpec::File
    } else {
        EntryKindSpec::Other
    };
    let modified = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| as_number(d.as_secs()));
    EntryView {
        digest: None,
        can_replace: None,
        name,
        kind,
        size: as_number(metadata.len()),
        modified,
        mode: mode_of(metadata),
    }
}

fn read_local(path: &Path, limit: usize) -> Result<Listing, CommandError> {
    let io = |e: std::io::Error| CommandError::new(ErrorCode::NotFound, e.to_string());
    let path = path.canonicalize().map_err(io)?;
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&path).map_err(io)? {
        if entries.len() == limit {
            return Err(CommandError::new(
                ErrorCode::LimitReached,
                format!("The folder contains more than {limit} entries"),
            ));
        }
        let entry = entry.map_err(io)?;
        entries.push(read_local_entry(&entry.path())?);
    }
    Ok(Listing {
        parent: path.parent().map(|p| p.to_string_lossy().into_owned()),
        path: path
            .to_str()
            .ok_or_else(|| invalid("This folder path cannot be represented as text"))?
            .to_owned(),
        entries,
    })
}

#[cfg(unix)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "Windows has no mode, and both versions share this signature"
)]
fn mode_of(metadata: &std::fs::Metadata) -> Option<u32> {
    use std::os::unix::fs::PermissionsExt;
    Some(metadata.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn mode_of(_metadata: &std::fs::Metadata) -> Option<u32> {
    None
}

/// The user's home folder, where the local side starts.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn local_home(home: State<'_, Home>) -> Result<String, CommandError> {
    home.0
        .as_ref()
        .map(|home| home.to_string_lossy().into_owned())
        .ok_or_else(|| CommandError::new(ErrorCode::NotFound, "no home folder"))
}

/// Copies a remote file into a local folder under its checked name.
// Enqueuing starts a Tokio transfer worker. Dispatch this command on Tauri's runtime.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri injects services separately from the wire fields"
)]
pub(crate) async fn transfer_download(
    grants: State<'_, TransferGrants>,
    files: State<'_, Arc<Files>>,
    id: u32,
    remote: String,
    into: String,
    overwrite: bool,
    plan: u32,
    operation: Option<u32>,
) -> Result<u32, CommandError> {
    let grants = grants.plan(plan)?;
    grants.begin_enqueue(operation)?;
    let result = async {
        let remote = checked(&remote)?;
        let into = checked(&into)?;
        let (destination, _, parent_row) = grants.folder(&files, into)?;
        grants
            .remote(&files, id, remote, TransferAccess::Read)
            .await?;
        let transfer = files.for_destination_stage(parent_row).download_selected(
            session(id),
            remote,
            &destination,
            overwrite,
            None,
        )?;
        u32::try_from(transfer)
            .map_err(|_| CommandError::new(ErrorCode::LimitReached, "too many transfers"))
    }
    .await;
    grants.finish_enqueue(operation, result)
}

/// Copies a local file into a remote folder under its name.
#[tauri::command(async)]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri injects transfer services separately from wire arguments"
)]
pub(crate) async fn transfer_upload(
    grants: State<'_, TransferGrants>,
    files: State<'_, Arc<Files>>,
    state: State<'_, UploadState>,
    id: u32,
    local: String,
    into: String,
    overwrite: bool,
    plan: u32,
    operation: Option<u32>,
) -> Result<u32, CommandError> {
    let grants = grants.plan(plan)?;
    grants.begin_enqueue(operation)?;
    let result = async {
        let local = checked(&local)?;
        let into = checked(&into)?;
        let source = grants.source(local)?.0;
        let parent_row = grants
            .remote(&files, id, into, TransferAccess::Write)
            .await?;
        let transfer = files.for_destination_stage(parent_row).upload_selected(
            session(id),
            &source,
            into,
            overwrite,
            state.0.clone(),
            None,
        )?;
        u32::try_from(transfer)
            .map_err(|_| CommandError::new(ErrorCode::LimitReached, "too many transfers"))
    }
    .await;
    grants.finish_enqueue(operation, result)
}

/// Copies a file of one host into a folder of another (or the same) host.
/// The bytes stream through this machine and touch no file on it.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::too_many_arguments,
    reason = "Tauri injects transfer services separately from wire arguments"
)]
pub(crate) async fn transfer_copy(
    grants: State<'_, TransferGrants>,
    files: State<'_, Arc<Files>>,
    state: State<'_, UploadState>,
    from: u32,
    path: String,
    to: u32,
    into: String,
    overwrite: bool,
    plan: u32,
    operation: Option<u32>,
) -> Result<u32, CommandError> {
    let grants = grants.plan(plan)?;
    grants.begin_enqueue(operation)?;
    let result = async {
        checked(&path)?;
        checked(&into)?;
        let parent_row = grants
            .remote(&files, to, &into, TransferAccess::Write)
            .await?;
        grants
            .remote(&files, from, &path, TransferAccess::Read)
            .await?;
        let transfer = files.for_destination_stage(parent_row).copy(
            session(from),
            checked(&path)?,
            session(to),
            checked(&into)?,
            overwrite,
            state.0.clone(),
        )?;
        u32::try_from(transfer)
            .map_err(|_| CommandError::new(ErrorCode::LimitReached, "too many transfers"))
    }
    .await;
    grants.finish_enqueue(operation, result)
}

/// A file picked in the SFTP page. None means this computer.
#[derive(Debug, Deserialize, Type)]
pub(crate) struct SftpCopySpec {
    from: Option<u32>,
    path: String,
    to: Option<u32>,
    into: String,
    name: String,
    replace: Option<FileVersionSpec>,
}

#[derive(Debug, Deserialize, Type)]
struct FileVersionSpec {
    digest: String,
    size: String,
    modified: Option<String>,
    mode: Option<u32>,
}

impl FileVersionSpec {
    fn parse(self) -> Result<FileVersion, CommandError> {
        let number = |value: String| value.parse::<u64>().map_err(invalid);
        let digest = self.digest.as_bytes();
        if digest.len() != 64 || !digest.iter().all(u8::is_ascii_hexdigit) {
            return Err(invalid("Invalid destination content digest"));
        }
        let mut bytes = [0; 32];
        let (pairs, _) = digest.as_chunks::<2>();
        for (byte, pair) in bytes.iter_mut().zip(pairs) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).map_err(invalid)?, 16)
                .map_err(invalid)?;
        }
        Ok(FileVersion {
            digest: bytes,
            size: number(self.size)?,
            modified: self.modified.map(number).transpose()?,
            mode: self.mode,
        })
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn transfer_sftp_file(
    grants: State<'_, TransferGrants>,
    files: State<'_, Arc<Files>>,
    project_files: State<'_, Arc<ProjectFiles>>,
    state: State<'_, UploadState>,
    spec: SftpCopySpec,
    plan: u32,
    operation: Option<u32>,
) -> Result<u32, CommandError> {
    let grants = grants.plan(plan)?;
    grants.begin_enqueue(operation)?;
    let result = async {
        let path = checked(&spec.path)?;
        let into = checked(&spec.into)?;
        let name = checked(&spec.name)?;
        let approval = spec.replace.map(FileVersionSpec::parse).transpose()?;
        let selected = Some((name, approval));
        let id = if let Some(to) = spec.to {
            let parent_row = grants
                .remote(&files, to, into, TransferAccess::Write)
                .await?;
            let queue = files.for_destination_stage(parent_row);
            if let Some(from) = spec.from {
                grants
                    .remote(&files, from, path, TransferAccess::Read)
                    .await?;
                queue.copy_as(
                    (session(from), path),
                    (session(to), into),
                    false,
                    state.0.clone(),
                    selected,
                )?
            } else {
                queue.upload_selected(
                    session(to),
                    &grants.source(path)?.0,
                    into,
                    false,
                    state.0.clone(),
                    selected,
                )?
            }
        } else if let Some(from) = spec.from {
            let (folder, _, parent_row) = grants.folder(&files, into)?;
            grants
                .remote(&files, from, path, TransferAccess::Read)
                .await?;
            files.for_destination_stage(parent_row).download_selected(
                session(from),
                path,
                &folder,
                false,
                selected,
            )?
        } else {
            return local::transfer_local_file(
                &files,
                &project_files,
                &grants,
                path,
                into,
                selected,
            );
        };
        u32::try_from(id)
            .map_err(|_| CommandError::new(ErrorCode::LimitReached, "too many transfers"))
    }
    .await;
    grants.finish_enqueue(operation, result)
}

#[derive(Debug, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ConflictChoiceSpec {
    Replace,
    Skip,
    KeepBoth,
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn transfer_resolve(
    files: State<'_, Arc<Files>>,
    broker: State<'_, Arc<PromptBroker>>,
    id: u32,
    revision: u32,
    choice: ConflictChoiceSpec,
    prompts: Channel<PromptRequest>,
) -> Result<(), CommandError> {
    let choice = match choice {
        ConflictChoiceSpec::Replace => ConflictChoice::Replace,
        ConflictChoiceSpec::Skip => ConflictChoice::Skip,
        ConflictChoiceSpec::KeepBoth => ConflictChoice::KeepBoth,
    };
    files
        .resolve_conflict(
            u64::from(id),
            u64::from(revision),
            choice,
            crate::ssh::prompter(&broker, prompts),
        )
        .await
        .map_err(Into::into)
}

#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn transfers_status(files: State<'_, Arc<Files>>) -> Vec<TransferView> {
    files
        .transfers()
        .into_iter()
        .map(TransferView::from)
        .collect()
}

// Cancellation can spawn part-file cleanup, and requeueing can start a worker.
// Dispatch those operations on the runtime even for synchronous queue APIs.
/// Stops a transfer for good and removes its part files. False when it
/// had ended already.
#[tauri::command(async)]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn transfer_cancel(files: State<'_, Arc<Files>>, id: u32) -> bool {
    files.cancel(u64::from(id))
}

/// Cancels each transfer of a group. Returns how many were still running
/// or waiting.
#[tauri::command(async)]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn transfer_cancel_group(files: State<'_, Arc<Files>>, ids: Vec<u32>) -> u32 {
    let ids: Vec<u64> = ids.into_iter().map(u64::from).collect();
    u32::try_from(files.cancel_many(&ids)).unwrap_or(u32::MAX)
}

/// Stops a transfer and keeps its part file, or holds a waiting one back.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn transfer_pause(files: State<'_, Arc<Files>>, id: u32) -> Result<(), CommandError> {
    Ok(files.pause(u64::from(id))?)
}

/// Puts a paused transfer back in the queue at its old place.
#[tauri::command(async)]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn transfer_resume(
    files: State<'_, Arc<Files>>,
    broker: State<'_, Arc<PromptBroker>>,
    id: u32,
    on_prompt: Channel<PromptRequest>,
) -> Result<(), CommandError> {
    Ok(files.resume_with_prompter(u64::from(id), crate::ssh::prompter(&broker, on_prompt))?)
}

/// Queues a failed transfer again.
#[tauri::command(async)]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn transfer_retry(
    files: State<'_, Arc<Files>>,
    broker: State<'_, Arc<PromptBroker>>,
    id: u32,
    on_prompt: Channel<PromptRequest>,
) -> Result<(), CommandError> {
    Ok(files.retry_with_prompter(u64::from(id), crate::ssh::prompter(&broker, on_prompt))?)
}

/// A transfer outcome the view handled: the row and the revision of it that
/// the view applied.
#[derive(Debug, Clone, Copy, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AckSpec {
    pub(crate) id: u32,
    pub(crate) revision: u32,
}

/// The view handled these finished transfers: they may be dropped from the
/// list as the history setting says. A row that is being cleaned or changed
/// since its revision, and an unknown or unfinished id, are ignored.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn transfers_ack(files: State<'_, Arc<Files>>, acks: Vec<AckSpec>) {
    let acks: Vec<(u64, u64)> = acks
        .into_iter()
        .map(|a| (u64::from(a.id), u64::from(a.revision)))
        .collect();
    files.acknowledge(&acks);
}

/// Removes the finished rows from the list. No file is touched.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn transfers_clear_history(files: State<'_, Arc<Files>>) -> u32 {
    u32::try_from(files.clear_history()).unwrap_or(u32::MAX)
}

/// The reader of `files.concurrent` and `files.historyKeep`: hands the
/// queue the values the settings hold now. Called at start and after each
/// change to the settings.
pub(crate) fn apply_settings(book: &SettingsBook, files: &Files) {
    let limits = TransferLimits::from_settings(|id| book.get(id, None).ok().map(|(v, _)| v));
    files.set_limits(limits);
}

#[cfg(test)]
mod tests;
