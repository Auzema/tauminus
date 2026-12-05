// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Confirmed placements are device state. The scan only reads them.
use std::sync::Arc;

use tauminus_domain::{HostId, HostRef, ProjectId, RuntimeId, RuntimeInstance, SessionKey};
use thiserror::Error;

use super::{PlacementInput, PlacementSource};
use crate::ports::{BoxFuture, ProjectStore, StoreError};
use crate::state::{StateError, StateStore};

pub struct SessionAssignments {
    projects: Arc<dyn ProjectStore>,
    state: Arc<dyn StateStore>,
}

#[derive(Debug, Error)]
pub enum AssignmentError {
    #[error("Choose a project on this host")]
    WrongHost,
    #[error(transparent)]
    Projects(#[from] StoreError),
    #[error(transparent)]
    State(#[from] StateError),
}

// Host ids and runtime instances cannot contain '/'. A runtime id may,
// so everything after the second separator belongs to it. Empty host is local.
fn stored_key(key: &SessionKey) -> String {
    let host = match &key.host {
        HostRef::Local => "",
        HostRef::Saved(id) => id.as_str(),
    };
    format!("{host}/{}/{}", key.instance, key.runtime_id)
}

fn decode_key(text: &str) -> Option<SessionKey> {
    let (host, rest) = text.split_once('/')?;
    let (instance, id) = rest.split_once('/')?;
    let host = if host.is_empty() {
        HostRef::Local
    } else {
        HostRef::Saved(HostId::parse(host).ok()?)
    };
    Some(SessionKey::new(
        host,
        RuntimeInstance::parse(instance).ok()?,
        RuntimeId::parse(id).ok()?,
    ))
}

impl std::fmt::Debug for SessionAssignments {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionAssignments").finish_non_exhaustive()
    }
}

impl SessionAssignments {
    pub fn new(projects: Arc<dyn ProjectStore>, state: Arc<dyn StateStore>) -> Self {
        Self { projects, state }
    }

    /// Confirm a same-host project, or resume automatic placement.
    ///
    /// # Errors
    /// The project is missing or belongs to another host, or storage failed.
    pub async fn set(
        &self,
        key: &SessionKey,
        project: Option<&ProjectId>,
    ) -> Result<(), AssignmentError> {
        if let Some(id) = project {
            let projects = self.projects.load().await?;
            if !projects.belongs_to_host(id, &key.host) {
                return Err(AssignmentError::WrongHost);
            }
            self.state
                .put_mapping(stored_key(key), id.to_string())
                .await?;
        } else {
            self.state.delete_mapping(stored_key(key)).await?;
        }
        Ok(())
    }
}

impl PlacementSource for SessionAssignments {
    fn load(&self) -> BoxFuture<'_, Result<PlacementInput, String>> {
        Box::pin(async move {
            let projects = self.projects.load().await.map_err(|e| e.to_string())?;
            let rows = self.state.mappings().await.map_err(|e| e.to_string())?;
            let confirmed = rows
                .into_iter()
                .filter_map(|(key, project)| {
                    Some((decode_key(&key)?, ProjectId::parse(&project).ok()?))
                })
                .collect();
            Ok(PlacementInput {
                projects,
                confirmed,
            })
        })
    }
}
