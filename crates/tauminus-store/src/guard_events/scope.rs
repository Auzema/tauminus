// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The verified local launch scope for a helper's opaque agent and session
//! tokens. Only registrations create mappings. Replay snapshots an encrypted
//! mapping into the event, so later registration or host removal cannot change
//! the attribution of a previously committed denial.

use rusqlite::{OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauminus_app::guard_broker::audit::GuardEvent;
use zeroize::Zeroizing;

use super::{db_error, open_sealed, seal_event};

pub(super) const SCHEMA: &str = "
    CREATE TABLE launch_scopes (
        host TEXT NOT NULL, agent TEXT NOT NULL, token TEXT NOT NULL,
        sealed BLOB NOT NULL,
        PRIMARY KEY(host, agent, token)
    ) WITHOUT ROWID;";
const MAX_SCOPE: usize = 16 * 1024;
pub(super) const NEEDS_OPEN_VAULT: &str =
    "open vault needed to verify an existing guard registration";
pub(super) const TEMP_SCHEMA: &str = "PRAGMA temp_store=MEMORY;
    CREATE TEMP TABLE verified_scopes(ciphertext BLOB PRIMARY KEY, contents BLOB NOT NULL);";

#[derive(Deserialize, Serialize)]
pub(super) struct LaunchScope {
    pub(super) token: Option<String>,
    pub(super) session: String,
    pub(super) project: Option<String>,
}

fn scope_id(database: &str, host: &str, agent: &str) -> String {
    // Agent keys are fixed-width hex, distinct from an event's integer row ID.
    format!("{database}/launch/{host}/{agent}")
}

pub(super) fn register(
    tx: &Transaction<'_>,
    database: &str,
    public: &[u8; 32],
    host: &str,
    agent: &str,
    scope: &LaunchScope,
    secret: Option<&[u8; 32]>,
) -> Result<(), String> {
    let plain =
        Zeroizing::new(serde_json::to_vec(scope).map_err(|_| "invalid guard launch scope")?);
    if plain.len() > MAX_SCOPE {
        return Err("guard launch scope exceeds the size limit".into());
    }
    let id = scope_id(database, host, agent);
    let contents: [u8; 32] = Sha256::digest(&*plain).into();
    let token = scope.token.as_deref().unwrap_or_default();
    let existing: Option<Vec<u8>> = tx
        .query_row(
            "SELECT sealed FROM launch_scopes WHERE host=?1 AND agent=?2 AND token=?3",
            params![host, agent, token],
            |row| row.get(0),
        )
        .optional()
        .map_err(|error| db_error(&error))?;
    let ciphertext: [u8; 32] = if let Some(existing) = existing {
        let ciphertext: [u8; 32] = Sha256::digest(&existing).into();
        let known: Option<[u8; 32]> = tx
            .query_row(
                "SELECT contents FROM temp.verified_scopes WHERE ciphertext=?1",
                [ciphertext],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| db_error(&error))?;
        let matches = if let Some(expected) = known {
            expected == contents
        } else {
            let secret = secret.ok_or(NEEDS_OPEN_VAULT)?;
            open_sealed(&existing, &id, secret, MAX_SCOPE)?.as_slice() == plain.as_slice()
        };
        if !matches {
            return Err("guard registration conflicts with its original launch".into());
        }
        ciphertext
    } else {
        let sealed =
            seal_event(&id, public, &plain).map_err(|_| "could not seal guard launch scope")?;
        let ciphertext = Sha256::digest(&sealed).into();
        tx.execute(
            "INSERT INTO launch_scopes(host,agent,token,sealed) VALUES (?1,?2,?3,?4)",
            params![host, agent, token, sealed],
        )
        .map_err(|error| db_error(&error))?;
        ciphertext
    };
    // Comparisons while locked use only this connection's bounded RAM cache.
    tx.execute(
        "INSERT OR REPLACE INTO temp.verified_scopes VALUES (?1,?2)",
        params![ciphertext, contents],
    )
    .map_err(|error| db_error(&error))?;
    tx.execute(
        "DELETE FROM temp.verified_scopes WHERE rowid <= last_insert_rowid()-4096",
        [],
    )
    .map_err(|error| db_error(&error))?;
    Ok(())
}

pub(super) fn find(tx: &Transaction<'_>, event: &GuardEvent) -> Result<Option<Vec<u8>>, String> {
    let Some(agent) = event.agent.as_ref() else {
        return Ok(None);
    };
    if let Some(token) = event.session.as_ref() {
        return tx
            .query_row(
                "SELECT sealed FROM launch_scopes WHERE host=?1 AND agent=?2 AND token=?3",
                params![event.host, agent, token],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| db_error(&error));
    }
    // Some helper denials have no session token. The agent key alone can
    // identify the launch only when there is a single verified binding.
    let mut statement = tx
        .prepare("SELECT sealed FROM launch_scopes WHERE host=?1 AND agent=?2 LIMIT 2")
        .map_err(|error| db_error(&error))?;
    let mut rows = statement
        .query(params![event.host, agent])
        .map_err(|error| db_error(&error))?;
    let first = rows
        .next()
        .map_err(|error| db_error(&error))?
        .map(|row| row.get(0))
        .transpose()
        .map_err(|error| db_error(&error))?;
    Ok(
        if rows.next().map_err(|error| db_error(&error))?.is_none() {
            first
        } else {
            None
        },
    )
}

pub(super) fn apply(
    database: &str,
    event: &mut GuardEvent,
    sealed: &[u8],
    secret: &[u8; 32],
) -> Result<(), String> {
    let agent = event
        .agent
        .as_ref()
        .ok_or("missing agent for guard launch scope")?;
    let plain = open_sealed(
        sealed,
        &scope_id(database, &event.host, agent),
        secret,
        MAX_SCOPE,
    )?;
    let scope: LaunchScope =
        serde_json::from_slice(&plain).map_err(|_| "invalid guard launch scope")?;
    if event.session.is_some() && event.session != scope.token {
        return Err("session does not match its guard launch scope".into());
    }
    event.session = Some(scope.session);
    event.project = scope.project;
    Ok(())
}
