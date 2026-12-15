// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::{fmt::Debug, sync::Arc};

use tauminus_domain::{SessionId, TerminalSize};
use tokio::sync::broadcast;

use super::{
    DeviceView, InputSource, RECENT_OUTPUT, SessionError, SessionLease, SessionManager, lock,
};

type OutputSubscription = (Vec<u8>, broadcast::Receiver<Arc<[u8]>>);

/// Rights of an authenticated transport connection to one host session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceAccess {
    Watch,
    MayTakeControl,
}

/// Supplied by the host transport. The connection number is host-assigned.
/// The implementation checks the authenticated and paired connection and
/// its rights to this session. Unknown and revoked connections return None.
pub trait DeviceAuthorizer: Debug + Send + Sync {
    /// Keep the grant stable through the synchronous callback. Revocation
    /// and a transport's nonblocking write are ordered by the same authority.
    fn with_access(&self, connection: u64, session: SessionId, visit: &mut dyn FnMut(DeviceAccess));

    /// Called once after a session has ended and left the manager. The
    /// transport can drop what it kept for that session, such as grants.
    fn session_ended(&self, _session: SessionId) {}

    fn access(&self, connection: u64, session: SessionId) -> Option<DeviceAccess> {
        let mut access = None;
        self.with_access(connection, session, &mut |grant| access = Some(grant));
        access
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DeviceSessionError {
    #[error("device session access is not authorized")]
    NotAuthorized,
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error(transparent)]
    Output(#[from] broadcast::error::RecvError),
}

/// Live handle kept on the host for one authorized connection to one session.
/// Opening or dropping a view does not take control, change focus in another
/// view, resize the stream or start a process.
#[derive(Debug)]
pub struct DeviceSession {
    sessions: Arc<SessionManager>,
    id: SessionId,
    connection: u64,
    grant: Option<SessionLease>,
    open: Arc<std::sync::Mutex<bool>>,
    output: broadcast::Receiver<Arc<[u8]>>,
}

impl Drop for DeviceSession {
    fn drop(&mut self) {
        *lock(&self.open) = false;
    }
}

/// An authenticated reader of ordered terminal bytes and physical grid changes.
#[derive(Debug)]
pub struct DeviceScreen {
    sessions: Arc<SessionManager>,
    connection: u64,
    session: SessionId,
    frames: broadcast::Receiver<super::ScreenFrame>,
}

impl DeviceScreen {
    /// Replace a lagged receiver with a checkpoint on the same host connection.
    pub fn recover(&mut self) -> Result<super::ScreenSnapshot, DeviceSessionError> {
        let (snapshot, frames) = self
            .sessions
            .subscribe_device_screen(self.connection, self.session)?;
        self.frames = frames;
        Ok(snapshot)
    }

    pub async fn next_frame(&mut self) -> Result<super::ScreenFrame, DeviceSessionError> {
        self.sessions.device_access(self.connection, self.session)?;
        let result = self.frames.recv().await;
        self.sessions.device_access(self.connection, self.session)?;
        Ok(result?)
    }
}

impl SessionManager {
    /// The transport owns the authenticated connection and cancels blocked IO on revocation.
    pub fn attach_device_screen(
        self: &Arc<Self>,
        connection: u64,
        session: SessionId,
    ) -> Result<(super::ScreenSnapshot, DeviceScreen), DeviceSessionError> {
        let (snapshot, frames) = self.subscribe_device_screen(connection, session)?;
        Ok((
            snapshot,
            DeviceScreen {
                sessions: Arc::clone(self),
                connection,
                session,
                frames,
            },
        ))
    }

    fn subscribe_device_screen(
        &self,
        connection: u64,
        session: SessionId,
    ) -> Result<
        (
            super::ScreenSnapshot,
            broadcast::Receiver<super::ScreenFrame>,
        ),
        DeviceSessionError,
    > {
        self.device_access(connection, session)?;
        let subscription = self.subscribe_screen(session);
        self.device_access(connection, session)?;
        Ok(subscription?)
    }

    /// Install the host's connection authorizer once. Until installed the
    /// manager denies all device attachments.
    pub fn set_device_authorizer(
        &self,
        authorizer: Arc<dyn DeviceAuthorizer>,
    ) -> Result<(), Arc<dyn DeviceAuthorizer>> {
        self.device_authorizer.set(authorizer)
    }

    fn device_access(
        &self,
        connection: u64,
        id: SessionId,
    ) -> Result<DeviceAccess, DeviceSessionError> {
        self.device_authorizer
            .get()
            .and_then(|authorizer| authorizer.access(connection, id))
            .ok_or(DeviceSessionError::NotAuthorized)
    }

    /// Attach after the host's transport has authenticated the peer and authorized
    /// this session. Only trusted host code owns a manager; do not expose this
    /// method as a renderer or network command accepting a client-supplied id.
    /// Returns recent terminal bytes followed by a gap-free live subscription.
    pub fn attach_authorized_device(
        self: &Arc<Self>,
        connection: u64,
        id: SessionId,
    ) -> Result<(Vec<u8>, DeviceSession), DeviceSessionError> {
        let (tail, output) = self.subscribe_device_output(connection, id)?;
        Ok((
            tail,
            DeviceSession {
                sessions: Arc::clone(self),
                id,
                connection,
                grant: None,
                open: Arc::new(std::sync::Mutex::new(true)),
                output,
            },
        ))
    }
    /// Reattaches the trusted local desktop to the same live process after its
    /// sink has reported a gap. Start a fresh view from this bounded byte tail
    /// and then read the ordered receiver. This does not grant input control.
    pub fn reattach_local_output(&self, id: SessionId) -> Result<OutputSubscription, SessionError> {
        self.subscribe_output(id)
    }

    fn subscribe_device_output(
        &self,
        connection: u64,
        id: SessionId,
    ) -> Result<OutputSubscription, DeviceSessionError> {
        self.device_access(connection, id)?;
        let subscription = self.subscribe_output(id)?;
        // The connection may close or lose its grant while the history is locked.
        self.device_access(connection, id)?;
        Ok(subscription)
    }

    fn subscribe_output(&self, id: SessionId) -> Result<OutputSubscription, SessionError> {
        let control = self.control(id)?;
        let recent = lock(&control.recent);
        let output = control
            .device_output
            .get_or_init(|| broadcast::channel(64).0)
            .subscribe();
        // An original desktop may already be waiting for an acknowledgement.
        control.acked.notify_one();
        Ok((recent.last(RECENT_OUTPUT), output))
    }
}

impl DeviceSession {
    /// Restarts this view's output at the bounded terminal tail after a gap.
    /// The replacement subscription starts at the end of the returned tail.
    /// Keep the same authenticated handle so recovery neither gives a watcher
    /// control nor discards the current holder's grant.
    pub fn recover_output(&mut self) -> Result<Vec<u8>, DeviceSessionError> {
        let (tail, output) = self
            .sessions
            .subscribe_device_output(self.connection, self.id)?;
        self.output = output;
        Ok(tail)
    }

    /// Each call observes this device's next chunk. On lag, call
    /// [`Self::recover_output`] for a fresh tail. Closing the runtime ends the subscription.
    /// The transport must cancel pending reads on disconnect or revocation.
    /// Dropping the read future consumes no frame.
    pub async fn next_output(&mut self) -> Result<Arc<[u8]>, DeviceSessionError> {
        self.sessions.device_access(self.connection, self.id)?;
        let frame = self.output.recv().await?;
        self.sessions.device_access(self.connection, self.id)?;
        Ok(frame)
    }

    fn may_control(&self) -> Result<(), DeviceSessionError> {
        match self.sessions.device_access(self.connection, self.id)? {
            DeviceAccess::MayTakeControl => Ok(()),
            DeviceAccess::Watch => Err(DeviceSessionError::NotAuthorized),
        }
    }

    /// Handle the explicit Take control action from this authorized connection.
    pub fn take_control(&mut self) -> Result<(), DeviceSessionError> {
        let grant = SessionLease(Arc::new(Some(DeviceView {
            connection: self.connection,
            open: Arc::clone(&self.open),
        })));
        InputSource::Peer(Some(&grant))
            .with_access(self.id, self.sessions.device_authorizer.get(), || {
                self.sessions.set_controller(self.id, Some(grant.clone()))
            })
            .ok_or(DeviceSessionError::NotAuthorized)??;
        self.grant = Some(grant);
        Ok(())
    }

    pub async fn write(&self, data: Vec<u8>) -> Result<(), DeviceSessionError> {
        self.may_control()?;
        Ok(self
            .sessions
            .write_from_peer(self.id, self.grant.as_ref(), data)
            .await?)
    }

    pub async fn resize(&self, size: TerminalSize) -> Result<(), DeviceSessionError> {
        self.may_control()?;
        Ok(self
            .sessions
            .resize_from_peer(self.id, self.grant.as_ref(), size)
            .await?)
    }
}
