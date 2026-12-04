// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use tauminus_app::ports::{
    Answer, BoxFuture, ConnectError, FsError, HostFs, ProjectFs, Prompt, Prompter, SshConnection,
};
use tauminus_app::{Connections, LoginSource};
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

    async fn open_saved(&self, id: &HostId) -> Result<Arc<dyn ProjectFs>, FsError> {
        let admitted = self.connections.host_epoch(id);
        let key = self
            .logins
            .live_key(id)
            .await
            .map_err(FsError::Disconnected)?;
        let connection = if let Some(live) = self
            .connections
            .authorized_live_by(&key, admitted)
            .map_err(|error| FsError::Disconnected(error.to_string()))?
        {
            live
        } else {
            let login = self.logins.login(id).await.map_err(|error| {
                if error.contains(&tauminus_app::vault::VaultError::Locked.to_string()) {
                    connect_first()
                } else {
                    FsError::Disconnected(error)
                }
            })?;
            self.connections
                .acquire_in_epoch(&login, Arc::new(NoPrompts), admitted)
                .await
                .map_err(|error| match error {
                    ConnectError::Cancelled => connect_first(),
                    error => FsError::Disconnected(error.to_string()),
                })?
        };
        let slot = Arc::clone(
            self.hosts
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(id.clone())
                .or_default(),
        );
        let mut cached = slot.lock().await;
        self.connections
            .check_authorized(&key, admitted)
            .map_err(|error| FsError::Disconnected(error.to_string()))?;
        if !connection.is_open() {
            return Err(FsError::Disconnected(id.to_string()));
        }
        if let Some(session) = cached.as_mut()
            && Arc::ptr_eq(&session.connection, &connection)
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
        self.connections
            .check_authorized(&key, admitted)
            .map_err(|error| FsError::Disconnected(error.to_string()))?;
        if !connection.is_open() || !fs.is_open() {
            return Err(FsError::Disconnected(id.to_string()));
        }
        let last_used = Instant::now();
        let eviction = tokio::spawn(evict(
            Arc::downgrade(&slot),
            Arc::clone(&connection),
            fs.closed(),
            last_used + IDLE_TIMEOUT,
        ))
        .abort_handle();
        *cached = Some(Session {
            fs: Arc::clone(&fs),
            connection,
            last_used,
            eviction,
        });
        Ok(fs)
    }
}

fn connect_first() -> FsError {
    FsError::Disconnected("host requires interactive sign-in; connect to the host first".into())
}

impl HostFs for SshHostFs {
    fn open<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<Arc<dyn ProjectFs>, FsError>> {
        Box::pin(async move {
            match host {
                HostRef::Local => Ok(Arc::clone(&self.local)),
                HostRef::Saved(id) => self.open_saved(id).await,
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
