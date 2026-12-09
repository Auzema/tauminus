// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Sync with the user's other devices (ADR 0030): merge the saved lists
//! with theirs, save the result here unless an edit came in meanwhile,
//! then publish it. No lock is held while the target is read or written.

use thiserror::Error;
use tokio::sync::Mutex;

use std::sync::Arc;

use crate::ports::{
    KeyDeriver, Merged, StoreError, SyncData, SyncError, SyncPart, SyncPreferences, SyncRemote,
};
use crate::trust::Prints;
use crate::trust::Trust;
use crate::vault::Vault;
use crate::{HostBook, HostBookError, Projects, ProjectsError, SnippetBook, SnippetBookError};

/// Merges tried before giving up to edits that keep coming in.
const ATTEMPTS: usize = 3;

#[derive(Debug, Error)]
pub enum SyncRunError {
    #[error(transparent)]
    Sync(#[from] SyncError),
    #[error(transparent)]
    Hosts(#[from] HostBookError),
    #[error(transparent)]
    Projects(#[from] ProjectsError),
    #[error(transparent)]
    Settings(#[from] crate::settings::SettingsBookError),
    #[error(transparent)]
    Snippets(#[from] SnippetBookError),
    #[error("the lists kept changing while syncing; try again")]
    Busy,
    #[error("the sync review list could not be saved: {0}")]
    Review(StoreError),
    #[error(transparent)]
    Vault(#[from] crate::vault::VaultError),
}

impl From<StoreError> for SyncRunError {
    fn from(error: StoreError) -> Self {
        Self::Hosts(HostBookError::Store(error))
    }
}

/// The vault identities a sync carries: those this device shares, and
/// how it derives a key's public half.
#[derive(Clone)]
pub struct SharedIdentities<'a> {
    pub vault: &'a Vault,
    pub deriver: Arc<dyn KeyDeriver>,
}

impl std::fmt::Debug for SharedIdentities<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SharedIdentities").finish_non_exhaustive()
    }
}

/// One sync at a time.
#[derive(Debug, Default)]
pub struct Syncer {
    running: Mutex<()>,
    pub(super) settings: Option<Arc<crate::settings::SettingsBook>>,
}

impl Syncer {
    async fn snapshot(
        &self,
        hosts: &HostBook,
        snippets: &SnippetBook,
        projects: Option<&Projects>,
        credentials: Option<&Vault>,
        preferences: SyncPreferences,
    ) -> Result<(SyncData, Option<String>), crate::vault::VaultError> {
        let mut notice = None;
        let settings = match self.settings.as_ref().filter(|_| preferences.settings) {
            Some(book) => match book.saved_snapshot().await {
                Ok(doc) => Some(doc),
                Err(error) => {
                    notice = Some(format!("settings could not be synced: {error}"));
                    None
                }
            },
            None => None,
        };
        Ok((
            SyncData {
                preferences,
                settings,
                hosts: hosts.snapshot().await,
                snippets: snippets.snapshot().await,
                projects: projects.map_or_else(Default::default, |book| (*book.snapshot()).clone()),
                projects_unavailable: projects.is_none(),
                identities: match credentials.filter(|_| preferences.credentials) {
                    Some(vault) => vault.synced_identities().await?,
                    None => Vec::new(),
                },
            },
            notice,
        ))
    }

    /// Merges, notes what the merge changes for `trust`, saves, publishes.
    /// A list edited while the merge ran is merged again, at most three
    /// times. The identities go first, then hosts, projects and snippets,
    /// each adopted once saved.
    ///
    /// # Errors
    /// The target, its objects, a newer device, invalid merged lists, the
    /// vault locked, or a save failing.
    pub async fn run(
        &self,
        hosts: &HostBook,
        snippets: &SnippetBook,
        projects: Option<&Projects>,
        identities: Option<&SharedIdentities<'_>>,
        trust: &Trust,
        remote: &dyn SyncRemote,
    ) -> Result<Merged, SyncRunError> {
        let _one = self.running.lock().await;
        let preferences = match identities {
            Some(shared) => shared.vault.sync_preferences().await?,
            None => SyncPreferences::default(),
        };
        let sharing = identities.filter(|_| preferences.credentials);
        let settings = self.settings.as_ref().filter(|_| preferences.settings);
        for _ in 0..ATTEMPTS {
            let (local, settings_notice) = self
                .snapshot(
                    hosts,
                    snippets,
                    projects,
                    identities.map(|shared| shared.vault),
                    preferences,
                )
                .await?;
            let mut merged = remote.merge(local.clone()).await?;
            let Some((before, after)) = review_prints(identities, &local, &merged.data).await?
            else {
                continue;
            };
            // Noted before anything is saved: a crash after the save
            // leaves no change unseen.
            trust
                .note((&local, &before), (&merged.data, &after))
                .await
                .map_err(SyncRunError::Review)?;
            // Each part saved is adopted at once: a sync that stops after
            // this compares against what this device holds, so it never
            // takes another device's values for edits of its own.
            if let Some(shared) = sharing {
                match shared
                    .vault
                    .apply_synced(
                        local.identities.clone(),
                        merged.data.identities.clone(),
                        Arc::clone(&shared.deriver),
                    )
                    .await?
                {
                    Some(applied) => {
                        merged.notices.extend(applied.notices);
                        if !applied.refused.is_empty() {
                            remote.decline(applied.refused).await?;
                        }
                    }
                    None => continue,
                }
            }
            remote.adopt(SyncPart::Identities).await?;
            if !hosts
                .replace_if(&local.hosts, merged.data.hosts.clone())
                .await?
            {
                continue;
            }
            remote.adopt(SyncPart::Hosts).await?;
            if let Some(projects) = projects {
                // Hold the saved host snapshot through the project save.
                let inventory = hosts.reading().await;
                if !inventory.same_lists(&merged.data.hosts) {
                    continue;
                }
                let expected: Vec<_> = local.projects.synced().cloned().collect();
                let next = merged.data.projects.synced().cloned().collect();
                match projects.replace_synced_if(&expected, next).await {
                    Ok(true) => {}
                    Ok(false) => continue,
                    // A new local project may put the merge over a list limit.
                    Err(ProjectsError::Project(_)) if *projects.snapshot() != local.projects => {
                        continue;
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            remote.adopt(SyncPart::Projects).await?;
            if !snippets
                .replace_if_hosts(
                    &local.snippets,
                    merged.data.snippets.clone(),
                    hosts,
                    &merged.data.hosts,
                )
                .await?
            {
                continue;
            }
            remote.adopt(SyncPart::Snippets).await?;
            if let (Some(book), Some(expected), Some(next)) =
                (settings, local.settings, &merged.data.settings)
                && !book.replace_synced_if(expected, next.clone()).await?
            {
                continue;
            }
            remote.adopt(SyncPart::Settings).await?;
            remote.publish().await?;
            merged.notices.extend(settings_notice);
            return Ok(merged);
        }
        Err(SyncRunError::Busy)
    }
}

/// Returns no fingerprints if the shared identities changed during the merge.
async fn review_prints(
    shared: Option<&SharedIdentities<'_>>,
    local: &SyncData,
    merged: &SyncData,
) -> Result<Option<(Prints, Prints)>, crate::vault::VaultError> {
    let Some(shared) = shared else {
        return Ok(Some((Prints::new(), Prints::new())));
    };
    if local.preferences.credentials {
        return shared
            .vault
            .sync_prints(local.identities.clone(), merged.identities.clone())
            .await;
    }
    // Opting out leaves local identities intact. An empty set would report deletions.
    let prints = shared.vault.identity_prints(None).await?;
    Ok(Some((prints.clone(), prints)))
}

mod schedule;
mod service;
pub use schedule::{EVERY, SETTLE};
pub use service::{
    Report, Setup, Status, Summary, SyncService, SyncServiceError, Through, shown, shown_git_url,
};

#[cfg(test)]
mod tests;
