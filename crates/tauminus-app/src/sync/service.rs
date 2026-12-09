// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sync as the app offers it: set up with a passphrase, kept in the vault,
//! run on demand or on a schedule, with the outcome of the last run.

use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::SystemTime;

use tauminus_domain::Repair;
use thiserror::Error;
use tokio::sync::Mutex;

use super::{SharedIdentities, SyncRunError, Syncer};
use crate::ports::{KeyDeriver, Merged, Secret, SyncClash, SyncConnector, SyncError, SyncTarget};
use crate::trust::Trust;
use crate::vault::{SyncSetup, Vault, VaultError};
use crate::{HostBook, Projects, SnippetBook};

/// Whether this device syncs, as far as can be told now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Setup {
    /// The setup is in the vault.
    Locked,
    Off,
    On {
        through: Through,
        /// The folder, the remote without any password or token in it, or
        /// the bucket and its service.
        shown: String,
    },
}

/// What kind of target a sync goes through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Through {
    Folder,
    Git,
    S3,
}

/// What a sync that went through brought.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub(crate) resolved: Vec<String>,
    pub clashes: Vec<SyncClash>,
    /// What was moved to keep the lists valid, as sentences.
    pub repairs: Vec<String>,
    pub notices: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub at: SystemTime,
    /// The saved lists changed while it ran, by its merge or
    /// an edit: the view reads them again.
    pub changed: bool,
    pub offline: bool,
    /// The error's message when it failed.
    pub outcome: Result<Summary, String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    pub setup: Setup,
    pub preferences: crate::ports::SyncPreferences,
    pub history: crate::ports::SyncHistory,
    pub offline: bool,
    pub running: bool,
    pub last: Option<Report>,
}

#[derive(Debug, Error)]
pub enum SyncServiceError {
    #[error(transparent)]
    Vault(#[from] VaultError),
    #[error("sync is not set up on this device")]
    Off,
    #[error("this device already syncs; stop syncing first")]
    On,
    #[error("a sync is running")]
    Running,
    #[error(transparent)]
    Sync(#[from] SyncError),
    #[error(transparent)]
    Run(#[from] SyncRunError),
}

/// Sync, with the books it merges into and the vault holding its key.
pub struct SyncService {
    syncer: Syncer,
    pub(super) vault: Arc<Vault>,
    pub(super) hosts: Arc<HostBook>,
    pub(super) snippets: Arc<SnippetBook>,
    pub(super) projects: Result<Arc<Projects>, String>,
    settings_error: Option<String>,
    trust: Arc<Trust>,
    connector: Arc<dyn SyncConnector>,
    deriver: Arc<dyn KeyDeriver>,
    /// Setup, leaving, and runs, one at a time.
    busy: Mutex<()>,
    last: StdMutex<Option<Report>>,
    /// The books' revisions when the last run ended: the schedule takes
    /// a run's own saves for no edit.
    pub(super) settled: StdMutex<(u64, u64, u64, u64)>,
}

impl std::fmt::Debug for SyncService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SyncService").finish_non_exhaustive()
    }
}

impl SyncService {
    pub fn new(
        vault: Arc<Vault>,
        hosts: Arc<HostBook>,
        snippets: Arc<SnippetBook>,
        projects: Result<Arc<Projects>, String>,
        trust: Arc<Trust>,
        connector: Arc<dyn SyncConnector>,
        deriver: Arc<dyn KeyDeriver>,
    ) -> Self {
        Self {
            syncer: Syncer::default(),
            vault,
            hosts,
            snippets,
            projects,
            settings_error: None,
            trust,
            connector,
            deriver,
            busy: Mutex::new(()),
            last: StdMutex::new(None),
            settled: StdMutex::new((0, 0, 0, 0)),
        }
    }

    #[must_use]
    pub fn with_settings(
        mut self,
        book: Result<Arc<crate::settings::SettingsBook>, String>,
    ) -> Self {
        match book {
            Ok(book) => self.syncer.settings = Some(book),
            Err(why) => self.settings_error = Some(why),
        }
        self
    }

    pub(super) fn settings_changes(&self) -> Option<tokio::sync::watch::Receiver<u64>> {
        self.syncer.settings.as_ref().map(|book| book.changes())
    }

    /// The books' revisions now.
    pub(super) fn revisions(&self) -> (u64, u64, u64, u64) {
        (
            *self.hosts.changes().borrow(),
            *self.snippets.changes().borrow(),
            self.projects
                .as_ref()
                .map_or(0, |book| *book.changes().borrow()),
            self.settings_changes().map_or(0, |r| *r.borrow()),
        )
    }

    pub async fn status(&self) -> Status {
        let preferences = self.vault.sync_preferences().await.unwrap_or_default();
        let mut status_error = None;
        let mut history = crate::ports::SyncHistory::default();
        let setup = match self.vault.sync_setup().await {
            Err(_) => Setup::Locked,
            Ok(None) => Setup::Off,
            Ok(Some(setup)) => {
                match self
                    .syncer
                    .snapshot(
                        &self.hosts,
                        &self.snippets,
                        self.projects.as_deref().ok(),
                        Some(&self.vault),
                        preferences,
                    )
                    .await
                {
                    Ok((local, notice)) => match self.connector.history(&setup.key, local).await {
                        Ok(saved) => {
                            history = saved;
                            status_error = notice;
                        }
                        Err(error) => status_error = Some(error.to_string()),
                    },
                    Err(error) => status_error = Some(error.to_string()),
                }
                Setup::On {
                    through: match setup.target {
                        SyncTarget::Folder(_) => Through::Folder,
                        SyncTarget::Git(_) => Through::Git,
                        SyncTarget::S3(_) => Through::S3,
                    },
                    shown: shown(&setup.target),
                }
            }
        };
        let mut last = self
            .last
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(report) = &last
            && report.outcome.is_ok()
        {
            history.last_success = report
                .at
                .duration_since(SystemTime::UNIX_EPOCH)
                .ok()
                .and_then(|d| u64::try_from(d.as_millis()).ok());
        }
        if let Some(message) = status_error {
            last = Some(Report {
                at: SystemTime::now(),
                changed: false,
                offline: false,
                outcome: Err(message),
            });
        }
        Status {
            setup,
            preferences,
            history,
            offline: last.as_ref().is_some_and(|r| r.offline),
            running: self.busy.try_lock().is_err(),
            last,
        }
    }

    /// Starts sync on an empty `target`, with a new key wrapped there
    /// under `passphrase`, and keeps both in the vault.
    ///
    /// # Errors
    /// The vault locked, sync already on, a short passphrase, or the
    /// target holding a key or failing.
    pub async fn create(
        &self,
        target: SyncTarget,
        passphrase: Secret,
    ) -> Result<(), SyncServiceError> {
        let _one = self.busy.lock().await;
        self.start().await?;
        let key = self.connector.create(&target, &passphrase).await?;
        self.keep(target, key).await
    }

    /// Joins the sync `target` holds, with its passphrase.
    ///
    /// # Errors
    /// The vault locked, sync already on, a wrong passphrase, or the
    /// target holding no key or failing.
    pub async fn join(
        &self,
        target: SyncTarget,
        passphrase: Secret,
    ) -> Result<(), SyncServiceError> {
        let _one = self.busy.lock().await;
        self.start().await?;
        let key = self.connector.join(&target, &passphrase).await?;
        self.keep(target, key).await
    }

    /// The vault open, sync off, and nothing kept from an earlier target:
    /// a device id and numbering from there would not fit this one.
    async fn start(&self) -> Result<(), SyncServiceError> {
        if self.vault.sync_setup().await?.is_some() {
            return Err(SyncServiceError::On);
        }
        self.connector.close();
        self.connector.wipe().await?;
        Ok(())
    }

    async fn keep(
        &self,
        target: SyncTarget,
        key: crate::ports::SyncKeyBytes,
    ) -> Result<(), SyncServiceError> {
        self.vault
            .save_sync_setup(Some(SyncSetup { target, key }))
            .await?;
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = None;
        Ok(())
    }

    /// Stops syncing here: the vault forgets the target and key first,
    /// then what this device kept about the target goes. The target and
    /// the other devices keep everything.
    ///
    /// # Errors
    /// The vault locked or not saving; the local state not going.
    pub async fn leave(&self) -> Result<(), SyncServiceError> {
        let _one = self.busy.lock().await;
        self.vault.save_sync_setup(None).await?;
        self.connector.close();
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.connector.wipe().await?;
        Ok(())
    }

    /// Syncs once, unless a sync is running, and keeps the outcome.
    ///
    /// # Errors
    /// [`SyncServiceError::Running`], the vault locked, sync off, or the
    /// sync failing.
    pub async fn run(&self) -> Result<Summary, SyncServiceError> {
        self.run_notifying(None).await
    }

    pub(super) async fn run_notifying(
        &self,
        started: Option<&(dyn Fn(Status) + Send + Sync)>,
    ) -> Result<Summary, SyncServiceError> {
        let Ok(_one) = self.busy.try_lock() else {
            return Err(SyncServiceError::Running);
        };
        let Some(setup) = self.vault.sync_setup().await? else {
            return Err(SyncServiceError::Off);
        };
        if let Some(started) = started {
            started(self.status().await);
        }
        self.run_with(&setup).await
    }

    async fn run_with(&self, setup: &SyncSetup) -> Result<Summary, SyncServiceError> {
        let before = self.revisions();
        let result = self.sync(setup).await;
        let after = self.revisions();
        *self.settled.lock().unwrap_or_else(PoisonError::into_inner) = after;
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(Report {
            at: SystemTime::now(),
            changed: before != after,
            offline: matches!(
                &result,
                Err(SyncServiceError::Sync(SyncError::Offline(_))
                    | SyncServiceError::Run(SyncRunError::Sync(SyncError::Offline(_))))
            ),
            outcome: result
                .as_ref()
                .map(Clone::clone)
                .map_err(ToString::to_string),
        });
        result
    }

    pub async fn preferences(
        &self,
        preferences: crate::ports::SyncPreferences,
    ) -> Result<(), SyncServiceError> {
        let _one = self.busy.lock().await;
        self.vault.save_sync_preferences(preferences).await?;
        Ok(())
    }

    pub async fn resolve(&self, id: String, use_remote: bool) -> Result<(), SyncServiceError> {
        let _one = self.busy.lock().await;
        let setup = self
            .vault
            .sync_setup()
            .await?
            .ok_or(SyncServiceError::Off)?;
        self.connector
            .open(&setup.target, &setup.key)?
            .resolve(id.clone(), use_remote)
            .await?;
        let summary = self.run_with(&setup).await?;
        if !summary.resolved.contains(&id) {
            return Err(SyncError::Invalid(
                "this conflict changed; review the current values".into(),
            )
            .into());
        }
        Ok(())
    }

    async fn sync(&self, setup: &SyncSetup) -> Result<Summary, SyncServiceError> {
        let remote = self.connector.open(&setup.target, &setup.key)?;
        let mut merged = self
            .syncer
            .run(
                &self.hosts,
                &self.snippets,
                self.projects.as_deref().ok(),
                Some(&SharedIdentities {
                    vault: &self.vault,
                    deriver: Arc::clone(&self.deriver),
                }),
                &self.trust,
                &*remote,
            )
            .await?;
        if let Err(reason) = &self.projects {
            merged
                .notices
                .push(format!("projects could not be synced: {reason}"));
        }
        if let Some(reason) = &self.settings_error
            && merged.data.preferences.settings
        {
            merged
                .notices
                .push(format!("settings could not be synced: {reason}"));
        }
        Ok(summary(merged))
    }

    /// Drops the target kept open, with any token in its address: the
    /// vault locked.
    pub fn close(&self) {
        self.connector.close();
    }
}

fn summary(merged: Merged) -> Summary {
    let inventory = &merged.data.hosts;
    let repairs = merged
        .repairs
        .iter()
        .map(|repair| match repair {
            Repair::GroupToRoot(id) => format!(
                "group {} moved to the top: its parent was gone, too deep, or inside it",
                inventory.group(id).map_or(id.as_str(), |g| g.name.as_str())
            ),
            Repair::HostToRoot(id) => format!(
                "host {} moved to the top: its group was gone",
                inventory.host(id).map_or(id.as_str(), |h| h.label.as_str())
            ),
        })
        .collect();
    Summary {
        resolved: merged.resolved,
        clashes: merged.clashes,
        repairs,
        notices: merged.notices,
    }
}

/// `target` as the user may see it: a remote's address loses whatever
/// stands before `@` in its authority, and its query and fragment, where
/// a password or a token goes.
#[must_use]
pub fn shown(target: &SyncTarget) -> String {
    match target {
        SyncTarget::Folder(path) => path.clone(),
        SyncTarget::S3(s3) => {
            let folder = if s3.prefix.is_empty() {
                String::new()
            } else {
                format!("/{}", s3.prefix.trim_matches('/'))
            };
            format!(
                "{}{folder} at {}",
                s3.bucket,
                s3.endpoint.trim_end_matches('/')
            )
        }
        SyncTarget::Git(url) => shown_git_url(url),
    }
}

/// The public Git address used by sync status and transport diagnostics.
#[must_use]
pub fn shown_git_url(url: &str) -> String {
    public_git_address(url).unwrap_or_else(|| "Git remote".to_owned())
}

fn public_git_address(remote: &str) -> Option<String> {
    if remote.trim() != remote || remote.chars().any(char::is_control) {
        return None;
    }
    let Some((scheme, rest)) = remote.split_once("://") else {
        // The colon in [user@]host:path starts the SSH path; @ and : may occur in it.
        let (head, _) = remote.split_once(':')?;
        let colon = if head.contains('[') {
            remote.find("]:")? + 1
        } else {
            head.len()
        };
        let authority = &remote[..colon];
        let path = &remote[colon + 1..];
        let hop = tauminus_domain::Hop::parse(authority).ok()?;
        let first = path.split('/').next()?;
        if authority.len() < 2
            || path.is_empty()
            || path.starts_with(':')
            || ["https", "http", "ssh"]
                .iter()
                .any(|s| authority.eq_ignore_ascii_case(s))
            || (hop.user.is_none() && first.contains('@'))
        {
            return None;
        }
        return Some(remote.to_owned());
    };
    let https = scheme.eq_ignore_ascii_case("https");
    if !https && !scheme.eq_ignore_ascii_case("ssh") {
        return None;
    }
    let (authority, tail) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let path = tail.split(['?', '#']).next()?;
    // A raw delimiter in pasted credentials can put their final @ past the authority.
    let ambiguous = tail.contains('@')
        && (path.is_empty() || (https && (path.contains('@') || !authority.contains('@'))));
    if authority.is_empty() || ambiguous {
        return None;
    }
    let repaired = std::cell::Cell::new(false);
    let parsed = url::Url::options()
        .syntax_violation_callback(Some(&|v| {
            if v != url::SyntaxViolation::EmbeddedCredentials {
                repaired.set(true);
            }
        }))
        .parse(remote)
        .ok()?;
    if !parsed.has_host() || repaired.get() {
        return None;
    }
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    Some(format!("{scheme}://{host}{path}"))
}

#[cfg(test)]
pub(crate) mod tests;
