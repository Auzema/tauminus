// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Local admission for managed launches. Every access takes the same two
//! process locks as EC2 and Azure. The operator owns the authoritative lease.
use super::{
    CommandError, Endpoint, Lease, Managed, ManagedLease, Reply, Request, failed, hex_id, now,
    valid_id,
};
use crate::cloud::quota::{Books, Directories};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    collections::BTreeMap,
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
    #[serde(default)]
    endpoint: Option<String>,
    operator_id: String,
    checkout: String,
    approval: String,
    approved_at: u64,
    ttl: u8,
    lease: Option<String>,
}

// The URL selects the credential. The authenticated operator's durable ledger
// identity, included in every admission request, survives token rotation.
pub(super) fn route_id(endpoint: &Endpoint) -> String {
    hex_id(&Sha256::digest(endpoint.as_str().as_bytes()))
}

struct Claims {
    file: PathBuf,
    rows: Vec<Claim>,
}
impl Claims {
    fn open(managed: &Managed, _locks: &Books) -> Result<Self, CommandError> {
        let file = managed.dir.join("admission.json");
        let rows = read_rows(&file)?;
        Ok(Self { file, rows })
    }

    fn save(&self) -> Result<(), CommandError> {
        save_rows(&self.file, &self.rows)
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

fn read_rows<T: serde::de::DeserializeOwned + Default>(file: &Path) -> Result<T, CommandError> {
    let input = match fs::File::open(file) {
        Ok(input) => input,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(T::default()),
        Err(_) => return Err(failed("Cannot open managed checkout reservations.")),
    };
    let mut bytes = Vec::new();
    input
        .take(1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| failed("Could not read managed reservations."))?;
    if bytes.len() > 1024 * 1024 {
        return Err(failed("Managed reservations exceed their size limit."));
    }
    serde_json::from_slice(&bytes).map_err(|_| failed("Invalid managed reservation file."))
}

fn save_rows(file: &Path, rows: &impl Serialize) -> Result<(), CommandError> {
    let dir = file
        .parent()
        .ok_or_else(|| failed("Invalid managed reservation directory."))?;
    let bytes =
        serde_json::to_vec(rows).map_err(|_| failed("Cannot encode managed reservations."))?;
    if bytes.len() > 1024 * 1024 {
        return Err(failed("Managed reservations exceed their size limit."));
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|_| failed("Cannot stage managed reservations."))?;
    tmp.write_all(&bytes)
        .and_then(|()| tmp.as_file().sync_all())
        .map_err(|_| failed("Cannot save managed reservations."))?;
    tmp.persist(file)
        .map_err(|_| failed("Cannot publish managed reservations."))?;
    tauminus_pty::transfer_recovery::sync_directory(dir)
        .map_err(|_| failed("Cannot sync managed reservations."))
}

impl Claim {
    fn owner(&self, selected: Option<&Endpoint>) -> Result<Endpoint, CommandError> {
        let base = self
            .endpoint
            .as_deref()
            .or_else(|| selected.map(Endpoint::base));
        if let Some(base) = base {
            let owner = Managed::parse_endpoint(base)?;
            if route_id(&owner) == self.route {
                return Ok(owner);
            }
        }
        Err(failed(
            "Restore this checkout's original managed endpoint and credential in Settings to reconcile its outstanding reservation.",
        ))
    }

    async fn resolve(
        &self,
        managed: &Managed,
        endpoint: &Endpoint,
    ) -> Result<Option<Lease>, CommandError> {
        let req = Request::ReconcileApproval {
            operator_id: self.operator_id.clone(),
            checkout_id: self.checkout.clone(),
            approval_id: self.approval.clone(),
            approved_at: self.approved_at,
        };
        if self.route != route_id(endpoint) {
            return Err(failed(
                "Use the managed endpoint and account that own this checkout.",
            ));
        }
        let reply = managed.call_at(endpoint, &req).await?;
        match reply {
            Reply::Admission {
                operator_id,
                checkout_id,
                approval_id,
                lease,
            } if operator_id == self.operator_id
                && checkout_id == self.checkout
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
    pub(super) fn remember_selected_owner(&self) -> Result<(), CommandError> {
        let Ok(previous) = self.endpoint() else {
            return Ok(());
        };
        let route = route_id(&previous);
        let needs_url = |c: &Claim| c.endpoint.is_none() && c.route == route;
        let snapshot: Vec<Claim> = read_rows(&self.dir.join("admission.json"))?;
        if let Some(old) = snapshot.iter().find(|c| needs_url(c)) {
            let locks = self.directories()?.lock(&old.folder)?;
            let mut claims = Claims::open(self, &locks)?;
            for c in claims.rows.iter_mut().filter(|c| needs_url(c)) {
                c.endpoint = Some(previous.base().to_owned());
            }
            claims.save()?;
        }
        Ok(())
    }

    fn directories(&self) -> Result<Directories, CommandError> {
        Ok(Directories::new(self.dir.parent().ok_or_else(|| {
            failed("Invalid managed settings directory.")
        })?))
    }

    pub(super) async fn previous_leases(&self) -> Result<u32, CommandError> {
        let snapshot: Vec<Claim> = read_rows(&self.dir.join("admission.json"))?;
        if snapshot.is_empty() {
            return Ok(0);
        }
        let selected = self
            .settings()?
            .endpoint
            .map(|base| Self::parse_endpoint(&base))
            .transpose()?;
        let route = selected.as_ref().map(route_id);
        if let Some(endpoint) = &selected
            && snapshot
                .iter()
                .any(|claim| Some(&claim.route) == route.as_ref())
        {
            let ledger = self.operator_id(endpoint).await?;
            if snapshot
                .iter()
                .any(|claim| Some(&claim.route) == route.as_ref() && claim.operator_id != ledger)
            {
                return Err(failed(
                    "Restore the original managed account at this endpoint to verify its outstanding reservations.",
                ));
            }
        }
        let mut count = 0;
        for prior in snapshot {
            if Some(&prior.route) == route.as_ref() {
                continue;
            }
            // Fencing an approval must serialize with dispatch. Re-read the row
            // under the same locks before releasing it on its owner's reply.
            let locks = self.directories()?.lock(&prior.folder)?;
            let mut claims = Claims::open(self, &locks)?;
            let Some(claim) = claims.get(&prior.folder) else {
                continue;
            };
            if Some(&claim.route) == route.as_ref() {
                continue;
            }
            let owner = claim.owner(selected.as_ref())?;
            if claim.resolve(self, &owner).await?.is_some() {
                count += 1;
            } else {
                claims.release(&claim.folder)?;
            }
        }
        Ok(count)
    }

    pub(super) async fn operator_id(&self, endpoint: &Endpoint) -> Result<String, CommandError> {
        match self.call_at(endpoint, &Request::Identity).await? {
            Reply::Identity { operator_id } if valid_id(&operator_id, 16) => Ok(operator_id),
            _ => Err(failed(
                "The managed operator did not identify its account ledger.",
            )),
        }
    }

    fn requires_migration(&self) -> Result<bool, CommandError> {
        Ok(self
            .dir
            .join("installation")
            .try_exists()
            .map_err(|_| failed("Cannot read managed installation identity."))?
            && !self
                .dir
                .join("quota-tracked")
                .try_exists()
                .map_err(|_| failed("Cannot read managed admission version."))?)
    }

    async fn legacy_admission(
        &self,
        claims: &Claims,
        folder: &Path,
        checkout: &str,
        target: Option<(&str, &str)>,
    ) -> Result<Option<String>, CommandError> {
        if !self.requires_migration()? {
            return Ok(None);
        }
        // The old desktop saved no operator outside its optional SSH pins.
        // An empty response from today's endpoint cannot establish past ownership.
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase", deny_unknown_fields)]
        struct Origin {
            endpoint: String,
            operator_id: String,
        }
        let path = self.dir.join("legacy-operators.json");
        let mut bytes = Vec::new();
        fs::File::open(path).and_then(|f|f.take(16385).read_to_end(&mut bytes)).map_err(|_|failed("Reconcile this installation's historical managed operators in legacy-operators.json before launching a VM."))?;
        let origins: Vec<Origin> =
            serde_json::from_slice(&bytes).map_err(|_| failed("Invalid legacy-operators.json."))?;
        if bytes.len() > 16384 || origins.is_empty() || origins.len() > 32 {
            return Err(failed(
                "Supply the original managed operators for this installation.",
            ));
        }
        let mut selected = None;
        for origin in origins {
            if !valid_id(&origin.operator_id, 16) {
                return Err(failed("Invalid historical operator ledger ID."));
            }
            let endpoint = Self::parse_endpoint(&origin.endpoint)?;
            let route = route_id(&endpoint);
            let reply = self
                .call_at(
                    &endpoint,
                    &Request::ReconcileLegacyInventory {
                        operator_id: origin.operator_id.clone(),
                    },
                )
                .await?;
            let Reply::LegacyInventory {
                operator_id,
                leases,
            } = reply
            else {
                return Err(failed(
                    "The original operator did not reconcile its inventory.",
                ));
            };
            if operator_id != origin.operator_id
                || leases.len() > 4
                || leases
                    .iter()
                    .any(|l| !valid_id(&l.checkout_id, 32) || !valid_id(&l.lease_id, 16))
            {
                return Err(failed("Invalid historical operator inventory."));
            }

            // Only a locally reproduced hash can associate an old lease with a
            // folder. Retain proven associations while those leases are outstanding.
            let path = self.dir.join(format!("legacy-folders-{operator_id}.json"));
            let known: BTreeMap<String, PathBuf> = read_rows(&path)?;
            let mut live = BTreeMap::new();
            for l in &leases {
                let owner = if l.checkout_id == checkout {
                    Some(folder)
                } else if let Some(claim) = claims.rows.iter().find(|c| {
                    c.route == route && c.operator_id == operator_id && c.checkout == l.checkout_id
                }) {
                    Some(claim.folder.as_path())
                } else {
                    known.get(&l.checkout_id).map(PathBuf::as_path)
                };
                if let Some(owner) = owner {
                    live.insert(l.checkout_id.clone(), owner.to_owned());
                }
            }
            if live != known {
                save_rows(&path, &live)?;
            }
            for l in leases {
                match live.get(&l.checkout_id) {
                    Some(owner) if owner != folder => continue,
                    Some(_)
                        if l.checkout_id == checkout
                            && target == Some((route.as_str(), operator_id.as_str())) =>
                    {
                        selected = Some(l.lease_id);
                    }
                    _ => {
                        return Err(failed(
                            "An outstanding historical managed lease may own this checkout. Review and clean up the lease at its original operator, then retry.",
                        ));
                    }
                }
            }
        }
        Ok(selected)
    }
    pub(in crate::cloud) async fn check_cli(
        &self,
        locks: &Books,
        project: &str,
    ) -> Result<(), CommandError> {
        let folder = locks.folder.as_path();
        let mut claims = Claims::open(self, locks)?;
        if let Some(claim) = claims.get(folder) {
            let owner = claim.owner(self.endpoint().ok().as_ref())?;
            if claim.resolve(self, &owner).await?.is_some() {
                return Err(failed(
                    "A managed VM or unresolved launch owns this checkout. Review its managed inventory.",
                ));
            }
            claims.release(folder)?;
        }
        if self.requires_migration()? {
            let checkout = self.checkout_id(project, folder).await?;
            self.legacy_admission(&claims, folder, &checkout, None)
                .await?;
        }
        Ok(())
    }
}

pub(super) async fn create(
    managed: &Managed,
    clis: &Clis,
    endpoint: &Endpoint,
    operator_id: String,
    folder: &Path,
    checkout: &str,
    ttl: u8,
    revalidate: impl Future<Output = Result<(), CommandError>>,
) -> Result<ManagedLease, CommandError> {
    let dirs = managed.directories()?;
    let mut books = dirs.lock(folder)?;
    let at = now()?;
    let native_time = u32::try_from(at).map_err(|_| failed("Invalid reservation time."))?;
    books
        .cli
        .check_other_provider(clis, folder, native_time)
        .await?;
    books
        .azure
        .check_other_provider(clis, folder, native_time)
        .await?;
    let mut claims = Claims::open(managed, &books)?;
    let route = route_id(endpoint);
    let legacy = managed
        .legacy_admission(&claims, folder, checkout, Some((&route, &operator_id)))
        .await?;
    let mut claim = Claim {
        folder: folder.to_owned(),
        route,
        endpoint: Some(endpoint.base().to_owned()),
        operator_id,
        checkout: checkout.to_owned(),
        approval: format!("{:032x}", rand::random::<u128>()),
        approved_at: at,
        ttl,
        lease: legacy,
    };
    if let Some(prior) = claims.get(folder) {
        let owner = prior.owner(Some(endpoint))?;
        if let Some(l) = prior.resolve(managed, &owner).await? {
            if prior.route != claim.route
                || prior.operator_id != claim.operator_id
                || prior.checkout != checkout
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
    revalidate.await?;
    claims.replace(claim.clone())?;
    let req = Request::Create {
        operator_id: Some(claim.operator_id.clone()),
        checkout_id: claim.checkout.clone(),
        ttl_hours: claim.ttl,
        approval_id: claim.approval.clone(),
        approved_at: claim.approved_at,
    };
    match managed.call_at(endpoint, &req).await? {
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
