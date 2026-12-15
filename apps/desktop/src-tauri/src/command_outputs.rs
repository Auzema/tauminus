// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Each command's full output over IPC (ADR 0048). The view asks to keep a
//! pane's output once it opens; whether the pane may is worked out here,
//! from the settings and the saved host, never from the view, and again
//! whenever either changes. The view claims an output only through
//! `history_record`, by the command's number; ids come from the backend.
//! Reading needs the vault open.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::SessionManager;
use tauminus_app::command_outputs::{
    CommandOutputs, NotWatched, OutputError, OutputRetention, Timing, Watching,
};
use tauminus_app::history::History;
use tauminus_app::settings::SettingsBook;
use tauminus_domain::command_output::{
    FullOutput, KeepOutput, MAX_COMMAND_OUTPUT, NotKept, OUTPUT_TAIL, Omitted, OutputId,
    OutputRecord, PlainCarry, encode_record, keeps_full_output, pane_keeps_output, plain_text,
};
use tauminus_domain::settings::Value;
use tauminus_domain::{HostId, PROD_TAG, SessionId, SessionKind, SessionMeta, TerminalSize};
use tauri::ipc::Channel;
use tauri::{Manager as _, State};

use crate::hosts::Hosts;
use crate::ipc::{CommandError, ErrorCode, GridSize, OutputChunk, SessionHandle};
use crate::settings::Settings;
use crate::sync::Gate;

/// What a read sends gathers into messages this large.
const READ_CHUNK: usize = 256 * 1024;
/// Panes whose session ended that are still remembered for a late claim.
const ENDED_ORIGINS: usize = 64;

impl From<OutputError> for CommandError {
    fn from(error: OutputError) -> Self {
        match error {
            OutputError::Vault(error) => error.into(),
            OutputError::Session(error) => error.into(),
            OutputError::NotFound(_) => Self::new(ErrorCode::NotFound, error.to_string()),
            OutputError::Store(_) => Self::new(ErrorCode::StoreFailed, error.to_string()),
        }
    }
}

/// Keeping full output, and what the view asked of it.
pub(crate) struct Outputs {
    /// `Err` when the writer thread would not start: nothing is kept.
    inner: Result<Arc<CommandOutputs>, String>,
    sessions: Arc<SessionManager>,
    /// Panes the view asked to keep, with the size it gave, to be watched
    /// again when a setting or a saved host changes.
    watched: Mutex<HashMap<SessionId, TerminalSize>>,
    /// The saved host each Telnet pane opened from: its session does not
    /// carry it.
    telnet: Mutex<HashMap<SessionId, HostId>>,
    /// What each watched pane was, kept a while after its session ends so
    /// a claim for its last command is checked as one while it ran.
    origins: Mutex<Origins>,
    /// Works out a pane's rules and applies them as one step, so rules
    /// read before a change never land after the change's own.
    policy: tokio::sync::Mutex<()>,
}

/// A watched pane's session and the saved host it opened from.
#[derive(Default)]
struct Origins {
    panes: HashMap<SessionId, (u64, SessionMeta, Option<HostId>)>,
    next: u64,
}

impl Outputs {
    fn kept(&self) -> Result<&Arc<CommandOutputs>, CommandError> {
        self.inner
            .as_ref()
            .map_err(|why| CommandError::new(ErrorCode::Unavailable, why.clone()))
    }

    /// Notes the saved host a Telnet pane opened from. Sessions that ended
    /// are forgotten here, so the map holds the open ones and a few more.
    pub(crate) fn telnet_opened(&self, id: SessionId, host: HostId) {
        let mut telnet = self.telnet.lock().unwrap_or_else(PoisonError::into_inner);
        telnet.retain(|session, _| self.sessions.meta(*session).is_ok());
        telnet.insert(id, host);
    }

    /// Notes what a watched pane is; of panes whose session ended, only the
    /// latest few stay.
    fn remember(&self, id: SessionId, meta: &SessionMeta, host: Option<HostId>) {
        let mut origins = self.origins.lock().unwrap_or_else(PoisonError::into_inner);
        origins.next += 1;
        let seq = origins.next;
        origins.panes.insert(id, (seq, meta.clone(), host));
        let mut ended: Vec<(u64, SessionId)> = origins
            .panes
            .iter()
            .filter(|(session, _)| self.sessions.meta(**session).is_err())
            .map(|(session, (seq, ..))| (*seq, *session))
            .collect();
        if ended.len() > ENDED_ORIGINS {
            ended.sort_unstable();
            for (_, session) in &ended[..ended.len() - ENDED_ORIGINS] {
                origins.panes.remove(session);
            }
        }
    }

    /// What pane `id` is: from its session while it runs, else as it was
    /// when watched. `None` for a pane never watched.
    fn origin(&self, id: SessionId) -> Option<(SessionMeta, Option<HostId>)> {
        if let Ok(meta) = self.sessions.meta(id) {
            let host = self.host_of(id, &meta);
            return Some((meta, host));
        }
        self.origins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .panes
            .get(&id)
            .map(|(_, meta, host)| (meta.clone(), host.clone()))
    }

    /// The saved host a pane opened from, as the backend knows it.
    fn host_of(&self, id: SessionId, meta: &SessionMeta) -> Option<HostId> {
        match (&meta.host, meta.kind) {
            (Some(saved), _) => Some(saved.id.clone()),
            (None, SessionKind::Telnet) => self
                .telnet
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .get(&id)
                .cloned(),
            (None, _) => None,
        }
    }
}

/// Builds the use case before any pane opens, so every session gets its
/// tap from its first byte, and tells the history once. Changes to the
/// settings or the saved hosts watch every pane again.
pub(crate) fn manage<R: tauri::Runtime>(
    app: &tauri::App<R>,
    local_data_dir: &std::path::Path,
    vault: &Arc<tauminus_app::vault::Vault>,
    sessions: &Arc<SessionManager>,
    history: &History,
) {
    // The saved retention from the start: the writer's first prune keeps
    // to it. Settings that would not read prune nothing.
    let saved = app.state::<Settings>().book().ok().map(retention);
    let kept = CommandOutputs::new(
        Arc::new(tauminus_store::FileOutputStore::new(
            local_data_dir.join("outputs"),
        )),
        Arc::clone(vault),
        Arc::clone(sessions),
        Timing::default(),
        saved,
    )
    .map(Arc::new)
    .map_err(|e| {
        tracing::error!(error = %e, "full command output is not kept");
        e.to_string()
    });
    if let Ok(outputs) = &kept {
        history.link_outputs(outputs.links());
    }
    app.manage(Outputs {
        inner: kept,
        sessions: Arc::clone(sessions),
        watched: Mutex::default(),
        telnet: Mutex::default(),
        origins: Mutex::default(),
        policy: tokio::sync::Mutex::new(()),
    });
    follow_changes(app, vault);
}

/// Watches every pane again, and applies the retention, after each change
/// to the settings or the saved hosts, and after each unlock: a pane that
/// opened before the vault had its key keeps output from then on.
fn follow_changes<R: tauri::Runtime>(app: &tauri::App<R>, vault: &Arc<tauminus_app::vault::Vault>) {
    let opened = Arc::clone(vault);
    let handle = app.handle().clone();
    tauri::async_runtime::spawn(async move {
        let mut open = opened.watch().await;
        while open.changed().await.is_ok() {
            if *open.borrow_and_update() {
                refresh(&handle).await;
            }
        }
    });
    let mut receivers = Vec::new();
    if let Ok(book) = app.state::<Settings>().book() {
        receivers.push(book.changes());
    }
    if let Ok(book) = app.state::<Hosts>().book() {
        receivers.push(book.changes());
    }
    for mut changes in receivers {
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            while changes.changed().await.is_ok() {
                refresh(&handle).await;
            }
        });
    }
}

/// Applies the settings as they are now to every pane the view watches.
pub(crate) async fn refresh<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    let state = app.state::<Outputs>();
    let Ok(outputs) = state.kept() else {
        return;
    };
    if let Ok(book) = app.state::<Settings>().book() {
        outputs.set_retention(retention(book));
    }
    let _policy = state.policy.lock().await;
    let sessions = app.state::<Arc<SessionManager>>();
    let panes: Vec<(SessionId, TerminalSize)> = {
        let mut watched = state.watched.lock().unwrap_or_else(PoisonError::into_inner);
        watched.retain(|session, _| sessions.meta(*session).is_ok());
        watched.iter().map(|(id, size)| (*id, *size)).collect()
    };
    // Panes of one host follow the same rules: read them once.
    let mut rules: HashMap<Option<HostId>, KeepOutput> = HashMap::new();
    for (id, size) in panes {
        let Ok(meta) = sessions.meta(id) else {
            continue;
        };
        let host = state.host_of(id, &meta);
        let keep = if let Some(keep) = rules.get(&host) {
            *keep
        } else {
            let keep = keep_for(app, host.as_ref()).await;
            rules.insert(host, keep);
            keep
        };
        if let Err(error) = outputs.watch(id, size, keep).await {
            tracing::warn!(%error, "could not watch a pane's full output again");
        }
    }
}

/// How long and how much full output stays: its own days, never past the
/// history's, and its own size.
pub(crate) fn retention(book: &SettingsBook) -> OutputRetention {
    let int = |id: &str| match book.get(id, None) {
        Ok((Value::Int(value), _)) => Some(value),
        _ => None,
    };
    let mut policy = OutputRetention::default();
    let day_ms: i64 = 24 * 60 * 60 * 1000;
    if let Some(days) = int("history.fullOutputDays") {
        policy.max_age_ms = days.saturating_mul(day_ms);
    }
    // 0 keeps the history until its size limit: no cap from it.
    if let Some(days) = int("history.retentionDays").filter(|days| *days > 0) {
        policy.max_age_ms = policy.max_age_ms.min(days.saturating_mul(day_ms));
    }
    if let Some(mib) = int("history.fullOutputMiB").and_then(|mib| u64::try_from(mib).ok()) {
        policy.max_bytes = mib.saturating_mul(1 << 20);
    }
    policy
}

/// What the settings and the saved host `host` say about keeping a pane's
/// full output. Any doubt keeps none: settings that would not read, a
/// host that is gone, or one another device changed that was not seen.
async fn keep_for<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    host: Option<&HostId>,
) -> KeepOutput {
    let settings = app.state::<Settings>();
    let flag = |id: &str, host: Option<&HostId>| {
        settings
            .book()
            .is_ok_and(|book| matches!(book.get(id, host), Ok((Value::Bool(true), _))))
    };
    // Without shell integration the view numbers no command it records.
    let enabled = flag("history.enabled", None)
        && flag("history.keepFullOutput", None)
        && flag("terminal.shellIntegration", host);
    let mut keep = KeepOutput {
        enabled,
        host_records: false,
        host_own: None,
        prod: false,
    };
    let Some(id) = host else {
        return keep;
    };
    let hosts = app.state::<Hosts>();
    let Ok(book) = hosts.book() else {
        return keep;
    };
    {
        let reading = book.reading().await;
        let Some(saved) = reading.host(id) else {
            return keep;
        };
        keep.host_records = reading.records_history(id).unwrap_or(false);
        keep.host_own = saved.settings.history;
        keep.prod = saved.tags().iter().any(|tag| tag.as_str() == PROD_TAG);
    }
    // A host another device changed, unseen, records nothing.
    keep.host_records = keep.host_records
        && match app.try_state::<Gate>() {
            Some(gate) => gate.passes(&hosts, id).await,
            None => false,
        };
    keep
}

/// Why a pane keeps no full output.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum NotKeptSpec {
    /// A serial line, Mosh, a tmux client, or an agent's pane.
    Pane,
    /// History, keeping full output, or shell integration is off.
    Disabled,
    HostHistoryOff,
    /// A prod host keeps none unless its own history is on.
    Prod,
    NoVault,
    /// The vault must be unlocked once first.
    NoKey,
    /// The pane opened before full output was kept.
    Untapped,
    /// The pane's commands could no longer be told apart.
    Parted,
    /// A later change to the pane came first.
    Superseded,
}

impl From<NotWatched> for NotKeptSpec {
    fn from(why: NotWatched) -> Self {
        match why {
            NotWatched::NotKept(NotKept::Pane) => Self::Pane,
            NotWatched::NotKept(NotKept::Disabled) => Self::Disabled,
            NotWatched::NotKept(NotKept::HostHistoryOff) => Self::HostHistoryOff,
            NotWatched::NotKept(NotKept::Prod) => Self::Prod,
            NotWatched::NoVault => Self::NoVault,
            NotWatched::NoKey => Self::NoKey,
            NotWatched::Untapped => Self::Untapped,
            NotWatched::Parted => Self::Parted,
            NotWatched::Superseded => Self::Superseded,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OutputWatchSpec {
    pub(crate) on: bool,
    pub(crate) why: Option<NotKeptSpec>,
}

/// Keeps the full output of `session`'s commands from the next one that
/// starts, when its pane may; `size` is the terminal's. Asked once a pane
/// opens; the backend asks again when a setting or a saved host changes.
#[tauri::command]
#[specta::specta]
pub(crate) async fn command_output_watch<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    outputs: State<'_, Outputs>,
    sessions: State<'_, Arc<SessionManager>>,
    session: SessionHandle,
    size: GridSize,
) -> Result<OutputWatchSpec, CommandError> {
    let kept = outputs.kept()?;
    let id = SessionId::from(session);
    let size: TerminalSize = size.try_into()?;
    let meta = sessions.meta(id)?;
    let host = outputs.host_of(id, &meta);
    if pane_keeps_output(&meta) {
        let mut watched = outputs
            .watched
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        watched.retain(|session, _| sessions.meta(*session).is_ok());
        watched.insert(id, size);
        outputs.remember(id, &meta, host.clone());
    }
    let _policy = outputs.policy.lock().await;
    let keep = keep_for(&app, host.as_ref()).await;
    Ok(match kept.watch(id, size, keep).await? {
        Watching::On => OutputWatchSpec {
            on: true,
            why: None,
        },
        Watching::Off(why) => OutputWatchSpec {
            on: false,
            why: Some(why.into()),
        },
    })
}

/// A command's number from its marks, and the status its `D` carried.
#[derive(Debug, Clone, Copy, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MarkSpec {
    pub(crate) ordinal: u32,
    #[serde(default)]
    pub(crate) exit: Option<i32>,
}

/// A command's kept output, as a history entry names it.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FullOutputSpec {
    pub(crate) id: String,
    /// Bytes of output kept.
    pub(crate) bytes: f64,
    /// Some output was left out for size or because the disk fell behind.
    pub(crate) cut: bool,
    /// The file is still there; `false` once the retention took it.
    pub(crate) kept: bool,
}

impl From<FullOutput> for FullOutputSpec {
    #[expect(
        clippy::cast_precision_loss,
        reason = "an output is at most 64 MiB, far inside f64's exact range"
    )]
    fn from(output: FullOutput) -> Self {
        Self {
            id: output.id.to_string(),
            bytes: output.bytes as f64,
            cut: output.cut,
            kept: true,
        }
    }
}

/// The output of the command the view is recording, when it was kept: by
/// the session's command `mark`, and only when the pane is the host
/// `entry_host` names and may still keep output. `None` otherwise.
pub(crate) async fn claim<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    session: SessionId,
    mark: MarkSpec,
    entry_host: Option<&str>,
) -> Option<FullOutput> {
    let outputs = app.state::<Outputs>();
    let kept = outputs.kept().ok()?;
    // The table outlives an ended session for a minute, so the view can
    // claim its last commands: checked as the pane was, under today's rules.
    let allowed = match outputs.origin(session) {
        Some((meta, host)) => {
            host.as_ref().map(HostId::as_str) == entry_host
                && keeps_full_output(&meta, keep_for(app, host.as_ref()).await).is_ok()
        }
        None => false,
    };
    if !allowed {
        kept.discard(session, mark.ordinal);
        return None;
    }
    kept.claim(session, mark.ordinal, mark.exit)
}

/// The history keeps no entry for the command: its output goes.
pub(crate) fn discard<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    session: SessionId,
    mark: MarkSpec,
) {
    if let Ok(kept) = app.state::<Outputs>().kept() {
        kept.discard(session, mark.ordinal);
    }
}

/// Which of `ids` are still on disk; all of them when a file could not be
/// looked at, so a viewer says why it cannot open one instead.
pub(crate) async fn present(outputs: &Outputs, ids: Vec<OutputId>) -> HashSet<OutputId> {
    let Ok(kept) = outputs.kept() else {
        return HashSet::new();
    };
    match kept.present(ids.clone()).await {
        Ok(present) => present,
        Err(error) => {
            tracing::warn!(%error, "could not look for full outputs");
            ids.into_iter().collect()
        }
    }
}

/// How a read hands out an output.
#[derive(Debug, Clone, Copy, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum OutputFormatSpec {
    /// Its records, checked and encoded again: the viewer plays them.
    Records,
    /// Its text, without escapes: for copying and saving as text.
    Text,
    /// What the shell printed, escapes and all: a terminal log.
    Raw,
}

#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OutputReadDone {
    /// The output ended as it was kept; `false`: it stops where a crash
    /// cut it.
    pub(crate) complete: bool,
}

/// Sends output `id` on `on_chunk` as `format`, in order, then an empty
/// chunk. Needs the vault open.
#[tauri::command]
#[specta::specta]
pub(crate) async fn command_output_read(
    outputs: State<'_, Outputs>,
    id: String,
    format: OutputFormatSpec,
    on_chunk: Channel<OutputChunk>,
) -> Result<OutputReadDone, CommandError> {
    let kept = outputs.kept()?;
    OutputId::parse(&id)
        .map_err(|e| CommandError::new(ErrorCode::InvalidArgument, e.to_string()))?;
    let unavailable = || CommandError::new(ErrorCode::Unavailable, "Output channel closed");
    let sending = on_chunk.clone();
    let shared = Arc::new(Mutex::new(Some(Gather::new(format))));
    let filling = Arc::clone(&shared);
    let complete = kept
        .read(&id, move |record| {
            let mut gather = filling.lock().unwrap_or_else(PoisonError::into_inner);
            let Some(state) = gather.as_mut() else {
                return false;
            };
            state.push(&record);
            if state.out.len() < READ_CHUNK {
                return true;
            }
            let chunk = std::mem::replace(&mut state.out, Vec::with_capacity(READ_CHUNK));
            if sending.send(OutputChunk(chunk)).is_err() {
                *gather = None;
                return false;
            }
            true
        })
        .await?;
    let rest = shared
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .ok_or_else(unavailable)?
        .finish();
    if !rest.is_empty() {
        on_chunk
            .send(OutputChunk(rest))
            .map_err(|_| unavailable())?;
    }
    // Channel delivery is ordered, but the command reply can overtake it.
    on_chunk
        .send(OutputChunk(Vec::new()))
        .map_err(|_| unavailable())?;
    Ok(OutputReadDone { complete })
}

/// Turns records into what a read sends.
struct Gather {
    format: OutputFormatSpec,
    out: Vec<u8>,
    carry: PlainCarry,
}

impl Gather {
    fn new(format: OutputFormatSpec) -> Self {
        Self {
            format,
            out: Vec::with_capacity(READ_CHUNK),
            carry: PlainCarry::new(),
        }
    }

    fn push(&mut self, record: &OutputRecord) {
        match (self.format, record) {
            (OutputFormatSpec::Records, record) => encode_record(record, &mut self.out),
            (OutputFormatSpec::Text, OutputRecord::Bytes(bytes)) => self
                .out
                .extend_from_slice(plain_text(bytes, &mut self.carry).as_bytes()),
            (OutputFormatSpec::Raw, OutputRecord::Bytes(bytes)) => {
                self.out.extend_from_slice(bytes);
            }
            (format, OutputRecord::Omitted { why, bytes }) => {
                let note = left_out(*why, *bytes);
                if matches!(format, OutputFormatSpec::Text) {
                    let pending = self.carry.finish();
                    self.out.extend_from_slice(pending.as_bytes());
                    self.out.extend_from_slice(format!("\n{note}\n").as_bytes());
                } else {
                    // Reset attributes first, so the note reads plainly.
                    self.out
                        .extend_from_slice(format!("\u{1b}[0m\r\n{note}\r\n").as_bytes());
                }
            }
            _ => {}
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if matches!(self.format, OutputFormatSpec::Text) {
            let rest = self.carry.finish();
            self.out.extend_from_slice(rest.as_bytes());
        }
        self.out
    }
}

/// The note a text or log export carries where output was left out.
fn left_out(why: Omitted, bytes: u64) -> String {
    let size = size_text(bytes);
    match why {
        Omitted::AltScreen => format!("[{size} of full-screen output not kept]"),
        Omitted::Cap => format!(
            "[{size} not kept: output past {} MiB keeps its last {} MiB]",
            MAX_COMMAND_OUTPUT >> 20,
            OUTPUT_TAIL >> 20
        ),
        Omitted::Behind => format!("[{size} not kept: the disk fell behind]"),
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "a size shown to one decimal place"
)]
fn size_text(bytes: u64) -> String {
    const KIB: u64 = 1 << 10;
    const MIB: u64 = 1 << 20;
    if bytes >= MIB {
        format!("{:.1} MiB", bytes as f64 / MIB as f64)
    } else if bytes >= KIB {
        format!("{:.1} KiB", bytes as f64 / KIB as f64)
    } else {
        format!("{bytes} B")
    }
}

#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OutputUsageSpec {
    pub(crate) files: u32,
    pub(crate) bytes: f64,
}

/// How much full output is on this computer. Needs no unlock.
#[tauri::command]
#[specta::specta]
pub(crate) async fn command_outputs_usage(
    outputs: State<'_, Outputs>,
) -> Result<OutputUsageSpec, CommandError> {
    let usage = outputs.kept()?.usage().await?;
    #[expect(
        clippy::cast_precision_loss,
        reason = "bytes on disk well inside f64's exact range"
    )]
    Ok(OutputUsageSpec {
        files: u32::try_from(usage.files).unwrap_or(u32::MAX),
        bytes: usage.bytes as f64,
    })
}

/// Deletes every full output: the history stops naming them first, so a
/// failure leaves files for the next sweep rather than entries naming
/// nothing. Needs the vault open. Returns how many files went.
#[tauri::command]
#[specta::specta]
pub(crate) async fn command_outputs_clear(
    outputs: State<'_, Outputs>,
    history: State<'_, Arc<History>>,
) -> Result<u32, CommandError> {
    let kept = outputs.kept()?;
    history.unlink_outputs().await?;
    Ok(u32::try_from(kept.clear().await?).unwrap_or(u32::MAX))
}

#[cfg(test)]
mod tests;
