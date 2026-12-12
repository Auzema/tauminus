// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{self, Read as _};
use std::net::IpAddr;
use std::time::Duration;

use postgres::fallible_iterator::FallibleIterator as _;
use postgres::types::ToSql;
use postgres::{Client, IsolationLevel, NoTls, Transaction};
use tauminus_team::{
    DeviceId, Entry, Hash, Invite, ItemHeader, KeyKind, Log, Role, SealedItem, VaultId,
};

use super::{AuditRow, MAX_ENTRY, audit_row, read_entries};

mod member_devices;
pub mod team_logs;

type Error = Box<dyn std::error::Error>;

pub(super) fn database() -> Result<Client, Error> {
    // Both transports use a local database. The member API authenticates
    // its callers separately from the service's database account.
    let host = std::env::var("TAUMINUS_HUB_PGHOST").map_err(
        |_| "set TAUMINUS_HUB_PGHOST to a local PostgreSQL socket directory or loopback address",
    )?;
    let socket = cfg!(unix) && std::path::Path::new(&host).is_absolute();
    if !socket && !host.parse::<IpAddr>().is_ok_and(|addr| addr.is_loopback()) {
        return Err("PostgreSQL must use a local socket directory or loopback address".into());
    }
    let user = std::env::var("TAUMINUS_HUB_PGUSER").map_err(|_| "set TAUMINUS_HUB_PGUSER")?;
    let name =
        std::env::var("TAUMINUS_HUB_PGDATABASE").map_err(|_| "set TAUMINUS_HUB_PGDATABASE")?;
    let mut config = postgres::Config::new();
    config
        .host(&host)
        .user(&user)
        .dbname(&name)
        .application_name("tauminus-hub")
        .options("-c lock_timeout=15000 -c statement_timeout=30000")
        .connect_timeout(Duration::from_secs(5));
    if let Ok(port) = std::env::var("TAUMINUS_HUB_PGPORT") {
        config.port(port.parse()?);
    }
    if let Ok(password) = std::env::var("TAUMINUS_HUB_PGPASSWORD") {
        config.password(password);
    }
    config
        .connect(NoTls)
        .map_err(|_| "could not connect to the local Hub database".into())
}

pub(super) fn init() -> Result<(), Error> {
    let mut db = database()?;
    db.batch_execute(include_str!("schema.sql"))
        .map_err(|_| "could not initialize the Hub schema")?;
    member_devices::backfill(&mut db)
}

fn framed(entries: &[Entry]) -> Result<Vec<u8>, Error> {
    let mut history = Vec::new();
    for entry in entries {
        let bytes = entry.to_bytes();
        history.extend(u32::try_from(bytes.len())?.to_be_bytes());
        history.extend(bytes);
    }
    Ok(history)
}

pub(super) const LOCK: &str = "SELECT first_hash, sequence, head_hash, member_devices_head FROM tauminus_hub.vaults WHERE id=$1 FOR UPDATE";

pub(super) fn checkpoint(row: &postgres::Row) -> Result<Invite, Error> {
    let hash = |i| -> Result<Hash, Error> {
        let bytes: &[u8] = row.try_get(i)?;
        bytes
            .try_into()
            .map_err(|_| "invalid checkpoint in the Hub database".into())
    };
    Ok(Invite {
        first: hash(0)?,
        seq: u64::try_from(row.try_get::<_, i64>(1)?)?,
        head: hash(2)?,
    })
}

pub(super) fn membership(pin: &Invite, entries: &[Entry]) -> Result<(), Error> {
    let first = entries.first().ok_or("empty membership request")?;
    if entries
        .windows(2)
        .any(|pair| pair[0].seq.checked_add(1) != Some(pair[1].seq))
    {
        return Err("membership request must be a contiguous batch".into());
    }
    let id = first.vault;
    let mut db = database()?;
    let log = if first.seq == 0 {
        Log::join(pin, entries)?
    } else {
        let mut log = current(&mut db, id, None, |_| {})?;
        if log.invite().first != pin.first {
            return Err("the submitted history forks the current membership".into());
        }
        log.extend(entries)?;
        if !log.knows(pin.seq, &pin.head) {
            return Err("the submitted history does not contain the trusted checkpoint".into());
        }
        log
    };
    let (seq, head) = log.head();
    let seq = i64::try_from(seq)?;
    let mut tx = db.transaction()?;
    if first.seq == 0 {
        let added = tx.execute(
            "INSERT INTO tauminus_hub.vaults (id, first_hash, sequence, head_hash, initial_history)
             VALUES ($1,$2,$3,$4,$5) ON CONFLICT (id) DO NOTHING",
            &[
                &&id.0[..],
                &&pin.first[..],
                &seq,
                &&head[..],
                &framed(entries)?,
            ],
        )?;
        if added == 1 {
            member_devices::replace(&mut tx, &log)?;
            tx.commit()?;
            return Ok(());
        }
    }
    let locked = tx.query_one(LOCK, &[&&id.0[..]])?;
    let prior = checkpoint(&locked)?;
    let projection_current = locked.try_get::<_, Option<&[u8]>>(3)? == Some(&prior.head[..]);
    if prior.first != pin.first
        || !log.knows(prior.seq, &prior.head)
        || entries.last().is_none_or(|entry| entry.seq < prior.seq)
    {
        return Err("the submitted history rolls back or forks the current membership".into());
    }
    let suffix = &entries[entries.partition_point(|entry| entry.seq <= prior.seq)..];
    if let Some(next) = suffix.first() {
        tx.execute(
            "INSERT INTO tauminus_hub.membership_batches (vault,first_sequence,history)
             VALUES ($1,$2,$3)",
            &[&&id.0[..], &i64::try_from(next.seq)?, &framed(suffix)?],
        )?;
        tx.execute(
            "UPDATE tauminus_hub.vaults SET sequence=$2,head_hash=$3 WHERE id=$1",
            &[&&id.0[..], &seq, &&head[..]],
        )?;
    }
    // An older writer can advance the signed head without updating this
    // projection. A retry at that same checkpoint repairs it under the lock.
    if !suffix.is_empty() || !projection_current {
        member_devices::replace(&mut tx, &log)?;
    }
    tx.commit()?;
    Ok(())
}

pub(super) fn current(
    db: &mut Client,
    vault: VaultId,
    expected: Option<(u64, Hash)>,
    mut visit: impl FnMut(&[Entry]),
) -> Result<Log, Error> {
    let row = db
        .query_opt(
            "SELECT first_hash,sequence,head_hash,initial_history FROM tauminus_hub.vaults WHERE id=$1",
            &[&&vault.0[..]],
        )?
        .ok_or("unknown team vault")?;
    let pin = checkpoint(&row)?;
    if expected.is_some_and(|expected| expected != (pin.seq, pin.head)) {
        return Err("the writer has a stale membership log".into());
    }
    let entries = read_entries(row.try_get::<_, &[u8]>(3)?)?;
    let mut log = Log::verify(&pin.first, &entries)?;
    visit(&entries);
    drop(entries);
    drop(row);
    let through = i64::try_from(pin.seq)?;
    let key = &vault.0[..];
    let params: [&(dyn ToSql + Sync); 2] = [&key, &through];
    let mut batches = db.query_raw(
        "SELECT first_sequence,history FROM tauminus_hub.membership_batches
         WHERE vault=$1 AND first_sequence <= $2 ORDER BY first_sequence",
        params,
    )?;
    while let Some(batch) = batches.next()? {
        let start = u64::try_from(batch.try_get::<_, i64>(0)?)?;
        let entries = read_entries(batch.try_get::<_, &[u8]>(1)?)?;
        if entries.first().is_none_or(|entry| entry.seq != start) {
            return Err("inconsistent stored membership batch".into());
        }
        log = log.append(&entries)?;
        visit(&entries);
    }
    if log.vault() != vault || log.invite() != pin {
        return Err("inconsistent membership in the Hub database".into());
    }
    Ok(log)
}

fn read_envelope() -> Result<Vec<u8>, Error> {
    let mut wire = Vec::new();
    io::stdin()
        .lock()
        .take(u64::try_from(MAX_ENTRY)? + 1)
        .read_to_end(&mut wire)?;
    if wire.len() > MAX_ENTRY {
        return Err("sealed item exceeds the input limit".into());
    }
    Ok(wire)
}

pub(super) fn put() -> Result<(), Error> {
    let wire = read_envelope()?;
    let item = SealedItem::from_bytes(&wire)?;
    let mut db = database()?;
    let log = current(
        &mut db,
        item.header.vault,
        Some((item.header.seq, item.header.head)),
        |_| {},
    )?;
    item.verify_new_write(&log)?;
    let digest = item.digest();
    // Verify signatures outside the write lock. After a queued revocation
    // commits, the previously verified checkpoint can no longer authorize a write.
    // The next share ordinal must see writes committed while we waited for the lock.
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    let locked = tx.query_one(LOCK, &[&&item.header.vault.0[..]])?;
    if checkpoint(&locked)? != log.invite() {
        return Err("membership changed before this write could commit".into());
    }
    insert_item(&mut tx, &item, digest, &wire)?;
    tx.commit()?;
    Ok(())
}

/// Insert a verified write while holding the vault lock at its signed checkpoint.
pub(super) fn insert_item(
    tx: &mut Transaction<'_>,
    item: &SealedItem,
    digest: Hash,
    wire: &[u8],
) -> Result<(), Error> {
    let inserted = tx.execute(
        "INSERT INTO tauminus_hub.item_versions (vault, item_id, digest, envelope)
         VALUES ($1,$2,$3,$4) ON CONFLICT (vault,digest) DO NOTHING",
        &[
            &&item.header.vault.0[..],
            &&item.header.item[..],
            &&digest[..],
            &wire,
        ],
    )?;
    if inserted != 0 {
        record_share(tx, &item.header, digest)?;
    }
    Ok(())
}

/// New items and recordings share one ordinal stream under the vault lock.
fn record_share(tx: &mut Transaction<'_>, header: &ItemHeader, digest: Hash) -> Result<(), Error> {
    tx.execute(
        "INSERT INTO tauminus_hub.share_events
             (vault, ordinal, membership_sequence, actor_device, item_id, digest)
         VALUES ($1, (SELECT COALESCE(MAX(ordinal),0)+1
                      FROM tauminus_hub.share_events WHERE vault=$1), $2,$3,$4,$5)",
        &[
            &&header.vault.0[..],
            &i64::try_from(header.seq)?,
            &&header.writer.0[..],
            &&header.item[..],
            &&digest[..],
        ],
    )?;
    Ok(())
}

/// The trusted operator passes the device it acts for. Decide whether to
/// release these stored bytes under the same lock as membership changes.
pub(super) fn use_item(vault: VaultId, member: DeviceId, digest: Hash) -> Result<Vec<u8>, Error> {
    let mut db = database()?;
    let log = current(&mut db, vault, None, |_| {})?;
    log.check_use(member, false)?;
    let mut tx = db.transaction()?;
    if checkpoint(&tx.query_one(LOCK, &[&&vault.0[..]])?)? != log.invite() {
        return Err("membership changed before this item could be released".into());
    }
    let envelope = release_item(&mut tx, &log, member, digest)?;
    tx.commit()?;
    Ok(envelope)
}

pub(super) fn release_item(
    tx: &mut Transaction<'_>,
    log: &Log,
    member: DeviceId,
    digest: Hash,
) -> Result<Vec<u8>, Error> {
    let vault = log.vault();
    let row = tx
        .query_opt(
            "SELECT envelope FROM tauminus_hub.item_versions WHERE vault=$1 AND digest=$2",
            &[&&vault.0[..], &&digest[..]],
        )?
        .ok_or("unknown item version in this vault")?;
    let envelope: Vec<u8> = row.try_get(0)?;
    let item = SealedItem::from_bytes(&envelope)?;
    if item.header.vault != vault || item.digest() != digest {
        return Err("inconsistent item version in the Hub database".into());
    }
    log.check_use(member, item.header.kind == KeyKind::Secrets)?;
    item.verify_stored_version(log)?;
    Ok(envelope)
}

/// Verify the entire history before evaluating the current role or returning
/// any rows. Membership changes serialize with the final release decision.
pub(super) fn audit_vault(
    vault: VaultId,
    reader: DeviceId,
    filter: Option<&str>,
    after: i64,
    mut out: impl io::Write,
) -> Result<(), Error> {
    let mut db = database()?;
    let mut rows: Vec<AuditRow> = Vec::new();
    let log = current(&mut db, vault, None, |entries| {
        if !matches!(filter, Some("recording-access" | "share")) {
            rows.extend(entries.iter().map(audit_row));
        }
    })?;
    let (seq, _) = log.head();
    let access = log
        .device_at(reader, seq)
        .and_then(|card| log.role_at(&card.user, seq));
    if !matches!(access, Some((Role::Admin, _))) {
        return Err("only a current vault admin may read its membership audit".into());
    }
    let mut tx = db.transaction()?;
    if checkpoint(&tx.query_one(LOCK, &[&&vault.0[..]])?)? != log.invite() {
        return Err("membership changed before this audit could be released".into());
    }
    if filter == Some("share") {
        let events = tx.query(
            "SELECT ordinal, encode(actor_device,'hex'), encode(item_id,'hex'),
                    encode(digest,'hex'), membership_sequence
             FROM tauminus_hub.share_events
             WHERE vault=$1 AND ordinal>$2 ORDER BY ordinal LIMIT 100",
            &[&&vault.0[..], &after],
        )?;
        tx.commit()?;
        for row in events {
            writeln!(
                out,
                "{}\tshare\t{}\t{}\t{}\t{}",
                row.try_get::<_, i64>(0)?,
                row.try_get::<_, &str>(1)?,
                row.try_get::<_, &str>(2)?,
                row.try_get::<_, &str>(3)?,
                row.try_get::<_, i64>(4)?
            )?;
        }
    } else if filter == Some("recording-access") {
        let events = team_logs::audit::page(&mut tx, &log, Role::Admin, after, None)?;
        tx.commit()?;
        for e in events {
            writeln!(
                out,
                "{}\trecording-access\t{}\t{}\t{}\t{}",
                e.ordinal,
                e.actor_device,
                e.target_device,
                e.resulting_grant,
                e.membership_sequence
            )?;
        }
    } else {
        tx.commit()?;
        super::write_audit(rows, filter, out)?;
    }
    Ok(())
}
