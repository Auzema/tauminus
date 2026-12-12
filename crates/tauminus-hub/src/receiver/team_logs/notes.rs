// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Recording mutations share the membership lock with grant and release checks.
use super::{Action, Error, Hash, Log, Role, SealedTeamLog, Transaction, release_version};
use crate::member_auth::VerifiedMember;
use ring::digest::{SHA256, digest};

fn parent(tx: &mut Transaction<'_>, log: &Log, version: Hash) -> Result<(), Error> {
    let row = tx
        .query_opt(
            "SELECT envelope FROM tauminus_hub.team_log_versions WHERE vault=$1 AND digest=$2",
            &[&&log.vault().0[..], &&version[..]],
        )?
        .ok_or("recording unavailable")?;
    let stored = SealedTeamLog::from_bytes(row.try_get(0)?)?;
    if stored.header.vault != log.vault() || stored.digest() != version {
        return Err("inconsistent stored recording".into());
    }
    stored.verify_stored_version(log)?;
    Ok(())
}

// This signed item ID binds the note to a single recording version.
fn bound(note: &SealedTeamLog, version: Hash) -> bool {
    let mut input = b"tauminus-team/recording-note/1".to_vec();
    input.extend(version);
    digest(&SHA256, &input).as_ref()[..16] == note.header.item
}

pub(crate) fn add(
    tx: &mut Transaction<'_>,
    log: &Log,
    member: &VerifiedMember<'_>,
    version: Hash,
    note: &SealedTeamLog,
    wire: &[u8],
) -> Result<(), Error> {
    if member.role() != Role::Admin
        || note.header.writer != member.device()
        || note.header.vault != log.vault()
        || !bound(note, version)
    {
        return Err("not allowed to annotate this recording".into());
    }
    note.verify_new_write(log)?;
    parent(tx, log, version)?;
    tx.execute(
        "INSERT INTO tauminus_hub.team_log_notes(vault,version,ordinal,digest,envelope)
         VALUES ($1,$2,(SELECT COALESCE(MAX(ordinal),0)+1 FROM tauminus_hub.team_log_notes
                         WHERE vault=$1 AND version=$2),$3,$4)
         ON CONFLICT (vault,digest) DO NOTHING",
        &[
            &&log.vault().0[..],
            &&version[..],
            &&note.digest()[..],
            &wire,
        ],
    )?;
    Ok(())
}

pub(crate) fn next(
    tx: &mut Transaction<'_>,
    log: &Log,
    member: &VerifiedMember<'_>,
    version: Hash,
    ordinal: i64,
) -> Result<Vec<u8>, Error> {
    release_version(tx, log, member.device(), version, Action::View)?;
    let row = tx
        .query_opt(
            "SELECT digest,envelope FROM tauminus_hub.team_log_notes
         WHERE vault=$1 AND version=$2 AND ordinal=$3",
            &[&&log.vault().0[..], &&version[..], &ordinal],
        )?
        .ok_or("note unavailable")?;
    let wire: Vec<u8> = row.try_get(1)?;
    let note = SealedTeamLog::from_bytes(&wire)?;
    if note.header.vault != log.vault()
        || note.digest().as_slice() != row.try_get::<_, &[u8]>(0)?
        || !bound(&note, version)
    {
        return Err("inconsistent note".into());
    }
    note.verify_stored_version(log)?;
    Ok(wire)
}

pub(crate) fn delete(
    tx: &mut Transaction<'_>,
    log: &Log,
    role: Role,
    version: Hash,
) -> Result<(), Error> {
    if role != Role::Admin {
        return Err("only a current admin may delete recordings".into());
    }
    let count = tx.execute(
        "WITH removed AS (DELETE FROM tauminus_hub.team_log_versions
          WHERE vault=$1 AND digest=$2 RETURNING vault,digest)
         INSERT INTO tauminus_hub.deleted_team_logs(vault,digest) SELECT vault,digest FROM removed",
        &[&&log.vault().0[..], &&version[..]],
    )?;
    if count != 1 {
        return Err("recording unavailable".into());
    }
    Ok(())
}
