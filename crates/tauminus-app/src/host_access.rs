// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Saved hosts for the Projects use case: [`HostExec`] and [`HostFolders`]
//! over the SSH connection the other features share, and a router that
//! sends This computer to a local adapter and a saved host to this one.
//!
//! The login is the same as for a shell: the host's group settings and
//! identity. A folder lookup (family, home, list, check) uses a connection
//! that is already open and never logs in, so opening the dialog on a host
//! that is not connected asks nothing of it and says "not connected".
//! [`SshHosts::connect`] is the one way in: the dialog's Reconnect button
//! calls it with the view's prompter, which can ask for a password. A
//! connection it opens is held while it is used and dropped after
//! [`HOLD_IDLE`] without use. A command run without `live_only` still logs
//! in without asking; no project code runs commands that way.
//!
//! Limit: a terminal opens its own connection (see `connections.rs`), and
//! the project adapter only reuses a live one for the same login. A host
//! that asks for an interactive password or a one-time code can therefore
//! still fail here while a terminal to it is open, because the prompt is
//! declined and the terminal's connection is not shared.
//!
//! Channel opens are the one thing a deadline cannot cancel. Cutting the
//! SSH library's open half way can leave a channel the server confirms late
//! without a handle, holding one of the connection's session slots for as
//! long as the connection lives (and Files or Forwards may hold it for
//! days). So an open runs in a task that owns it to the end, and the slot is
//! an owned permit held until the channel is closed. Opening and running
//! are separate steps ([`ControlChannel`]): a channel that arrives after
//! the caller left is closed without any command sent. A dead peer can hold
//! at most [`OPENS_PER_HOST`] such tasks, and the next open fails at once
//! with `Unreachable`. The other choice, a connection of its own that the
//! deadline closes, was not taken: it would cost a login (and a prompt) per
//! project call.
//!
//! Every call is bounded as a whole. One deadline covers the login, the
//! discovery of the host's OS, the channel open and the command, so a stalled
//! step cannot hold the caller: a folder check, a listing and a family
//! lookup give up after 15 s with [`FolderProblem::TimedOut`], a command
//! after its own `timeout` with `TimedOut`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::Duration;

use tokio::time::Instant;

use tauminus_domain::{
    HostId, HostPath, HostRef, OsFamily, UserName, family_of_login_dir, from_sftp_path,
    to_sftp_path,
};

use crate::connections::{Connections, LiveKey, Login};
use crate::host_links::{HerdrScan, JournalCursor};
use crate::hosts::HostBook;
use crate::ports::{
    BoxFuture, ConnectError, ControlChannel, EntryKind, ExecError, ExecOutput, ExecRequest,
    FolderProblem, FolderScan, HostExec, HostFolders, Prompter, RemoteEntry, SftpError, SftpPort,
    SshConnection, SubFolder, TerminalEvent, TerminalStream,
};
use crate::vault::Vault;
use tokio::sync::{Semaphore, oneshot, watch};

/// Channel opens that may be outstanding on one host at once. An open that
/// the caller gave up on keeps its slot until the server answers and the
/// channel is closed. A further open fails at once instead of waiting.
const OPENS_PER_HOST: usize = 4;
/// The open slots of one connection, with the connection they belong to.
struct Opens {
    connection: Weak<dyn SshConnection>,
    slots: Arc<Semaphore>,
}

/// Whether two handles are the same connection (data address, not vtable).
fn same_connection(a: &Arc<dyn SshConnection>, b: &Arc<dyn SshConnection>) -> bool {
    std::ptr::eq(Arc::as_ptr(a).cast::<()>(), Arc::as_ptr(b).cast::<()>())
}

/// How long a folder check may take in all.
const PROBE_TIMEOUT: Duration = Duration::from_secs(15);
/// Symbolic links one listing follows (one `stat` each), and how many of
/// those stats run at once on the SFTP session. Links past it are left out
/// and the listing is reported incomplete.
const MAX_LINKS: usize = 256;
const LINK_STATS: usize = 16;
/// What the folder check script prints: the folder can be entered and read.
const CHECK_OK: &str = "tauminus-folder-check:ok";
/// What it prints when `cd` into the folder fails.
const CHECK_NO_SEARCH: &str = "tauminus-folder-check:no-search";
/// What it prints when the folder can be entered but not read.
const CHECK_NO_READ: &str = "tauminus-folder-check:no-read";
/// How long a connection this adapter opened stays open without use.
pub(crate) const HOLD_IDLE: Duration = Duration::from_secs(300);

/// A connection this adapter keeps open, and when it was last used.
struct Held {
    connection: Arc<dyn SshConnection>,
    used: Instant,
}

/// The account a connection logs in as, read once with `id`: what decides
/// whether it may open a folder from its mode bits.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Account {
    uid: u32,
    groups: Vec<u32>,
}

/// Resolves a saved host to a login. The desktop's implementation reads the
/// host book and the vault; tests give a fixed one.
pub trait LoginSource: Send + Sync + 'static {
    fn login<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Login, String>>;

    /// Finds the host's live connection without reading login credentials
    /// or resetting vault idle time.
    fn live_key<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<LiveKey, String>>;
}

/// The logins of the host book, with the vault's identities.
pub struct BookLogins {
    pub book: Arc<HostBook>,
    pub vault: Arc<Vault>,
    /// The name `ssh` would log in as when a host gives none; `None` when
    /// unknown.
    pub local_user: Option<UserName>,
    /// Asked before an identity's credentials are read.
    pub gate: Option<Arc<dyn crate::connections::LoginGate>>,
}

impl std::fmt::Debug for BookLogins {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BookLogins").finish_non_exhaustive()
    }
}

impl LoginSource for BookLogins {
    fn login<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<Login, String>> {
        Box::pin(async move {
            let user = self
                .local_user
                .as_ref()
                .ok_or_else(|| "the local user name is unknown".to_owned())?;
            Login::resolve_gated(&self.book, &self.vault, host, user, self.gate.as_deref())
                .await
                .map_err(|e| e.to_string())
        })
    }

    fn live_key<'a>(&'a self, host: &'a HostId) -> BoxFuture<'a, Result<LiveKey, String>> {
        Box::pin(async move {
            let user = self
                .local_user
                .as_ref()
                .ok_or_else(|| "the local user name is unknown".to_owned())?;
            LiveKey::resolve(&self.book, host, user)
                .await
                .map_err(|e| e.to_string())
        })
    }
}

struct SnapshotEnv {
    home: String,
    uid: u32,
    runtime_dir: Option<String>,
    config_home: String,
    state_home: String,
}

/// Why a lease could not be taken. `binding` is that of the login the attempt resolved,
/// or `None` when the login itself could not be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseFailure {
    pub binding: Option<String>,
    /// A code with a fixed message: nothing the host or the connection said is kept.
    pub reason: crate::preflight::Reason,
}

/// One explicitly requested preflight, pinned to its authorized SSH lease.
pub struct PreflightLease {
    host: HostRef,
    connection: Arc<dyn SshConnection>,
    slots: Arc<Semaphore>,
    pub family: OsFamily,
    pub binding: String,
    /// `user@host:port` of the login the link was made for. No secret is in it.
    pub endpoint: String,
}
impl std::fmt::Debug for PreflightLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreflightLease")
            .field("host", &self.host)
            .finish_non_exhaustive()
    }
}
impl PreflightLease {
    async fn run_lease(
        &self,
        host: &HostRef,
        request: ExecRequest,
        sink: Option<crate::ports::ExecSink<'_>>,
        stop: Option<crate::ports::StopSignal>,
        dispatch: Option<crate::ports::Dispatch>,
    ) -> Result<Sent, ExecError> {
        if host != &self.host {
            return Err(ExecError::Unreachable(
                "preflight lease belongs to another host".into(),
            ));
        }
        if self.family == OsFamily::Windows {
            return Err(ExecError::Spawn(
                "Windows SSH login shell is unsupported".into(),
            ));
        }
        // The fixed scripts hold newlines; the channel carries them as one plain word.
        let mut request = request;
        request.argv = crate::preflight::wire_argv(&request.argv);
        let command = remote_command(&request)?;
        tokio::time::timeout(
            request.timeout,
            run_command_stoppable(
                &self.slots,
                OpenClass::Regular,
                &self.connection,
                &command,
                request.max_output,
                request.timeout,
                sink,
                stop,
                dispatch,
                None,
            ),
        )
        .await
        .unwrap_or(Err(ExecError::TimedOut))
    }
}

impl HostExec for PreflightLease {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            self.run_lease(host, request, None, None, None)
                .await
                .and_then(Sent::finished)
        })
    }

    fn run_streaming<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
        sink: crate::ports::ExecSink<'a>,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            self.run_lease(host, request, Some(sink), None, None)
                .await
                .and_then(Sent::finished)
        })
    }

    /// The channel is asked to end on a stop request. The stop is confirmed only when the
    /// channel then reports the exit of the command; a channel that merely closes is not proof.
    fn run_stoppable<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
        sink: crate::ports::ExecSink<'a>,
        stop: crate::ports::StopSignal,
        _escalate: bool,
        dispatch: crate::ports::Dispatch,
    ) -> BoxFuture<'a, Result<crate::ports::Run, ExecError>> {
        Box::pin(async move {
            let sent = self
                .run_lease(host, request, Some(sink), Some(stop), Some(dispatch))
                .await?;
            Ok(match sent {
                Sent::Ran(_, Some(confirmed)) => crate::ports::Run::Stopped { confirmed },
                Sent::Ran(output, None) => crate::ports::Run::Finished(output),
                Sent::Declined => crate::ports::Run::NotSent,
            })
        })
    }
}

impl crate::preflight::HostBindings for SshHosts {
    fn current<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<Option<String>, String>> {
        Box::pin(async move {
            match host {
                HostRef::Local => Ok(None),
                HostRef::Saved(id) => self
                    .logins
                    .login(id)
                    .await
                    .map(|login| Some(crate::preflight::login_binding(&login))),
            }
        })
    }
}

impl SnapshotEnv {
    fn parse(bytes: &[u8]) -> Result<Self, ExecError> {
        let unavailable =
            || ExecError::Spawn("Could not determine the saved host's state paths".into());
        let text = std::str::from_utf8(bytes).map_err(|_| unavailable())?;
        let [home, runtime, config, state, uid] = text
            .split('\0')
            .collect::<Vec<_>>()
            .try_into()
            .map_err(|_| unavailable())?;
        let path = |value: &str| {
            if value.is_empty() {
                Ok(None)
            } else if value.starts_with('/')
                && value.len() <= 4096
                && !value.chars().any(char::is_control)
            {
                Ok(Some(value.to_owned()))
            } else {
                Err(unavailable())
            }
        };
        let home = path(home)?.ok_or_else(unavailable)?;
        let uid = uid
            .strip_suffix('\n')
            .and_then(|text| text.parse().ok())
            .ok_or_else(unavailable)?;
        Ok(Self {
            runtime_dir: path(runtime)?,
            config_home: path(config)?
                .unwrap_or_else(|| format!("{}/.config", home.trim_end_matches('/'))),
            state_home: path(state)?
                .unwrap_or_else(|| format!("{}/.local/state", home.trim_end_matches('/'))),
            home,
            uid,
        })
    }
}

/// Why [`SshHosts::connect`] did not log in.
#[derive(Debug, thiserror::Error)]
pub enum HostLoginError {
    /// The saved host cannot be turned into a login: gone, or under review.
    #[error("{0}")]
    Login(String),
    #[error(transparent)]
    Connect(#[from] ConnectError),
}

/// Runs argvs and looks at folders on saved hosts. Answers
/// [`ExecError::Unreachable`] and [`FolderProblem::Unreachable`] for This
/// computer: the router never sends it there.
pub struct SshHosts {
    logins: Arc<dyn LoginSource>,
    connections: Arc<Connections>,
    families: Mutex<HashMap<HostId, Learnt<OsFamily>>>,
    opens: Mutex<HashMap<HostId, Vec<Opens>>>,
    held: Arc<Mutex<HashMap<HostId, Held>>>,
    /// `None` inside: the host runs no commands, so it is not known.
    accounts: Mutex<HashMap<HostId, Learnt<Option<Account>>>>,
}

/// What one connection told about its host. It holds for that connection
/// only: a later login, after the old one closed or the host was repointed,
/// may be another account or another machine. The weak pointer keeps the
/// old connection's address from being reused while the entry exists.
struct Learnt<T> {
    connection: Weak<dyn SshConnection>,
    value: T,
}

/// What `connection` told about host `id`, if it was asked. O(1).
fn learnt<T: Clone>(
    map: &Mutex<HashMap<HostId, Learnt<T>>>,
    id: &HostId,
    connection: &Arc<dyn SshConnection>,
) -> Option<T> {
    let map = map.lock().unwrap_or_else(PoisonError::into_inner);
    let known = map.get(id)?;
    let from = known.connection.upgrade()?;
    same_connection(&from, connection).then(|| known.value.clone())
}

/// Remembers what `connection` told about host `id`, replacing what an
/// earlier connection told. O(1).
fn learn<T>(
    map: &Mutex<HashMap<HostId, Learnt<T>>>,
    id: &HostId,
    connection: &Arc<dyn SshConnection>,
    value: T,
) {
    map.lock().unwrap_or_else(PoisonError::into_inner).insert(
        id.clone(),
        Learnt {
            connection: Arc::downgrade(connection),
            value,
        },
    );
}

impl std::fmt::Debug for SshHosts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshHosts").finish_non_exhaustive()
    }
}

impl SshHosts {
    pub fn new(logins: Arc<dyn LoginSource>, connections: Arc<Connections>) -> Self {
        Self {
            logins,
            connections,
            families: Mutex::default(),
            opens: Mutex::default(),
            held: Arc::default(),
            accounts: Mutex::default(),
        }
    }

    /// Logs in to a saved host, asking `prompter` whatever the login needs,
    /// and holds the connection for the calls that follow. A connection
    /// already open is reused without asking.
    ///
    /// # Errors
    /// The host has no login, or the login failed or was declined.
    pub async fn connect(
        &self,
        host: &HostRef,
        prompter: Arc<dyn Prompter>,
    ) -> Result<(), HostLoginError> {
        let HostRef::Saved(id) = host else {
            return Ok(());
        };
        let login = self.logins.login(id).await.map_err(HostLoginError::Login)?;
        let connection = self.connections.acquire(&login, prompter).await?;
        self.hold(id, connection);
        Ok(())
    }

    /// The connection a folder lookup uses: one that is already open. It
    /// never logs in, so opening the project dialog on a host that is not
    /// connected asks nothing of it; `project_connect` (Reconnect) is where
    /// a login happens. A use keeps the connection for another
    /// [`HOLD_IDLE`].
    async fn open_connection(
        &self,
        host: &HostRef,
    ) -> Result<(HostId, Arc<dyn SshConnection>), String> {
        let (id, connection) = self.connection_with(host, true).await?;
        self.hold(&id, Arc::clone(&connection));
        Ok((id, connection))
    }

    /// Reads the default Herdr inventory and journal cursor on the same lease.
    pub async fn scan_snapshot_sources(
        &self,
        host: &HostId,
        connection: &Arc<dyn SshConnection>,
    ) -> Result<(HerdrScan, Option<JournalCursor>), ExecError> {
        let read = async {
            let slots = self.slots(host, connection);
            let sftp = open_sftp(&slots, OpenClass::Regular, connection)
                .await
                .map_err(ExecError::Unreachable)?;
            let home = sftp
                .canonicalize(".")
                .await
                .map_err(|e| ExecError::Unreachable(e.to_string()))?;
            if family_of_login_dir(&home) == OsFamily::Windows {
                return Err(ExecError::Spawn(
                    "Herdr and journal snapshots are unavailable on Windows hosts".into(),
                ));
            }
            let request = ExecRequest::new(vec![
                "sh".into(),
                "-c".into(),
                r#"printf '%s\000' "$HOME" "$XDG_RUNTIME_DIR" "$XDG_CONFIG_HOME" "$XDG_STATE_HOME"; id -ru"#.into(),
            ]);
            let output = run_command(
                &slots,
                OpenClass::Regular,
                connection,
                &remote_command(&request)?,
                16_400,
                PROBE_TIMEOUT,
            )
            .await?;
            if output.code != Some(0) || output.truncated {
                return Err(ExecError::Spawn(
                    "Could not determine the saved host's state paths".into(),
                ));
            }
            let env = SnapshotEnv::parse(&output.stdout)?;
            let herdr = herdr_scan::scan_herdr(host, connection, &slots, sftp.as_ref(), &env)
                .await
                .map_err(|e| {
                    ExecError::Spawn(format!("Could not read Herdr session state: {e}"))
                })?;
            let journal = journal_scan::scan_journal(sftp.as_ref(), &env)
                .await
                .map_err(|e| {
                    ExecError::Spawn(format!("Could not read the agent journal cursor: {e}"))
                })?;
            Ok((herdr, journal))
        };
        tokio::time::timeout(PROBE_TIMEOUT, read)
            .await
            .unwrap_or(Err(ExecError::TimedOut))
    }

    /// A no-prompt lease held for an explicit foreground check. Background reads
    /// must keep using `live_only`. The link owner in #124 can supply this lease later.
    ///
    /// The saved host's login is resolved once, inside the one deadline. The binding of
    /// that login is the only attempt identity: it comes back with the lease and with
    /// every failure after the lookup, so no later lookup can name another endpoint.
    pub async fn preflight_lease(&self, host: &HostRef) -> Result<PreflightLease, LeaseFailure> {
        self.lease(host, false).await
    }

    /// The lease of an install: only a connection that is already open and authorized.
    /// It never logs in and never prompts, so an install cannot start a connection by itself.
    pub async fn install_lease(&self, host: &HostRef) -> Result<PreflightLease, LeaseFailure> {
        self.lease(host, true).await
    }

    async fn lease(&self, host: &HostRef, live_only: bool) -> Result<PreflightLease, LeaseFailure> {
        let seen = Mutex::new(None);
        let outcome = tokio::time::timeout(
            PROBE_TIMEOUT,
            self.acquire_preflight(host, &seen, live_only),
        )
        .await;
        let binding = seen.lock().unwrap_or_else(PoisonError::into_inner).take();
        match outcome {
            Ok(Ok(lease)) => Ok(lease),
            Ok(Err(reason)) => Err(LeaseFailure { binding, reason }),
            Err(_) => Err(LeaseFailure {
                binding,
                reason: crate::preflight::Reason::LeaseTimeout,
            }),
        }
    }

    async fn acquire_preflight(
        &self,
        host: &HostRef,
        seen: &Mutex<Option<String>>,
        live_only: bool,
    ) -> Result<PreflightLease, crate::preflight::Reason> {
        let HostRef::Saved(id) = host else {
            return Err(crate::preflight::Reason::NotConnected);
        };
        let login = self
            .logins
            .login(id)
            .await
            .map_err(|_| crate::preflight::Reason::Unreachable)?;
        let binding = crate::preflight::login_binding(&login);
        let destination = &login.target.destination;
        let endpoint = format!(
            "{}@{}:{}",
            destination.user, destination.host, destination.port
        );
        *seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(binding.clone());
        let connection = if live_only {
            self.connection_with(host, true)
                .await
                .map(|(_, connection)| connection)
                .map_err(|_| crate::preflight::Reason::NotConnected)?
        } else {
            self.connections
                .acquire_background(&login)
                .await
                .map_err(|_| crate::preflight::Reason::ConnectFailed)?
        };
        // The lease owns the exact connection and channel budget; no host-id
        // lookup occurs after this point, even if the saved endpoint changes.
        let family = self
            .family_of(id, &connection, OpenClass::Regular)
            .await
            .map_err(|_| crate::preflight::Reason::ConnectFailed)?;
        let slots = self.slots(id, &connection);
        Ok(PreflightLease {
            host: host.clone(),
            connection,
            slots,
            family,
            binding,
            endpoint,
        })
    }

    /// With `live_only`, a connection already open or an error: no login.
    async fn connection_with(
        &self,
        host: &HostRef,
        live_only: bool,
    ) -> Result<(HostId, Arc<dyn SshConnection>), String> {
        let HostRef::Saved(id) = host else {
            return Err("This computer is not a saved host".to_owned());
        };
        let connection = if live_only {
            let admitted = *self.connections.gate(id).mode.borrow();
            let key = self.logins.live_key(id).await?;
            self.connections
                .authorized_live_by(&key, admitted)
                .map_err(|e| e.to_string())?
                .ok_or_else(|| "not connected".to_owned())?
        } else {
            let login = self.logins.login(id).await?;
            self.connections
                .acquire_background(&login)
                .await
                .map_err(|e| e.to_string())?
        };
        Ok((id.clone(), connection))
    }

    /// Keeps `connection` open for [`HOLD_IDLE`] after its last use. One
    /// task per held host drops it once that passes. O(1).
    fn hold(&self, id: &HostId, connection: Arc<dyn SshConnection>) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if let Some(known) = held.get_mut(id) {
            if !same_connection(&known.connection, &connection) {
                known.connection = connection;
            }
            known.used = now;
            return;
        }
        held.insert(
            id.clone(),
            Held {
                connection,
                used: now,
            },
        );
        drop(held);
        let held = Arc::downgrade(&self.held);
        let id = id.clone();
        tokio::spawn(async move {
            let mut until = now + HOLD_IDLE;
            loop {
                tokio::time::sleep_until(until).await;
                let Some(held) = held.upgrade() else { return };
                let mut held = held.lock().unwrap_or_else(PoisonError::into_inner);
                match held.get(&id) {
                    Some(known) if known.used + HOLD_IDLE > Instant::now() => {
                        until = known.used + HOLD_IDLE;
                    }
                    Some(_) => {
                        held.remove(&id);
                        return;
                    }
                    None => return,
                }
            }
        });
    }

    /// The account the connection logs in as, asked once per connection.
    /// `None` when the host runs no commands.
    async fn account(
        &self,
        id: &HostId,
        slots: &Arc<Semaphore>,
        connection: &Arc<dyn SshConnection>,
    ) -> Option<Account> {
        if let Some(known) = learnt(&self.accounts, id, connection) {
            return known;
        }
        let account = run_command(
            slots,
            OpenClass::Regular,
            connection,
            "sh -c 'id -u && id -G'",
            4096,
            Duration::from_secs(10),
        )
        .await
        .ok()
        .filter(|out| out.code == Some(0))
        .and_then(|out| parse_account(&String::from_utf8_lossy(&out.stdout)));
        learn(&self.accounts, id, connection, account.clone());
        account
    }

    /// The open slots of the connection a host is reached through: at most
    /// [`OPENS_PER_HOST`] opens outstanding on it, whoever still waits. They
    /// belong to the connection, not to the host id: when the pool hands out
    /// another connection for the host (it was repointed, or the old one
    /// closed), that one gets a fresh set, and the old connection keeps its
    /// own until it is gone. The list per host is bounded by the connections
    /// alive at once; dead entries are dropped on each lookup.
    fn slots(&self, id: &HostId, connection: &Arc<dyn SshConnection>) -> Arc<Semaphore> {
        let mut opens = self.opens.lock().unwrap_or_else(PoisonError::into_inner);
        let sets = opens.entry(id.clone()).or_default();
        // A set lives as long as its connection: dead ones go, live ones stay
        // even when another connection for the host has appeared, so a request
        // still on the old connection finds its own exhausted set again.
        sets.retain(|known| known.connection.strong_count() > 0);
        if let Some(known) = sets.iter().find(|known| {
            known
                .connection
                .upgrade()
                .is_some_and(|c| same_connection(&c, connection))
        }) {
            return Arc::clone(&known.slots);
        }
        let slots = Arc::new(Semaphore::new(OPENS_PER_HOST));
        sets.push(Opens {
            connection: Arc::downgrade(connection),
            slots: Arc::clone(&slots),
        });
        slots
    }

    /// Windows when the login directory has a drive (OpenSSH for Windows
    /// answers `/C:/Users/me`), else POSIX. Remembered per connection.
    async fn family_of(
        &self,
        id: &HostId,
        connection: &Arc<dyn SshConnection>,
        class: OpenClass,
    ) -> Result<OsFamily, String> {
        if let Some(family) = learnt(&self.families, id, connection) {
            return Ok(family);
        }
        let sftp = open_sftp(&self.slots(id, connection), class, connection).await?;
        let home = sftp.canonicalize(".").await.map_err(|e| e.to_string())?;
        let family = family_of_login_dir(&home);
        learn(&self.families, id, connection, family);
        Ok(family)
    }

    async fn check(&self, host: &HostRef, path: &HostPath) -> Result<(), FolderProblem> {
        let unreachable = FolderProblem::Unreachable;
        let (id, connection) = self.open_connection(host).await.map_err(unreachable)?;
        let slots = self.slots(&id, &connection);
        let sftp = open_sftp(&slots, OpenClass::Regular, &connection)
            .await
            .map_err(unreachable)?;
        let remote = to_sftp_path(path);
        let entry = sftp.stat(&remote).await.map_err(|e| sftp_problem(&e))?;
        if entry.kind != EntryKind::Dir {
            return Err(FolderProblem::NotADirectory);
        }
        if path.family() == OsFamily::Posix && shell_safe(path.as_str()) {
            // A shell proves both permissions in one round trip: search to
            // enter, read to list. O(1) whatever the folder holds. SFTP is
            // asked too below: the browser lists through it, and a server
            // can allow the shell and refuse SFTP the folder.
            //
            // A denial is taken from what the script prints, never from an
            // exit status: an account restricted to internal-sftp can have
            // its shell request rejected with a status while SFTP lists the
            // folder. The script always exits 0 and prints one marker line
            // ([`CHECK_OK`], [`CHECK_NO_SEARCH`] or [`CHECK_NO_READ`]). A
            // login banner or an rc file can print lines of its own, before
            // the script or after it, so the marker is read as a line by
            // itself, the last one wins, and any other output is ignored.
            // No marker leaves SFTP to decide.
            let command = format!(
                "sh -c 'if cd -- \"$1\" 2>/dev/null; then if test -r .; then echo {CHECK_OK}; \
                 else echo {CHECK_NO_READ}; fi; else echo {CHECK_NO_SEARCH}; fi' sh {}",
                sh_quote(path.as_str())
            );
            if let Ok(out) = run_command(
                &slots,
                OpenClass::Regular,
                &connection,
                &command,
                4096,
                Duration::from_secs(10),
            )
            .await
                && out.code == Some(0)
            {
                match check_marker(&String::from_utf8_lossy(&out.stdout)) {
                    Some(CHECK_NO_SEARCH) => {
                        return Err(FolderProblem::Unreadable(
                            "the folder cannot be entered (no search permission)".to_owned(),
                        ));
                    }
                    Some(CHECK_NO_READ) => {
                        return Err(FolderProblem::Unreadable(
                            "the folder cannot be read (no read permission)".to_owned(),
                        ));
                    }
                    _ => {}
                }
            }
        }
        // Opening the folder for a listing needs read permission. Nothing is
        // read from it, so a huge folder costs the same as an empty one.
        sftp.open_dir(&remote).await.map_err(|e| sftp_problem(&e))
    }
}

impl SshHosts {
    async fn session(&self, host: &HostRef) -> Result<Arc<dyn SftpPort>, FolderProblem> {
        let unreachable = FolderProblem::Unreachable;
        let (id, connection) = self.open_connection(host).await.map_err(unreachable)?;
        open_sftp(
            &self.slots(&id, &connection),
            OpenClass::Regular,
            &connection,
        )
        .await
        .map_err(unreachable)
    }

    async fn home_of(&self, host: &HostRef) -> Result<HostPath, FolderProblem> {
        let family = self.family(host).await?;
        let sftp = self.session(host).await?;
        let home = sftp.canonicalize(".").await.map_err(|e| sftp_problem(&e))?;
        from_sftp_path(family, &home).map_err(|error| FolderProblem::Unreadable(error.to_string()))
    }

    async fn list_of(&self, host: &HostRef, path: &HostPath) -> Result<FolderScan, FolderProblem> {
        let unreachable = FolderProblem::Unreachable;
        let (id, connection) = self.open_connection(host).await.map_err(unreachable)?;
        let slots = self.slots(&id, &connection);
        let sftp = open_sftp(&slots, OpenClass::Regular, &connection)
            .await
            .map_err(unreachable)?;
        let remote = to_sftp_path(path);
        let entry = sftp.stat(&remote).await.map_err(|e| sftp_problem(&e))?;
        if entry.kind != EntryKind::Dir {
            return Err(FolderProblem::NotADirectory);
        }
        // Past the cap the entries read so far still show, marked incomplete.
        let (entries, complete) = sftp
            .list_partial(&remote)
            .await
            .map_err(|e| sftp_problem(&e))?;
        let account = if path.family() == OsFamily::Posix {
            self.account(&id, &slots, &connection).await
        } else {
            None
        };
        let mut scan = FolderScan {
            folders: Vec::new(),
            complete,
            links_skipped: 0,
        };
        let mut links = Vec::new();
        for entry in entries {
            match entry.kind {
                EntryKind::Dir => scan
                    .folders
                    .push(sub_folder(&entry, false, account.as_ref())),
                EntryKind::Link if links.len() < MAX_LINKS => links.push(entry.name),
                EntryKind::Link => scan.links_skipped += 1,
                EntryKind::File | EntryKind::Other | EntryKind::NoAccess => {}
            }
        }
        scan.folders
            .extend(follow_links(&sftp, &remote, links, account.as_ref()).await);
        Ok(scan)
    }
}

/// Stats each link (`stat` follows it) at most [`LINK_STATS`] at a time and
/// keeps those that lead to a folder. A broken link, or one to a file, is
/// left out. O(links) round trips, [`LINK_STATS`] deep.
async fn follow_links(
    sftp: &Arc<dyn SftpPort>,
    dir: &str,
    names: Vec<String>,
    account: Option<&Account>,
) -> Vec<SubFolder> {
    let mut found = Vec::new();
    let mut running = tokio::task::JoinSet::new();
    let mut names = names.into_iter();
    loop {
        while running.len() < LINK_STATS {
            let Some(name) = names.next() else { break };
            let sftp = Arc::clone(sftp);
            let target = format!("{}/{name}", dir.trim_end_matches('/'));
            running.spawn(async move {
                let target = sftp
                    .stat(&target)
                    .await
                    .ok()
                    .filter(|e| e.kind == EntryKind::Dir);
                (name, target)
            });
        }
        let Some(done) = running.join_next().await else {
            break;
        };
        if let Ok((name, Some(target))) = done {
            found.push(sub_folder(&RemoteEntry { name, ..target }, true, account));
        }
    }
    found
}

/// The SFTP client decodes names lossily: a replacement character means the
/// host's bytes were not text, and the name would open another folder.
fn sub_folder(entry: &RemoteEntry, link: bool, account: Option<&Account>) -> SubFolder {
    SubFolder {
        exact_name: !entry.name.contains('\u{fffd}'),
        name: entry.name.clone(),
        link,
        // The mode bits are a hint, never a denial: see `denied_by_mode`.
        denied: None,
        likely_denied: account.and_then(|a| denied_by_mode(entry, a)),
    }
}

/// Why `account` probably cannot open a folder, from its mode bits and
/// owner: it needs read to list and search to enter. `None` when it may, or
/// when the server sent no mode or owner. Root may open any folder.
///
/// This is a hint and is never reported as a denial. A named-user ACL, or a
/// supplementary group of the account that `id -G` did not give, can grant
/// what the bits do not. Only the live check (the shell marker or the SFTP
/// open) when the folder is picked has the last word.
fn denied_by_mode(entry: &RemoteEntry, account: &Account) -> Option<String> {
    let (Some(mode), Some(owner), Some(group)) = (entry.mode, entry.uid, entry.gid) else {
        return None;
    };
    if account.uid == 0 {
        return None;
    }
    let bits = if owner == account.uid {
        mode >> 6
    } else if account.groups.contains(&group) {
        mode >> 3
    } else {
        mode
    };
    (bits & 0o5 != 0o5).then(|| "your account has no read and search permission here".to_owned())
}

/// `id -u`, then `id -G`, one per line.
fn parse_account(out: &str) -> Option<Account> {
    let mut lines = out.lines();
    let uid = lines.next()?.trim().parse().ok()?;
    let groups = lines
        .next()
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|g| g.parse().ok())
        .collect();
    Some(Account { uid, groups })
}

fn sftp_problem(error: &SftpError) -> FolderProblem {
    let text = error.to_string();
    let lower = text.to_lowercase();
    match error {
        SftpError::Closed => FolderProblem::Unreachable(text),
        _ if lower.contains("no such") || lower.contains("not found") => FolderProblem::Missing,
        _ => FolderProblem::Unreadable(text),
    }
}

/// One argument as every common login shell reads it: `sh`, dash, bash,
/// zsh, ksh, fish, csh and tcsh read back `text`, and PowerShell reads one
/// word that runs nothing.
///
/// Plain runs go in single quotes. Three kinds of character leave them:
/// - `'`, and U+2018 to U+201B, which PowerShell also takes as single
///   quotes, go in double quotes: `"'"`.
/// - A backslash goes out bare as `\\`: fish reads `\\` and `\'` inside
///   single quotes as escapes, so a name ending in a backslash would close
///   the quote under fish.
/// - `!` goes out as `\!`: tcsh expands history even under `-c`, also in
///   single quotes.
///
/// Every shell above reads `\\`, `\!` and a double-quoted quote as that
/// one character. PowerShell keeps the backslash of `\\` and `\!`, so a
/// word with either reaches the command changed, but still as one word. A
/// control character (a newline breaks a csh word) is refused by the
/// callers. O(text length).
pub(crate) fn sh_quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    let mut open = false;
    for c in text.chars() {
        let bare = match c {
            '\'' | '\u{2018}'..='\u{201B}' => Some(format!("\"{c}\"")),
            '\\' => Some("\\\\".to_owned()),
            '!' => Some("\\!".to_owned()),
            _ => None,
        };
        if let Some(piece) = bare {
            if open {
                out.push('\'');
                open = false;
            }
            out.push_str(&piece);
        } else {
            if !open {
                out.push('\'');
                open = true;
            }
            out.push(c);
        }
    }
    if out.is_empty() {
        out.push_str("''");
    } else if open {
        out.push('\'');
    }
    out
}

/// Whether `text` can go to a login shell as a word: no control character.
fn shell_safe(text: &str) -> bool {
    !text.chars().any(char::is_control)
}

#[derive(Clone, Copy)]
enum OpenClass {
    Regular,
    Passive,
}

/// Why an open did not give a channel.
enum OpenFailure {
    /// All the slots this class can use are occupied.
    Busy,
    Failed(String),
}

impl OpenFailure {
    fn text(self) -> String {
        match self {
            Self::Busy => "too many channel opens are waiting on this host".to_owned(),
            Self::Failed(why) => why,
        }
    }
}

/// Resolves when the caller has stopped waiting for the open.
type Cancelled = BoxFuture<'static, ()>;

/// Tells the task, by being dropped, that the caller is gone.
struct Gone(watch::Sender<bool>);

impl Drop for Gone {
    fn drop(&mut self) {
        let _ = self.0.send(true);
    }
}

/// Runs `open` in a task of its own, which owns the result. The caller may
/// stop waiting, but the open is never dropped, so nothing is lost inside
/// the SSH library. `deliver` runs in the task once the open has answered and
/// gets a [`Cancelled`] future: a step that waits (queueing a command) must
/// race it, so a caller that left during the wait ends it. The slot is an
/// owned permit, held until `deliver` returns.
async fn open_owned<A, T, Fut>(
    slots: &Arc<Semaphore>,
    class: OpenClass,
    open: Fut,
    deliver: impl FnOnce(A, Cancelled) -> BoxFuture<'static, Result<T, ConnectError>> + Send + 'static,
    discard: fn(T),
) -> Result<T, OpenFailure>
where
    A: Send + 'static,
    T: Send + 'static,
    Fut: Future<Output = Result<A, ConnectError>> + Send + 'static,
{
    let opens = match class {
        OpenClass::Regular => 1,
        OpenClass::Passive => 2,
    };
    let mut permit = Arc::clone(slots)
        .try_acquire_many_owned(opens)
        .map_err(|_| OpenFailure::Busy)?;
    // Check capacity atomically and leave one slot available for refresh.
    if matches!(class, OpenClass::Passive) {
        drop(permit.split(1));
    }
    let (tx, rx) = oneshot::channel::<Result<T, String>>();
    let (gone_tx, mut gone_rx) = watch::channel(false);
    // Dropped with this future: on completion, or when a deadline drops it.
    let _gone = Gone(gone_tx);
    let cancelled: Cancelled = Box::pin(async move {
        let _ = gone_rx.wait_for(|gone| *gone).await;
    });
    tokio::spawn(async move {
        let result = match open.await {
            Ok(opened) => deliver(opened, cancelled).await.map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        drop(permit);
        if let Err(Ok(late)) = tx.send(result) {
            discard(late);
        }
    });
    rx.await
        .map_err(|_| OpenFailure::Failed("the open ended without an answer".to_owned()))?
        .map_err(OpenFailure::Failed)
}

async fn open_sftp(
    slots: &Arc<Semaphore>,
    class: OpenClass,
    connection: &Arc<dyn SshConnection>,
) -> Result<Arc<dyn SftpPort>, String> {
    let conn = Arc::clone(connection);
    open_owned(
        slots,
        class,
        async move { conn.open_sftp().await },
        |sftp, _cancelled| Box::pin(async move { Ok(sftp) }),
        drop,
    )
    .await
    .map_err(OpenFailure::text)
}

struct ExecStream {
    stream: TerminalStream,
    complete: bool,
}

impl Drop for ExecStream {
    fn drop(&mut self) {
        if !self.complete {
            self.stream.terminator.kill();
        }
    }
}

/// Runs `command` on a channel with no PTY and collects its output to the
/// cap, ending at exit, the deadline, or the connection's loss.
async fn run_command(
    slots: &Arc<Semaphore>,
    class: OpenClass,
    connection: &Arc<dyn SshConnection>,
    command: &str,
    cap: usize,
    timeout: Duration,
) -> Result<ExecOutput, ExecError> {
    run_command_with(slots, class, connection, command, cap, timeout, None).await
}

/// As [`run_command`], and `sent` is set once the exec request was handed to
/// the channel: from then on the command may run on the host, and a
/// transport error or a timeout does not say whether it did.
async fn run_command_noting(
    slots: &Arc<Semaphore>,
    class: OpenClass,
    connection: &Arc<dyn SshConnection>,
    command: &str,
    cap: usize,
    timeout: Duration,
    sent: &Arc<AtomicBool>,
) -> Result<ExecOutput, ExecError> {
    run_command_stoppable(
        slots,
        class,
        connection,
        command,
        cap,
        timeout,
        None,
        None,
        None,
        Some(sent),
    )
    .await
    .and_then(Sent::finished)
}

/// As [`run_command`]. With a `sink`, every chunk goes to it and nothing is kept or capped
/// here: the sink bounds what it holds, and the channel is read to the exit so a long
/// install is never cut by an output cap. The deadline still ends the call.
async fn run_command_with(
    slots: &Arc<Semaphore>,
    class: OpenClass,
    connection: &Arc<dyn SshConnection>,
    command: &str,
    cap: usize,
    timeout: Duration,
    sink: Option<crate::ports::ExecSink<'_>>,
) -> Result<ExecOutput, ExecError> {
    run_command_stoppable(
        slots, class, connection, command, cap, timeout, sink, None, None, None,
    )
    .await
    .and_then(Sent::finished)
}

/// What a channel call came to.
enum Sent {
    /// The command ran. `Some` when a stop ended it, `true` if the channel reported its exit.
    Ran(ExecOutput, Option<bool>),
    /// The dispatch check said no with the channel open: nothing was sent and it was closed.
    Declined,
}

impl Sent {
    /// The output of a call that had no dispatch check to decline it.
    fn finished(self) -> Result<ExecOutput, ExecError> {
        match self {
            Self::Ran(output, _) => Ok(output),
            Self::Declined => Err(ExecError::Spawn("the command was not sent".to_owned())),
        }
    }
}

/// How long a channel that was asked to end may take to report its exit.
const STOP_WAIT: Duration = Duration::from_secs(30);

/// What the read of a channel came to.
enum Read {
    Done(Result<(Option<i32>, bool), ExecError>),
    /// A stop was asked. `true` when the channel then reported the exit of the command.
    Stopped(bool),
}

/// As [`run_command_with`], and it ends early when `stop` turns `true`: the channel is asked to
/// end, and the stop is confirmed only if the channel then reports the exit of the command.
/// A channel that only closes, or says nothing within [`STOP_WAIT`], leaves it unconfirmed, and
/// the channel is killed with the stream.
#[expect(clippy::too_many_arguments, reason = "one call per kind of run")]
async fn run_command_stoppable(
    slots: &Arc<Semaphore>,
    class: OpenClass,
    connection: &Arc<dyn SshConnection>,
    command: &str,
    cap: usize,
    timeout: Duration,
    sink: Option<crate::ports::ExecSink<'_>>,
    stop: Option<crate::ports::StopSignal>,
    dispatch: Option<crate::ports::Dispatch>,
    sent: Option<&Arc<AtomicBool>>,
) -> Result<Sent, ExecError> {
    let conn = Arc::clone(connection);
    let command = command.to_owned();
    let dispatched = sent.map(Arc::clone);
    let declined = Arc::new(AtomicBool::new(false));
    let declined_in = Arc::clone(&declined);
    let stop_in = stop.clone();
    // Open the channel, then run the command only if the caller still
    // waits; a channel that arrives late is closed with nothing sent.
    let stream = open_owned(
        slots,
        class,
        async move { conn.open_session().await },
        move |channel: Box<dyn ControlChannel>, cancelled| {
            Box::pin(async move {
                // The command is written by `send_checked`: a stop or a policy change that
                // comes while the send queue has no room is seen at the moment the queue
                // accepts it. A caller that left, a refusal or a failed send closes the channel
                // with the command not sent.
                let sent = send_checked(
                    channel.exec(command),
                    dispatch.as_ref(),
                    stop_in.as_ref(),
                    cancelled,
                )
                .await;
                match sent {
                    Sending::Sent => {
                        // From here the command may run, whatever comes back.
                        if let Some(dispatched) = &dispatched {
                            dispatched.store(true, std::sync::atomic::Ordering::SeqCst);
                        }
                        Ok(channel.stream())
                    }
                    Sending::Failed(e) => {
                        channel.close().await;
                        Err(e)
                    }
                    Sending::Declined => {
                        declined_in.store(true, std::sync::atomic::Ordering::SeqCst);
                        channel.close().await;
                        Err(ConnectError::Cancelled)
                    }
                    Sending::Left => {
                        channel.close().await;
                        Err(ConnectError::Cancelled)
                    }
                }
            })
        },
        |late: TerminalStream| late.terminator.kill(),
    )
    .await
    .map_err(|e| match e {
        OpenFailure::Busy => ExecError::Unreachable(e.text()),
        OpenFailure::Failed(why) => ExecError::Spawn(why),
    });
    let stream = match stream {
        Ok(stream) => stream,
        Err(_) if declined.load(std::sync::atomic::Ordering::SeqCst) => {
            return Ok(Sent::Declined);
        }
        Err(e) => return Err(e),
    };
    finish_read(stream, cap, timeout, sink, stop)
        .await
        .map(|(output, stopped)| Sent::Ran(output, stopped))
}

/// How the write of a command came out.
enum Sending {
    Sent,
    Failed(ConnectError),
    /// The dispatch check or the stop request refused it. Nothing was written.
    Declined,
    /// The caller stopped waiting. Nothing was written.
    Left,
}

/// Writes `command` to the channel, deciding at the moment the connection's send queue accepts it.
///
/// `exec` waits when the queue is full, and a check made before that wait is stale when room
/// comes. The send future is kept and polled only right after the check answered `go` in the
/// same poll: each wake runs the check again (the dispatch future, then the stop request) and
/// polls the send future only if it still says go. The poll that finds room writes the command
/// inside that poll, so nothing is awaited between the last check and the write, and a refusal
/// drops the send future without it ever having been given room. The send future keeps its place
/// in the queue meanwhile, so waiting costs no turn.
async fn send_checked(
    mut exec: BoxFuture<'_, Result<(), ConnectError>>,
    dispatch: Option<&crate::ports::Dispatch>,
    stop: Option<&crate::ports::StopSignal>,
    mut cancelled: Cancelled,
) -> Sending {
    use std::task::Poll;
    let mut check: Option<BoxFuture<'static, bool>> = None;
    let mut asked = stop.cloned().map(|mut signal| -> BoxFuture<'static, ()> {
        Box::pin(async move {
            if signal.wait_for(|asked| *asked).await.is_err() {
                std::future::pending::<()>().await;
            }
        })
    });
    std::future::poll_fn(|cx| {
        if cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Sending::Left);
        }
        if let Some(asked) = asked.as_mut()
            && asked.as_mut().poll(cx).is_ready()
        {
            return Poll::Ready(Sending::Declined);
        }
        if let Some(dispatch) = dispatch {
            let go = match check.get_or_insert_with(|| dispatch()).as_mut().poll(cx) {
                Poll::Pending => return Poll::Pending,
                Poll::Ready(go) => go,
            };
            // The answer is used by this poll alone; the next wake asks again.
            check = None;
            if !go || stop.is_some_and(|signal| *signal.borrow()) {
                return Poll::Ready(Sending::Declined);
            }
        }
        match exec.as_mut().poll(cx) {
            Poll::Ready(Ok(())) => Poll::Ready(Sending::Sent),
            Poll::Ready(Err(e)) => Poll::Ready(Sending::Failed(e)),
            Poll::Pending => Poll::Pending,
        }
    })
    .await
}

/// Reads an open channel to its exit, to the deadline, or to a stop request.
async fn finish_read(
    stream: TerminalStream,
    cap: usize,
    timeout: Duration,
    sink: Option<crate::ports::ExecSink<'_>>,
    mut stop: Option<crate::ports::StopSignal>,
) -> Result<(ExecOutput, Option<bool>), ExecError> {
    let mut stream = ExecStream {
        stream,
        complete: false,
    };
    let mut bytes = Vec::new();
    let waited = {
        let read = async {
            while let Some(event) = stream.stream.events.recv().await {
                match event {
                    TerminalEvent::Output(chunk) if sink.is_some() => {
                        if let Some(sink) = sink {
                            sink(&chunk);
                        }
                    }
                    TerminalEvent::Output(chunk) => {
                        let room = cap.saturating_sub(bytes.len());
                        if chunk.len() > room {
                            bytes.extend_from_slice(&chunk[..room]);
                            return Ok((None, true));
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    TerminalEvent::Exited { code } => {
                        return Ok((code.and_then(|c| i32::try_from(c).ok()), false));
                    }
                    TerminalEvent::Lost => {
                        return Err(ExecError::Unreachable("the connection was lost".to_owned()));
                    }
                    // A close with no exit report from the server, or this side's own close:
                    // the command may still run. It is neither a result nor a confirmed stop.
                    TerminalEvent::Closed => {
                        return Err(ExecError::Unreachable(
                            "the channel closed without an exit report".to_owned(),
                        ));
                    }
                }
            }
            Err(ExecError::Unreachable("the channel closed".to_owned()))
        };
        tokio::pin!(read);
        tokio::time::timeout(timeout, async {
            let Some(signal) = stop.as_mut() else {
                return Read::Done((&mut read).await);
            };
            let asked = async {
                if signal.wait_for(|asked| *asked).await.is_err() {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                biased;
                done = &mut read => Read::Done(done),
                () = asked => {
                    stream.stream.terminator.terminate();
                    let exited = matches!(
                        tokio::time::timeout(STOP_WAIT, &mut read).await,
                        Ok(Ok((_, false)))
                    );
                    Read::Stopped(exited)
                }
            }
        })
        .await
    };
    match waited {
        Ok(Read::Done(Ok((code, truncated)))) => {
            stream.complete = !truncated;
            Ok((
                ExecOutput {
                    code,
                    stdout: bytes,
                    truncated,
                },
                None,
            ))
        }
        Ok(Read::Done(Err(e))) => {
            stream.complete = true;
            Err(e)
        }
        Ok(Read::Stopped(confirmed)) => {
            stream.complete = confirmed;
            Ok((
                ExecOutput {
                    code: None,
                    stdout: bytes,
                    truncated: false,
                },
                Some(confirmed),
            ))
        }
        Err(_) => Err(ExecError::TimedOut),
    }
}

impl HostExec for SshHosts {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            // One deadline for the whole request: login, OS discovery, the
            // channel open and the command.
            tokio::time::timeout(request.timeout, self.run_remote(host, &request))
                .await
                .unwrap_or(Err(ExecError::TimedOut))
        })
    }
}

impl SshHosts {
    async fn run_remote(
        &self,
        host: &HostRef,
        request: &ExecRequest,
    ) -> Result<ExecOutput, ExecError> {
        let (id, connection) = self
            .connection_with(host, request.live_only)
            .await
            .map_err(ExecError::Unreachable)?;
        let class = if request.live_only {
            OpenClass::Passive
        } else {
            OpenClass::Regular
        };
        // The quoting is POSIX. A Windows host's shell is unknown (cmd,
        // PowerShell, or a Unix one), so nothing is run there.
        if self
            .family_of(&id, &connection, class)
            .await
            .map_err(ExecError::Unreachable)?
            == OsFamily::Windows
        {
            return Err(ExecError::Spawn(
                "commands on a Windows host are not supported yet".to_owned(),
            ));
        }
        run_command(
            &self.slots(&id, &connection),
            class,
            &connection,
            &remote_command(request)?,
            request.max_output,
            request.timeout,
        )
        .await
    }
}

/// The result line of the folder check in `stdout`: the last line that is
/// exactly one of the markers, whatever else the shell printed. A marker
/// inside a longer line is part of that line and does not count.
fn check_marker(stdout: &str) -> Option<&'static str> {
    stdout.lines().rev().find_map(|line| match line.trim() {
        CHECK_OK => Some(CHECK_OK),
        CHECK_NO_SEARCH => Some(CHECK_NO_SEARCH),
        CHECK_NO_READ => Some(CHECK_NO_READ),
        _ => None,
    })
}

/// The launchers of the install path, absolute: the system's own `sh` and `env`, never names that
/// an account's `PATH` resolves.
pub(crate) const SH_LAUNCHER: &str = "/bin/sh";
pub(crate) const ENV_LAUNCHER: &str = "/usr/bin/env";

/// `sh -c 'exec "$@" 2>/dev/null' sh env [-u NAME] [NAME=value] argv...`:
/// the login shell only has to read single-quoted words, and stderr (which
/// an exec channel merges into the output) is dropped. A removal rule
/// ending in `*` removes the bare prefix name; the remote environment is the
/// account's own, so this is not a defence against its owner.
///
/// A request with `trusted_launch` (the install path) has the absolute `/bin/sh` and `/usr/bin/env`
/// in place of `sh` and `env`. One with `forward_path` carries the account's `PATH` as the word
/// `TAUMINUS_OLDPATH="$PATH"`, which the login shell expands.
///
/// A word with a control character is refused: csh cannot quote a newline.
pub(crate) fn remote_command(request: &ExecRequest) -> Result<String, ExecError> {
    // Only the install path (the facts read, the steps and the stop check) asks for the absolute
    // launchers. Every other command keeps the names, as it always had.
    let (sh, env) = if request.trusted_launch {
        (SH_LAUNCHER, ENV_LAUNCHER)
    } else {
        ("sh", "env")
    };
    let mut words: Vec<String> = vec![env.to_owned()];
    for name in &request.env_remove {
        words.push("-u".to_owned());
        words.push(name.trim_end_matches('*').to_owned());
    }
    for (name, value) in &request.env {
        words.push(format!("{name}={value}"));
    }
    words.extend(request.argv.iter().cloned());
    let forwarded = |w: &String| request.forward_path && w == crate::ports::FORWARD_PATH_WORD;
    if !words.iter().all(|w| forwarded(w) || shell_safe(w)) {
        return Err(ExecError::Spawn(
            "an argument holds a control character, which a login shell may misread".to_owned(),
        ));
    }
    // The one word the login shell expands is the account's `PATH`, in double quotes so that spaces
    // and glob characters survive; the expansion is data and is never read as shell text again.
    let quoted: Vec<String> = words
        .iter()
        .map(|w| {
            if forwarded(w) {
                "TAUMINUS_OLDPATH=\"$PATH\"".to_owned()
            } else {
                sh_quote(w)
            }
        })
        .collect();
    Ok(format!(
        "{sh} -c 'exec \"$@\" 2>/dev/null' sh {}",
        quoted.join(" ")
    ))
}

impl HostFolders for SshHosts {
    fn family_live<'a>(
        &'a self,
        host: &'a HostRef,
    ) -> BoxFuture<'a, Result<OsFamily, FolderProblem>> {
        Box::pin(async move {
            let discover = async {
                let (id, connection) = self
                    .connection_with(host, true)
                    .await
                    .map_err(FolderProblem::Unreachable)?;
                self.family_of(&id, &connection, OpenClass::Regular)
                    .await
                    .map_err(FolderProblem::Unreachable)
            };
            tokio::time::timeout(PROBE_TIMEOUT, discover)
                .await
                .unwrap_or_else(|_| Err(FolderProblem::Unreachable("did not answer".to_owned())))
        })
    }

    fn family<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<OsFamily, FolderProblem>> {
        Box::pin(async move {
            let discover = async {
                let (id, connection) = self
                    .open_connection(host)
                    .await
                    .map_err(FolderProblem::Unreachable)?;
                self.family_of(&id, &connection, OpenClass::Regular)
                    .await
                    .map_err(FolderProblem::Unreachable)
            };
            tokio::time::timeout(PROBE_TIMEOUT, discover)
                .await
                .unwrap_or(Err(FolderProblem::TimedOut))
        })
    }

    fn probe<'a>(
        &'a self,
        host: &'a HostRef,
        path: &'a HostPath,
    ) -> BoxFuture<'a, Result<(), FolderProblem>> {
        Box::pin(async move {
            tokio::time::timeout(PROBE_TIMEOUT, self.check(host, path))
                .await
                .unwrap_or(Err(FolderProblem::TimedOut))
        })
    }

    fn home<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<HostPath, FolderProblem>> {
        Box::pin(async move {
            tokio::time::timeout(PROBE_TIMEOUT, self.home_of(host))
                .await
                .unwrap_or(Err(FolderProblem::TimedOut))
        })
    }

    fn list<'a>(
        &'a self,
        host: &'a HostRef,
        path: &'a HostPath,
    ) -> BoxFuture<'a, Result<FolderScan, FolderProblem>> {
        Box::pin(async move {
            tokio::time::timeout(PROBE_TIMEOUT, self.list_of(host, path))
                .await
                .unwrap_or(Err(FolderProblem::TimedOut))
        })
    }
}

/// Sends This computer to `local` and a saved host to `saved`.
pub struct Routed<L, S> {
    pub local: Arc<L>,
    pub saved: Arc<S>,
}

impl<L, S> std::fmt::Debug for Routed<L, S> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Routed").finish_non_exhaustive()
    }
}

impl<L: HostExec, S: HostExec> HostExec for Routed<L, S> {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        match host {
            HostRef::Local => self.local.run(host, request),
            HostRef::Saved(_) => self.saved.run(host, request),
        }
    }

    fn run_streaming<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
        sink: crate::ports::ExecSink<'a>,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        match host {
            HostRef::Local => self.local.run_streaming(host, request, sink),
            HostRef::Saved(_) => self.saved.run_streaming(host, request, sink),
        }
    }

    fn run_stoppable<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
        sink: crate::ports::ExecSink<'a>,
        stop: crate::ports::StopSignal,
        escalate: bool,
        dispatch: crate::ports::Dispatch,
    ) -> BoxFuture<'a, Result<crate::ports::Run, ExecError>> {
        match host {
            HostRef::Local => self
                .local
                .run_stoppable(host, request, sink, stop, escalate, dispatch),
            HostRef::Saved(_) => self
                .saved
                .run_stoppable(host, request, sink, stop, escalate, dispatch),
        }
    }
}

impl<L: HostFolders, S: HostFolders> HostFolders for Routed<L, S> {
    fn family_live<'a>(
        &'a self,
        host: &'a HostRef,
    ) -> BoxFuture<'a, Result<OsFamily, FolderProblem>> {
        match host {
            HostRef::Local => self.local.family_live(host),
            HostRef::Saved(_) => self.saved.family_live(host),
        }
    }
    fn family<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<OsFamily, FolderProblem>> {
        match host {
            HostRef::Local => self.local.family(host),
            HostRef::Saved(_) => self.saved.family(host),
        }
    }

    fn probe<'a>(
        &'a self,
        host: &'a HostRef,
        path: &'a HostPath,
    ) -> BoxFuture<'a, Result<(), FolderProblem>> {
        match host {
            HostRef::Local => self.local.probe(host, path),
            HostRef::Saved(_) => self.saved.probe(host, path),
        }
    }

    fn home<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<HostPath, FolderProblem>> {
        match host {
            HostRef::Local => self.local.home(host),
            HostRef::Saved(_) => self.saved.home(host),
        }
    }

    fn list<'a>(
        &'a self,
        host: &'a HostRef,
        path: &'a HostPath,
    ) -> BoxFuture<'a, Result<FolderScan, FolderProblem>> {
        match host {
            HostRef::Local => self.local.list(host, path),
            HostRef::Saved(_) => self.saved.list(host, path),
        }
    }
}

#[cfg(test)]
mod tests;

mod herdr_scan;
mod journal_scan;
mod tmux_scan;
pub(crate) use tmux_scan::{
    Attach, Guarded, attach_acknowledgement, attach_refusal, check_create_request,
    verified_tmux_attach,
};
