// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Attach, create, rename and end by key (spec 6.4, 10-R2, ADR 0044).
//!
//! Every action is check, then act, and the act repeats the check inside the
//! server's own queue ([`verified_tmux_attach`], [`Guarded`]). A server that
//! restarts between the two answers `MISMATCH` and nothing happens.
//!
//! Open keys: one client holds a key at a time. [`TmuxSessions::attach`]
//! claims the key before it connects, so two attaches that overlap cannot
//! both open a client, and a key whose client ended is free again without
//! anyone telling the table. Each claim and lookup is O(1).

use super::*;
use crate::ports::SshConnection;

/// What holds a key.
#[derive(Debug, Clone, Copy)]
pub(super) enum Slot {
    /// An attach is under way: the claim that started it.
    Opening(u64),
    Control(ControlId),
    Pty(SessionId),
}

/// An attach to ask for.
#[derive(Debug, Clone)]
pub struct AttachRequest {
    pub key: SessionKey,
    /// The creation second kept beside the key, `None` only for a session
    /// this run created.
    pub witness: Option<u64>,
    pub size: TerminalSize,
}

/// How an attached session reaches the view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachedHow {
    /// A control client: the view shows each window's pane with
    /// `attach_pane`.
    Control(Opened),
    /// tmux's own client: one session streams to the sink given to attach.
    Pty(SessionId),
}

/// A session attached, with the key and witness the host just confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attached {
    pub key: SessionKey,
    pub witness: u64,
    pub how: AttachedHow,
}

/// What an End did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndOutcome {
    /// The server ran the kill. The record stays until a scan confirms.
    Requested,
    /// No server runs: the session is gone, and this call killed nothing.
    AlreadyGone,
}

/// A held claim on a key. Dropped before [`Claim::finish`], it frees the key:
/// a failed or cancelled attach leaves nothing behind.
struct Claim<'a> {
    owner: &'a TmuxSessions,
    key: SessionKey,
    token: u64,
    settled: bool,
}

impl Claim<'_> {
    fn finish(mut self, slot: Slot) {
        lock(&self.owner.open).insert(self.key.clone(), slot);
        self.settled = true;
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        let mut open = lock(&self.owner.open);
        if matches!(open.get(&self.key), Some(Slot::Opening(t)) if *t == self.token) {
            open.remove(&self.key);
        }
    }
}

/// The first bytes of a PTY attach decide it: tmux prints `MISMATCH` and
/// exits when the guard fails, and a client that attached starts with an
/// escape sequence. Only this many bytes are held back to tell them apart.
const DECIDING: &[u8] = b"MISMATCH";

/// Starts every escape sequence.
const ESC: u8 = 0x1b;

/// The byte after `ESC` in a sequence: an intermediate or a final byte.
const SEQUENCE_INTRO: std::ops::RangeInclusive<u8> = 0x20..=0x7e;

impl TmuxSessions {
    fn is_live(&self, slot: Slot) -> bool {
        match slot {
            Slot::Opening(_) => true,
            Slot::Control(id) => lock(&self.controls)
                .get(&id)
                .is_some_and(|c| !c.outgoing.is_closed()),
            Slot::Pty(id) => self.sessions.meta(id).is_ok(),
        }
    }

    /// Takes `key` for one attach, or says it is held. A held slot whose
    /// client ended counts as free. O(1).
    fn claim(&self, key: &SessionKey) -> Result<Claim<'_>, TmuxError> {
        let mut open = lock(&self.open);
        if let Some(slot) = open.get(key).copied() {
            if self.is_live(slot) {
                return Err(TmuxError::AlreadyOpen);
            }
            open.remove(key);
        }
        let token = self.claims.fetch_add(1, Ordering::Relaxed);
        open.insert(key.clone(), Slot::Opening(token));
        Ok(Claim {
            owner: self,
            key: key.clone(),
            token,
            settled: false,
        })
    }

    /// Whether a client holds `key` now.
    #[must_use]
    pub fn is_open(&self, key: &SessionKey) -> bool {
        lock(&self.open)
            .get(key)
            .copied()
            .is_some_and(|slot| self.is_live(slot))
    }

    /// Attaches the session `request.key` names, after the host's server
    /// confirmed its instance, its id and its creation second. Control mode
    /// when the session allows it, else tmux's own client on a PTY that
    /// streams to `sink`; the choice is made again at every attach.
    ///
    /// Never runs `new-session`. A key that is open already is refused with
    /// [`TmuxError::AlreadyOpen`] before any channel opens.
    ///
    /// # Errors
    /// [`TmuxError::Changed`] when the instance, the id or the witness differ,
    /// [`TmuxError::CheckFailed`] when the host could not be asked.
    #[expect(clippy::too_many_arguments, reason = "one attach, one connection")]
    pub async fn attach(
        &self,
        dial: DialPermit<'_>,
        login: &Login,
        request: AttachRequest,
        prompter: Arc<dyn Prompter>,
        topology: impl TopologySink,
        sink: impl OutputSink,
        access: &SshHosts,
    ) -> Result<Attached, TmuxError> {
        if request.key.host != HostRef::Saved(login.host.clone()) {
            return Err(TmuxError::WrongHost);
        }
        let claim = self.claim(&request.key)?;
        let revoked = dial.revoked();
        let connection = dial
            .connect(login, prompter, Arc::clone(&login.credentials), false)
            .await?;
        let attach = self.attach_on(&connection, login, request, topology, sink, access);
        tokio::select! {
            biased;
            () = revoked => Err(ConnectError::HostDisabled.into()),
            () = login.sign_in_changed() => Err(ConnectError::LoginChanged.into()),
            result = attach => {
                let attached = result?;
                claim.finish(match &attached.how {
                    AttachedHow::Control(opened) => Slot::Control(opened.control),
                    AttachedHow::Pty(session) => Slot::Pty(*session),
                });
                Ok(attached)
            }
        }
    }

    /// Makes a detached session and attaches it. Never `-A`: a name that
    /// exists fails with [`TmuxError::NameTaken`].
    ///
    /// # Errors
    /// [`TmuxError::TooOld`] before tmux 3.2, [`TmuxError::NameTaken`], and
    /// the errors of [`attach`](Self::attach).
    #[expect(clippy::too_many_arguments, reason = "one create, one connection")]
    pub async fn create(
        &self,
        dial: DialPermit<'_>,
        login: &Login,
        name: &SessionName,
        folder: Option<&str>,
        token: &str,
        size: TerminalSize,
        prompter: Arc<dyn Prompter>,
        topology: impl TopologySink,
        sink: impl OutputSink,
        access: &SshHosts,
    ) -> Result<Attached, TmuxError> {
        // A request the host would refuse goes nowhere, not even to look.
        crate::host_access::check_create_request(token, folder)?;
        let revoked = dial.revoked();
        let connection = dial
            .connect(login, prompter, Arc::clone(&login.credentials), false)
            .await?;
        // Set once the host confirmed the session exists. Every failure after
        // that point carries it, so a retry attaches and never creates again.
        let made: StdMutex<Option<TmuxSessionIdentity>> = StdMutex::new(None);
        let create = async {
            // Before anything is made, look for what an earlier try with this
            // token made and lost the reply of: a session that exists is
            // attached, and only one verified absent is created. A host that
            // cannot be asked gives an error and no create.
            let found = access
                .find_created_tmux_session(&login.host, &connection, name, token)
                .await?;
            let identity = match found {
                Some(identity) => identity,
                None => match access
                    .create_tmux_session(&login.host, &connection, name, folder, token)
                    .await
                {
                    Ok(identity) => identity,
                    // The reply was lost or cannot be read: the session may
                    // exist. Ask again; what cannot be settled stays the error.
                    Err(error @ (TmuxError::CheckFailed(_) | TmuxError::Refused(_))) => {
                        match access
                            .find_created_tmux_session(&login.host, &connection, name, token)
                            .await
                        {
                            Ok(Some(identity)) => identity,
                            _ => return Err(error),
                        }
                    }
                    Err(error) => return Err(error),
                },
            };
            *lock(&made) = Some(identity.clone());
            let claim = self.claim(&identity.key)?;
            let request = AttachRequest {
                key: identity.key,
                witness: Some(identity.created_seconds),
                size,
            };
            let attached = self
                .attach_on(&connection, login, request, topology, sink, access)
                .await?;
            claim.finish(match &attached.how {
                AttachedHow::Control(opened) => Slot::Control(opened.control),
                AttachedHow::Pty(session) => Slot::Pty(*session),
            });
            Ok(attached)
        };
        let result = tokio::select! {
            biased;
            () = revoked => Err(ConnectError::HostDisabled.into()),
            () = login.sign_in_changed() => Err(ConnectError::LoginChanged.into()),
            result = create => result,
        };
        match (result, lock(&made).take()) {
            (Err(cause), Some(identity)) => Err(TmuxError::Created {
                key: identity.key,
                witness: identity.created_seconds,
                cause: Box::new(cause),
            }),
            (result, _) => result,
        }
    }

    /// Renames the session in the server that holds it. The server evaluates
    /// the key and the witness, so another session never takes the name.
    ///
    /// # Errors
    /// [`TmuxError::Changed`] with [`Change::Mismatch`] when the guard failed,
    /// [`TmuxError::Unconfirmed`] when the answer is not one of the documented
    /// ones.
    #[expect(clippy::too_many_arguments, reason = "one rename, one connection")]
    pub async fn rename(
        &self,
        dial: DialPermit<'_>,
        login: &Login,
        key: &SessionKey,
        witness: u64,
        name: SessionName,
        prompter: Arc<dyn Prompter>,
        access: &SshHosts,
    ) -> Result<(), TmuxError> {
        let acted = self
            .guarded(
                dial,
                login,
                key,
                witness,
                Guarded::Rename(name),
                prompter,
                access,
            )
            .await?;
        match acted {
            Acted::Done => Ok(()),
            Acted::Mismatch => Err(TmuxError::Changed(Change::Mismatch)),
            Acted::NoServer => Err(TmuxError::Changed(Change::NotRunning)),
            Acted::Unclear => Err(TmuxError::Unconfirmed),
        }
    }

    /// Ends the session in the server that holds it, bound to the verified
    /// instance and witness, in one invocation. A call whose outcome is not
    /// one of the documented ones is never repeated: the view shows "not
    /// confirmed" and a scan decides.
    ///
    /// # Errors
    /// [`TmuxError::Changed`] with [`Change::Mismatch`]: nothing was ended.
    /// [`TmuxError::Unconfirmed`]: the command may or may not have run.
    pub async fn end(
        &self,
        dial: DialPermit<'_>,
        login: &Login,
        key: &SessionKey,
        witness: u64,
        prompter: Arc<dyn Prompter>,
        access: &SshHosts,
    ) -> Result<EndOutcome, TmuxError> {
        let acted = self
            .guarded(dial, login, key, witness, Guarded::End, prompter, access)
            .await?;
        match acted {
            Acted::Done => Ok(EndOutcome::Requested),
            Acted::NoServer => Ok(EndOutcome::AlreadyGone),
            Acted::Mismatch => Err(TmuxError::Changed(Change::Mismatch)),
            Acted::Unclear => Err(TmuxError::Unconfirmed),
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one guarded command on one lease"
    )]
    async fn guarded(
        &self,
        dial: DialPermit<'_>,
        login: &Login,
        key: &SessionKey,
        witness: u64,
        action: Guarded,
        prompter: Arc<dyn Prompter>,
        access: &SshHosts,
    ) -> Result<Acted, TmuxError> {
        if key.host != HostRef::Saved(login.host.clone()) {
            return Err(TmuxError::WrongHost);
        }
        let revoked = dial.revoked();
        let connection = dial
            .connect(login, prompter, Arc::clone(&login.credentials), false)
            .await?;
        let identity = TmuxSessionIdentity {
            key: key.clone(),
            created_seconds: witness,
        };
        tokio::select! {
            biased;
            () = revoked => Err(ConnectError::HostDisabled.into()),
            () = login.sign_in_changed() => Err(ConnectError::LoginChanged.into()),
            acted = access.run_guarded_tmux(&login.host, &connection, &identity, &action) => acted,
        }
    }

    async fn attach_on(
        &self,
        connection: &Arc<dyn SshConnection>,
        login: &Login,
        request: AttachRequest,
        topology: impl TopologySink,
        sink: impl OutputSink,
        access: &SshHosts,
    ) -> Result<Attached, TmuxError> {
        let probe = access
            .probe_tmux_session(&login.host, connection, &request.key, request.witness)
            .await?;
        let (key, created) = (request.key.clone(), probe.created);
        match self
            .attach_probed(connection, login, request, probe, topology, sink)
            .await
        {
            Err(
                error @ (TmuxError::AttachUnavailable(_)
                | TmuxError::Ended
                | TmuxError::NotStarted
                | TmuxError::Changed(Change::Mismatch)),
            ) => {
                // The client did not come up after a probe that found the
                // session. Ask once more: only a server that is gone, or not
                // the same, or a session that ended, is evidence of that.
                // Anything the check cannot settle stays the plain failure
                // and offers Try again.
                match access
                    .probe_tmux_session(&login.host, connection, &key, Some(created))
                    .await
                {
                    Err(
                        evidence @ TmuxError::Changed(
                            Change::NotRunning
                            | Change::Gone
                            | Change::InstanceChanged
                            | Change::WitnessChanged,
                        ),
                    ) => Err(evidence),
                    _ => Err(error),
                }
            }
            other => other,
        }
    }

    async fn attach_probed(
        &self,
        connection: &Arc<dyn SshConnection>,
        login: &Login,
        request: AttachRequest,
        probe: tauminus_domain::Probe,
        topology: impl TopologySink,
        sink: impl OutputSink,
    ) -> Result<Attached, TmuxError> {
        let identity = TmuxSessionIdentity {
            key: request.key.clone(),
            created_seconds: probe.created,
        };
        let utf8 = login.target.session.encoding == Encoding::Utf8;
        let attached = |how| Attached {
            key: request.key.clone(),
            witness: probe.created,
            how,
        };
        if choose_path(probe.version, utf8, &probe.window_panes) == AttachPath::Control {
            let command = verified_tmux_attach(&identity, Attach::Control).ok_or_else(|| {
                TmuxError::CheckFailed("The session identity is not a tmux one.".into())
            })?;
            let stream = tokio::time::timeout(ANSWER, connection.open_control(&command))
                .await
                .map_err(|_| TmuxError::CheckFailed("The host did not answer.".into()))??;
            match self
                .open_client(login, request.size, topology, stream, true)
                .await
            {
                Ok(opened) => return Ok(attached(AttachedHow::Control(opened))),
                // A window was split, or tmux changed its mind about the
                // version, between the probe and the attach: the session
                // opens with tmux's own client, again verified.
                Err(TmuxError::Split | TmuxError::Version(_)) => {}
                Err(error) => return Err(error),
            }
        }
        let command = verified_tmux_attach(&identity, Attach::Pty { utf8 }).ok_or_else(|| {
            TmuxError::CheckFailed("The session identity is not a tmux one.".into())
        })?;
        let slot = self.sessions.reserve()?;
        let mut options = login.target.session.clone();
        options.command = Some(command);
        let stream = tokio::time::timeout(ANSWER, connection.open_shell(request.size, &options))
            .await
            .map_err(|_| TmuxError::CheckFailed("The host did not answer.".into()))??;
        let stream = confirm_client(stream).await?;
        let session = self.sessions.attach(
            slot,
            stream,
            sink,
            SessionMeta {
                kind: SessionKind::Ssh,
                host: Some(login.saved()),
                transfers: false,
            },
        );
        Ok(attached(AttachedHow::Pty(session)))
    }
}

/// Ends a stream that was never handed on.
struct Unconfirmed(Option<Box<dyn Terminator>>);

impl Drop for Unconfirmed {
    fn drop(&mut self) {
        if let Some(terminator) = self.0.take() {
            terminator.terminate();
        }
    }
}

/// Waits for the first bytes of a tmux client on a PTY. Only an escape
/// sequence confirms an attach; `MISMATCH` is a failed guard and any other
/// first output is a failure. Output after the decision goes on
/// to the view untouched, and the held bytes go first. Holds back at most
/// `DECIDING.len()` bytes; costs O(1).
///
/// # Errors
/// [`Change::Mismatch`] for `MISMATCH`, [`TmuxError::AttachUnavailable`] for
/// a stream that ends, stays silent or starts with anything but an escape
/// sequence.
async fn confirm_client(stream: TerminalStream) -> Result<TerminalStream, TmuxError> {
    let TerminalStream {
        input,
        mut events,
        terminator,
    } = stream;
    let guard = Unconfirmed(Some(terminator));
    let mut held: Vec<u8> = Vec::new();
    loop {
        let event = tokio::time::timeout(ANSWER, events.recv())
            .await
            .map_err(|_| TmuxError::AttachUnavailable("tmux did not answer.".into()))?;
        match event {
            Some(TerminalEvent::Output(bytes)) => {
                held.extend_from_slice(&bytes);
                let seen = held.len().min(DECIDING.len());
                if held[..seen] == DECIDING[..seen] {
                    if held.len() >= DECIDING.len() {
                        return Err(TmuxError::Changed(Change::Mismatch));
                    }
                    continue;
                }
                // Positive confirmation only: a client that attached starts
                // by setting up the terminal, which is an escape sequence.
                // Any other first output is a diagnostic, such as a server
                // that exited after the probe, and is never an attach.
                match held.as_slice() {
                    [ESC] => {}
                    [ESC, intro, ..] if SEQUENCE_INTRO.contains(intro) => break,
                    _ => {
                        return Err(TmuxError::AttachUnavailable(
                            "tmux did not attach the session.".into(),
                        ));
                    }
                }
            }
            Some(TerminalEvent::Lost) => return Err(TmuxError::Connect(ConnectError::Cancelled)),
            // Nothing, or a cut `MISM`: not an answer.
            Some(TerminalEvent::Exited { .. }) | None => {
                return Err(TmuxError::AttachUnavailable(
                    "tmux ended before it attached.".into(),
                ));
            }
        }
    }
    // Decided: the held bytes first, then everything after.
    let mut guard = guard;
    let terminator = guard.0.take();
    let (forward, relayed) = mpsc::channel(64);
    tokio::spawn(async move {
        if forward.send(TerminalEvent::Output(held)).await.is_err() {
            return;
        }
        while let Some(event) = events.recv().await {
            if forward.send(event).await.is_err() {
                return;
            }
        }
    });
    Ok(TerminalStream {
        input,
        events: relayed,
        terminator: terminator.unwrap_or_else(|| Box::new(NoTerminator)),
    })
}

struct NoTerminator;

impl Terminator for NoTerminator {
    fn terminate(&self) {}
}
