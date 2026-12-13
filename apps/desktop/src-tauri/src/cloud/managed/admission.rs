// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Local admission for managed launches. Every access takes the same two
//! process locks as EC2 and Azure. The operator owns the authoritative lease.
use super::{
    CommandError, Endpoint, Lease, Managed, ManagedLease, Reply, Request, failed, hex_id, now,
    valid_id,
};
use crate::cloud::{
    machines::{Checkout, DirectoryId},
    quota::{Books, Directories},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Read as _, Write as _},
    path::{Path, PathBuf},
};
use tauminus_cloud::Clis;

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Claim {
    folder: PathBuf,
    #[serde(default)]
    directory: Option<DirectoryId>,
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

    fn replace(&mut self, claim: Claim, previous: Option<&str>) -> Result<(), CommandError> {
        self.rows
            .retain(|r| r.approval != claim.approval && Some(r.approval.as_str()) != previous);
        self.rows.push(claim);
        self.save()
    }
    fn release(&mut self, approval: &str) -> Result<(), CommandError> {
        self.rows.retain(|r| r.approval != approval);
        self.save()
    }

    async fn occupying(
        &mut self,
        managed: &Managed,
        endpoint: Option<&Endpoint>,
        directory: Option<&DirectoryId>,
        checkout: Option<&str>,
    ) -> Result<Option<(Claim, Lease)>, CommandError> {
        // A path-only row may have moved even if its old pathname still exists.
        // Only two known, different directory IDs establish a different checkout.
        let candidates: Vec<_> = self
            .rows
            .iter()
            .filter(|r| DirectoryId::may_match(r.directory.as_ref(), directory))
            .cloned()
            .collect();
        let mut occupying = None;
        for mut row in candidates {
            let owner = row.owner(endpoint)?;
            if let Some(lease) = row.resolve(managed, &owner).await? {
                if row.directory.is_none()
                    && checkout == Some(row.checkout.as_str())
                    && directory.is_some()
                {
                    row.directory = directory.cloned();
                    self.replace(row.clone(), None)?;
                }
                if occupying.is_some() {
                    return Err(failed(
                        "Multiple outstanding managed reservations may own this checkout. Review their original operators.",
                    ));
                }
                occupying = Some((row, lease));
            } else {
                self.release(&row.approval)?;
            }
        }
        Ok(occupying)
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct HistoricalOperator {
    endpoint: String,
    operator_id: String,
}

impl HistoricalOperator {
    fn owner(self) -> Result<(Endpoint, String), CommandError> {
        if !valid_id(&self.operator_id, 16) {
            return Err(failed("Invalid historical operator ledger ID."));
        }
        Ok((Managed::parse_endpoint(&self.endpoint)?, self.operator_id))
    }
}

fn valid_inventory(leases: &[Lease]) -> bool {
    leases.len() <= 4
        && leases
            .iter()
            .all(|l| valid_id(&l.checkout_id, 32) && valid_id(&l.lease_id, 16))
}

impl Managed {
    pub(super) fn remember_selected_owner(&self) -> Result<(), CommandError> {
        let Ok(previous) = self.endpoint() else {
            return Ok(());
        };
        let route = route_id(&previous);
        let needs_url = |c: &Claim| c.endpoint.is_none() && c.route == route;
        let snapshot: Vec<Claim> = read_rows(&self.dir.join("admission.json"))?;
        if snapshot.iter().any(needs_url) {
            let locks = self.directories()?.lock()?;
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

    pub(super) async fn previous_leases(
        &self,
    ) -> Result<super::ManagedStartupInventory, CommandError> {
        let mut summary = super::ManagedStartupInventory::default();
        let selected = if let Ok(endpoint) = self.settings().and_then(|s| {
            s.endpoint
                .map(|base| Self::parse_endpoint(&base))
                .transpose()
        }) {
            endpoint
        } else {
            summary.selected_incomplete = true;
            None
        };
        let selected_route = selected.as_ref().map(route_id);
        let claims =
            read_rows::<Vec<Claim>>(&self.dir.join("admission.json")).unwrap_or_else(|_| {
                summary.incomplete = true;
                Vec::new()
            });
        let mut owners = self.known_owners(selected.as_ref(), &claims, &mut summary);

        let selected_id = if let Some(endpoint) = selected {
            if let Ok(id) = self.operator_id(&endpoint).await {
                owners.insert(0, (endpoint, id.clone()));
                Some(id)
            } else {
                summary.selected_incomplete = true;
                None
            }
        } else {
            None
        };
        let mut visited = BTreeSet::new();
        let mut current = BTreeSet::new();
        let mut historical = BTreeSet::new();
        let mut settled = BTreeMap::new();
        for (owner, id) in owners {
            let route = route_id(&owner);
            if !visited.insert((route.clone(), id.clone())) {
                continue;
            }
            let is_selected = Some(&route) == selected_route.as_ref();
            if is_selected && Some(&id) != selected_id.as_ref() {
                summary.incomplete = true;
                continue;
            }
            let Some(leases) = self.operator_inventory(&owner, &id).await else {
                if is_selected {
                    summary.selected_incomplete = true;
                } else {
                    summary.incomplete = true;
                }
                continue;
            };
            let observed = if is_selected {
                &mut current
            } else {
                &mut historical
            };
            observed.extend(leases.iter().map(|l| (id.clone(), l.lease_id.clone())));
            if leases
                .iter()
                .any(|l| l.status == tauminus_cloud::managed::ManagedStatus::Unverified)
            {
                continue;
            }
            let unlisted = claims.iter().filter(|c| {
                c.route == route
                    && c.operator_id == id
                    && !leases.iter().any(|l| {
                        Some(&l.lease_id) == c.lease.as_ref() || l.checkout_id == c.checkout
                    })
            });
            for claim in unlisted {
                match self.settled_receipt(&owner, claim).await {
                    Ok(true) => {
                        settled.insert(claim.approval.clone(), claim);
                    }
                    Ok(false) => {}
                    Err(_) => summary.incomplete = true,
                }
            }
        }
        summary.selected_count =
            u32::try_from(current.len()).map_err(|_| failed("Too many selected leases."))?;
        summary.count = u32::try_from(historical.difference(&current).count())
            .map_err(|_| failed("Too many historical leases."))?;
        if !settled.is_empty() && self.retire_unchanged(&settled).is_err() {
            summary.incomplete = true;
        }
        Ok(summary)
    }

    /// Returns the operator's lease inventory, or `None` when the reply is
    /// missing, for another operator, or invalid.
    async fn operator_inventory(&self, owner: &Endpoint, id: &str) -> Option<Vec<Lease>> {
        let reply = self
            .call_at(
                owner,
                &Request::OperatorInventory {
                    operator_id: id.to_owned(),
                },
            )
            .await;
        match reply {
            Ok(Reply::OperatorInventory {
                operator_id,
                leases,
            }) if operator_id == id && valid_inventory(&leases) => Some(leases),
            _ => None,
        }
    }

    /// Lists the operators recorded in admission claims and historical
    /// operator files, marking the summary incomplete for unreadable rows.
    fn known_owners(
        &self,
        selected: Option<&Endpoint>,
        claims: &[Claim],
        summary: &mut super::ManagedStartupInventory,
    ) -> Vec<(Endpoint, String)> {
        let mut owners = Vec::new();
        for claim in claims {
            match claim.owner(selected) {
                Ok(owner) if valid_id(&claim.operator_id, 16) => {
                    owners.push((owner, claim.operator_id.clone()));
                }
                _ => summary.incomplete = true,
            }
        }
        match self.historical_operators() {
            Ok(origins) => {
                for origin in origins {
                    match origin.owner() {
                        Ok(owner) => owners.push(owner),
                        Err(_) => summary.incomplete = true,
                    }
                }
            }
            Err(_) => summary.incomplete = true,
        }
        owners
    }

    async fn settled_receipt(&self, owner: &Endpoint, claim: &Claim) -> Result<bool, CommandError> {
        let receipt = tauminus_cloud::managed::ApprovalReceipt {
            approval_id: claim.approval.clone(),
            approved_at: claim.approved_at,
            checkout_id: claim.checkout.clone(),
            lease_id: claim.lease.clone(),
        };
        let reply = self
            .call_at(
                owner,
                &Request::InspectApproval {
                    operator_id: claim.operator_id.clone(),
                    receipt: receipt.clone(),
                },
            )
            .await?;
        match reply {
            Reply::ApprovalStatus {
                operator_id,
                receipt: echoed,
                settled,
            } if operator_id == claim.operator_id && echoed == receipt => Ok(settled),
            _ => Err(failed(
                "The original operator did not verify the approval receipt.",
            )),
        }
    }

    fn retire_unchanged(&self, settled: &BTreeMap<String, &Claim>) -> Result<(), CommandError> {
        let locks = self.directories()?.lock()?;
        let mut claims = Claims::open(self, &locks)?;
        let before = claims.rows.len();
        claims
            .rows
            .retain(|row| settled.get(&row.approval).copied() != Some(row));
        if claims.rows.len() != before {
            claims.save()?;
        }
        Ok(())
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

    fn historical_operators(&self) -> Result<Vec<HistoricalOperator>, CommandError> {
        let path = self.dir.join("legacy-operators.json");
        let file = match fs::File::open(path) {
            Ok(file) => file,
            Err(error)
                if error.kind() == std::io::ErrorKind::NotFound
                    && !self.requires_migration()? =>
            {
                return Ok(Vec::new());
            }
            Err(_) => {
                return Err(failed(
                    "Reconcile this installation's historical managed operators in legacy-operators.json before launching a VM.",
                ));
            }
        };
        let mut bytes = Vec::new();
        file.take(16385)
            .read_to_end(&mut bytes)
            .map_err(|_| failed("Cannot read the historical operator list."))?;
        let origins: Vec<HistoricalOperator> =
            serde_json::from_slice(&bytes).map_err(|_| failed("Invalid legacy-operators.json."))?;
        if bytes.len() > 16384 || origins.is_empty() || origins.len() > 32 {
            return Err(failed(
                "Supply the original managed operators for this installation.",
            ));
        }
        Ok(origins)
    }

    async fn legacy_inventory(
        &self,
        endpoint: &Endpoint,
        expected: &str,
    ) -> Result<Vec<Lease>, CommandError> {
        let reply = self
            .call_at(
                endpoint,
                &Request::ReconcileLegacyInventory {
                    operator_id: expected.to_owned(),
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
        if operator_id != expected || !valid_inventory(&leases) {
            return Err(failed("Invalid historical operator inventory."));
        }

        Ok(leases)
    }

    async fn legacy_admission(
        &self,
        claims: &Claims,
        directory: Option<&DirectoryId>,
        checkout: &str,
        target: Option<(&str, &str)>,
    ) -> Result<Option<String>, CommandError> {
        #[derive(Deserialize, Serialize, PartialEq)]
        #[serde(untagged)]
        enum HistoricalFolder {
            Identified(DirectoryId),
            PathOnly(PathBuf),
        }
        if !self.requires_migration()? {
            return Ok(None);
        }
        let mut selected = None;
        for origin in self.historical_operators()? {
            let (endpoint, operator_id) = origin.owner()?;
            let route = route_id(&endpoint);
            let leases = self.legacy_inventory(&endpoint, &operator_id).await?;

            // Only a locally reproduced hash can associate an old lease with a
            // folder. Retain proven associations while those leases are outstanding.
            let path = self.dir.join(format!("legacy-folders-{operator_id}.json"));
            let known: BTreeMap<String, HistoricalFolder> = read_rows(&path)?;
            let mut live = BTreeMap::new();
            for l in &leases {
                let from_claim = claims
                    .rows
                    .iter()
                    .find(|c| {
                        c.route == route
                            && c.operator_id == operator_id
                            && c.checkout == l.checkout_id
                    })
                    .and_then(|c| c.directory.as_ref());
                let from_prior = match known.get(&l.checkout_id) {
                    Some(HistoricalFolder::Identified(id)) => Some(id),
                    _ => None,
                };
                let from_current = (l.checkout_id == checkout).then_some(directory).flatten();
                if let Some(owner) = from_current.or(from_claim).or(from_prior) {
                    live.insert(
                        l.checkout_id.clone(),
                        HistoricalFolder::Identified(owner.clone()),
                    );
                }
            }
            if live != known {
                save_rows(&path, &live)?;
            }
            for l in leases {
                match (live.get(&l.checkout_id), directory) {
                    (Some(HistoricalFolder::Identified(old)), Some(current)) if old != current => {}
                    _ if l.checkout_id == checkout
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
        current: &Checkout,
    ) -> Result<(), CommandError> {
        let mut claims = Claims::open(self, locks)?;
        let migration = self.requires_migration()?;
        if claims.rows.is_empty() && !migration {
            return Ok(());
        }
        let directory = current.persistent_directory();
        let checkout = if migration || claims.rows.iter().any(|row| row.directory.is_none()) {
            Some(self.approved_checkout_id(project, current).await?)
        } else {
            None
        };
        if claims
            .occupying(
                self,
                self.endpoint().ok().as_ref(),
                directory.as_ref(),
                checkout.as_deref(),
            )
            .await?
            .is_some()
        {
            return Err(failed(
                "A managed VM or unresolved launch owns this checkout. Review its managed inventory.",
            ));
        }
        if migration && let Some(checkout) = checkout {
            self.legacy_admission(&claims, directory.as_ref(), &checkout, None)
                .await?;
        }
        Ok(())
    }
}

/// The approved checkout and operator a managed launch targets.
pub(super) struct Launch<'a> {
    pub(super) endpoint: &'a Endpoint,
    pub(super) operator_id: String,
    pub(super) current: &'a Checkout,
    pub(super) checkout: &'a str,
    pub(super) ttl: u8,
}

pub(super) async fn create(
    managed: &Managed,
    clis: &Clis,
    Launch {
        endpoint,
        operator_id,
        current,
        checkout,
        ttl,
    }: Launch<'_>,
    revalidate: impl Future<Output = Result<(), CommandError>>,
) -> Result<ManagedLease, CommandError> {
    let folder = current.folder.as_path();
    let directory = current.persistent_directory();
    let dirs = managed.directories()?;
    let mut books = dirs.lock()?;
    let at = now()?;
    let native_time = u32::try_from(at).map_err(|_| failed("Invalid reservation time."))?;
    books
        .cli
        .check_other_provider(clis, directory.as_ref(), native_time)
        .await?;
    books
        .azure
        .check_other_provider(clis, directory.as_ref(), native_time)
        .await?;
    let mut claims = Claims::open(managed, &books)?;
    let route = route_id(endpoint);
    let legacy = managed
        .legacy_admission(
            &claims,
            directory.as_ref(),
            checkout,
            Some((&route, &operator_id)),
        )
        .await?;
    let mut claim = Claim {
        folder: folder.to_owned(),
        directory,
        route,
        endpoint: Some(endpoint.base().to_owned()),
        operator_id,
        checkout: checkout.to_owned(),
        approval: format!("{:032x}", rand::random::<u128>()),
        approved_at: at,
        ttl,
        lease: legacy,
    };
    let mut previous_approval = None;
    if let Some((prior, l)) = claims
        .occupying(
            managed,
            Some(endpoint),
            claim.directory.as_ref(),
            Some(checkout),
        )
        .await?
    {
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
                claims.replace(
                    Claim {
                        lease: Some(view.lease_id.clone()),
                        ..prior
                    },
                    None,
                )?;
                return Ok(view);
            }
            tauminus_cloud::managed::ManagedStatus::Pending => {
                claim.lease = Some(l.lease_id);
                previous_approval = Some(prior.approval);
            }
            _ => {
                return Err(failed(
                    "The prior managed lease is terminating or could not be verified.",
                ));
            }
        }
    }
    // Durability precedes the only request which can allocate. A broken
    // connection leaves the original approval available for fenced recovery.
    revalidate.await?;
    claims.replace(claim.clone(), previous_approval.as_deref())?;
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
            claims.replace(claim, None)?;
            Ok(view)
        }
        _ => Err(failed("The operator returned a different managed lease.")),
    }
}
