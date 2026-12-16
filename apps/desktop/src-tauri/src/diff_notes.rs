// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Project diff notes over IPC.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::diff_notes::{DiffNoteVersion, DiffNotes, SaveDiffNote};
use tauminus_app::state::{DiffNoteRecord, DiffNoteSideRecord, StateError};
use tauminus_domain::ProjectId;
use tauri::State;

use crate::ipc::{CommandError, ErrorCode};
use crate::settings::StateDb;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum DiffNoteSideSpec {
    Old,
    New,
}

impl From<DiffNoteSideSpec> for DiffNoteSideRecord {
    fn from(side: DiffNoteSideSpec) -> Self {
        match side {
            DiffNoteSideSpec::Old => Self::Old,
            DiffNoteSideSpec::New => Self::New,
        }
    }
}

impl From<DiffNoteSideRecord> for DiffNoteSideSpec {
    fn from(side: DiffNoteSideRecord) -> Self {
        match side {
            DiffNoteSideRecord::Old => Self::Old,
            DiffNoteSideRecord::New => Self::New,
        }
    }
}

#[derive(Debug, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SaveDiffNoteSpec {
    id: Option<String>,
    project_id: String,
    path: String,
    side: DiffNoteSideSpec,
    start_line: u32,
    end_line: u32,
    quoted: String,
    body: String,
}

#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DiffNoteView {
    id: String,
    project_id: String,
    path: String,
    side: DiffNoteSideSpec,
    start_line: u32,
    end_line: u32,
    quoted: String,
    body: String,
    #[specta(type = specta_typescript::Number)]
    created_ms: i64,
    revision: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DiffNoteVersionSpec {
    pub(crate) id: String,
    pub(crate) revision: u32,
}

impl From<DiffNoteVersionSpec> for DiffNoteVersion {
    fn from(note: DiffNoteVersionSpec) -> Self {
        Self {
            id: note.id,
            revision: note.revision,
        }
    }
}

#[derive(Debug, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreparedDiffNotesView {
    payload: String,
    notes: Vec<DiffNoteVersionSpec>,
}

impl From<DiffNoteRecord> for DiffNoteView {
    fn from(note: DiffNoteRecord) -> Self {
        Self {
            id: note.id,
            project_id: note.project_id,
            path: note.path,
            side: note.side.into(),
            start_line: note.start_line,
            end_line: note.end_line,
            quoted: note.quoted,
            body: note.body,
            created_ms: note.created_ms,
            revision: note.revision,
        }
    }
}

pub(crate) fn service(db: &StateDb) -> Result<DiffNotes, CommandError> {
    db.store
        .as_ref()
        .map(|store| DiffNotes::new(Arc::clone(store)))
        .map_err(|why| CommandError::new(ErrorCode::StoreFailed, why.clone()))
}

pub(crate) fn state_error_ref(error: &StateError) -> CommandError {
    let code = match error {
        StateError::Invalid { .. } => ErrorCode::InvalidArgument,
        StateError::Limit { .. } => ErrorCode::LimitReached,
        _ => ErrorCode::StoreFailed,
    };
    CommandError::new(code, error.to_string())
}

fn validate_project_id(id: &str) -> Result<(), CommandError> {
    ProjectId::parse(id)
        .map(|_| ())
        .map_err(|error| CommandError::new(ErrorCode::InvalidArgument, error.to_string()))
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn git_diff_notes_list(
    db: State<'_, StateDb>,
    project_id: String,
) -> Result<Vec<DiffNoteView>, CommandError> {
    validate_project_id(&project_id)?;
    let notes = service(&db)?
        .list(project_id)
        .await
        .map_err(|error| state_error_ref(&error))?;
    Ok(notes.into_iter().map(Into::into).collect())
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn git_diff_notes_save(
    db: State<'_, StateDb>,
    projects: State<'_, crate::projects::ProjectsState>,
    note: SaveDiffNoteSpec,
) -> Result<DiffNoteView, CommandError> {
    validate_project_id(&note.project_id)?;
    projects
        .projects()?
        .save_diff_note(
            &service(&db)?,
            SaveDiffNote {
                id: note.id,
                project_id: note.project_id,
                path: note.path,
                side: note.side.into(),
                start_line: note.start_line,
                end_line: note.end_line,
                quoted: note.quoted,
                body: note.body,
            },
        )
        .await
        .map(Into::into)
        .map_err(Into::into)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn git_diff_notes_delete(
    db: State<'_, StateDb>,
    project_id: String,
    id: String,
) -> Result<bool, CommandError> {
    validate_project_id(&project_id)?;
    service(&db)?
        .delete(project_id, id)
        .await
        .map_err(|error| state_error_ref(&error))
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn git_diff_notes_prepare_send(
    db: State<'_, StateDb>,
    project_id: String,
) -> Result<Option<PreparedDiffNotesView>, CommandError> {
    validate_project_id(&project_id)?;
    let prepared = service(&db)?
        .prepare_send(&project_id)
        .await
        .map_err(|error| state_error_ref(&error))?;
    Ok(prepared.map(|prepared| PreparedDiffNotesView {
        payload: prepared.payload,
        notes: prepared
            .notes
            .into_iter()
            .map(|note| DiffNoteVersionSpec {
                id: note.id,
                revision: note.revision,
            })
            .collect(),
    }))
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn git_diff_notes_set_pending(
    db: State<'_, StateDb>,
    project_id: String,
    notes: Vec<DiffNoteVersionSpec>,
    pending: bool,
) -> Result<(), CommandError> {
    validate_project_id(&project_id)?;
    service(&db)?
        .set_delivery_pending(
            &project_id,
            notes.into_iter().map(Into::into).collect(),
            pending,
        )
        .await
        .map_err(|error| state_error_ref(&error))
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn git_diff_notes_consume(
    db: State<'_, StateDb>,
    project_id: String,
    notes: Vec<DiffNoteVersionSpec>,
) -> Result<u32, CommandError> {
    validate_project_id(&project_id)?;
    let versions = notes.into_iter().map(Into::into).collect();
    let count = service(&db)?
        .consume_sent(&project_id, versions)
        .await
        .map_err(|error| state_error_ref(&error))?;
    u32::try_from(count)
        .map_err(|error| CommandError::new(ErrorCode::StoreFailed, error.to_string()))
}
