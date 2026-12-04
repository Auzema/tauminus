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
use std::sync::{Arc, Mutex};

use serde::{Deserialize, Serialize};
use tauminus_app::state::StateStore;
use tauminus_domain::Inventory;
use tauminus_store::{JsonHostStore, LeftoverOwner, TmuxLeftover};
use tauri::State;

use crate::hosts::Hosts;
use crate::ipc::{CommandError, ErrorCode};
use crate::settings::StateDb;

/// The device setting that holds the row. Not in the settings registry, so
/// the settings book leaves it alone (as it does `_import.legacy`).
const ROW: &str = "_migration.tmux-join";

/// What the store reported at startup, kept until the row holds it durably.
/// A read only looks at it: it goes once the write succeeded, so a failed
/// write leaves it for the next read, and the store keeps its own copy beside
/// `hosts.json` for a restart in between.
#[derive(Default)]
pub(crate) struct Pending {
    items: Mutex<Vec<TmuxLeftover>>,
    store: Option<Arc<JsonHostStore>>,
}

impl Pending {
    pub(crate) fn new(store: Arc<JsonHostStore>) -> Self {
        Self {
            items: Mutex::default(),
            store: Some(store),
        }
    }

    pub(crate) fn set(&self, leftovers: Vec<TmuxLeftover>) {
        *self
            .items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = leftovers;
    }

    fn peek(&self) -> Vec<TmuxLeftover> {
        self.items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// The row holds the report: drop it, here and beside the file.
    fn stored(&self) {
        self.items
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
        if let Some(store) = &self.store {
            store.mark_tmux_notice_stored();
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    v: u32,
    state: RowState,
    items: Vec<Item>,
    /// How many more hosts and groups held a value than `items` lists.
    #[serde(default)]
    more: u32,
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

/// The most bytes the row may take. The setting limit is 16 KiB; the rest is
/// left so nothing near the limit is ever written.
const ROW_BUDGET: usize = 12 * 1024;

/// A name as the row keeps it: an id of at most 128 characters, a session
/// name of the characters a session name may hold.
fn item_of(l: TmuxLeftover) -> Item {
    let session = l.session.filter(|s| !s.is_empty()).map(|s| {
        let valid = s.len() <= 64
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'));
        if valid { s } else { "invalid".to_owned() }
    });
    Item {
        group: l.owner == LeftoverOwner::Group,
        id: l.id.chars().take(128).collect(),
        session,
    }
}

/// The entries the notice is about, within the budget, and how many more
/// there were. Only an entry that carries a named session is actionable: an
/// `off` setting or a bare tabs flag has nothing to say, so it takes no room
/// and is not counted, however many come first. A file of 10 000 hosts
/// holding a value cannot make the write fail or pass the limit: the rest
/// of the actionable entries is a count. O(n).
fn items_of(leftovers: Vec<TmuxLeftover>) -> (Vec<Item>, u32) {
    let mut kept = Vec::new();
    let mut size = 0;
    let mut omitted = 0_u32;
    for item in leftovers.into_iter().map(item_of) {
        if item.session.is_none() {
            continue;
        }
        // One serialized item and its comma.
        let bytes = serde_json::to_string(&item).map_or(0, |t| t.len()) + 1;
        if omitted > 0 || size + bytes > ROW_BUDGET {
            omitted = omitted.saturating_add(1);
            continue;
        }
        size += bytes;
        kept.push(item);
    }
    (kept, omitted)
}

/// The words of the notice. Names of hosts and groups come from the saved
/// list, and the id stands in for one that is gone. Hosts whose setting was
/// `off`, or only the tabs flag, need no action and are not listed. Empty
/// when nobody held a session. O(items + hosts).
fn text_of(items: &[Item], more: u32, inventory: &Inventory) -> Option<String> {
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
    if listed.is_empty() && more == 0 {
        return None;
    }
    let rest = if more > 0 && listed.is_empty() {
        format!("{more} hosts and groups")
    } else if more > 0 {
        format!(", and {more} more")
    } else {
        String::new()
    };
    Some(format!(
        "Tauminus no longer joins a tmux session when it connects. These had one: {}{rest}. \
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
        Some(Err(_)) => {
            store.make_durable().await.map_err(failed)?;
            return Ok(None);
        }
        None if reported.is_empty() => return Ok(None),
        None => {
            let (items, more) = items_of(reported);
            let row = Row {
                v: 1,
                state: RowState::Pending,
                items,
                more,
            };
            store
                .put_setting(ROW.to_owned(), encode(&row))
                .await
                .map_err(failed)?;
            row
        }
    };
    // The only other copy of what an old file held goes after this, so the
    // check runs on every read until it passes, not only on the read that
    // wrote the row: a write that was not made durable leaves the row behind.
    store.make_durable().await.map_err(failed)?;
    if row.state != RowState::Pending || row.v != 1 {
        return Ok(None);
    }
    Ok(text_of(&row.items, row.more, inventory))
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
    read(store, &inventory, &pending).await
}

/// One read: the notice, and the report let go once the row holds it
/// durably, which `show` has checked when it returns. O(items).
async fn read(
    store: &dyn StateStore,
    inventory: &Inventory,
    pending: &Pending,
) -> Result<Option<String>, CommandError> {
    let text = show(store, inventory, pending.peek()).await?;
    pending.stored();
    Ok(text)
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
