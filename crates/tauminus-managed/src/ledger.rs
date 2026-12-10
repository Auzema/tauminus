// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::{Fault, MAX_APPROVAL_AGE, MAX_PER_ACCOUNT, Record, valid_id};
use rusqlite::{Connection, OptionalExtension as _, Row, params};
use std::{
    fs::{self, File},
    path::Path,
};

#[derive(Debug)]
pub(super) struct Ledger {
    db: Connection,
    pub(super) identity: String,
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "held for the ledger's lifetime; dropping it releases the operator lock"
        )
    )]
    lock: OperatorLock,
}

#[derive(Debug)]
struct OperatorLock(File);

impl Drop for OperatorLock {
    fn drop(&mut self) {
        // The final descriptor can also be held by a concurrently starting CLI.
        let _ = self.0.unlock();
    }
}
fn row(r: &Row<'_>) -> rusqlite::Result<Record> {
    Ok(Record {
        id: r.get(0)?,
        checkout: r.get(1)?,
        expires: u64::from(r.get::<_, u32>(2)?),
        ttl: r.get(3)?,
        instance: r.get(4)?,
        pin: r.get(5)?,
        terminating: r.get(6)?,
        configuration: r.get(7)?,
        absent_since: r.get::<_, Option<u32>>(8)?.map(u64::from),
    })
}
const SELECT: &str =
    "SELECT id,checkout,expires,ttl,instance,pin,terminating,provider,absent_since FROM leases";
impl Ledger {
    pub(super) fn open(dir: &Path, account: &str) -> Result<Self, Fault> {
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        builder
            .recursive(true)
            .create(dir)
            .map_err(|_| Fault::Unavailable)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("operator.lock"))
            .map_err(|_| Fault::Unavailable)?;
        lock.try_lock().map_err(|_| Fault::Unavailable)?;
        let lock = OperatorLock(lock);
        let db = Connection::open(dir.join("managed.sqlite3"))?;
        db.execute_batch("PRAGMA synchronous=FULL; PRAGMA secure_delete=ON;
           CREATE TABLE IF NOT EXISTS operator_account(singleton INTEGER PRIMARY KEY CHECK(singleton=1), account TEXT NOT NULL);
           CREATE TABLE IF NOT EXISTS leases(id TEXT PRIMARY KEY,checkout TEXT NOT NULL UNIQUE,expires INTEGER NOT NULL,ttl INTEGER NOT NULL,instance TEXT,pin TEXT,terminating INTEGER NOT NULL DEFAULT 0,provider TEXT NOT NULL,absent_since INTEGER,attempted INTEGER NOT NULL DEFAULT 0);
           CREATE TABLE IF NOT EXISTS operator_identity(singleton INTEGER PRIMARY KEY CHECK(singleton=1), id TEXT NOT NULL);
           CREATE TABLE IF NOT EXISTS legacy_approval_fences(checkout TEXT PRIMARY KEY, valid_until INTEGER NOT NULL);
           CREATE TABLE IF NOT EXISTS approval_clock(singleton INTEGER PRIMARY KEY CHECK(singleton=1), expired_before INTEGER NOT NULL);
           CREATE TABLE IF NOT EXISTS approvals(id TEXT PRIMARY KEY,lease TEXT NOT NULL,valid_until INTEGER NOT NULL);")?;
        db.execute(
            "INSERT OR IGNORE INTO operator_account(singleton,account) VALUES(1,?)",
            [account],
        )?;
        let registered: String = db.query_row(
            "SELECT account FROM operator_account WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        if registered != account {
            return Err(Fault::Conflict);
        }
        // Exclusive ownership and the durable attempted flag prove these rows never dispatched.
        db.execute(
            "DELETE FROM leases WHERE attempted=0 AND instance IS NULL",
            [],
        )?;
        db.execute(
            "UPDATE leases SET absent_since=NULL WHERE absent_since IS NOT NULL",
            [],
        )?;
        db.execute(
            "INSERT OR IGNORE INTO operator_identity(singleton,id) VALUES(1,?)",
            [format!("{:032x}", rand::random::<u128>())],
        )?;
        let identity: String = db.query_row(
            "SELECT id FROM operator_identity WHERE singleton=1",
            [],
            |r| r.get(0),
        )?;
        if !valid_id(&identity, 16) {
            return Err(Fault::Unavailable);
        }
        Ok(Self { db, identity, lock })
    }
    pub(super) fn all(&self) -> Result<Vec<Record>, Fault> {
        Ok(self
            .db
            .prepare(&format!("{SELECT} ORDER BY id"))?
            .query_map([], row)?
            .collect::<Result<_, _>>()?)
    }
    pub(super) fn exact(&self, checkout: &str, id: &str) -> Result<Record, Fault> {
        if !valid_id(checkout, 32) || !valid_id(id, 16) {
            return Err(Fault::Invalid);
        }
        self.db
            .query_row(
                &format!("{SELECT} WHERE checkout=? AND id=?"),
                params![checkout, id],
                row,
            )
            .optional()?
            .ok_or(Fault::NotFound)
    }
    pub(super) fn reserve(
        &mut self,
        checkout: &str,
        ttl: u8,
        approval: &str,
        approved_at: u64,
        now: u64,
        provider: &str,
    ) -> Result<Record, Fault> {
        let tx = self.db.transaction()?;
        Self::advance_approval_clock(&tx, now)?;
        let deadline = i64::try_from(approved_at.saturating_add(MAX_APPROVAL_AGE))
            .map_err(|_| Fault::Invalid)?;
        if tx.query_row(
            "SELECT expired_before > ? FROM approval_clock WHERE singleton=1",
            [deadline],
            |row| row.get::<_, bool>(0),
        )? {
            return Err(Fault::Conflict);
        }
        tx.execute(
            "DELETE FROM approvals WHERE valid_until < ?",
            [i64::try_from(now).map_err(|_| Fault::Invalid)?],
        )?;
        let old: Option<String> = tx
            .query_row("SELECT lease FROM approvals WHERE id=?", [approval], |r| {
                r.get(0)
            })
            .optional()?;
        let existing = tx
            .query_row(&format!("{SELECT} WHERE checkout=?"), [checkout], row)
            .optional()?;
        if old
            .as_ref()
            .is_some_and(|id| existing.as_ref().map(|l| &l.id) != Some(id))
        {
            return Err(Fault::Conflict);
        }
        let id = if let Some(r) = existing {
            if r.ttl != ttl || r.terminating || r.expires <= now {
                return Err(Fault::Conflict);
            }
            r.id
        } else {
            let count: u32 = tx.query_row("SELECT count(*) FROM leases", [], |r| r.get(0))?;
            if count >= MAX_PER_ACCOUNT {
                return Err(Fault::Conflict);
            }
            let id = format!("{:032x}", rand::random::<u128>());
            let expires = now
                .checked_add(u64::from(ttl) * 3600)
                .ok_or(Fault::Invalid)?;
            tx.execute(
                "INSERT INTO leases(id,checkout,expires,ttl,provider) VALUES(?,?,?,?,?)",
                params![
                    id,
                    checkout,
                    u32::try_from(expires).map_err(|_| Fault::Invalid)?,
                    ttl,
                    provider
                ],
            )?;
            id
        };
        tx.execute(
            "INSERT OR IGNORE INTO approvals(id,lease,valid_until) VALUES(?,?,?)",
            params![approval, id, deadline],
        )?;
        tx.commit()?;
        self.exact(checkout, &id)
    }
    /// A still-valid replay can only recover its original lease. It cannot
    /// allocate again after that lease is gone or has a pinned instance ID.
    pub(super) fn approval_spent(
        &self,
        receipt: &tauminus_cloud::managed::ApprovalReceipt,
        now: u64,
    ) -> Result<bool, Fault> {
        let deadline = receipt.approved_at.saturating_add(MAX_APPROVAL_AGE);
        let expired = now > deadline;
        let deadline = i64::try_from(deadline).map_err(|_| Fault::Invalid)?;
        // This inspection stays read-only. The original admission or the
        // monotonic cutoff recorded before purging it must survive a restart.
        let past_cutoff: bool = self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM approval_clock WHERE expired_before > ?)",
            [deadline],
            |row| row.get(0),
        )?;
        if past_cutoff {
            return Ok(true);
        }
        if receipt.approved_at > now.saturating_add(30) {
            return Err(Fault::Invalid);
        }
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM approvals a LEFT JOIN leases l ON l.id = a.lease
             WHERE a.id = ?2 AND a.valid_until = ?1 AND (?5 OR ?3 IS NOT NULL)
             AND (?3 IS NULL OR a.lease = ?3)
             AND (l.id IS NULL OR (l.checkout = ?4 AND l.instance IS NOT NULL)))",
            params![
                deadline,
                receipt.approval_id,
                receipt.lease_id,
                receipt.checkout_id,
                expired
            ],
            |row| row.get(0),
        )?)
    }

    // Only the highest observed approval time is retained. A backwards clock
    // correction cannot make a discarded approval valid again after restart.
    fn advance_approval_clock(db: &Connection, time: u64) -> Result<(), Fault> {
        db.execute(
            "INSERT INTO approval_clock(singleton,expired_before) VALUES(1,?)
             ON CONFLICT(singleton) DO UPDATE SET expired_before=excluded.expired_before
             WHERE excluded.expired_before > approval_clock.expired_before",
            [i64::try_from(time).map_err(|_| Fault::Invalid)?],
        )?;
        Ok(())
    }

    pub(super) fn fence_legacy(&self, checkout: &str, now: u64) -> Result<(), Fault> {
        // A legacy Create could have been approved up to 30s ahead of the
        // operator's clock. None of those approvals can be valid after this fence.
        let until =
            i64::try_from(now.saturating_add(MAX_APPROVAL_AGE + 30)).map_err(|_| Fault::Invalid)?;
        self.db.execute("INSERT INTO legacy_approval_fences(checkout,valid_until) VALUES(?,?) ON CONFLICT(checkout) DO UPDATE SET valid_until=MAX(valid_until,excluded.valid_until)",params![checkout,until])?;
        Ok(())
    }
    pub(super) fn legacy_fenced(&self, checkout: &str, now: u64) -> Result<bool, Fault> {
        Ok(self.db.query_row("SELECT EXISTS(SELECT 1 FROM legacy_approval_fences WHERE checkout IN (?, '*') AND valid_until>=?)", params![checkout,i64::try_from(now).map_err(|_|Fault::Invalid)?],|r|r.get(0))?)
    }
    pub(super) fn fence_approval(
        &self,
        approval: &str,
        lease: Option<&str>,
        approved_at: u64,
        now: u64,
    ) -> Result<(), Fault> {
        let until = approved_at.saturating_add(MAX_APPROVAL_AGE);
        Self::advance_approval_clock(&self.db, now)?;
        if until >= now {
            // An empty lease ID can never match a live reservation in reserve().
            self.db.execute(
                "INSERT OR IGNORE INTO approvals(id,lease,valid_until) VALUES(?,?,?)",
                params![
                    approval,
                    lease.unwrap_or(""),
                    i64::try_from(until).map_err(|_| Fault::Invalid)?
                ],
            )?;
        }
        Ok(())
    }

    /// Commit the uncertainty boundary before the provider can allocate.
    pub(super) fn begin_dispatch(&self, id: &str) -> Result<bool, Fault> {
        Ok(self.db.execute(
            "UPDATE leases SET attempted=1 WHERE id=? AND attempted=0",
            [id],
        )? == 1)
    }
    pub(super) fn set_instance(&self, id: &str, instance: &str) -> Result<(), Fault> {
        if self.db.execute(
            "UPDATE leases SET instance=?1,absent_since=NULL WHERE id=?2 AND (instance IS NULL OR instance=?1)",
            params![instance, id],
        )? != 1
        {
            return Err(Fault::Conflict);
        }
        Ok(())
    }
    pub(super) fn set_pin(&self, id: &str, key: &str) -> Result<(), Fault> {
        if self.db.execute(
            "UPDATE leases SET pin=?1 WHERE id=?2 AND (pin IS NULL OR pin=?1)",
            params![key, id],
        )? != 1
        {
            return Err(Fault::Conflict);
        }
        Ok(())
    }
    pub(super) fn observed_absent(&self, id: &str, now: u64) -> Result<(), Fault> {
        self.db.execute(
            "UPDATE leases SET absent_since=COALESCE(absent_since,?) WHERE id=?",
            params![u32::try_from(now).map_err(|_| Fault::Invalid)?, id],
        )?;
        Ok(())
    }
    pub(super) fn mark_terminating(&self, id: &str) -> Result<(), Fault> {
        self.db
            .execute("UPDATE leases SET terminating=1 WHERE id=?", [id])?;
        Ok(())
    }
    pub(super) fn release_unattempted(&self, id: &str) -> Result<(), Fault> {
        self.db.execute(
            "DELETE FROM leases WHERE id=? AND attempted=0 AND instance IS NULL",
            [id],
        )?;
        Ok(())
    }
    pub(super) fn release(&self, id: &str) -> Result<(), Fault> {
        self.db.execute("DELETE FROM leases WHERE id=?", [id])?;
        Ok(())
    }
    pub(super) fn purge_approvals(&self, now: u64) -> Result<(), Fault> {
        Self::advance_approval_clock(&self.db, now)?;
        self.db.execute(
            "DELETE FROM legacy_approval_fences WHERE valid_until < ?",
            [i64::try_from(now).map_err(|_| Fault::Invalid)?],
        )?;
        self.db.execute(
            "DELETE FROM approvals WHERE valid_until < ?",
            [i64::try_from(now).map_err(|_| Fault::Invalid)?],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod lock_tests {
    use super::*;

    #[test]
    fn reopening_the_ledger_with_an_inherited_descriptor() {
        let dir = tempfile::tempdir().unwrap();
        let ledger = Ledger::open(dir.path(), "fixture").unwrap();
        let inherited = ledger.lock.0.try_clone().unwrap();
        assert!(matches!(
            Ledger::open(dir.path(), "fixture"),
            Err(Fault::Unavailable)
        ));
        drop(ledger);
        // The copied descriptor stays open: dropping the ledger must still unlock.
        Ledger::open(dir.path(), "fixture").unwrap();
        drop(inherited);
    }
}
