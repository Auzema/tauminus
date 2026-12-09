// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Saves project diff notes and prepares one payload for an explicit send.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use tauminus_domain::diff_notes::format_notes_for_agent;

use crate::state::{DiffNoteRecord, DiffNoteSideRecord, StateError, StateStore};

#[derive(Debug)]
pub struct SaveDiffNote {
    pub id: Option<String>,
    pub project_id: String,
    pub path: String,
    pub side: DiffNoteSideRecord,
    pub start_line: u32,
    pub end_line: u32,
    pub quoted: String,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct DiffNoteVersion {
    pub id: String,
    pub revision: u32,
}

impl From<DiffNoteVersion> for (String, u32) {
    fn from(note: DiffNoteVersion) -> Self {
        (note.id, note.revision)
    }
}

#[derive(Debug)]
pub struct PreparedDiffNotes {
    pub payload: String,
    pub notes: Vec<DiffNoteVersion>,
}

pub struct DiffNotes {
    store: Arc<dyn StateStore>,
}

impl std::fmt::Debug for DiffNotes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DiffNotes").finish_non_exhaustive()
    }
}

impl DiffNotes {
    #[must_use]
    pub fn new(store: Arc<dyn StateStore>) -> Self {
        Self { store }
    }

    /// # Errors
    /// The store refuses the key or cannot read its notes.
    pub async fn list(&self, project_id: String) -> Result<Vec<DiffNoteRecord>, StateError> {
        self.store.list_diff_notes(project_id).await
    }

    /// # Errors
    /// A note violates the store's constraints or the write fails.
    pub async fn save(&self, note: SaveDiffNote) -> Result<DiffNoteRecord, StateError> {
        let created_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |age| i64::try_from(age.as_millis()).unwrap_or(i64::MAX));
        self.store
            .upsert_diff_note(DiffNoteRecord {
                id: note.id.unwrap_or_else(|| self.store.new_id()),
                project_id: note.project_id,
                path: note.path,
                side: note.side,
                start_line: note.start_line,
                end_line: note.end_line,
                quoted: note.quoted,
                body: note.body,
                created_ms,
                revision: 1,
            })
            .await
    }

    /// # Errors
    /// The store refuses a key or the delete fails.
    pub async fn delete(&self, project_id: String, id: String) -> Result<bool, StateError> {
        self.store.delete_diff_note(project_id, id).await
    }

    /// # Errors
    /// The store refuses the key or the delete fails.
    pub async fn clear(&self, project_id: String) -> Result<usize, StateError> {
        self.store.clear_diff_notes(project_id).await
    }

    /// Reads the paste and the versions it represents from the same snapshot.
    ///
    /// # Errors
    /// The store refuses the key or cannot read its notes.
    pub async fn prepare_send(
        &self,
        project_id: &str,
    ) -> Result<Option<PreparedDiffNotes>, StateError> {
        let notes = self.list(project_id.to_owned()).await?;
        Ok(
            format_notes_for_agent(&notes).map(|payload| PreparedDiffNotes {
                payload,
                notes: notes
                    .into_iter()
                    .map(|note| DiffNoteVersion {
                        id: note.id,
                        revision: note.revision,
                    })
                    .collect(),
            }),
        )
    }

    /// # Errors
    /// The reviewed versions changed, another delivery owns them, or the store is unavailable.
    pub async fn set_delivery_pending(
        &self,
        project_id: &str,
        notes: Vec<DiffNoteVersion>,
        pending: bool,
    ) -> Result<(), StateError> {
        let versions: Vec<_> = notes.into_iter().map(Into::into).collect();
        if !pending {
            return self
                .store
                .set_diff_notes_pending(project_id, versions, false)
                .await;
        }
        self.store
            .set_diff_notes_pending(project_id, versions.clone(), true)
            .await?;
        // The reservation must survive a power loss after the agent accepts the message.
        if let Err(error) = self.store.make_durable().await {
            self.store
                .set_diff_notes_pending(project_id, versions, false)
                .await?;
            return Err(error);
        }
        Ok(())
    }

    /// # Errors
    /// The store refuses a key or cannot delete the matching notes.
    pub async fn consume_sent(
        &self,
        project_id: &str,
        notes: Vec<DiffNoteVersion>,
    ) -> Result<usize, StateError> {
        self.store
            .delete_diff_notes_matching(project_id, notes.into_iter().map(Into::into).collect())
            .await
    }
}
