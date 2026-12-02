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
    HostId, LocalOs, Start, TransferLimits, TransferMachine, TransferOutcome, TransferStop,
    TransferTransitionError, local_name, remote_join,
};
pub use tauminus_domain::{MAX_LIVE_TRANSFERS as MAX_QUEUED, TransferEffect, TransferStatus};
use thiserror::Error;
use tokio::sync::watch;

use crate::connections::{Connections, Login};
use crate::ports::{
    ConnectError, Download, Prompter, SftpError, SftpPort, TransferJob, TransferProgress, Upload,
};

/// Most SFTP sessions open at once.
pub const MAX_SESSIONS: usize = 16;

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
    #[error("no such transfer")]
    NoTransfer,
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
    /// Where they go.
    pub destination: String,
    pub progress: TransferProgress,
    pub status: TransferStatus,
    /// Why it failed.
    pub cause: Option<String>,
    /// What a Transferring item waits for, such as the connection.
    pub note: Option<String>,
    /// A pause or a cancel was asked and the worker has not ended yet.
    pub stopping: bool,
    /// What a resume would do, once known (after a pause or a failure):
    /// `Resume` continues the part file, `Fresh` transfers it all again.
    pub resume: Option<Start>,
    /// Bytes a second, once 3 s of samples exist.
    pub speed: Option<u64>,
    /// Seconds left at that speed.
    pub seconds_left: Option<u64>,
}

struct Session {
    host: HostId,
    sftp: Arc<dyn SftpPort>,
    login: Login,
    prompter: Arc<dyn Prompter>,
}

/// What a transfer needs to reach its host on its own.
#[derive(Clone)]
struct Target {
    host: HostId,
    login: Login,
    prompter: Arc<dyn Prompter>,
    job: TransferJob,
}

struct Item {
    session: u64,
    direction: Direction,
    name: String,
    source: String,
    destination: String,
    target: Target,
    progress_tx: watch::Sender<TransferProgress>,
    progress: watch::Receiver<TransferProgress>,
    /// Dropped to stop the running worker.
    stop: Option<watch::Sender<()>>,
    resume: Option<Start>,
    note: Option<String>,
    /// The file it writes, as `writing` keys it.
    key: String,
    /// `key` is in `writing`.
    holding: bool,
}

#[derive(Default)]
struct State {
    sessions: HashMap<u64, Session>,
    next_session: u64,
    machine: TransferMachine,
    items: HashMap<u64, Item>,
    limits: TransferLimits,
    /// Files a transfer is writing: local paths, and `host/remote path` on
    /// a server, so two never share a partial copy or race to rename.
    writing: HashSet<String>,
    /// Hosts whose login was refused or cancelled, with the error.
    refused: HashMap<HostId, String>,
    /// One login at a time per host, so a refusal is seen by the workers
    /// that waited behind it.
    gates: HashMap<HostId, Arc<tokio::sync::Mutex<()>>>,
}

struct Inner {
    connections: Arc<Connections>,
    state: Mutex<State>,
    started: tokio::time::Instant,
}

pub struct Files {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for Files {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Files").finish_non_exhaustive()
    }
}

impl Inner {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }
}

impl Files {
    pub fn new(connections: Arc<Connections>) -> Self {
        Self {
            inner: Arc::new(Inner {
                connections,
                state: Mutex::default(),
                started: tokio::time::Instant::now(),
            }),
        }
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
        if self.inner.lock().sessions.len() >= MAX_SESSIONS {
            return Err(FilesError::TooManySessions);
        }
        let connection = self
            .inner
            .connections
            .acquire(login, Arc::clone(&prompter))
            .await?;
        let sftp = connection.open_sftp().await?;
        let mut state = self.inner.lock();
        if state.sessions.len() >= MAX_SESSIONS {
            return Err(FilesError::TooManySessions);
        }
        // The user is logging in to this host again on purpose.
        state.refused.remove(&login.host);
        state.next_session += 1;
        let id = state.next_session;
        state.sessions.insert(
            id,
            Session {
                host: login.host.clone(),
                sftp,
                login: login.clone(),
                prompter,
            },
        );
        Ok(id)
    }

    /// Ends a browse session. Transfers it queued go on: they hold their
    /// own sessions.
    pub fn close(&self, id: u64) {
        self.inner.lock().sessions.remove(&id);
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
        let base = remote
            .trim_end_matches('/')
            .rsplit('/')
            .next()
            .unwrap_or(remote);
        let name = local_name(base, LocalOs::current())
            .map_err(|e| FilesError::Name(base.to_owned(), e))?
            .to_owned();
        let (host, login, prompter) = self.session_parts(id)?;
        let local = into.join(&name);
        let key = target_key(&local.display().to_string());
        let job = Download {
            remote: remote.to_owned(),
            local: local.clone(),
            host: host.to_string(),
            overwrite,
            resume: true,
            max: None,
        };
        self.queue(
            id,
            Direction::Download,
            name,
            remote.to_owned(),
            local.display().to_string(),
            key,
            Target {
                host,
                login,
                prompter,
                job: TransferJob::Download(job),
            },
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
        let name = local
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .ok_or_else(|| {
                FilesError::Sftp(SftpError::Local(std::io::Error::other("not a file")))
            })?;
        let (host, login, prompter) = self.session_parts(id)?;
        let remote = remote_join(into, &name);
        // By host, not session: two sessions to one host share the file.
        let key = format!("{host}/{remote}");
        let job = Upload {
            local: local.to_owned(),
            remote: remote.clone(),
            host: host.to_string(),
            overwrite,
            state,
            resume: true,
        };
        self.queue(
            id,
            Direction::Upload,
            name,
            local.display().to_string(),
            remote,
            key,
            Target {
                host,
                login,
                prompter,
                job: TransferJob::Upload(job),
            },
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
        self.requeue(transfer, TransferMachine::resume)
    }

    /// Queues a failed transfer again. It resumes from its part file or
    /// transfers again, as the resume rules decide when it starts.
    ///
    /// # Errors
    /// As [`Files::resume`].
    pub fn retry(&self, transfer: u64) -> Result<(), FilesError> {
        self.requeue(transfer, TransferMachine::retry)
    }

    fn requeue(
        &self,
        transfer: u64,
        step: fn(&mut TransferMachine, u64) -> Result<(), TransferTransitionError>,
    ) -> Result<(), FilesError> {
        {
            let mut state = self.inner.lock();
            let host = state
                .items
                .get(&transfer)
                .map(|i| i.target.host.clone())
                .ok_or(FilesError::NoTransfer)?;
            let took = claim(&mut state, transfer)?;
            if let Err(error) = step(&mut state.machine, transfer) {
                if took {
                    release(&mut state, transfer);
                }
                return Err(error.into());
            }
            // A user action clears the verdict of the host.
            state.refused.remove(&host);
            if let Some(item) = state.items.get_mut(&transfer) {
                item.note = None;
            }
        }
        pump(&self.inner);
        Ok(())
    }

    /// Stops a transfer for good and removes its part files. False when it
    /// had already ended.
    pub fn cancel(&self, transfer: u64) -> bool {
        cancel_one(&self.inner, transfer)
    }

    /// Cancels each of `transfers`, a group, and returns how many were
    /// still cancellable.
    pub fn cancel_many(&self, transfers: &[u64]) -> usize {
        transfers
            .iter()
            .filter(|id| cancel_one(&self.inner, **id))
            .count()
    }

    /// Removes the finished rows: Completed, Failed and Cancelled. It
    /// names no file and deletes none, so what was transferred stays. A
    /// part file a Failed item left stays too, and adding the same file
    /// again resumes it. Returns how many rows went.
    pub fn clear_history(&self) -> usize {
        let mut state = self.inner.lock();
        let gone = state.machine.clear_history();
        for id in &gone {
            state.items.remove(id);
        }
        gone.len()
    }

    /// Every transfer waiting, running, paused, or finished lately, oldest
    /// first. O(n log n).
    pub fn transfers(&self) -> Vec<TransferState> {
        let state = self.inner.lock();
        state
            .machine
            .list()
            .into_iter()
            .filter_map(|shown| {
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
                    progress,
                    status: shown.status,
                    cause: shown.cause,
                    note: item.note.clone().filter(|_| {
                        shown.status == TransferStatus::Transferring && !shown.stopping
                    }),
                    stopping: shown.stopping,
                    resume: item.resume.filter(|_| {
                        matches!(
                            shown.status,
                            TransferStatus::Paused | TransferStatus::Failed
                        )
                    }),
                    speed,
                    seconds_left,
                })
            })
            .collect()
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
        direction: Direction,
        name: String,
        source: String,
        destination: String,
        key: String,
        target: Target,
    ) -> Result<u64, FilesError> {
        let (progress_tx, progress) = watch::channel(TransferProgress::default());
        let id = {
            let mut state = self.inner.lock();
            if !state.writing.insert(key.clone()) {
                return Err(FilesError::Busy(key));
            }
            let id = match state.machine.add() {
                Ok(id) => id,
                Err(error) => {
                    state.writing.remove(&key);
                    return Err(error.into());
                }
            };
            state.items.insert(
                id,
                Item {
                    session,
                    direction,
                    name,
                    source,
                    destination,
                    target,
                    progress_tx,
                    progress,
                    stop: None,
                    resume: None,
                    note: None,
                    key,
                    holding: true,
                },
            );
            id
        };
        pump(&self.inner);
        Ok(id)
    }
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
    if item.holding {
        return Ok(false);
    }
    let key = item.key.clone();
    if !state.writing.insert(key.clone()) {
        return Err(FilesError::Busy(key));
    }
    if let Some(item) = state.items.get_mut(&id) {
        item.holding = true;
    }
    Ok(true)
}

/// Frees the item's target.
fn release(state: &mut State, id: u64) {
    if let Some(item) = state.items.get_mut(&id)
        && item.holding
    {
        item.holding = false;
        let key = item.key.clone();
        state.writing.remove(&key);
    }
}

/// Drops the oldest finished rows past the history setting.
fn prune(state: &mut State) {
    let keep = state.limits.history_keep;
    for id in state.machine.prune_history(keep) {
        state.items.remove(&id);
    }
}

fn signal(state: &mut State, id: u64) {
    if let Some(item) = state.items.get_mut(&id) {
        item.stop = None;
    }
}

/// Cancels one item. A running one stops and discards on its way out; one
/// that holds no worker is Cancelled at once and its part files go in the
/// background.
fn cancel_one(inner: &Arc<Inner>, id: u64) -> bool {
    let discard = {
        let mut state = inner.lock();
        let Ok(effect) = state.machine.cancel(id) else {
            return false;
        };
        match effect {
            TransferEffect::Signal => {
                signal(&mut state, id);
                None
            }
            TransferEffect::Discard => {
                release(&mut state, id);
                prune(&mut state);
                state.items.get_mut(&id).map(|i| {
                    i.note = None;
                    i.target.clone()
                })
            }
            TransferEffect::None => None,
        }
    };
    if let Some(target) = discard {
        let inner = Arc::clone(inner);
        tokio::spawn(async move { discard_target(&inner, &target, None).await });
    }
    true
}

/// Starts queued items while fewer than the limit run.
fn pump(inner: &Arc<Inner>) {
    let mut runs = Vec::new();
    {
        let mut state = inner.lock();
        loop {
            let limit = state.limits.concurrent;
            let Some(id) = state.machine.start_next(limit) else {
                break;
            };
            let Some(item) = state.items.get(&id) else {
                let _ = state.machine.finish(id, TransferOutcome::Stopped);
                continue;
            };
            let target = item.target.clone();
            if let Some(cause) = state.refused.get(&target.host).cloned() {
                let _ = state.machine.finish(id, TransferOutcome::Failed(cause));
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
            runs.push(Run {
                id,
                target,
                progress: item.progress_tx.clone(),
                cancel,
            });
        }
    }
    for run in runs {
        let inner = Arc::clone(inner);
        tokio::spawn(work(inner, run));
    }
}

struct Run {
    id: u64,
    target: Target,
    progress: watch::Sender<TransferProgress>,
    cancel: watch::Receiver<()>,
}

/// How a worker's attempts ended.
enum Ended {
    Ran(Result<u64, SftpError>),
    /// It could not get a session in the tries it had.
    Failed(String),
    /// The login was refused or cancelled.
    Refused(String),
}

/// Runs one transfer: its attempts, then the bookkeeping of how it ended.
async fn work(inner: Arc<Inner>, run: Run) {
    let mut sftp: Option<Arc<dyn SftpPort>> = None;
    let mut last: Option<Arc<dyn SftpPort>> = None;
    let ended = {
        let attempts = attempt(&inner, &run, &mut sftp, &mut last);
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
    };
    let (kind, finished_ok) = {
        let state = inner.lock();
        let progress = *run.progress.borrow();
        (
            state.machine.stop_of(run.id),
            progress.done >= progress.total,
        )
    };
    let outcome = match ended {
        Ended::Ran(Ok(_)) if finished_ok => TransferOutcome::Done,
        Ended::Ran(Ok(_)) => TransferOutcome::Failed("the file arrived incomplete".to_owned()),
        Ended::Ran(Err(SftpError::Cancelled)) => TransferOutcome::Stopped,
        // A stop was asked and something else went wrong meanwhile: the
        // user wanted it stopped.
        Ended::Ran(Err(_)) if kind.is_some() => TransferOutcome::Stopped,
        Ended::Ran(Err(error)) => TransferOutcome::Failed(error.to_string()),
        Ended::Failed(cause) | Ended::Refused(cause) => TransferOutcome::Failed(cause),
    };
    let mut resume = None;
    if matches!(outcome, TransferOutcome::Stopped) && kind == Some(TransferStop::Cancel) {
        discard_target(&inner, &run.target, last.as_ref()).await;
    } else if !matches!(outcome, TransferOutcome::Done)
        && let Some(session) = &last
    {
        resume = session.resume_plan(&run.target.job).await.ok();
    }
    {
        let mut state = inner.lock();
        let ended_as = state.machine.finish(run.id, outcome);
        if let Some(item) = state.items.get_mut(&run.id) {
            item.stop = None;
            item.note = None;
            item.resume = resume;
        }
        if ended_as.is_ok_and(|s| s != TransferStatus::Paused) {
            release(&mut state, run.id);
        }
        prune(&mut state);
    }
    pump(&inner);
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
) -> Ended {
    let mut cancelled = run.cancel.clone();
    let mut why = SftpError::Closed.to_string();
    for wait in RETRY_AFTER.iter().map(Some).chain([None]) {
        let verdict = inner.lock().refused.get(&run.target.host).cloned();
        if let Some(cause) = verdict {
            return Ended::Refused(cause);
        }
        set_note(inner, run.id, None);
        let session = if let Some(session) = sftp.clone() {
            Some(session)
        } else {
            let opened = tokio::select! {
                biased;
                _ = cancelled.changed() => return Ended::Ran(Err(SftpError::Cancelled)),
                opened = open_session(inner, &run.target) => opened,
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
            let result = match &run.target.job {
                TransferJob::Download(job) => {
                    session
                        .download(job, run.progress.clone(), run.cancel.clone())
                        .await
                }
                TransferJob::Upload(job) => {
                    session
                        .upload(job, run.progress.clone(), run.cancel.clone())
                        .await
                }
            };
            match result {
                Err(SftpError::Closed) => {
                    *sftp = None;
                    why = SftpError::Closed.to_string();
                }
                other => return Ended::Ran(other),
            }
        }
        let Some(wait) = wait else { break };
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
async fn open_session(inner: &Arc<Inner>, target: &Target) -> Result<Arc<dyn SftpPort>, Opened> {
    let gate = Arc::clone(inner.lock().gates.entry(target.host.clone()).or_default());
    let connection = {
        let _one = gate.lock().await;
        if let Some(cause) = inner.lock().refused.get(&target.host).cloned() {
            return Err(Opened::Refused(cause));
        }
        match inner
            .connections
            .acquire(&target.login, Arc::clone(&target.prompter))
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
                refuse(inner, &target.host, &cause);
                return Err(Opened::Refused(cause));
            }
            Err(error) => return Err(Opened::Later(error.to_string())),
        }
    };
    connection
        .open_sftp()
        .await
        .map_err(|error| Opened::Later(error.to_string()))
}

/// Records the refusal and fails every waiting item of the host, once.
fn refuse(inner: &Arc<Inner>, host: &HostId, cause: &str) {
    let mut state = inner.lock();
    state.refused.insert(host.clone(), cause.to_owned());
    let waiting: Vec<u64> = state
        .items
        .iter()
        .filter(|(_, item)| item.target.host == *host)
        .map(|(id, _)| *id)
        .collect();
    for id in waiting {
        if state.machine.fail_queued(id, cause).is_ok() {
            release(&mut state, id);
        }
    }
    prune(&mut state);
}

/// Removes the part files of a transfer that will not run again, through
/// `hint` or a session of its own. What cannot be reached stays for the
/// next transfer of the same file to resume or replace.
async fn discard_target(inner: &Arc<Inner>, target: &Target, hint: Option<&Arc<dyn SftpPort>>) {
    if let Some(session) = hint
        && !matches!(session.discard(&target.job).await, Err(SftpError::Closed))
    {
        return;
    }
    let browse = inner
        .lock()
        .sessions
        .values()
        .find(|s| s.host == target.host)
        .map(|s| Arc::clone(&s.sftp));
    if let Some(session) = browse
        && !matches!(session.discard(&target.job).await, Err(SftpError::Closed))
    {
        return;
    }
    if let Ok(session) = open_session(inner, target).await {
        let _ = session.discard(&target.job).await;
    }
}

#[cfg(test)]
mod tests;
