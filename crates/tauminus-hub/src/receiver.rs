// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{self, Read as _};
use std::net::IpAddr;
use std::time::Duration;

use postgres::{Client, NoTls};
use tauminus_team::{DeviceId, Entry, Hash, Invite, KeyKind, Log, SealedItem, VaultId};

use super::{MAX_ENTRY, read_entries};

type Error = Box<dyn std::error::Error>;

fn database() -> Result<Client, Error> {
    // This operator transport connects to a local database. The later network
    // service authenticates its own clients independently of this account.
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
    database()?
        .batch_execute(include_str!("schema.sql"))
        .map_err(|_| "could not initialize the Hub schema".into())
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

const LOCK: &str =
    "SELECT first_hash, sequence, head_hash FROM tauminus_hub.vaults WHERE id=$1 FOR UPDATE";

fn checkpoint(row: &postgres::Row) -> Result<Invite, Error> {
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
    let log = Log::join(pin, entries)?;
    let history = framed(entries)?;
    let (seq, head) = log.head();
    let seq = i64::try_from(seq)?;
    let id = log.vault();
    let mut db = database()?;
    let mut tx = db.transaction()?;
    let added = tx.execute(
        "INSERT INTO tauminus_hub.vaults (id, first_hash, sequence, head_hash, history)
         VALUES ($1,$2,$3,$4,$5) ON CONFLICT (id) DO NOTHING",
        &[&&id.0[..], &&pin.first[..], &seq, &&head[..], &history],
    )?;
    if added == 0 {
        let prior = checkpoint(&tx.query_one(LOCK, &[&&id.0[..]])?)?;
        if prior.first != pin.first || !log.knows(prior.seq, &prior.head) {
            return Err("the submitted history rolls back or forks the current membership".into());
        }
        if prior.head != head {
            tx.execute(
                "UPDATE tauminus_hub.vaults SET sequence=$2, head_hash=$3, history=$4 WHERE id=$1",
                &[&&id.0[..], &seq, &&head[..], &history],
            )?;
        }
    }
    tx.commit()?;
    Ok(())
}

fn current(db: &mut Client, vault: VaultId, expected: Option<(u64, Hash)>) -> Result<Log, Error> {
    let row = db
        .query_opt(
            "SELECT first_hash, sequence, head_hash, history FROM tauminus_hub.vaults WHERE id=$1",
            &[&&vault.0[..]],
        )?
        .ok_or("unknown team vault")?;
    let pin = checkpoint(&row)?;
    if expected.is_some_and(|head| head != (pin.seq, pin.head)) {
        return Err("the writer has a stale membership log".into());
    }
    let history: &[u8] = row.try_get(3)?;
    let log = Log::join(&pin, &read_entries(history)?)?;
    if log.vault() != vault || log.head() != (pin.seq, pin.head) {
        return Err("inconsistent membership in the Hub database".into());
    }
    Ok(log)
}

pub(super) fn put() -> Result<(), Error> {
    let mut wire = Vec::new();
    io::stdin()
        .lock()
        .take(u64::try_from(MAX_ENTRY)? + 1)
        .read_to_end(&mut wire)?;
    if wire.len() > MAX_ENTRY {
        return Err("sealed item exceeds the input limit".into());
    }
    let item = SealedItem::from_bytes(&wire)?;
    let mut db = database()?;
    let log = current(
        &mut db,
        item.header.vault,
        Some((item.header.seq, item.header.head)),
    )?;
    item.verify_new_write(&log)?;
    let digest = item.digest();
    // Verify signatures outside the write lock. After a queued revocation
    // commits, the previously verified checkpoint can no longer authorize a write.
    let mut tx = db.transaction()?;
    let locked = tx.query_one(LOCK, &[&&item.header.vault.0[..]])?;
    if checkpoint(&locked)? != log.invite() {
        return Err("membership changed before this write could commit".into());
    }
    tx.execute(
        "INSERT INTO tauminus_hub.item_versions (vault, item_id, digest, envelope)
                VALUES ($1,$2,$3,$4) ON CONFLICT (vault,digest) DO NOTHING",
        &[
            &&item.header.vault.0[..],
            &&item.header.item[..],
            &&digest[..],
            &wire,
        ],
    )?;
    tx.commit()?;
    Ok(())
}

/// The trusted operator passes the device it acts for. Decide whether to
/// release these stored bytes under the same lock as membership changes.
pub(super) fn use_item(vault: VaultId, member: DeviceId, digest: Hash) -> Result<Vec<u8>, Error> {
    let mut db = database()?;
    let log = current(&mut db, vault, None)?;
    log.check_use(member, false)?;
    let mut tx = db.transaction()?;
    if checkpoint(&tx.query_one(LOCK, &[&&vault.0[..]])?)? != log.invite() {
        return Err("membership changed before this item could be released".into());
    }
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
    item.verify_stored_version(&log)?;
    tx.commit()?;
    Ok(envelope)
}
