// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use specta::Type;
use tauminus_app::host_links::{
    CheckedSnapshot, HerdrScan, HostLinks, HostSnapshot, IncompleteState, JournalCursor,
    LinkFailure, LinkSource, LinkStatus, TmuxSessionScan,
};
use tauminus_app::ports::{BoxFuture, ExecError, SshConnection};
use tauminus_app::vault::{Vault, VaultError};
use tauminus_app::{Connections, HostBook, Login, LoginError, SshHosts};
use tauminus_domain::reconnect::Failure;
use tauminus_domain::{HostId, Inventory, Protocol, UserName};
use tauri::{Manager, State, ipc::Channel};

use crate::hosts::Hosts;
use crate::ipc::{CommandError, ErrorCode};
use crate::{ssh, sync};

#[derive(Default)]
pub(crate) struct SavedLinks {
    links: Option<HostLinks>,
    streams: Mutex<StatusStreams>,
    away_since: Mutex<Option<std::time::Instant>>,
}

const MAX_STATUS_STREAMS_PER_HOST: usize = 16;

#[derive(Default)]
struct StatusStreams {
    generation: u64,
    next_id: u32,
    tasks: HashMap<HostId, HashMap<u32, StatusStream>>,
}

struct StatusStream {
    task: tauri::async_runtime::JoinHandle<()>,
    channel: Channel<LinkView>,
}

impl SavedLinks {
    fn links(&self) -> Result<&HostLinks, CommandError> {
        self.links
            .as_ref()
            .ok_or_else(|| CommandError::new(ErrorCode::NotAllowed, "Saved hosts are unavailable"))
    }

    /// The status of `host`'s link, for what follows it. `None` without saved
    /// hosts.
    /// The incarnation is the number of the link entry the status is of: a host that is
    /// removed and added again has a greater one.
    pub(crate) fn status_with_incarnation(
        &self,
        host: &HostId,
    ) -> Option<(tokio::sync::watch::Receiver<LinkStatus>, u64)> {
        self.links
            .as_ref()
            .map(|links| links.status_with_incarnation(host))
    }

    pub(crate) fn agent_link(&self, host: &HostId) -> Option<tauminus_app::ports::AgentLink> {
        self.links.as_ref().map(|links| links.agent_link(host))
    }

    pub(crate) fn wake(&self) {
        if let Some(links) = &self.links {
            links.wake();
        }
    }

    pub(crate) fn focus(&self, focused: bool) {
        let mut away = self
            .away_since
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if !focused {
            *away = Some(std::time::Instant::now());
        } else if away
            .take()
            .is_some_and(|when| when.elapsed().as_secs() >= 15)
        {
            self.wake();
        }
    }
    pub(crate) fn clear_streams(&self) {
        let mut streams = self.streams.lock().unwrap_or_else(PoisonError::into_inner);
        streams.generation = streams.generation.wrapping_add(1);
        for (_, tasks) in streams.tasks.drain() {
            for (_, stream) in tasks {
                stream.task.abort();
            }
        }
    }

    fn retire_removed(&self, before: &Inventory, current: &Inventory) {
        for host in before
            .hosts()
            .filter(|host| current.host(&host.id).is_none())
        {
            if let Some(links) = &self.links {
                links.remove(&host.id);
            }
            let removed = self
                .streams
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .tasks
                .remove(&host.id);
            if let Some(tasks) = removed {
                for (_, stream) in tasks {
                    stream.task.abort();
                    let _ = stream.channel.send(LinkView::Removed);
                }
            }
        }
    }
}

struct SavedSource {
    hosts: Arc<HostBook>,
    vault: Arc<Vault>,
    gate: sync::Gate,
    user: Option<UserName>,
    access: Option<Arc<SshHosts>>,
}

impl SavedSource {
    async fn checked_login(&self, host: &HostId) -> Result<Login, LinkFailure> {
        {
            let inventory = self.hosts.reading().await;
            check_ssh(&inventory, host).map_err(|error| LinkFailure {
                kind: Failure::UnsupportedPlatform,
                reason: error.message,
            })?;
        }
        let user = self.user.as_ref().ok_or_else(|| LinkFailure {
            kind: Failure::MissingPermission,
            reason: "The local SSH user name is unavailable".into(),
        })?;
        let login =
            Login::resolve_transport_gated(&self.hosts, &self.vault, host, user, Some(&self.gate))
                .await
                .map_err(|error| match error {
                    LoginError::Refused(reason) => LinkFailure {
                        kind: Failure::MissingPermission,
                        reason,
                    },
                    LoginError::Vault(VaultError::Locked) => LinkFailure {
                        kind: Failure::SignInRequired,
                        reason: "Sign-in needs you".into(),
                    },
                    error => LinkFailure {
                        kind: Failure::MissingPermission,
                        reason: error.to_string(),
                    },
                })?;
        let revisions = self.gate.sign_in_changes(host, login.identity.as_ref());
        let login = login.with_sign_in_sources(revisions);
        self.gate
            .check_with(&self.hosts, host, login.identity.as_ref())
            .await
            .map_err(|error| LinkFailure {
                kind: Failure::MissingPermission,
                reason: error.message,
            })?;
        Ok(login)
    }
}

impl LinkSource for SavedSource {
    fn revisions(&self, host: &HostId) -> tokio::sync::watch::Receiver<u64> {
        self.user.as_ref().map_or_else(
            || self.hosts.changes(),
            |user| self.hosts.transport_changes(host, user),
        )
    }

    fn login<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Login, LinkFailure>> {
        Box::pin(self.checked_login(host))
    }

    fn auto_reconnect(&self, host: &HostId) -> bool {
        self.hosts.link_settings(host).auto_reconnect
    }

    fn refresh<'a>(
        &'a self,
        host: &'a HostId,
        connection: &'a Arc<dyn SshConnection>,
    ) -> BoxFuture<'a, Result<CheckedSnapshot, String>> {
        Box::pin(async move {
            let Some(access) = &self.access else {
                return Err("Remote session scanning is unavailable".into());
            };
            let identity = self
                .hosts
                .identity(host)
                .await
                .map_err(|error| error.to_string())?;
            let revisions = self.gate.sign_in_changes(host, identity.as_ref());
            let current = || {
                revisions.iter().all(|revision| {
                    let value = revision.borrow();
                    value.is_multiple_of(2) && matches!(revision.has_changed(), Ok(false))
                })
            };
            self.gate
                .check_with(&self.hosts, host, identity.as_ref())
                .await
                .map_err(|error| error.message)?;
            if !current() {
                return Err("Saved host authorization changed during refresh".into());
            }
            let tmux = access
                .scan_tmux(host, connection)
                .await
                .map_err(|error| format!("Could not read tmux session state: {error}"))?;
            if !current() {
                return Err("Saved host authorization changed during refresh".into());
            }
            let additional = access.scan_snapshot_sources(host, connection).await;
            self.gate
                .check_with(&self.hosts, host, identity.as_ref())
                .await
                .map_err(|error| error.message)?;
            if !current() {
                return Err("Saved host authorization changed during refresh".into());
            }
            let result = snapshot_result(tmux, additional);
            Ok(CheckedSnapshot::new(result, revisions))
        })
    }
}

/// A failed Herdr or journal read keeps the tmux part and says why the rest
/// is missing. An absent Herdr or journal is a complete snapshot.
fn snapshot_result(
    tmux: TmuxSessionScan,
    additional: Result<(HerdrScan, Option<JournalCursor>), ExecError>,
) -> Result<HostSnapshot, IncompleteState> {
    match additional {
        Ok((herdr, journal)) => Ok(HostSnapshot {
            tmux,
            herdr,
            journal,
        }),
        Err(error) => Err(IncompleteState {
            reason: error.to_string(),
            tmux: Some(Arc::new(tmux)),
        }),
    }
}

pub(crate) fn manage<R: tauri::Runtime>(
    app: &tauri::App<R>,
    connections: Arc<Connections>,
    vault: Arc<Vault>,
    access: Option<Arc<SshHosts>>,
) {
    app.manage(Arc::clone(&connections));
    let hosts = app.state::<Hosts>();
    let links = match &*hosts {
        Hosts::Ready(hosts) => {
            let source = SavedSource {
                hosts: Arc::clone(hosts),
                vault,
                access,
                gate: app.state::<sync::Gate>().inner().clone(),
                user: ssh::local_user()
                    .ok()
                    .and_then(|user| UserName::parse(&user).ok()),
            };
            Some(HostLinks::new(connections, Arc::new(source)))
        }
        Hosts::Unavailable(_) => None,
    };
    let saved = Arc::new(SavedLinks {
        links,
        ..SavedLinks::default()
    });
    if let Hosts::Ready(book) = &*hosts {
        let weak = Arc::downgrade(&saved);
        assert!(
            book.observe_publications(move |before, inventory| {
                if let Some(saved) = weak.upgrade() {
                    saved.retire_removed(before, inventory);
                }
            }),
            "host link observer already installed"
        );
    }
    app.manage(saved);
}

fn check_ssh(inventory: &Inventory, id: &HostId) -> Result<(), CommandError> {
    let host = inventory
        .host(id)
        .ok_or_else(|| CommandError::new(ErrorCode::NotFound, "No saved host has that ID"))?;
    if host.protocol == Protocol::Ssh {
        Ok(())
    } else {
        Err(CommandError::new(
            ErrorCode::NotAllowed,
            "This host uses a different connection protocol",
        ))
    }
}

pub(crate) async fn with_ssh_host<T>(
    hosts: &Hosts,
    value: &str,
    register: impl FnOnce(HostId) -> Result<T, CommandError>,
) -> Result<T, CommandError> {
    let id = HostId::parse(value)
        .map_err(|error| CommandError::new(ErrorCode::InvalidArgument, error.to_string()))?;
    let inventory = hosts.book()?.reading().await;
    check_ssh(&inventory, &id)?;
    register(id)
}

pub(crate) async fn start_after_open(
    hosts: &Hosts,
    links: &SavedLinks,
    id: &HostId,
) -> Option<impl Future<Output = bool> + use<>> {
    with_ssh_host(hosts, id.as_str(), |id| Ok(links.links()?.start(&id)))
        .await
        .ok()
}

async fn control_link<F: Future<Output = bool>>(
    hosts: &Hosts,
    links: &SavedLinks,
    id: &str,
    control: impl FnOnce(&HostLinks, &HostId) -> F,
) -> Result<(), CommandError> {
    let command = with_ssh_host(hosts, id, |id| Ok(control(links.links()?, &id))).await?;
    if command.await {
        Ok(())
    } else {
        Err(CommandError::new(
            ErrorCode::Cancelled,
            "The saved host link retired",
        ))
    }
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum LinkView {
    Idle,
    Connecting,
    Syncing,
    Connected {
        /// Persistent runtimes (`"tmux"`, `"herdr"`) confirmed running by this
        /// connection's host snapshot.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        #[specta(optional)]
        runtimes: Vec<String>,
        /// Unix millisecond timestamp when this connection snapshot was observed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[specta(optional)]
        observed_ms: Option<f64>,
        /// Why the host's Herdr core cannot be used: it runs a protocol or
        /// version outside the supported range (ADR 0044). Absent otherwise.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[specta(optional)]
        herdr_needs_update: Option<String>,
    },
    StateUnavailable {
        reason: String,
    },
    Reconnecting {
        attempt: u32,
        retry_at_ms: f64,
    },
    NeedsAttention {
        reason: String,
        retry_at_ms: Option<f64>,
    },
    Unreachable {
        since_ms: f64,
        reason: String,
    },
    Disabled,
    Removed,
}

#[expect(
    clippy::cast_precision_loss,
    reason = "absolute dates in milliseconds fit a JavaScript number"
)]
fn milliseconds(value: u64) -> f64 {
    value as f64
}

impl From<LinkStatus> for LinkView {
    fn from(status: LinkStatus) -> Self {
        match status {
            LinkStatus::Idle => Self::Idle,
            LinkStatus::Connecting => Self::Connecting,
            LinkStatus::Syncing => Self::Syncing,
            LinkStatus::Connected(snapshot) => {
                let mut runtimes = Vec::new();
                if matches!(snapshot.herdr, HerdrScan::Running { .. }) {
                    runtimes.push("herdr".into());
                }
                if matches!(snapshot.tmux, TmuxSessionScan::Sessions(_)) {
                    runtimes.push("tmux".into());
                }
                let observed_ms = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .and_then(|d| u64::try_from(d.as_millis()).ok())
                    .map(milliseconds);
                let herdr_needs_update = match &snapshot.herdr {
                    HerdrScan::NeedsUpdate { version } => Some(format!(
                        "Herdr {version} needs an update. {}",
                        crate::inventory::HERDR_RANGE
                    )),
                    _ => None,
                };
                Self::Connected {
                    runtimes,
                    observed_ms,
                    herdr_needs_update,
                }
            }
            LinkStatus::StateUnavailable(state) => Self::StateUnavailable {
                reason: state.reason,
            },
            LinkStatus::Reconnecting {
                attempt,
                retry_at_ms,
            } => Self::Reconnecting {
                attempt,
                retry_at_ms: milliseconds(retry_at_ms),
            },
            LinkStatus::NeedsAttention {
                reason,
                retry_at_ms,
            } => Self::NeedsAttention {
                reason,
                retry_at_ms: retry_at_ms.map(milliseconds),
            },
            LinkStatus::Unreachable { since_ms, reason } => Self::Unreachable {
                since_ms: milliseconds(since_ms),
                reason,
            },
            LinkStatus::Disabled => Self::Disabled,
        }
    }
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn link_status(
    hosts: State<'_, Hosts>,
    links: State<'_, Arc<SavedLinks>>,
    id: String,
    on_status: Channel<LinkView>,
) -> Result<u32, CommandError> {
    let generation = links
        .streams
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .generation;
    with_ssh_host(&hosts, &id, |id| {
        let mut streams = links.streams.lock().unwrap_or_else(PoisonError::into_inner);
        if streams.generation != generation {
            return Err(CommandError::new(ErrorCode::Cancelled, "The view reloaded"));
        }
        if let Some(tasks) = streams.tasks.get_mut(&id) {
            tasks.retain(|_, stream| !stream.task.inner().is_finished());
            if tasks.len() >= MAX_STATUS_STREAMS_PER_HOST {
                return Err(CommandError::new(
                    ErrorCode::NotAllowed,
                    "Too many link status subscriptions",
                ));
            }
        }
        let subscription = streams.next_id;
        streams.next_id = subscription.checked_add(1).ok_or_else(|| {
            CommandError::new(ErrorCode::Internal, "Link status id space exhausted")
        })?;
        let mut status = links.links()?.status(&id);
        let channel = on_status.clone();
        let task = tauri::async_runtime::spawn(async move {
            loop {
                let current = status.borrow_and_update().clone();
                if on_status.send(current.into()).is_err() || status.changed().await.is_err() {
                    break;
                }
            }
        });
        streams
            .tasks
            .entry(id)
            .or_default()
            .insert(subscription, StatusStream { task, channel });
        Ok(subscription)
    })
    .await
}

#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn link_status_release(
    links: State<'_, Arc<SavedLinks>>,
    id: String,
    subscription: u32,
) -> Result<(), CommandError> {
    let id = HostId::parse(&id)
        .map_err(|error| CommandError::new(ErrorCode::InvalidArgument, error.to_string()))?;
    let mut streams = links.streams.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(tasks) = streams.tasks.get_mut(&id) {
        if let Some(stream) = tasks.remove(&subscription) {
            stream.task.abort();
        }
        if tasks.is_empty() {
            streams.tasks.remove(&id);
        }
    }
    Ok(())
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn link_reconnect(
    hosts: State<'_, Hosts>,
    links: State<'_, Arc<SavedLinks>>,
    broker: State<'_, Arc<ssh::PromptBroker>>,
    id: String,
    on_prompt: Channel<ssh::PromptRequest>,
) -> Result<(), CommandError> {
    control_link(&hosts, &links, &id, |links, id| {
        links.reconnect(id, ssh::prompter(&broker, on_prompt))
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn link_cancel(
    hosts: State<'_, Hosts>,
    links: State<'_, Arc<SavedLinks>>,
    id: String,
) -> Result<(), CommandError> {
    control_link(&hosts, &links, &id, HostLinks::cancel).await
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn link_disable(
    hosts: State<'_, Hosts>,
    links: State<'_, Arc<SavedLinks>>,
    id: String,
    disabled: bool,
) -> Result<(), CommandError> {
    control_link(&hosts, &links, &id, |links, id| links.disable(id, disabled)).await
}

#[tauri::command]
#[specta::specta]
#[expect(clippy::needless_pass_by_value, reason = "Tauri injects command state")]
pub(crate) fn link_wake(links: State<'_, Arc<SavedLinks>>) {
    links.wake();
}

#[cfg(test)]
mod tests;
