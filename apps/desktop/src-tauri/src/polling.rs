// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Device-local issue subscriptions. Each provider advances its own durable cursor.
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::{Projects, agents::StartRequest, ports::HostExec, state::StateStore};
use tauminus_domain::{HostRef, ProjectId, agent_launch::AgentCli};
use tauri::State;
use tokio::sync::{Mutex, MutexGuard};

use crate::{
    ipc::{CommandError, ErrorCode},
    projects::{ProjectsState, invalid},
    settings::StateDb,
};
mod provider;
#[cfg(test)]
mod tests;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum PollProvider {
    Github,
    Linear,
}

impl PollProvider {
    fn key(self) -> String {
        match self {
            Self::Github => "automation.github",
            Self::Linear => "automation.linear",
        }
        .into()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PollTarget {
    project_id: String,
    source: String,
}

#[derive(Clone, Serialize, Deserialize)]
struct Rule {
    target: PollTarget,
    folder: String,
    source_id: String,
    viewer: String,
    cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct PollTicket {
    provider: PollProvider,
    id: String,
}

#[derive(Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PollDelivery {
    project_id: String,
    folder: String,
    label: String,
    ticket: PollTicket,
}

struct Pending {
    offer: PollDelivery,
    previous: String,
    next: Rule,
}

pub(crate) struct Polling {
    exec: Arc<dyn HostExec>,
    github: Mutex<Option<Pending>>,
    linear: Mutex<Option<Pending>>,
}

fn store_error(error: impl std::fmt::Display) -> CommandError {
    CommandError::new(ErrorCode::StoreFailed, error.to_string())
}

fn store(db: &StateDb) -> Result<&dyn StateStore, CommandError> {
    db.store.as_deref().map_err(store_error)
}

fn stale() -> CommandError {
    CommandError::new(
        ErrorCode::Stale,
        "The polling subscription or delivery has changed.",
    )
}

async fn read_rule(
    store: &dyn StateStore,
    provider: PollProvider,
) -> Result<(Option<String>, Option<Rule>), CommandError> {
    let raw = store.setting(provider.key()).await.map_err(store_error)?;
    let rule = raw
        .as_deref()
        .map(serde_json::from_str)
        .transpose()
        .map_err(store_error)?
        .flatten();
    Ok((raw, rule))
}

async fn save(
    store: &dyn StateStore,
    provider: PollProvider,
    previous: Option<String>,
    rule: Option<&Rule>,
) -> Result<(), CommandError> {
    let json = serde_json::to_string(&rule).map_err(store_error)?;
    replace(store, provider, previous, json).await
}

async fn replace(
    store: &dyn StateStore,
    provider: PollProvider,
    previous: Option<String>,
    json: String,
) -> Result<(), CommandError> {
    if !store
        .swap_setting(provider.key(), previous, json)
        .await
        .map_err(store_error)?
    {
        return Err(stale());
    }
    store.make_durable().await.map_err(store_error)
}

async fn folder(projects: &Projects, target: &PollTarget) -> Result<String, CommandError> {
    let id = ProjectId::parse(&target.project_id).map_err(invalid)?;
    if id.is_home() {
        return Err(invalid("Choose a saved project on This computer."));
    }
    Ok(projects.shell_folder(&id).await?.as_str().to_owned())
}

impl Polling {
    pub(crate) fn new(exec: Arc<dyn HostExec>) -> Self {
        Self {
            exec,
            github: Mutex::new(None),
            linear: Mutex::new(None),
        }
    }

    fn slot(&self, provider: PollProvider) -> &Mutex<Option<Pending>> {
        match provider {
            PollProvider::Github => &self.github,
            PollProvider::Linear => &self.linear,
        }
    }

    async fn configure(
        &self,
        store: &dyn StateStore,
        projects: &ProjectsState,
        provider: PollProvider,
        target: Option<PollTarget>,
    ) -> Result<(), CommandError> {
        let mut slot = self.slot(provider).lock().await;
        let (previous, rule) = read_rule(store, provider).await?;
        if target.as_ref() == rule.as_ref().map(|r| &r.target) {
            return Ok(());
        }
        let rule = if let Some(target) = target {
            let projects = projects.projects()?;
            let path = folder(projects, &target).await?;
            let page = provider
                .read(self.exec.as_ref(), &target.source, None, true)
                .await?;
            if folder(projects, &target).await? != path {
                return Err(stale());
            }
            Some(Rule {
                target,
                folder: path,
                source_id: page.source_id,
                viewer: page.viewer,
                cursor: page.issues.into_iter().next().map(|issue| issue.cursor),
            })
        } else {
            None
        };
        *slot = None;
        save(store, provider, previous, rule.as_ref()).await
    }

    async fn poll(
        &self,
        store: &dyn StateStore,
        projects: &ProjectsState,
        provider: PollProvider,
    ) -> Result<Option<PollDelivery>, CommandError> {
        let mut slot = self.slot(provider).lock().await;
        let (raw, rule) = read_rule(store, provider).await?;
        let (Some(previous), Some(mut rule)) = (raw, rule) else {
            return Ok(None);
        };
        if folder(projects.projects()?, &rule.target).await? != rule.folder {
            return Err(stale());
        }
        if let Some(pending) = slot.as_ref().filter(|pending| pending.previous == previous) {
            return Ok(Some(pending.offer.clone()));
        }
        let page = provider
            .read(
                self.exec.as_ref(),
                &rule.target.source,
                rule.cursor.as_deref(),
                false,
            )
            .await?;
        if page.source_id != rule.source_id || page.viewer != rule.viewer {
            return Err(CommandError::new(
                ErrorCode::Stale,
                "The provider account or project changed. Review the subscription before enabling it again.",
            ));
        }
        if page.issues.is_empty() {
            return Ok(None);
        }
        for issue in page.issues {
            rule.cursor = Some(issue.cursor);
            if issue.actor.as_deref() == Some(rule.viewer.as_str()) {
                let offer = PollDelivery {
                    project_id: rule.target.project_id.clone(),
                    folder: rule.folder.clone(),
                    label: issue.label,
                    ticket: PollTicket {
                        provider,
                        id: format!("{:032x}", rand::random::<u128>()),
                    },
                };
                *slot = Some(Pending {
                    offer: offer.clone(),
                    previous,
                    next: rule,
                });
                return Ok(Some(offer));
            }
        }
        save(store, provider, Some(previous), Some(&rule)).await?;
        Ok(None)
    }

    pub(crate) async fn admit<'a>(
        &'a self,
        store: &'a dyn StateStore,
        ticket: &PollTicket,
        request: &mut StartRequest,
    ) -> Result<Admitted<'a>, CommandError> {
        let mut slot = self.slot(ticket.provider).lock().await;
        let pending = slot
            .as_ref()
            .filter(|pending| pending.offer.ticket == *ticket)
            .ok_or_else(stale)?;
        if request.host != HostRef::Local
            || request.cli != AgentCli::ClaudeCode
            || request.executable.is_some()
            || !request.args.is_empty()
            || request.project.as_ref().map(ProjectId::as_str)
                != Some(pending.offer.project_id.as_str())
            || request.folder.as_deref() != Some(pending.offer.folder.as_str())
        {
            return Err(invalid(
                "A polled issue can only open its configured local supervised agent.",
            ));
        }
        let provider = match ticket.provider {
            PollProvider::Github => "GitHub",
            PollProvider::Linear => "Linear",
        };
        request.mode = tauminus_domain::agent_launch::AgentMode::Supervised;
        request.args = vec![format!(
            "Review {provider} issue {} with the user.",
            pending.offer.label
        )];
        let pending = slot.take().ok_or_else(stale)?;
        Ok(Admitted {
            _slot: slot,
            pending,
            store,
        })
    }
}

// Hold the per-provider lock through PTY creation so disable and launch have a
// definite order. A crash after the durable claim cannot launch a duplicate.
pub(crate) struct Admitted<'a> {
    _slot: MutexGuard<'a, Option<Pending>>,
    pending: Pending,
    store: &'a dyn StateStore,
}

impl Admitted<'_> {
    pub(crate) async fn retry_unstarted(&self) -> Result<(), CommandError> {
        replace(
            self.store,
            self.pending.offer.ticket.provider,
            Some(serde_json::to_string(&self.pending.next).map_err(store_error)?),
            self.pending.previous.clone(),
        )
        .await
    }

    pub(crate) async fn claim(&self, projects: &Projects) -> Result<(), CommandError> {
        let next = &self.pending.next;
        if folder(projects, &next.target).await? != next.folder {
            return Err(stale());
        }
        save(
            self.store,
            self.pending.offer.ticket.provider,
            Some(self.pending.previous.clone()),
            Some(next),
        )
        .await
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn polling_target(
    db: State<'_, StateDb>,
    provider: PollProvider,
) -> Result<Option<PollTarget>, CommandError> {
    Ok(read_rule(store(&db)?, provider).await?.1.map(|r| r.target))
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn polling_configure(
    polling: State<'_, Polling>,
    db: State<'_, StateDb>,
    projects: State<'_, ProjectsState>,
    provider: PollProvider,
    target: Option<PollTarget>,
) -> Result<(), CommandError> {
    polling
        .configure(store(&db)?, &projects, provider, target)
        .await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn polling_next(
    polling: State<'_, Polling>,
    db: State<'_, StateDb>,
    projects: State<'_, ProjectsState>,
    provider: PollProvider,
) -> Result<Option<PollDelivery>, CommandError> {
    polling.poll(store(&db)?, &projects, provider).await
}
