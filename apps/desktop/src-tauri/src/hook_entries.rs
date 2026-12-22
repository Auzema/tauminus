// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::host_dependencies::host;
use crate::ipc::{CommandError, ErrorCode};
use serde::Serialize;
use specta::Type;
use tauminus_agents::config_entry::{
    Answer, Change, ConfigEntries, Consent, EntryError, registry::Receipt,
};
use tauri::State;

pub(crate) struct Hooks(pub(crate) Option<ConfigEntries>);
impl Hooks {
    fn ready(&self) -> Result<&ConfigEntries, CommandError> {
        self.0
            .as_ref()
            .ok_or_else(|| CommandError::new(ErrorCode::StoreFailed, "Saved hosts are unavailable"))
    }
}

#[derive(Serialize, Type)]
pub(crate) struct HookEntryView {
    id: String,
    confirmed: bool,
    agent: String,
    file: String,
    line: String,
}
impl From<Receipt> for HookEntryView {
    fn from(row: Receipt) -> Self {
        let entry = row.added.entry;
        Self {
            id: row.id,
            confirmed: row.confirmed,
            agent: entry.cli.name().into(),
            file: entry.file,
            line: entry.line,
        }
    }
}
fn error(e: &EntryError) -> CommandError {
    CommandError::new(
        match e {
            EntryError::Unknown => ErrorCode::NotFound,
            EntryError::NoConsent | EntryError::Invalid => ErrorCode::InvalidArgument,
            _ => ErrorCode::StoreFailed,
        },
        e.to_string(),
    )
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_hook_entries(
    hooks: State<'_, Hooks>,
    host_id: Option<String>,
) -> Result<Vec<HookEntryView>, CommandError> {
    Ok(hooks
        .ready()?
        .list(&host(host_id)?)
        .map_err(|e| error(&e))?
        .into_iter()
        .map(Into::into)
        .collect())
}
#[tauri::command]
#[specta::specta]
pub(crate) async fn agent_hook_remove(
    hooks: State<'_, Hooks>,
    host_id: Option<String>,
    id: String,
    confirmed: bool,
) -> Result<(), CommandError> {
    if !confirmed {
        return Err(error(&EntryError::NoConsent));
    }
    let host = host(host_id)?;
    let entries = hooks.ready()?;
    let row = entries
        .list(&host)
        .map_err(|e| error(&e))?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| error(&EntryError::Unknown))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let consent = Consent {
        host: host.clone(),
        entry: row.added.entry,
        change: Change::Remove,
        answer: Answer::Yes,
        at_ms: u64::try_from(stamp).unwrap_or(u64::MAX),
    };
    entries
        .remove(&host, &id, Some(&consent))
        .await
        .map_err(|e| error(&e))
}
