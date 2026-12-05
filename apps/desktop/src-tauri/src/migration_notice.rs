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
use tauminus_store::{JsonHostStore, LeftoverOwner, TmuxLeftover, TmuxReport};
use tauri::State;

use crate::hosts::Hosts;
use crate::ipc::{CommandError, ErrorCode};
use crate::settings::StateDb;

/// The device setting that holds the row. Not in the settings registry, so
/// the settings book leaves it alone (as it does `_import.legacy`).
const ROW: &str = "_migration.tmux-join";

/// What the store reported at startup, with its generation, kept until a row
/// of at least that generation is durable. A read only looks at it: it goes
/// by generation, once the write succeeded, so a failed write leaves it for
/// the next read, and a newer report that the store read since stays for its
/// own notice. The store keeps its own copy beside `hosts.json` for a restart
/// in between.
#[derive(Default)]
pub(crate) struct Pending {
    report: Mutex<Option<TmuxReport>>,
    store: Option<Arc<JsonHostStore>>,
}

impl Pending {
    pub(crate) fn new(store: Arc<JsonHostStore>) -> Self {
        Self {
            report: Mutex::default(),
            store: Some(store),
        }
    }

    pub(crate) fn set(&self, report: Option<TmuxReport>) {
        *self
            .report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = report;
    }

    /// The report to show. A reload of `hosts.json` after the start leaves
    /// its report in the store: it is taken here, and kept if it is newer.
    fn peek(&self) -> Option<TmuxReport> {
        let mut held = self
            .report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(fresh) = self.store.as_ref().and_then(|s| s.take_tmux_report())
            && held
                .as_ref()
                .is_none_or(|mine| fresh.generation > mine.generation)
        {
            *held = Some(fresh);
        }
        held.clone()
    }

    /// The row was read: later reports are numbered above its generation.
    fn note_row(&self, row: &Token) {
        if let Some(store) = &self.store {
            store.observe_tmux_generation(row.generation);
        }
    }

    /// A row of this generation or newer holds what was reported, durably:
    /// let go of the report, here and beside the file, only up to it.
    fn stored(&self, generation: u64) {
        let mut report = self
            .report
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if report.as_ref().is_some_and(|r| r.generation <= generation) {
            *report = None;
        }
        drop(report);
        if let Some(store) = &self.store {
            store.mark_tmux_report_stored(generation);
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    v: u32,
    /// The generation of the report this row holds. A newer report replaces
    /// the row; a report that is not newer leaves it, and a dismissed row of
    /// the same report stays dismissed.
    #[serde(default)]
    generation: u64,
    /// What the report described, as the store hashed it from the file state.
    /// A report of the same identity is this row's own, read again, whatever
    /// its generation: it replaces nothing, and a dismissal of it stands. A
    /// row from before identities has none, and is ordered by generation.
    #[serde(default)]
    identity: String,
    state: RowState,
    items: Vec<Item>,
    /// How many more hosts and groups held a value than `items` lists.
    #[serde(default)]
    more: u32,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Debug)]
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
/// What a read found: the words, and the generation a row now holds durably,
/// which the report may be let go up to.
struct Shown {
    text: Option<String>,
    stored: Option<u64>,
    /// The row that was read: what a dismissal of its words is for.
    row: Option<Token>,
}

/// Which row a window saw: its generation and the identity of its report.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Token {
    generation: u64,
    identity: String,
}

impl Row {
    fn token(&self) -> Token {
        Token {
            generation: self.generation,
            identity: self.identity.clone(),
        }
    }
}

/// How many times a read or a dismissal starts over when the row changed
/// under it. Each start over means another writer won, so it is a few at most.
const SWAP_TRIES: usize = 8;

#[expect(clippy::needless_pass_by_value, reason = "passed to map_err by value")]
fn state_failed(e: tauminus_app::state::StateError) -> CommandError {
    CommandError::new(ErrorCode::StoreFailed, e.to_string())
}

fn kept_changing() -> CommandError {
    CommandError::new(
        ErrorCode::StoreFailed,
        "the notice row kept changing under the write",
    )
}

async fn show_report(
    store: &dyn StateStore,
    inventory: &Inventory,
    reported: Option<&TmuxReport>,
) -> Result<Shown, CommandError> {
    let nothing = |stored| Shown {
        text: None,
        stored,
        row: None,
    };
    // Read the row, decide, and write only over the exact text that was read:
    // a dismissal or a newer report written meanwhile is never overwritten,
    // the decision is made again on what is there.
    for _ in 0..SWAP_TRIES {
        let existing = store.setting(ROW.to_owned()).await.map_err(state_failed)?;
        let (row, same, replaced) = match existing.as_deref().map(serde_json::from_str::<Row>) {
            Some(Ok(row)) => {
                // The same state of the old file, read again (a restart that
                // saved nothing, another process), is the row's own report:
                // it stays as it is, dismissed or not. A newer report of
                // another state replaces it, dismissed or not: it is not what
                // the row was dismissed for.
                let same = reported
                    .is_some_and(|r| !row.identity.is_empty() && r.identity == row.identity);
                let replaced = reported.is_some_and(|r| !same && r.generation > row.generation);
                match reported {
                    Some(report) if replaced => {
                        let fresh = row_of(report);
                        if !swap_row(store, existing.clone(), &fresh).await? {
                            continue;
                        }
                        (fresh, same, true)
                    }
                    _ => (row, same, false),
                }
            }
            // A row this build cannot read is left as it is, and holds
            // nothing of the report: it is not let go.
            Some(Err(_)) => {
                store.make_durable().await.map_err(state_failed)?;
                return Ok(nothing(None));
            }
            None => {
                let Some(report) = reported else {
                    return Ok(nothing(None));
                };
                let fresh = row_of(report);
                if !swap_row(store, None, &fresh).await? {
                    continue;
                }
                (fresh, false, true)
            }
        };
        // The only other copy of what an old file held goes after this, so
        // the check runs on every read until it passes, not only on the read
        // that wrote the row: a write that was not made durable leaves the
        // row behind.
        store.make_durable().await.map_err(state_failed)?;
        // What the row holds of the report: its own generation, or, for the
        // same state read again, the newer reading it stands for.
        let stored = reported.map(|r| {
            if same || replaced {
                row.generation.max(r.generation)
            } else {
                row.generation
            }
        });
        let token = Some(row.token());
        if row.state != RowState::Pending || row.v != 1 {
            return Ok(Shown {
                text: None,
                stored,
                row: token,
            });
        }
        return Ok(Shown {
            text: text_of(&row.items, row.more, inventory),
            stored,
            row: token,
        });
    }
    Err(kept_changing())
}

/// The row for `report`, pending. O(items).
fn row_of(report: &TmuxReport) -> Row {
    let (items, more) = items_of(report.items.clone());
    Row {
        v: 1,
        generation: report.generation,
        identity: report.identity.clone(),
        state: RowState::Pending,
        items,
        more,
    }
}

/// Writes `row` over the text the caller read, in one step. `false` when the
/// row is not that text any more. O(1).
async fn swap_row(
    store: &dyn StateStore,
    expected: Option<String>,
    row: &Row,
) -> Result<bool, CommandError> {
    store
        .swap_setting(ROW.to_owned(), expected, encode(row))
        .await
        .map_err(state_failed)
}

/// Marks the row dismissed, durably, if it still is the one `shown` names: a
/// newer report may have replaced it since the window read it, and that one
/// was never seen. With nothing shown, nothing is dismissed. The write is
/// over the exact text that was read, so a report stored between the read and
/// the write is never overwritten by the dismissal of an older one. O(1).
async fn dismiss(store: &dyn StateStore, shown: Option<Token>) -> Result<(), CommandError> {
    let Some(shown) = shown else {
        return Ok(());
    };
    for _ in 0..SWAP_TRIES {
        let existing = store.setting(ROW.to_owned()).await.map_err(state_failed)?;
        let Some(Ok(mut row)) = existing.as_deref().map(serde_json::from_str::<Row>) else {
            return Ok(());
        };
        if row.token() != shown {
            return Ok(());
        }
        if row.state == RowState::Dismissed {
            return store.make_durable().await.map_err(state_failed);
        }
        row.state = RowState::Dismissed;
        if swap_row(store, existing, &row).await? {
            return store.make_durable().await.map_err(state_failed);
        }
    }
    Err(kept_changing())
}

/// The notice a reply carries: its words, and which notice they are. The view
/// sends the identity back to dismiss exactly this one. Nothing in the
/// backend remembers which notice a window saw.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NoticeView {
    pub(crate) text: String,
    pub(crate) identity: String,
    /// A decimal text: a generation is a clock reading that a number may not hold.
    pub(crate) generation: String,
}

/// Which notice a dismissal is for: the identity and generation of the reply
/// whose words were on screen.
#[derive(Debug, Clone, Deserialize, specta::Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NoticeRef {
    pub(crate) identity: String,
    pub(crate) generation: String,
}

#[cfg(test)]
impl NoticeView {
    /// What the view sends back to dismiss this notice.
    fn reference(&self) -> NoticeRef {
        NoticeRef {
            identity: self.identity.clone(),
            generation: self.generation.clone(),
        }
    }
}

impl NoticeRef {
    fn token(&self) -> Result<Token, CommandError> {
        let generation = self.generation.parse().map_err(|_| {
            CommandError::new(
                ErrorCode::InvalidArgument,
                "the notice generation is not a number",
            )
        })?;
        Ok(Token {
            generation,
            identity: self.identity.clone(),
        })
    }
}

/// The notice to show, or `None`. O(items).
#[tauri::command]
#[specta::specta]
pub(crate) async fn migration_notice_get(
    state: State<'_, StateDb>,
    hosts: State<'_, Hosts>,
    pending: State<'_, Pending>,
) -> Result<Option<NoticeView>, CommandError> {
    let store = store_of(&state)?;
    let inventory = hosts.book()?.snapshot().await;
    read(store, &inventory, &pending).await
}

/// One read: the notice with its identity, and the report let go once the
/// row holds it durably, which `show` has checked when it returns. O(items).
async fn read(
    store: &dyn StateStore,
    inventory: &Inventory,
    pending: &Pending,
) -> Result<Option<NoticeView>, CommandError> {
    let shown = show_report(store, inventory, pending.peek().as_ref()).await?;
    // A row of this generation or newer holds the report durably: only now,
    // and only up to it, is it let go.
    if let Some(generation) = shown.stored {
        pending.stored(generation);
    }
    if let Some(row) = &shown.row {
        pending.note_row(row);
    }
    Ok(match (shown.text, shown.row) {
        (Some(text), Some(row)) => Some(NoticeView {
            text,
            identity: row.identity,
            generation: row.generation.to_string(),
        }),
        _ => None,
    })
}

/// Dismisses the notice a window showed, by the identity that came with it.
#[tauri::command]
#[specta::specta]
pub(crate) async fn migration_notice_dismiss(
    state: State<'_, StateDb>,
    shown: NoticeRef,
) -> Result<(), CommandError> {
    dismiss(store_of(&state)?, Some(shown.token()?)).await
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
