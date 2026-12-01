// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The `state.db` schema and its forward-only migrations.

use rusqlite::{Connection, TransactionBehavior};

/// One entry per schema version. `user_version` holds how many have run.
/// Migrations only append: an entry is never edited once shipped.
pub(super) const MIGRATIONS: &[&str] = &[V1];

const V1: &str = "
CREATE TABLE workspaces (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    position INTEGER NOT NULL,
    active_tab TEXT
) WITHOUT ROWID;

CREATE TABLE tabs (
    id TEXT PRIMARY KEY,
    workspace_id TEXT NOT NULL REFERENCES workspaces(id) ON DELETE CASCADE,
    position INTEGER NOT NULL,
    host_id TEXT,
    project_id TEXT,
    folder TEXT,
    title TEXT NOT NULL,
    session_id TEXT
) WITHOUT ROWID;
CREATE INDEX tabs_by_workspace ON tabs (workspace_id, position, id);

CREATE TABLE pane_trees (
    tab_id TEXT PRIMARY KEY REFERENCES tabs(id) ON DELETE CASCADE,
    tree TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE device_layouts (
    class TEXT PRIMARY KEY CHECK (class IN ('desktop', 'phone')),
    layout TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE device_settings (
    id TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    host_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE seen_marks (
    session_id TEXT PRIMARY KEY,
    seq INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE mappings (
    session_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE inventory_cache (
    host_id TEXT PRIMARY KEY,
    payload TEXT NOT NULL,
    fetched_ms INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE recents (
    kind TEXT NOT NULL,
    item TEXT NOT NULL,
    used_ms INTEGER NOT NULL,
    PRIMARY KEY (kind, item)
) WITHOUT ROWID;
CREATE INDEX recents_by_time ON recents (kind, used_ms DESC, item);

CREATE TABLE meta (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;
";

/// The version `MIGRATIONS` brings a file to.
pub(super) fn latest() -> i64 {
    i64::try_from(MIGRATIONS.len()).unwrap_or(i64::MAX)
}

/// The file's schema version.
pub(super) fn version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
}

/// Runs the steps after the file's version, all in one transaction that
/// also sets `user_version`. A failure rolls everything back, so the file
/// keeps its old version and tables. O(size of the steps).
///
/// A version above the steps is the caller's to refuse; here it runs nothing.
pub(super) fn migrate(conn: &mut Connection, steps: &[&str]) -> rusqlite::Result<()> {
    let target = i64::try_from(steps.len()).unwrap_or(i64::MAX);
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = version(&tx)?;
    if current >= target {
        return Ok(());
    }
    let from = usize::try_from(current.max(0)).unwrap_or(0);
    for step in &steps[from..] {
        tx.execute_batch(step)?;
    }
    tx.pragma_update(None, "user_version", target)?;
    tx.commit()
}
