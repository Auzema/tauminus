// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A durable, operator-side lease manager. Only operator configuration selects cloud credentials
//! and machine parameters. Each account has its own authenticated endpoint, ledger and SSH key.
pub mod http;
mod ledger;
pub mod provider;

use ledger::Ledger;
use provider::{LaunchFailure, Observed, Provider};
use std::path::Path;
pub use tauminus_cloud::managed::{
    ENDPOINT, Lease, ManagedStatus as Status, Reply, Request, valid_console_key, valid_id,
};

const MAX_APPROVAL_AGE: u64 = 300;
const MAX_PER_ACCOUNT: u32 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Invalid,
    Conflict,
    NotFound,
    Unavailable,
}
impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid => "Invalid managed machine request",
            Self::Conflict => {
                "Managed machine request conflicts with an existing lease or approval"
            }
            Self::NotFound => "Managed lease not found",
            Self::Unavailable => "The operator could not confirm the managed machine",
        })
    }
}
impl std::error::Error for Fault {}
impl From<rusqlite::Error> for Fault {
    fn from(_: rusqlite::Error) -> Self {
        Self::Unavailable
    }
}

#[derive(Debug)]
pub struct Record {
    pub id: String,
    pub checkout: String,
    pub expires: u64,
    pub(crate) ttl: u8,
    pub instance: Option<String>,
    pub(crate) pin: Option<String>,
    pub(crate) terminating: bool,
    pub configuration: String,
    pub(crate) absent_since: Option<u64>,
}
impl Record {
    /// Globally unique lease token and checkout tag must both match provider metadata.
    pub fn tag(&self) -> String {
        format!("managed-{}", self.checkout)
    }
    fn lease(&self) -> Lease {
        Lease {
            lease_id: self.id.clone(),
            checkout_id: self.checkout.clone(),
            expires_at: self.expires,
            status: if self.terminating {
                Status::Terminating
            } else if self.instance.is_some() {
                Status::Active
            } else {
                Status::Pending
            },
        }
    }
}

#[derive(Debug)]
pub struct Service<P> {
    db: Ledger,
    provider: P,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum InventoryMode {
    Inspect,
    Reconcile,
}

impl<P: Provider> Service<P> {
    /// Open one operator account. An OS lock excludes concurrent service processes for the ledger.
    pub fn open(directory: &Path, account: &str, provider: P) -> Result<Self, Fault> {
        if account.is_empty()
            || account.len() > 64
            || !account
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            return Err(Fault::Invalid);
        }
        Ok(Self {
            db: Ledger::open(directory, account)?,
            provider,
        })
    }

    pub async fn handle(&mut self, request: Request, now: u64) -> Result<Reply, Fault> {
        match request {
            Request::Identity => Ok(Reply::Identity {
                operator_id: self.db.identity.clone(),
            }),
            Request::OperatorInventory { operator_id } => {
                if operator_id != self.db.identity {
                    return Err(Fault::Conflict);
                }
                Ok(Reply::OperatorInventory {
                    operator_id,
                    leases: self.inventory(now, InventoryMode::Inspect).await?,
                })
            }
            Request::InspectApproval {
                operator_id,
                receipt,
            } => {
                if operator_id != self.db.identity {
                    return Err(Fault::Conflict);
                }
                if !valid_id(&receipt.checkout_id, 32)
                    || receipt
                        .lease_id
                        .as_deref()
                        .is_some_and(|id| !valid_id(id, 16))
                    || !valid_id(&receipt.approval_id, 16)
                    || receipt.approved_at > now.saturating_add(30)
                {
                    return Err(Fault::Invalid);
                }
                let settled = self.db.approval_spent(&receipt, now)?
                    && self
                        .inventory(now, InventoryMode::Inspect)
                        .await?
                        .iter()
                        .all(|lease| {
                            lease.status != Status::Unverified
                                && lease.checkout_id != receipt.checkout_id
                                && Some(&lease.lease_id) != receipt.lease_id.as_ref()
                        });
                Ok(Reply::ApprovalStatus {
                    operator_id,
                    receipt,
                    settled,
                })
            }
            Request::ReconcileLegacyInventory { operator_id } => {
                if operator_id != self.db.identity {
                    return Err(Fault::Conflict);
                }
                // Unknown historical checkout hashes can also have delayed approvals.
                self.db.fence_legacy("*", now)?;
                let leases = self.inventory(now, InventoryMode::Reconcile).await?;
                Ok(Reply::LegacyInventory {
                    operator_id,
                    leases,
                })
            }
            Request::CheckLegacy {
                operator_id,
                checkout_id,
            } => {
                if operator_id != self.db.identity || !valid_id(&checkout_id, 32) {
                    return Err(Fault::Conflict);
                }
                self.db.fence_legacy(&checkout_id, now)?;
                let lease = self.checkout_lease(&checkout_id, now).await?;
                Ok(Reply::Legacy {
                    operator_id,
                    checkout_id,
                    lease,
                })
            }
            Request::Create {
                operator_id,
                checkout_id,
                ttl_hours,
                approval_id,
                approved_at,
            } => {
                self.create(
                    operator_id.as_deref(),
                    &checkout_id,
                    ttl_hours,
                    &approval_id,
                    approved_at,
                    now,
                )
                .await
            }
            Request::List => Ok(Reply::Inventory {
                leases: self.inventory(now, InventoryMode::Reconcile).await?,
            }),
            Request::ReconcileApproval {
                operator_id,
                checkout_id,
                approval_id,
                approved_at,
            } => {
                self.reconcile_approval(operator_id, checkout_id, approval_id, approved_at, now)
                    .await
            }
            Request::Ssh {
                checkout_id,
                lease_id,
            } => {
                let record = self.db.exact(&checkout_id, &lease_id)?;
                if record.expires <= now || record.terminating {
                    return Err(Fault::Conflict);
                }
                let id = record.instance.as_deref().ok_or(Fault::Unavailable)?;
                let (address, host_key) = self.provider.connection(&record, id).await?;
                if !valid_console_key(&host_key)
                    || record.pin.as_ref().is_some_and(|pin| *pin != host_key)
                {
                    return Err(Fault::Unavailable);
                }
                self.db.set_pin(&lease_id, &host_key)?;
                Ok(Reply::Connection {
                    lease_id,
                    checkout_id,
                    address,
                    host_key,
                    expires_at: record.expires,
                })
            }
            Request::Remove {
                checkout_id,
                lease_id,
            } => {
                let r = self.db.exact(&checkout_id, &lease_id)?;
                self.remove(&r, now).await?;
                Ok(Reply::Removed)
            }
        }
    }

    async fn reconcile_approval(
        &mut self,
        operator_id: String,
        checkout_id: String,
        approval_id: String,
        approved_at: u64,
        now: u64,
    ) -> Result<Reply, Fault> {
        if operator_id != self.db.identity {
            return Err(Fault::Conflict);
        }
        if !valid_id(&checkout_id, 32)
            || !valid_id(&approval_id, 16)
            || approved_at > now.saturating_add(30)
        {
            return Err(Fault::Invalid);
        }
        // An empty inventory alone cannot exclude a delayed Create. Fence
        // that approval before telling its desktop it can switch providers.
        let lease = self.checkout_lease(&checkout_id, now).await?;
        self.db.fence_approval(
            &approval_id,
            lease.as_ref().map(|l| l.lease_id.as_str()),
            approved_at,
            now,
        )?;
        Ok(Reply::Admission {
            operator_id,
            checkout_id,
            approval_id,
            lease,
        })
    }

    async fn create(
        &mut self,
        operator_id: Option<&str>,
        checkout_id: &str,
        ttl_hours: u8,
        approval_id: &str,
        approved_at: u64,
        now: u64,
    ) -> Result<Reply, Fault> {
        if !valid_id(checkout_id, 32)
            || !valid_id(approval_id, 16)
            || !(1..=24).contains(&ttl_hours)
            || approved_at > now.saturating_add(30)
            || approved_at.saturating_add(MAX_APPROVAL_AGE) < now
        {
            return Err(Fault::Invalid);
        }
        if let Some(id) = operator_id {
            if id != self.db.identity {
                return Err(Fault::Conflict);
            }
        } else if self.db.legacy_fenced(checkout_id, now)? {
            return Err(Fault::Conflict);
        }
        let record = self.db.reserve(
            checkout_id,
            ttl_hours,
            approval_id,
            approved_at,
            now,
            self.provider.configuration(),
        )?;
        if record.terminating || record.expires <= now {
            return Err(Fault::Conflict);
        }
        let observed = match self.observe(&record).await {
            Ok(state) => state,
            Err(fault) => {
                self.db.release_unattempted(&record.id)?;
                return Err(fault);
            }
        };
        let id = match observed {
            Observed::Active(id) => id,
            Observed::Terminated(_) => {
                self.db.release(&record.id)?;
                return Err(Fault::Conflict);
            }
            Observed::Absent if record.instance.is_some() => {
                return Err(Fault::Unavailable);
            }
            Observed::Absent => {
                let first = self.db.begin_dispatch(&record.id)?;
                match self.provider.create(&record).await {
                    Ok(id) => id,
                    Err(failure) => {
                        if first && failure == LaunchFailure::Rejected {
                            self.db.release(&record.id)?;
                        }
                        return Err(Fault::Unavailable);
                    }
                }
            }
        };
        self.db.set_instance(&record.id, &id)?;
        Ok(Reply::Lease {
            lease: self.db.exact(checkout_id, &record.id)?.lease(),
        })
    }

    async fn checkout_lease(&mut self, checkout: &str, now: u64) -> Result<Option<Lease>, Fault> {
        let leases = self.inventory(now, InventoryMode::Reconcile).await?;
        Ok(leases.into_iter().find(|l| l.checkout_id == checkout))
    }

    async fn inventory(&mut self, now: u64, mode: InventoryMode) -> Result<Vec<Lease>, Fault> {
        let mut leases = Vec::new();
        for record in self.db.all()? {
            let mut lease = record.lease();
            let Ok(observed) = self.observe(&record).await else {
                lease.status = Status::Unverified;
                leases.push(lease);
                continue;
            };
            match observed {
                Observed::Terminated(_) => {
                    if mode == InventoryMode::Reconcile {
                        self.db.release(&record.id)?;
                    }
                    continue;
                }
                Observed::Active(id) => {
                    if mode == InventoryMode::Reconcile {
                        self.db.set_instance(&record.id, &id)?;
                    }
                    lease.status = Status::Active;
                }
                Observed::Absent => lease.status = Status::Pending,
            }
            if record.terminating || record.expires <= now {
                lease.status = Status::Terminating;
            }
            leases.push(lease);
        }
        Ok(leases)
    }

    async fn observe(&self, record: &Record) -> Result<Observed, Fault> {
        let observed = self.provider.observe(record).await?;
        if let Observed::Active(id) | Observed::Terminated(id) = &observed
            && record.instance.as_ref().is_some_and(|known| known != id)
        {
            return Err(Fault::Conflict);
        }
        Ok(observed)
    }

    /// The timer also runs at startup; a failed lease does not prevent other leases being reaped.
    pub async fn reap(&mut self, now: u64) -> Result<(), Fault> {
        let mut error = None;
        for r in self.db.all()? {
            if (r.expires <= now || r.terminating)
                && let Err(e) = self.remove(&r, now).await
            {
                error = Some(e);
            }
        }
        self.db.purge_approvals(now)?;
        error.map_or(Ok(()), Err)
    }

    async fn remove(&mut self, r: &Record, now: u64) -> Result<(), Fault> {
        self.db.mark_terminating(&r.id)?;
        match self.observe(r).await? {
            Observed::Active(id) => {
                self.db.set_instance(&r.id, &id)?;
                self.provider.terminate(r, &id).await?;
                // Termination is asynchronous. Keep capacity until authoritative completion.
            }
            Observed::Terminated(_) => self.db.release(&r.id)?,
            Observed::Absent => {
                if r.absent_since
                    .is_some_and(|since| now >= since.saturating_add(600))
                    && now >= r.expires.saturating_add(600)
                {
                    self.db.release(&r.id)?;
                } else {
                    self.db.observed_absent(&r.id, now)?;
                }
            }
        }
        Ok(())
    }
}
