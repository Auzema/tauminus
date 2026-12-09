// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Local admission for managed launches. Every access takes the same two
//! process locks as EC2 and Azure. The operator owns the authoritative lease.
use super::{
    CommandError, Lease, Managed, ManagedLease, Reply, Request, Url, failed, hex_id, now, valid_id,
};
use crate::cloud::quota::{Books, Directories};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    fs,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
};
use tauminus_cloud::Clis;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Claim {
    folder: PathBuf,
    route: String,
    checkout: String,
    approval: String,
    approved_at: u64,
    ttl: u8,
    lease: Option<String>,
}

// The desktop retains a fingerprint, never the account credential. Opening a
// different authenticated account at the same URL cannot clear an old claim.
pub(super) fn route_id(endpoint: &Url, credential: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(endpoint.as_str().as_bytes());
    hash.update([0]);
    hash.update(credential);
    hex_id(&hash.finalize())
}

struct Claims {
    file: PathBuf,
    rows: Vec<Claim>,
}
impl Claims {
    fn open(managed: &Managed, _locks: &Books) -> Result<Self, CommandError> {
        let file = managed.dir.join("admission.json");
        let rows = match fs::File::open(&file) {
            Ok(input) => {
                let mut bytes = Vec::new();
                input
                    .take(1024 * 1024 + 1)
                    .read_to_end(&mut bytes)
                    .map_err(|_| failed("Could not read managed reservations."))?;
                if bytes.len() > 1024 * 1024 {
                    return Err(failed("Managed reservations exceed their size limit."));
                }
                serde_json::from_slice(&bytes)
                    .map_err(|_| failed("Invalid managed reservation file."))?
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(_) => return Err(failed("Cannot open managed checkout reservations.")),
        };
        Ok(Self { file, rows })
    }

    fn save(&self) -> Result<(), CommandError> {
        let dir = self
            .file
            .parent()
            .ok_or_else(|| failed("Invalid managed reservation directory."))?;
        let bytes = serde_json::to_vec(&self.rows)
            .map_err(|_| failed("Cannot encode managed reservations."))?;
        if bytes.len() > 1024 * 1024 {
            return Err(failed("Managed reservations exceed their size limit."));
        }
        let mut tmp = tempfile::NamedTempFile::new_in(dir)
            .map_err(|_| failed("Cannot stage managed reservations."))?;
        tmp.write_all(&bytes)
            .and_then(|()| tmp.as_file().sync_all())
            .map_err(|_| failed("Cannot save managed reservations."))?;
        tmp.persist(&self.file)
            .map_err(|_| failed("Cannot publish managed reservations."))?;
        tauminus_pty::transfer_recovery::sync_directory(dir)
            .map_err(|_| failed("Cannot sync managed reservations."))
    }

    fn get(&self, folder: &Path) -> Option<Claim> {
        self.rows.iter().find(|r| r.folder == folder).cloned()
    }
    fn replace(&mut self, claim: Claim) -> Result<(), CommandError> {
        self.rows.retain(|r| r.folder != claim.folder);
        self.rows.push(claim);
        self.save()
    }
    fn release(&mut self, folder: &Path) -> Result<(), CommandError> {
        self.rows.retain(|r| r.folder != folder);
        self.save()
    }
}

impl Claim {
    async fn resolve(&self, managed: &Managed) -> Result<Option<Lease>, CommandError> {
        let req = Request::ReconcileApproval {
            checkout_id: self.checkout.clone(),
            approval_id: self.approval.clone(),
            approved_at: self.approved_at,
        };
        let reply = managed.call_bound(&req, Some(&self.route)).await?;
        match reply {
            Reply::Admission {
                checkout_id,
                approval_id,
                lease,
            } if checkout_id == self.checkout
                && approval_id == self.approval
                && lease.as_ref().is_none_or(|l| {
                    l.checkout_id == self.checkout && valid_id(&l.lease_id, 16)
                }) =>
            {
                Ok(lease)
            }
            _ => Err(failed(
                "The operator did not confirm this checkout and approval.",
            )),
        }
    }
}

impl Managed {
    pub(in crate::cloud) async fn check_cli(
        &self,
        locks: &Books,
        project: &str,
    ) -> Result<(), CommandError> {
        let folder = locks.folder.as_path();
        let mut claims = Claims::open(self, locks)?;
        if let Some(claim) = claims.get(folder) {
            if claim.resolve(self).await?.is_some() {
                return Err(failed(
                    "A managed VM or unresolved launch owns this checkout. Review its managed inventory.",
                ));
            }
            return claims.release(folder);
        }
        // Older installations predate the local admission journal. Their
        // opaque checkout IDs are reproducible only with the original namespace.
        if self
            .dir
            .join("installation")
            .try_exists()
            .map_err(|_| failed("Cannot check managed installation identity."))?
            && !self
                .dir
                .join("quota-tracked")
                .try_exists()
                .map_err(|_| failed("Cannot check managed admission version."))?
        {
            let checkout = self.checkout_id(project, folder).await?;
            match self.call(&Request::List).await? {
                Reply::Inventory { leases }
                    if leases.len() <= 4
                        && leases
                            .iter()
                            .all(|l| valid_id(&l.checkout_id, 32) && valid_id(&l.lease_id, 16)) =>
                {
                    if leases.iter().any(|l| l.checkout_id == checkout) {
                        return Err(failed(
                            "An earlier managed lease owns this checkout. Review its managed inventory.",
                        ));
                    }
                }
                _ => return Err(failed("Cannot verify earlier managed reservations.")),
            }
        }
        Ok(())
    }
}

pub(super) async fn create(
    managed: &Managed,
    clis: &Clis,
    folder: &Path,
    checkout: &str,
    ttl: u8,
) -> Result<ManagedLease, CommandError> {
    let dirs = Directories::new(
        managed
            .dir
            .parent()
            .ok_or_else(|| failed("Invalid managed settings directory."))?,
    );
    let mut books = dirs.lock(folder)?;
    let at = now()?;
    let native_time = u32::try_from(at).map_err(|_| failed("Invalid reservation time."))?;
    books
        .ec2
        .check_other_provider(clis, folder, native_time)
        .await?;
    books
        .azure
        .check_other_provider(clis, folder, native_time)
        .await?;
    let mut claims = Claims::open(managed, &books)?;
    let endpoint = managed.endpoint()?;
    let credential = managed.credential(&endpoint).await?;
    let route = route_id(&endpoint, credential.as_slice());
    let mut claim = Claim {
        folder: folder.to_owned(),
        route,
        checkout: checkout.to_owned(),
        approval: format!("{:032x}", rand::random::<u128>()),
        approved_at: at,
        ttl,
        lease: None,
    };
    if let Some(prior) = claims.get(folder) {
        if prior.route != claim.route {
            return Err(failed(
                "Restore the endpoint and account for this checkout's outstanding managed reservation.",
            ));
        }
        if let Some(l) = prior.resolve(managed).await? {
            if prior.checkout != checkout
                || prior.ttl != ttl
                || prior.lease.as_ref().is_some_and(|id| id != &l.lease_id)
            {
                return Err(failed("A different managed lease owns this checkout."));
            }
            match l.status {
                tauminus_cloud::managed::ManagedStatus::Active => {
                    let view = ManagedLease::try_from(l)?;
                    claims.replace(Claim {
                        lease: Some(view.lease_id.clone()),
                        ..prior
                    })?;
                    return Ok(view);
                }
                tauminus_cloud::managed::ManagedStatus::Pending => claim.lease = Some(l.lease_id),
                _ => {
                    return Err(failed(
                        "The prior managed lease is terminating or could not be verified.",
                    ));
                }
            }
        }
    }
    // Durability precedes the only request which can allocate. A broken
    // connection leaves the original approval available for fenced recovery.
    claims.replace(claim.clone())?;
    let req = Request::Create {
        checkout_id: claim.checkout.clone(),
        ttl_hours: claim.ttl,
        approval_id: claim.approval.clone(),
        approved_at: claim.approved_at,
    };
    match managed.call_bound(&req, Some(&claim.route)).await? {
        Reply::Lease { lease }
            if lease.checkout_id == checkout
                && claim.lease.as_ref().is_none_or(|id| id == &lease.lease_id) =>
        {
            let view = ManagedLease::try_from(lease)?;
            claim.lease = Some(view.lease_id.clone());
            claims.replace(claim)?;
            Ok(view)
        }
        _ => Err(failed("The operator returned a different managed lease.")),
    }
}
