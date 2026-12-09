// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fs::{self, File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauminus_cloud::machines::Ec2LaunchState;

use super::{
    CloudMachineAsk, CloudMachineScope, CloudMachineView, CommandError, Ec2Launch, Ec2Machine,
    ErrorCode, failed,
};

const LIMIT: usize = 4;
const MAX_SCOPES: usize = 32;
const MAX_LEDGER_BYTES: usize = 512 * 1024;
// EC2 can temporarily omit a recent RunInstances receipt. Give the last
// permitted retry ten minutes beyond its expiry to become visible.
const ABSENCE_GRACE_SECS: u32 = 600;

#[derive(Deserialize, Serialize)]
pub(super) struct Reservation {
    ask: CloudMachineAsk,
    folder: PathBuf,
    token: String,
    expiry: u32,
    #[serde(default)]
    instance_id: Option<String>,
    #[serde(default)]
    observed_at: u32,
}

impl Reservation {
    fn launch(&self) -> Ec2Launch {
        let a = &self.ask;
        Ec2Launch {
            scope: (&a.scope).into(),
            image_id: a.image_id.clone(),
            instance_type: a.instance_type.clone(),
            subnet_id: a.subnet_id.clone(),
            security_group_id: a.security_group_id.clone(),
            key_name: a.key_name.clone(),
            worktree: a.tag(),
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
    _lock: File,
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

fn same_location(a: &CloudMachineScope, b: &CloudMachineScope) -> bool {
    a.account == b.account && a.region == b.region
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
        let ledger = match File::open(dir.join("reservations.json")) {
            Ok(file) => {
                let mut buf = Vec::new();
                file.take(MAX_LEDGER_BYTES as u64 + 1)
                    .read_to_end(&mut buf)
                    .map_err(failed)?;
                if buf.len() > MAX_LEDGER_BYTES {
                    return Err(failed("Machine ledger exceeds its limit"));
                }
                serde_json::from_slice(&buf).map_err(failed)?
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ledger::default(),
            Err(err) => return Err(failed(err)),
        };
        Ok(Self {
            directory: dir.to_owned(),
            ledger,
            _lock: lock,
        })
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

    pub(super) fn scopes(&self) -> Vec<CloudMachineScope> {
        self.ledger.scopes.clone()
    }

    pub(super) fn view(&self, m: &Ec2Machine) -> Result<CloudMachineView, CommandError> {
        let mut view = CloudMachineView::from_provider(m)?;
        if let Some(r) = self.ledger.reservations.iter().find(|r| {
            r.token == m.client_token
                && r.ask.tag() == m.worktree
                && m.expires_at == u64::from(r.expiry)
                && same_location(&r.ask.scope, &view.scope)
                && r.instance_id.as_ref().is_none_or(|id| id == &m.instance_id)
        }) {
            view.project_id = Some(r.ask.worktree.clone());
            view.checkout = r.ask.checkout.clone();
        }
        Ok(view)
    }

    pub(super) async fn forget<F>(
        &mut self,
        scope: &CloudMachineScope,
        now: u32,
        probe: impl Fn(super::Ec2Scope, String) -> F + Send,
    ) -> Result<(), CommandError>
    where
        F: Future<Output = Result<Ec2LaunchState, String>> + Send,
    {
        // Quota includes every profile for this account and region. Incomplete
        // and active observations keep the saved scope and every pending token.
        for r in self
            .ledger
            .reservations
            .iter()
            .filter(|r| same_location(&r.ask.scope, scope))
        {
            match probe(scope.into(), r.token.clone()).await.map_err(failed)? {
                Ec2LaunchState::Terminated => {}
                Ec2LaunchState::Absent
                    if now.saturating_sub(r.expiry.max(r.observed_at)) >= ABSENCE_GRACE_SECS => {}
                _ => {
                    return Err(failed(
                        "This AWS scope still has an active or unresolved launch.",
                    ));
                }
            }
        }
        self.ledger
            .reservations
            .retain(|r| !same_location(&r.ask.scope, scope));
        self.ledger.scopes.retain(|saved| saved != scope);
        self.save()
    }

    pub(super) async fn reconcile<F>(
        &mut self,
        ask: &CloudMachineAsk,
        folder: &Path,
        rows: &[Ec2Machine],
        now: u32,
        probe: impl Fn(super::Ec2Scope, String) -> F + Send,
    ) -> Result<(), CommandError>
    where
        F: Future<Output = Result<Ec2LaunchState, String>> + Send,
    {
        let tag = ask.tag();
        let mut released = Vec::new();
        for r in &self.ledger.reservations {
            let same_scope = same_location(&ask.scope, &r.ask.scope);
            let same_worktree = r.ask.tag() == tag || r.folder == folder;
            if !(same_scope || same_worktree)
                || (same_scope && rows.iter().any(|m| m.client_token == r.token))
            {
                continue;
            }
            // A changed ownership tag hides a live instance from the inventory.
            // Ask for its immutable EC2 client token before releasing the slot.
            let scope = if same_scope { &ask.scope } else { &r.ask.scope };
            let state = probe(scope.into(), r.token.clone()).await.map_err(failed)?;
            match state {
                Ec2LaunchState::Terminated => released.push(r.token.clone()),
                Ec2LaunchState::Absent
                    if now.saturating_sub(r.expiry.max(r.observed_at)) >= ABSENCE_GRACE_SECS =>
                {
                    released.push(r.token.clone());
                }
                Ec2LaunchState::Active if same_worktree => {
                    return Err(failed(
                        "EC2 still has this launch, but its owned instance is missing from inventory. Check its tags or retry after EC2 updates.",
                    ));
                }
                Ec2LaunchState::Absent if same_worktree && r.instance_id.is_some() => {
                    return Err(failed(
                        "EC2 previously acknowledged this instance. Its current state is unavailable. Refresh the inventory.",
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

    /// An Azure launch may use this checkout only after the original AWS
    /// account and region confirm that its persisted client token is settled.
    pub(in crate::cloud) async fn check_other_provider(
        &mut self,
        clis: &tauminus_cloud::Clis,
        folder: &Path,
        at: u32,
    ) -> Result<(), CommandError> {
        use tauminus_cloud::machines::Ec2TokenReceipt;
        let mut released = Vec::new();
        for r in self
            .ledger
            .reservations
            .iter()
            .filter(|r| r.folder == folder)
        {
            let receipt = clis
                .ec2_token_receipt(&(&r.ask.scope).into(), &r.token)
                .await
                .map_err(failed)?;
            let settled = match receipt {
                Ec2TokenReceipt::Terminated(id) => {
                    r.instance_id.as_ref().is_none_or(|saved| saved == &id)
                }
                Ec2TokenReceipt::Absent => {
                    at.saturating_sub(r.expiry.max(r.observed_at)) >= ABSENCE_GRACE_SECS
                }
                Ec2TokenReceipt::Active(_) => false,
            };
            if !settled {
                return Err(CommandError::new(
                    ErrorCode::LimitReached,
                    "An EC2 machine or unresolved launch already owns this checkout. Check its AWS inventory.",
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

    pub(super) fn reserve(
        &mut self,
        ask: &CloudMachineAsk,
        folder: &Path,
        rows: &[Ec2Machine],
        now: u32,
    ) -> Result<(Ec2Launch, bool), CommandError> {
        let tag = ask.tag();
        // Account and region own capacity, including when two profiles are aliases.
        let scoped = self
            .ledger
            .reservations
            .iter()
            .filter(|r| same_location(&r.ask.scope, &ask.scope));
        let prior = self
            .ledger
            .reservations
            .iter()
            .find(|r| r.ask.tag() == tag || r.folder == folder);
        if let Some(r) = prior {
            if r.ask != *ask || r.folder != folder || r.expiry <= now {
                return Err(failed(
                    "A different or expired launch is already reserved for this worktree. Check the inventory.",
                ));
            }
            if rows
                .iter()
                .any(|m| m.worktree == tag && m.client_token != r.token)
            {
                return Err(failed("Another EC2 machine owns this worktree."));
            }
            if rows.iter().any(|m| {
                m.client_token == r.token
                    && (m.worktree != tag
                        || m.expires_at != u64::from(r.expiry)
                        || r.instance_id
                            .as_ref()
                            .is_some_and(|id| id != &m.instance_id))
            }) {
                return Err(failed(
                    "EC2 returned a different identity or ownership tags for the reserved launch.",
                ));
            }
            let launch = r.launch();
            launch.validate().map_err(failed)?;
            return Ok((launch, false));
        }
        if rows.iter().any(|m| m.worktree == tag) {
            return Err(failed("An EC2 instance already owns this worktree."));
        }
        let pending = scoped
            .filter(|r| !rows.iter().any(|m| m.client_token == r.token))
            .count();
        if rows.len().saturating_add(pending) >= LIMIT {
            return Err(CommandError::new(
                ErrorCode::LimitReached,
                "Four machines or unresolved launches already occupy this EC2 account and region.",
            ));
        }
        let expiry = now
            .checked_add(u32::from(ask.ttl_hours) * 3600)
            .ok_or_else(|| failed("Expiry out of range"))?;
        let entry = Reservation {
            ask: ask.clone(),
            folder: folder.to_owned(),
            token: format!("{:032x}", rand::random::<u128>()),
            expiry,
            instance_id: None,
            observed_at: 0,
        };
        let launch = entry.launch();
        launch.validate().map_err(failed)?;
        if !self.ledger.scopes.contains(&ask.scope) {
            if self.ledger.scopes.len() >= MAX_SCOPES {
                return Err(failed(
                    "The machine inventory already contains 32 AWS scopes. Forget an empty scope before adding another.",
                ));
            }
            self.ledger.scopes.push(ask.scope.clone());
        }
        self.ledger.reservations.push(entry);
        self.save()?;
        Ok((launch, true))
    }

    pub(super) fn observed(&mut self, m: &Ec2Machine, at: u32) -> Result<(), CommandError> {
        let Some(r) = self
            .ledger
            .reservations
            .iter_mut()
            .find(|r| r.token == m.client_token)
        else {
            // Inventory can include machines originally started by another desktop.
            return Ok(());
        };
        if r.ask.scope.account != m.scope.account
            || r.ask.scope.region != m.scope.region
            || r.ask.tag() != m.worktree
            || u64::from(r.expiry) != m.expires_at
            || r.instance_id
                .as_ref()
                .is_some_and(|id| id != &m.instance_id)
        {
            return Err(failed(
                "EC2 acknowledged a different instance for this reservation.",
            ));
        }
        r.instance_id = Some(m.instance_id.clone());
        r.observed_at = r.observed_at.max(at);
        self.save()
    }

    pub(super) fn rejected(&mut self, token: &str) -> Result<(), CommandError> {
        self.ledger.reservations.retain(|r| r.token != token);
        self.save()
    }
}
