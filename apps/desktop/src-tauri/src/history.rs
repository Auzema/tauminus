// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The command history over IPC. The view sends each command it saw run;
//! the backend decides whether the host records history and where the
//! entry goes. Searching needs the vault open.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::history::{History, HistoryError, Recorded};
use tauminus_domain::{ExitFilter, HistoryEntry, HistoryHit, HistoryQuery};
use tauri::State;

use crate::command_outputs::{FullOutputSpec, MarkSpec, Outputs};
use crate::ipc::{CommandError, ErrorCode, SessionHandle};

impl From<HistoryError> for CommandError {
    fn from(error: HistoryError) -> Self {
        let code = match &error {
            HistoryError::Locked => ErrorCode::VaultLocked,
            HistoryError::NoVault => ErrorCode::NotFound,
            HistoryError::Invalid(_) => ErrorCode::InvalidArgument,
            HistoryError::Store(_) | HistoryError::Stale => ErrorCode::StoreFailed,
            HistoryError::Busy(_) => ErrorCode::Unavailable,
        };
        Self::new(code, error.to_string())
    }
}

/// A command the view saw run.
#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HistoryRecordSpec {
    /// The saved host, or `null` for a local shell or an ad hoc connect.
    #[serde(default)]
    pub(crate) host: Option<String>,
    #[serde(default)]
    pub(crate) project: Option<String>,
    #[serde(default)]
    pub(crate) session: Option<String>,
    pub(crate) label: String,
    pub(crate) command: String,
    #[serde(default)]
    pub(crate) output: String,
    #[serde(default)]
    pub(crate) exit: Option<i32>,
    /// When the command started, in seconds since the Unix epoch; the
    /// entry is recorded later, when its output ends. Within the last day,
    /// or now.
    #[serde(default)]
    pub(crate) started: Option<u32>,
    /// The pane's session, and the command's number from its marks: its
    /// full output, when it was kept, goes with the entry (ADR 0048).
    #[serde(default)]
    pub(crate) terminal: Option<SessionHandle>,
    #[serde(default)]
    pub(crate) mark: Option<MarkSpec>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum RecordedSpec {
    Stored,
    Sealed,
    Dropped,
}

/// What became of a recorded command, and the full output its entry
/// names.
#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecordResultSpec {
    pub(crate) recorded: RecordedSpec,
    pub(crate) full_output: Option<FullOutputSpec>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum ExitFilterSpec {
    #[default]
    Any,
    Success,
    Failure,
}

#[derive(Debug, Clone, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HistoryQuerySpec {
    #[serde(default)]
    pub(crate) text: String,
    /// A saved host's id; `""` for local and ad hoc sessions; `null` for all.
    #[serde(default)]
    pub(crate) host: Option<String>,
    #[serde(default)]
    pub(crate) project: Option<String>,
    #[serde(default)]
    pub(crate) session: Option<String>,
    #[serde(default)]
    pub(crate) from_ms: Option<f64>,
    #[serde(default)]
    pub(crate) to_ms: Option<f64>,
    #[serde(default)]
    pub(crate) exit: ExitFilterSpec,
    pub(crate) limit: u32,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct HistoryHitSpec {
    /// Pass to `history_output` for the full output.
    pub(crate) id: u32,
    pub(crate) host: Option<String>,
    pub(crate) project: Option<String>,
    pub(crate) session: Option<String>,
    pub(crate) label: String,
    /// Seconds since the Unix epoch.
    pub(crate) at: u32,
    pub(crate) exit: Option<i32>,
    pub(crate) command: String,
    /// Matched output, with matches between U+0001 and U+0002.
    pub(crate) snippet: String,
    /// The command's whole output, when it was kept.
    pub(crate) full_output: Option<FullOutputSpec>,
}

impl From<HistoryHit> for HistoryHitSpec {
    fn from(hit: HistoryHit) -> Self {
        Self {
            // Rows past 4 billion would need a new id type; that is decades
            // of commands at any typing speed.
            id: u32::try_from(hit.id).unwrap_or(u32::MAX),
            host: hit.host,
            project: hit.project,
            session: hit.session,
            label: hit.label,
            at: u32::try_from(hit.at_ms / 1000).unwrap_or(u32::MAX),
            exit: hit.exit,
            command: hit.command,
            snippet: hit.snippet,
            full_output: hit.full_output.map(FullOutputSpec::from),
        }
    }
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a time from the view is whole milliseconds well inside i64"
)]
fn millis(value: Option<f64>) -> Option<i64> {
    value.filter(|v| v.is_finite()).map(|v| v as i64)
}

/// The view's start time, kept within the last day so a wrong clock in the
/// view cannot date an entry into the future or the distant past.
fn started_at(started: Option<u32>, now_ms: i64) -> i64 {
    const DAY_MS: i64 = 24 * 60 * 60 * 1000;
    started.map_or(now_ms, |s| {
        (i64::from(s) * 1000).clamp(now_ms - DAY_MS, now_ms)
    })
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

type HistoryState<'a> = State<'a, Arc<History>>;

pub(crate) fn retention(book: &tauminus_app::settings::SettingsBook) -> tauminus_domain::Retention {
    let mut policy = tauminus_domain::Retention::default();
    if let Ok((tauminus_domain::settings::Value::Int(days), _)) =
        book.get("history.retentionDays", None)
        && let Ok(days) = u32::try_from(days)
    {
        policy.max_days = days;
    }
    policy
}

/// Keeps a command, unless its host has history turned off, with its full
/// output when that was kept. An output the history does not keep goes.
#[tauri::command]
#[specta::specta]
pub(crate) async fn history_record<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    history: HistoryState<'_>,
    hosts: State<'_, crate::hosts::Hosts>,
    settings: State<'_, crate::settings::Settings>,
    gate: State<'_, crate::sync::Gate>,
    entry: HistoryRecordSpec,
) -> Result<RecordResultSpec, CommandError> {
    let marked = entry
        .terminal
        .zip(entry.mark)
        .map(|(terminal, mark)| (tauminus_domain::SessionId::from(terminal), mark));
    let dropped = || {
        if let Some((session, mark)) = marked {
            crate::command_outputs::discard(&app, session, mark);
        }
        Ok::<_, CommandError>(RecordResultSpec {
            recorded: RecordedSpec::Dropped,
            full_output: None,
        })
    };
    // Whatever stops the entry, its marked output goes with it.
    let failed = |error: CommandError| {
        let _ = dropped();
        Err(error)
    };
    let book = match settings.book() {
        Ok(book) => book,
        Err(error) => return failed(error),
    };
    if !matches!(
        book.get("history.enabled", None),
        Ok((tauminus_domain::settings::Value::Bool(true), _))
    ) {
        return dropped();
    }
    if let Some(host) = &entry.host {
        let id = match tauminus_domain::HostId::parse(host) {
            Ok(id) => id,
            Err(e) => {
                return failed(CommandError::new(ErrorCode::InvalidArgument, e.to_string()));
            }
        };
        let book = match hosts.book() {
            Ok(book) => book,
            Err(error) => return failed(error),
        };
        // A host deleted since the session opened records nothing.
        let records = book.records_history(&id).await.unwrap_or(false)
            // A host another device changed, unseen, records nothing.
            && gate.passes(&hosts, &id).await;
        if !records {
            return dropped();
        }
    }
    let full_output = match marked {
        Some((session, mark)) => {
            crate::command_outputs::claim(&app, session, mark, entry.host.as_deref()).await
        }
        None => None,
    };
    let now = now_ms();
    let at_ms = started_at(entry.started, now);
    let recorded = history
        .record(HistoryEntry {
            host: entry.host,
            project: entry.project,
            session: entry.session,
            label: entry.label,
            at_ms,
            command: entry.command,
            output: entry.output,
            exit: entry.exit,
            full_output: full_output.clone(),
        })
        .await;
    let recorded = match recorded {
        Ok(Recorded::Stored) => RecordedSpec::Stored,
        Ok(Recorded::Sealed) => RecordedSpec::Sealed,
        Ok(Recorded::Dropped) => return dropped(),
        // An entry that is not kept names nothing: its output goes.
        Err(error) => return failed(error.into()),
    };
    Ok(RecordResultSpec {
        recorded,
        full_output: full_output.map(FullOutputSpec::from),
    })
}

/// Commands only, newest first. Local shell history excludes ad hoc connections.
#[tauri::command]
#[specta::specta]
pub(crate) async fn history_recent_commands(
    history: HistoryState<'_>,
    host: String,
) -> Result<Vec<String>, CommandError> {
    Ok(history.recent_commands(host).await?)
}

/// Newest first. Needs the vault open.
#[tauri::command]
#[specta::specta]
pub(crate) async fn history_search(
    history: HistoryState<'_>,
    outputs: State<'_, Outputs>,
    query: HistoryQuerySpec,
) -> Result<Vec<HistoryHitSpec>, CommandError> {
    let query = HistoryQuery {
        text: query.text,
        host: query.host,
        project: query.project,
        session: query.session,
        from_ms: millis(query.from_ms),
        to_ms: millis(query.to_ms),
        exit: match query.exit {
            ExitFilterSpec::Any => ExitFilter::Any,
            ExitFilterSpec::Success => ExitFilter::Success,
            ExitFilterSpec::Failure => ExitFilter::Failure,
        },
        limit: query.limit,
    };
    let hits = history.search(query).await?;
    let named: Vec<_> = hits
        .iter()
        .filter_map(|hit| hit.full_output.as_ref().map(|output| output.id.clone()))
        .collect();
    // One look per output on the page, so a row can say its output is gone.
    let present = crate::command_outputs::present(&outputs, named).await;
    Ok(hits
        .into_iter()
        .map(|hit| {
            let kept = hit
                .full_output
                .as_ref()
                .is_some_and(|output| present.contains(&output.id));
            let mut spec = HistoryHitSpec::from(hit);
            if let Some(output) = spec.full_output.as_mut() {
                output.kept = kept;
            }
            spec
        })
        .collect())
}

/// One command's full output.
#[tauri::command]
#[specta::specta]
pub(crate) async fn history_output(
    history: HistoryState<'_>,
    id: u32,
) -> Result<Option<String>, CommandError> {
    Ok(history.output(i64::from(id)).await?)
}

/// Forgets one saved host's commands (`""` for local sessions), or all.
/// Returns how many went.
#[tauri::command]
#[specta::specta]
pub(crate) async fn history_clear(
    history: HistoryState<'_>,
    host: Option<String>,
) -> Result<u32, CommandError> {
    let removed = history.clear(host).await?;
    Ok(u32::try_from(removed).unwrap_or(u32::MAX))
}

/// Deletes only this session's commands, including its indexed output.
#[tauri::command]
#[specta::specta]
pub(crate) async fn history_clear_session(
    history: HistoryState<'_>,
    session: String,
) -> Result<u32, CommandError> {
    Ok(u32::try_from(history.clear_session(session).await?).unwrap_or(u32::MAX))
}

/// Directory on this device containing history.db and the recordings directory.
#[tauri::command]
#[specta::specta]
#[expect(
    clippy::needless_pass_by_value,
    reason = "Tauri injects State by value into command handlers"
)]
pub(crate) fn history_storage(paths: State<'_, crate::Paths>) -> String {
    paths.config_dir.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests;
