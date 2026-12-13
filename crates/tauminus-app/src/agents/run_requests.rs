// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! A run can specify an operation. Its receiver supplies the caller separately.

use std::sync::{Arc, Mutex, Weak};

use tauminus_domain::agent_launch::LaunchToken;
use tauminus_domain::{OrchestrationError, OrchestrationGrant, SessionKey};
use tokio::sync::watch;

use super::{AgentError, AgentSessions, Book};

pub use tauminus_domain::agent_orchestration::request::{RunOperation, RunOutcome};

impl From<&crate::TaskWorktreeError> for RunOutcome {
    fn from(error: &crate::TaskWorktreeError) -> Self {
        match error {
            crate::TaskWorktreeError::CreatedSetup { .. } => Self::SetupIncomplete,
            crate::TaskWorktreeError::CheckoutIncomplete { .. } => Self::CheckoutIncomplete,
            crate::TaskWorktreeError::Interrupted { .. } => Self::Unconfirmed,
            _ => Self::Refused,
        }
    }
}

impl From<&AgentError> for RunOutcome {
    fn from(error: &AgentError) -> Self {
        match error {
            AgentError::Runtime(crate::ports::AgentRuntimeError::MayExist(_))
            | AgentError::Duplicate => Self::Unconfirmed,
            _ => Self::Refused,
        }
    }
}

/// Evidence for one request on the original launch's registered transport.
/// The receiver owns the registration sender and closes it on disconnect.
/// No wire format or public constructor accepts a claimed session or launch.
#[derive(Clone)]
pub struct VerifiedRunCaller {
    sessions: Weak<Mutex<Book>>,
    parent: SessionKey,
    launch: LaunchToken,
    registration: watch::Receiver<()>,
    order: Arc<Mutex<()>>,
    connection: Option<Arc<dyn crate::ports::SshConnection>>,
}

impl std::fmt::Debug for VerifiedRunCaller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VerifiedRunCaller")
            .field("parent", &self.parent)
            .finish_non_exhaustive()
    }
}

impl VerifiedRunCaller {
    pub(crate) fn checkout_scope(
        &self,
        sessions: &AgentSessions,
    ) -> Result<(OrchestrationGrant, Option<String>), OrchestrationError> {
        let book = sessions.book();
        let grant = self.current_grant(sessions, &book)?;
        let folder = book
            .records
            .get(&self.parent)
            .and_then(|row| row.folder.clone());
        Ok((grant.clone(), folder))
    }

    pub(crate) fn ssh_connection(&self) -> Option<&Arc<dyn crate::ports::SshConnection>> {
        self.connection.as_ref()
    }

    #[cfg(all(test, unix))]
    pub(crate) fn with_test_connection(
        mut self,
        connection: Arc<dyn crate::ports::SshConnection>,
    ) -> Self {
        self.connection = Some(connection);
        self
    }

    pub(crate) fn matches_checkout(&self, checkout: &crate::ports::CheckedAgentCheckout) -> bool {
        self.connection
            .as_ref()
            .is_none_or(|c| checkout.uses_connection(c))
    }

    pub(super) fn same_registration(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.order, &other.order)
    }

    pub(super) fn dispatch<T>(
        &self,
        sessions: &Weak<Mutex<Book>>,
        parent: &SessionKey,
        launch: &LaunchToken,
        send: impl FnOnce() -> T,
    ) -> Result<T, crate::ports::Withheld> {
        let _order = self
            .order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !self.sessions.ptr_eq(sessions)
            || self.parent != *parent
            || self.launch != *launch
            || self.registration.has_changed().unwrap_or(true)
            || self.connection.as_ref().is_some_and(|c| !c.is_open())
        {
            return Err(crate::ports::Withheld::Stale);
        }
        Ok(send())
    }

    /// A fresh snapshot for planning. The mutation adapter must still check
    /// this caller and its grant at the point where it dispatches the work.
    pub fn grant(&self, sessions: &AgentSessions) -> Result<OrchestrationGrant, AgentError> {
        Ok(self.current_grant(sessions, &sessions.book())?.clone())
    }

    pub(super) fn current_grant<'a>(
        &self,
        sessions: &AgentSessions,
        book: &'a Book,
    ) -> Result<&'a OrchestrationGrant, OrchestrationError> {
        if !self.sessions.ptr_eq(&Arc::downgrade(&sessions.book))
            || !matches!(self.registration.has_changed(), Ok(false))
            || self.connection.as_ref().is_some_and(|c| !c.is_open())
            || book.by_agent.get(&self.launch) != Some(&self.parent)
            || !book.records.get(&self.parent).is_some_and(|record| {
                record.agent.as_ref() == Some(&self.launch) && !record.state.has_exited()
            })
        {
            return Err(OrchestrationError::NotAuthorized);
        }
        let grant = book
            .orchestration
            .grants
            .get(&self.parent)
            .and_then(Option::as_ref)
            .ok_or(OrchestrationError::NotAuthorized)?;
        if !grant.is_active() {
            return Err(OrchestrationError::Revoked);
        }
        Ok(grant)
    }

    #[cfg(any(test, feature = "testing"))]
    #[must_use]
    pub fn from_test_receiver(
        sessions: &AgentSessions,
        parent: SessionKey,
        launch: LaunchToken,
        registration: watch::Receiver<()>,
    ) -> Self {
        Self {
            sessions: Arc::downgrade(&sessions.book),
            parent,
            launch,
            registration,
            order: Arc::new(Mutex::new(())),
            connection: None,
        }
    }
}

impl super::OrchestrationPermit {
    /// The exact transport that supplied the registered run request.
    pub(crate) fn ssh_connection(&self) -> Option<&Arc<dyn crate::ports::SshConnection>> {
        self.caller.as_ref()?.ssh_connection()
    }
}

/// An operation received from the registered caller. Keep both together
/// while resolving the checkout and applying dispatch-time policy.
#[derive(Debug)]
pub struct RunRequest {
    caller: VerifiedRunCaller,
    operation: RunOperation,
}

impl RunRequest {
    /// Starts the requested worker with the selector and mode from the authenticated
    /// packet, deriving its parent, host, project and folder from backend state.
    pub async fn start_worker(
        &self,
        sessions: &AgentSessions,
        link: Option<crate::ports::AgentLink>,
        mut checkout: crate::projects::OrchestrationCheckout,
    ) -> Result<SessionKey, AgentError> {
        let RunOperation::StartWorker {
            cli,
            requested_mode,
        } = self.operation
        else {
            return Err(OrchestrationError::NotAuthorized.into());
        };
        let grant = self.caller.grant(sessions)?;
        if cli.command().is_none() || checkout.policy.host_binding != grant.host_binding {
            return Err(OrchestrationError::NotAuthorized.into());
        }
        let checked = checkout.take_checked_checkout();
        if !self.caller.matches_checkout(&checked) {
            return Err(OrchestrationError::CrossHostDenied.into());
        }
        let request = super::WorkerStartRequest {
            parent_session: grant.parent_session,
            host: grant.host_id,
            project: grant.project_id,
            cli,
            requested_mode,
            args: Vec::new(),
            executable: None,
            folder: Some(checkout.path.as_str().to_owned()),
        };
        sessions
            .spawn_worker_checked(request, link, Some(checked), Some(&self.caller))
            .await
    }
    #[must_use]
    pub fn caller(&self) -> &VerifiedRunCaller {
        &self.caller
    }

    #[must_use]
    pub fn operation(&self) -> &RunOperation {
        &self.operation
    }
}

impl AgentSessions {
    /// Delivers an operation from a native port fake in composition tests.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_receive_run_operation(
        &self,
        caller: VerifiedRunCaller,
        operation: RunOperation,
    ) -> Result<RunRequest, AgentError> {
        self.receive_run_operation(Some(caller), operation)
    }

    /// Accepts a request only when the receiver supplied evidence for this
    /// session book and a currently granted launch.
    pub(crate) fn receive_run_operation(
        &self,
        caller: Option<VerifiedRunCaller>,
        operation: RunOperation,
    ) -> Result<RunRequest, AgentError> {
        let caller = caller.ok_or(OrchestrationError::NotAuthorized)?;
        caller.current_grant(self, &self.book())?;
        Ok(RunRequest { caller, operation })
    }
}
/// Held only by the original start and the checkout sent down that call.
pub(crate) struct RunCapture {
    ticket: zeroize::Zeroizing<[u8; 16]>,
    channel: Mutex<Option<ConfirmedChannel>>,
}

struct ConfirmedChannel {
    key: SessionKey,
    launch: LaunchToken,
    stream: crate::ports::TerminalStream,
    connection: Arc<dyn crate::ports::SshConnection>,
}

impl Drop for ConfirmedChannel {
    fn drop(&mut self) {
        self.stream.terminator.terminate();
    }
}

impl std::fmt::Debug for RunCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunCapture").finish_non_exhaustive()
    }
}

impl RunCapture {
    pub(crate) fn commitment(&self) -> String {
        crate::ports::sha256_hex(self.ticket.as_slice())
    }

    pub(crate) fn ticket(&self) -> &[u8; 16] {
        &self.ticket
    }

    pub(crate) fn confirmed(
        &self,
        key: SessionKey,
        launch: LaunchToken,
        stream: crate::ports::TerminalStream,
        connection: Arc<dyn crate::ports::SshConnection>,
    ) -> Result<(), AgentError> {
        let mut channel = self
            .channel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let registered = ConfirmedChannel {
            key,
            launch,
            stream,
            connection,
        };
        if channel.is_some() {
            return Err(OrchestrationError::NotAuthorized.into());
        }
        *channel = Some(registered);
        Ok(())
    }
}

/// One outstanding delivery on a native receiver. A dropped reply leaves dispatch unconfirmed.
#[derive(Debug)]
pub struct RunDelivery {
    pub request: RunRequest,
    reply: tokio::sync::oneshot::Sender<RunOutcome>,
}
impl RunDelivery {
    pub fn reply(self, outcome: RunOutcome) {
        let _ = self.reply.send(outcome);
    }
}

/// Only a successful original launch can return this receiver. A recovered
/// pane or a new SSH connection cannot reopen it.
#[derive(Debug)]
pub struct RunReceiver {
    incoming: tokio::sync::mpsc::Receiver<RunDelivery>,
}
impl RunReceiver {
    pub async fn next(&mut self) -> Option<RunDelivery> {
        self.incoming.recv().await
    }
}

struct RegistrationEnd {
    tx: watch::Sender<()>,
    order: Arc<Mutex<()>>,
}
impl Drop for RegistrationEnd {
    fn drop(&mut self) {
        let _guard = self
            .order
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.tx.send_replace(());
    }
}

impl ConfirmedChannel {
    async fn serve(
        &mut self,
        sessions: &AgentSessions,
        caller: &VerifiedRunCaller,
        deliveries: &tokio::sync::mpsc::Sender<RunDelivery>,
    ) {
        use crate::ports::{TerminalEvent, TerminalInput};
        use tauminus_domain::agent_orchestration::request::MAX_RUN_REQUEST;
        let stream = &mut self.stream;
        if stream
            .input
            .send(TerminalInput::Data(vec![b'A']))
            .await
            .is_err()
        {
            return;
        }
        let mut frame = Vec::new();
        loop {
            let chunk = tokio::select! {
                () = deliveries.closed() => return,
                output = stream.events.recv() => match output {
                    Some(TerminalEvent::Output(data)) if !data.is_empty() => data,
                    _ => return,
                },
            };
            if frame.len().saturating_add(chunk.len()) > MAX_RUN_REQUEST + 1 {
                return;
            }
            frame.extend_from_slice(&chunk);
            if frame.last() != Some(&b'\n') {
                continue;
            }
            frame.pop();
            let Some(operation) = RunOperation::parse(&frame) else {
                return;
            };
            frame.clear();
            let (reply, wait) = tokio::sync::oneshot::channel();
            let delivered = sessions
                .receive_run_operation(Some(caller.clone()), operation)
                .is_ok_and(|request| deliveries.try_send(RunDelivery { request, reply }).is_ok());
            let outcome = if delivered {
                tokio::select! {
                    biased;
                    _ = stream.events.recv() => return,
                    answer = wait => answer.unwrap_or(RunOutcome::Unconfirmed),
                    () = deliveries.closed() => return,
                }
            } else {
                RunOutcome::Refused
            };
            if stream
                .input
                .send(TerminalInput::Data(vec![outcome as u8]))
                .await
                .is_err()
            {
                return;
            }
        }
    }
}

impl AgentSessions {
    /// Binds a receiver only when this start's transport returned the confirmed
    /// channel, its immutable launch token and its original SSH connection.
    pub async fn start_with_run_receiver(
        self: &Arc<Self>,
        request: super::StartRequest,
        link: Option<crate::ports::AgentLink>,
        mut checked: crate::ports::CheckedAgentCheckout,
        ticket: [u8; 16],
    ) -> Result<(SessionKey, Option<RunReceiver>), AgentError> {
        if request.orchestration.is_none() {
            return Err(OrchestrationError::NotAuthorized.into());
        }
        let capture = Arc::new(RunCapture {
            ticket: zeroize::Zeroizing::new(ticket),
            channel: Mutex::new(None),
        });
        checked.run_capture = Some(Arc::clone(&capture));
        let key = self.start_in_checkout(request, link, Some(checked)).await?;
        let Some(mut channel) = capture
            .channel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return Ok((key, None));
        };
        let (tx, registration) = watch::channel(());
        let order = Arc::new(Mutex::new(()));
        let caller = VerifiedRunCaller {
            sessions: Arc::downgrade(&self.book),
            parent: key.clone(),
            launch: channel.launch.clone(),
            registration,
            order: Arc::clone(&order),
            connection: Some(Arc::clone(&channel.connection)),
        };
        {
            let mut book = self.book();
            if channel.key != key || caller.current_grant(self, &book).is_err() {
                return Err(OrchestrationError::NotAuthorized.into());
            }
            book.orchestration
                .receivers
                .insert(key.clone(), caller.registration.clone());
        }
        let end = RegistrationEnd { tx, order };
        let (deliveries, incoming) = tokio::sync::mpsc::channel(1);
        let sessions = Arc::clone(self);
        tokio::spawn(async move {
            channel.serve(&sessions, &caller, &deliveries).await;
            drop(end);
        });
        Ok((key, Some(RunReceiver { incoming })))
    }
}
