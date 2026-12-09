// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! SFTP sessions to saved hosts, and the transfer queue.
//!
//! A browse session is SFTP on the connection forwards share for its host,
//! so it needs no second login when one is live. A transfer is a queue item
//! of its own and holds no browse session: closing the view that queued it
//! stops nothing (spec 13.1-R8). The queue lives here, in the backend.
//!
//! [`tauminus_domain::TransferMachine`] decides which item runs and which
//! moves are legal. This module runs what it decides: at most
//! `files.concurrent` workers at once, each with an SFTP session of its own
//! on the host's shared connection, each reporting progress through a watch
//! and stopping when its cancel sender is dropped. A pause leaves the part
//! file and its record for a resume. A cancel removes them.
//!
//! A dropped connection leaves the item Transferring while its worker logs
//! in again after 2, 5 and 10 s, then Failed with the cause. An item is
//! Completed only after the adapter's size check and with every byte
//! counted. One refused or cancelled login for a host fails every waiting
//! item of that host once, and the verdict stands until the user retries,
//! resumes or opens a session to that host.
//!
//! Complexity: scheduling is O(1) amortized per event (see the machine). A
//! listing is O(n log n) for n items, at most [`MAX_QUEUED`] live plus the
//! history.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tauminus_domain::{
    HostId, HostRef, LocalOs, Start, TransferLimits, TransferMachine, TransferOutcome,
    TransferStop, TransferTransitionError, local_name, remote_join,
};
pub use tauminus_domain::{MAX_LIVE_TRANSFERS as MAX_QUEUED, TransferEffect, TransferStatus};
use thiserror::Error;
use tokio::sync::watch;

use crate::connections::{Connections, Login};
use crate::notify::TransferNotice;
use crate::ports::{
    ConnectError, Download, HostCopy, OWNER_ID_BITS, Prompter, SftpError, SftpPort, TransferJob,
    TransferLocalPath, TransferProgress, Upload,
};

mod conflicts;
pub use conflicts::{ConflictChoice, FileVersion};

/// Most SFTP sessions open at once.
pub const MAX_SESSIONS: usize = 16;

mod agent_upload;

#[derive(Debug, Error)]
pub enum FilesError {
    #[error(transparent)]
    Connect(#[from] ConnectError),
    #[error(transparent)]
    Sftp(#[from] SftpError),
    #[error("no such file session")]
    NoSession,
    #[error("at most {MAX_SESSIONS} file sessions at once")]
    TooManySessions,
    #[error("at most {MAX_QUEUED} transfers waiting at once")]
    TooManyTransfers,
    #[error("{0:?} cannot be a local file name: {1}")]
    Name(String, tauminus_domain::SftpNameError),
    #[error("{0} is already being downloaded")]
    Busy(String),
    #[error("{0} is the file being copied: choose another folder or another host")]
    SameFile(String),
    #[error("no such transfer")]
    NoTransfer,
    #[error("The upload connection closed. Choose the file again in Upload file for agent.")]
    ReselectUpload,
    #[error("{0}")]
    Transition(TransferTransitionError),
}

impl From<TransferTransitionError> for FilesError {
    fn from(error: TransferTransitionError) -> Self {
        match error {
            TransferTransitionError::Unknown => Self::NoTransfer,
            TransferTransitionError::Full => Self::TooManyTransfers,
            other @ TransferTransitionError::Illegal { .. } => Self::Transition(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Download,
    Upload,
    /// From one host to another, through this machine.
    Copy,
}

/// One transfer as the view lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferState {
    pub id: u64,
    /// The browse session that queued it. It may be closed since.
    pub session: u64,
    pub direction: Direction,
    /// The file's name, for the list.
    pub name: String,
    /// Where the bytes come from: a path on this machine or on the host.
    pub source: String,
    /// Destination after all enclosing directories are published.
    pub destination: String,
    pub publication_pending: bool,
    /// The saved hosts it reaches: its own and, for a host-to-host copy, the
    /// source's. None for a project download that stays on this machine.
    pub hosts: Vec<HostId>,
    pub progress: TransferProgress,
    pub status: TransferStatus,
    /// Why it failed.
    pub cause: Option<String>,
    /// A waiting destination is replaceable only if its file metadata was read.
    pub conflict_version: Option<FileVersion>,
    /// A running transfer's wait reason or a completed replacement's warning.
    pub note: Option<String>,
    /// A pause or a cancel was asked and the worker has not ended yet.
    pub stop_requested: Option<TransferStop>,
    /// What a resume would do, once known (after a pause or a failure):
    /// `Resume` continues the part file, `Fresh` transfers it all again.
    pub resume: Option<Start>,
    /// The native selection was bound to a connection that has since closed.
    pub reselect_upload: bool,
    /// Bytes a second, once 3 s of samples exist.
    pub speed: Option<u64>,
    /// Seconds left at that speed.
    pub seconds_left: Option<u64>,
    /// Set on a Cancelled row whose part file could not be removed, and
    /// why. Cleared when a later session removes it.
    pub leftover: Option<String>,
    /// A discard of its part files, or a retry of one, is running for this
    /// Cancelled row. `leftover` is final once this is false. A discard that
    /// waits for a session to the host is not running, and its `leftover`
    /// note says so.
    pub cleaning: bool,
    /// Moves on with every change of what the row shows. An acknowledgement
    /// names the one the view handled.
    pub revision: u64,
}

struct Session {
    _browse_lifetime: tokio::sync::oneshot::Sender<()>,
    host: HostId,
    sftp: Arc<dyn SftpPort>,
    login: Login,
    prompter: Arc<dyn Prompter>,
}

/// What a transfer needs to reach a host on its own.
#[derive(Clone)]
struct Side {
    host: HostId,
    login: Login,
    prompter: Arc<dyn Prompter>,
}

/// The saved hosts that admitted this directory operation, including any copy sources.
#[derive(Clone)]
struct DirectoryAdmission(Vec<(HostId, Arc<tokio::sync::Mutex<()>>)>);

impl DirectoryAdmission {
    /// A delayed SFTP operation may issue multiple requests. Check each poll
    /// under the same lock as retirement before letting it reach the adapter.
    async fn while_current<T>(
        &self,
        inner: &Inner,
        operation: impl Future<Output = Result<T, SftpError>>,
    ) -> Result<T, SftpError> {
        let mut changes = inner.retirements.subscribe();
        let mut operation = std::pin::pin!(operation);
        loop {
            let current = std::future::poll_fn(|cx| {
                let state = inner.lock();
                if self.0.iter().any(|(host, original)| {
                    !state
                        .gates
                        .get(host)
                        .is_some_and(|gate| Arc::ptr_eq(original, gate))
                }) {
                    return std::task::Poll::Ready(Err(SftpError::Cancelled));
                }
                operation.as_mut().poll(cx)
            });
            tokio::select! {
                biased;
                result = current => return result,
                _ = changes.changed() => {}
            }
        }
    }
}

#[derive(Clone)]
struct DirectoryPublication {
    admission: DirectoryAdmission,
    queue: std::sync::Weak<Inner>,
    side: Side,
    directory: crate::ports::RemoteCopyDirectory,
}

impl crate::ports::CopyDirectory for DirectoryPublication {
    fn unpublished(&self) -> Option<&str> {
        Some(&self.directory.work_path)
    }

    fn discard_empty(&self) -> crate::ports::BoxFuture<'_, Result<(), SftpError>> {
        Box::pin(async move {
            let queue = self.queue.upgrade().ok_or(SftpError::Closed)?;
            let epoch = queue.connections.host_epoch(&self.side.host);
            let ssh = queue
                .connections
                .authorized_live(&self.side.login, epoch)
                .map_err(|e| SftpError::Server(e.to_string()))?
                .ok_or(SftpError::Closed)?;
            let port = ssh
                .open_sftp()
                .await
                .map_err(|e| SftpError::Server(e.to_string()))?;
            check_remote_path(&queue, port.as_ref(), &self.directory.work_path).await?;
            self.admission
                .while_current(&queue, port.discard_empty_directory(&self.directory))
                .await
        })
    }

    fn with_prompter(
        &self,
        prompter: Arc<dyn Prompter>,
    ) -> Option<Arc<dyn crate::ports::CopyDirectory>> {
        let mut next = self.clone();
        next.side.prompter = prompter;
        Some(Arc::new(next))
    }

    fn destination_host(&self) -> Option<&HostId> {
        Some(&self.side.host)
    }

    fn finish(
        &self,
        stop: watch::Receiver<()>,
    ) -> crate::ports::BoxFuture<'_, Result<(), SftpError>> {
        self.publish(self.directory.clone(), stop)
    }

    fn finish_as(
        &self,
        name: String,
        stop: watch::Receiver<()>,
    ) -> crate::ports::BoxFuture<'_, Result<(), SftpError>> {
        let mut directory = self.directory.clone();
        let parent = tauminus_domain::remote_parent(&directory.destination).unwrap_or(".");
        directory.destination = remote_join(parent, &name);
        self.publish(directory, stop)
    }

    fn sibling_names(&self) -> crate::ports::BoxFuture<'_, Result<Vec<String>, SftpError>> {
        Box::pin(async move {
            let queue = self.queue.upgrade().ok_or(SftpError::Closed)?;
            let session = open_side(&queue, &self.side)
                .await
                .map_err(directory_open_error)?;
            let parent = tauminus_domain::remote_parent(&self.directory.destination).unwrap_or(".");
            check_remote_path(&queue, session.as_ref(), parent).await?;
            Ok(session
                .list(parent)
                .await?
                .into_iter()
                .map(|entry| entry.name)
                .collect())
        })
    }

    fn sibling_exists<'a>(
        &'a self,
        name: &'a str,
    ) -> crate::ports::BoxFuture<'a, Result<bool, SftpError>> {
        Box::pin(async move {
            let queue = self.queue.upgrade().ok_or(SftpError::Closed)?;
            let session = open_side(&queue, &self.side)
                .await
                .map_err(directory_open_error)?;
            let parent = tauminus_domain::remote_parent(&self.directory.destination).unwrap_or(".");
            check_remote_path(&queue, session.as_ref(), parent).await?;
            Ok(session
                .snapshot_metadata(&remote_join(parent, name))
                .await?
                .is_some())
        })
    }
}

fn directory_open_error(reason: Opened) -> SftpError {
    match reason {
        Opened::Refused(message) | Opened::Later(message) => SftpError::Server(message),
    }
}

impl DirectoryPublication {
    fn publish(
        &self,
        directory: crate::ports::RemoteCopyDirectory,
        mut stop: watch::Receiver<()>,
    ) -> crate::ports::BoxFuture<'_, Result<(), SftpError>> {
        Box::pin(async move {
            let queue = self.queue.upgrade().ok_or(SftpError::Closed)?;
            let session = tokio::select! {
                biased;
                _ = stop.changed() => return Err(SftpError::Cancelled),
                result = open_side(&queue, &self.side) => result,
            }
            .map_err(directory_open_error)?;
            let parent =
                tauminus_domain::remote_parent(&directory.destination).ok_or(SftpError::Changed)?;
            check_remote_path(&queue, session.as_ref(), parent).await?;
            check_remote_path(&queue, session.as_ref(), &directory.work_path).await?;
            self.admission
                .while_current(
                    &queue,
                    session.publish_directory_until(&directory, Some(&stop)),
                )
                .await
        })
    }
}

/// What a transfer needs to reach its host on its own. A host-to-host copy
/// has the destination here and the source in `origin`.
#[derive(Clone)]
struct Target {
    host: HostId,
    login: Login,
    prompter: Arc<dyn Prompter>,
    job: TransferJob,
    origin: Option<Side>,
    conflicts: bool,
    /// Revoke the old writable receipt once, including after a local recording failure.
    retire_upload: Arc<std::sync::atomic::AtomicBool>,
    approval: Option<FileVersion>,
}

impl Target {
    /// The destination, as a side.
    fn side(&self) -> Side {
        Side {
            host: self.host.clone(),
            login: self.login.clone(),
            prompter: Arc::clone(&self.prompter),
        }
    }

    /// Whether the transfer reaches the server of `login`, on either side,
    /// as the same account.
    fn uses(&self, login: &Login) -> bool {
        (self.host == login.host && same_login(&self.login, login))
            || self
                .origin
                .as_ref()
                .is_some_and(|o| o.host == login.host && same_login(&o.login, login))
    }
}

#[derive(Clone)]
struct ProjectDownload {
    files: Arc<crate::ProjectFiles>,
    scope: crate::ProjectScope,
    path: String,
    destination: TransferLocalPath,
    conflicts: bool,
    approval: Option<FileVersion>,
}

#[derive(Clone)]
enum QueuedTarget {
    Finished(Vec<HostId>),
    Remote(Box<Target>),
    Directory(Option<Arc<dyn crate::ports::CopyDirectory>>),
    Project(ProjectTransfer),
}

#[derive(Clone)]
enum ProjectTransfer {
    Download(Box<ProjectDownload>),
    Upload {
        host: HostRef,
        handle: Option<agent_upload::AgentUpload>,
    },
}

impl ProjectTransfer {
    fn saved_host(&self) -> Option<&HostId> {
        let host = match self {
            Self::Download(download) => &download.scope.host,
            Self::Upload { host, .. } => host,
        };
        match host {
            HostRef::Saved(id) => Some(id),
            HostRef::Local => None,
        }
    }

    fn release_upload(&mut self) {
        if let Self::Upload { handle, .. } = self {
            *handle = None;
        }
    }
}

impl QueuedTarget {
    // The queue history needs only labels and host IDs. A pending discard
    // owns a separate job, while paused and failed rows keep their authority.
    fn release_file_handles(&mut self) {
        if matches!(self, Self::Remote(_) | Self::Project(_)) {
            *self = Self::Finished(hosts_of(self));
        }
    }

    fn remote(&self) -> Option<&Target> {
        match self {
            Self::Remote(target) => Some(target),
            Self::Finished(_) | Self::Project(_) | Self::Directory(_) => None,
        }
    }
}

/// A discard to try again.
struct Pending {
    id: u64,
    key: String,
    target: Target,
    tries: u8,
}

/// Times a discard is tried again, one per session that opens.
const DISCARD_TRIES: u8 = 5;

struct Item {
    hosts: Vec<HostId>,
    /// Host removal stops work without issuing commands to clean up remote files.
    retired: bool,
    session: u64,
    direction: Direction,
    name: String,
    source: String,
    destination: String,
    /// Immediate native stage that admitted this row.
    parent_stage: Option<u64>,
    /// The outermost enclosing staged directory that has yet to publish.
    publication: Option<u64>,
    target: QueuedTarget,
    progress_tx: watch::Sender<TransferProgress>,
    progress: watch::Receiver<TransferProgress>,
    /// Dropped to stop the running worker.
    stop: Option<watch::Sender<()>>,
    resume: Option<Start>,
    note: Option<String>,
    conflict_version: Option<FileVersion>,
    directory_name: Option<String>,
    /// Why its part file could not be removed (see [`TransferState`]).
    leftover: Option<String>,
    /// The file it writes, as `writing` keys it.
    key: String,
    /// A worker has started it at least once, so part files may exist.
    ran: bool,
    /// When it last took its target, counted across items. A row whose
    /// target a later item took has no say over the part files any more.
    taken: u64,
    /// The last session its worker had, kept to discard part files. It may
    /// be dead: a download's part files are local.
    last: Option<Arc<dyn SftpPort>>,
}

/// A refused login: the login it was, and the error. A verdict belongs to that
/// login, not to every later login to a host of the same id.
struct Refusal {
    login: Login,
    cause: String,
}

/// A session left idle, the number of its stay, and the login it was opened
/// with.
type IdleSession = (Arc<dyn SftpPort>, u64, Login);

/// What a login resolves to, as a short hash: the same comparison as
/// [`same_login`], made storable. It changes when the host is edited to
/// another endpoint, route or identity.
fn login_fingerprint(login: &Login) -> String {
    replacement_account(&login.target, login.identity.as_ref())
}

/// Fingerprint for comparing a recovery record with a saved host without reading vault credentials.
fn replacement_account(
    target: &tauminus_domain::SshTarget,
    identity: Option<&tauminus_domain::IdentityId>,
) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let digest = Sha256::new()
        .chain_update(format!("{target:?}\n{identity:?}").as_bytes())
        .finalize();
    digest.iter().take(16).fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// Compare the transport, session options and identity from the saved host with the
/// login that created a transfer journal. This never opens the vault or a connection.
pub async fn saved_replacement_account<'a>(
    book: &crate::HostBook,
    host: &HostId,
    user: impl Into<Option<&'a tauminus_domain::UserName>>,
) -> Option<String> {
    let user = user.into();
    let inventory = book.reading().await;
    let mut target = inventory.resolve(host, user).ok()?;
    book.tune(&inventory, &mut target, host, user).ok()?;
    let identity = book.identity_in(&inventory, host).ok()?;
    // The vault identity may override the inventory username. Only the
    // fingerprint from an effective login identifies that account.
    if identity.is_some() {
        return None;
    }
    Some(replacement_account(&target, identity.as_ref()))
}

/// Whether two logins reach the same server as the same account: the same
/// resolved target (endpoint, jump hosts, proxy, authentication and host key
/// policy) and identity. This is the comparison the shared connection pool
/// makes, so a host edited since is a different login even with the same id.
fn same_login(a: &Login, b: &Login) -> bool {
    a.target == b.target && a.identity == b.identity
}

#[derive(Default)]
struct State {
    notices: Option<tokio::sync::broadcast::Sender<(Option<HostId>, TransferNotice)>>,
    sessions: HashMap<u64, Session>,
    next_session: u64,
    machine: TransferMachine,
    items: HashMap<u64, Item>,
    /// None while the tree is enumerated, then descendants still able to write.
    directories: HashMap<u64, Option<Vec<u64>>>,
    /// A detail view saw the child before its outer directory published or was abandoned.
    staged_acks: HashMap<u64, (u64, u64)>,
    limits: TransferLimits,
    /// Files a transfer is writing: local paths, and `host/remote path` on
    /// a server, so two never share a partial copy or race to rename.
    /// Each key maps to the item that holds it, so an item that is gone
    /// from the list can still free the key it took.
    writing: HashMap<String, u64>,
    /// Part files that could not be removed for want of a session, tried
    /// again when a session to the host opens.
    pending: Vec<Pending>,
    /// Items whose part files are being removed right now.
    cleaning: HashSet<u64>,
    conflict_preparing: HashSet<u64>,
    /// Items with a `leftover` note, so a new transfer of their file finds
    /// them without scanning every row.
    left: HashSet<u64>,
    /// Counts how many times a target was taken, for [`Item::taken`].
    take_seq: u64,
    /// Counts the sessions left idle, so each has its own expiry.
    idle_seq: u64,
    /// Hosts whose login was refused or cancelled, with the error.
    refused: Vec<Refusal>,
    /// Sessions a worker left for the next transfer of the host, for
    /// [`IDLE_AFTER`]. A transfer starting takes one instead of opening
    /// another, so a folder of small files pays the open once per slot.
    idle: HashMap<HostId, Vec<IdleSession>>,
    /// One login at a time per host, so a refusal is seen by the workers
    /// that waited behind it.
    gates: HashMap<HostId, Arc<tokio::sync::Mutex<()>>>,
}

type OpenTransferFile = fn(&Path) -> std::io::Result<std::fs::File>;

struct Inner {
    new_nonce: fn() -> u128,
    local_replacement_supported: fn(&Path) -> bool,
    recovery: std::sync::OnceLock<PathBuf>,
    native_transfer_paths: std::sync::OnceLock<OpenTransferFile>,
    fingerprints: Arc<tokio::sync::Semaphore>,
    retirements: watch::Sender<()>,
    connections: Arc<Connections>,
    state: Mutex<State>,
    started: tokio::time::Instant,
    /// Seconds since the epoch when this run began, the high bits of every
    /// owner token: item ids restart at 1 in each run, so a part file's
    /// owner from an earlier run is told from a live one by them.
    epoch: u64,
}

pub struct Files {
    inner: Arc<Inner>,
    destination: DestinationStage,
}

enum DestinationStage {
    /// Application callers can enqueue directly into an open directory.
    ByPath,
    /// The native picker resolved this destination before any asynchronous I/O.
    Selected(Option<u64>),
}

impl std::fmt::Debug for Files {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Files").finish_non_exhaustive()
    }
}

impl State {
    fn finished_transfer(
        &mut self,
        id: u64,
        outcome: TransferOutcome,
        completion_note: Option<String>,
    ) -> Result<TransferStatus, TransferTransitionError> {
        let status = self.machine.finish(id, outcome)?;
        let has_warning = completion_note.is_some();
        if let Some(item) = self.items.get_mut(&id) {
            item.note = completion_note;
        }
        match status {
            TransferStatus::Completed if has_warning => {
                self.notify_transfer(id, TransferNotice::CompletedWithWarning);
            }
            TransferStatus::Completed => self.notify_transfer(id, TransferNotice::Completed),
            TransferStatus::Failed => self.notify_transfer(id, TransferNotice::Failed),
            _ => {}
        }
        if matches!(
            status,
            TransferStatus::Completed | TransferStatus::Cancelled
        ) && let Some(item) = self.items.get_mut(&id)
        {
            item.target.release_file_handles();
        }
        Ok(status)
    }

    fn notify_transfer(&self, id: u64, notice: TransferNotice) {
        if let Some(notices) = &self.notices {
            let host = self.items.get(&id).and_then(|item| match &item.target {
                QueuedTarget::Finished(hosts) => hosts.first().cloned(),
                QueuedTarget::Remote(target) => Some(target.host.clone()),
                QueuedTarget::Project(project) => project.saved_host().cloned(),
                QueuedTarget::Directory(_) => self
                    .sessions
                    .get(&item.session)
                    .map(|session| session.host.clone()),
            });
            let _ = notices.send((host, notice));
        }
    }
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn fingerprint_reader(&self) -> OpenTransferFile {
        self.native_transfer_paths
            .get()
            .copied()
            .unwrap_or(|path| std::fs::File::open(path))
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

impl Files {
    pub fn new(connections: Arc<Connections>, new_nonce: fn() -> u128) -> Self {
        Self::with_local_replacement_check(connections, |_| false, new_nonce)
    }

    /// Supplies the native destination-volume check used before offering Replace.
    pub fn with_local_replacement_check(
        connections: Arc<Connections>,
        local_replacement_supported: fn(&Path) -> bool,
        new_nonce: fn() -> u128,
    ) -> Self {
        Self {
            destination: DestinationStage::ByPath,
            inner: Arc::new(Inner {
                new_nonce,
                local_replacement_supported,
                recovery: std::sync::OnceLock::new(),
                native_transfer_paths: std::sync::OnceLock::new(),
                retirements: watch::channel(()).0,
                connections,
                state: Mutex::default(),
                fingerprints: Arc::new(tokio::sync::Semaphore::new(2)),
                started: tokio::time::Instant::now(),
                epoch: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(1, |d| d.as_secs().max(1)),
            }),
        }
    }

    /// Keep the stage from the native destination check through queue admission.
    #[must_use]
    pub fn for_destination_stage(&self, stage: Option<u64>) -> Self {
        Self {
            inner: Arc::clone(&self.inner),
            destination: DestinationStage::Selected(stage),
        }
    }

    /// Recheck native transfer selections on every SFTP worker connection,
    /// including a new connection used only to inspect or discard a partial job.
    #[must_use]
    pub fn with_native_transfer_paths(
        self,
        open_regular: fn(&Path) -> std::io::Result<std::fs::File>,
    ) -> Self {
        self.inner
            .native_transfer_paths
            .get_or_init(|| open_regular);
        self
    }

    /// Set the private directory used by this installation before scheduling transfers.
    #[must_use]
    pub fn with_recovery_directory(self, state: PathBuf) -> Self {
        self.inner.recovery.get_or_init(|| state);
        self
    }

    /// Completed and failed transfers, for this device's notifications. No path or output leaves the queue.
    pub fn notice_events(
        &self,
    ) -> tokio::sync::broadcast::Receiver<(Option<HostId>, TransferNotice)> {
        self.inner
            .lock()
            .notices
            .get_or_insert_with(|| tokio::sync::broadcast::channel(256).0)
            .subscribe()
    }

    /// The owner token of item `id` in this run: see [`Inner::epoch`] and
    /// [`OWNER_ID_BITS`].
    pub fn owner_token(&self, id: u64) -> u64 {
        (self.inner.epoch << OWNER_ID_BITS) | (id & ((1 << OWNER_ID_BITS) - 1))
    }

    /// What the queue reads from the settings now.
    pub fn limits(&self) -> TransferLimits {
        self.inner.lock().limits
    }

    /// Applies the settings the queue reads (`files.concurrent` and
    /// `files.historyKeep`). A raised concurrency starts queued items at
    /// once; a lowered one stops nothing and holds the next item back until
    /// fewer than that run. A smaller history drops the oldest rows.
    pub fn set_limits(&self, limits: TransferLimits) {
        let limits = TransferLimits {
            concurrent: limits.concurrent.clamp(1, 8),
            history_keep: limits.history_keep.min(tauminus_domain::DEFAULT_HISTORY),
        };
        {
            let mut state = self.inner.lock();
            state.limits = limits;
            prune(&mut state);
        }
        pump(&self.inner);
    }

    /// Opens SFTP to `login`'s host, on its shared connection.
    pub async fn open(
        &self,
        login: &Login,
        prompter: Arc<dyn Prompter>,
    ) -> Result<u64, FilesError> {
        self.open_observed(login, prompter, None).await
    }

    /// Opens a browse session and optionally notifies its view when that SSH transport closes.
    /// Closing the browse session releases the observer independently of queued transfers.
    pub async fn open_observed(
        &self,
        login: &Login,
        prompter: Arc<dyn Prompter>,
        on_closed: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<u64, FilesError> {
        let admission = {
            let mut state = self.inner.lock();
            if state.sessions.len() >= MAX_SESSIONS {
                return Err(FilesError::TooManySessions);
            }
            Arc::clone(state.gates.entry(login.host.clone()).or_default())
        };
        let connection = self
            .inner
            .connections
            .acquire(login, Arc::clone(&prompter))
            .await?;
        let sftp = connection.open_sftp().await?;
        let mut state = self.inner.lock();
        if !state
            .gates
            .get(&login.host)
            .is_some_and(|gate| Arc::ptr_eq(gate, &admission))
        {
            return Err(FilesError::NoSession);
        }
        if state.sessions.len() >= MAX_SESSIONS {
            return Err(FilesError::TooManySessions);
        }
        // The user is logging in to this host again on purpose.
        state.refused.retain(|r| r.login.host != login.host);
        let session = Arc::clone(&sftp);
        state.next_session += 1;
        let id = state.next_session;
        let (lifetime, ended) = tokio::sync::oneshot::channel();
        state.sessions.insert(
            id,
            Session {
                _browse_lifetime: lifetime,
                host: login.host.clone(),
                sftp,
                login: login.clone(),
                prompter,
            },
        );
        drop(state);
        if let Some(on_closed) = on_closed {
            tokio::spawn(async move {
                tokio::select! { biased; _ = ended => {}, () = connection.closed() => on_closed() }
            });
        }
        retry_discards(&self.inner, login, session);
        Ok(id)
    }

    /// Ends a browse session. Transfers it queued go on: they hold their
    /// own sessions.
    pub fn close(&self, id: u64) {
        self.inner.lock().sessions.remove(&id);
    }

    /// Queue an editor download using its anchored project reader for local and SFTP files.
    pub fn download_project(
        &self,
        files: Arc<crate::ProjectFiles>,
        scope: crate::ProjectScope,
        path: &str,
        into: &Path,
    ) -> Result<u64, FilesError> {
        self.download_project_as(files, scope, path, into, None)
    }

    /// Queue a local file under a chosen name, with interactive conflict handling.
    pub fn download_project_as(
        &self,
        files: Arc<crate::ProjectFiles>,
        scope: crate::ProjectScope,
        path: &str,
        into: &Path,
        choice: Option<(&str, Option<FileVersion>)>,
    ) -> Result<u64, FilesError> {
        self.download_project_selected(files, scope, path, &into.into(), choice)
    }

    /// Queue a project source into a destination retained from a native selection.
    pub fn download_project_selected(
        &self,
        files: Arc<crate::ProjectFiles>,
        scope: crate::ProjectScope,
        path: &str,
        into: &TransferLocalPath,
        choice: Option<(&str, Option<FileVersion>)>,
    ) -> Result<u64, FilesError> {
        let base = choice.map_or_else(|| path.rsplit('/').next().unwrap_or(path), |(name, _)| name);
        let validate = if scope.host == HostRef::Local {
            tauminus_domain::native_transfer_name
        } else {
            local_name
        };
        let name = validate(base, LocalOs::current())
            .map_err(|e| FilesError::Name(base.to_owned(), e))?
            .to_owned();
        let destination = into.child(&name);
        let label = destination.display().to_string();
        self.queue(
            0,
            &[],
            Direction::Download,
            name,
            format!("{}/{}", scope.root.as_str().trim_end_matches('/'), path),
            label.clone(),
            target_key(&label),
            QueuedTarget::Project(ProjectTransfer::Download(Box::new(ProjectDownload {
                files,
                scope,
                path: path.to_owned(),
                destination,
                conflicts: choice.is_some(),
                approval: choice.and_then(|(_, approval)| approval),
            }))),
        )
    }

    /// Reserves a queue row for the directory mode, without occupying a worker slot.
    pub fn directory(
        &self,
        session: u64,
        source_sessions: &[u64],
        path: &str,
        name: &str,
        handle: Arc<dyn crate::ports::CopyDirectory>,
    ) -> Result<u64, FilesError> {
        self.queue(
            session,
            source_sessions,
            Direction::Copy,
            name.to_owned(),
            path.to_owned(),
            path.to_owned(),
            format!("directory/{session}/{path}"),
            QueuedTarget::Directory(Some(handle)),
        )
    }

    /// Stages a directory and queues its publication on the original destination.
    pub async fn stage_remote_directory(
        &self,
        session: u64,
        source_sessions: &[u64],
        name: &str,
        path: &str,
        mode: u32,
        modified: Option<u64>,
    ) -> Result<(u64, String), FilesError> {
        self.stage_remote_directory_for_copy(
            session,
            source_sessions,
            name,
            path,
            (mode, modified),
            false,
        )
        .await
    }

    /// Stages a directory using the publication rule of the originating file copy.
    pub async fn stage_remote_directory_for_copy(
        &self,
        session: u64,
        source_sessions: &[u64],
        name: &str,
        path: &str,
        (mode, modified): (u32, Option<u64>),
        interactive: bool,
    ) -> Result<(u64, String), FilesError> {
        let (side, sftp, admission) = {
            let state = self.inner.lock();
            let destination = state.sessions.get(&session).ok_or(FilesError::NoSession)?;
            let mut gates = Vec::new();
            for id in std::iter::once(&session).chain(source_sessions) {
                let host = &state.sessions.get(id).ok_or(FilesError::NoSession)?.host;
                if !gates.iter().any(|(h, _)| h == host) {
                    let gate = state.gates.get(host).ok_or(FilesError::NoSession)?;
                    gates.push((host.clone(), Arc::clone(gate)));
                }
            }
            let side = Side {
                host: destination.host.clone(),
                login: destination.login.clone(),
                prompter: Arc::clone(&destination.prompter),
            };
            (
                side,
                Arc::clone(&destination.sftp),
                DirectoryAdmission(gates),
            )
        };
        let directory = admission
            .while_current(&self.inner, async {
                match sftp
                    .copy_directory_for_choice(path, mode, modified, interactive)
                    .await
                {
                    Err(SftpError::Exists(_)) if interactive => {
                        // Stage privately under an unused sibling. A guarded
                        // publication still targets the originally chosen name.
                        let parent = tauminus_domain::remote_parent(path).unwrap_or(".");
                        let nonce = (self.inner.new_nonce)() >> 64;
                        let spare = remote_join(parent, &format!(".tauminus-copy-{nonce:016x}"));
                        let mut directory = sftp
                            .copy_directory_for_choice(&spare, mode, modified, true)
                            .await?;
                        path.clone_into(&mut directory.destination);
                        Ok(directory)
                    }
                    other => other,
                }
            })
            .await?;
        let work_path = directory.work_path.clone();
        let job = DirectoryPublication {
            queue: Arc::downgrade(&self.inner),
            side,
            directory,
            admission,
        };
        let job = Arc::new(job);
        match self.directory(session, source_sessions, path, name, job.clone()) {
            Ok(row) => Ok((row, work_path)),
            Err(error) => {
                // An ordinary queue rejection cleans up the receipt. A retired
                // participant leaves the staging directory on its original host.
                match job
                    .admission
                    .while_current(&self.inner, sftp.discard_empty_directory(&job.directory))
                    .await
                {
                    Ok(()) | Err(SftpError::Cancelled) => Err(error),
                    Err(discard) => Err(discard.into()),
                }
            }
        }
    }

    /// Releases a directory whose dependency list was composed by a native caller.
    pub fn seal_directory(&self, id: u64, children: Vec<u64>) -> Result<(), FilesError> {
        self.seal(id, Some(children))
    }

    /// The IPC planner signals completion. The queue owns the dependency list.
    pub fn seal_staged_directory(&self, id: u64) -> Result<(), FilesError> {
        self.seal(id, None)
    }

    fn seal(&self, id: u64, children: Option<Vec<u64>>) -> Result<(), FilesError> {
        {
            let mut state = self.inner.lock();
            let children = children.unwrap_or_else(|| {
                state
                    .items
                    .iter()
                    .filter_map(|(&row, item)| (item.parent_stage == Some(id)).then_some(row))
                    .collect()
            });
            if children.iter().any(|child| *child <= id) {
                return Err(FilesError::Sftp(SftpError::Server(
                    "Invalid directory dependency".into(),
                )));
            }
            if matches!(
                state.machine.status(id),
                None | Some(TransferStatus::Cancelled)
            ) {
                return Ok(());
            }
            let waiting = state
                .directories
                .get_mut(&id)
                .ok_or(FilesError::NoTransfer)?;
            if waiting.is_some() {
                return Err(FilesError::Sftp(SftpError::Server(
                    "Directory already sealed".into(),
                )));
            }
            *waiting = Some(children);
        }
        pump(&self.inner);
        Ok(())
    }

    /// Native name for the endpoint requesting access to transfer paths.
    pub fn transfer_endpoint(&self, id: u64) -> Result<String, FilesError> {
        let (host, login, _) = self.session_parts(id)?;
        let endpoint = &login.target.destination;
        Ok(format!(
            "{} — {}@{}:{}",
            host, endpoint.user, endpoint.host, endpoint.port
        ))
    }

    /// Whether the planner can still enqueue children under this queue row.
    pub fn unsealed_directory(&self, row: u64) -> bool {
        matches!(self.inner.lock().directories.get(&row), Some(None))
    }

    /// Abandon a retired planner's unsealed directories and their unfinished
    /// work. Accepted seals retain their descendants even if their reply was lost.
    pub fn cancel_unsealed_directories(&self, candidates: &[u64]) {
        self.cancel_many(&self.retire_directory_admissions(candidates));
    }

    /// Close admission under the seal lock before scheduling asynchronous cleanup.
    pub fn retire_directory_admissions(&self, candidates: &[u64]) -> Vec<u64> {
        let mut abandoned = {
            let mut state = self.inner.lock();
            let open: HashSet<_> = candidates
                .iter()
                .copied()
                .filter(|id| matches!(state.directories.get(id), Some(None)))
                .collect();
            if open.is_empty() {
                return Vec::new();
            }
            // Claim these rows under the same lock that accepts a seal.
            for id in &open {
                state.directories.remove(id);
            }
            state
                .items
                .iter()
                .filter_map(|(&row, item)| {
                    let owned = open.contains(&row)
                        || (!matches!(item.target, QueuedTarget::Directory(_))
                            && item.parent_stage.is_some_and(|owner| open.contains(&owner)));
                    (owned
                        && !matches!(
                            state.machine.status(row),
                            None | Some(
                                TransferStatus::Completed
                                    | TransferStatus::Skipped
                                    | TransferStatus::Cancelled
                            )
                        ))
                    .then_some(row)
                })
                .collect::<Vec<_>>()
        };
        // Children entered the queue after their private parent.
        abandoned.sort_unstable_by(|left, right| right.cmp(left));
        abandoned
    }

    /// A live, unpublished directory is a destination derived from an earlier
    /// transfer. A path saved in the view cannot recreate that receipt.
    pub fn transfer_stage(&self, id: u64, path: &str) -> Option<(u64, String)> {
        let state = self.inner.lock();
        state
            .directories
            .keys()
            .filter_map(|row| {
                let item = state.items.get(row)?;
                if item.session != id {
                    return None;
                }
                let QueuedTarget::Directory(Some(handle)) = &item.target else {
                    return None;
                };
                let work = handle.unpublished()?;
                let inside = if id == 0 {
                    Path::new(path).starts_with(work)
                } else {
                    path == work
                        || path
                            .strip_prefix(work)
                            .is_some_and(|rest| rest.starts_with('/'))
                };
                inside.then_some((*row, work))
            })
            .max_by_key(|(_, work)| work.len())
            .map(|(row, work)| (row, work.to_owned()))
    }

    /// The session's files, for listing and changes.
    pub fn sftp(&self, id: u64) -> Result<Arc<dyn SftpPort>, FilesError> {
        self.inner
            .lock()
            .sessions
            .get(&id)
            .map(|s| Arc::clone(&s.sftp))
            .ok_or(FilesError::NoSession)
    }

    /// Queues `remote` to be copied into the local folder `into`, under its
    /// own name once that is checked: a name the server chose never leaves
    /// the folder or hides what it is.
    pub fn download(
        &self,
        id: u64,
        remote: &str,
        into: &Path,
        overwrite: bool,
    ) -> Result<u64, FilesError> {
        self.download_as(id, remote, into, overwrite, None)
    }

    /// Queue a download under a checked destination component.
    pub fn download_as(
        &self,
        id: u64,
        remote: &str,
        into: &Path,
        overwrite: bool,
        name: Option<(&str, Option<FileVersion>)>,
    ) -> Result<u64, FilesError> {
        self.download_selected(id, remote, &into.into(), overwrite, name)
    }

    /// Queue a server file into the held native destination folder.
    pub fn download_selected(
        &self,
        id: u64,
        remote: &str,
        into: &TransferLocalPath,
        overwrite: bool,
        name: Option<(&str, Option<FileVersion>)>,
    ) -> Result<u64, FilesError> {
        let original = remote
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(remote);
        let conflicts = name.is_some();
        let approval = name.and_then(|(_, approval)| approval);
        let overwrite = if conflicts {
            approval.is_some()
        } else {
            overwrite
        };
        let base = name.map_or(original, |(name, _)| name);
        let name = local_name(base, LocalOs::current())
            .map_err(|e| FilesError::Name(base.to_owned(), e))?
            .to_owned();
        let (host, login, prompter) = self.session_parts(id)?;
        let local = into.child(&name);
        let key = target_key(&local.display().to_string());
        let job = Download {
            recovery: self.inner.recovery.get().cloned(),
            remote: remote.to_owned(),
            local: local.clone(),
            host: host.to_string(),
            overwrite,
            resume: true,
            max: None,
            owner: 0,
        };
        self.queue(
            id,
            &[],
            Direction::Download,
            name,
            remote.to_owned(),
            local.display().to_string(),
            key,
            QueuedTarget::Remote(Box::new(Target {
                retire_upload: Arc::default(),
                host,
                login,
                prompter,
                job: TransferJob::Download(job),
                origin: None,
                conflicts,
                approval,
            })),
        )
    }

    /// Queues the local file `local` to be copied into the remote folder
    /// `into`, under its name. `state` keeps what a resume needs.
    pub fn upload(
        &self,
        id: u64,
        local: &Path,
        into: &str,
        overwrite: bool,
        state: PathBuf,
    ) -> Result<u64, FilesError> {
        self.upload_as(id, local, into, overwrite, state, None)
    }

    /// Queue an upload under a checked destination component.
    pub fn upload_as(
        &self,
        id: u64,
        local: &Path,
        into: &str,
        overwrite: bool,
        state: PathBuf,
        name: Option<(&str, Option<FileVersion>)>,
    ) -> Result<u64, FilesError> {
        self.upload_selected(id, &local.into(), into, overwrite, state, name)
    }

    /// An upload keeps its selected native parent and regular file across retries.
    pub fn upload_selected(
        &self,
        id: u64,
        local: &TransferLocalPath,
        into: &str,
        overwrite: bool,
        state: PathBuf,
        name: Option<(&str, Option<FileVersion>)>,
    ) -> Result<u64, FilesError> {
        let original = local
            .named()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| {
                FilesError::Sftp(SftpError::Local(std::io::Error::other("not a file")))
            })?;
        let conflicts = name.is_some();
        let approval = name.and_then(|(_, approval)| approval);
        let overwrite = if conflicts {
            approval.is_some()
        } else {
            overwrite
        };
        let name = name.map_or(Ok(original), |(name, _)| {
            checked_component(name, tauminus_domain::native_transfer_name, LocalOs::Unix)
        })?;
        let (host, login, prompter) = self.session_parts(id)?;
        let remote = remote_join(into, &name);
        // By host, not session: two sessions to one host share the file.
        let key = remote_key(&host, &remote);
        let job = Upload {
            local: local.to_owned(),
            remote: remote.clone(),
            host: host.to_string(),
            destination_login: Some(login_fingerprint(&login)),
            overwrite,
            state,
            resume: true,
            owner: 0,
        };
        self.queue(
            id,
            &[],
            Direction::Upload,
            name,
            local.display().to_string(),
            remote,
            key,
            QueuedTarget::Remote(Box::new(Target {
                retire_upload: Arc::default(),
                host,
                login,
                prompter,
                job: TransferJob::Upload(job),
                origin: None,
                conflicts,
                approval,
            })),
        )
    }

    /// Queues the file `from` of the session `source` to be copied into the
    /// folder `into` of the session `destination`, under its name. The
    /// bytes stream through this machine and touch no file on it: `state`
    /// keeps only the small record a resume needs. The two sessions may be
    /// to one host or to two.
    ///
    /// # Errors
    /// [`FilesError::NoSession`], [`FilesError::Name`], [`FilesError::Busy`]
    /// or [`FilesError::TooManyTransfers`].
    pub fn copy(
        &self,
        source: u64,
        from: &str,
        destination: u64,
        into: &str,
        overwrite: bool,
        state: PathBuf,
    ) -> Result<u64, FilesError> {
        self.copy_as((source, from), (destination, into), overwrite, state, None)
    }

    /// Queue a host-to-host copy under a checked destination component.
    pub fn copy_as(
        &self,
        (source, from): (u64, &str),
        (destination, into): (u64, &str),
        overwrite: bool,
        state: PathBuf,
        name: Option<(&str, Option<FileVersion>)>,
    ) -> Result<u64, FilesError> {
        let original = from
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(from);
        let conflicts = name.is_some();
        let approval = name.and_then(|(_, approval)| approval);
        let overwrite = if conflicts {
            approval.is_some()
        } else {
            overwrite
        };
        let base = name.map_or(original, |(name, _)| name);
        let name = local_name(base, LocalOs::Unix)
            .map_err(|e| FilesError::Name(base.to_owned(), e))?
            .to_owned();
        let (from_host, from_login, from_prompter) = self.session_parts(source)?;
        let (host, login, prompter) = self.session_parts(destination)?;
        let to = remote_join(into, &name);
        // The target is `into/name`, so a folder that holds the source
        // gives the source itself. Compared by path on the same saved host;
        // the copy compares what the server resolves before it starts.
        if from_host == host && lexical(from) == lexical(&to) {
            return Err(FilesError::SameFile(to));
        }
        let key = remote_key(&host, &to);
        let job = HostCopy {
            from: from.to_owned(),
            from_host: from_host.to_string(),
            to: to.clone(),
            to_host: host.to_string(),
            from_login: login_fingerprint(&from_login),
            to_login: login_fingerprint(&login),
            overwrite,
            state,
            resume: true,
            owner: 0,
        };
        self.queue(
            destination,
            &[source],
            Direction::Copy,
            name,
            format!("{from_host}:{from}"),
            format!("{host}:{to}"),
            key,
            QueuedTarget::Remote(Box::new(Target {
                retire_upload: Arc::default(),
                host,
                login,
                prompter,
                job: TransferJob::Copy(job),
                origin: Some(Side {
                    host: from_host,
                    login: from_login,
                    prompter: from_prompter,
                }),
                conflicts,
                approval,
            })),
        )
    }

    /// Stops a running transfer and keeps its part file, or holds a queued
    /// one back. Pausing is not possible once it ended.
    ///
    /// # Errors
    /// [`FilesError::NoTransfer`] or [`FilesError::Transition`].
    pub fn pause(&self, transfer: u64) -> Result<(), FilesError> {
        let mut state = self.inner.lock();
        let effect = state.machine.pause(transfer)?;
        if effect == TransferEffect::Signal {
            signal(&mut state, transfer);
        }
        Ok(())
    }

    /// Puts a paused transfer back in the queue at its old place. The tail
    /// check of the resume rules runs when it starts.
    ///
    /// # Errors
    /// [`FilesError::NoTransfer`], [`FilesError::Transition`] or
    /// [`FilesError::Busy`] when another transfer took its target.
    pub fn resume(&self, transfer: u64) -> Result<(), FilesError> {
        self.requeue(transfer, TransferMachine::resume, None)
    }

    /// Resumes with authentication dialogs owned by the current view.
    ///
    /// # Errors
    /// As [`Files::resume`].
    pub fn resume_with_prompter(
        &self,
        transfer: u64,
        prompter: Arc<dyn Prompter>,
    ) -> Result<(), FilesError> {
        self.requeue(transfer, TransferMachine::resume, Some(prompter))
    }

    /// Queues a failed transfer again. It resumes from its part file or
    /// transfers again, as the resume rules decide when it starts.
    ///
    /// # Errors
    /// As [`Files::resume`].
    pub fn retry(&self, transfer: u64) -> Result<(), FilesError> {
        self.requeue(transfer, TransferMachine::retry, None)
    }

    /// Queues a failed transfer with authentication dialogs owned by the current view.
    ///
    /// # Errors
    /// As [`Files::resume`].
    pub fn retry_with_prompter(
        &self,
        transfer: u64,
        prompter: Arc<dyn Prompter>,
    ) -> Result<(), FilesError> {
        self.requeue(transfer, TransferMachine::retry, Some(prompter))
    }

    fn requeue(
        &self,
        transfer: u64,
        step: fn(&mut TransferMachine, u64) -> Result<(), TransferTransitionError>,
        prompter: Option<Arc<dyn Prompter>>,
    ) -> Result<(), FilesError> {
        {
            let mut state = self.inner.lock();
            if reselect_disconnected_upload(&mut state, transfer) {
                return Err(FilesError::ReselectUpload);
            }
            let item = state.items.get(&transfer).ok_or(FilesError::NoTransfer)?;
            if state.cleaning.contains(&transfer) {
                return Err(FilesError::Busy(item.key.clone()));
            }
            if item.retired {
                return Err(FilesError::NoSession);
            }
            let hosts = match &item.target {
                QueuedTarget::Remote(target) => Some((
                    target.host.clone(),
                    target.origin.as_ref().map(|side| side.host.clone()),
                )),
                QueuedTarget::Directory(Some(handle)) => {
                    handle.destination_host().map(|host| (host.clone(), None))
                }
                _ => None,
            };
            let took = claim(&mut state, transfer)?;
            // The target and source of other transfers may have changed
            // hands since this one stopped.
            let target = state
                .items
                .get(&transfer)
                .map(|i| (i.target.clone(), i.key.clone()));
            if let Some((target, key)) = target
                && let Err(error) = check_source(&state, Some(transfer), &target, &key)
            {
                if took {
                    release(&mut state, transfer);
                }
                return Err(error);
            }
            if let Err(error) = step(&mut state.machine, transfer) {
                if took {
                    release(&mut state, transfer);
                }
                return Err(error.into());
            }
            // A retry takes responsibility for the durable receipts. An earlier
            // queued discard must never act on the new run's paused stage.
            state.pending.retain(|pending| pending.id != transfer);
            // A user action clears the verdict of the hosts it reaches.
            if let Some((host, origin)) = hosts {
                state
                    .refused
                    .retain(|r| r.login.host != host && origin.as_ref() != Some(&r.login.host));
            }
            if let Some(item) = state.items.get_mut(&transfer) {
                if let Some(prompter) = prompter {
                    match &mut item.target {
                        QueuedTarget::Remote(target) => {
                            if let Some(origin) = &mut target.origin {
                                origin.prompter = Arc::clone(&prompter);
                            }
                            target.prompter = prompter;
                        }
                        QueuedTarget::Directory(Some(handle)) => {
                            if let Some(next) = handle.with_prompter(prompter) {
                                *handle = next;
                            }
                        }
                        _ => {}
                    }
                }
                item.note = None;
            }
        }
        pump(&self.inner);
        Ok(())
    }

    /// Stops a transfer for good and removes its part files. False when it
    /// had already ended.
    pub fn cancel(&self, transfer: u64) -> bool {
        let changed = cancel_one(&self.inner, transfer);
        pump(&self.inner);
        changed
    }

    /// Cancels each of `transfers`, a group, and returns how many were
    /// still cancellable.
    pub fn cancel_many(&self, transfers: &[u64]) -> usize {
        // A group is at most the items there can be.
        let mut seen = HashSet::new();
        let cancelled = transfers
            .iter()
            .take(2 * MAX_QUEUED)
            .filter(|id| seen.insert(**id))
            .filter(|id| cancel_one(&self.inner, **id))
            .count();
        pump(&self.inner);
        cancelled
    }

    /// Cancels every transfer of `host` that has not finished, waiting, running
    /// or paused, on either side of a copy, and lets go of the host's file
    /// sessions and idle connections. Finished rows stay as they are. Returns
    /// how many transfers it cancelled.
    pub fn cancel_host(&self, host: &HostId) -> usize {
        let mut state = self.inner.lock();
        state.sessions.retain(|_, session| session.host != *host);
        state.idle.remove(host);
        if state.gates.remove(host).is_some() {
            self.inner.retirements.send_replace(());
        }
        state.pending.retain(|pending| {
            &pending.target.host != host
                && pending
                    .target
                    .origin
                    .as_ref()
                    .is_none_or(|side| &side.host != host)
        });
        let mut cancelled = 0;
        let rows = state.machine.list();
        for row in rows {
            let Some(item) = state.items.get_mut(&row.id) else {
                continue;
            };
            if !item.hosts.contains(host) {
                continue;
            }
            item.retired = true;
            item.stop = None;
            item.last = None;
            if let QueuedTarget::Directory(handle) = &mut item.target {
                *handle = None;
            }
            if matches!(
                row.status,
                TransferStatus::Queued
                    | TransferStatus::Transferring
                    | TransferStatus::Paused
                    | TransferStatus::Conflict
            ) && let Ok(effect) = state.machine.cancel(row.id)
            {
                match effect {
                    TransferEffect::Signal => signal(&mut state, row.id),
                    TransferEffect::Discard => release(&mut state, row.id),
                    TransferEffect::None => {}
                }
                cancelled += 1;
            }
        }
        prune(&mut state);
        drop(state);
        pump(&self.inner);
        cancelled
    }

    /// Removes the finished rows: Completed, Failed and Cancelled. It
    /// names no file and deletes none, so what was transferred stays. A
    /// part file a Failed item left stays too, and adding the same file
    /// again resumes it. Returns how many rows went.
    pub fn clear_history(&self) -> usize {
        let mut state = self.inner.lock();
        let mut held = unresolved_children(&state);
        held.extend(&state.conflict_preparing);
        let gone = state.machine.clear_history_except(&held);
        for id in &gone {
            state.items.remove(id);
            state.staged_acks.remove(id);
        }
        let count = gone.len();
        drop(state);
        pump(&self.inner);
        count
    }

    /// Every transfer waiting, running, paused, or finished lately, oldest
    /// first. O(n log n). A finished row is returned until the view
    /// acknowledges it ([`Files::acknowledge`]); a Failed row stays until it
    /// is retried, cancelled or cleared.
    pub fn transfers(&self) -> Vec<TransferState> {
        let mut state = self.inner.lock();
        let rows: Vec<TransferState> = state
            .machine
            .list()
            .into_iter()
            .filter_map(|shown| {
                let reselect_upload = reselect_disconnected_upload(&mut state, shown.id);
                let item = state.items.get(&shown.id)?;
                let progress = *item.progress.borrow();
                let (speed, seconds_left) = state
                    .machine
                    .rate(shown.id, progress.total.saturating_sub(progress.done));
                Some(TransferState {
                    id: shown.id,
                    session: item.session,
                    direction: item.direction,
                    name: item.name.clone(),
                    source: item.source.clone(),
                    destination: item.destination.clone(),
                    publication_pending: item.publication.is_some(),
                    hosts: item.hosts.clone(),
                    progress,
                    status: shown.status,
                    cause: shown.cause,
                    conflict_version: item.conflict_version,
                    note: item.note.clone().filter(|_| {
                        shown.status == TransferStatus::Completed
                            || (shown.status == TransferStatus::Transferring && !shown.stopping)
                    }),
                    stop_requested: state.machine.stop_of(shown.id),
                    reselect_upload,
                    resume: item.resume.filter(|_| {
                        matches!(
                            shown.status,
                            TransferStatus::Paused | TransferStatus::Failed
                        )
                    }),
                    speed,
                    seconds_left,
                    leftover: item.leftover.clone(),
                    cleaning: state.cleaning.contains(&shown.id),
                    revision: state.machine.revision(shown.id)?,
                })
            })
            .collect();
        rows
    }

    /// The view handled the outcome of each finished transfer named by
    /// `(id, revision)`: it applied the row as [`Files::transfers`] gave it
    /// and is still showing it. Those rows may now go, as the history
    /// setting says. Until then a finished row stays, so a view that closed
    /// with a read in flight, or that never asked, leaves its outcome for the
    /// next one. An acknowledgement of a row that is still being cleaned, or
    /// that changed since the revision named (a cleanup ended, a note was
    /// set), does nothing, and neither does one for an unknown, unfinished or
    /// already acknowledged row. Unread rows are bounded like Failed ones,
    /// the oldest going first.
    pub fn acknowledge(&self, acks: &[(u64, u64)]) {
        let mut state = self.inner.lock();
        for &(id, revision) in acks.iter().take(2 * MAX_QUEUED) {
            if state.cleaning.contains(&id) {
                continue;
            }
            if let Some(owner) = state.items.get(&id).and_then(|item| item.publication)
                && state.machine.status(id) == Some(TransferStatus::Completed)
            {
                // A newer publication revision will need its own acknowledgement. If the
                // owner is cancelled instead, this still describes the unpublished child.
                if state.machine.revision(id) == Some(revision) {
                    state.staged_acks.insert(id, (owner, revision));
                }
            } else {
                state.machine.acknowledge(&[(id, revision)]);
            }
        }
        prune(&mut state);
    }

    fn session_parts(&self, id: u64) -> Result<(HostId, Login, Arc<dyn Prompter>), FilesError> {
        let state = self.inner.lock();
        let session = state.sessions.get(&id).ok_or(FilesError::NoSession)?;
        Ok((
            session.host.clone(),
            session.login.clone(),
            Arc::clone(&session.prompter),
        ))
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "one call site per direction, each naming every part of the item"
    )]
    fn queue(
        &self,
        session: u64,
        source_sessions: &[u64],
        direction: Direction,
        name: String,
        source: String,
        destination: String,
        key: String,
        target: QueuedTarget,
    ) -> Result<u64, FilesError> {
        let (progress_tx, progress) = watch::channel(TransferProgress::default());
        let id = {
            let mut state = self.inner.lock();
            if session != 0 && !state.sessions.contains_key(&session) {
                return Err(FilesError::NoSession);
            }
            let mut hosts = hosts_of(&target);
            for source in source_sessions {
                let host = &state
                    .sessions
                    .get(source)
                    .ok_or(FilesError::NoSession)?
                    .host;
                if !hosts.contains(host) {
                    hosts.push(host.clone());
                }
            }
            if state.writing.contains_key(&key) {
                return Err(FilesError::Busy(key));
            }
            check_source(&state, None, &target, &key)?;
            // A large tree of failed jobs still needs every child's retry state.
            // Apply backpressure before that state exceeds the queue budget.
            if state.items.len() >= MAX_QUEUED * 2
                && unresolved_children(&state).len() >= MAX_QUEUED
            {
                return Err(FilesError::TooManyTransfers);
            }
            let (destination, parent_stage, publication) =
                published_destination(&state, session, direction, &target, destination);
            if matches!(self.destination, DestinationStage::Selected(expected) if expected != parent_stage)
                || parent_stage
                    .is_some_and(|row| !matches!(state.directories.get(&row), Some(None)))
            {
                return Err(FilesError::NoTransfer);
            }
            let id = if matches!(target, QueuedTarget::Directory(_)) {
                let id = state.machine.add_deferred()?;
                state.directories.insert(id, None);
                id
            } else {
                state.machine.add()?
            };
            state.writing.insert(key.clone(), id);
            state.take_seq += 1;
            let taken = state.take_seq;
            // The part file is recorded as this item's, so a discard for an
            // older row of the same file leaves it alone.
            let mut target = target;
            let owner = self.owner_token(id);
            if let QueuedTarget::Remote(remote) = &mut target {
                match &mut remote.job {
                    TransferJob::Download(job) => job.owner = owner,
                    TransferJob::Upload(job) => job.owner = owner,
                    TransferJob::Copy(job) => job.owner = owner,
                }
            }
            // A new transfer of the file resumes or replaces what a
            // cancelled one could not remove.
            supersede(&mut state, &key, id);
            state.items.insert(
                id,
                Item {
                    hosts,
                    retired: false,
                    session,
                    direction,
                    name,
                    source,
                    destination,
                    parent_stage,
                    publication,
                    target,
                    progress_tx,
                    progress,
                    stop: None,
                    resume: None,
                    note: None,
                    conflict_version: None,
                    directory_name: None,
                    leftover: None,
                    key,
                    ran: false,
                    taken,
                    last: None,
                },
            );
            id
        };
        pump(&self.inner);
        Ok(id)
    }
}

type ValidateName = fn(&str, LocalOs) -> Result<&str, tauminus_domain::SftpNameError>;

fn checked_component(
    name: &str,
    validate: ValidateName,
    os: LocalOs,
) -> Result<String, FilesError> {
    validate(name, os)
        .map(str::to_owned)
        .map_err(|error| FilesError::Name(name.to_owned(), error))
}

/// Resolve a private directory receipt to the path and publication its descendants share.
fn published_destination(
    state: &State,
    session: u64,
    direction: Direction,
    target: &QueuedTarget,
    destination: String,
) -> (String, Option<u64>, Option<u64>) {
    let local = session == 0 || direction == Direction::Download;
    let path = match target.remote().map(|remote| &remote.job) {
        Some(TransferJob::Copy(job)) => job.to.as_str(),
        _ => destination.as_str(),
    };
    // The most specific receipt already carries its outermost publication and final path.
    let parent = state
        .directories
        .keys()
        .filter_map(|id| {
            let dir = state.items.get(id)?;
            if (local && dir.session != 0) || (!local && dir.session != session) {
                return None;
            }
            let QueuedTarget::Directory(Some(handle)) = &dir.target else {
                return None;
            };
            let work = handle.unpublished()?;
            let suffix = path.strip_prefix(work)?;
            if !(suffix.starts_with('/') || (local && cfg!(windows) && suffix.starts_with('\\'))) {
                return None;
            }
            Some((work.len(), dir, *id, suffix))
        })
        .max_by_key(|(length, ..)| *length);
    if let Some((_, dir, id, suffix)) = parent {
        (
            format!("{}{suffix}", dir.destination),
            Some(id),
            Some(dir.publication.unwrap_or(id)),
        )
    } else {
        (destination, None, None)
    }
}

/// The key `writing` holds for `path` on `host`, the same for every
/// spelling of one file (`/srv//f`, `/srv/./f`, `/x/../srv/f`). Not
/// normalized: letter case on hosts whose file names ignore it, and
/// backslashes and drive letters on Windows hosts.
fn remote_key(host: &impl std::fmt::Display, path: &str) -> String {
    format!("{host}/{}", lexical(path))
}

/// A copy reads its source until it ends: nothing writes there meanwhile,
/// and a copy does not start from a file being written. `me` is the item
/// being checked again (a retry or a resume), when it is not new.
fn check_source(
    state: &State,
    me: Option<u64>,
    target: &QueuedTarget,
    key: &str,
) -> Result<(), FilesError> {
    if let Some(TransferJob::Copy(job)) = target.remote().map(|t| &t.job) {
        let source = remote_key(&job.from_host, &job.from);
        if state.writing.contains_key(&source) {
            return Err(FilesError::Busy(source));
        }
    }
    let reads_it = state
        .writing
        .values()
        .filter(|holder| Some(**holder) != me)
        .filter_map(|holder| state.items.get(holder))
        .any(|item| match item.target.remote().map(|t| &t.job) {
            Some(TransferJob::Copy(job)) => remote_key(&job.from_host, &job.from) == key,
            _ => false,
        });
    if reads_it {
        return Err(FilesError::Busy(key.to_owned()));
    }
    Ok(())
}

/// `path` with repeated and trailing separators, `.` and `..` folded, as an
/// absolute or relative remote path. Links are not followed, so a `..`
/// after a link is folded as if the link were a folder: `/l/../f` is `/f`
/// here and the link's parent's `f` on the server. Two spellings that
/// differ only so are not seen as one file; the copy asks the server for
/// the real paths when it starts.
fn lexical(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| *last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    format!("{}{}", if absolute { "/" } else { "" }, parts.join("/"))
}

/// A target as `writing` keys it. On macOS and Windows, file names ignore
/// case, so `Report.pdf` and `report.pdf` are one file there.
fn target_key(path: &str) -> String {
    if cfg!(any(target_os = "macos", windows)) {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

/// Takes the item's target again for a retry or a resume. True when it
/// took it, false when the item held it already.
fn claim(state: &mut State, id: u64) -> Result<bool, FilesError> {
    let Some(item) = state.items.get(&id) else {
        return Err(FilesError::NoTransfer);
    };
    let key = item.key.clone();
    match state.writing.get(&key) {
        Some(owner) if *owner == id => Ok(false),
        Some(_) => Err(FilesError::Busy(key)),
        None => {
            state.writing.insert(key, id);
            state.take_seq += 1;
            let taken = state.take_seq;
            if let Some(item) = state.items.get_mut(&id) {
                item.taken = taken;
            }
            Ok(true)
        }
    }
}

/// Frees the item's target.
fn release(state: &mut State, id: u64) {
    if let Some(item) = state.items.get(&id) {
        let key = item.key.clone();
        release_key(state, &key, id);
    }
}

/// Frees `key` if `id` holds it. It works for an item that has left the
/// list, which the key is captured for.
fn release_key(state: &mut State, key: &str, id: u64) {
    if state.writing.get(key) == Some(&id) {
        state.writing.remove(key);
    }
}

/// Drops the oldest finished rows past the history setting.
/// Failed children need their retry state, and cancelled children must still
/// cancel their parent. Children may finish before the UI seals the directory.
fn unresolved_children(state: &State) -> HashSet<u64> {
    if state.directories.is_empty() {
        return HashSet::new();
    }
    let mut held = HashSet::new();
    let mut first_open = None::<u64>;
    for (dir, children) in &state.directories {
        if let Some(children) = children {
            held.extend(children.iter().copied().filter(|id| {
                matches!(
                    state.machine.status(*id),
                    Some(TransferStatus::Failed | TransferStatus::Cancelled)
                )
            }));
        } else {
            first_open = Some(first_open.map_or(*dir, |first| first.min(*dir)));
        }
    }
    if let Some(first) = first_open {
        held.extend(state.items.keys().copied().filter(|id| {
            *id > first
                && matches!(
                    state.machine.status(*id),
                    Some(TransferStatus::Failed | TransferStatus::Cancelled)
                )
        }));
    }
    held
}

fn prune(state: &mut State) {
    let keep = state.limits.history_keep;
    let mut held = unresolved_children(state);
    let State {
        machine,
        cleaning,
        items,
        staged_acks,
        ..
    } = state;
    staged_acks.retain(|id, (owner, revision)| {
        if items
            .get(id)
            .is_none_or(|item| item.publication != Some(*owner))
        {
            return false;
        }
        if matches!(
            machine.status(*owner),
            None | Some(TransferStatus::Cancelled)
        ) {
            machine.acknowledge(&[(*id, *revision)]);
            return false;
        }
        true
    });
    held.extend(cleaning.iter().copied());
    for id in machine.prune_history(keep, &held) {
        items.remove(&id);
        staged_acks.remove(&id);
    }
}

fn signal(state: &mut State, id: u64) {
    if let Some(item) = state.items.get_mut(&id) {
        item.stop = None;
    }
}

fn discard_directory(inner: &Arc<Inner>, id: u64, directory: Arc<dyn crate::ports::CopyDirectory>) {
    let inner = Arc::clone(inner);
    tokio::spawn(async move {
        let note = directory.discard_empty().await.err().map(|e| {
            format!(
                "Unpublished directory retained at {}: {e}",
                directory.unpublished().unwrap_or("the staging location")
            )
        });
        {
            let mut state = inner.lock();
            set_leftover(&mut state, id, note);
            state.cleaning.remove(&id);
            state.machine.touch(id);
        }
        pump(&inner);
    });
}

/// The saved hosts a queued transfer reaches, its own first.
fn hosts_of(target: &QueuedTarget) -> Vec<HostId> {
    match target {
        QueuedTarget::Finished(hosts) => hosts.clone(),
        QueuedTarget::Remote(target) => {
            let mut hosts = vec![target.host.clone()];
            if let Some(origin) = &target.origin
                && origin.host != target.host
            {
                hosts.push(origin.host.clone());
            }
            hosts
        }
        QueuedTarget::Directory(handle) => handle
            .as_ref()
            .and_then(|directory| directory.destination_host())
            .cloned()
            .into_iter()
            .collect(),
        QueuedTarget::Project(project) => project.saved_host().cloned().into_iter().collect(),
    }
}

/// Cancels one item. A running one stops and discards on its way out; one
/// that holds no worker is Cancelled at once and its part files go in the
/// background, with its target kept busy until they are gone.
fn cancel_one(inner: &Arc<Inner>, id: u64) -> bool {
    let mut directory = None;
    let discard = {
        let mut state = inner.lock();
        if state.machine.status(id) == Some(TransferStatus::Conflict)
            && state.cleaning.contains(&id)
        {
            // The resolution already owns cleanup. It will observe Cancelled
            // before it can requeue the item or release its destination.
            signal(&mut state, id);
            return state.machine.cancel(id).is_ok();
        }
        let Ok(effect) = state.machine.cancel(id) else {
            return false;
        };
        match effect {
            TransferEffect::Signal => {
                signal(&mut state, id);
                None
            }
            TransferEffect::Discard => {
                signal(&mut state, id);
                if let Some(Item {
                    target: QueuedTarget::Directory(handle),
                    ..
                }) = state.items.get_mut(&id)
                {
                    directory = handle.take().filter(|h| h.unpublished().is_some());
                }
                let job = take_for_discard(&mut state, id);
                if directory.is_some() {
                    state.cleaning.insert(id);
                }
                prune(&mut state);
                job
            }
            TransferEffect::None => None,
        }
    };
    if let Some(directory) = directory {
        discard_directory(inner, id, directory);
    }
    if let Some((target, key, hint)) = discard {
        let inner = Arc::clone(inner);
        tokio::spawn(async move {
            discard_and_report(&inner, id, &target, &key, hint.as_ref()).await;
            pump(&inner);
        });
    }
    true
}

/// A job to discard, the target key to free after, and the last session.
type Discard = (Target, String, Option<Arc<dyn SftpPort>>);

/// What a cancelled item without a worker needs to remove its part files:
/// its job, the target it keeps busy until then, and its last session.
/// `None` when there is nothing of its own to remove: it never ran, or
/// another transfer uses the same files now.
fn take_for_discard(state: &mut State, id: u64) -> Option<Discard> {
    let item = state.items.get_mut(&id)?;
    if let QueuedTarget::Project(transfer) = &mut item.target {
        transfer.release_upload();
    }
    item.note = None;
    let (ran, key) = (item.ran && !item.retired, item.key.clone());
    let remote = item.target.remote().cloned();
    item.target.release_file_handles();
    let Some(remote) = remote else {
        release_key(state, &key, id);
        return None;
    };
    let taken = (remote, item.last.clone());
    set_leftover(state, id, None);
    let held = state.writing.get(&key) == Some(&id);
    let mine = state.items.get(&id).map_or(0, |i| i.taken);
    let superseded = state
        .items
        .iter()
        .any(|(other, item)| *other != id && item.key == key && item.taken > mine);
    if !held && superseded {
        // A later job took this file: its part file is not this row's to
        // remove, and the row just goes.
        return None;
    }
    if !ran {
        if held {
            state.writing.remove(&key);
        }
        return None;
    }
    if !held && state.writing.contains_key(&key) {
        return None;
    }
    // The discard task frees the key when it is done. The row says it is
    // being cleaned from the moment the cancel answers.
    state.writing.insert(key.clone(), id);
    state.cleaning.insert(id);
    state.machine.touch(id);
    Some((taken.0, key, taken.1))
}

/// Said on a row whose part file waits for a session.
fn left_note(upload: bool) -> String {
    format!(
        "The part file was left {}; it is removed or resumed the next time this file is transferred",
        if upload {
            "on the host"
        } else {
            "on this computer"
        }
    )
}

/// Said when no more tries are left to remove a part file.
const EXHAUSTED: &str = "The part file could not be removed and no more tries are left; it stays until this file is transferred again";

/// Said on an upload row whose part file may still be on the host after a
/// new upload to the same name: that one no longer knows the old part file.
const MAY_REMAIN: &str = "A part file left by this upload may remain on the host; a new upload to the same name replaced its record";

fn cause_note(cause: impl std::fmt::Display) -> String {
    format!("The part file could not be removed: {cause}")
}

/// Sets or clears the note of `id`, keeping the set of noted rows.
fn set_leftover(state: &mut State, id: u64, note: Option<String>) {
    if note.is_some() {
        state.left.insert(id);
    } else {
        state.left.remove(&id);
    }
    if let Some(item) = state.items.get_mut(&id) {
        item.leftover = note;
    }
    state.machine.touch(id);
}

/// A new transfer `new` of `key` takes over what earlier rows of the same
/// file left. Their waiting discards are dropped. A download's part file
/// is resumed or replaced, so its note goes. An upload's may stay on the
/// host, since the new one overwrites the record that names it, and its
/// note says so.
fn supersede(state: &mut State, key: &str, new: u64) {
    state.pending.retain(|p| p.key != key);
    let noted: Vec<u64> = state.left.iter().copied().collect();
    for id in noted {
        let Some(item) = state.items.get(&id) else {
            state.left.remove(&id);
            continue;
        };
        if id == new || item.key != key {
            continue;
        }
        let note = (item.direction == Direction::Upload).then(|| MAY_REMAIN.to_owned());
        set_leftover(state, id, note);
    }
}

/// Queues a discard to try again, at most [`MAX_QUEUED`] of them: the
/// oldest is dropped and its row says no tries are left.
fn push_pending(state: &mut State, pending: Pending) {
    if state.pending.len() >= MAX_QUEUED {
        let dropped = state.pending.remove(0);
        set_leftover(state, dropped.id, Some(EXHAUSTED.to_owned()));
    }
    state.pending.push(pending);
}

/// Frees `key` for `id` when dropped, whatever ends the task that holds
/// it, a panic included.
struct KeyGuard {
    inner: Arc<Inner>,
    key: String,
    id: u64,
}

impl KeyGuard {
    fn new(inner: &Arc<Inner>, key: &str, id: u64) -> Self {
        Self {
            inner: Arc::clone(inner),
            key: key.to_owned(),
            id,
        }
    }
}

impl Drop for KeyGuard {
    fn drop(&mut self) {
        let mut state = self.inner.lock();
        release_key(&mut state, &self.key, self.id);
        if state.cleaning.remove(&self.id) {
            state.machine.touch(self.id);
        }
    }
}

/// Removes the part files of cancelled item `id` while it holds `key`,
/// says on its row what could not be removed and why, and frees the key by
/// the name captured here, so a row dropped meanwhile or a panic cannot
/// leak it.
async fn discard_and_report(
    inner: &Arc<Inner>,
    id: u64,
    target: &Target,
    key: &str,
    hint: Option<&Arc<dyn SftpPort>>,
) {
    let _held = KeyGuard::new(inner, key, id);
    let result = discard_target(inner, target, hint).await;
    let mut state = inner.lock();
    let upload = matches!(target.job, TransferJob::Upload(_) | TransferJob::Copy(_));
    let leftover = match result {
        Discarded::Done => None,
        Discarded::Unreachable => {
            push_pending(
                &mut state,
                Pending {
                    id,
                    key: key.to_owned(),
                    target: target.clone(),
                    tries: 0,
                },
            );
            Some(left_note(upload))
        }
        Discarded::Failed(cause) => Some(cause_note(cause)),
    };
    // KeyGuard clears cleaning and releases the key together after the
    // final note is visible. An explicit retry can then claim the same row.
    set_leftover(&mut state, id, leftover);
}

/// Tries again the discards that waited for a session to `host`, on
/// `session`: once per session that opens, and at most [`DISCARD_TRIES`]
/// times. Entries stay in the list until each is claimed, so a transfer of
/// the file added meanwhile still supersedes them. A panic in one leaves
/// the others to run.
fn retry_discards(inner: &Arc<Inner>, login: &Login, session: Arc<dyn SftpPort>) {
    let due: Vec<u64> = inner
        .lock()
        .pending
        .iter()
        .filter(|p| p.target.host == login.host && same_login(&p.target.login, login))
        .map(|p| p.id)
        .collect();
    if due.is_empty() {
        return;
    }
    let inner = Arc::clone(inner);
    tokio::spawn(async move {
        for id in due {
            let _ = tokio::spawn(retry_one(Arc::clone(&inner), Arc::clone(&session), id)).await;
        }
    });
}

/// One waiting discard, claimed only if nothing else holds its file.
async fn retry_one(inner: Arc<Inner>, session: Arc<dyn SftpPort>, id: u64) {
    let pending = {
        let mut state = inner.lock();
        let Some(at) = state.pending.iter().position(|p| p.id == id) else {
            return;
        };
        let pending = state.pending.remove(at);
        if state.writing.contains_key(&pending.key) {
            // A newer transfer of the file has it now.
            let upload = matches!(
                pending.target.job,
                TransferJob::Upload(_) | TransferJob::Copy(_)
            );
            set_leftover(&mut state, id, upload.then(|| MAY_REMAIN.to_owned()));
            return;
        }
        state.writing.insert(pending.key.clone(), id);
        state.cleaning.insert(id);
        state.machine.touch(id);
        pending
    };
    let _held = KeyGuard::new(&inner, &pending.key, id);
    let result = discard_job(&inner, session.as_ref(), &pending.target.job).await;
    let mut state = inner.lock();
    match result {
        Ok(()) => set_leftover(&mut state, id, None),
        Err(SftpError::Closed) if pending.tries + 1 < DISCARD_TRIES => {
            let tries = pending.tries + 1;
            push_pending(&mut state, Pending { tries, ..pending });
        }
        Err(SftpError::Closed) => set_leftover(&mut state, id, Some(EXHAUSTED.to_owned())),
        Err(error) => set_leftover(&mut state, id, Some(cause_note(error))),
    }
    // KeyGuard publishes the end of cleaning together with the key release.
}

/// The error a refused login gave, if the target is that login. A verdict
/// belongs to the login it was given for: an edited host is another login
/// and is not refused by it. Opening or retrying a host clears its verdicts.
fn refusal_for(state: &State, login: &Login) -> Option<String> {
    state
        .refused
        .iter()
        .find(|r| r.login.host == login.host && same_login(&r.login, login))
        .map(|r| r.cause.clone())
}

/// Starts queued items while fewer than the limit run.
fn pump(inner: &Arc<Inner>) {
    let mut runs = Vec::new();
    let mut project_runs = Vec::new();
    let mut directory_runs = Vec::new();
    let abandoned_directories;
    {
        let mut state = inner.lock();
        abandoned_directories = release_ready_directories(&mut state);
        loop {
            let limit = state.limits.concurrent;
            let Some(id) = state.machine.start_next(limit) else {
                break;
            };
            let Some(item) = state.items.get(&id) else {
                let _ = state.finished_transfer(id, TransferOutcome::Stopped, None);
                continue;
            };
            let target = item.target.clone();
            let target = match target {
                QueuedTarget::Finished(_) => continue,
                QueuedTarget::Remote(target) => *target,
                QueuedTarget::Directory(handle) => {
                    let (stop, cancel) = watch::channel(());
                    let item = state.items.get_mut(&id).expect("queued directory");
                    item.stop = Some(stop);
                    item.ran = true;
                    directory_runs.push((
                        id,
                        handle.expect("queued directory handle"),
                        item.directory_name.clone(),
                        cancel,
                    ));
                    continue;
                }
                QueuedTarget::Project(project) => {
                    let (stop, cancel) = watch::channel(());
                    let item = state.items.get_mut(&id).expect("queued item");
                    item.stop = Some(stop);
                    item.ran = true;
                    project_runs.push((
                        id,
                        project,
                        item.key.clone(),
                        item.progress_tx.clone(),
                        cancel,
                    ));
                    continue;
                }
            };
            let refusal = refusal_of(&state, &target);
            if let Some(cause) = refusal {
                let _ = state.finished_transfer(id, TransferOutcome::Failed(cause), None);
                release(&mut state, id);
                prune(&mut state);
                continue;
            }
            let (stop, cancel) = watch::channel(());
            let Some(item) = state.items.get_mut(&id) else {
                continue;
            };
            item.stop = Some(stop);
            item.note = None;
            item.ran = true;
            runs.push(Run {
                id,
                key: item.key.clone(),
                target,
                progress: item.progress_tx.clone(),
                cancel,
            });
        }
    }
    for id in abandoned_directories {
        cancel_one(inner, id);
    }
    for (id, handle, name, cancel) in directory_runs {
        start_directory_publication(Arc::clone(inner), id, handle, name, cancel);
    }
    for (id, project, key, progress, cancel) in project_runs {
        start_project_transfer(Arc::clone(inner), id, project, key, progress, cancel);
    }
    for run in runs {
        let inner = Arc::clone(inner);
        let (id, key) = (run.id, run.key.clone());
        let worker = tokio::spawn(work(Arc::clone(&inner), run));
        // A worker that panics would keep its slot, and its target, for good.
        tokio::spawn(async move {
            if worker.await.is_err() {
                rescue(&inner, id, &key);
            }
        });
    }
}

fn release_ready_directories(state: &mut State) -> Vec<u64> {
    let mut abandoned_directories = Vec::new();
    let State {
        directories,
        machine,
        cleaning,
        items,
        ..
    } = state;
    directories.retain(|id, waiting| {
        if matches!(machine.status(*id), None | Some(TransferStatus::Cancelled)) {
            return false;
        }
        if let Some(children) = waiting {
            if children
                .iter()
                .any(|child| matches!(machine.status(*child), Some(TransferStatus::Cancelled)))
            {
                if children
                    .iter()
                    .any(|child| items.get(child).is_some_and(|item| item.retired))
                    && let Some(parent) = items.get_mut(id)
                {
                    parent.retired = true;
                    if let QueuedTarget::Directory(handle) = &mut parent.target {
                        *handle = None;
                    }
                }
                abandoned_directories.push(*id);
                return false;
            }
            children.retain(|child| {
                cleaning.contains(child)
                    || !matches!(
                        machine.status(*child),
                        None | Some(
                            TransferStatus::Completed
                                | TransferStatus::Skipped
                                | TransferStatus::Cancelled
                        )
                    )
            });
            if children.is_empty() {
                machine.release_deferred(*id);
                // A paused or conflicting publication still owns its private path.
                // Keep it recognizable until the publisher relinquishes the handle.
                return items
                    .get(id)
                    .is_some_and(|item| matches!(item.target, QueuedTarget::Directory(Some(_))));
            }
        }
        true
    });
    abandoned_directories
}

fn start_directory_publication(
    inner: Arc<Inner>,
    id: u64,
    handle: Arc<dyn crate::ports::CopyDirectory>,
    name: Option<String>,
    cancel: watch::Receiver<()>,
) {
    let worker = tokio::spawn(async move {
        match name {
            Some(name) => handle.finish_as(name, cancel).await,
            None => handle.finish(cancel).await,
        }
    });
    tokio::spawn(async move {
        let result = worker.await;
        let cleanup = {
            let mut state = inner.lock();
            let outcome = match result {
                Ok(Ok(())) => TransferOutcome::Done,
                Ok(Err(SftpError::Cancelled)) if state.machine.stop_of(id).is_some() => {
                    TransferOutcome::Stopped
                }
                Ok(Err(error @ SftpError::Exists(_))) => {
                    TransferOutcome::Conflict(error.to_string())
                }
                Ok(Err(e)) => TransferOutcome::Failed(e.to_string()),
                Err(e) => TransferOutcome::Failed(e.to_string()),
            };
            let status = state.finished_transfer(id, outcome, None);
            if status == Ok(TransferStatus::Completed) {
                let State { items, machine, .. } = &mut *state;
                for (child, item) in items {
                    if item.publication == Some(id) {
                        item.publication = None;
                        machine.touch(*child);
                    }
                }
            }
            let mut cleanup = None;
            if let Some(item) = state.items.get_mut(&id) {
                item.stop = None;
                if let QueuedTarget::Directory(handle) = &mut item.target {
                    if status == Ok(TransferStatus::Completed) {
                        *handle = None;
                    }
                    if status == Ok(TransferStatus::Cancelled) {
                        cleanup = handle.take().filter(|h| h.unpublished().is_some());
                    }
                }
            }
            if cleanup.is_some() {
                state.cleaning.insert(id);
            }
            if !matches!(
                status,
                Ok(TransferStatus::Paused | TransferStatus::Conflict)
            ) {
                release(&mut state, id);
            }
            prune(&mut state);
            cleanup
        };
        if let Some(directory) = cleanup {
            discard_directory(&inner, id, directory);
        }
        pump(&inner);
    });
}

/// Release the original picker handle once a stopped upload loses its connection.
/// The replacement connection requires its own native selection and private folder.
fn reselect_disconnected_upload(state: &mut State, id: u64) -> bool {
    if !matches!(
        state.machine.status(id),
        Some(TransferStatus::Failed | TransferStatus::Paused)
    ) {
        return false;
    }
    let Some(QueuedTarget::Project(ProjectTransfer::Upload {
        host: HostRef::Saved(_),
        handle,
    })) = state.items.get_mut(&id).map(|item| &mut item.target)
    else {
        return false;
    };
    if handle
        .as_ref()
        .is_some_and(|upload| !upload.connection_is_open())
    {
        *handle = None;
        state.machine.touch(id);
    }
    handle.is_none()
}

fn start_project_transfer(
    inner: Arc<Inner>,
    id: u64,
    project: ProjectTransfer,
    key: String,
    progress: watch::Sender<TransferProgress>,
    mut cancel: watch::Receiver<()>,
) {
    let conflict_path = match &project {
        ProjectTransfer::Download(download) if download.conflicts => {
            Some(download.destination.clone())
        }
        _ => None,
    };
    let recovery = inner.recovery.get().cloned();
    let worker = tokio::spawn(async move {
        match project {
            ProjectTransfer::Upload { handle: None, .. } => Err(
                crate::project_files::DownloadError::Other("This upload has already ended".into()),
            ),
            ProjectTransfer::Upload {
                handle: Some(upload),
                ..
            } => upload
                .run(&progress, &mut cancel)
                .await
                .map(|()| None)
                .map_err(Into::into),
            ProjectTransfer::Download(project) => {
                project
                    .files
                    .download_to_with_options(
                        &project.scope,
                        &project.path,
                        crate::project_files::DownloadDestination {
                            path: &project.destination,
                            approval: project.approval,
                            recovery: recovery.as_deref(),
                        },
                        &progress,
                        &mut cancel,
                    )
                    .await
            }
        }
    });
    tokio::spawn(async move {
        let result = worker.await;
        let fingerprint = {
            let mut state = inner.lock();
            let mut completion_note = None;
            let outcome = match result {
                Ok(Ok(note)) => {
                    completion_note = note;
                    TransferOutcome::Done
                }
                Ok(Err(crate::project_files::DownloadError::PublicationIncomplete(note))) => {
                    TransferOutcome::Failed(note)
                }
                _ if state.machine.stop_of(id).is_some() => TransferOutcome::Stopped,
                Ok(Err(crate::project_files::DownloadError::Exists)) if conflict_path.is_some() => {
                    TransferOutcome::Conflict("The destination already exists".to_owned())
                }
                Ok(Err(error)) => TransferOutcome::Failed(error.to_string()),
                Err(error) => TransferOutcome::Failed(error.to_string()),
            };
            let status = state.finished_transfer(id, outcome, completion_note);
            if let Some(item) = state.items.get_mut(&id) {
                item.stop = None;
                item.resume = Some(Start::Fresh);
                item.conflict_version = None;
                if matches!(
                    status,
                    Ok(TransferStatus::Completed | TransferStatus::Cancelled)
                ) && let QueuedTarget::Project(transfer) = &mut item.target
                {
                    transfer.release_upload();
                }
            }
            reselect_disconnected_upload(&mut state, id);
            if !matches!(
                status,
                Ok(TransferStatus::Paused | TransferStatus::Conflict)
            ) {
                release_key(&mut state, &key, id);
            }
            prune(&mut state);
            conflict_path.and_then(|path| {
                conflicts::start_fingerprint(&mut state, id)
                    .map(|(revision, stop)| (revision, stop, path))
            })
        };
        pump(&inner);
        if let Some((revision, stop, path)) = fingerprint {
            conflicts::fingerprint(
                &inner,
                id,
                revision,
                stop,
                conflicts::PathOrRemote::Local(path),
            )
            .await;
        }
    });
}

struct Run {
    id: u64,
    /// The target key, captured so it can be freed after the row is gone.
    key: String,
    target: Target,
    progress: watch::Sender<TransferProgress>,
    cancel: watch::Receiver<()>,
}

/// How a worker's attempts ended.
enum Ended {
    Ran(Result<Option<String>, SftpError>),
    /// It could not get a session in the tries it had.
    Failed(String),
    /// The login was refused or cancelled.
    Refused(String),
}

impl Ended {
    fn into_outcome(self, finished_ok: bool, conflicts: bool) -> (TransferOutcome, Option<String>) {
        let mut completion_note = None;
        let outcome = match self {
            Ended::Ran(Ok(note)) if finished_ok => {
                completion_note = note;
                TransferOutcome::Done
            }
            Ended::Ran(Ok(_)) => TransferOutcome::Failed("the file arrived incomplete".to_owned()),
            Ended::Ran(Err(SftpError::Cancelled)) => TransferOutcome::Stopped,
            Ended::Ran(Err(SftpError::ConflictWithStage(note))) if conflicts => {
                TransferOutcome::Conflict(note)
            }
            Ended::Ran(Err(error @ SftpError::Exists(_))) if conflicts => {
                TransferOutcome::Conflict(error.to_string())
            }
            Ended::Ran(Err(error)) => TransferOutcome::Failed(error.to_string()),
            Ended::Failed(cause) | Ended::Refused(cause) => TransferOutcome::Failed(cause),
        };
        (outcome, completion_note)
    }
}

async fn attempt_with_progress(
    inner: &Arc<Inner>,
    run: &Run,
    sftp: &mut Option<Arc<dyn SftpPort>>,
    last: &mut Option<Arc<dyn SftpPort>>,
    origin: &mut Option<Arc<dyn SftpPort>>,
) -> Ended {
    let attempts = attempt(inner, run, sftp, last, origin);
    tokio::pin!(attempts);
    let mut tick = tokio::time::interval(SAMPLE_EVERY);
    loop {
        tokio::select! {
            ended = &mut attempts => break ended,
            _ = tick.tick() => {
                let done = run.progress.borrow().done;
                let at = inner.now_ms();
                inner.lock().machine.sample(run.id, at, done);
            }
        }
    }
}

/// Runs one transfer: its attempts, then the bookkeeping of how it ended.
async fn work(inner: Arc<Inner>, run: Run) {
    let mut sftp: Option<Arc<dyn SftpPort>> = None;
    let mut last: Option<Arc<dyn SftpPort>> = None;
    let mut origin: Option<Arc<dyn SftpPort>> = None;
    let ended = attempt_with_progress(&inner, &run, &mut sftp, &mut last, &mut origin).await;
    let finished_ok = {
        let progress = *run.progress.borrow();
        progress.done >= progress.total
    };
    let changed_stage = matches!(
        &ended,
        Ended::Ran(Err(SftpError::UploadSourceChangedWithStage(_)))
    );
    let keep_publication = matches!(&ended, Ended::Ran(Err(SftpError::PublicationIncomplete(_))));
    let (mut outcome, completion_note) = ended.into_outcome(finished_ok, run.target.conflicts);
    let plan = resume_after_attempt(&inner, &run, &outcome, changed_stage, last.as_deref()).await;
    // The stop is read where the move is made, so a cancel that arrives
    // while this runs is seen. A stop was asked and something else went
    // wrong meanwhile: the user wanted it stopped.
    let clean = matches!(outcome, TransferOutcome::Done);
    let (status, discard, fingerprint) = {
        let mut state = inner.lock();
        if !keep_publication
            && matches!(outcome, TransferOutcome::Failed(_))
            && state.machine.stop_of(run.id).is_some()
        {
            outcome = TransferOutcome::Stopped;
        }
        let status = state.finished_transfer(run.id, outcome, completion_note);
        let discard = (status == Ok(TransferStatus::Cancelled) || changed_stage)
            && state.items.get(&run.id).is_some_and(|item| !item.retired);
        if discard {
            // Its part files go next: the row says so from the first read.
            state.cleaning.insert(run.id);
        }
        if let Some(item) = state.items.get_mut(&run.id) {
            item.stop = None;
            item.resume = plan;
            if changed_stage && let QueuedTarget::Remote(target) = &item.target {
                target
                    .retire_upload
                    .store(true, std::sync::atomic::Ordering::Release);
            }
            item.conflict_version = None;
            // A download's part files are local, so its dead session still
            // serves a discard. An upload's session is let go.
            item.last = last.clone().filter(|_| {
                !item.retired
                    && (item.direction == Direction::Download
                        || status == Ok(TransferStatus::Conflict))
            });
        }
        // Pool a completed transfer's session under the same lock as host removal.
        if clean
            && state.items.get(&run.id).is_some_and(|item| !item.retired)
            && let Some(session) = sftp.take()
        {
            keep_idle(&inner, &mut state, &run.target.login, session);
        }
        // Windows cannot publish a directory while a completed descendant still
        // owns native handles below it. Release the worker's last copy before
        // another scheduler can see this child as complete.
        if status == Ok(TransferStatus::Completed) {
            release_key(&mut state, &run.key, run.id);
            prune(&mut state);
            drop(run);
            drop(state);
            pump(&inner);
            return;
        }
        let fingerprint = conflicts::start_fingerprint(&mut state, run.id);
        (status.ok(), discard, fingerprint)
    };
    // The slot is free. A cancelled item still holds its target while its
    // part files go.
    if discard {
        discard_and_report(&inner, run.id, &run.target, &run.key, last.as_ref()).await;
    }
    {
        let mut state = inner.lock();
        if !discard
            && status
                .is_some_and(|s| !matches!(s, TransferStatus::Paused | TransferStatus::Conflict))
        {
            release_key(&mut state, &run.key, run.id);
        }
        prune(&mut state);
    }
    pump(&inner);
    if let Some((revision, stop)) = fingerprint {
        fingerprint_worker_conflict(&inner, &run, revision, stop, last).await;
    }
}

/// Inspect a partial transfer while its authenticated session is still available.
async fn resume_after_attempt(
    inner: &Arc<Inner>,
    run: &Run,
    outcome: &TransferOutcome,
    changed_stage: bool,
    last: Option<&dyn SftpPort>,
) -> Option<Start> {
    if changed_stage {
        return Some(Start::Fresh);
    }
    if inner.lock().machine.stop_of(run.id) == Some(TransferStop::Cancel)
        || matches!(
            outcome,
            TransferOutcome::Done | TransferOutcome::Conflict(_)
        )
    {
        return None;
    }
    let session = last?;
    check_remote_job(inner, session, &run.target.job)
        .await
        .ok()?;
    session.resume_plan(&run.target.job).await.ok()
}

async fn fingerprint_worker_conflict(
    inner: &Arc<Inner>,
    run: &Run,
    revision: u64,
    stop: watch::Receiver<()>,
    last: Option<Arc<dyn SftpPort>>,
) {
    let target = if let TransferJob::Download(job) = &run.target.job {
        conflicts::PathOrRemote::Local(job.local.clone())
    } else {
        let Some(session) = last else { return };
        conflicts::PathOrRemote::Remote(session, conflicts::destination_of(&run.target))
    };
    conflicts::fingerprint(inner, run.id, revision, stop, target).await;
}

/// Frees the slot and fails the item of a worker that panicked, and frees
/// its target by the key captured when it started.
fn rescue(inner: &Arc<Inner>, id: u64, key: &str) {
    {
        let mut state = inner.lock();
        let outcome = TransferOutcome::Failed("the transfer stopped unexpectedly".to_owned());
        if state.finished_transfer(id, outcome, None).is_ok()
            && let Some(item) = state.items.get_mut(&id)
        {
            item.stop = None;
        }
        release_key(&mut state, key, id);
        prune(&mut state);
    }
    pump(inner);
}

/// How long a session waits for the next transfer of its host.
#[cfg(not(test))]
const IDLE_AFTER: Duration = Duration::from_secs(30);
#[cfg(test)]
const IDLE_AFTER: Duration = Duration::from_millis(200);

/// Leaves `session` for the next transfer of `host`, at most 8 per host,
/// and closes it by dropping it after [`IDLE_AFTER`]. Each stay has its own
/// number, so the expiry of an earlier stay never evicts a session that was
/// taken and left again.
fn keep_idle(inner: &Arc<Inner>, state: &mut State, login: &Login, session: Arc<dyn SftpPort>) {
    let host = &login.host;
    let stay = {
        state.idle_seq += 1;
        let stay = state.idle_seq;
        let pool = state.idle.entry(host.clone()).or_default();
        if pool.len() >= 8 {
            return;
        }
        pool.push((session, stay, login.clone()));
        stay
    };
    let inner = Arc::clone(inner);
    let host = host.clone();
    tokio::spawn(async move {
        tokio::time::sleep(IDLE_AFTER).await;
        let mut state = inner.lock();
        if let Some(pool) = state.idle.get_mut(&host) {
            pool.retain(|(_, n, _)| *n != stay);
            if pool.is_empty() {
                state.idle.remove(&host);
            }
        }
    });
}

/// An idle session opened with `login`, if one waits. Idle sessions of the
/// same host id that were opened with another login (the host was edited
/// since) are dropped, which closes them: they reach the old server or
/// account.
fn take_idle(inner: &Inner, login: &Login) -> Option<Arc<dyn SftpPort>> {
    let mut state = inner.lock();
    let pool = state.idle.get_mut(&login.host)?;
    pool.retain(|(_, _, opened_with)| same_login(opened_with, login));
    let taken = pool.pop().map(|(session, _, _)| session);
    if pool.is_empty() {
        state.idle.remove(&login.host);
    }
    taken
}

/// How often a running transfer's byte count is sampled for its speed.
const SAMPLE_EVERY: Duration = Duration::from_millis(250);

/// How long to wait before each new try after a connection drops.
#[cfg(not(test))]
const RETRY_AFTER: [Duration; 3] = [
    Duration::from_secs(2),
    Duration::from_secs(5),
    Duration::from_secs(10),
];
/// The same number of tries, quickly, for tests.
#[cfg(test)]
const RETRY_AFTER: [Duration; 3] = [Duration::from_millis(5); 3];

/// Tries the transfer, and again on a new session after a dropped
/// connection, a few times, waiting longer each time. The item stays
/// Transferring meanwhile and says what it waits for.
async fn attempt(
    inner: &Arc<Inner>,
    run: &Run,
    sftp: &mut Option<Arc<dyn SftpPort>>,
    last: &mut Option<Arc<dyn SftpPort>>,
    origin: &mut Option<Arc<dyn SftpPort>>,
) -> Ended {
    let mut upload_attempt = crate::ports::UploadAttempt {
        retire_previous: Arc::clone(&run.target.retire_upload),
        interactive: run.target.conflicts,
        approval: run.target.approval,
        ..Default::default()
    };
    let mut cancelled = run.cancel.clone();
    let mut why = SftpError::Closed.to_string();
    // Why the source side of a copy could not be opened, for `why`.
    let mut later: Option<String> = None;
    // A session another transfer left may have died since: it costs no try.
    let mut pooled = false;
    if let Some(session) = take_idle(inner, &run.target.login) {
        *sftp = Some(Arc::clone(&session));
        *last = Some(session);
        pooled = true;
    }
    let mut waits = RETRY_AFTER.iter();
    loop {
        if let Some(cause) = verdict(inner, &run.target) {
            return Ended::Refused(cause);
        }
        set_note(inner, run.id, None);
        let session = if let Some(session) = sftp.clone() {
            Some(session)
        } else {
            let side = run.target.side();
            let opened = tokio::select! {
                biased;
                _ = cancelled.changed() => return Ended::Ran(Err(SftpError::Cancelled)),
                opened = open_side(inner, &side) => opened,
            };
            match opened {
                Ok(session) => {
                    *sftp = Some(Arc::clone(&session));
                    *last = Some(Arc::clone(&session));
                    Some(session)
                }
                Err(Opened::Refused(cause)) => return Ended::Refused(cause),
                Err(Opened::Later(cause)) => {
                    why = cause;
                    None
                }
            }
        };
        if let Some(session) = session {
            if let Some(ended) = transfer_on_session(
                inner,
                run,
                session.as_ref(),
                origin,
                &mut upload_attempt,
                &mut later,
            )
            .await
            {
                return ended;
            }
            *sftp = None;
            *origin = None;
            why = later
                .take()
                .unwrap_or_else(|| SftpError::Closed.to_string());
            if pooled {
                pooled = false;
                continue;
            }
        }
        pooled = false;
        let Some(wait) = waits.next() else { break };
        set_note(
            inner,
            run.id,
            Some(format!(
                "Waiting for the connection, retry in {} s",
                wait.as_secs().max(1)
            )),
        );
        let slept = tokio::select! {
            () = tokio::time::sleep(*wait) => true,
            _ = cancelled.changed() => false,
        };
        if !slept {
            return Ended::Ran(Err(SftpError::Cancelled));
        }
    }
    Ended::Failed(why)
}

/// Returns `None` when the transfer lost its session and should reconnect.
async fn transfer_on_session(
    inner: &Arc<Inner>,
    run: &Run,
    session: &dyn SftpPort,
    origin: &mut Option<Arc<dyn SftpPort>>,
    upload_attempt: &mut crate::ports::UploadAttempt,
    later: &mut Option<String>,
) -> Option<Ended> {
    match check_remote_job(inner, session, &run.target.job).await {
        Ok(()) => {}
        Err(SftpError::Closed) => return None,
        Err(error) => return Some(Ended::Ran(Err(error))),
    }
    if let Some(approval) = run.target.approval
        && let TransferJob::Download(download) = &run.target.job
    {
        match conflicts::local_version(
            &download.local,
            run.cancel.clone(),
            inner.fingerprint_reader(),
        )
        .await
        {
            Ok(current) if current == Some(approval) => {}
            Ok(_) => {
                return Some(Ended::Ran(Err(SftpError::Exists(
                    conflicts::destination_of(&run.target),
                ))));
            }
            Err(error) => return Some(Ended::Ran(Err(error))),
        }
    }
    let result = match &run.target.job {
        TransferJob::Download(job) if run.target.conflicts => session
            .download_interactive(
                job,
                run.progress.clone(),
                run.cancel.clone(),
                run.target.approval,
            )
            .await
            .map(|receipt| receipt.warning),
        TransferJob::Download(job) => session
            .download(job, run.progress.clone(), run.cancel.clone())
            .await
            .map(|_| None),
        TransferJob::Upload(job) => session
            .upload_attempt(
                job,
                run.progress.clone(),
                run.cancel.clone(),
                upload_attempt,
            )
            .await
            .map(|_| None),
        TransferJob::Copy(job) => match copy_job(inner, run, origin, session, job, later).await {
            Ok(result) => result.map(|_| None),
            Err(ended) => return Some(ended),
        },
    };
    match result {
        Err(SftpError::Closed) => None,
        other => Some(Ended::Ran(other)),
    }
}

/// The error of a refused login on either host of the transfer, if any.
fn refusal_of(state: &State, target: &Target) -> Option<String> {
    refusal_for(state, &target.login).or_else(|| {
        let from = target.origin.as_ref()?;
        refusal_for(state, &from.login)
    })
}

fn verdict(inner: &Inner, target: &Target) -> Option<String> {
    refusal_of(&inner.lock(), target)
}

/// Runs a host-to-host copy to `session`, the destination, opening the
/// source side first. `Err` ends the worker: the login was refused, or the
/// transfer was cancelled meanwhile. A source that cannot be reached for
/// now is a closed connection, with its cause in `later`.
async fn copy_job(
    inner: &Arc<Inner>,
    run: &Run,
    origin: &mut Option<Arc<dyn SftpPort>>,
    session: &dyn SftpPort,
    job: &HostCopy,
    later: &mut Option<String>,
) -> Result<Result<u64, SftpError>, Ended> {
    // The source gets a session of its own, so a copy holds one per side
    // whatever the hosts are.
    let from = if let Some(from) = origin.clone() {
        from
    } else if let Some(side) = &run.target.origin {
        let mut cancelled = run.cancel.clone();
        let opened = tokio::select! {
            biased;
            _ = cancelled.changed() => return Err(Ended::Ran(Err(SftpError::Cancelled))),
            opened = open_side(inner, side) => opened,
        };
        match opened {
            Ok(from) => {
                *origin = Some(Arc::clone(&from));
                from
            }
            Err(Opened::Refused(cause)) => return Err(Ended::Refused(cause)),
            Err(Opened::Later(cause)) => {
                *later = Some(cause);
                return Ok(Err(SftpError::Closed));
            }
        }
    } else {
        return Ok(Err(SftpError::Closed));
    };
    if let Err(error) = check_remote_path(inner, from.as_ref(), &job.from).await {
        return Ok(Err(error));
    }
    let publication = if run.target.conflicts {
        crate::ports::CopyPublication::Interactive(run.target.approval)
    } else {
        crate::ports::CopyPublication::Standard
    };
    Ok(crate::copy::copy_with_publication(
        &*from,
        session,
        job,
        run.progress.clone(),
        run.cancel.clone(),
        publication,
    )
    .await)
}

fn set_note(inner: &Inner, id: u64, note: Option<String>) {
    if let Some(item) = inner.lock().items.get_mut(&id) {
        item.note = note;
    }
}

enum Opened {
    /// Logging in again may work after the next wait.
    Later(String),
    /// Refused or cancelled: logging in again would only ask again or
    /// count against the account.
    Refused(String),
}

/// An SFTP session of its own on the host's shared connection. One login
/// at a time per host: a worker that waited behind a refusal finds the
/// verdict instead of asking again.
async fn open_side(inner: &Arc<Inner>, side: &Side) -> Result<Arc<dyn SftpPort>, Opened> {
    let gate = Arc::clone(inner.lock().gates.entry(side.host.clone()).or_default());
    let connection = {
        let _one = gate.lock().await;
        if let Some(cause) = refusal_for(&inner.lock(), &side.login) {
            return Err(Opened::Refused(cause));
        }
        match inner
            .connections
            .acquire(&side.login, Arc::clone(&side.prompter))
            .await
        {
            Ok(connection) => connection,
            Err(
                error @ (ConnectError::AuthFailed { .. }
                | ConnectError::Cancelled
                | ConnectError::HostKeyChanged { .. }
                | ConnectError::HostKeyRevoked { .. }
                | ConnectError::HostKeyRejected { .. }),
            ) => {
                let cause = error.to_string();
                refuse(inner, &side.login, &cause);
                return Err(Opened::Refused(cause));
            }
            Err(error) => return Err(Opened::Later(error.to_string())),
        }
    };
    let session = connection
        .open_sftp()
        .await
        .map_err(|error| Opened::Later(error.to_string()))?;
    retry_discards(inner, &side.login, Arc::clone(&session));
    Ok(session)
}

/// Records the refusal and fails every waiting item of that login, once.
/// Items of the same host id under another login (it was edited) are not
/// touched.
fn refuse(inner: &Arc<Inner>, login: &Login, cause: &str) {
    let mut state = inner.lock();
    state
        .refused
        .retain(|r| !(r.login.host == login.host && same_login(&r.login, login)));
    // One verdict per login, a few at most: hosts are few.
    if state.refused.len() >= 64 {
        state.refused.remove(0);
    }
    state.refused.push(Refusal {
        login: login.clone(),
        cause: cause.to_owned(),
    });
    let waiting: Vec<u64> = state
        .items
        .iter()
        .filter(|(_, item)| {
            item.target
                .remote()
                .is_some_and(|target| target.uses(login))
        })
        .map(|(id, _)| *id)
        .collect();
    for id in waiting {
        if state.machine.fail_queued(id, cause).is_ok() {
            state.notify_transfer(id, TransferNotice::Failed);
            release(&mut state, id);
        }
    }
}

/// How far removing a transfer's part files got.
enum Discarded {
    Done,
    /// No session could be reached: the files wait for one.
    Unreachable,
    /// The session answered with an error other than a lost connection.
    Failed(String),
}

/// Removes the part files of a transfer that will not run again, through
/// `hint`, a browse session of the host, or a connection that is live now.
/// It never logs in or asks: a cancel must not start a prompt, and what
/// cannot be reached stays for the next transfer of the same file to
/// resume or replace.
async fn check_remote_path(
    inner: &Inner,
    session: &dyn SftpPort,
    path: &str,
) -> Result<(), SftpError> {
    if inner.native_transfer_paths.get().is_some() && session.canonicalize(path).await? != path {
        return Err(SftpError::Changed);
    }
    Ok(())
}

async fn check_remote_job(
    inner: &Inner,
    session: &dyn SftpPort,
    job: &TransferJob,
) -> Result<(), SftpError> {
    if inner.native_transfer_paths.get().is_none() {
        return Ok(());
    }
    let path = match job {
        TransferJob::Download(job) => &job.remote,
        TransferJob::Upload(job) => {
            tauminus_domain::remote_parent(&job.remote).ok_or(SftpError::Changed)?
        }
        TransferJob::Copy(job) => {
            tauminus_domain::remote_parent(&job.to).ok_or(SftpError::Changed)?
        }
    };
    check_remote_path(inner, session, path).await
}

async fn discard_job(
    inner: &Inner,
    session: &dyn SftpPort,
    job: &TransferJob,
) -> Result<(), SftpError> {
    if !matches!(job, TransferJob::Download(_)) {
        check_remote_job(inner, session, job).await?;
    }
    session.discard(job).await
}

async fn discard_target(
    inner: &Arc<Inner>,
    target: &Target,
    hint: Option<&Arc<dyn SftpPort>>,
) -> Discarded {
    if let Some(session) = hint {
        match discard_job(inner, session.as_ref(), &target.job).await {
            Ok(()) => return Discarded::Done,
            Err(SftpError::Closed) => {}
            Err(error) => return Discarded::Failed(error.to_string()),
        }
    }
    let browse = inner
        .lock()
        .sessions
        .values()
        .find(|s| s.host == target.host && same_login(&s.login, &target.login))
        .map(|s| Arc::clone(&s.sftp));
    if let Some(session) = browse {
        match discard_job(inner, session.as_ref(), &target.job).await {
            Ok(()) => return Discarded::Done,
            Err(SftpError::Closed) => {}
            Err(error) => return Discarded::Failed(error.to_string()),
        }
    }
    if let Some(connection) = inner.connections.live(&target.login)
        && let Ok(session) = connection.open_sftp().await
    {
        match discard_job(inner, session.as_ref(), &target.job).await {
            Ok(()) => return Discarded::Done,
            Err(SftpError::Closed) => {}
            Err(error) => return Discarded::Failed(error.to_string()),
        }
    }
    Discarded::Unreachable
}

#[cfg(test)]
mod tests;
