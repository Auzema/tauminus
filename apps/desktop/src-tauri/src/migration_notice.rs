// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The notice for the removed per-host tmux settings (ADR 0044).
//!
//! `hosts.json` of version 16 or older may hold a `tmux` session name and
//! a tmux-tabs flag on a host or a group. This build drops both. The store reports
//! what it dropped once per state of the file, this module keeps the report as
//! one device-only row in `state.db` that stays until the user dismisses it,
//! and the view shows one notice from it. A row that exists is never replaced:
//! a dismissed notice stays dismissed even if the same old file is read again.

use std::collections::HashMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauminus_app::state::StateStore;
use tauminus_domain::Inventory;
use tauminus_store::{LeftoverOwner, TmuxLeftover};
use tauri::State;

use crate::hosts::Hosts;
use crate::ipc::{CommandError, ErrorCode};
use crate::settings::StateDb;

/// The device setting that holds the row. Not in the settings registry, so
/// the settings book leaves it alone (as it does `_import.legacy`).
const ROW: &str = "_migration.tmux-join";

/// What the store reported at startup, until the row takes it.
#[derive(Default)]
pub(crate) struct Pending(Mutex<Vec<TmuxLeftover>>);

impl Pending {
    pub(crate) fn set(&self, leftovers: Vec<TmuxLeftover>) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = leftovers;
    }

    fn take(&self) -> Vec<TmuxLeftover> {
        std::mem::take(
            &mut *self
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    v: u32,
    state: RowState,
    items: Vec<Item>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum RowState {
    Pending,
    Dismissed,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Item {
    group: bool,
    id: String,
    session: Option<String>,
}

fn encode(row: &Row) -> String {
    serde_json::to_string(row).unwrap_or_default()
}

fn items_of(leftovers: Vec<TmuxLeftover>) -> Vec<Item> {
    leftovers
        .into_iter()
        .map(|l| Item {
            group: l.owner == LeftoverOwner::Group,
            id: l.id,
            session: l.session.filter(|s| !s.is_empty()),
        })
        .collect()
}

/// The words of the notice. Names of hosts and groups come from the saved
/// list, and the id stands in for one that is gone. Hosts whose setting was
/// `off`, or only the tabs flag, need no action and are not listed. Empty
/// when nobody held a session. O(items + hosts).
fn text_of(items: &[Item], inventory: &Inventory) -> Option<String> {
    let mut listed = Vec::new();
    for item in items {
        let Some(session) = &item.session else {
            continue;
        };
        if item.group {
            let hosts = group_hosts(inventory, &item.id);
            let name = tauminus_domain::GroupId::parse(&item.id)
                .ok()
                .and_then(|id| inventory.group(&id).map(|g| g.name.as_str().to_owned()))
                .unwrap_or_else(|| item.id.clone());
            listed.push(format!(
                "group {name}, {hosts} host{} (session {session})",
                if hosts == 1 { "" } else { "s" }
            ));
        } else {
            let name = tauminus_domain::HostId::parse(&item.id)
                .ok()
                .and_then(|id| inventory.host(&id).map(|h| h.label.as_str().to_owned()))
                .unwrap_or_else(|| item.id.clone());
            listed.push(format!("{name} (session {session})"));
        }
    }
    if listed.is_empty() {
        return None;
    }
    Some(format!(
        "Tauminus no longer joins a tmux session when it connects. These had one: {}. \
         The sessions are still on the hosts. Open one with the command palette: Attach tmux session.",
        listed.join(", ")
    ))
}

/// Hosts that sit under group `id`, at any depth. O(hosts x depth).
fn group_hosts(inventory: &Inventory, id: &str) -> usize {
    let parents: HashMap<&str, Option<&str>> = inventory
        .groups()
        .map(|g| {
            (
                g.id.as_str(),
                g.parent.as_ref().map(tauminus_domain::GroupId::as_str),
            )
        })
        .collect();
    inventory
        .hosts()
        .filter(|host| {
            let mut at = host.group.as_ref().map(tauminus_domain::GroupId::as_str);
            // A group chain is bounded by the group count: a loop ends.
            for _ in 0..=parents.len() {
                match at {
                    Some(group) if group == id => return true,
                    Some(group) => at = parents.get(group).copied().flatten(),
                    None => return false,
                }
            }
            false
        })
        .count()
}

/// The notice to show, or `None`. The first call after a load that dropped
/// something writes the row, and later calls read it. A row already there
/// wins over a new report.
async fn show(
    store: &dyn StateStore,
    inventory: &Inventory,
    reported: Vec<TmuxLeftover>,
) -> Result<Option<String>, CommandError> {
    let failed = |e: tauminus_app::state::StateError| {
        CommandError::new(ErrorCode::StoreFailed, e.to_string())
    };
    let existing = store.setting(ROW.to_owned()).await.map_err(failed)?;
    let row = match existing.as_deref().map(serde_json::from_str::<Row>) {
        Some(Ok(row)) => row,
        // A row this build cannot read is left as it is.
        Some(Err(_)) => return Ok(None),
        None if reported.is_empty() => return Ok(None),
        None => {
            let row = Row {
                v: 1,
                state: RowState::Pending,
                items: items_of(reported),
            };
            store
                .put_setting(ROW.to_owned(), encode(&row))
                .await
                .map_err(failed)?;
            row
        }
    };
    if row.state != RowState::Pending || row.v != 1 {
        return Ok(None);
    }
    Ok(text_of(&row.items, inventory))
}

/// Keeps the row but marks it dismissed, so the notice never shows again.
async fn dismiss(store: &dyn StateStore) -> Result<(), CommandError> {
    let failed = |e: tauminus_app::state::StateError| {
        CommandError::new(ErrorCode::StoreFailed, e.to_string())
    };
    let existing = store.setting(ROW.to_owned()).await.map_err(failed)?;
    let Some(Ok(mut row)) = existing.as_deref().map(serde_json::from_str::<Row>) else {
        return Ok(());
    };
    row.state = RowState::Dismissed;
    store
        .put_setting(ROW.to_owned(), encode(&row))
        .await
        .map_err(failed)
}

/// The notice for the first window that asks after a load that dropped tmux
/// settings, and the same notice after, until it is dismissed.
#[tauri::command]
#[specta::specta]
pub(crate) async fn migration_notice_get(
    state: State<'_, StateDb>,
    hosts: State<'_, Hosts>,
    pending: State<'_, Pending>,
) -> Result<Option<String>, CommandError> {
    let store = store_of(&state)?;
    let inventory = hosts.book()?.snapshot().await;
    show(store, &inventory, pending.take()).await
}

/// Marks the notice dismissed for good.
#[tauri::command]
#[specta::specta]
pub(crate) async fn migration_notice_dismiss(
    state: State<'_, StateDb>,
) -> Result<(), CommandError> {
    dismiss(store_of(&state)?).await
}

fn store_of(state: &StateDb) -> Result<&dyn StateStore, CommandError> {
    state
        .store
        .as_ref()
        .map(AsRef::as_ref)
        .map_err(|why| CommandError::new(ErrorCode::StoreFailed, why.clone()))
}

#[cfg(test)]
mod tests;
