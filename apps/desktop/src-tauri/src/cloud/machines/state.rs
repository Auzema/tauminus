// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauminus_cloud::machines::LaunchState;

use super::{
    CloudMachineAsk, CloudMachineScope, CloudMachineSettings, CloudMachineView, CommandError,
    DirectoryId, ErrorCode, Launch, Receipt, failed,
};

const LIMIT: usize = 4;
const MAX_SCOPES: usize = 32;
const MAX_LEDGER_BYTES: usize = 512 * 1024;
// EC2 can temporarily omit a recent RunInstances receipt. Give the last
// permitted retry ten minutes beyond its expiry to become visible.
const ABSENCE_GRACE_SECS: u32 = 600;

#[derive(Clone, Copy)]
pub(super) enum ReceiptSource {
    Create,
    Inventory,
    ManualDropletCleanup,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Reservation {
    ask: CloudMachineAsk,
    folder: PathBuf,
    #[serde(default)]
    directory: Option<DirectoryId>,
    token: String,
    expiry: u32,
    #[serde(default)]
    instance_id: Option<String>,
    #[serde(default)]
    create_confirmed: bool,
    // The user verified this ID against their team records for manual deletion.
    // It can establish absence, but never authorizes SSH or unattended deletion.
    #[serde(default)]
    manual_droplet_cleanup: bool,
    // A legacy GCE create_confirmed receipt came from a lookup by reusable name.
    #[serde(default)]
    gce_insert_confirmed: bool,
    #[serde(default)]
    observed_at: u32,
}

impl Reservation {
    fn probe_id(&self) -> Option<&str> {
        if matches!(self.ask.scope, CloudMachineScope::DigitalOcean(_))
            && !(self.create_confirmed || self.manual_droplet_cleanup)
        {
            return None;
        }
        self.instance_id.as_deref()
    }

    fn matches(&self, m: &Receipt) -> bool {
        self.ask.scope.same_location(&m.scope)
            && self.ask.tag() == m.worktree
            && u64::from(self.expiry) == m.expires_at
            && self
                .instance_id
                .as_ref()
                .is_none_or(|id| id == &m.instance_id)
            && match &self.ask.settings {
                CloudMachineSettings::DigitalOcean { .. } => {
                    matches!(m.scope, CloudMachineScope::DigitalOcean(_))
                }
                CloudMachineSettings::Ec2 { .. } => matches!(m.scope, CloudMachineScope::Ec2(_)),
                CloudMachineSettings::Google {
                    machine_type,
                    subnet,
                } => m
                    .gce_settings
                    .as_ref()
                    .is_some_and(|s| &s.machine_type == machine_type && &s.subnet == subnet),
            }
    }

    fn can_release_absent(&self, now: u32) -> bool {
        (self.manual_droplet_cleanup
            && matches!(self.ask.scope, CloudMachineScope::DigitalOcean(_)))
            || now.saturating_sub(self.expiry.max(self.observed_at)) >= ABSENCE_GRACE_SECS
    }

    fn launch(&self) -> Launch {
        Launch {
            scope: self.ask.scope.clone(),
            settings: self.ask.settings.clone(),
            worktree: self.ask.tag(),
            client_token: self.token.clone(),
            expires_at: u64::from(self.expiry),
        }
    }
}

#[derive(Default, Deserialize, Serialize)]
struct Ledger {
    scopes: Vec<CloudMachineScope>,
    reservations: Vec<Reservation>,
}

pub(in crate::cloud) struct Book {
    directory: PathBuf,
    ledger: Ledger,
    lock: File,
}

impl Drop for Book {
    fn drop(&mut self) {
        // A concurrently spawned CLI can still hold a copy of the descriptor before exec.
        let _ = self.lock.unlock();
    }
}

pub(super) fn private_dir(path: &Path) -> std::io::Result<()> {
    let mut dir = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        dir.mode(0o700);
    }
    dir.recursive(true).create(path)
}

impl Book {
    pub(in crate::cloud) fn open(dir: &Path) -> Result<Self, CommandError> {
        private_dir(dir).map_err(failed)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("machines.lock"))
            .map_err(failed)?;
        lock.try_lock()
            .map_err(|e| failed(format!("Cloud inventory is busy or unavailable: {e}")))?;
        let mut book = Self {
            directory: dir.to_owned(),
            ledger: Ledger::default(),
            lock,
        };
        match File::open(dir.join("reservations.json")) {
            Ok(file) => {
                let mut buf = Vec::new();
                file.take(MAX_LEDGER_BYTES as u64 + 1)
                    .read_to_end(&mut buf)
                    .map_err(failed)?;
                if buf.len() > MAX_LEDGER_BYTES {
                    return Err(failed("Machine ledger exceeds its limit"));
                }
                book.ledger = serde_json::from_slice(&buf).map_err(failed)?;
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(failed(err)),
        }
        Ok(book)
    }

    fn save(&self) -> Result<(), CommandError> {
        let bytes = serde_json::to_vec(&self.ledger).map_err(failed)?;
        if bytes.len() > MAX_LEDGER_BYTES {
            return Err(failed("Machine ledger exceeds its limit"));
        }
        let mut staged = tempfile::NamedTempFile::new_in(&self.directory).map_err(failed)?;
        staged.write_all(&bytes).map_err(failed)?;
        staged.as_file().sync_all().map_err(failed)?;
        staged
            .persist(self.directory.join("reservations.json"))
            .map_err(failed)?;
        tauminus_pty::transfer_recovery::sync_directory(&self.directory).map_err(failed)
    }

    fn recorded_droplets(&self) -> impl Iterator<Item = (&Reservation, Receipt)> {
        self.ledger.reservations.iter().filter_map(|r| {
            if !(r.create_confirmed || r.manual_droplet_cleanup)
                || !matches!(r.ask.scope, CloudMachineScope::DigitalOcean(_))
            {
                return None;
            }
            Some((
                r,
                Receipt {
                    scope: r.ask.scope.clone(),
                    instance_id: r.instance_id.clone()?,
                    worktree: r.ask.tag(),
                    client_token: r.token.clone(),
                    expires_at: u64::from(r.expiry),
                    address: None,
                    gce_settings: None,
                },
            ))
        })
    }

    pub(super) fn expired_droplets(&self, time: u32) -> Vec<Receipt> {
        self.recorded_droplets()
            .filter(|(r, _)| r.create_confirmed && r.expiry <= time)
            .map(|(_, receipt)| receipt)
            .collect()
    }

    pub(super) fn manual_droplet_cleanups(&self, time: u32) -> Vec<Receipt> {
        self.recorded_droplets()
            .filter(|(r, _)| r.manual_droplet_cleanup && !(r.create_confirmed && r.expiry <= time))
            .map(|(_, receipt)| receipt)
            .collect()
    }

    pub(super) fn local_droplets(
        &self,
        scope: &CloudMachineScope,
    ) -> Result<Vec<CloudMachineView>, CommandError> {
        self.recorded_droplets()
            .filter(|(r, _)| &r.ask.scope == scope)
            .map(|(r, receipt)| {
                let mut view = self.view(&receipt)?;
                view.local_receipt_only = true;
                view.cleanup_reason = Some(if r.manual_droplet_cleanup {
                    "Deletion of this Droplet was approved, but its absence is unconfirmed. Check the recorded ID in the approved team."
                } else {
                    "The local create receipt identifies this Droplet. Its ownership tags could not be verified. Check the original ID in the approved team."
                }.into());
                Ok(view)
            })
            .collect()
    }

    pub(super) fn scopes(&self) -> Vec<CloudMachineScope> {
        self.ledger.scopes.clone()
    }

    pub(super) fn original_id(&self, scope: &CloudMachineScope, token: &str) -> Option<&str> {
        self.ledger
            .reservations
            .iter()
            .find(|r| {
                r.token == token
                    && r.ask.scope.same_location(scope)
                    && match scope {
                        CloudMachineScope::Google(_) => r.gce_insert_confirmed,
                        CloudMachineScope::Ec2(_) | CloudMachineScope::DigitalOcean(_) => {
                            r.create_confirmed
                        }
                    }
            })?
            .instance_id
            .as_deref()
    }

    pub(super) fn view(&self, m: &Receipt) -> Result<CloudMachineView, CommandError> {
        let mut view = CloudMachineView::from_provider(m)?;
        if matches!(m.scope, CloudMachineScope::DigitalOcean(_)) {
            view.cleanup_reason = Some("The original Droplet creation receipt is unavailable on this desktop. Verify the team and Droplet ID before cleanup.".into());
        }
        if let Some(r) = self
            .ledger
            .reservations
            .iter()
            .find(|r| r.token == m.client_token)
        {
            if r.gce_insert_confirmed
                && matches!(m.scope, CloudMachineScope::Google(_))
                && r.ask.scope.same_location(&m.scope)
            {
                view.original_instance_id.clone_from(&r.instance_id);
            }
            if r.matches(m) {
                view.project_id = Some(r.ask.worktree.clone());
                view.checkout.clone_from(&r.ask.checkout);
                if matches!(m.scope, CloudMachineScope::DigitalOcean(_))
                    && r.create_confirmed
                    && r.instance_id.as_deref() == Some(m.instance_id.as_str())
                {
                    view.cleanup_reason = None;
                    view.original_instance_id.clone_from(&r.instance_id);
                }
            } else if matches!(m.scope, CloudMachineScope::DigitalOcean(_)) {
                view.cleanup_reason = Some("The Droplet ID or ownership tags differ from the local launch record. Check the original Droplet in the approved team.".into());
            } else if matches!(m.scope, CloudMachineScope::Google(_)) {
                let reason = if r
                    .instance_id
                    .as_ref()
                    .is_some_and(|id| id != &m.instance_id)
                {
                    "The name now identifies a different VM. Verify its ID against the launch records in Compute Engine."
                } else {
                    tauminus_cloud::gce::UNVERIFIED
                };
                view.cleanup_reason = Some(reason.into());
            }
        } else if matches!(m.scope, CloudMachineScope::Google(_)) && m.gce_settings.is_none() {
            view.cleanup_reason = Some(tauminus_cloud::gce::UNVERIFIED.into());
        }
        Ok(view)
    }

    pub(super) async fn forget<F>(
        &mut self,
        scope: &CloudMachineScope,
        now: u32,
        probe: impl Fn(CloudMachineScope, String, Option<String>) -> F + Send,
    ) -> Result<(), CommandError>
    where
        F: Future<Output = Result<LaunchState, String>> + Send,
    {
        // Quota includes every profile for this account and region. Incomplete
        // and active observations keep the saved scope and every pending token.
        for r in self
            .ledger
            .reservations
            .iter()
            .filter(|r| r.ask.scope.same_quota(scope))
        {
            let target = if scope.same_location(&r.ask.scope) {
                scope
            } else {
                &r.ask.scope
            };
            match probe(
                target.clone(),
                r.token.clone(),
                r.probe_id().map(str::to_owned),
            )
            .await
            .map_err(failed)?
            {
                LaunchState::Terminated => {}
                LaunchState::Absent if r.can_release_absent(now) => {}
                _ => {
                    return Err(failed(
                        "This cloud scope still has an active or unresolved launch.",
                    ));
                }
            }
        }
        self.ledger
            .reservations
            .retain(|r| !r.ask.scope.same_quota(scope));
        self.ledger.scopes.retain(|saved| saved != scope);
        self.save()
    }

    pub(super) async fn reconcile<F>(
        &mut self,
        ask: &CloudMachineAsk,
        folder: &Path,
        directory: Option<&DirectoryId>,
        rows: &[Receipt],
        now: u32,
        probe: impl Fn(CloudMachineScope, String, Option<String>) -> F + Send,
    ) -> Result<(), CommandError>
    where
        F: Future<Output = Result<LaunchState, String>> + Send,
    {
        let tag = ask.tag();
        let mut released = Vec::new();
        for r in &self.ledger.reservations {
            let same_scope = ask.scope.same_quota(&r.ask.scope);
            let same_worktree = r.ask.tag() == tag
                || r.folder == folder
                || DirectoryId::may_match(r.directory.as_ref(), directory);
            if !(same_scope || same_worktree)
                || (same_scope && rows.iter().any(|m| m.client_token == r.token))
            {
                continue;
            }
            // A changed ownership tag hides a live instance from the inventory.
            // Ask for its immutable EC2 client token before releasing the slot.
            let scope = if ask.scope.same_location(&r.ask.scope) {
                &ask.scope
            } else {
                &r.ask.scope
            };
            let state = probe(
                scope.clone(),
                r.token.clone(),
                r.probe_id().map(str::to_owned),
            )
            .await
            .map_err(failed)?;
            match state {
                LaunchState::Terminated => released.push(r.token.clone()),
                LaunchState::Absent if r.can_release_absent(now) => {
                    released.push(r.token.clone());
                }
                LaunchState::Active if same_worktree => {
                    return Err(failed(
                        "The provider still has this launch, but its owned instance is missing from inventory. Check its tags or retry after inventory updates.",
                    ));
                }
                LaunchState::Unresolved if same_worktree => {
                    return Err(failed(
                        "The original Droplet creation receipt is unavailable. Check the approved team before reusing this checkout.",
                    ));
                }
                LaunchState::Absent if same_worktree && r.instance_id.is_some() => {
                    return Err(failed(
                        "The provider previously acknowledged this instance. Its current state is unavailable. Refresh the inventory.",
                    ));
                }
                _ => {}
            }
        }
        if !released.is_empty() {
            self.ledger
                .reservations
                .retain(|r| !released.contains(&r.token));
            self.save()?;
        }
        Ok(())
    }

    /// A different provider must resolve each reservation in its original cloud scope.
    pub(in crate::cloud) async fn check_other_provider(
        &mut self,
        clis: &tauminus_cloud::Clis,
        directory: Option<&DirectoryId>,
        at: u32,
    ) -> Result<(), CommandError> {
        let mut released = Vec::new();
        for r in self
            .ledger
            .reservations
            .iter()
            .filter(|r| DirectoryId::may_match(r.directory.as_ref(), directory))
        {
            let observation = r
                .ask
                .scope
                .launch_state(clis, &r.token, r.probe_id())
                .await
                .map_err(failed)?;
            let settled = observation == LaunchState::Terminated
                || (observation == LaunchState::Absent && r.can_release_absent(at));
            if !settled {
                return Err(CommandError::new(
                    ErrorCode::LimitReached,
                    format!(
                        "A {} machine or unresolved launch already owns this checkout. Check its inventory.",
                        r.ask.scope.provider()
                    ),
                ));
            }
            released.push(r.token.clone());
        }
        if !released.is_empty() {
            self.ledger
                .reservations
                .retain(|r| !released.contains(&r.token));
            self.save()?;
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn reserve_fixture(
        &mut self,
        ask: &CloudMachineAsk,
        folder: &Path,
        rows: &[Receipt],
        now: u32,
    ) -> Result<(Launch, bool), CommandError> {
        let checkout = super::tests::ledger_checkout(&self.directory, folder);
        self.reserve(ask, folder, checkout.persistent_directory(), rows, now)
    }

    pub(super) fn reserve(
        &mut self,
        ask: &CloudMachineAsk,
        folder: &Path,
        directory: Option<DirectoryId>,
        rows: &[Receipt],
        now: u32,
    ) -> Result<(Launch, bool), CommandError> {
        let tag = ask.tag();
        // Count verified and pending launches in the same AWS account/region or Google project.
        let scoped = self
            .ledger
            .reservations
            .iter()
            .filter(|r| r.ask.scope.same_quota(&ask.scope));
        let mut candidates = self.ledger.reservations.iter().filter(|r| {
            r.ask.tag() == tag
                || r.folder == folder
                || DirectoryId::may_match(r.directory.as_ref(), directory.as_ref())
        });
        if let Some(r) = candidates.next() {
            if r.directory.is_none() || r.directory != directory || candidates.next().is_some() {
                return Err(failed(
                    "A different or unresolved checkout owns this reservation. Review the original provider inventory.",
                ));
            }
            if r.ask.scope != ask.scope
                || r.ask.settings != ask.settings
                || r.ask.ttl_hours != ask.ttl_hours
                || r.expiry <= now
            {
                return Err(failed(
                    "A different or expired launch is already reserved for this worktree. Check the inventory.",
                ));
            }
            let tag = r.ask.tag();
            if rows
                .iter()
                .any(|m| m.worktree == tag && m.client_token != r.token)
            {
                return Err(failed("Another cloud machine owns this worktree."));
            }
            if rows.iter().any(|m| {
                m.client_token == r.token
                    && (!r.ask.scope.same_location(&m.scope)
                        || m.worktree != tag
                        || m.expires_at != u64::from(r.expiry)
                        || r.instance_id
                            .as_ref()
                            .is_some_and(|id| id != &m.instance_id))
            }) {
                return Err(failed(
                    "The provider returned a different identity or ownership tags for the reserved launch.",
                ));
            }
            let launch = r.launch();
            launch.validate().map_err(failed)?;
            return Ok((launch, false));
        }
        if rows.iter().any(|m| m.worktree == tag) {
            return Err(failed("An instance already owns this worktree."));
        }
        let pending = scoped
            .filter(|r| !rows.iter().any(|m| m.client_token == r.token))
            .count();
        if rows.len().saturating_add(pending) >= LIMIT {
            return Err(CommandError::new(
                ErrorCode::LimitReached,
                "Four machines or unresolved launches already occupy this cloud quota.",
            ));
        }
        let expiry = now
            .checked_add(u32::from(ask.ttl_hours) * 3600)
            .ok_or_else(|| failed("Expiry out of range"))?;
        let entry = Reservation {
            ask: ask.clone(),
            folder: folder.to_owned(),
            directory,
            token: format!("{:032x}", rand::random::<u128>()),
            expiry,
            instance_id: None,
            create_confirmed: false,
            manual_droplet_cleanup: false,
            gce_insert_confirmed: false,
            observed_at: 0,
        };
        let launch = entry.launch();
        launch.validate().map_err(failed)?;
        if !self.ledger.scopes.contains(&ask.scope) {
            if self.ledger.scopes.len() >= MAX_SCOPES {
                return Err(failed(
                    "The machine inventory already contains 32 cloud scopes. Forget an empty scope before adding another.",
                ));
            }
            self.ledger.scopes.push(ask.scope.clone());
        }
        self.ledger.reservations.push(entry);
        self.save()?;
        Ok((launch, true))
    }

    pub(super) fn record_gce_insert(&mut self, token: &str, id: &str) -> Result<(), CommandError> {
        let r = self
            .ledger
            .reservations
            .iter_mut()
            .find(|r| r.token == token && matches!(r.ask.scope, CloudMachineScope::Google(_)))
            .ok_or_else(|| failed("Missing Google Cloud launch reservation."))?;
        if r.instance_id
            .as_deref()
            .is_some_and(|previous| previous != id)
        {
            return Err(failed(
                "The Google Cloud insert target differs from the saved instance ID.",
            ));
        }
        r.instance_id = Some(id.to_owned());
        r.gce_insert_confirmed = true;
        self.save()
    }

    pub(super) fn observed(
        &mut self,
        m: &Receipt,
        at: u32,
        source: ReceiptSource,
    ) -> Result<(), CommandError> {
        let Some(r) = self
            .ledger
            .reservations
            .iter_mut()
            .find(|r| r.token == m.client_token)
        else {
            // Inventory can include machines originally started by another desktop.
            return Ok(());
        };
        if !r.matches(m) {
            return Err(failed(match m.scope {
                CloudMachineScope::Google(_) => tauminus_cloud::gce::UNVERIFIED,
                CloudMachineScope::Ec2(_) | CloudMachineScope::DigitalOcean(_) => {
                    "The provider acknowledged a different instance for this reservation."
                }
            }));
        }
        r.instance_id = Some(m.instance_id.clone());
        r.manual_droplet_cleanup |= matches!(source, ReceiptSource::ManualDropletCleanup)
            && matches!(m.scope, CloudMachineScope::DigitalOcean(_));
        r.create_confirmed |= matches!(source, ReceiptSource::Create)
            && !matches!(m.scope, CloudMachineScope::Google(_));
        r.observed_at = r.observed_at.max(at);
        self.save()
    }

    pub(super) fn release(&mut self, token: &str) -> Result<(), CommandError> {
        self.ledger.reservations.retain(|r| r.token != token);
        self.save()
    }
}

#[cfg(test)]
mod tests {
    use super::Book;

    #[test]
    fn dropping_the_book_releases_the_lock_even_with_a_duplicate_handle() {
        let dir = tempfile::tempdir().unwrap();
        let book = Book::open(dir.path()).unwrap();
        let _inherited = book.lock.try_clone().unwrap();
        assert!(Book::open(dir.path()).is_err());
        drop(book);
        Book::open(dir.path()).unwrap();
    }
}
