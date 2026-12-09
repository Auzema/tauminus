// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Guard calls and denials sealed to the recordings key. One SQLite row holds
//! one complete sealed stream. Appends touch the new rows and at most four
//! cursors for the host, irrespective of the amount of recorded history.
//! Each spool acknowledgement covers a single durable transaction containing
//! both its events and their cursor, including when two brokers race a replay.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use base64ct::{Base64UrlUnpadded, Encoding as _};
use parking_lot::Mutex;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, Transaction, TransactionBehavior, params,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tauminus_app::guard_broker::audit::{
    AuditError, GuardAudit, GuardBatch, GuardEvent, GuardEventPhase,
};
use tauminus_app::ports::BoxFuture;
use tauminus_app::vault::Vault;
use zeroize::Zeroizing;

use crate::sealed_stream::{Ending, Kind, read_from, seal_event};

mod scope;

// An opaque lookup only. The command, identities, and decision details remain
// inside the sealed authorization record. Both writes share one transaction.
const AUTHORIZATIONS: &str = "CREATE TABLE authorized_calls (
    binding BLOB PRIMARY KEY, actor BLOB
) WITHOUT ROWID;";

#[derive(Serialize, Deserialize)]
struct StoredEvent<E> {
    #[serde(flatten)]
    event: E,
    /// A snapshot of the verified binding, copied without a private key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    launch_scope: Option<Vec<u8>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authorization_actor: Option<Vec<u8>>,
}

const FILE: &str = "guard-events.db";
// The release phase is a new sealed record kind. Older readers refuse it before writing.
const SCHEMA_VERSION: i64 = 4;
// More than the largest accepted wire call, including JSON escaping.
const MAX_EVENT: usize = 2 * 1024 * 1024;
const INIT: &str = "
    CREATE TABLE IF NOT EXISTS identity (
        singleton INTEGER PRIMARY KEY CHECK (singleton = 1), id TEXT NOT NULL
    );
    INSERT OR IGNORE INTO identity VALUES (1, hex(randomblob(16)));
    CREATE TABLE IF NOT EXISTS events (
        id INTEGER PRIMARY KEY, sealed BLOB NOT NULL
    );
    CREATE TABLE IF NOT EXISTS cursors (
        age INTEGER PRIMARY KEY, host TEXT NOT NULL, epoch TEXT NOT NULL,
        upto BLOB NOT NULL, dropped BLOB NOT NULL, UNIQUE (host, epoch)
    );
    CREATE INDEX IF NOT EXISTS cursors_by_host_age ON cursors(host,age);";

/// Resolves the recordings key for each write without extending the unlock
/// timeout. The broker receives a positive receipt only after the disk write.
#[derive(Debug)]
pub struct SealedGuardAudit {
    vault: Arc<Vault>,
    store: Arc<FileGuardEventStore>,
}

impl SealedGuardAudit {
    #[must_use]
    pub fn new(vault: Arc<Vault>, store: Arc<FileGuardEventStore>) -> Self {
        Self { vault, store }
    }
}

impl GuardAudit for SealedGuardAudit {
    fn append(&self, batch: GuardBatch) -> BoxFuture<'_, Result<(), AuditError>> {
        Box::pin(async move {
            let store = Arc::clone(&self.store);
            let write = if let GuardBatch::ForgetHost(host) = batch {
                tokio::task::spawn_blocking(move || store.forget_host(&host))
            } else {
                let public = self
                    .vault
                    .recording_public_key()
                    .await
                    .map_err(|_| AuditError::Failed)?;
                let (result, store, batch) = tokio::task::spawn_blocking(move || {
                    (store.append(&public, &batch), store, batch)
                })
                .await
                .map_err(|_| AuditError::Failed)?;
                if result
                    .as_ref()
                    .err()
                    .is_none_or(|reason| reason != scope::NEEDS_OPEN_VAULT)
                {
                    return result.map_err(|_| AuditError::Failed);
                }
                let keys = self
                    .vault
                    .recording_keys_if_open()
                    .await
                    .map_err(|_| AuditError::Failed)?;
                tokio::task::spawn_blocking(move || {
                    store.write(|tx| append_batch(tx, &keys.public, &batch, Some(&keys.secret)))
                })
            };
            write
                .await
                .map_err(|_| AuditError::Failed)?
                .map_err(|_| AuditError::Failed)
        })
    }
}

/// A blocking adapter. The desktop shares one store and charges outstanding
/// bytes before handing a write to its worker. Every successful write is durable.
#[derive(Debug)]
pub struct FileGuardEventStore {
    dir: PathBuf,
    writer: Mutex<Option<Connection>>,
}

impl FileGuardEventStore {
    #[must_use]
    pub fn new(dir: PathBuf) -> Self {
        Self {
            dir,
            writer: Mutex::new(None),
        }
    }

    /// Seals and commits a batch using only the public key.
    ///
    /// # Errors
    /// Returns an error for a failed write, an invalid batch or a bad key.
    pub fn append(&self, public: &[u8; 32], batch: &GuardBatch) -> Result<(), String> {
        self.write(|tx| append_batch(tx, public, batch, None))
    }

    /// Forgets a removed host's replay cursors, preserving its sealed history.
    ///
    /// # Errors
    /// Returns an error if the cursor deletion could not be committed.
    pub fn forget_host(&self, host: &str) -> Result<(), String> {
        if !self
            .dir
            .join(FILE)
            .try_exists()
            .map_err(|e| e.to_string())?
        {
            return Ok(());
        }
        self.write(|tx| delete_cursors(tx, host))
    }

    fn write(
        &self,
        job: impl FnOnce(&Transaction<'_>) -> Result<(), String>,
    ) -> Result<(), String> {
        let mut writer = self.writer.lock();
        if writer.is_none() {
            *writer = Some(open_writer(&self.dir)?);
        }
        let conn = writer.as_mut().ok_or("guard event database unavailable")?;
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|error| db_error(&error))?;
        job(&tx)?;
        tx.commit().map_err(|error| db_error(&error))
    }

    /// Reads a snapshot in commit order and hands each authenticated event
    /// to the caller. The secret key comes from an open vault.
    ///
    /// # Errors
    /// Returns an error for damaged storage, a wrong key or an invalid event.
    pub fn for_each(
        &self,
        secret: &[u8; 32],
        mut each: impl FnMut(GuardEvent),
    ) -> Result<(), String> {
        let path = self.dir.join(FILE);
        if !path.try_exists().map_err(|e| e.to_string())? {
            return Ok(());
        }
        let conn = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|error| db_error(&error))?;
        conn.execute_batch("PRAGMA trusted_schema=OFF;")
            .map_err(|error| db_error(&error))?;
        let tx = conn
            .unchecked_transaction()
            .map_err(|error| db_error(&error))?;
        if !(1..=SCHEMA_VERSION).contains(&version(&tx)?) {
            return Err("unsupported guard event database version".to_owned());
        }
        let id = identity(&tx)?;
        let mut statement = tx
            .prepare("SELECT id, sealed FROM events ORDER BY id")
            .map_err(|error| db_error(&error))?;
        let mut rows = statement.query([]).map_err(|error| db_error(&error))?;
        // Only pre-v3 authorizations lack a sealed actor snapshot.
        let mut legacy_actors = HashMap::new();
        while let Some(row) = rows.next().map_err(|error| db_error(&error))? {
            let seq: i64 = row.get(0).map_err(|error| db_error(&error))?;
            let raw = row
                .get_ref(1)
                .map_err(|error| db_error(&error))?
                .as_blob()
                .map_err(|_| "invalid guard event")?;
            let plain = open_sealed(raw, &format!("{id}/{seq}"), secret, MAX_EVENT)?;
            let StoredEvent {
                mut event,
                launch_scope,
                authorization_actor,
            }: StoredEvent<GuardEvent> =
                serde_json::from_slice(&plain).map_err(|_| "invalid guard event")?;
            if let Some(sealed) = launch_scope {
                scope::apply(&id, &mut event, &sealed, secret)?;
            }
            if event.phase == GuardEventPhase::Authorization && authorization_actor.is_none() {
                legacy_actors
                    .entry(binding(&id, &event)?)
                    .or_insert_with(|| event.decided_by.clone());
            }
            if authorization_supplies_actor(&event) {
                let actor = if let Some(sealed) = authorization_actor {
                    let actor = open_sealed(&sealed, &actor_id(&id, &event)?, secret, 256)?;
                    Some(
                        std::str::from_utf8(&actor)
                            .map_err(|_| "invalid sealed guard decider")?
                            .to_owned(),
                    )
                } else {
                    binding(&id, &event)
                        .ok()
                        .and_then(|key| legacy_actors.get(&key).cloned())
                };
                if let Some(actor) = actor {
                    event.decided_by = actor;
                } else if event.decision != "denied" {
                    event.decision = "unverified".into();
                    event.decided_by = "unverified".into();
                } else {
                    event.decided_by = "guard-helper".into();
                }
            }
            // Earlier writers recorded an allow before the helper sent the
            // verdict. Its delivery cannot be established from that row.
            if event.phase == GuardEventPhase::Legacy && event.decision == "allowed" {
                "proposed-allow".clone_into(&mut event.decision);
            }
            check_outcome(&event)?;
            each(event);
        }
        Ok(())
    }

    /// Reads all events for one session, in commit order. A final denial
    /// replayed from the digest-only spool inherits missing call details
    /// from its sealed proposal, even after the originating agent has left.
    /// Matching live and replayed final outcomes appear once at their first
    /// position; different decisions or reasons remain separate evidence.
    ///
    /// # Errors
    /// As for [`Self::for_each`].
    pub fn read_session(
        &self,
        secret: &[u8; 32],
        session: &str,
    ) -> Result<Vec<GuardEvent>, String> {
        let mut events: Vec<GuardEvent> = Vec::new();
        let mut calls: HashMap<(String, String), usize> = HashMap::new();
        let mut finals = HashMap::new();
        self.for_each(secret, |mut event| {
            if event.decision == "unverified" {
                // An unmatched remote request cannot borrow metadata from a
                // local call just because it names that request ID.
                if event.session.as_deref() == Some(session) {
                    events.push(event);
                }
                return;
            }
            if event
                .session
                .as_deref()
                .is_some_and(|scope| scope != session)
            {
                return;
            }
            let key = event
                .call_id
                .as_ref()
                .map(|id| (event.host.clone(), id.clone()));
            if matches!(
                event.phase,
                GuardEventPhase::Release | GuardEventPhase::Final
            ) && let Some(index) = key.as_ref().and_then(|key| calls.get(key))
            {
                inherit_call_fields(&mut event, &events[*index]);
            }
            if event.session.as_deref() != Some(session) {
                return;
            }
            if let Some(key) = key {
                calls.entry(key.clone()).or_insert(events.len());
                if event.phase == GuardEventPhase::Final {
                    // The hook receipt corroborates the live successful final.
                    // Its distinct wire reason is still present in the raw rows.
                    let reason = if event.decision == "allowed" && event.reason == "allow-received"
                    {
                        String::new()
                    } else {
                        event.reason.clone()
                    };
                    let outcome = (key, event.decision.clone(), reason);
                    match finals.entry(outcome) {
                        std::collections::hash_map::Entry::Occupied(entry) => {
                            inherit_call_fields(&mut events[*entry.get()], &event);
                            return;
                        }
                        std::collections::hash_map::Entry::Vacant(entry) => {
                            entry.insert(events.len());
                        }
                    }
                }
            }
            events.push(event);
        })?;
        Ok(events)
    }
}

fn open_sealed(
    raw: &[u8],
    id: &str,
    secret: &[u8; 32],
    limit: usize,
) -> Result<Zeroizing<Vec<u8>>, String> {
    let mut plain = Zeroizing::new(Vec::new());
    let mut within_limit = true;
    let ending = read_from(raw, Kind::GuardEvent, id, secret, &mut |chunk| {
        within_limit = chunk.len() <= limit - plain.len();
        if within_limit {
            plain.extend_from_slice(chunk);
        }
        within_limit
    })
    .map_err(|_| "could not open sealed guard record")?;
    if !within_limit || ending != Ending::Complete {
        return Err("incomplete or oversized guard record".to_owned());
    }
    Ok(plain)
}

fn inherit_call_fields(event: &mut GuardEvent, proposal: &GuardEvent) {
    if event.session.is_none() {
        event.session.clone_from(&proposal.session);
    }
    if event.project.is_none() {
        event.project.clone_from(&proposal.project);
    }
    if event.agent.is_none() {
        event.agent.clone_from(&proposal.agent);
    }
    if event.command.is_none() {
        event.command.clone_from(&proposal.command);
    }
    if event.command_sha256.is_none() {
        event.command_sha256.clone_from(&proposal.command_sha256);
    }
    if event.command_class.is_empty() {
        event.command_class.clone_from(&proposal.command_class);
    }
    if event.policy_revision.is_none() {
        event.policy_revision = proposal.policy_revision;
    }
}

fn append_batch(
    tx: &Transaction<'_>,
    public: &[u8; 32],
    batch: &GuardBatch,
    scope_secret: Option<&[u8; 32]>,
) -> Result<(), String> {
    let id = identity(tx)?;
    match batch {
        GuardBatch::Call(event) => insert(tx, &id, public, event, None)?,
        GuardBatch::RegisterScope {
            host,
            agent,
            token,
            session,
            project,
        } => {
            let scope = scope::LaunchScope {
                token: token.clone(),
                session: session.clone(),
                project: project.clone(),
            };
            scope::register(tx, &id, public, host, agent, &scope, scope_secret)?;
        }
        GuardBatch::ForgetHost(host) => delete_cursors(tx, host)?,
        GuardBatch::Spool {
            host,
            epoch,
            records,
            dropped,
            time_ms,
        } => {
            let (previous, last_dropped) = cursor(tx, host, epoch)?;
            let mut upto = previous;
            let mut seen = 0;
            for (seq, event) in records {
                if *seq <= seen || event.host != *host {
                    return Err("invalid guard spool batch".to_owned());
                }
                seen = *seq;
                if *seq > upto {
                    let launch_scope = scope::find(tx, event)?;
                    let mut unverified;
                    let observed =
                        if matches!(event.decision.as_str(), "released-allow" | "allowed")
                            && !well_formed_positive_receipt(event)
                        {
                            unverified = event.clone();
                            unverified.decision = "unverified".into();
                            unverified.decided_by = "unverified".into();
                            &unverified
                        } else {
                            event
                        };
                    insert(tx, &id, public, observed, launch_scope)?;
                    upto = *seq;
                }
            }
            let total = dropped.unwrap_or(0).max(last_dropped);
            if total > last_dropped {
                let event = GuardEvent {
                    time_ms: *time_ms,
                    call_id: None,
                    phase: GuardEventPhase::Final,
                    host: host.clone(),
                    project: None,
                    session: None,
                    agent: None,
                    command_class: Vec::new(),
                    decision: "denied".to_owned(),
                    policy_revision: None,
                    decided_by: "guard-helper".to_owned(),
                    reason: format!(
                        "guard spool dropped {} denials (total {total})",
                        total - last_dropped
                    ),
                    command: None,
                    command_sha256: None,
                };
                insert(tx, &id, public, &event, None)?;
            }
            if previous != upto || last_dropped != total {
                tx.execute(
                    "INSERT OR REPLACE INTO cursors(host,epoch,upto,dropped) VALUES (?1,?2,?3,?4)",
                    params![host, epoch, upto.to_be_bytes(), total.to_be_bytes()],
                )
                .map_err(|error| db_error(&error))?;
                tx.execute(
                    "DELETE FROM cursors WHERE age IN
                     (SELECT age FROM cursors WHERE host=?1 ORDER BY age DESC LIMIT -1 OFFSET 4)",
                    [host],
                )
                .map_err(|error| db_error(&error))?;
            }
        }
    }
    Ok(())
}

fn delete_cursors(tx: &Transaction<'_>, host: &str) -> Result<(), String> {
    tx.execute("DELETE FROM launch_scopes WHERE host=?1", [host])
        .map_err(|error| db_error(&error))?;
    tx.execute("DELETE FROM cursors WHERE host=?1", [host])
        .map_err(|error| db_error(&error))?;
    Ok(())
}

fn open_writer(dir: &Path) -> Result<Connection, String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir).map_err(|e| e.to_string())?;
    let path = dir.join(FILE);
    // SQLite inherits the database's permissions for its journal.
    let mut opts = fs::File::options();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut opts, 0o600);
    match opts.open(&path) {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.to_string()),
    }
    let mut conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(|error| db_error(&error))?;
    // A history reader can spend minutes opening frames. Its snapshot must
    // leave the broker free to append; FULL syncs the WAL on each commit.
    conn.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;",
    )
    .map_err(|error| db_error(&error))?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| db_error(&error))?;
    let schema = version(&tx)?;
    if !(0..=SCHEMA_VERSION).contains(&schema) {
        return Err("unsupported guard event database version".to_owned());
    }
    if schema == 0 {
        tx.execute_batch(INIT).map_err(|error| db_error(&error))?;
    }
    if schema < 2 {
        tx.execute_batch(scope::SCHEMA)
            .map_err(|error| db_error(&error))?;
        tx.execute_batch(AUTHORIZATIONS)
            .map_err(|error| db_error(&error))?;
    } else if schema == 2 {
        tx.execute_batch(
            "PRAGMA secure_delete=ON;
            ALTER TABLE launch_scopes DROP COLUMN fingerprint;
            ALTER TABLE authorized_calls ADD COLUMN actor BLOB;",
        )
        .map_err(|error| db_error(&error))?;
    }
    if schema < SCHEMA_VERSION {
        tx.pragma_update(None, "user_version", SCHEMA_VERSION)
            .map_err(|error| db_error(&error))?;
    }
    tx.commit().map_err(|error| db_error(&error))?;
    conn.execute_batch(scope::TEMP_SCHEMA)
        .map_err(|error| db_error(&error))?;
    Ok(conn)
}

fn identity(conn: &Connection) -> Result<String, String> {
    conn.query_row("SELECT id FROM identity WHERE singleton=1", [], |row| {
        row.get(0)
    })
    .map_err(|error| db_error(&error))
}

fn version(conn: &Connection) -> Result<i64, String> {
    conn.query_row("PRAGMA user_version", [], |row| row.get(0))
        .map_err(|error| db_error(&error))
}

fn cursor(tx: &Transaction<'_>, host: &str, epoch: &str) -> Result<(u64, u64), String> {
    tx.query_row(
        "SELECT upto,dropped FROM cursors WHERE host=?1 AND epoch=?2",
        [host, epoch],
        |row| {
            Ok((
                u64::from_be_bytes(row.get(0)?),
                u64::from_be_bytes(row.get(1)?),
            ))
        },
    )
    .optional()
    .map(Option::unwrap_or_default)
    .map_err(|error| db_error(&error))
}

fn check_outcome(event: &GuardEvent) -> Result<(), String> {
    match (event.phase, event.decision.as_str()) {
        (GuardEventPhase::Release, "released-allow")
            if event.reason == "allow-released" && event.call_id.is_some() =>
        {
            Ok(())
        }
        (GuardEventPhase::Release, "unverified") => Ok(()),
        (GuardEventPhase::Proposal, "proposed-allow" | "proposed-deny")
        | (GuardEventPhase::Authorization, "authorized-allow" | "authorized-deny")
        | (GuardEventPhase::Final, "allowed")
            if event.call_id.is_some() =>
        {
            Ok(())
        }
        (
            GuardEventPhase::Proposal | GuardEventPhase::Authorization | GuardEventPhase::Release,
            _,
        )
        | (_, "allowed" | "released-allow") => Err("invalid guard event outcome".to_owned()),
        _ => Ok(()),
    }
}

fn binding(database: &str, event: &GuardEvent) -> Result<[u8; 32], String> {
    let agent = event
        .agent
        .as_deref()
        .ok_or("guard authorization is missing its agent")?;
    let call = event
        .call_id
        .as_deref()
        .ok_or("guard authorization is missing its request")?;
    // v2 keyed positive authorizations by these four values. A rejection
    // can have an independent cause after the user answered; bind its reason.
    let identity = if matches!(event.decision.as_str(), "authorized-deny" | "denied") {
        serde_json::to_vec(&(database, &event.host, agent, call, "denied", &event.reason))
    } else {
        serde_json::to_vec(&(database, &event.host, agent, call))
    }
    .map_err(|_| "invalid guard authorization identity")?;
    Ok(Sha256::digest(identity).into())
}

fn well_formed_positive_receipt(event: &GuardEvent) -> bool {
    matches!(
        (event.phase, event.decision.as_str(), event.reason.as_str()),
        (GuardEventPhase::Release, "released-allow", "allow-released")
            | (GuardEventPhase::Final, "allowed", "allow-received")
    ) && event.command.is_none()
        && event.command_sha256.is_none()
        && event.agent.is_some()
        && event.call_id.is_some()
}

fn authorization_supplies_actor(event: &GuardEvent) -> bool {
    matches!(
        (event.phase, event.decision.as_str()),
        (GuardEventPhase::Release, "released-allow")
            | (GuardEventPhase::Final, "allowed" | "denied")
    )
}

fn actor_id(database: &str, event: &GuardEvent) -> Result<String, String> {
    let key = Base64UrlUnpadded::encode_string(&binding(database, event)?);
    Ok(format!("{database}/actor/{key}"))
}

fn insert(
    tx: &Transaction<'_>,
    id: &str,
    public: &[u8; 32],
    event: &GuardEvent,
    launch_scope: Option<Vec<u8>>,
) -> Result<(), String> {
    let mut unverified;
    let mut authorization_actor = None;
    let mut event = event;
    if authorization_supplies_actor(event) {
        let found: Option<Option<Vec<u8>>> = if event.agent.is_some() && event.call_id.is_some() {
            tx.query_row(
                "SELECT actor FROM authorized_calls WHERE binding=?1",
                [binding(id, event)?],
                |row| row.get(0),
            )
            .optional()
            .map_err(|error| db_error(&error))?
        } else {
            None
        };
        if let Some(actor) = found {
            authorization_actor = actor;
        } else if event.decision != "denied" {
            unverified = event.clone();
            unverified.decision = "unverified".into();
            unverified.decided_by = "unverified".into();
            event = &unverified;
        }
    }
    check_outcome(event)?;
    if event.phase == GuardEventPhase::Authorization {
        let actor = seal_event(&actor_id(id, event)?, public, event.decided_by.as_bytes())
            .map_err(|_| "could not seal guard decider")?;
        tx.execute(
            "INSERT INTO authorized_calls(binding,actor) VALUES (?1,?2)
             ON CONFLICT(binding) DO NOTHING",
            params![binding(id, event)?, &actor],
        )
        .map_err(|error| db_error(&error))?;
        authorization_actor = Some(actor);
    }
    let plain = Zeroizing::new(
        serde_json::to_vec(&StoredEvent {
            event,
            launch_scope,
            authorization_actor,
        })
        .map_err(|_| "could not encode guard event")?,
    );
    if plain.len() > MAX_EVENT {
        return Err("guard event exceeds the size limit".to_owned());
    }
    // Reserve the sequence under the same transaction to bind the sealed
    // frames to their row. A rollback publishes neither value.
    tx.execute("INSERT INTO events(sealed) VALUES (x'')", [])
        .map_err(|error| db_error(&error))?;
    let seq = tx.last_insert_rowid();
    let sealed = seal_event(&format!("{id}/{seq}"), public, &plain)
        .map_err(|_| "could not seal guard event")?;
    tx.execute(
        "UPDATE events SET sealed=?1 WHERE id=?2",
        params![sealed, seq],
    )
    .map_err(|error| db_error(&error))?;
    Ok(())
}

fn db_error(e: &rusqlite::Error) -> String {
    // A local schema or constraint message can contain arbitrary text.
    format!("guard event database error ({:?})", e.sqlite_error_code())
}

#[cfg(test)]
mod tests;
