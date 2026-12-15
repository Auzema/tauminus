// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Each command's full output, kept with its history entry (ADR 0048).
//!
//! Every pane that may keep full output gets an [`Archiver`] in its
//! session's [`TapKind::Outputs`] slot when it attaches, before its first
//! byte. It reads the OSC 133 marks in what the view gets and numbers
//! commands from that first byte, as the view does. While the pane is
//! watched it copies each command's output, from its `C` to its `D`, to one
//! writer thread shared by every pane. The writer seals each output to the
//! vault's recordings key in a file of its own, so keeping works with the
//! vault locked and reading needs it open.
//!
//! The pump never waits on the disk. Past a per-session and an overall
//! backlog, a command's output stops being kept there and its end says so.
//! Past [`OUTPUT_HEAD`], only the last [`OUTPUT_TAIL`] is kept. Output on
//! the alternate screen, a full-screen program's, is left out and counted.
//!
//! When the view records a command in the history, it claims the output by
//! the command's number and exit status: a status that differs means the
//! two counts parted, and the pane keeps no more. An output not claimed
//! within [`Timing::claim_window`] is deleted.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use tauminus_domain::command_output::{
    FullOutput, KeepOutput, MAX_COMMAND_OUTPUT, MAX_OUTPUT_FILE, MAX_RECORD, NotKept, OUTPUT_HEAD,
    OUTPUT_TAIL, Omitted, OutputId, OutputRecord, RecordDecoder, encode_output, encode_record,
    encoded_output_len, keeps_full_output, pane_keeps_output,
};
use tauminus_domain::shell_marks::{
    Carry, CommandCounter, MAX_MARK_PAYLOAD, MarkScanner, ScanEvent, Segment,
};
use tauminus_domain::{SessionId, SessionMeta, TerminalSize};
use thiserror::Error;
use tracing::warn;
use zeroize::Zeroizing;

use crate::history::OutputLinks;
use crate::ports::{OutputFile, OutputFileStore, OutputTap};
use crate::session::{SessionError, SessionManager, TapMaker};
use crate::vault::{Vault, VaultError};

/// Output bytes one session may have queued for the writer.
const SESSION_QUEUE: usize = 8 << 20;
/// Output bytes every session together may have queued for the writer.
const TOTAL_QUEUE: usize = 32 << 20;
/// Jobs queued for the writer; one per batch of a command's output.
const JOBS: usize = 4096;
/// Outputs a session's table holds; an older one not claimed is deleted.
const FINISHED_PER_SESSION: usize = 64;
/// The writer prunes to the retention after making this many files.
const PRUNE_EVERY: u32 = 200;
/// Bytes written before a prune, however small the size cap.
const PRUNE_BYTES: u64 = 8 << 20;
/// The tail ring's size: [`OUTPUT_TAIL`].
const TAIL: usize = 1 << 20;
const _: () = assert!(TAIL as u64 == OUTPUT_TAIL);
/// The header before each record's payload.
const RECORD_HEADER: usize = encoded_output_len(1) - 1;
/// Room any record but output takes, header included.
const RECORD_ROOM: usize = 32;
/// Bytes a file may spend on records' headers and on records other than
/// output, beside the output itself: the output never pays for them.
const FRAMING: u64 = MAX_OUTPUT_FILE - MAX_COMMAND_OUTPUT;
/// Framing kept back for what the end writes: the tail's headers, what
/// was left out, a size and the end itself.
const END_ROOM: u64 = 256;
/// Framing an output record shorter than [`MAX_RECORD`] may not take, so
/// sizes and full-screen notes still have room: past it, small batches
/// are joined into whole records.
const SHORT_FLOOR: u64 = 4096;
const _: () = assert!(
    RECORD_ROOM as u64
        + OUTPUT_HEAD.div_ceil(MAX_RECORD as u64) * RECORD_HEADER as u64
        + END_ROOM
        + SHORT_FLOOR
        <= FRAMING
);
/// Most bytes of a sequence held back while the next batch decides
/// whether it is a mark: a mark's longest payload and its frame.
const HELD: usize = MAX_MARK_PAYLOAD + 64;
/// The shortest age a retention may set: younger files may still be
/// waiting to be claimed.
const MIN_AGE_MS: i64 = 60 * 60 * 1000;

#[derive(Debug, Error)]
pub enum OutputError {
    #[error(transparent)]
    Vault(#[from] VaultError),
    #[error(transparent)]
    Session(#[from] SessionError),
    #[error("could not read or write full output: {0}")]
    Store(String),
    #[error("no output {0}")]
    NotFound(String),
}

/// Whether a pane keeps its commands' full output, and why not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Watching {
    On,
    Off(NotWatched),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum NotWatched {
    #[error(transparent)]
    NotKept(#[from] NotKept),
    /// Output is sealed to the vault's key.
    #[error("full output is kept only with a vault")]
    NoVault,
    /// The vault's recordings key is made the first time it is open.
    #[error("unlock the vault once to start keeping full output")]
    NoKey,
    /// The pane opened before full output was kept: its commands were not
    /// counted from its start.
    #[error("this pane opened before full output was kept")]
    Untapped,
    /// Its commands could no longer be told apart; it keeps no more.
    #[error("this pane's commands could not be told apart")]
    Parted,
    /// A later watch or stop of the pane came first.
    #[error("a later change to this pane came first")]
    Superseded,
}

/// How long things wait. Tests shorten them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// The writer makes what it has survive a crash this often.
    pub flush_every: Duration,
    /// An output not claimed this long after its command ended is deleted.
    pub claim_window: Duration,
    /// A session's table is kept this long after the session ends, so the
    /// view can still claim its last commands.
    pub table_after_end: Duration,
    /// A file no history entry names is deleted once it is this old.
    pub orphan_age: Duration,
    /// The retention is applied at least this often while the writer runs.
    pub prune_every: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            flush_every: Duration::from_secs(1),
            claim_window: Duration::from_secs(60),
            table_after_end: Duration::from_secs(60),
            orphan_age: Duration::from_hours(1),
            prune_every: Duration::from_hours(1),
        }
    }
}

/// How much full output stays on disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OutputRetention {
    /// Older files are deleted; at least an hour.
    pub max_age_ms: i64,
    /// Past it, the oldest files are deleted.
    pub max_bytes: u64,
    /// Past it, the oldest files are deleted.
    pub max_files: usize,
}

impl Default for OutputRetention {
    fn default() -> Self {
        Self {
            max_age_ms: 30 * 24 * 60 * 60 * 1000,
            max_bytes: 2 << 30,
            max_files: 20_000,
        }
    }
}

/// How much full output is on disk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutputUsage {
    pub files: u64,
    pub bytes: u64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Makes room for `extra` more bytes in `records` without leaving a copy
/// of them in freed memory: a larger buffer is made and the old one wiped.
fn reserve(records: &mut Zeroizing<Vec<u8>>, extra: usize) {
    let need = records.len() + extra;
    if need > records.capacity() {
        let mut grown = Zeroizing::new(Vec::with_capacity(need.max(records.capacity() * 2)));
        grown.extend_from_slice(records);
        *records = grown;
    }
}

/// What is queued for one file. The writer counts down what it took.
#[derive(Debug, Default)]
struct Pipe {
    /// Bytes this file's session has queued.
    session: Arc<AtomicUsize>,
    /// Jobs of this file in the queue.
    jobs: AtomicUsize,
    /// The writer could not make the file: there is nothing to name.
    failed: AtomicBool,
}

/// Records for one file, in order.
struct FileJob {
    id: OutputId,
    /// The key to seal to, on the job that makes the file.
    create: Option<[u8; 32]>,
    records: Zeroizing<Vec<u8>>,
    /// On the last job: whether the output is kept, or deleted.
    end: Option<bool>,
    pipe: Arc<Pipe>,
    /// Counted in the queue's bytes and the pipe's jobs.
    queued: bool,
}

enum Job {
    File(FileJob),
    /// Something changed that the writer should look at.
    Nudge,
    /// Delete every output but those of commands still running, once all
    /// queued before this is written, and say how many went.
    Clear(SyncSender<Result<usize, String>>),
    /// Say when all queued before this is written.
    Barrier(SyncSender<()>),
}

/// One finished output in a session's table.
#[derive(Debug)]
struct Finished {
    ordinal: u32,
    exit: Option<i32>,
    output: FullOutput,
    ended: Instant,
    claimed: bool,
    pipe: Arc<Pipe>,
}

/// One session's finished outputs, newest last.
#[derive(Debug, Default)]
struct Kept {
    finished: VecDeque<Finished>,
    /// When the session ended.
    ended: Option<Instant>,
    /// The view's count and this one parted: nothing more is claimed.
    off: bool,
}

/// What the archivers, the use case and the writer share.
struct Shared {
    jobs: SyncSender<Job>,
    /// Bytes queued for the writer, every session together.
    queued: AtomicUsize,
    table: Mutex<HashMap<SessionId, Kept>>,
    /// Last jobs that did not fit in the queue; one per file at most.
    late: Mutex<Vec<FileJob>>,
    /// Files to delete once nothing is queued for them.
    doomed: Mutex<Vec<(OutputId, Option<Arc<Pipe>>)>>,
    /// Outputs of commands still running, or ending: from their first
    /// job until they are in the table or doomed.
    open: Mutex<HashSet<OutputId>>,
    /// `None` until the settings say it: nothing is pruned by a policy
    /// the person did not set.
    retention: Mutex<Option<OutputRetention>>,
    /// A prune runs.
    pruning: AtomicBool,
    timing: Timing,
}

impl Shared {
    /// Queues `job` unless the writer is that far behind. Never waits.
    fn send(&self, mut job: FileJob) -> Result<(), FileJob> {
        let len = job.records.len();
        if job.pipe.session.load(Ordering::Acquire) + len > SESSION_QUEUE
            || self.queued.load(Ordering::Acquire) + len > TOTAL_QUEUE
        {
            return Err(job);
        }
        self.queued.fetch_add(len, Ordering::AcqRel);
        job.pipe.session.fetch_add(len, Ordering::AcqRel);
        job.pipe.jobs.fetch_add(1, Ordering::AcqRel);
        job.queued = true;
        match self.jobs.try_send(Job::File(job)) {
            Err(
                TrySendError::Full(Job::File(mut job))
                | TrySendError::Disconnected(Job::File(mut job)),
            ) => {
                self.taken(&job);
                job.queued = false;
                Err(job)
            }
            _ => Ok(()),
        }
    }

    /// Counts down a job the writer took, or one that did not go.
    fn taken(&self, job: &FileJob) {
        if job.queued {
            let len = job.records.len();
            self.queued.fetch_sub(len, Ordering::AcqRel);
            job.pipe.session.fetch_sub(len, Ordering::AcqRel);
            job.pipe.jobs.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Sets a file's last job aside when the queue is full: the writer
    /// picks it up once the file's earlier jobs are done.
    fn set_aside(&self, job: FileJob) {
        lock(&self.late).push(job);
        self.nudge();
    }

    fn doom(&self, id: OutputId, pipe: Option<Arc<Pipe>>) {
        lock(&self.doomed).push((id, pipe));
    }

    /// Waits until the writer has written all queued before now, a file's
    /// last job set aside included. Never on the writer, nor under a lock
    /// it takes.
    fn settle(&self) {
        let (reply, answer) = sync_channel(1);
        if self.jobs.send(Job::Barrier(reply)).is_ok() {
            let _ = answer.recv();
        }
    }

    /// Wakes the writer; when the queue is full it is awake anyway.
    fn nudge(&self) {
        let _ = self.jobs.try_send(Job::Nudge);
    }

    /// Whether the writer has nothing to wait for but jobs.
    fn quiet(&self) -> bool {
        // One lock at a time: the archivers take the table, then the doomed.
        let late = lock(&self.late).is_empty();
        let doomed = lock(&self.doomed).is_empty();
        late && doomed
            && lock(&self.table)
                .values()
                .all(|kept| kept.ended.is_none() && kept.finished.iter().all(|f| f.claimed))
    }

    /// Files a prune or sweep leaves alone: being written, or waiting to
    /// be claimed. Taken after the files are listed, so a file listed is
    /// here unless it was claimed or doomed before.
    fn busy(&self) -> HashSet<OutputId> {
        // An output leaves `open` only once it is in the table.
        let mut busy = lock(&self.open).clone();
        for kept in lock(&self.table).values() {
            busy.extend(
                kept.finished
                    .iter()
                    .filter(|f| !f.claimed)
                    .map(|f| f.output.id.clone()),
            );
        }
        busy.extend(lock(&self.late).iter().map(|job| job.id.clone()));
        busy
    }

    /// Discards the unclaimed outputs of `kept`.
    fn doom_unclaimed(&self, kept: &mut Kept) {
        for finished in kept.finished.drain(..) {
            if !finished.claimed {
                self.doom(finished.output.id, Some(finished.pipe));
            }
        }
    }

    /// Applies the retention on a thread of its own, unless one runs.
    fn prune_soon(self: &Arc<Self>, store: &Arc<dyn OutputFileStore>) {
        if self.pruning.swap(true, Ordering::AcqRel) {
            return;
        }
        let (shared, store) = (Arc::clone(self), Arc::clone(store));
        let spawned = std::thread::Builder::new()
            .name("outputs-prune".into())
            .spawn(move || {
                if let Err(error) = prune(store.as_ref(), &shared, now_ms()) {
                    warn!(%error, "could not prune full outputs");
                }
                shared.pruning.store(false, Ordering::Release);
            });
        if let Err(error) = spawned {
            warn!(%error, "could not prune full outputs");
            self.pruning.store(false, Ordering::Release);
        }
    }
}

/// Keeps commands' full output: watches panes, hands outputs to the history
/// and reads them back.
pub struct CommandOutputs {
    store: Arc<dyn OutputFileStore>,
    vault: Arc<Vault>,
    sessions: Arc<SessionManager>,
    shared: Arc<Shared>,
    archivers: Arc<Archivers>,
}

impl std::fmt::Debug for CommandOutputs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandOutputs").finish_non_exhaustive()
    }
}

impl CommandOutputs {
    /// Starts the writer thread and gives every session attached from now
    /// on that may keep output an archiver. Made before any pane opens.
    /// `retention` is the saved one, which the writer's first prune keeps
    /// to; `None` when the settings would not read, and nothing is pruned
    /// until [`Self::set_retention`].
    ///
    /// # Errors
    /// When the thread cannot start.
    pub fn new(
        store: Arc<dyn OutputFileStore>,
        vault: Arc<Vault>,
        sessions: Arc<SessionManager>,
        timing: Timing,
        retention: Option<OutputRetention>,
    ) -> Result<Self, OutputError> {
        let (jobs, received) = sync_channel(JOBS);
        let shared = Arc::new(Shared {
            jobs,
            queued: AtomicUsize::new(0),
            table: Mutex::default(),
            late: Mutex::default(),
            doomed: Mutex::default(),
            open: Mutex::default(),
            retention: Mutex::new(retention.map(at_least_an_hour)),
            pruning: AtomicBool::new(false),
            timing,
        });
        let writer = Writer {
            store: Arc::clone(&store),
            files: HashMap::new(),
            made: 0,
            written: 0,
        };
        let weak = Arc::downgrade(&shared);
        std::thread::Builder::new()
            .name("outputs-writer".into())
            .spawn(move || writer.run(&received, &weak, timing))
            .map_err(|e| OutputError::Store(e.to_string()))?;
        let archivers = Arc::new(Archivers {
            store: Arc::clone(&store),
            shared: Arc::clone(&shared),
            active: Mutex::default(),
        });
        sessions.set_outputs_tap_maker(Arc::clone(&archivers) as Arc<dyn TapMaker>);
        Ok(Self {
            store,
            vault,
            sessions,
            shared,
            archivers,
        })
    }

    /// The retention from now on; an age under an hour counts as an hour.
    pub fn set_retention(&self, retention: OutputRetention) {
        *lock(&self.shared.retention) = Some(at_least_an_hour(retention));
    }

    /// Starts keeping `session`'s commands' output, from the next command
    /// that starts, when its pane may: `keep` is what the settings and its
    /// saved host say, worked out by the caller, not the view. `size` is
    /// the terminal's, taken only until a resize or an earlier watch has
    /// said it, so watching again never undoes a resize. Commands keep
    /// their numbers: they are counted from
    /// the session's first byte, watched or not. A pane that may not keep
    /// output stops keeping it.
    ///
    /// # Errors
    /// The session ended, or the vault would not say its key.
    pub async fn watch(
        &self,
        session: SessionId,
        size: TerminalSize,
        keep: KeepOutput,
    ) -> Result<Watching, OutputError> {
        let meta = self.sessions.meta(session)?;
        if let Err(why) = keeps_full_output(&meta, keep) {
            self.stop(session);
            return Ok(Watching::Off(why.into()));
        }
        let Some(archiver) = self.archivers.get(session) else {
            return Ok(Watching::Off(NotWatched::Untapped));
        };
        // Any watch or stop that comes while the vault is asked wins.
        let ticket = archiver.ticket();
        let public = match self.vault.recording_public_key().await {
            Ok(public) => public,
            Err(VaultError::Missing | VaultError::Locked) => {
                if !archiver.stop_if(ticket) {
                    return Ok(Watching::Off(NotWatched::Superseded));
                }
                self.forget_unclaimed(session);
                // Locked with no key in the file: there may be no vault.
                let why = if self.vault.status().await.exists {
                    NotWatched::NoKey
                } else {
                    NotWatched::NoVault
                };
                return Ok(Watching::Off(why));
            }
            Err(error) => return Err(error.into()),
        };
        Ok(archiver.keep(ticket, public, size))
    }

    /// Stops keeping `session`'s output: the command running is not kept,
    /// and what was kept and not claimed is deleted. Its commands are
    /// still counted.
    pub fn stop(&self, session: SessionId) {
        if let Some(archiver) = self.archivers.get(session) {
            archiver.stop();
        }
        self.forget_unclaimed(session);
    }

    /// Deletes what `session` kept and was not claimed.
    fn forget_unclaimed(&self, session: SessionId) {
        if let Some(kept) = lock(&self.shared.table).get_mut(&session) {
            self.shared.doom_unclaimed(kept);
        }
        self.shared.nudge();
    }

    /// The output of `session`'s command `ordinal`, for the history entry
    /// the view records, when it was kept and not claimed before. `exit`
    /// is the status the view read from the command's `D`: one that
    /// differs means the counts parted, and the pane keeps no more. O(64).
    pub fn claim(&self, session: SessionId, ordinal: u32, exit: Option<i32>) -> Option<FullOutput> {
        let window = self.shared.timing.claim_window;
        let mut table = lock(&self.shared.table);
        let kept = table.get_mut(&session)?;
        if kept.off {
            return None;
        }
        let finished = kept.finished.iter_mut().find(|f| f.ordinal == ordinal)?;
        if finished.claimed
            || finished.ended.elapsed() >= window
            || finished.pipe.failed.load(Ordering::Acquire)
        {
            return None;
        }
        if finished.exit != exit {
            warn!(
                ordinal,
                "a command's exit status differs from the view's; keeping no more full output for this pane"
            );
            kept.off = true;
            self.shared.doom_unclaimed(kept);
            drop(table);
            if let Some(archiver) = self.archivers.get(session) {
                archiver.part();
            }
            self.shared.nudge();
            return None;
        }
        finished.claimed = true;
        Some(finished.output.clone())
    }

    /// The history keeps no entry for `session`'s command `ordinal`,
    /// claimed or not: its output is deleted. Only for a command the
    /// history did not record: an entry that names it would name nothing.
    pub fn discard(&self, session: SessionId, ordinal: u32) {
        let mut table = lock(&self.shared.table);
        let Some(kept) = table.get_mut(&session) else {
            return;
        };
        if let Some(at) = kept.finished.iter().position(|f| f.ordinal == ordinal)
            && let Some(finished) = kept.finished.remove(at)
        {
            self.shared.doom(finished.output.id, Some(finished.pipe));
            drop(table);
            self.shared.nudge();
        }
    }

    /// Opens output `id` and hands its records to `each`, in order, on a
    /// blocking thread, until `each` returns `false`. Needs the vault open.
    /// `Ok(false)`: it ends early, as after a crash, or `each` stopped.
    ///
    /// # Errors
    /// Not an id or no such file, the vault locked, or the file damaged.
    pub async fn read(
        &self,
        id: &str,
        mut each: impl FnMut(OutputRecord) -> bool + Send + 'static,
    ) -> Result<bool, OutputError> {
        let not_found = || OutputError::NotFound(id.to_owned());
        let id = OutputId::parse(id).map_err(|_| not_found())?;
        let keys = self.vault.recording_keys().await?;
        let store = Arc::clone(&self.store);
        let read = tokio::task::spawn_blocking(move || {
            let mut decoder = RecordDecoder::new();
            let mut records = Vec::new();
            let mut damaged = None;
            let mut stopped = false;
            let whole = store.read(&id, &keys.secret, &mut |plain| {
                if let Err(error) = decoder.push(plain, &mut records) {
                    damaged = Some(error);
                    return false;
                }
                for record in records.drain(..) {
                    if !each(record) {
                        stopped = true;
                        return false;
                    }
                }
                true
            })?;
            if let Some(error) = damaged {
                return Err(error.to_string());
            }
            Ok(whole.map(|whole| whole && !stopped && decoder.ended()))
        })
        .await
        .map_err(|e| OutputError::Store(e.to_string()))?
        .map_err(OutputError::Store)?;
        read.ok_or_else(not_found)
    }

    /// How much full output is on disk.
    ///
    /// # Errors
    /// The folder would not list.
    pub async fn usage(&self) -> Result<OutputUsage, OutputError> {
        let store = Arc::clone(&self.store);
        blocking(move || {
            let files = store.list()?;
            Ok(OutputUsage {
                files: files.len() as u64,
                bytes: files.iter().map(|f| f.bytes).sum(),
            })
        })
        .await
    }

    /// Which of `ids` are still on disk: one look per id, never a listing
    /// of the folder. O(ids).
    ///
    /// # Errors
    /// A file could not be looked at.
    pub async fn present(&self, ids: Vec<OutputId>) -> Result<HashSet<OutputId>, OutputError> {
        if ids.is_empty() {
            return Ok(HashSet::new());
        }
        let store = Arc::clone(&self.store);
        // A page of hits checks its own few files, not the folder.
        blocking(move || Ok(store.present(&ids)?.into_iter().collect())).await
    }

    /// Applies the retention now; how many files went.
    ///
    /// # Errors
    /// The folder would not list.
    pub async fn prune(&self) -> Result<usize, OutputError> {
        let store = Arc::clone(&self.store);
        let shared = Arc::clone(&self.shared);
        blocking(move || prune(store.as_ref(), &shared, now_ms())).await
    }

    /// Deletes every kept output of a command that has ended, claimed or
    /// not, and is no longer claimable; how many went. The writer does it
    /// once everything queued before is written, so no output it is still
    /// writing, or has yet to make, outlives the clear. Commands still
    /// running keep theirs. The history's entries still name them:
    /// [`crate::history::History::unlink_outputs`] forgets that, and goes
    /// first, so a failure here leaves files for the sweep rather than
    /// entries naming nothing.
    ///
    /// # Errors
    /// The folder would not list, a file would not go, or the writer
    /// stopped.
    pub async fn clear(&self) -> Result<usize, OutputError> {
        let shared = Arc::clone(&self.shared);
        blocking(move || {
            let stopped = || "the full output writer stopped".to_owned();
            let (reply, answer) = sync_channel(1);
            // Waits for room: everything queued before it goes first.
            shared.jobs.send(Job::Clear(reply)).map_err(|_| stopped())?;
            answer.recv().map_err(|_| stopped())?
        })
        .await
    }

    /// What the history tells when commands naming outputs go.
    pub fn links(&self) -> Arc<dyn OutputLinks> {
        Arc::new(Links {
            store: Arc::clone(&self.store),
            shared: Arc::clone(&self.shared),
        })
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, OutputError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| OutputError::Store(e.to_string()))?
        .map_err(OutputError::Store)
}

fn at_least_an_hour(retention: OutputRetention) -> OutputRetention {
    OutputRetention {
        max_age_ms: retention.max_age_ms.max(MIN_AGE_MS),
        ..retention
    }
}

/// Deletes files older than the retention's age, then the oldest until
/// the rest fit its size and count, leaving busy ones; none before the
/// retention is known. O(files log files).
fn prune(store: &dyn OutputFileStore, shared: &Shared, now_ms: i64) -> Result<usize, String> {
    let Some(retention) = *lock(&shared.retention) else {
        return Ok(0);
    };
    let mut files: Vec<OutputFile> = store.list()?;
    let busy = shared.busy();
    files.sort_by_key(|f| f.modified_ms);
    let mut total: u64 = files.iter().map(|f| f.bytes).sum();
    let mut count = files.len();
    let oldest = now_ms.saturating_sub(retention.max_age_ms);
    let mut doomed = Vec::new();
    for file in files {
        if busy.contains(&file.id) {
            continue;
        }
        if file.modified_ms < oldest || total > retention.max_bytes || count > retention.max_files {
            total = total.saturating_sub(file.bytes);
            count -= 1;
            doomed.push(file.id);
        }
    }
    store.delete(&doomed)
}

/// Every pane's archiver, made as its session attaches.
struct Archivers {
    store: Arc<dyn OutputFileStore>,
    shared: Arc<Shared>,
    active: Mutex<HashMap<SessionId, Arc<Archiver>>>,
}

impl std::fmt::Debug for Archivers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Archivers").finish_non_exhaustive()
    }
}

impl Archivers {
    fn get(&self, session: SessionId) -> Option<Arc<Archiver>> {
        lock(&self.active).get(&session).cloned()
    }
}

impl TapMaker for Archivers {
    fn tap(&self, session: SessionId, meta: &SessionMeta) -> Option<Arc<dyn OutputTap>> {
        if !pane_keeps_output(meta) {
            return None;
        }
        let archiver = Arc::new(Archiver::new(
            session,
            Arc::clone(&self.store),
            Arc::clone(&self.shared),
        ));
        lock(&self.shared.table).insert(session, Kept::default());
        let mut active = lock(&self.active);
        active.retain(|_, archiver| !archiver.ended());
        active.insert(session, Arc::clone(&archiver));
        Some(archiver)
    }
}

/// Deletes the outputs the history forgot, and those it does not name.
struct Links {
    store: Arc<dyn OutputFileStore>,
    shared: Arc<Shared>,
}

impl OutputLinks for Links {
    /// Waits for the writer to write what was queued before, since an
    /// output that left its table may still be queued. Outputs still in a
    /// table go once the writer is done with them; the rest go here, off
    /// the writer. O(table + ids).
    fn forgotten(&self, ids: Vec<OutputId>) {
        // A command's output may have left the table while its jobs, the
        // one that makes its file included, still wait: those go first.
        self.shared.settle();
        let mut now = Vec::new();
        {
            let table = lock(&self.shared.table);
            let pipes: HashMap<&OutputId, &Arc<Pipe>> = table
                .values()
                .flat_map(|kept| kept.finished.iter())
                .map(|f| (&f.output.id, &f.pipe))
                .collect();
            let mut doomed = lock(&self.shared.doomed);
            for id in ids {
                match pipes.get(&id) {
                    Some(pipe) => doomed.push((id, Some(Arc::clone(pipe)))),
                    None => now.push(id),
                }
            }
        }
        self.shared.nudge();
        if now.is_empty() {
            return;
        }
        // Retention deleted many files the history still names: only
        // those still there cost a call.
        let there: HashSet<OutputId> = match self.store.list() {
            Ok(files) => files.into_iter().map(|f| f.id).collect(),
            Err(error) => {
                warn!(%error, "could not list kept outputs");
                return;
            }
        };
        now.retain(|id| there.contains(id));
        if let Err(error) = self.store.delete(&now) {
            warn!(%error, "could not delete forgotten full outputs");
        }
    }

    fn sweep(&self, named: HashSet<OutputId>) {
        let age = i64::try_from(self.shared.timing.orphan_age.as_millis()).unwrap_or(i64::MAX);
        let before = now_ms().saturating_sub(age);
        let listed = match self.store.list() {
            Ok(files) => files,
            Err(error) => {
                warn!(%error, "could not list kept outputs");
                return;
            }
        };
        let busy = self.shared.busy();
        let orphans: Vec<OutputId> = listed
            .into_iter()
            .filter(|f| f.modified_ms < before && !named.contains(&f.id) && !busy.contains(&f.id))
            .map(|f| f.id)
            .collect();
        match self.store.delete(&orphans) {
            Ok(0) => {}
            Ok(removed) => tracing::info!(removed, "full outputs no command names deleted"),
            Err(error) => warn!(%error, "could not delete full outputs no command names"),
        }
    }
}

/// The end of a command's output past the head: the last [`OUTPUT_TAIL`]
/// bytes, in a ring made the first time it is needed.
struct Tail {
    ring: Zeroizing<Vec<u8>>,
    /// Where the oldest byte is once the ring is full.
    at: usize,
    /// Bytes that went through and out of the ring, and others left out
    /// past the head.
    dropped: u64,
}

impl Tail {
    fn new() -> Self {
        Self {
            ring: Zeroizing::new(Vec::with_capacity(TAIL)),
            at: 0,
            dropped: 0,
        }
    }

    /// O(bytes.len()), at most one ring's worth copied.
    fn push(&mut self, mut bytes: &[u8]) {
        if bytes.len() >= TAIL {
            self.dropped += (self.ring.len() + bytes.len() - TAIL) as u64;
            self.ring.clear();
            self.ring.extend_from_slice(&bytes[bytes.len() - TAIL..]);
            self.at = 0;
            return;
        }
        if self.ring.len() < TAIL {
            let first = (TAIL - self.ring.len()).min(bytes.len());
            self.ring.extend_from_slice(&bytes[..first]);
            bytes = &bytes[first..];
        }
        while !bytes.is_empty() {
            let n = (TAIL - self.at).min(bytes.len());
            self.ring[self.at..self.at + n].copy_from_slice(&bytes[..n]);
            self.dropped += n as u64;
            self.at = (self.at + n) % TAIL;
            bytes = &bytes[n..];
        }
    }

    fn len(&self) -> usize {
        self.ring.len()
    }

    /// The ring, oldest first, as output records.
    fn encode(&self, out: &mut Zeroizing<Vec<u8>>) {
        reserve(out, encoded_output_len(self.ring.len()) + RECORD_ROOM);
        encode_output(&self.ring[self.at..], out);
        encode_output(&self.ring[..self.at], out);
    }
}

/// The command whose output is being kept.
///
/// Its file holds at most [`MAX_COMMAND_OUTPUT`] of output, the first
/// [`OUTPUT_HEAD`] and the last [`OUTPUT_TAIL`], and at most [`FRAMING`]
/// besides: records' headers and records other than output never take the
/// output's room. Short records are written while they leave framing for
/// the rest; past that, small batches are joined into whole records.
struct Capture {
    ordinal: u32,
    id: OutputId,
    /// The key its file is sealed to.
    public: [u8; 32],
    pipe: Arc<Pipe>,
    /// The job that makes the file went.
    created: bool,
    /// The file was never made: nothing of this command is kept.
    dead: bool,
    /// Records not yet queued.
    records: Zeroizing<Vec<u8>>,
    /// Head output not yet in a record, shorter than [`MAX_RECORD`].
    held: Zeroizing<Vec<u8>>,
    /// Output bytes in `records`.
    pending: u64,
    /// Bytes that `records` say were left out.
    omitted: u64,
    /// Output bytes queued.
    sent: u64,
    /// Output bytes taken into the head, in records or held.
    head: u64,
    /// Bytes of records' headers and of records other than output.
    framing: u64,
    /// Alternate-screen bytes left out and not yet recorded.
    alt: u64,
    tail: Option<Tail>,
    /// A size not recorded where it changed, as the head was full or had
    /// no framing left: recorded at the end, before the tail.
    late_size: Option<TerminalSize>,
    /// Output bytes lost once the writer fell behind; nothing more is
    /// queued but the end.
    behind: Option<u64>,
}

impl Capture {
    fn new(
        ordinal: u32,
        id: OutputId,
        public: [u8; 32],
        session: &Arc<AtomicUsize>,
        size: TerminalSize,
    ) -> Self {
        let mut capture = Self {
            ordinal,
            id,
            public,
            pipe: Arc::new(Pipe {
                session: Arc::clone(session),
                ..Pipe::default()
            }),
            created: false,
            dead: false,
            records: Zeroizing::new(Vec::new()),
            held: Zeroizing::new(Vec::new()),
            pending: 0,
            omitted: 0,
            sent: 0,
            head: 0,
            framing: 0,
            alt: 0,
            tail: None,
            late_size: None,
            behind: None,
        };
        capture.record(&OutputRecord::Begin {
            at_ms: now_ms(),
            size,
        });
        capture
    }

    /// Head output bytes left.
    fn room(&self) -> u64 {
        OUTPUT_HEAD.saturating_sub(self.head)
    }

    /// Framing the head's output may still take, what is held included:
    /// a header for each record, the records as full as they can be.
    fn reserved(&self) -> u64 {
        (self.room() + self.held.len() as u64).div_ceil(MAX_RECORD as u64) * RECORD_HEADER as u64
    }

    /// Whether `extra` more framing leaves room for the head's output
    /// and for the end. O(1).
    fn affords(&self, extra: u64) -> bool {
        self.framing + extra + self.reserved() + END_ROOM <= FRAMING
    }

    /// A record other than output. In the head, callers ask
    /// [`Self::affords`] first; the end has [`END_ROOM`].
    fn record(&mut self, record: &OutputRecord) {
        reserve(&mut self.records, RECORD_ROOM);
        let before = self.records.len();
        encode_record(record, &mut self.records);
        self.framing += (self.records.len() - before) as u64;
    }

    /// `bytes` of output as records. O(bytes.len()): one copy.
    fn encode(&mut self, bytes: &[u8]) {
        reserve(&mut self.records, encoded_output_len(bytes.len()));
        let before = self.records.len();
        encode_output(bytes, &mut self.records);
        self.framing += (self.records.len() - before - bytes.len()) as u64;
        self.pending += bytes.len() as u64;
    }

    /// The held output as a record, before anything recorded after it.
    fn release(&mut self) {
        if !self.held.is_empty() {
            let held = std::mem::replace(&mut self.held, Zeroizing::new(Vec::new()));
            self.encode(&held);
        }
    }

    /// Output the view got. O(bytes.len()): whole records are copied
    /// once, the rest of a batch twice.
    fn output(&mut self, bytes: &[u8]) {
        if bytes.is_empty() || self.dead {
            return;
        }
        if let Some(lost) = &mut self.behind {
            *lost += bytes.len() as u64;
            return;
        }
        self.alt_ended(false);
        if let Some(tail) = &mut self.tail {
            tail.push(bytes);
            return;
        }
        let room = usize::try_from(self.room()).unwrap_or(usize::MAX);
        let (mut head, rest) = bytes.split_at(room.min(bytes.len()));
        self.head += head.len() as u64;
        if !self.held.is_empty() {
            // The held record fills first, and goes once whole.
            let n = (MAX_RECORD - self.held.len()).min(head.len());
            reserve(&mut self.held, n);
            self.held.extend_from_slice(&head[..n]);
            head = &head[n..];
            if self.held.len() == MAX_RECORD {
                self.release();
            }
        }
        // Whole records go as they are; the rest is held.
        let whole = head.len() / MAX_RECORD * MAX_RECORD;
        if whole > 0 {
            self.encode(&head[..whole]);
        }
        if whole < head.len() {
            reserve(&mut self.held, head.len() - whole);
            self.held.extend_from_slice(&head[whole..]);
        }
        if !rest.is_empty() {
            self.tail.get_or_insert_with(Tail::new).push(rest);
        }
    }

    /// Alternate-screen output, left out and counted.
    fn left_out(&mut self, bytes: usize) {
        if !self.dead {
            match &mut self.behind {
                Some(lost) => *lost += bytes as u64,
                None => self.alt += bytes as u64,
            }
        }
    }

    /// Records the alternate-screen output left out since the last
    /// output; past the head, it counts with what was cut. With no
    /// framing to spare it waits for more output, or for the end, which
    /// `last` says this is.
    fn alt_ended(&mut self, last: bool) {
        if self.alt == 0 || self.behind.is_some() {
            return;
        }
        if let Some(tail) = &mut self.tail {
            tail.dropped += std::mem::take(&mut self.alt);
            return;
        }
        if !last && !self.affords((RECORD_HEADER + RECORD_ROOM) as u64) {
            return;
        }
        let bytes = std::mem::take(&mut self.alt);
        self.release();
        self.record(&OutputRecord::Omitted {
            why: Omitted::AltScreen,
            bytes,
        });
        self.omitted += bytes;
    }

    fn resize(&mut self, size: TerminalSize) {
        if self.dead || self.behind.is_some() {
            return;
        }
        if self.tail.is_none()
            && self.room() > 0
            && self.affords((RECORD_HEADER + RECORD_ROOM) as u64)
        {
            self.release();
            self.record(&OutputRecord::Resize(size));
        } else {
            self.late_size = Some(size);
        }
    }

    fn job(&mut self, end: Option<bool>) -> FileJob {
        FileJob {
            id: self.id.clone(),
            create: (!self.created).then_some(self.public),
            records: std::mem::replace(&mut self.records, Zeroizing::new(Vec::new())),
            end,
            pipe: Arc::clone(&self.pipe),
            queued: false,
        }
    }

    /// Queues what this batch added. A file never made is given up; one
    /// made falls behind.
    fn flush(&mut self, shared: &Shared) {
        if self.dead || self.behind.is_some() {
            return;
        }
        // A short record only while it leaves framing for sizes and
        // notes: past that, held output waits to fill a whole one.
        if !self.held.is_empty() && self.affords(RECORD_HEADER as u64 + SHORT_FLOOR) {
            self.release();
        }
        if self.created && self.records.is_empty() {
            return;
        }
        let job = self.job(None);
        match shared.send(job) {
            Ok(()) => {
                self.created = true;
                self.sent += self.pending;
                self.pending = 0;
                self.omitted = 0;
            }
            Err(_) if !self.created => self.dead = true,
            Err(_) => {
                warn!("full output cut: the disk could not keep up");
                let tail = self.tail.take().map_or(0, |t| t.len() as u64 + t.dropped);
                let held = std::mem::replace(&mut self.held, Zeroizing::new(Vec::new()));
                self.behind = Some(
                    std::mem::take(&mut self.pending)
                        + std::mem::take(&mut self.omitted)
                        + tail
                        + held.len() as u64,
                );
            }
        }
    }

    /// Queues the end. Returns what the history may name, when kept.
    fn finish(mut self, shared: &Shared, exit: Option<i32>, keep: bool) -> Option<FullOutput> {
        if self.dead {
            return None;
        }
        if !keep {
            if !self.created {
                return None;
            }
            self.records.clear();
            let job = self.job(Some(false));
            if let Err(job) = shared.send(job)
                && job.create.is_none()
            {
                shared.set_aside(job);
            }
            return None;
        }
        self.alt_ended(true);
        self.release();
        let mut cut = false;
        let tail = self.tail.take();
        // Past the head but within the cap, nothing went.
        if let Some(dropped) = tail.as_ref().map(|t| t.dropped).filter(|d| *d > 0) {
            self.record(&OutputRecord::Omitted {
                why: Omitted::Cap,
                bytes: dropped,
            });
            self.omitted += dropped;
            cut = true;
        }
        // The size the tail was drawn at, or one there was no room for.
        if let Some(size) = self.late_size {
            self.record(&OutputRecord::Resize(size));
        }
        if let Some(tail) = tail {
            tail.encode(&mut self.records);
            self.pending += tail.len() as u64;
        }
        if let Some(lost) = self.behind {
            self.record(&OutputRecord::Omitted {
                why: Omitted::Behind,
                bytes: lost + self.alt,
            });
            cut = true;
        }
        self.record(&OutputRecord::End {
            at_ms: now_ms(),
            exit,
            cut,
        });
        let job = self.job(Some(true));
        let kept = match shared.send(job) {
            Ok(()) => {
                self.sent += self.pending;
                cut
            }
            Err(job) => {
                if job.create.is_some() {
                    // Nothing of it was ever queued.
                    return None;
                }
                // The output in this job is lost; its end still gets there.
                let lost = self.behind.unwrap_or(0) + self.alt + self.pending + self.omitted;
                let mut records = Zeroizing::new(Vec::with_capacity(2 * RECORD_ROOM));
                encode_record(
                    &OutputRecord::Omitted {
                        why: Omitted::Behind,
                        bytes: lost,
                    },
                    &mut records,
                );
                encode_record(
                    &OutputRecord::End {
                        at_ms: now_ms(),
                        exit,
                        cut: true,
                    },
                    &mut records,
                );
                shared.set_aside(FileJob { records, ..job });
                true
            }
        };
        Some(FullOutput {
            id: self.id,
            bytes: self.sent,
            cut: kept,
        })
    }
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about one pane's scan, each read on its own"
)]
struct ArchiverState {
    scanner: MarkScanner,
    counter: CommandCounter,
    alt: bool,
    /// Known from a resize, or the first watch: a later watch's is older
    /// than what the resizes said.
    size: Option<TerminalSize>,
    /// The key outputs are sealed to while the pane is watched; none, and
    /// commands are only counted.
    public: Option<[u8; 32]>,
    /// Bumped by each watch and stop of the pane.
    ticket: u64,
    capture: Option<Capture>,
    /// Reused for each batch's marks.
    events: Vec<ScanEvent>,
    /// The bytes the last batch ended with that the scanner left
    /// undecided: a mark's are not output, so they wait for the next.
    held: Zeroizing<Vec<u8>>,
    /// What was undecided outgrew [`HELD`] and went as output: until the
    /// scanner decides it, the rest goes too.
    spilled: bool,
    /// The last mark was kept as output, as one inside a command's output
    /// is: its ST, split from it, is output too.
    mark_output: bool,
    /// Keeps nothing more: the session ended, or the counts may have
    /// parted.
    done: bool,
    /// The session ended.
    ended: bool,
}

/// One pane's tap: numbers its commands from its first byte and, while
/// the pane is watched, queues each one's output.
struct Archiver {
    session: SessionId,
    store: Arc<dyn OutputFileStore>,
    shared: Arc<Shared>,
    /// Bytes this session has queued.
    queued: Arc<AtomicUsize>,
    state: Mutex<ArchiverState>,
}

impl Archiver {
    fn new(session: SessionId, store: Arc<dyn OutputFileStore>, shared: Arc<Shared>) -> Self {
        Self {
            session,
            store,
            shared,
            queued: Arc::default(),
            state: Mutex::new(ArchiverState {
                scanner: MarkScanner::new(),
                counter: CommandCounter::new(),
                alt: false,
                size: None,
                public: None,
                ticket: 0,
                capture: None,
                events: Vec::new(),
                held: Zeroizing::new(Vec::new()),
                spilled: false,
                mark_output: false,
                done: false,
                ended: false,
            }),
        }
    }

    fn ended(&self) -> bool {
        lock(&self.state).ended
    }

    /// A watch starts: any watch or stop after it supersedes it.
    fn ticket(&self) -> u64 {
        let mut state = lock(&self.state);
        state.ticket += 1;
        state.ticket
    }

    /// Keeps output sealed to `public` from the next command, unless
    /// another watch or stop came since `ticket`.
    fn keep(&self, ticket: u64, public: [u8; 32], size: TerminalSize) -> Watching {
        let mut state = lock(&self.state);
        if state.done {
            return Watching::Off(NotWatched::Parted);
        }
        if state.ticket != ticket {
            return Watching::Off(NotWatched::Superseded);
        }
        state.public = Some(public);
        state.size.get_or_insert(size);
        Watching::On
    }

    /// Keeps nothing more until watched again; the command running is
    /// deleted, not kept.
    fn stop(&self) {
        let mut state = lock(&self.state);
        state.ticket += 1;
        self.stop_locked(&mut state);
    }

    /// As [`Self::stop`], for the watch that took `ticket`, unless a later
    /// watch or stop came first; whether it stopped.
    fn stop_if(&self, ticket: u64) -> bool {
        let mut state = lock(&self.state);
        if state.ticket != ticket {
            return false;
        }
        self.stop_locked(&mut state);
        true
    }

    fn stop_locked(&self, state: &mut ArchiverState) {
        state.public = None;
        if let Some(open) = state.capture.take() {
            self.close(open, None, false);
        }
    }

    /// The counts may have parted: nothing more is kept for the session.
    fn part(&self) {
        let mut state = lock(&self.state);
        if let Some(open) = state.capture.take() {
            self.close(open, None, false);
        }
        state.public = None;
        state.done = true;
    }

    /// Bytes the view got, to the open command if there is one: on the
    /// alternate screen, counted and left out.
    fn pass(state: &mut ArchiverState, bytes: &[u8]) {
        if let Some(capture) = &mut state.capture {
            if state.alt {
                capture.left_out(bytes.len());
            } else {
                capture.output(bytes);
            }
        }
    }

    fn begin(&self, state: &mut ArchiverState, ordinal: u32) {
        if let Some(open) = state.capture.take() {
            self.close(open, None, true);
        }
        if let Some(public) = state.public {
            let id = self.store.new_id();
            lock(&self.shared.open).insert(id.clone());
            state.capture = Some(Capture::new(
                ordinal,
                id,
                public,
                &self.queued,
                state.size.unwrap_or_default(),
            ));
        }
    }

    /// Queues the end of `capture`; a kept one goes in the session's table
    /// for the view to claim.
    fn close(&self, capture: Capture, exit: Option<i32>, keep: bool) {
        let (ordinal, id, pipe) = (
            capture.ordinal,
            capture.id.clone(),
            Arc::clone(&capture.pipe),
        );
        if let Some(output) = capture.finish(&self.shared, exit, keep) {
            let mut table = lock(&self.shared.table);
            match table.get_mut(&self.session) {
                Some(kept) if !kept.off => {
                    kept.finished.push_back(Finished {
                        ordinal,
                        exit,
                        output,
                        ended: Instant::now(),
                        claimed: false,
                        pipe,
                    });
                    while kept.finished.len() > FINISHED_PER_SESSION {
                        if let Some(old) = kept.finished.pop_front()
                            && !old.claimed
                        {
                            self.shared.doom(old.output.id, Some(old.pipe));
                        }
                    }
                }
                _ => self.shared.doom(output.id, Some(pipe)),
            }
        }
        // In the table or doomed now: a prune or sweep spares it as such.
        lock(&self.shared.open).remove(&id);
        self.shared.nudge();
    }

    /// Marks could not be read: the view's count may differ from here on,
    /// so nothing more is kept for this pane.
    fn lose(&self, state: &mut ArchiverState) {
        warn!("an unreadable shell mark; keeping no more full output for this pane");
        if let Some(open) = state.capture.take() {
            self.close(open, None, false);
        }
        state.public = None;
        state.done = true;
        let mut table = lock(&self.shared.table);
        if let Some(kept) = table.get_mut(&self.session) {
            kept.off = true;
            self.shared.doom_unclaimed(kept);
        }
    }
}

impl OutputTap for Archiver {
    /// One pass over `bytes` for the marks, one copy of a command's
    /// output. O(bytes.len()); never waits on the writer. Bytes that may
    /// begin a mark wait for the batch that decides them, so a mark split
    /// between batches is never kept as output.
    #[expect(clippy::too_many_lines, reason = "one pass over a batch, in order")]
    fn output(&self, bytes: &[u8]) {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        if state.done {
            return;
        }
        let mut events = std::mem::take(&mut state.events);
        events.clear();
        let carry = state.scanner.scan(bytes, &mut events);
        // What the last batch held back: output, part of this batch's
        // first event, or the ST of the mark the last batch ended with.
        let carried = std::mem::replace(&mut state.held, Zeroizing::new(Vec::new()));
        let mut at = 0;
        match carry {
            Carry::Output => Self::pass(state, &carried),
            Carry::St { end } => {
                if state.mark_output {
                    Self::pass(state, &carried);
                    Self::pass(state, &bytes[..end]);
                }
                at = end;
            }
            Carry::Nothing | Carry::Event | Carry::Pending => {}
        }
        if carry != Carry::Pending {
            state.spilled = false;
        }
        let mut first = carry == Carry::Event;
        for event in &events {
            // Only the first event can be what was held back.
            let mine = std::mem::take(&mut first);
            match *event {
                ScanEvent::Mark { mark, start, end } => {
                    let start = start.max(at);
                    Self::pass(state, &bytes[at..start]);
                    let was = state.capture.is_some();
                    state.mark_output = false;
                    match state.counter.on_mark(mark) {
                        Some(Segment::Begin { ordinal }) => self.begin(state, ordinal),
                        Some(Segment::End { exit, .. }) => {
                            if let Some(open) = state.capture.take() {
                                self.close(open, exit, true);
                            }
                        }
                        Some(Segment::Lost) => {
                            self.lose(state);
                            break;
                        }
                        // A mark inside a command's output is output.
                        None if was => {
                            if mine {
                                Self::pass(state, &carried);
                            }
                            Self::pass(state, &bytes[start..end]);
                            state.mark_output = true;
                        }
                        None => {}
                    }
                    at = end;
                }
                ScanEvent::AltScreen { on, start, end } => {
                    let start = start.max(at);
                    if on && !state.alt {
                        Self::pass(state, &bytes[at..start]);
                        state.alt = true;
                        if mine {
                            Self::pass(state, &carried);
                        }
                        Self::pass(state, &bytes[start..end]);
                    } else {
                        if mine {
                            Self::pass(state, &carried);
                        }
                        Self::pass(state, &bytes[at..end]);
                        state.alt = on;
                    }
                    at = end;
                }
            }
        }
        if !state.done {
            let until = match state.scanner.undecided() {
                Some(from) if !state.spilled => from.max(at),
                _ => bytes.len(),
            };
            Self::pass(state, &bytes[at..until]);
            let rest = &bytes[until..];
            // Undecided as a whole, this batch goes on what was held.
            let mut held = if carry == Carry::Pending {
                carried
            } else {
                Zeroizing::new(Vec::new())
            };
            if held.len() + rest.len() > HELD {
                // Too long for a mark's: output, as the view shows it.
                Self::pass(state, &held);
                Self::pass(state, rest);
                state.spilled = true;
            } else {
                reserve(&mut held, rest.len());
                held.extend_from_slice(rest);
                state.held = held;
            }
            if let Some(capture) = &mut state.capture {
                capture.flush(&self.shared);
            }
        }
        // A batch of nothing but sequences does not keep its size.
        if events.capacity() > 256 {
            events = Vec::new();
        }
        state.events = events;
    }

    fn resize(&self, size: TerminalSize) {
        let mut state = lock(&self.state);
        // A size the pane already had is no change to record.
        if state.size == Some(size) {
            return;
        }
        state.size = Some(size);
        if let Some(capture) = &mut state.capture {
            capture.resize(size);
        }
    }

    /// The session ended: a command still running is kept as far as it
    /// got, with no status, and what was held back as a possible mark is
    /// output after all.
    fn end(&self) {
        let mut guard = lock(&self.state);
        let state = &mut *guard;
        if !state.done {
            let held = std::mem::replace(&mut state.held, Zeroizing::new(Vec::new()));
            Self::pass(state, &held);
        }
        if let Some(open) = state.capture.take() {
            self.close(open, None, true);
        }
        state.done = true;
        state.ended = true;
        drop(guard);
        if let Some(kept) = lock(&self.shared.table).get_mut(&self.session) {
            kept.ended = Some(Instant::now());
        }
        self.shared.nudge();
    }
}

/// A file the writer has open.
struct Writing {
    /// `None` once making or writing it failed: what is there reads as cut
    /// short.
    sink: Option<Box<dyn crate::ports::OutputFileSink>>,
    dirty: bool,
}

/// The one thread that writes every pane's outputs.
struct Writer {
    store: Arc<dyn OutputFileStore>,
    files: HashMap<OutputId, Writing>,
    /// Files made since the last prune.
    made: u32,
    /// Bytes written since the last prune.
    written: u64,
}

impl Writer {
    fn run(mut self, jobs: &Receiver<Job>, shared: &Weak<Shared>, timing: Timing) {
        let mut ticked = Instant::now();
        let mut pruned = Instant::now();
        if let Some(shared) = shared.upgrade() {
            shared.prune_soon(&self.store);
        }
        loop {
            // No strong reference is held while waiting, so the queue
            // closes when the last one goes.
            let quiet = match shared.upgrade() {
                Some(shared) => self.files.is_empty() && shared.quiet(),
                None => break,
            };
            // Quiet, it still wakes for the age limit.
            let job = jobs.recv_timeout(if quiet {
                timing.prune_every
            } else {
                timing.flush_every
            });
            let Some(strong) = shared.upgrade() else {
                break;
            };
            let wrote = match job {
                Ok(Job::File(job)) => {
                    self.take(job, &strong);
                    true
                }
                Ok(Job::Clear(reply)) => {
                    let _ = reply.send(self.clear(&strong));
                    false
                }
                Ok(Job::Barrier(reply)) => {
                    self.take_late(&strong);
                    let _ = reply.send(());
                    false
                }
                Ok(Job::Nudge) | Err(RecvTimeoutError::Timeout) => false,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            self.take_late(&strong);
            self.delete_doomed(&strong);
            if ticked.elapsed() >= timing.flush_every {
                ticked = Instant::now();
                self.flush();
                expire(&strong, timing);
            }
            // By files made, by bytes written and by time: retention holds
            // whatever the commands are like.
            let cap = lock(&strong.retention).map_or(u64::MAX, |r| r.max_bytes);
            let grown =
                wrote && (self.made >= PRUNE_EVERY || self.written >= (cap / 8).max(PRUNE_BYTES));
            if grown || pruned.elapsed() >= timing.prune_every {
                self.made = 0;
                self.written = 0;
                pruned = Instant::now();
                strong.prune_soon(&self.store);
            }
        }
        for (_, writing) in self.files.drain() {
            if let Some(sink) = writing.sink
                && let Err(error) = sink.finish()
            {
                warn!(%error, "could not finish a full output");
            }
        }
    }

    fn take(&mut self, job: FileJob, shared: &Shared) {
        shared.taken(&job);
        let FileJob {
            id,
            create,
            records,
            end,
            pipe,
            ..
        } = job;
        if let Some(public) = create {
            let sink = match self.store.create(&id, &public) {
                Ok(sink) => Some(sink),
                Err(error) => {
                    warn!(%error, "could not keep a full output");
                    pipe.failed.store(true, Ordering::Release);
                    None
                }
            };
            self.files
                .insert(id.clone(), Writing { sink, dirty: false });
            self.made += 1;
        }
        let Some(writing) = self.files.get_mut(&id) else {
            return;
        };
        if !records.is_empty()
            && let Some(sink) = writing.sink.as_mut()
        {
            match sink.write(&records) {
                Ok(()) => {
                    writing.dirty = true;
                    self.written += records.len() as u64;
                }
                Err(error) => {
                    warn!(%error, "full output cut: could not write it");
                    writing.sink = None;
                }
            }
        }
        let Some(keep) = end else {
            return;
        };
        if let Some(writing) = self.files.remove(&id) {
            match writing.sink {
                Some(sink) if keep => {
                    if let Err(error) = sink.finish() {
                        warn!(%error, "could not finish a full output");
                    }
                }
                _ if keep => {}
                sink => {
                    drop(sink);
                    if let Err(error) = self.store.delete(std::slice::from_ref(&id)) {
                        warn!(%error, "could not delete a full output");
                    }
                }
            }
        }
    }

    /// Last jobs set aside, once their file's earlier jobs are written.
    fn take_late(&mut self, shared: &Shared) {
        let ready: Vec<FileJob> = {
            let mut late = lock(&shared.late);
            let (ready, waiting) = late
                .drain(..)
                .partition(|job| job.pipe.jobs.load(Ordering::Acquire) == 0);
            *late = waiting;
            ready
        };
        for job in ready {
            self.take(job, shared);
        }
    }

    /// Deletes doomed files nothing is queued for or written to, and says
    /// how many went. Those are a table's worth at most, or what a clear
    /// doomed: other bulk deletes happen off the writer.
    fn delete_doomed(&self, shared: &Shared) -> usize {
        let mut doomed = std::mem::take(&mut *lock(&shared.doomed));
        if doomed.is_empty() {
            return 0;
        }
        let late: HashSet<OutputId> = lock(&shared.late).iter().map(|j| j.id.clone()).collect();
        let (ready, waiting): (Vec<_>, Vec<_>) = doomed.drain(..).partition(|(id, pipe)| {
            !self.files.contains_key(id)
                && !late.contains(id)
                && pipe
                    .as_ref()
                    .is_none_or(|p| p.jobs.load(Ordering::Acquire) == 0)
        });
        lock(&shared.doomed).extend(waiting);
        let ids: Vec<OutputId> = ready.into_iter().map(|(id, _)| id).collect();
        self.store.delete(&ids).unwrap_or_else(|error| {
            warn!(%error, "could not delete full outputs");
            0
        })
    }

    /// Deletes every output but those of commands still running. Runs in
    /// the queue's order, so whatever was queued for an ended command
    /// before the clear is written first; one whose last job is still
    /// coming goes once that is written, as a doomed one does.
    fn clear(&mut self, shared: &Shared) -> Result<usize, String> {
        self.take_late(shared);
        {
            // Ended commands are no longer claimable: the history forgot
            // them all.
            let mut table = lock(&shared.table);
            for kept in table.values_mut() {
                for finished in kept.finished.drain(..) {
                    shared.doom(finished.output.id, Some(finished.pipe));
                }
            }
        }
        let mut removed = self.delete_doomed(shared);
        let mut in_use: HashSet<OutputId> = lock(&shared.open).clone();
        in_use.extend(self.files.keys().cloned());
        in_use.extend(lock(&shared.late).iter().map(|job| job.id.clone()));
        in_use.extend(lock(&shared.doomed).iter().map(|(id, _)| id.clone()));
        let ids: Vec<OutputId> = self
            .store
            .list()?
            .into_iter()
            .map(|f| f.id)
            .filter(|id| !in_use.contains(id))
            .collect();
        removed += self.store.delete(&ids)?;
        Ok(removed)
    }

    fn flush(&mut self) {
        for writing in self.files.values_mut() {
            if writing.dirty
                && let Some(sink) = writing.sink.as_mut()
            {
                if let Err(error) = sink.flush() {
                    warn!(%error, "full output cut: could not write it");
                    writing.sink = None;
                }
                writing.dirty = false;
            }
        }
    }
}

/// Dooms outputs not claimed in time, and the tables of sessions ended a
/// while ago. O(table).
fn expire(shared: &Shared, timing: Timing) {
    let mut table = lock(&shared.table);
    table.retain(|_, kept| {
        if kept
            .ended
            .is_some_and(|ended| ended.elapsed() >= timing.table_after_end)
        {
            shared.doom_unclaimed(kept);
            return false;
        }
        let mut at = 0;
        while at < kept.finished.len() {
            let finished = &kept.finished[at];
            if !finished.claimed && finished.ended.elapsed() >= timing.claim_window {
                if let Some(finished) = kept.finished.remove(at) {
                    shared.doom(finished.output.id, Some(finished.pipe));
                }
            } else {
                at += 1;
            }
        }
        true
    });
}

#[cfg(test)]
mod tests;
