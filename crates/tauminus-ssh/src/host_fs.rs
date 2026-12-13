// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use tauminus_app::ports::{
    Answer, BoxFuture, ConnectError, FsError, HostFs, ProjectFs, Prompt, Prompter, SshConnection,
};
use tauminus_app::{Connections, LiveKey, LoginSource};
use tauminus_domain::{HostId, HostRef};
use tokio::task::AbortHandle;
use tokio::time::{Instant, sleep_until};

const IDLE_TIMEOUT: Duration = Duration::from_mins(5);

type HostSlot = tokio::sync::Mutex<Option<Session>>;

struct Session {
    fs: Arc<dyn ProjectFs>,
    connection: Arc<dyn SshConnection>,
    last_used: Instant,
    eviction: AbortHandle,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.eviction.abort();
    }
}

struct NoPrompts;

impl Prompter for NoPrompts {
    fn ask(&self, _prompt: Prompt) -> BoxFuture<'_, Answer> {
        Box::pin(async { Answer::Cancel })
    }
}

/// Routes project files to the local filesystem or to a dedicated SFTP session
/// on a saved host's shared connection.
pub struct SshHostFs {
    local: Arc<dyn ProjectFs>,
    logins: Arc<dyn LoginSource>,
    connections: Arc<Connections>,
    hosts: Mutex<HashMap<HostId, Arc<HostSlot>>>,
}

impl std::fmt::Debug for SshHostFs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshHostFs").finish_non_exhaustive()
    }
}

impl SshHostFs {
    pub fn new(
        local: Arc<dyn ProjectFs>,
        logins: Arc<dyn LoginSource>,
        connections: Arc<Connections>,
    ) -> Self {
        Self {
            local,
            logins,
            connections,
            hosts: Mutex::default(),
        }
    }

    /// Routes a preview exclusively to the captured, authorized connection.
    pub fn captured(
        self: &Arc<Self>,
        key: LiveKey,
        epoch: u64,
        connection: Arc<dyn SshConnection>,
    ) -> Arc<dyn HostFs> {
        Arc::new(CapturedFs {
            shared: Arc::clone(self),
            key,
            epoch,
            connection,
        })
    }

    async fn open_saved(
        &self,
        id: &HostId,
        live_only: bool,
    ) -> Result<Arc<dyn ProjectFs>, FsError> {
        let admitted = self.connections.host_epoch(id);
        let key = self
            .logins
            .live_key(id)
            .await
            .map_err(FsError::Disconnected)?;
        let (key, connection) = if let Some((key, live)) = self
            .connections
            .authorized_saved_target_by(&key, admitted)
            .map_err(|error| FsError::Disconnected(error.to_string()))?
        {
            (key, live.connection)
        } else {
            if live_only {
                return Err(connect_first());
            }
            let login = self.logins.login(id).await.map_err(|error| {
                if error.contains(&tauminus_app::vault::VaultError::Locked.to_string()) {
                    connect_first()
                } else {
                    FsError::Disconnected(error)
                }
            })?;
            let user = login
                .credentials
                .user
                .as_ref()
                .map(|_| login.target.destination.user.clone());
            let key = key
                .with_identity_user(user)
                .map_err(|e| FsError::Disconnected(e.to_string()))?;
            let connection = self
                .connections
                .acquire_in_epoch(&login, Arc::new(NoPrompts), admitted)
                .await
                .map_err(|error| match error {
                    ConnectError::Cancelled => connect_first(),
                    error => FsError::Disconnected(error.to_string()),
                })?;
            (key, connection)
        };
        self.open_authorized(&key, admitted, &connection).await
    }

    async fn open_authorized(
        &self,
        key: &LiveKey,
        admitted: u64,
        connection: &Arc<dyn SshConnection>,
    ) -> Result<Arc<dyn ProjectFs>, FsError> {
        let id = &key.host;
        let validate = || {
            let live = self
                .connections
                .authorized_live_by(key, admitted)
                .map_err(|error| FsError::Disconnected(error.to_string()))?;
            if live.is_some_and(|live| Arc::ptr_eq(&live, connection)) {
                Ok(())
            } else {
                Err(FsError::Disconnected(
                    "The saved host connection changed.".into(),
                ))
            }
        };
        let slot = Arc::clone(
            self.hosts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(id.clone())
                .or_default(),
        );
        let mut cached = slot.lock().await;
        validate()?;
        if let Some(session) = cached.as_mut()
            && Arc::ptr_eq(&session.connection, connection)
            && session.fs.is_open()
            && session.last_used.elapsed() < IDLE_TIMEOUT
        {
            session.last_used = Instant::now();
            return Ok(Arc::clone(&session.fs));
        }
        *cached = None;
        let fs = connection
            .open_project_fs()
            .await
            .map_err(|error| FsError::Disconnected(error.to_string()))?;
        validate()?;
        if !connection.is_open() || !fs.is_open() {
            return Err(FsError::Disconnected(id.to_string()));
        }
        let last_used = Instant::now();
        let eviction = tokio::spawn(evict(
            Arc::downgrade(&slot),
            Arc::clone(connection),
            fs.closed(),
            last_used + IDLE_TIMEOUT,
        ))
        .abort_handle();
        *cached = Some(Session {
            fs: Arc::clone(&fs),
            connection: Arc::clone(connection),
            last_used,
            eviction,
        });
        Ok(fs)
    }
}

struct CapturedFs {
    shared: Arc<SshHostFs>,
    key: LiveKey,
    epoch: u64,
    connection: Arc<dyn SshConnection>,
}

impl HostFs for CapturedFs {
    fn open<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<Arc<dyn ProjectFs>, FsError>> {
        Box::pin(async move {
            if !matches!(host, HostRef::Saved(id) if *id == self.key.host) {
                return Err(FsError::PermissionDenied("Preview host changed".into()));
            }
            self.shared
                .open_authorized(&self.key, self.epoch, &self.connection)
                .await
        })
    }
}

fn connect_first() -> FsError {
    FsError::Disconnected("host requires interactive sign-in; connect to the host first".into())
}

impl HostFs for SshHostFs {
    fn open_live<'a>(
        &'a self,
        host: &'a HostRef,
    ) -> BoxFuture<'a, Result<Arc<dyn ProjectFs>, FsError>> {
        Box::pin(async move {
            match host {
                HostRef::Local => Ok(Arc::clone(&self.local)),
                HostRef::Saved(id) => self.open_saved(id, true).await,
            }
        })
    }
    fn open<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<Arc<dyn ProjectFs>, FsError>> {
        Box::pin(async move {
            match host {
                HostRef::Local => Ok(Arc::clone(&self.local)),
                HostRef::Saved(id) => self.open_saved(id, false).await,
            }
        })
    }
}

async fn evict(
    slot: Weak<HostSlot>,
    connection: Arc<dyn SshConnection>,
    mut fs_closed: BoxFuture<'static, ()>,
    mut deadline: Instant,
) {
    let mut closed = connection.closed();
    loop {
        let disconnected = tokio::select! {
            () = &mut closed => true,
            () = &mut fs_closed => true,
            () = sleep_until(deadline) => false,
        };
        let Some(slot) = slot.upgrade() else { return };
        let mut cached = slot.lock().await;
        let Some(session) = cached.as_ref() else {
            return;
        };
        if session.eviction.id() != tokio::task::id() {
            return;
        }
        deadline = session.last_used + IDLE_TIMEOUT;
        if disconnected || Instant::now() >= deadline {
            *cached = None;
            return;
        }
    }
}

#[cfg(test)]
mod tests;
