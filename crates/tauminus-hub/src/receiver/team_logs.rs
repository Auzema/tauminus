// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Storage and release of signed, encrypted team recordings. The transport
//! supplies the principal after authenticating the member and enrolled device.

use postgres::{Client, IsolationLevel, Transaction};
use tauminus_team::{DeviceId, Hash, Log, Role, SealedTeamLog, UserId, VaultId};

use super::{Error, LOCK, checkpoint, current, database, read_envelope};

pub(crate) mod audit;
pub(crate) mod notes;

/// Identity supplied by the trusted transport, separately from request data.
/// Constructing this value does not authenticate a network caller.
#[derive(Debug)]
pub struct Member<'a> {
    pub vault: VaultId,
    pub subject: &'a UserId,
    pub device: DeviceId,
}

#[derive(Clone, Copy, Debug)]
pub enum Action {
    View,
    Export,
}

#[derive(Clone, Copy, Debug, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Grant {
    None,
    View,
    ViewAndExport,
}

fn locked<'a>(db: &'a mut Client, log: &Log) -> Result<Transaction<'a>, Error> {
    // The ACL is a separate row. Its read needs a fresh snapshot after
    // acquiring the vault lock, even if the server default is stricter.
    let mut tx = db
        .build_transaction()
        .isolation_level(IsolationLevel::ReadCommitted)
        .start()?;
    let row = tx.query_one(LOCK, &[&&log.vault().0[..]])?;
    if checkpoint(&row)? != log.invite() {
        return Err("team membership changed during this request".into());
    }
    Ok(tx)
}

fn role(log: &Log, member: &Member<'_>) -> Result<Role, Error> {
    let seq = log.head().0;
    let card = log
        .device_at(member.device, seq)
        .filter(|card| &card.user == member.subject && log.vault() == member.vault)
        .ok_or("not a current member device of this team")?;
    log.role_at(&card.user, seq)
        .map(|(role, _)| role)
        .ok_or_else(|| "not a current member device of this team".into())
}

pub(crate) fn put() -> Result<(), Error> {
    let bytes = read_envelope()?;
    let record = SealedTeamLog::from_bytes(&bytes)?;
    let header = &record.header;
    let mut db = database()?;
    let log = current(
        &mut db,
        header.vault,
        Some((header.seq, header.head)),
        |_| {},
    )?;
    record.verify_new_write(&log)?;
    let digest = record.digest();
    let mut tx = locked(&mut db, &log)?;
    insert_version(&mut tx, &record, digest, &bytes)?;
    tx.commit()?;
    Ok(())
}

/// Store a verified recording under the vault lock without granting read access.
pub(crate) fn insert_version(
    tx: &mut Transaction<'_>,
    record: &SealedTeamLog,
    digest: Hash,
    wire: &[u8],
) -> Result<(), Error> {
    let key = &record.header.vault.0[..];
    let version = &digest[..];
    if tx
        .query_opt(
            "SELECT 1 FROM tauminus_hub.deleted_team_logs WHERE vault=$1 AND digest=$2",
            &[&key, &version],
        )?
        .is_some()
    {
        return Err("team recording was deleted".into());
    }
    let added = tx.execute(
        "INSERT INTO tauminus_hub.team_log_versions(vault,digest,envelope)
         VALUES ($1,$2,$3) ON CONFLICT (vault,digest) DO NOTHING",
        &[&key, &version, &wire],
    )?;
    if added == 1 {
        super::record_share(tx, &record.header, digest)?;
    } else {
        // A verified retry can repair corrupted storage without recording a second share.
        tx.execute(
            "UPDATE tauminus_hub.team_log_versions SET envelope=$3
             WHERE vault=$1 AND digest=$2 AND envelope <> $3",
            &[&key, &version, &wire],
        )?;
    }
    Ok(())
}

/// Set one enrolled device's permissions for this team's logs. A grant never
/// follows its owner to another device. Membership and rights changes share
/// the same lock with the final release decision.
pub fn set_access(admin: &Member<'_>, target: DeviceId, grant: Grant) -> Result<(), Error> {
    let mut db = database()?;
    let log = current(&mut db, admin.vault, None, |_| {})?;
    let mut tx = locked(&mut db, &log)?;
    write_access(
        &mut tx,
        &log,
        role(&log, admin)?,
        admin.device,
        target,
        grant,
    )?;
    tx.commit()?;
    Ok(())
}

/// Apply the ACL change in the transaction that verified the administrator.
pub(crate) fn write_access(
    tx: &mut Transaction<'_>,
    log: &Log,
    actor_role: Role,
    actor_device: DeviceId,
    target: DeviceId,
    grant: Grant,
) -> Result<(), Error> {
    if actor_role != Role::Admin {
        return Err("only a current team admin may change log permissions".into());
    }
    let key = &log.vault().0[..];
    let device = &target.0[..];
    let changed = match grant {
        Grant::None => tx.execute(
            "DELETE FROM tauminus_hub.team_log_access WHERE vault=$1 AND device=$2",
            &[&key, &device],
        )?,
        Grant::View | Grant::ViewAndExport => {
            let seq = log.head().0;
            if log
                .device_at(target, seq)
                .and_then(|card| log.role_at(&card.user, seq))
                .is_none()
            {
                return Err("log grants require a current member device".into());
            }
            tx.execute("INSERT INTO tauminus_hub.team_log_access(vault,device,may_export) VALUES ($1,$2,$3)
                        ON CONFLICT (vault,device) DO UPDATE SET may_export=EXCLUDED.may_export
                        WHERE team_log_access.may_export IS DISTINCT FROM EXCLUDED.may_export",
                       &[&key,&device,&matches!(grant, Grant::ViewAndExport)])?
        }
    };
    if changed != 0 {
        audit::record(tx, log, actor_device, target, grant)?;
    }
    Ok(())
}

/// Return exactly one sealed version at the authorized library handoff.
/// A later request always rechecks the current role and the requested action.
pub fn release(member: &Member<'_>, version: Hash, action: Action) -> Result<Vec<u8>, Error> {
    let mut db = database()?;
    let log = current(&mut db, member.vault, None, |_| {})?;
    let mut tx = locked(&mut db, &log)?;
    role(&log, member)?;
    let bytes = release_version(&mut tx, &log, member.device, version, action)?;
    tx.commit()?;
    Ok(bytes)
}

/// Reject unknown versions and absent grants before replaying the vault history.
/// The release query independently enforces both predicates inside the vault lock.
pub(crate) fn check_available(
    db: &mut Client,
    vault: VaultId,
    device: DeviceId,
    version: Hash,
    action: Action,
) -> Result<(), Error> {
    let row = db.query_opt(
        "SELECT 1 FROM tauminus_hub.team_log_access a
            JOIN tauminus_hub.team_log_versions v ON v.vault=a.vault
            WHERE a.vault=$1 AND a.device=$2 AND v.digest=$3 AND (NOT $4 OR a.may_export)",
        &[
            &&vault.0[..],
            &&device.0[..],
            &&version[..],
            &matches!(action, Action::Export),
        ],
    )?;
    row.ok_or("team log unavailable for this operation")?;
    Ok(())
}

/// Evaluate the device ACL and stored version under the caller's membership lock.
pub(crate) fn release_version(
    tx: &mut Transaction<'_>,
    log: &Log,
    device: DeviceId,
    version: Hash,
    action: Action,
) -> Result<Vec<u8>, Error> {
    let row = tx
        .query_opt(
            "SELECT v.envelope FROM tauminus_hub.team_log_access a
          JOIN tauminus_hub.team_log_versions v ON v.vault=a.vault
          WHERE a.vault=$1 AND a.device=$2 AND v.digest=$3 AND (NOT $4 OR a.may_export)",
            &[
                &&log.vault().0[..],
                &&device.0[..],
                &&version[..],
                &matches!(action, Action::Export),
            ],
        )?
        .ok_or("team log unavailable for this operation")?;
    let bytes: Vec<u8> = row.try_get(0)?;
    let record = SealedTeamLog::from_bytes(&bytes)?;
    if record.header.vault != log.vault() || record.digest() != version {
        return Err("inconsistent stored team log".into());
    }
    record.verify_stored_version(log)?;
    Ok(bytes)
}
