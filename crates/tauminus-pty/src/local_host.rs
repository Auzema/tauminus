// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! This computer as a host: run an argv and look at folders, with no shell
//! and no PTY. A saved host is not reachable from here; its adapter runs the
//! same ports over an SSH exec channel.

use std::path::{Component, Path, PathBuf};
#[cfg(unix)]
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

#[cfg(windows)]
use process_job::Child;
use tauminus_app::ports::{
    BoundHostExec, BoxFuture, DirIdentity, ExecError, ExecOutput, ExecRequest, FolderProblem,
    FolderScan, GitIndexTransaction, GitReadSnapshot, HostExec, HostFolders,
    MAX_GIT_INDEX_SNAPSHOT_BYTES, MAX_PINNED_FILE_BYTES, MAX_SCAN, OutputLimit, PathPin,
    PinnedFile, SubFolder, exec_cancelled, sha256_hex,
};
mod streaming;
use tauminus_app::ports::{Dispatch, Run, StopSignal};
use tauminus_domain::{HostPath, HostRef, OsFamily};
#[cfg(windows)]
use tokio::fs::File as ChildStderr;
#[cfg(windows)]
use tokio::fs::File as ChildStdin;
#[cfg(windows)]
use tokio::fs::File as ChildStdout;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(any(unix, test))]
use tokio::process::Command;
#[cfg(unix)]
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};
use tokio::sync::{Semaphore, watch};

/// Calls running at once. A call past it waits, inside its own deadline.
const CONCURRENT: usize = 4;
/// How long a folder probe may take. A stuck mount keeps its blocking
/// thread until the system gives up, but the caller is told after this.
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long one folder listing may take: up to [`MAX_SCAN`] entries.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// After the command exits, how long its output may still be read: a
/// grandchild that keeps the pipe open must not hold the call.
const DRAIN: Duration = Duration::from_millis(200);

/// The machine the app runs on.
#[derive(Debug, Clone)]
pub struct LocalHost {
    slots: Arc<Semaphore>,
    // Setup waits for project ownership immediately before spawn. Its slot must never
    // be one of the slots needed by Git inspections already holding that ownership.
    setup_slot: Arc<Semaphore>,
    stop_grace: Duration,
}

impl Default for LocalHost {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalHost {
    #[must_use]
    pub fn new() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(CONCURRENT)),
            setup_slot: Arc::new(Semaphore::new(1)),
            stop_grace: Duration::from_secs(30),
        }
    }
    /// With another bound for a stopped program to end, for tests.
    #[must_use]
    pub fn with_stop_grace(mut self, grace: Duration) -> Self {
        self.stop_grace = grace;
        self
    }
}

const REMOTE: &str = "saved hosts are not reachable by this adapter";

impl HostExec for LocalHost {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        if *host == HostRef::Local {
            local_run(&self.slots, request, None, None, None)
        } else {
            Box::pin(async { Err(ExecError::Unreachable(REMOTE.to_owned())) })
        }
    }

    fn run_stoppable<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
        sink: tauminus_app::ports::ExecSink<'a>,
        stop: StopSignal,
        escalate: bool,
        dispatch: Dispatch,
    ) -> BoxFuture<'a, Result<Run, ExecError>> {
        let ending = streaming::Ending {
            grace: self.stop_grace,
            escalate,
        };
        Box::pin(async move {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(streaming::STREAM_CHUNKS);
            let mut call = Box::pin(self.run_with(
                host,
                request,
                Some(tx),
                Some((stop, ending)),
                Some(dispatch),
            ));
            let ended = loop {
                tokio::select! {
                    chunk = rx.recv() => {
                        if let Some(chunk) = chunk {
                            sink(&chunk);
                        }
                    }
                    ended = &mut call => break ended,
                }
            };
            while let Ok(chunk) = rx.try_recv() {
                sink(&chunk);
            }
            Ok(match ended? {
                streaming::Ended::Done(output) => Run::Finished(output),
                streaming::Ended::Stopped(confirmed) => Run::Stopped { confirmed },
                streaming::Ended::NotSent => Run::NotSent,
            })
        })
    }

    fn run_streaming<'a>(
        &'a self,
        host: &'a HostRef,
        request: ExecRequest,
        sink: tauminus_app::ports::ExecSink<'a>,
    ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(streaming::STREAM_CHUNKS);
            let mut call = Box::pin(self.run_with(host, request, Some(tx), None, None));
            let result = loop {
                tokio::select! {
                    chunk = rx.recv() => {
                        if let Some(chunk) = chunk {
                            sink(&chunk);
                        }
                    }
                    result = &mut call => break result,
                }
            };
            let result = result.and_then(|ended| match ended {
                streaming::Ended::Done(output) => Ok(output),
                streaming::Ended::Stopped(_) | streaming::Ended::NotSent => {
                    Err(ExecError::Spawn("stopped".to_owned()))
                }
            });
            // The call ended after queueing every chunk it read.
            while let Ok(chunk) = rx.try_recv() {
                sink(&chunk);
            }
            result
        })
    }

    fn bind<'a>(
        &'a self,
        host: &'a HostRef,
        _live_only: bool,
    ) -> BoxFuture<'a, Result<Arc<dyn BoundHostExec>, ExecError>> {
        Box::pin(async move {
            if *host != HostRef::Local {
                return Err(ExecError::Unreachable(REMOTE.to_owned()));
            }
            let bound: Arc<dyn BoundHostExec> = Arc::new(LocalBoundExec {
                slots: Arc::clone(&self.slots),
                setup_slot: Arc::clone(&self.setup_slot),
            });
            Ok(bound)
        })
    }

    fn is_live<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<bool, ExecError>> {
        Box::pin(async move { Ok(*host == HostRef::Local) })
    }
}

struct LocalBoundExec {
    slots: Arc<Semaphore>,
    setup_slot: Arc<Semaphore>,
}

impl BoundHostExec for LocalBoundExec {
    fn run_worktree_setup_guarded(
        &self,
        request: ExecRequest,
        directory: String,
        identity: DirIdentity,
        dispatch: tauminus_app::ports::LocalSetupDispatch,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        local_run_at(
            &self.setup_slot,
            request,
            None,
            Some((directory, identity, dispatch)),
            None,
            None,
        )
    }

    fn default_git_ignore(&self) -> BoxFuture<'_, Result<Option<String>, ExecError>> {
        Box::pin(async {
            let xdg = std::env::var_os("XDG_CONFIG_HOME").filter(|dir| !dir.is_empty());
            let path = xdg.map_or_else(
                || {
                    git_home().map(|mut home| {
                        home.push("/.config/git/ignore");
                        PathBuf::from(home)
                    })
                },
                |xdg| Some(PathBuf::from(xdg).join("git/ignore")),
            );
            path.map(|path| {
                path.into_os_string()
                    .into_string()
                    .map_err(|_| ExecError::ScopeChanged("Git ignore path is not UTF-8".into()))
            })
            .transpose()
        })
    }

    fn dir_identity<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<DirIdentity>, ExecError>> {
        Box::pin(async move { directory_pin(Path::new(path)).map(Some) })
    }

    fn fingerprint_git_index<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<tauminus_app::ports::GitIndexFingerprint, ExecError>> {
        let path = PathBuf::from(path);
        Box::pin(async move {
            tokio::task::spawn_blocking(move || fingerprint_git_index(&path))
                .await
                .map_err(|e| ExecError::ScopeChanged(e.to_string()))?
        })
    }

    fn inspect_file<'a>(
        &'a self,
        path: &'a str,
    ) -> BoxFuture<'a, Result<Option<PinnedFile>, ExecError>> {
        Box::pin(async move {
            let path = path.to_owned();
            tokio::task::spawn_blocking(move || inspect_file(&path))
                .await
                .map_err(|error| ExecError::ScopeChanged(error.to_string()))?
        })
    }

    fn path_absent<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<bool, ExecError>> {
        Box::pin(async move {
            Ok(std::fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound))
        })
    }

    fn run_cancellable(
        &self,
        request: ExecRequest,
        cancel: Option<watch::Receiver<bool>>,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        local_run(&self.slots, request, cancel, None, None)
    }

    fn run_orchestrated(
        &self,
        request: ExecRequest,
        permit: tauminus_app::agents::OrchestrationPermit,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        local_run(&self.slots, request, None, None, Some(permit))
    }

    fn run_git_branch_merge(
        &self,
        request: ExecRequest,
        common: String,
        destination: String,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        git_reservation::merge(Arc::clone(&self.slots), request, common, destination)
    }

    fn run_git_transport(
        &self,
        mut request: ExecRequest,
        common: String,
        sha256: bool,
        dispatch: Option<tauminus_app::ports::LocalSetupDispatch>,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        Box::pin(async move {
            let isolated = GitSnapshotDir::transport(Path::new(&common), sha256)?;
            let path = isolated
                .path()
                .to_str()
                .ok_or_else(|| ExecError::Spawn("Invalid temporary Git directory".into()))?;
            request.argv.splice(
                1..1,
                [
                    "--git-dir".to_owned(),
                    path.to_owned(),
                    "-C".to_owned(),
                    path.to_owned(),
                ],
            );
            if let Some(dispatch) = dispatch {
                let dir = (path.to_owned(), directory_pin(isolated.path())?, dispatch);
                local_run_at(&self.slots, request, None, Some(dir), None, None).await
            } else {
                local_run(&self.slots, request, None, None, None).await
            }
        })
    }

    fn run_worktree_move(
        &self,
        request: ExecRequest,
        git_dir: String,
    ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
        local_run(&self.slots, request, None, Some(git_dir), None)
    }
}

#[cfg(windows)]
fn git_home() -> Option<std::ffi::OsString> {
    std::env::var_os("HOME").or_else(|| {
        std::env::var_os("HOMEDRIVE")
            .zip(std::env::var_os("HOMEPATH"))
            .and_then(|(mut drive, path)| {
                drive.push(path);
                Path::new(&drive).is_dir().then_some(drive)
            })
            .or_else(|| std::env::var_os("USERPROFILE"))
    })
}

#[cfg(unix)]
fn git_home() -> Option<std::ffi::OsString> {
    std::env::var_os("HOME")
}

fn directory_pin(path: &Path) -> Result<DirIdentity, ExecError> {
    dir_identity_sync(path)
        .map_err(|_| ExecError::ScopeChanged("repository directory is inaccessible".into()))
}

#[cfg(unix)]
fn dir_identity_sync(path: &Path) -> std::io::Result<DirIdentity> {
    use std::os::unix::fs::MetadataExt as _;
    let meta = std::fs::metadata(path)?;
    if !meta.is_dir() {
        return Err(std::io::Error::other("expected a directory"));
    }
    Ok(DirIdentity {
        device: meta.dev(),
        inode: meta.ino(),
    })
}

#[cfg(windows)]
fn dir_identity_sync(path: &Path) -> std::io::Result<DirIdentity> {
    process_job::directory_identity(path)
}

/// Open one regular file without following its final component, and identify the opened file.
#[cfg(unix)]
pub fn open_pinned_file(path: &Path) -> std::io::Result<(std::fs::File, DirIdentity)> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(std::io::Error::other("expected a regular file"));
    }
    Ok((
        file,
        DirIdentity {
            device: metadata.dev(),
            inode: metadata.ino(),
        },
    ))
}

/// Open one regular file without following its final component, and identify the opened file.
#[cfg(windows)]
pub fn open_pinned_file(path: &Path) -> std::io::Result<(std::fs::File, DirIdentity)> {
    process_job::open_pinned_file(path, false)
}

/// Open a regular transfer file without following the final component.
pub fn open_regular_transfer_file(path: &Path) -> std::io::Result<std::fs::File> {
    open_pinned_file(path).map(|(file, _)| file)
}

/// Open a regular transfer part or receipt for update without following its
/// final name. A second hard link would grant writes to another pathname.
pub fn open_single_link_file_for_update(path: &Path) -> std::io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK | nix::libc::O_NOCTTY)
            .open(path)?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 {
            return Err(std::io::Error::other(
                "Expected a single-link regular transfer file",
            ));
        }
        Ok(file)
    }
    #[cfg(windows)]
    {
        process_job::open_pinned_file(path, true).map(|(file, _)| file)
    }
}

fn inspect_file(path: &str) -> Result<Option<PinnedFile>, ExecError> {
    use std::io::Read as _;
    let invalid = || ExecError::ScopeChanged("repository file is inaccessible or unsafe".into());
    let (file, id) = match open_pinned_file(Path::new(path)) {
        Ok(open) => open,
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            return Ok(None);
        }
        Err(_) => return Err(invalid()),
    };
    let metadata = file.metadata().map_err(|_| invalid())?;
    let generation = metadata.created().or_else(|_| metadata.modified()).ok();
    let mut bytes = Vec::new();
    file.take(MAX_PINNED_FILE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| invalid())?;
    if bytes.len() > MAX_PINNED_FILE_BYTES {
        return Err(invalid());
    }
    Ok(Some(PinnedFile {
        id,
        generation,
        bytes,
    }))
}

fn fingerprint_git_index(
    path: &Path,
) -> Result<tauminus_app::ports::GitIndexFingerprint, ExecError> {
    use sha2::{Digest as _, Sha256};
    use std::io::Read as _;
    let changed = || {
        ExecError::ScopeChanged("The Git index changed or exceeds the index snapshot limit.".into())
    };
    let (file, id) = open_pinned_file(path).map_err(|_| changed())?;
    let meta = file.metadata().map_err(|_| changed())?;
    if meta.len() > MAX_GIT_INDEX_SNAPSHOT_BYTES {
        return Err(changed());
    }
    let mut input = (&file).take(meta.len() + 1);
    let mut hash = Sha256::new();
    let mut buffer = [0; 16384];
    let mut size = 0;
    loop {
        let n = input.read(&mut buffer).map_err(|_| changed())?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
        size += n as u64;
    }
    let current = file.metadata().map_err(|_| changed())?;
    if size != meta.len()
        || current.len() != size
        || current.modified().map_err(|_| changed())? != meta.modified().map_err(|_| changed())?
        || open_pinned_file(path).map_err(|_| changed())?.1 != id
    {
        return Err(changed());
    }
    Ok(tauminus_app::ports::GitIndexFingerprint {
        id,
        sha256: hash
            .finalize()
            .iter()
            .fold(String::with_capacity(64), |mut out, byte| {
                use std::fmt::Write as _;
                write!(out, "{byte:02x}").expect("writing a String");
                out
            }),
    })
}

fn verify_pins(pins: &[PathPin]) -> Result<(), ExecError> {
    for pin in pins {
        let matched = match pin {
            PathPin::RemoteGitConfig { .. } => false,
            PathPin::Dir { path, id } => {
                dir_identity_sync(Path::new(path)).is_ok_and(|actual| actual == *id)
            }
            PathPin::Absent { path } => std::fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound),
            PathPin::FileSnapshot { path, id, sha256 } => inspect_file(path).is_ok_and(|file| {
                file.is_some_and(|file| file.id == *id && sha256_hex(&file.bytes) == *sha256)
            }),
        };
        if !matched {
            return Err(ExecError::ScopeChanged(
                "repository directory or attribute policy changed during operation".into(),
            ));
        }
    }
    Ok(())
}

fn forward_path(request: &mut ExecRequest) {
    if request.forward_path {
        let path = std::env::var_os("PATH").unwrap_or_default();
        for word in request.argv.iter_mut().skip(1) {
            if word == tauminus_app::ports::FORWARD_PATH_WORD {
                *word = tauminus_app::ports::forwarded_path_word(&path);
            }
        }
    }
}

fn local_run(
    slots: &Arc<Semaphore>,
    request: ExecRequest,
    cancel: Option<watch::Receiver<bool>>,
    move_git_dir: Option<String>,
    permit: Option<tauminus_app::agents::OrchestrationPermit>,
) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
    local_run_at(slots, request, cancel, None, move_git_dir, permit)
}

fn local_run_at(
    slots: &Arc<Semaphore>,
    request: ExecRequest,
    cancel: Option<watch::Receiver<bool>>,
    directory: Option<(String, DirIdentity, tauminus_app::ports::LocalSetupDispatch)>,
    move_git_dir: Option<String>,
    permit: Option<tauminus_app::agents::OrchestrationPermit>,
) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
    Box::pin(async move {
        let deadline = tokio::time::Instant::now() + request.timeout;
        let mut cancelled = Box::pin(exec_cancelled(cancel));
        let slot = tokio::select! {
            biased;
            () = &mut cancelled => return Err(ExecError::Cancelled),
            slot = tokio::time::timeout_at(deadline, Arc::clone(slots).acquire_owned()) =>
                slot.map_err(|_| ExecError::TimedOut)?
                    .map_err(|e| ExecError::Spawn(e.to_string()))?,
        };
        // A detached owner still reaps the child if the caller drops its future.
        let (_alive, gone) = watch::channel(false);
        tokio::spawn(async move {
            let _slot = slot;
            let cancellation = async {
                tokio::select! {
                    () = exec_cancelled(Some(gone)) => (),
                    () = cancelled => (),
                }
            };
            // The owner that reaps Git also owns its locks if the caller goes away.
            let _move_locks = move_git_dir
                .map(|dir| {
                    verify_pins(&request.dispatch_pins)?;
                    let lock_error = |error| {
                        ExecError::ScopeChanged(format!("could not lock the checkout: {error}"))
                    };
                    let mut locks =
                        crate::local_fs::GitLocks::open(Path::new(&dir)).map_err(lock_error)?;
                    locks.lock(Path::new("index.lock")).map_err(lock_error)?;
                    locks.lock(Path::new("HEAD.lock")).map_err(lock_error)?;
                    Ok::<_, ExecError>(locks)
                })
                .transpose()?;
            tokio::pin!(cancellation);
            let directory = if let Some((path, identity, dispatch)) = directory {
                let guard = tokio::select! {
                    biased;
                    () = &mut cancellation => return Err(ExecError::Cancelled),
                    result = tokio::time::timeout_at(deadline, dispatch()) => result.map_err(|_| ExecError::TimedOut)??,
                };
                Some((path, identity, guard))
            } else {
                None
            };
            if let Some((path, identity, guard)) = directory {
                run_process_at(request, deadline, cancellation, None, Some((&path, identity, guard)), permit.as_ref()).await
            } else {
                Box::pin(run_local(request, deadline, cancellation, permit.as_ref())).await
            }
        })
        .await
        .map_err(|e| ExecError::Spawn(e.to_string()))?
    })
}

/// Runs with separate pipes and reaps the process before returning on cancellation.
async fn run_local(
    mut request: ExecRequest,
    deadline: tokio::time::Instant,
    cancellation: impl Future<Output = ()>,
    permit: Option<&tauminus_app::agents::OrchestrationPermit>,
) -> Result<ExecOutput, ExecError> {
    forward_path(&mut request);
    tokio::pin!(cancellation);
    tokio::select! {
        biased;
        () = &mut cancellation => return Err(ExecError::Cancelled),
        () = std::future::ready(()) => (),
    }
    let transaction = prepare_index_transaction(&mut request)?;
    let selection = request
        .git_index_transaction
        .as_mut()
        .and_then(|tx| tx.selection.take());
    if let Some(selection) = &selection {
        let output = transaction_tree(&request, deadline, cancellation.as_mut(), permit).await?;
        if output.code != Some(0) || output.post_pin_error.is_some() {
            return Ok(output);
        }
        if output.stdout.trim_ascii() != selection.before.as_bytes() {
            return Ok(stale_index(output));
        }
    }
    if transaction.is_some()
        && let Some(removed) = request.mixed_index_removal_bytes()
    {
        let mut removals = request.stdin.take().expect("mixed index input");
        let restorations = removals.split_off(removed);
        let mut first = request.clone();
        first.stdin = Some(removals);
        let output =
            run_local_process(first, deadline, cancellation.as_mut(), None, permit).await?;
        if output.code != Some(0) || output.post_pin_error.is_some() {
            return Ok(output);
        }
        request.stdin = Some(restorations);
    }
    if let Some(metadata) = &request.git_index_transaction
        && let Some(failed) =
            guard_index_restores(&request, metadata, deadline, cancellation.as_mut()).await?
    {
        return Ok(failed);
    }
    let snapshot = prepare_git_snapshot(&mut request, deadline, cancellation.as_mut()).await?;
    if let Some(selection) = selection {
        let transaction = transaction.as_ref().expect("review uses private Git index");
        let output = run_local_process(
            request.clone(),
            deadline,
            cancellation.as_mut(),
            None,
            permit,
        )
        .await?;
        if output.code != Some(0) || output.post_pin_error.is_some() {
            return Ok(output);
        }
        if !selection.stage_paths.is_empty() {
            let mut stage = request.clone();
            let command = selection_prefix_len(&stage)?;
            stage.argv.truncate(command);
            stage
                .argv
                .extend(["update-index", "--add"].map(str::to_owned));
            if selection.stage_removals {
                stage.argv.push("--remove".into());
            }
            stage.argv.extend(["-z", "--stdin"].map(str::to_owned));
            stage.stdin = Some(selection.stage_paths);
            let output =
                run_local_process(stage, deadline, cancellation.as_mut(), None, permit).await?;
            if output.code != Some(0) || output.post_pin_error.is_some() {
                return Ok(output);
            }
        }
        let output = transaction_tree(&request, deadline, cancellation.as_mut(), permit).await?;
        if output.code == Some(0)
            && output.post_pin_error.is_none()
            && let Some(expected) = selection.after
        {
            if output.stdout.trim_ascii() != expected.as_bytes() {
                return Ok(stale_index(output));
            }
            transaction.publish(&request.pins, &request.dispatch_pins)?;
        }
        return Ok(output);
    }
    let output = run_local_process(
        request,
        deadline,
        cancellation,
        transaction.as_ref(),
        permit,
    )
    .await;
    drop(snapshot);
    output
}

fn prepare_index_transaction(
    request: &mut ExecRequest,
) -> Result<Option<IndexTransaction>, ExecError> {
    let Some(metadata) = &request.git_index_transaction else {
        return Ok(None);
    };
    let transaction = IndexTransaction::begin(metadata, &request.pins, &request.dispatch_pins)?;
    let index = transaction.temporary_index();
    let index = index
        .to_str()
        .ok_or_else(|| ExecError::Spawn("invalid temporary Git index path".into()))?;
    request
        .env
        .push(("GIT_INDEX_FILE".into(), index.to_owned()));
    Ok(Some(transaction))
}

async fn prepare_git_snapshot(
    request: &mut ExecRequest,
    deadline: tokio::time::Instant,
    cancellation: impl Future<Output = ()>,
) -> Result<Option<GitSnapshotDir>, ExecError> {
    if request.git_snapshot.is_some() {
        verify_pins(&request.pins)?;
    }
    let snapshot = request
        .git_snapshot
        .as_ref()
        .map(|policy| GitSnapshotDir::prepare(policy, &mut request.argv))
        .transpose()?;
    if let Some(snapshot) = &snapshot
        && request
            .git_snapshot
            .as_ref()
            .is_some_and(|policy| policy.blob_comparison.is_some() || policy.untracked_comparison)
    {
        let untracked = request
            .git_snapshot
            .as_ref()
            .is_some_and(|s| s.untracked_comparison);
        let setup = if untracked {
            snapshot.untracked_index_request(request)?
        } else {
            snapshot.comparison_index_request(request)?
        };
        let output = Box::pin(run_local_process(setup, deadline, cancellation, None, None)).await?;
        if let Some(error) = output.post_pin_error {
            return Err(error);
        }
        if output.code != Some(0) {
            return Err(ExecError::Spawn(format!(
                "could not prepare private Git comparison index: {}",
                String::from_utf8_lossy(&output.stderr),
            )));
        }
        if !untracked {
            git_snapshot::verify_comparison_file(request)?;
        }
    }
    Ok(snapshot)
}

fn selection_prefix_len(request: &ExecRequest) -> Result<usize, ExecError> {
    tauminus_app::ports::GitIndexSelection::git_prefix_len(&request.argv)
        .ok_or_else(|| ExecError::Spawn("invalid Git selection command".into()))
}

async fn transaction_tree(
    request: &ExecRequest,
    deadline: tokio::time::Instant,
    cancellation: impl Future<Output = ()>,
    permit: Option<&tauminus_app::agents::OrchestrationPermit>,
) -> Result<ExecOutput, ExecError> {
    let mut cmd = request.clone();
    cmd.argv.truncate(selection_prefix_len(request)?);
    cmd.argv.push("write-tree".into());
    cmd.stdin = None;
    Box::pin(run_local_process(cmd, deadline, cancellation, None, permit)).await
}

fn stale_index(mut output: ExecOutput) -> ExecOutput {
    output.code = Some(123);
    output
}

/// Git's --index-info allows a restored file to displace unselected index entries.
/// Try restorations on the locked private index first, with replacement disabled.
async fn guard_index_restores(
    request: &ExecRequest,
    metadata: &GitIndexTransaction,
    deadline: tokio::time::Instant,
    cancellation: impl Future<Output = ()>,
) -> Result<Option<ExecOutput>, ExecError> {
    tokio::pin!(cancellation);
    let mut records = request
        .stdin
        .as_deref()
        .unwrap_or_default()
        .split(|b| *b == 0)
        .peekable();
    while records.peek().is_some() {
        let mut args = vec![
            "git".into(),
            "--git-dir".into(),
            metadata.git_dir.clone(),
            "-c".into(),
            "core.fsmonitor=false".into(),
            "-c".into(),
            "core.splitIndex=false".into(),
            "-c".into(),
            if cfg!(windows) {
                "core.hooksPath=NUL".into()
            } else {
                "core.hooksPath=/dev/null".into()
            },
            "update-index".into(),
            "--add".into(),
        ];
        let mut bytes = 0;
        for record in records.by_ref() {
            if record.is_empty() || record.starts_with(b"0 ") {
                continue;
            }
            let (header, path) = std::str::from_utf8(record)
                .ok()
                .and_then(|record| record.split_once('\t'))
                .ok_or_else(|| ExecError::Spawn("invalid Git index record".into()))?;
            let (mode, oid) = header
                .split_once(' ')
                .ok_or_else(|| ExecError::Spawn("invalid Git index record".into()))?;
            args.extend(["--cacheinfo".into(), format!("{mode},{oid},{path}")]);
            bytes += record.len() + 16;
            if bytes >= 8192 {
                break;
            }
        }
        if bytes > 0 {
            let mut guard = ExecRequest::new(args).with_stderr(request.max_stderr);
            guard.env.clone_from(&request.env);
            guard.env_remove.clone_from(&request.env_remove);
            let out = Box::pin(run_local_process(
                guard,
                deadline,
                cancellation.as_mut(),
                None,
                None,
            ))
            .await?;
            if out.code != Some(0) {
                return Ok(Some(out));
            }
        }
    }
    Ok(None)
}

async fn run_local_process(
    request: ExecRequest,
    deadline: tokio::time::Instant,
    cancellation: impl Future<Output = ()>,
    transaction: Option<&IndexTransaction>,
    permit: Option<&tauminus_app::agents::OrchestrationPermit>,
) -> Result<ExecOutput, ExecError> {
    run_process_at(request, deadline, cancellation, transaction, None, permit).await
}

async fn run_process_at(
    request: ExecRequest,
    deadline: tokio::time::Instant,
    cancellation: impl Future<Output = ()>,
    transaction: Option<&IndexTransaction>,
    directory: Option<(&str, DirIdentity, tauminus_app::ports::StoreLock)>,
    permit: Option<&tauminus_app::agents::OrchestrationPermit>,
) -> Result<ExecOutput, ExecError> {
    // Keep the subprocess future off the caller's stack.
    Box::pin(run_child_at(
        request,
        deadline,
        cancellation,
        transaction,
        directory,
        permit,
    ))
    .await
}

// The native spawn still checks filesystem pins.
async fn run_child_at(
    mut request: ExecRequest,
    deadline: tokio::time::Instant,
    cancellation: impl Future<Output = ()>,
    transaction: Option<&IndexTransaction>,
    directory: Option<(&str, DirIdentity, tauminus_app::ports::StoreLock)>,
    permit: Option<&tauminus_app::agents::OrchestrationPermit>,
) -> Result<ExecOutput, ExecError> {
    tokio::pin!(cancellation);
    let setup = directory.is_some();
    let (mut child, mut stdin, stdout, stderr, group) = spawn_process_at(
        &request,
        directory.as_ref().map(|(path, id, _)| (*path, *id)),
        permit,
    )?;
    drop(directory); // The child now owns its cwd. Project edits may proceed while setup runs.
    let input = request.stdin.take();
    let write_input = async {
        if let (Some(pipe), Some(bytes)) = (stdin.as_mut(), input) {
            if let Err(error) = pipe.write_all(&bytes).await
                && request.atomic_stdin
            {
                return Err(ExecError::Spawn(format!(
                    "could not deliver complete command input: {error}"
                )));
            }
            let _ = pipe.shutdown().await;
            stdin = None;
        }
        Ok(())
    };
    let work = async {
        let collect = collect(&mut child, stdout, stderr, &request, &group);
        tokio::pin!(collect);
        tokio::select! {
            result = &mut collect => result,
            written = write_input => {
                written?;
                collect.await
            }
        }
    };
    let error = tokio::select! {
        biased;
        () = &mut cancellation => ExecError::Cancelled,
        result = tokio::time::timeout_at(deadline, work) => match result {
            Ok(Ok(mut output)) => {
                if setup { group.stop(&mut child); }
                if let Some(transaction) = transaction
                    && output.code == Some(0)
                {
                    transaction.publish(&request.pins, &request.dispatch_pins)?;
                }
                if !request.pins.is_empty() {
                    output.post_pin_error = tokio::task::spawn_blocking(move || verify_pins(&request.pins))
                        .await
                        .unwrap_or_else(|error| Err(ExecError::ScopeChanged(error.to_string())))
                        .err();
                }
                return Ok(output);
            },
            Ok(Err(error)) => error,
            Err(_) => ExecError::TimedOut,
        },
    };
    // The write future only borrows the pipe. Closing it before the process
    // group has been reaped would turn an interrupted batch into a valid EOF.
    group.cancel(&mut child).await;
    drop(stdin);
    Err(error)
}

type Spawned = (
    Child,
    Option<ChildStdin>,
    ChildStdout,
    Option<ChildStderr>,
    ProcessGroup,
);

fn dispatch_for_run<T>(
    permit: Option<&tauminus_app::agents::OrchestrationPermit>,
    spawn: impl FnOnce() -> T,
) -> Result<T, ExecError> {
    match permit {
        Some(permit) => permit.dispatch(spawn).map_err(|_| {
            ExecError::ScopeChanged("The orchestration grant ended before Git started.".into())
        }),
        None => Ok(spawn()),
    }
}

#[cfg(unix)]
fn spawn_process_at(
    request: &ExecRequest,
    directory: Option<(&str, DirIdentity)>,
    permit: Option<&tauminus_app::agents::OrchestrationPermit>,
) -> Result<Spawned, ExecError> {
    let Some((program, arguments)) = request.argv.split_first() else {
        return Err(ExecError::Spawn("no command".to_owned()));
    };
    let mut command = Command::new(program);
    if let Some((path, identity)) = directory {
        setup_directory(&mut command, path, identity)?;
    }
    command
        .args(arguments)
        .stdin(if request.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(if request.max_stderr > 0 {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .kill_on_drop(true);
    for name in std::env::vars_os().map(|(name, _)| name) {
        let name = name.to_string_lossy();
        if request.env_remove.iter().any(|r| removes(r, &name)) {
            command.env_remove(&*name);
        }
    }
    command.envs(request.env.iter().map(|(k, v)| (k, v)));
    command.process_group(0);
    verify_pins(&request.pins)?;
    verify_pins(&request.dispatch_pins)?;
    let mut child = dispatch_for_run(permit, || command.spawn())?
        .map_err(|e| ExecError::Spawn(format!("{program}: {e}")))?;
    let group = ProcessGroup { pid: child.id() };
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| ExecError::Spawn("no output pipe".to_owned()))?;
    let stderr = child.stderr.take();
    let stdin = child.stdin.take();
    Ok((child, stdin, stdout, stderr, group))
}

#[cfg(unix)]
#[allow(
    unsafe_code,
    reason = "std has no fchdir for a child; see the SAFETY note on pre_exec"
)]
fn setup_directory(
    command: &mut Command,
    path: &str,
    identity: DirIdentity,
) -> Result<(), ExecError> {
    use std::os::fd::AsRawFd as _;
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let changed = || ExecError::ScopeChanged("The selected worktree directory changed.".into());
    let directory = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_DIRECTORY | nix::libc::O_NOFOLLOW)
        .open(path)
        .map_err(|_| changed())?;
    let meta = directory.metadata().map_err(|_| changed())?;
    if meta.dev() != identity.device || meta.ino() != identity.inode {
        return Err(changed());
    }
    // SAFETY: the closure owns the open directory and only calls async-signal-safe fchdir
    // between fork and exec. A rename cannot substitute another directory.
    unsafe {
        command.pre_exec(move || {
            nix::unistd::fchdir(directory.as_raw_fd()).map_err(std::io::Error::from)
        });
    }
    Ok(())
}

#[cfg(windows)]
pub use process_job::hold_task_agent_directory;

#[cfg(windows)]
use process_job::spawn as spawn_process_at;

#[path = "local_host/git_reservation.rs"]
mod git_reservation;

#[path = "local_host/git_snapshot.rs"]
mod git_snapshot;
use git_snapshot::{CopyMode, GitSnapshotDir, copy_metadata_file};

struct IndexTransaction {
    reviewed_index: Option<tauminus_app::ports::GitIndexFingerprint>,
    index: PathBuf,
    temporary: GitSnapshotDir,
    _common_locks: Option<crate::local_fs::GitLocks>,
    worktree_locks: crate::local_fs::GitLocks,
    had_index: bool,
}

impl IndexTransaction {
    fn begin(
        metadata: &GitIndexTransaction,
        pins: &[PathPin],
        baseline: &[PathPin],
    ) -> Result<Self, ExecError> {
        use crate::local_fs::GitLocks;
        verify_pins(pins)?;
        let git_dir = Path::new(&metadata.git_dir);
        let lock_error = |error: tauminus_app::ports::FsError| {
            ExecError::Spawn(format!("could not lock the Git index or HEAD: {error}"))
        };
        let mut worktree = GitLocks::open(git_dir).map_err(lock_error)?;
        worktree.lock(Path::new("index.lock")).map_err(lock_error)?;
        worktree.lock(Path::new("HEAD.lock")).map_err(lock_error)?;
        let common = if let Some(reference) = &metadata.symbolic_ref {
            let reference_path = Path::new(reference);
            let parent = reference_path
                .parent()
                .filter(|_| reference.starts_with("refs/"))
                .ok_or_else(|| ExecError::Spawn("invalid Git reference lock path".into()))?;
            let mut common = GitLocks::open(Path::new(&metadata.common_dir)).map_err(lock_error)?;
            common.create_ref_parents(parent).map_err(lock_error)?;
            common
                .lock(PathBuf::from(format!("{reference}.lock")).as_path())
                .map_err(lock_error)?;
            common
                .lock(Path::new("packed-refs.lock"))
                .map_err(lock_error)?;
            Some(common)
        } else {
            None
        };
        verify_pins(pins)?;
        verify_pins(baseline)?;
        let temporary =
            GitSnapshotDir::create_at(git_dir, "tm-index").map_err(index_transaction_error)?;
        let mut transaction = Self {
            reviewed_index: metadata.reviewed_index.clone(),
            index: git_dir.join("index"),
            temporary,
            _common_locks: common,
            worktree_locks: worktree,
            had_index: false,
        };
        transaction.verify_reviewed_index()?;
        copy_metadata_file(
            &transaction.index,
            &transaction.temporary_index(),
            MAX_GIT_INDEX_SNAPSHOT_BYTES,
            CopyMode::Writable,
        )
        .map_err(index_transaction_error)?;
        transaction.had_index = transaction
            .temporary_index()
            .try_exists()
            .map_err(index_transaction_error)?;
        #[cfg(windows)]
        if transaction.had_index {
            transaction
                .worktree_locks
                .protect_git_index(&transaction.temporary_index())
                .map_err(windows_index_transaction_error)?;
        }
        Ok(transaction)
    }

    fn verify_reviewed_index(&self) -> Result<(), ExecError> {
        if let Some(expected) = &self.reviewed_index
            && fingerprint_git_index(&self.index)? != *expected
        {
            return Err(ExecError::ScopeChanged(
                "The reviewed Git index changed.".into(),
            ));
        }
        Ok(())
    }

    fn temporary_index(&self) -> PathBuf {
        self.temporary.path().join("index")
    }

    fn publish(&self, pins: &[PathPin], baseline: &[PathPin]) -> Result<(), ExecError> {
        let temporary = self.temporary_index();
        #[cfg(windows)]
        if temporary.try_exists().map_err(index_transaction_error)? {
            // update-index may have replaced the copy through a lockfile.
            // Such files inherit only the protected directory's private ACEs.
            self.worktree_locks
                .protect_git_index(&temporary)
                .map_err(windows_index_transaction_error)?;
        }
        verify_pins(pins)?;
        verify_pins(baseline)?;
        self.verify_reviewed_index()?;
        let absent = |path: &Path| {
            std::fs::symlink_metadata(path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
        };
        if !self.had_index && absent(&temporary) && absent(&self.index) {
            // Unstaging a nonexistent entry in an unborn index is a no-op.
            return Ok(());
        }
        #[cfg(windows)]
        return self
            .worktree_locks
            .publish_git_index(&temporary, self.had_index)
            .map_err(windows_index_transaction_error);
        #[cfg(unix)]
        self.worktree_locks
            .publish_git_index(&temporary)
            .map_err(index_transaction_error)
    }
}

#[cfg(windows)]
fn windows_index_transaction_error(error: tauminus_app::ports::FsError) -> ExecError {
    index_transaction_error(std::io::Error::other(error))
}

#[expect(clippy::needless_pass_by_value, reason = "Result::map_err callback")]
fn index_transaction_error(error: std::io::Error) -> ExecError {
    ExecError::Spawn(format!(
        "could not update the Git index transaction: {error}"
    ))
}

#[cfg(unix)]
async fn child_code(child: &mut Child) -> std::io::Result<Option<i32>> {
    child.wait().await.map(|status| status.code())
}

#[cfg(windows)]
async fn child_code(child: &mut Child) -> std::io::Result<Option<i32>> {
    child.wait().await
}

/// Whether the rule `rule` (a name, or a prefix ending in `*`) names `name`.
fn removes(rule: &str, name: &str) -> bool {
    match rule.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == rule,
    }
}

struct ProcessGroup {
    #[cfg(unix)]
    pid: Option<u32>,
    #[cfg(windows)]
    job: process_job::ProcessJob,
}

impl ProcessGroup {
    #[cfg(unix)]
    fn signal(&self, signal: nix::sys::signal::Signal) {
        if let Some(pid) = self.pid.and_then(|p| i32::try_from(p).ok()) {
            let _ = nix::sys::signal::killpg(nix::unistd::Pid::from_raw(pid), signal);
        }
    }

    async fn cancel(&self, child: &mut Child) {
        #[cfg(unix)]
        {
            // Git handles SIGTERM by removing lockfiles that it owns. The
            // final group kill also reaches descendants that ignored SIGTERM.
            self.signal(nix::sys::signal::Signal::SIGTERM);
            let _ = tokio::time::timeout(Duration::from_millis(100), child.wait()).await;
        }
        self.stop(child);
        let _ = child.wait().await;
    }

    fn stop(&self, child: &mut Child) {
        #[cfg(unix)]
        self.signal(nix::sys::signal::Signal::SIGKILL);
        #[cfg(windows)]
        {
            let _ = child;
            self.job.terminate();
        }
        #[cfg(unix)]
        let _ = child.start_kill();
    }
}

#[cfg(windows)]
#[path = "local_host/process_job.rs"]
#[allow(
    unsafe_code,
    reason = "Windows process and filesystem handles require kernel32"
)]
mod process_job;

/// Drain both pipes concurrently. After stdout and the child finish, give
/// stderr the same bounded window to finish if a descendant still holds it.
async fn collect(
    child: &mut Child,
    stdout: ChildStdout,
    stderr: Option<ChildStderr>,
    request: &ExecRequest,
    group: &ProcessGroup,
) -> Result<ExecOutput, ExecError> {
    let mut kept = Vec::new();
    let mut output = {
        let stdout = collect_stdout(child, stdout, request, group);
        let stderr = drain_stderr(stderr, &mut kept, request.max_stderr);
        tokio::pin!(stdout, stderr);
        tokio::select! {
            output = &mut stdout => {
                let _ = tokio::time::timeout(DRAIN, stderr).await;
                output
            }
            () = &mut stderr => stdout.await,
        }
    }?;
    output.stderr = kept;
    Ok(output)
}

async fn drain_stderr(stderr: Option<ChildStderr>, kept: &mut Vec<u8>, cap: usize) {
    if let Some(mut pipe) = stderr {
        let mut chunk = [0; 4096];
        while let Ok(n @ 1..) = pipe.read(&mut chunk).await {
            take(kept, &chunk[..n], cap);
        }
    }
}

/// Reads output until the child exits, then drains for [`DRAIN`] more.
async fn collect_stdout(
    child: &mut Child,
    mut stdout: ChildStdout,
    request: &ExecRequest,
    group: &ProcessGroup,
) -> Result<ExecOutput, ExecError> {
    let cap = request.max_output;
    let mut bytes = Vec::new();
    let mut chunk = [0u8; 8192];
    let mut truncated = false;
    let mut stopped_at_cap = false;
    let mut eof = false;
    let status = loop {
        tokio::select! {
            biased;
            status = child_code(child) => {
                break status.map_err(|e| ExecError::Spawn(e.to_string()))?;
            }
            read = stdout.read(&mut chunk), if !eof => {
                let n = read.map_err(|e| ExecError::Spawn(e.to_string()))?;
                if n == 0 {
                    eof = true;
                } else if take(&mut bytes, &chunk[..n], cap) {
                    truncated = true;
                    if request.stdout_limit == OutputLimit::Stop {
                        stopped_at_cap = true;
                        group.stop(child);
                        break child_code(child).await.map_err(|e| ExecError::Spawn(e.to_string()))?;
                    }
                }
            }
        }
    };
    if !eof && !stopped_at_cap {
        let drain = async {
            loop {
                match stdout.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if take(&mut bytes, &chunk[..n], cap) {
                            truncated = true;
                            if request.stdout_limit == OutputLimit::Stop {
                                break;
                            }
                        }
                    }
                }
            }
        };
        let _ = tokio::time::timeout(DRAIN, drain).await;
    }
    Ok(ExecOutput {
        post_pin_error: None,
        code: status,
        stdout: bytes,
        stderr: Vec::new(),
        truncated,
        stopped_at_cap,
    })
}

/// Appends up to the cap. `true` when more came than fits.
fn take(bytes: &mut Vec<u8>, chunk: &[u8], cap: usize) -> bool {
    let room = cap.saturating_sub(bytes.len());
    if chunk.len() > room {
        bytes.extend_from_slice(&chunk[..room]);
        return true;
    }
    bytes.extend_from_slice(chunk);
    false
}

impl HostFolders for LocalHost {
    fn family<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<OsFamily, FolderProblem>> {
        Box::pin(async move {
            if *host != HostRef::Local {
                return Err(FolderProblem::Unreachable(REMOTE.to_owned()));
            }
            Ok(if cfg!(windows) {
                OsFamily::Windows
            } else {
                OsFamily::Posix
            })
        })
    }

    fn probe<'a>(
        &'a self,
        host: &'a HostRef,
        path: &'a HostPath,
    ) -> BoxFuture<'a, Result<(), FolderProblem>> {
        Box::pin(async move {
            if *host != HostRef::Local {
                return Err(FolderProblem::Unreachable(REMOTE.to_owned()));
            }
            // A share would make Windows send the user's credentials to
            // whatever server the path names.
            if path.is_network() {
                return Err(FolderProblem::Unreadable(
                    "a network share is not checked from This computer".to_owned(),
                ));
            }
            let path = PathBuf::from(path.as_str());
            bounded_blocking(Arc::clone(&self.slots), PROBE_TIMEOUT, move || {
                probe_dir(&path, &host_links()).map(drop)
            })
            .await
        })
    }

    fn home<'a>(&'a self, host: &'a HostRef) -> BoxFuture<'a, Result<HostPath, FolderProblem>> {
        Box::pin(async move {
            let family = self.family(host).await?;
            let home = std::env::home_dir()
                .ok_or_else(|| FolderProblem::Unreadable("no home folder is set".to_owned()))?;
            let text = home.to_str().ok_or_else(|| {
                FolderProblem::Unreadable("the home folder name is not valid text".to_owned())
            })?;
            HostPath::parse(family, text).map_err(|e| FolderProblem::Unreadable(e.to_string()))
        })
    }

    fn list<'a>(
        &'a self,
        host: &'a HostRef,
        path: &'a HostPath,
    ) -> BoxFuture<'a, Result<FolderScan, FolderProblem>> {
        Box::pin(async move {
            if *host != HostRef::Local {
                return Err(FolderProblem::Unreachable(REMOTE.to_owned()));
            }
            if path.is_network() {
                return Err(FolderProblem::Unreadable(
                    "a network share is not listed from This computer".to_owned(),
                ));
            }
            let path = PathBuf::from(path.as_str());
            bounded_blocking(Arc::clone(&self.slots), LIST_TIMEOUT, move || {
                list_dir(&path, MAX_SCAN, &host_links())
            })
            .await
        })
    }
}

/// The folders inside `path`, reading at most `cap` entries. A symlink is
/// followed as a shell opening it would; one that leads to a file or
/// nowhere is left out, and one whose chain reaches a target `links` names
/// is shown with [`SHARE_LINK`] and not opened. O(entries * (components +
/// [`MAX_HOPS`])) system calls, bounded by `cap`.
fn list_dir(path: &Path, cap: usize, links: &Links) -> Result<FolderScan, FolderProblem> {
    let path = probe_dir(path, links)?;
    let entries = std::fs::read_dir(&path).map_err(|e| FolderProblem::Unreadable(e.to_string()))?;
    let mut scan = FolderScan {
        folders: Vec::new(),
        complete: true,
        links_skipped: 0,
    };
    for (seen, entry) in entries.enumerate() {
        if seen == cap {
            scan.complete = false;
            break;
        }
        // An entry that vanished or cannot be read is not a folder to offer.
        let Ok(entry) = entry else { continue };
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let link = kind.is_symlink();
        let full = entry.path();
        // Following a link to a share would make Windows sign in to that
        // server with the user's credentials, just to show a row. The whole
        // chain is walked by reading link text only, and the final local
        // target is the only path asked for its kind.
        let (to_share, is_dir) = if link {
            match resolve_links(&full, links) {
                Ok(target) => (false, std::fs::metadata(target).is_ok_and(|m| m.is_dir())),
                Err(Unsafe::Share) => (true, true),
                Err(_) => (false, false),
            }
        } else {
            (false, kind.is_dir())
        };
        if !is_dir {
            continue;
        }
        let (name, exact_name) = match entry.file_name().into_string() {
            Ok(name) => (name, true),
            Err(raw) => (raw.to_string_lossy().into_owned(), false),
        };
        scan.folders.push(SubFolder {
            name,
            exact_name,
            link,
            denied: if to_share {
                Some(SHARE_LINK.to_owned())
            } else {
                (links.access)(&full)
            },
            // The operating system answered, so there is nothing to guess.
            likely_denied: None,
        });
    }
    Ok(scan)
}

/// Why a link to a network share is shown but not followed.
const SHARE_LINK: &str = "this link leads to a network share, which is not opened from here";

/// How a path is resolved and listed. Windows asks its links one part at a time so
/// that a target which is a share is refused before it is touched; elsewhere
/// the system resolves the path itself, which is what a shell does.
struct Links<'a> {
    /// Walk the path here instead of leaving it to the system.
    walk: bool,
    /// Tells whether a path (the one asked for, or a link's target) names a
    /// network share.
    share: &'a dyn Fn(&Path) -> bool,
    /// Why the account cannot open a folder, when the system can say
    /// without opening it. Windows cannot: its rows come back unmarked.
    access: &'a dyn Fn(&Path) -> Option<String>,
}

/// Shares are refused on Windows, where opening one signs in to it. On
/// Unix, `//server/share` is a local path.
fn host_links() -> Links<'static> {
    Links {
        walk: cfg!(windows),
        share: &host_share,
        access: &denied,
    }
}

fn host_share(target: &Path) -> bool {
    cfg!(windows) && names_remote(target, &drive_kind)
}

/// What the system says a drive letter is. A drive that is not local, or
/// whose kind cannot be told, is not opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drive {
    Local,
    NotLocal,
}

/// The kind of `letter:`, from the system's own table of drives: it does
/// not contact the server a mapped drive points to.
#[cfg(windows)]
fn drive_kind(letter: char) -> Drive {
    #[allow(unsafe_code, reason = "one read-only Win32 call; see the SAFETY note")]
    mod ffi {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            pub(super) fn GetDriveTypeW(root: *const u16) -> u32;
        }
    }
    const DRIVE_NO_ROOT_DIR: u32 = 1;
    const DRIVE_REMOTE: u32 = 4;
    let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
    #[allow(unsafe_code, reason = "one read-only Win32 call; see the SAFETY note")]
    // SAFETY: `root` is a NUL-terminated UTF-16 string that lives through the call, and
    // GetDriveTypeW only reads it.
    let kind = unsafe { ffi::GetDriveTypeW(root.as_ptr()) };
    match kind {
        // No such drive: nothing to contact.
        DRIVE_NO_ROOT_DIR => Drive::Local,
        // DRIVE_UNKNOWN (0) cannot be told either way: refused with the remote.
        0 | DRIVE_REMOTE => Drive::NotLocal,
        _ => Drive::Local,
    }
}

#[cfg(not(windows))]
fn drive_kind(_letter: char) -> Drive {
    Drive::Local
}

/// Links followed in one path before it is given up as a loop. Windows
/// stops at 63 and Linux at 40.
const MAX_HOPS: usize = 40;

/// Why [`resolve_links`] stopped before reaching a local target.
#[derive(Debug, PartialEq, Eq)]
enum Unsafe {
    /// A link in the chain names a network share.
    Share,
    /// A part of the path does not exist.
    Missing,
    /// More than [`MAX_HOPS`] links: a loop, or too deep to follow.
    TooDeep,
    /// A part of the path that has more after it is not a folder.
    NotFolder,
    /// A part of the path could not be read.
    Unreadable(String),
}

/// One part of a path to walk.
enum Step {
    /// A drive, `\\?\` prefix or `/`: the walk starts again there.
    Root(PathBuf),
    Parent,
    Name(std::ffi::OsString),
}

fn steps(path: &Path) -> Vec<Step> {
    let mut root = PathBuf::new();
    let mut out = Vec::new();
    for part in path.components() {
        match part {
            Component::Prefix(_) | Component::RootDir => root.push(part.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => out.push(Step::Parent),
            Component::Normal(name) => out.push(Step::Name(name.to_owned())),
        }
    }
    if !root.as_os_str().is_empty() {
        out.insert(0, Step::Root(root));
    }
    out
}

/// The local path `path` leads to with every link in it followed. Off
/// Windows the system resolves it, so a path the system refuses (a part
/// that is a file with more after it, a loop) is refused here for the same
/// reason. On Windows it is walked by [`walk_links`].
fn resolve_links(path: &Path, links: &Links) -> Result<PathBuf, Unsafe> {
    // The path asked for is checked before any file call: a project that
    // sits on a mapped drive, or a path typed or supplied, must not make
    // the system contact the share.
    if (links.share)(path) {
        return Err(Unsafe::Share);
    }
    if links.walk {
        return walk_links(path, links.share);
    }
    let refused = |e: std::io::Error| {
        if e.kind() == std::io::ErrorKind::NotFound {
            return Unsafe::Missing;
        }
        native_refusal(&e).unwrap_or_else(|| Unsafe::Unreadable(e.to_string()))
    };
    // The kernel's own lookup first, as a shell opening the path makes it:
    // macOS's realpath(3) reads `file/..` as text and accepts a path the
    // kernel refuses with ENOTDIR.
    std::fs::metadata(path).map_err(refused)?;
    std::fs::canonicalize(path).map_err(refused)
}

/// The refusals of a Unix path lookup that `std` gives no kind to.
#[cfg(unix)]
fn native_refusal(e: &std::io::Error) -> Option<Unsafe> {
    use nix::errno::Errno;
    match Errno::from_raw(e.raw_os_error()?) {
        Errno::ENOTDIR => Some(Unsafe::NotFolder),
        Errno::ELOOP => Some(Unsafe::TooDeep),
        _ => None,
    }
}

#[cfg(not(unix))]
fn native_refusal(_e: &std::io::Error) -> Option<Unsafe> {
    None
}

/// The local path `path` leads to with every link in it followed, found
/// one part at a time. Each part is asked for its own kind without
/// following it, and a link's text is checked by `share` before anything
/// it names is touched, so no file call ever reaches a share. Stops after
/// [`MAX_HOPS`] links. O(parts + hops) system calls.
fn walk_links(path: &Path, share: &dyn Fn(&Path) -> bool) -> Result<PathBuf, Unsafe> {
    let mut todo = steps(path);
    todo.reverse();
    let mut at = PathBuf::new();
    let mut at_folder = true;
    let mut hops = 0;
    while let Some(step) = todo.pop() {
        match step {
            Step::Root(root) => {
                at = root;
                at_folder = true;
            }
            // `at` holds no link, so `..` is its parent, as the system reads it,
            // when `at` is a folder. A file has no parent to step to.
            Step::Parent => {
                if !at_folder {
                    return Err(Unsafe::NotFolder);
                }
                at.pop();
            }
            Step::Name(name) => {
                if !at_folder {
                    return Err(Unsafe::NotFolder);
                }
                let next = at.join(name);
                let meta = std::fs::symlink_metadata(&next).map_err(|e| match e.kind() {
                    std::io::ErrorKind::NotFound => Unsafe::Missing,
                    _ => Unsafe::Unreadable(e.to_string()),
                })?;
                if !meta.file_type().is_symlink() {
                    at_folder = meta.is_dir();
                    at = next;
                    continue;
                }
                hops += 1;
                if hops > MAX_HOPS {
                    return Err(Unsafe::TooDeep);
                }
                let target =
                    std::fs::read_link(&next).map_err(|e| Unsafe::Unreadable(e.to_string()))?;
                if share(&target) {
                    return Err(Unsafe::Share);
                }
                // A relative target is read from the link's folder, `at`; an
                // absolute one starts with a Root step.
                let mut more = steps(&target);
                more.reverse();
                todo.extend(more);
            }
        }
    }
    Ok(at)
}

/// Whether a path is written as a share: `\\server\share`,
/// `//server/share`, or the `\\?\UNC\` form.
fn is_unc(target: &Path) -> bool {
    let text = target.to_string_lossy();
    let b = text.as_bytes();
    b.len() > 2
        && matches!(b[0], b'\\' | b'/')
        && matches!(b[1], b'\\' | b'/')
        && (b[2] != b'?' && b[2] != b'.'
            || text
                .get(4..8)
                .is_some_and(|s| s.eq_ignore_ascii_case("UNC\\")))
}

/// Whether a link's target names a network share: a UNC spelling, or a
/// drive letter (also after `\\?\`) that `drive` says is not local. The
/// text is all that is read, so no file call is made on the way.
fn names_remote(target: &Path, drive: &dyn Fn(char) -> Drive) -> bool {
    if is_unc(target) {
        return true;
    }
    let text = target.to_string_lossy();
    let rest = ["\\\\?\\", "//?/", "\\\\?/", "//?\\"]
        .iter()
        .find_map(|p| text.strip_prefix(p))
        .unwrap_or(&text);
    let b = rest.as_bytes();
    b.len() >= 2
        && b[0].is_ascii_alphabetic()
        && b[1] == b':'
        && drive(char::from(b[0])) == Drive::NotLocal
}

/// Why the account cannot list and enter `path`, or `None` when it can.
#[cfg(unix)]
fn denied(path: &Path) -> Option<String> {
    use nix::unistd::AccessFlags;
    nix::unistd::access(path, AccessFlags::R_OK | AccessFlags::X_OK)
        .err()
        .map(|e| format!("permission denied ({e})"))
}

/// Windows answers access only by opening the folder, which is found when
/// it is chosen.
#[cfg(not(unix))]
fn denied(_path: &Path) -> Option<String> {
    None
}

/// Runs `work` on the blocking pool under one of `slots`, and gives up
/// waiting after `wait`. The slot is an owned permit moved into the closure,
/// so it is held until the work really ends: a filesystem call stuck on a
/// dead mount keeps its slot and its thread, and later probes queue (and
/// time out) instead of piling more threads onto the mount.
async fn bounded_blocking<T: Send + 'static>(
    slots: Arc<Semaphore>,
    wait: Duration,
    work: impl FnOnce() -> Result<T, FolderProblem> + Send + 'static,
) -> Result<T, FolderProblem> {
    // This computer is always there: a failure here is the file system's.
    let run = async {
        let permit = slots
            .acquire_owned()
            .await
            .map_err(|e| FolderProblem::Unreadable(e.to_string()))?;
        tokio::task::spawn_blocking(move || {
            let result = work();
            drop(permit);
            result
        })
        .await
        .map_err(|e| FolderProblem::Unreadable(e.to_string()))?
    };
    tokio::time::timeout(wait, run)
        .await
        .map_err(|_| FolderProblem::TimedOut)?
}

/// Follows symlinks, as a shell opening the folder would, and gives the
/// folder they lead to. A chain that reaches a share is refused before the
/// share is touched.
fn probe_dir(path: &Path, links: &Links) -> Result<PathBuf, FolderProblem> {
    let path = resolve_links(path, links).map_err(|why| match why {
        Unsafe::Share => FolderProblem::Unreadable(
            "this path leads to a network share, which is not opened from here".to_owned(),
        ),
        Unsafe::Missing => FolderProblem::Missing,
        Unsafe::TooDeep => FolderProblem::Unreadable("too many levels of links".to_owned()),
        Unsafe::NotFolder => {
            FolderProblem::Unreadable("a part of this path is not a folder".to_owned())
        }
        Unsafe::Unreadable(why) => FolderProblem::Unreadable(why),
    })?;
    let meta = std::fs::metadata(&path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => FolderProblem::Missing,
        _ => FolderProblem::Unreadable(e.to_string()),
    })?;
    if !meta.is_dir() {
        return Err(FolderProblem::NotADirectory);
    }
    // Listing proves read permission. A folder can list and still refuse a
    // shell (no search permission), so the search bit is asked of the
    // system. Nothing is started: a program found through `PATH` or a
    // shell's start-up files could be one the folder itself holds.
    std::fs::read_dir(&path)
        .map(drop)
        .map_err(|e| FolderProblem::Unreadable(e.to_string()))?;
    #[cfg(unix)]
    nix::unistd::access(&path, nix::unistd::AccessFlags::X_OK)
        .map_err(|e| FolderProblem::Unreadable(format!("the folder cannot be entered: {e}")))?;
    // Windows has no search bit: a folder that lists can be entered.
    Ok(path)
}

/// A directory only this process can enter, with a name nobody can guess, for a test that writes
/// files or reads pids back. A fixed name in the shared temp directory could be planted by another
/// user (a link, a file with a pid to be killed), so nothing here is created by a predictable path.
#[cfg(test)]
fn private_dir(tag: &str) -> PathBuf {
    use std::hash::{BuildHasher, Hasher};
    #[cfg(unix)]
    use std::os::unix::fs::DirBuilderExt;
    loop {
        let salt = std::collections::hash_map::RandomState::new()
            .build_hasher()
            .finish();
        let dir = std::env::temp_dir().join(format!("tauminus-{tag}-{salt:016x}"));
        // `create` fails when the name exists, even as a link: nothing planted is reused.
        #[cfg(unix)]
        let created = std::fs::DirBuilder::new().mode(0o700).create(&dir);
        #[cfg(not(unix))]
        let created = std::fs::create_dir(&dir);
        if created.is_ok() {
            return dir;
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use std::time::Duration;

    use super::*;

    #[cfg(unix)]
    #[tokio::test]
    async fn setup_waiting_for_project_ownership_leaves_the_last_git_slot_available() {
        let host = LocalHost::new();
        let reserved = Arc::clone(&host.slots)
            .acquire_many_owned(u32::try_from(CONCURRENT - 1).unwrap())
            .await
            .unwrap();
        let lease = host.bind(&HostRef::Local, false).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap().to_owned();
        let identity = lease.dir_identity(&path).await.unwrap().unwrap();
        let reached = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());
        let signal = Arc::clone(&reached);
        let wait = Arc::clone(&proceed);
        let setup = tokio::spawn(async move {
            lease
                .run_worktree_setup_guarded(
                    run(&["/bin/sh", "-c", "exit 0"]),
                    path,
                    identity,
                    Box::new(move || {
                        Box::pin(async move {
                            signal.notify_one();
                            wait.notified().await;
                            Ok(Box::new(()) as tauminus_app::ports::StoreLock)
                        })
                    }),
                )
                .await
        });
        reached.notified().await;
        let check = host
            .run(
                &HostRef::Local,
                run(&["/bin/sh", "-c", "exit 0"]).limited(64, Duration::from_secs(2)),
            )
            .await;
        proceed.notify_one();
        drop(reserved);
        assert_eq!(setup.await.unwrap().unwrap().code, Some(0));
        assert_eq!(check.unwrap().code, Some(0));
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn setup_releases_dispatch_guard_and_stops_the_process_group_on_either_status() {
        struct Released(PathBuf);
        impl Drop for Released {
            fn drop(&mut self) {
                std::fs::write(&self.0, b"released").unwrap();
            }
        }
        let host = LocalHost::new();
        let lease = host.bind(&HostRef::Local, false).await.unwrap();
        for code in [0, 7] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().to_str().unwrap().to_owned();
            let identity = lease.dir_identity(&path).await.unwrap().unwrap();
            let marker = dir.path().join("released");
            let guard: tauminus_app::ports::LocalSetupDispatch = Box::new(move || {
                Box::pin(
                    async move { Ok(Box::new(Released(marker)) as tauminus_app::ports::StoreLock) },
                )
            });
            let command = "while test ! -f released; do sleep 0.01; done; sleep 30 </dev/null >/dev/null 2>&1 & echo $! > child.pid; exit \"$1\"";
            let output = lease
                .run_worktree_setup_guarded(
                    ExecRequest::new(vec![
                        "/bin/sh".into(),
                        "-c".into(),
                        command.into(),
                        "setup".into(),
                        code.to_string(),
                    ])
                    .limited(4096, Duration::from_secs(5)),
                    path,
                    identity,
                    guard,
                )
                .await
                .unwrap();
            assert_eq!(output.code, Some(code));
            let child: u32 = std::fs::read_to_string(dir.path().join("child.pid"))
                .unwrap()
                .trim()
                .parse()
                .unwrap();
            let stat = PathBuf::from(format!("/proc/{child}/stat"));
            tokio::time::timeout(Duration::from_secs(2), async {
                loop {
                    match std::fs::read_to_string(&stat) {
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                        Ok(s)
                            if s.rsplit_once(") ")
                                .is_some_and(|(_, state)| state.starts_with('Z')) =>
                        {
                            break;
                        }
                        Ok(_) => tokio::task::yield_now().await,
                        Err(e) => panic!("reading the fixture child: {e}"),
                    }
                }
            })
            .await
            .expect("setup descendant must stop when the direct child exits");
        }
    }

    fn run(argv: &[&str]) -> ExecRequest {
        ExecRequest::new(argv.iter().map(|a| (*a).to_owned()).collect())
    }

    #[tokio::test]
    async fn stderr_is_drained_after_4_kib_without_stopping_the_child() {
        let output = LocalHost::new()
            .run(
                &HostRef::Local,
                run(&[
                    "sh",
                    "-c",
                    "head -c 32768 /dev/zero >&2; echo finished; exit 9",
                ])
                .with_stderr(4096),
            )
            .await
            .unwrap();
        assert_eq!(output.code, Some(9));
        assert_eq!(output.stdout, b"finished\n");
        assert_eq!(output.stderr, vec![0; 4096]);
        assert!(!output.truncated);
    }

    #[tokio::test]
    async fn request_stdin_is_delivered_as_bytes_then_closed() {
        let input = b"message\n\x00\xff".to_vec();
        let output = LocalHost::new()
            .run(&HostRef::Local, run(&["cat"]).with_stdin(input.clone()))
            .await
            .unwrap();
        assert_eq!(output.code, Some(0));
        assert_eq!(output.stdout, input);
    }

    #[tokio::test]
    async fn runs_an_argv_and_reports_the_status() {
        let out = LocalHost::new()
            .run(&HostRef::Local, run(&["echo", "a  b;c"]))
            .await
            .unwrap();
        assert_eq!(out.stdout, b"a  b;c\n");
        assert_eq!(out.code, Some(0));
        assert!(!out.truncated);
        let out = LocalHost::new()
            .run(&HostRef::Local, run(&["sh", "-c", "exit 3"]))
            .await
            .unwrap();
        assert_eq!(out.code, Some(3));
    }

    #[tokio::test]
    async fn an_argument_is_never_read_by_a_shell() {
        let out = LocalHost::new()
            .run(&HostRef::Local, run(&["printf", "%s", "$(echo hacked)"]))
            .await
            .unwrap();
        assert_eq!(out.stdout, b"$(echo hacked)");
    }

    #[tokio::test]
    async fn output_is_capped_and_the_program_stopped() {
        let request =
            run(&["sh", "-c", "yes | head -c 1000000"]).limited(1000, Duration::from_secs(10));
        let out = LocalHost::new()
            .run(&HostRef::Local, request)
            .await
            .unwrap();
        assert!(out.truncated);
        assert_eq!(out.stdout.len(), 1000);
        // Exactly at the cap is not truncated.
        let request = run(&["sh", "-c", "printf 12345"]).limited(5, Duration::from_secs(10));
        let out = LocalHost::new()
            .run(&HostRef::Local, request)
            .await
            .unwrap();
        assert!(!out.truncated);
        assert_eq!(out.stdout, b"12345");
    }

    #[tokio::test]
    async fn a_slow_program_times_out_and_a_missing_one_is_a_spawn_error() {
        let request = run(&["sleep", "30"]).limited(10, Duration::from_millis(100));
        assert_eq!(
            LocalHost::new().run(&HostRef::Local, request).await,
            Err(ExecError::TimedOut)
        );
        let missing = LocalHost::new()
            .run(&HostRef::Local, run(&["tauminus-no-such-program"]))
            .await;
        assert!(matches!(missing, Err(ExecError::Spawn(_))));
        let empty = LocalHost::new().run(&HostRef::Local, run(&[])).await;
        assert!(matches!(empty, Err(ExecError::Spawn(_))));
    }

    #[tokio::test]
    async fn a_saved_host_is_not_reachable_here() {
        let host = HostRef::Saved(tauminus_domain::HostId::parse("web").unwrap());
        assert!(matches!(
            LocalHost::new().run(&host, run(&["true"])).await,
            Err(ExecError::Unreachable(_))
        ));
        assert!(matches!(
            LocalHost::new().family(&host).await,
            Err(FolderProblem::Unreachable(_))
        ));
        let path = HostPath::parse(OsFamily::Posix, "/").unwrap();
        assert!(matches!(
            LocalHost::new().probe(&host, &path).await,
            Err(FolderProblem::Unreachable(_))
        ));
    }

    #[tokio::test]
    async fn folders_are_told_apart() {
        let dir = private_dir("pty-probe");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("file"), "x").unwrap();
        let probe = |p: &Path| {
            let path = HostPath::parse(OsFamily::Posix, p.to_str().unwrap()).unwrap();
            async move { LocalHost::new().probe(&HostRef::Local, &path).await }
        };
        assert_eq!(
            LocalHost::new().family(&HostRef::Local).await,
            Ok(OsFamily::Posix)
        );
        assert_eq!(probe(&dir.join("sub")).await, Ok(()));
        assert_eq!(probe(&dir.join("nope")).await, Err(FolderProblem::Missing));
        assert_eq!(
            probe(&dir.join("file")).await,
            Err(FolderProblem::NotADirectory)
        );
        {
            use std::os::unix::fs::PermissionsExt;
            let locked = dir.join("locked");
            std::fs::create_dir(&locked).unwrap();
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
            // A root account reads it anyway, and then there is nothing to see.
            if std::fs::read_dir(&locked).is_err() {
                assert!(matches!(
                    probe(&locked).await,
                    Err(FolderProblem::Unreadable(_))
                ));
            }
            std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_cap_of_usize_max_does_not_overflow() {
        let request = run(&["echo", "hi"]).limited(usize::MAX, Duration::from_secs(10));
        let out = LocalHost::new()
            .run(&HostRef::Local, request)
            .await
            .unwrap();
        assert_eq!(out.stdout, b"hi\n");
        assert!(!out.truncated);
        let request = run(&["echo", "hi"]).limited(0, Duration::from_secs(10));
        let out = LocalHost::new()
            .run(&HostRef::Local, request)
            .await
            .unwrap();
        assert!(out.truncated);
        assert_eq!(out.stdout, b"");
    }

    #[tokio::test]
    async fn a_grandchild_holding_the_pipe_does_not_hold_the_call() {
        let started = std::time::Instant::now();
        let request = run(&["sh", "-c", "echo out; sleep 4 &"]);
        let out = LocalHost::new()
            .run(&HostRef::Local, request)
            .await
            .unwrap();
        assert_eq!(out.stdout, b"out\n");
        assert_eq!(out.code, Some(0));
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn a_timeout_kills_the_whole_process_group() {
        let dir = private_dir("pty-group");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let pidfile = dir.join("pid");
        let script = format!("sleep 30 & echo $! > {}; wait", pidfile.display());
        let request = run(&["sh", "-c", &script]).limited(100, Duration::from_millis(500));
        assert_eq!(
            LocalHost::new().run(&HostRef::Local, request).await,
            Err(ExecError::TimedOut)
        );
        let pid = std::fs::read_to_string(&pidfile).unwrap().trim().to_owned();
        let mut gone = false;
        for _ in 0..40 {
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid])
                .stderr(Stdio::null())
                .status()
                .unwrap()
                .success();
            if !alive {
                gone = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(gone, "the grandchild outlived the call");
    }

    #[tokio::test]
    async fn the_environment_is_scrubbed_and_set_as_asked() {
        let host = LocalHost::new();
        let plain = host.run(&HostRef::Local, run(&["env"])).await.unwrap();
        let text = String::from_utf8_lossy(&plain.stdout).into_owned();
        assert!(
            text.contains("CARGO_"),
            "the test run inherits cargo's variables"
        );
        let mut request = run(&["env"]);
        request.env_remove = vec!["CARGO_*".into(), "PATH".into()];
        request.env = vec![("GIT_TERMINAL_PROMPT".into(), "0".into())];
        let out = host.run(&HostRef::Local, request).await;
        // `env` itself needs a PATH to be found in some setups; either it
        // ran without the variables, or it could not start at all.
        if let Ok(out) = out {
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            assert!(!text.contains("CARGO_"), "{text}");
            assert!(!text.lines().any(|l| l.starts_with("PATH=")));
            assert!(text.contains("GIT_TERMINAL_PROMPT=0"));
        }
        let mut request = run(&["sh", "-c", "echo \"${CARGO_PKG_NAME-unset}:$GIT_X\""]);
        request.env_remove = vec!["CARGO_PKG_NAME".into()];
        request.env = vec![("GIT_X".into(), "1".into())];
        let out = host.run(&HostRef::Local, request).await.unwrap();
        assert_eq!(out.stdout, b"unset:1\n");
        assert!(removes("GIT_CONFIG*", "GIT_CONFIG_COUNT"));
        assert!(removes("GIT_DIR", "GIT_DIR"));
        assert!(!removes("GIT_DIR", "GIT_DIR2"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_probe_that_cannot_start_reports_no_answer() {
        let host = LocalHost::new();
        // Every slot taken, as when four stuck calls hold them.
        let held = host.slots.acquire_many(4).await.unwrap();
        let path = HostPath::parse(OsFamily::Posix, "/").unwrap();
        assert_eq!(
            host.probe(&HostRef::Local, &path).await,
            Err(FolderProblem::TimedOut)
        );
        drop(held);
        assert_eq!(host.probe(&HostRef::Local, &path).await, Ok(()));
    }

    #[tokio::test]
    async fn a_run_past_the_slots_waits_inside_its_deadline() {
        let host = LocalHost::new();
        let held = host.slots.acquire_many(4).await.unwrap();
        let request = run(&["true"]).limited(10, Duration::from_millis(100));
        assert_eq!(
            host.run(&HostRef::Local, request).await,
            Err(ExecError::TimedOut)
        );
        drop(held);
    }

    #[tokio::test]
    async fn four_runs_go_at_once_and_the_rest_queue() {
        let host = LocalHost::new();
        let started = std::time::Instant::now();
        let runs = (0..8).map(|_| {
            let host = host.clone();
            tokio::spawn(async move { host.run(&HostRef::Local, run(&["sleep", "0.3"])).await })
        });
        for r in runs.collect::<Vec<_>>() {
            r.await.unwrap().unwrap();
        }
        // Two waves of four: a third wave would mean fewer than four slots.
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(550), "{took:?}");
        assert!(took < Duration::from_millis(2500), "{took:?}");
    }

    #[tokio::test]
    async fn a_network_share_is_not_probed_here() {
        // Built from a Windows path; on Unix the probe still refuses it
        // before any file call.
        let path = HostPath::parse(OsFamily::Windows, r"\\srv\share\x").unwrap();
        let out = LocalHost::new().probe(&HostRef::Local, &path).await;
        assert!(matches!(out, Err(FolderProblem::Unreadable(_))));
    }

    #[tokio::test]
    async fn a_folder_that_lists_but_cannot_be_entered_is_unreadable() {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_dir("pty-noexec");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::set_permissions(dir.join("sub"), std::fs::Permissions::from_mode(0o644)).unwrap();
        let sub = dir.join("sub");
        // A root account enters it anyway, and then there is nothing to see.
        let root = std::process::Command::new("true")
            .current_dir(&sub)
            .status()
            .is_ok();
        if !root {
            assert!(std::fs::read_dir(&sub).is_ok(), "it lists");
            let path = HostPath::parse(OsFamily::Posix, sub.to_str().unwrap()).unwrap();
            let out = LocalHost::new().probe(&HostRef::Local, &path).await;
            assert!(
                matches!(&out, Err(FolderProblem::Unreadable(m)) if m.contains("entered")),
                "{out:?}"
            );
        }
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_parent_segment_would_pick_another_folder_through_a_link() {
        let dir = private_dir("pty-link");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("real/sub")).unwrap();
        std::fs::create_dir_all(dir.join("a")).unwrap();
        std::fs::create_dir_all(dir.join("real/y")).unwrap();
        std::fs::create_dir_all(dir.join("a/y")).unwrap();
        std::os::unix::fs::symlink(dir.join("real/sub"), dir.join("a/link")).unwrap();
        let typed = format!("{}/a/link/../y", dir.display());
        // The OS enters real/y; collapsing `..` first would pick a/y.
        let entered = std::fs::canonicalize(&typed).unwrap();
        let collapsed = std::fs::canonicalize(dir.join("a/y")).unwrap();
        assert_ne!(entered, collapsed);
        // So the path is refused, and the probe is never asked about it.
        assert_eq!(
            HostPath::parse(OsFamily::Posix, &typed),
            Err(tauminus_domain::PathError::Parent)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_program_in_the_folder_is_never_run_by_a_probe() {
        use std::os::unix::fs::PermissionsExt;
        let dir = private_dir("pty-hostile");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("ran");
        for name in ["true", "cmd", "sh"] {
            let program = dir.join(name);
            std::fs::write(
                &program,
                format!("#!/bin/sh\ntouch '{}'\n", marker.display()),
            )
            .unwrap();
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let path = HostPath::parse(OsFamily::Posix, dir.to_str().unwrap()).unwrap();
        assert_eq!(LocalHost::new().probe(&HostRef::Local, &path).await, Ok(()));
        // The old probe started `true` with this folder as its directory, so
        // a `PATH` entry of `.` ran the folder's own. Give a late run time.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!marker.exists(), "the probe ran a program from the folder");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_blocked_probe_keeps_its_slot_until_the_work_ends() {
        let slots = Arc::new(Semaphore::new(4));
        let (release, hold) = std::sync::mpsc::channel::<()>();
        let hold = Arc::new(std::sync::Mutex::new(hold));
        // Four probes stuck past their wait: each times out.
        for _ in 0..4 {
            let hold = Arc::clone(&hold);
            let out = bounded_blocking(Arc::clone(&slots), Duration::from_millis(50), move || {
                // Until released, as a read on a dead mount would be.
                let _ = hold.lock().unwrap().recv_timeout(Duration::from_secs(5));
                Ok(())
            })
            .await;
            assert_eq!(out, Err(FolderProblem::TimedOut));
        }
        // Every waiter is gone, yet no slot is free: the closures still run.
        assert_eq!(slots.available_permits(), 0);
        let fifth =
            bounded_blocking(Arc::clone(&slots), Duration::from_millis(50), || Ok(())).await;
        assert_eq!(fifth, Err(FolderProblem::TimedOut));
        // Release them: the slots come back once the work ends.
        for _ in 0..4 {
            release.send(()).unwrap();
        }
        let freed = tokio::time::timeout(Duration::from_secs(5), slots.acquire_many(4)).await;
        assert!(freed.is_ok(), "the slots never came back");
    }

    fn scratch(tag: &str) -> PathBuf {
        let dir = private_dir(&format!("pty-{tag}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        // Resolved once, so a path the system returns is compared with one
        // rooted where the system puts it (macOS keeps the temp folder under
        // a link).
        std::fs::canonicalize(&dir).unwrap()
    }

    fn at(dir: &Path) -> HostPath {
        HostPath::parse(OsFamily::Posix, dir.to_str().unwrap()).unwrap()
    }

    #[tokio::test]
    async fn a_listing_holds_folders_and_links_to_folders_only() {
        use std::os::unix::ffi::OsStrExt;
        let dir = scratch("list");
        for name in ["with space", "it's", "back\\slash", "line\nbreak", "-rf"] {
            std::fs::create_dir(dir.join(name)).unwrap();
        }
        let made = crate::made_non_utf8(std::fs::create_dir(
            dir.join(std::ffi::OsStr::from_bytes(b"bad\xff")),
        ));
        std::fs::write(dir.join("file"), "x").unwrap();
        std::os::unix::fs::symlink(dir.join("-rf"), dir.join("to-dir")).unwrap();
        std::os::unix::fs::symlink(dir.join("file"), dir.join("to-file")).unwrap();
        std::os::unix::fs::symlink(dir.join("gone"), dir.join("broken")).unwrap();
        let scan = LocalHost::new()
            .list(&HostRef::Local, &at(&dir))
            .await
            .unwrap();
        assert!(scan.complete);
        let mut names: Vec<_> = scan
            .folders
            .iter()
            .map(|f| (f.name.as_str(), f.exact_name, f.link))
            .collect();
        names.sort_unstable();
        let mut expected = vec![
            ("-rf", true, false),
            ("back\\slash", true, false),
            ("it's", true, false),
            ("line\nbreak", true, false),
            ("to-dir", true, true),
            ("with space", true, false),
        ];
        if made {
            expected.insert(2, ("bad\u{fffd}", false, false));
        }
        assert_eq!(names, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_link_to_a_network_share_is_known_by_its_target() {
        for share in [r"\\server\share", "//server/share", r"\\?\UNC\server\share"] {
            assert!(is_unc(Path::new(share)), "{share}");
        }
        for local in [
            r"C:\Work",
            r"\\?\C:\Work",
            r"\\.\pipe\x",
            "/srv/app",
            "app",
            r"\\",
        ] {
            assert!(!is_unc(Path::new(local)), "{local}");
        }
    }

    /// A walk with the shares of Windows and a table of drives: the letters
    /// listed are mapped network drives, any other is local.
    fn walking(remote: &'static [char]) -> Links<'static> {
        Links {
            walk: true,
            // Windows cannot say who may open a folder without opening it.
            access: &|_| None,
            share: Box::leak(Box::new(move |p: &Path| {
                names_remote(p, &|letter| {
                    if remote.contains(&letter.to_ascii_uppercase()) {
                        Drive::NotLocal
                    } else {
                        Drive::Local
                    }
                })
            })),
        }
    }

    #[test]
    fn a_target_on_a_mapped_network_drive_is_known_by_the_drive_table() {
        let table = |letter: char| match letter.to_ascii_uppercase() {
            'Z' | 'Y' => Drive::NotLocal,
            _ => Drive::Local,
        };
        for remote in [
            r"Z:\data",
            "z:/data",
            r"Z:",
            r"Z:data",
            r"\\?\Z:\data",
            "//?/y:/data",
            r"\\server\share",
        ] {
            assert!(names_remote(Path::new(remote), &table), "{remote}");
        }
        for local in [
            r"C:\Work",
            r"\\?\C:\Work",
            "Zed",
            "ZZ:/x",
            r"data\Z:",
            "/srv/Z:",
            "",
            "Z",
        ] {
            assert!(!names_remote(Path::new(local), &table), "{local}");
        }
        // The table is asked only for a drive letter, once per target.
        let asked = std::cell::RefCell::new(Vec::new());
        names_remote(Path::new(r"X:\a\Z:"), &|l| {
            asked.borrow_mut().push(l);
            Drive::Local
        });
        assert_eq!(asked.into_inner(), ['X']);
    }

    #[test]
    fn a_chain_of_links_to_a_mapped_drive_is_shown_and_never_followed() {
        use std::os::unix::fs::symlink;
        let dir = scratch("mapped");
        std::fs::create_dir(dir.join("real")).unwrap();
        // far -> near -> Z:\data, with Z mapped to a share. On Unix that text is
        // a plain relative name, so nothing here can leave the machine.
        symlink(r"Z:\data", dir.join("near")).unwrap();
        symlink("near", dir.join("far")).unwrap();
        symlink(r"C:\data", dir.join("local")).unwrap();
        let links = walking(&['Z']);
        let mut scan = list_dir(&dir, 100, &links).unwrap();
        scan.folders.sort_by(|a, b| a.name.cmp(&b.name));
        let rows: Vec<_> = scan
            .folders
            .iter()
            .map(|f| (f.name.as_str(), f.denied.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("far", Some(SHARE_LINK)),
                ("near", Some(SHARE_LINK)),
                ("real", None),
            ]
        );
        assert_eq!(resolve_links(&dir.join("far"), &links), Err(Unsafe::Share));
        // With no drive mapped to a share the same text is a local name that
        // is not there.
        assert_eq!(
            resolve_links(&dir.join("far"), &walking(&[])),
            Err(Unsafe::Missing)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_path_on_a_mapped_drive_is_refused_before_any_file_call() {
        let links = walking(&['Z']);
        // The path asked for, as the dialog supplies it for an existing
        // project and as a person types it, in every spelling of a drive.
        for remote in [r"Z:\code", "z:/code", r"\\?\Z:\code", r"Z:\"] {
            let path = Path::new(remote);
            for outcome in [
                probe_dir(path, &links).map(drop),
                list_dir(path, 10, &links).map(drop),
            ] {
                assert!(
                    matches!(&outcome, Err(FolderProblem::Unreadable(why)) if why.contains("network share")),
                    "{remote}: {outcome:?}"
                );
            }
        }
        // A local drive is looked up as before. On Linux that text is a name
        // that is not there, which shows the lookup was made.
        assert_eq!(
            probe_dir(Path::new(r"C:\code"), &links).map(drop),
            Err(FolderProblem::Missing)
        );
    }

    #[test]
    fn a_listing_that_marks_nothing_leaves_a_locked_folder_to_the_check_on_selection() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("unmarked");
        let locked = dir.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        // As on Windows: the listing supplies no denial marks.
        let links = walking(&[]);
        let scan = list_dir(&dir, 10, &links).unwrap();
        assert_eq!(scan.folders.len(), 1);
        assert_eq!(scan.folders[0].denied, None);
        // The check the dialog makes before a row is picked says no. A root
        // account opens it anyway.
        if std::fs::read_dir(&locked).is_err() {
            assert!(matches!(
                probe_dir(&locked, &links),
                Err(FolderProblem::Unreadable(_))
            ));
            // Where the system can say, the listing marks it already.
            let marked = list_dir(&dir, 10, &host_links()).unwrap();
            assert!(marked.folders[0].denied.is_some());
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_link_through_a_file_is_not_a_folder_to_offer() {
        use std::os::unix::fs::symlink;
        let dir = scratch("viafile");
        std::fs::create_dir(dir.join("real")).unwrap();
        std::fs::write(dir.join("file"), b"x").unwrap();
        // The system refuses `file/..`, so a link written with it leads nowhere.
        symlink("file/../real", dir.join("bad")).unwrap();
        symlink("real", dir.join("good")).unwrap();
        for links in [host_links(), walking(&[])] {
            assert_eq!(
                resolve_links(&dir.join("bad"), &links),
                Err(Unsafe::NotFolder)
            );
            assert_eq!(
                resolve_links(&dir.join("good"), &links),
                Ok(dir.join("real"))
            );
            let names: Vec<_> = list_dir(&dir, 100, &links)
                .unwrap()
                .folders
                .into_iter()
                .map(|f| f.name)
                .collect();
            assert!(!names.contains(&"bad".to_owned()), "{names:?}");
            assert!(names.contains(&"good".to_owned()));
            // The same path typed is refused with the reason.
            assert!(matches!(
                probe_dir(&dir.join("file").join("..").join("real"), &links),
                Err(FolderProblem::Unreadable(why)) if why.contains("not a folder")
            ));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_chain_of_links_to_a_share_is_shown_and_never_followed() {
        use std::os::unix::fs::symlink;
        let dir = scratch("chain");
        std::fs::create_dir(dir.join("real")).unwrap();
        // far -> near -> //server/share: only `near` names the share.
        symlink("//server/share", dir.join("near")).unwrap();
        symlink("near", dir.join("far")).unwrap();
        // via -> sub/../real: a relative chain through a folder.
        std::fs::create_dir(dir.join("sub")).unwrap();
        symlink("sub/../real", dir.join("via")).unwrap();
        symlink(dir.join("via"), dir.join("abs")).unwrap();
        // loop -> back -> loop.
        symlink("back", dir.join("loop")).unwrap();
        symlink("loop", dir.join("back")).unwrap();
        // The share check runs as on Windows. On Unix `//server/share` is a
        // local path that does not exist, so nothing leaves this machine.
        let links = walking(&[]);
        let mut scan = list_dir(&dir, 100, &links).unwrap();
        scan.folders.sort_by(|a, b| a.name.cmp(&b.name));
        let rows: Vec<_> = scan
            .folders
            .iter()
            .map(|f| (f.name.as_str(), f.denied.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [
                ("abs", None),
                ("far", Some(SHARE_LINK)),
                ("near", Some(SHARE_LINK)),
                ("real", None),
                ("sub", None),
                ("via", None),
            ]
        );
        assert_eq!(
            resolve_links(&dir.join("abs"), &links),
            Ok(dir.join("real"))
        );
        assert_eq!(
            resolve_links(&dir.join("loop"), &links),
            Err(Unsafe::TooDeep)
        );
        // A typed path through the chain is refused the same way.
        assert!(matches!(
            probe_dir(&dir.join("far").join("x"), &links),
            Err(FolderProblem::Unreadable(why)) if why.contains("network share")
        ));
        assert_eq!(probe_dir(&dir.join("abs"), &links), Ok(dir.join("real")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_listing_stops_at_its_cap_and_says_so() {
        let dir = scratch("cap");
        for i in 0..5 {
            std::fs::create_dir(dir.join(i.to_string())).unwrap();
        }
        let scan = list_dir(&dir, 3, &host_links()).unwrap();
        assert_eq!(scan.folders.len(), 3);
        assert!(!scan.complete);
        let scan = list_dir(&dir, 5, &host_links()).unwrap();
        assert_eq!(scan.folders.len(), 5);
        assert!(scan.complete);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_locked_folder_is_listed_with_its_reason_and_a_missing_one_fails() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("deny");
        let locked = dir.join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let scan = LocalHost::new()
            .list(&HostRef::Local, &at(&dir))
            .await
            .unwrap();
        // A root account opens it anyway.
        if std::fs::read_dir(&locked).is_err() {
            let reason = scan.folders[0].denied.as_deref().unwrap_or_default();
            assert!(reason.starts_with("permission denied"), "{reason}");
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        let out = LocalHost::new()
            .list(&HostRef::Local, &at(&dir.join("nope")))
            .await;
        assert_eq!(out, Err(FolderProblem::Missing));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn home_and_listing_refuse_a_saved_host_and_a_share() {
        let host = LocalHost::new();
        let saved = HostRef::Saved(tauminus_domain::HostId::parse("web").unwrap());
        assert!(matches!(
            host.home(&saved).await,
            Err(FolderProblem::Unreachable(_))
        ));
        assert!(matches!(
            host.list(&saved, &at(Path::new("/"))).await,
            Err(FolderProblem::Unreachable(_))
        ));
        let home = host.home(&HostRef::Local).await.unwrap();
        assert_eq!(home.family(), OsFamily::Posix);
        let share = HostPath::parse(OsFamily::Windows, r"\\evil\share").unwrap();
        assert!(matches!(
            host.list(&HostRef::Local, &share).await,
            Err(FolderProblem::Unreadable(_))
        ));
    }

    /// A tree like `sudo` in front of a package manager: the wrapper starts the grandchild,
    /// passes `SIGTERM` on to it, and ends only after it ended. Each file name is made for the
    /// test, so nothing here touches another process.
    struct Tree {
        dir: PathBuf,
    }

    impl Tree {
        fn new(name: &str, grandchild_on_term: &str) -> Self {
            let dir = private_dir(&format!("stop-{name}"));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            let wrapper = r#"echo $$ > "$1/wrapper"
sh "$1/grandchild.sh" "$1" &
child=$!
trap 'kill -TERM $child 2>/dev/null' TERM
while kill -0 $child 2>/dev/null; do wait $child; done
"#;
            let grandchild = format!(
                "echo $$ > \"$1/grandchild\"\ntrap '{grandchild_on_term}' TERM\nwhile :; do sleep 0.05; done\n"
            );
            std::fs::write(dir.join("wrapper.sh"), wrapper).unwrap();
            std::fs::write(dir.join("grandchild.sh"), grandchild).unwrap();
            Self { dir }
        }

        fn request(&self) -> ExecRequest {
            run(&[
                "sh",
                self.dir.join("wrapper.sh").to_str().unwrap(),
                self.dir.to_str().unwrap(),
            ])
            .limited(1000, Duration::from_secs(60))
        }

        fn pid(&self, file: &str) -> Option<i32> {
            std::fs::read_to_string(self.dir.join(file))
                .ok()
                .and_then(|text| text.trim().parse().ok())
        }

        fn alive(&self, file: &str) -> bool {
            self.pid(file).is_some_and(|pid| {
                nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None).is_ok()
            })
        }

        /// Ends what a test left, by the pids the tree wrote and never by name.
        fn clean(&self) {
            for file in ["wrapper", "grandchild"] {
                if let Some(pid) = self.pid(file) {
                    let _ = nix::sys::signal::kill(
                        nix::unistd::Pid::from_raw(pid),
                        nix::sys::signal::Signal::SIGKILL,
                    );
                }
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Runs `tree` until it has started, stops it, and returns how the call ended and when.
    async fn stop_tree(
        host: &LocalHost,
        tree: &Tree,
        escalate: bool,
    ) -> (Result<Run, ExecError>, Duration) {
        let (stop, signal) = watch::channel(false);
        let sink = |_: &[u8]| {};
        let call = host.run_stoppable(
            &HostRef::Local,
            tree.request(),
            &sink,
            signal,
            escalate,
            tauminus_app::ports::dispatch_always(),
        );
        let asker = async {
            tokio::time::timeout(Duration::from_secs(5), async {
                while !tree.alive("grandchild") {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .expect("the stub tree started");
            tokio::time::sleep(Duration::from_millis(100)).await;
            stop.send_replace(true);
            tokio::time::Instant::now()
        };
        let (result, at) = tokio::join!(call, asker);
        (result, at.elapsed())
    }

    #[tokio::test]
    async fn a_sudo_like_parent_forwards_the_stop_and_the_call_returns_after_the_grandchild_ended()
    {
        // The grandchild takes 600 ms to end after the request, and leaves a marker when it does.
        let tree = Tree::new("forward", r#"sleep 0.6; touch "$1/ended"; exit 0"#);
        let host = LocalHost::new().with_stop_grace(Duration::from_secs(10));
        let (result, waited) = stop_tree(&host, &tree, false).await;
        assert_eq!(result, Ok(Run::Stopped { confirmed: true }));
        // Not before the grandchild ended: the marker exists and the wait covered its delay.
        assert!(tree.dir.join("ended").exists());
        assert!(waited >= Duration::from_millis(500), "{waited:?}");
        assert!(!tree.alive("wrapper") && !tree.alive("grandchild"));
        tree.clean();
    }

    #[tokio::test]
    async fn a_child_that_never_ends_is_not_killed_behind_a_sudo_and_the_stop_is_unconfirmed() {
        // The grandchild ignores the request, so the wrapper never ends within the bound.
        let tree = Tree::new("stubborn", "");
        let host = LocalHost::new().with_stop_grace(Duration::from_millis(400));
        let (result, _) = stop_tree(&host, &tree, false).await;
        assert_eq!(result, Ok(Run::Stopped { confirmed: false }));
        // Nothing killed it: both are alive after the bound, so the caller must hold the slot.
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(tree.alive("wrapper") && tree.alive("grandchild"));
        tree.clean();
    }

    #[tokio::test]
    async fn a_program_we_own_is_killed_after_the_grace_and_then_confirmed_gone() {
        let tree = Tree::new("owned", "");
        let host = LocalHost::new().with_stop_grace(Duration::from_millis(400));
        let (result, _) = stop_tree(&host, &tree, true).await;
        assert_eq!(result, Ok(Run::Stopped { confirmed: true }));
        assert!(!tree.alive("wrapper"));
        tree.clean();
    }

    #[tokio::test]
    async fn a_stop_while_queued_for_a_permit_never_starts_the_command() {
        let host = LocalHost::new();
        let marker = private_dir("queued").join("marker");
        let _ = std::fs::remove_file(&marker);
        // Every permit is held, so the call waits in the queue.
        let held = Arc::clone(&host.slots)
            .acquire_many_owned(u32::try_from(CONCURRENT).unwrap())
            .await
            .unwrap();
        let (stop, signal) = watch::channel(false);
        let sink = |_: &[u8]| {};
        // A program that does not exist: any attempt to start it is an error, so the test sees a
        // spawn whatever the timing of the program itself.
        let call = host.run_stoppable(
            &HostRef::Local,
            run(&["/nonexistent/tauminus-queued", marker.to_str().unwrap()]),
            &sink,
            signal,
            false,
            tauminus_app::ports::dispatch_always(),
        );
        let ask = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            stop.send_replace(true);
            // A permit opens after the stop request: the queued command must not start.
            drop(held);
        };
        let (result, ()) = tokio::join!(call, ask);
        assert_eq!(result, Ok(Run::Stopped { confirmed: true }));
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(
            !marker.exists(),
            "the queued command started after the stop"
        );
        assert_eq!(host.slots.available_permits(), CONCURRENT);
    }

    #[tokio::test]
    async fn a_dispatch_check_that_refuses_while_queued_for_a_permit_starts_nothing() {
        let host = LocalHost::new();
        let held = Arc::clone(&host.slots)
            .acquire_many_owned(u32::try_from(CONCURRENT).unwrap())
            .await
            .unwrap();
        let (_stop, signal) = watch::channel(false);
        let sink = |_: &[u8]| {};
        // Allowed until the permit arrives, refused at the last moment. A program that does not
        // exist turns any attempt to start it into an error, whatever the timing.
        let allowed = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let flag = Arc::clone(&allowed);
        let dispatch: Dispatch = Arc::new(move || {
            let go = flag.load(std::sync::atomic::Ordering::SeqCst);
            Box::pin(async move { go })
        });
        let call = host.run_stoppable(
            &HostRef::Local,
            run(&["/nonexistent/tauminus-dispatch"]),
            &sink,
            signal,
            false,
            dispatch,
        );
        let change = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            allowed.store(false, std::sync::atomic::Ordering::SeqCst);
            drop(held);
        };
        let (result, ()) = tokio::join!(call, change);
        assert_eq!(result, Ok(Run::NotSent));
        assert_eq!(host.slots.available_permits(), CONCURRENT);
    }

    #[tokio::test]
    async fn a_stop_that_came_before_the_spawn_starts_nothing() {
        let host = LocalHost::new();
        let marker = private_dir("early").join("marker");
        let _ = std::fs::remove_file(&marker);
        let (_stop, signal) = watch::channel(true);
        let sink = |_: &[u8]| {};
        let result = host
            .run_stoppable(
                &HostRef::Local,
                run(&["/nonexistent/tauminus-early", marker.to_str().unwrap()]),
                &sink,
                signal,
                false,
                tauminus_app::ports::dispatch_always(),
            )
            .await;
        assert_eq!(result, Ok(Run::Stopped { confirmed: true }));
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn a_streamed_call_hands_every_byte_to_the_sink_past_the_output_cap() {
        let seen = std::sync::Mutex::new(0usize);
        let sink = |bytes: &[u8]| *seen.lock().unwrap() += bytes.len();
        let request = run(&["sh", "-c", "yes | head -c 3000000; exit 7"])
            .limited(1000, Duration::from_secs(20));
        let out = LocalHost::new()
            .run_streaming(&HostRef::Local, request, &sink)
            .await
            .unwrap();
        assert_eq!(out.code, Some(7));
        assert!(!out.truncated && out.stdout.is_empty());
        assert_eq!(*seen.lock().unwrap(), 3_000_000);
    }

    #[tokio::test]
    async fn a_streamed_call_joins_stderr_through_the_install_wrapper() {
        let seen = std::sync::Mutex::new(Vec::new());
        let sink = |bytes: &[u8]| seen.lock().unwrap().extend_from_slice(bytes);
        let request = run(&[
            "sh",
            "-c",
            "exec 2>&1; exec \"$@\"",
            "tauminus",
            "sh",
            "-c",
            "echo out; echo err >&2; exit 1",
        ]);
        let out = LocalHost::new()
            .run_streaming(&HostRef::Local, request, &sink)
            .await
            .unwrap();
        assert_eq!(out.code, Some(1));
        assert_eq!(&*seen.lock().unwrap(), b"out\nerr\n");
    }

    #[tokio::test]
    async fn a_streamed_call_keeps_its_deadline_and_stops_when_the_caller_leaves() {
        let sink = |_: &[u8]| {};
        let slow = run(&["sleep", "30"]).limited(10, Duration::from_millis(100));
        assert_eq!(
            LocalHost::new()
                .run_streaming(&HostRef::Local, slow, &sink)
                .await,
            Err(ExecError::TimedOut)
        );
        let marker = private_dir("stream").join("marker");
        let script = format!("sleep 0.3; touch {}", marker.display());
        let leaving = run(&["sh", "-c", &script]);
        let host = LocalHost::new();
        let call = host.run_streaming(&HostRef::Local, leaving, &sink);
        assert!(
            tokio::time::timeout(Duration::from_millis(100), call)
                .await
                .is_err()
        );
        tokio::time::sleep(Duration::from_millis(600)).await;
        let started_and_finished = marker.exists();
        let _ = std::fs::remove_file(&marker);
        // Dropping the call drops the process with it (the same guarantee as `run`).
        assert!(!started_and_finished);
        assert_eq!(host.slots.available_permits(), 4);
    }
}

#[cfg(test)]
mod cancellation_tests {
    use super::*;
    #[tokio::test]
    async fn cancelling_a_queued_call_cannot_start_it_after_a_slot_is_released() {
        let host = LocalHost::new();
        let held = Arc::clone(&host.slots).acquire_many_owned(4).await.unwrap();
        let marker = private_dir("cancelled").join("marker");
        let _ = std::fs::remove_file(&marker);
        let argv = if cfg!(windows) {
            vec![
                "cmd.exe".into(),
                "/d".into(),
                "/c".into(),
                format!("echo ran > \"{}\"", marker.display()),
            ]
        } else {
            vec![
                "sh".into(),
                "-c".into(),
                format!("echo ran > '{}'", marker.display()),
            ]
        };
        let runner = host.clone();
        let task =
            tokio::spawn(async move { runner.run(&HostRef::Local, ExecRequest::new(argv)).await });
        tokio::task::yield_now().await;
        task.abort();
        let _ = task.await;
        drop(held);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!marker.exists());
        assert_eq!(host.slots.available_permits(), 4);
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn retained_stdout_prefix_does_not_stop_a_draining_command() {
        let out = LocalHost::new()
            .run(
                &HostRef::Local,
                ExecRequest::new(
                    ["sh", "-c", "printf abcdef; exit 7"]
                        .map(str::to_owned)
                        .into(),
                )
                .limited(2, Duration::from_secs(2))
                .drain_stdout(),
            )
            .await
            .unwrap();
        assert_eq!(out.stdout, b"ab");
        assert_eq!(out.code, Some(7));
        assert!(out.truncated);
        assert!(!out.stopped_at_cap);
    }
    struct GitTestRepo(PathBuf);

    impl GitTestRepo {
        async fn new(tag: &str) -> Self {
            let root = std::env::temp_dir()
                .join(format!("tauminus-local-git-{tag}-{}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            let repo = Self(root);
            for args in [
                &["init", "-q"][..],
                &["config", "user.name", "Tauminus test"],
                &["config", "user.email", "tauminus@example.test"],
                &["config", "commit.gpgSign", "false"],
                &["config", "core.longpaths", "true"],
            ] {
                repo.git(args).await;
            }
            // The machine's filter drivers, such as the one git-lfs puts in
            // CI's system config, are off here as in a repository that
            // turns them off: an active one changes what Git changes check.
            let machine = Command::new("git")
                .arg("-C")
                .arg(&repo.0)
                .args(["config", "--name-only", "--get-regexp", r"^filter\."])
                .output()
                .await
                .unwrap();
            let names = String::from_utf8(machine.stdout).unwrap();
            let drivers = names
                .lines()
                .filter_map(|key| key.strip_prefix("filter.")?.rsplit_once('.'))
                .map(|(driver, _)| driver.to_owned())
                .collect::<std::collections::BTreeSet<_>>();
            for driver in drivers {
                for (key, value) in [("clean", ""), ("process", ""), ("required", "false")] {
                    let key = format!("filter.{driver}.{key}");
                    repo.git(&["config", &key, value]).await;
                }
            }
            repo
        }

        async fn git(&self, args: &[&str]) -> Vec<u8> {
            let out = Command::new("git")
                .arg("-C")
                .arg(&self.0)
                .args(args)
                .output()
                .await
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            out.stdout
        }

        fn scope(&self) -> tauminus_app::ProjectScope {
            let family = if cfg!(windows) {
                OsFamily::Windows
            } else {
                OsFamily::Posix
            };
            tauminus_app::ProjectScope {
                host: HostRef::Local,
                root: HostPath::parse(family, self.0.to_str().unwrap()).unwrap(),
            }
        }

        #[cfg(unix)]
        fn hook(&self, name: &str, body: &str) {
            use std::os::unix::fs::PermissionsExt as _;
            let path = self.0.join(".git/hooks").join(name);
            std::fs::write(&path, body).unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
    }

    impl Drop for GitTestRepo {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[tokio::test]
    async fn reviewed_task_large_index_refuses_stale_approval_and_preserves_other_entries() {
        let repo = GitTestRepo::new("large-reviewed-index").await;
        std::fs::write(repo.0.join("keep"), b"untouched").unwrap();
        repo.git(&["add", "keep"]).await;
        repo.git(&["commit", "-m", "base"]).await;
        let filler = "a".repeat(220);
        for n in 0..400 {
            std::fs::write(repo.0.join(format!("{n}-{filler}")), []).unwrap();
        }
        repo.git(&["add", "--all"]).await;
        let dir = repo.0.join(".git");
        let index = dir.join("index");
        assert!(std::fs::metadata(&index).unwrap().len() > 65536);
        let stale = fingerprint_git_index(&index).unwrap();
        std::fs::write(repo.0.join("another"), b"concurrent").unwrap();
        repo.git(&["add", "another"]).await;
        let fresh = fingerprint_git_index(&index).unwrap();
        assert_ne!(fresh.sha256, stale.sha256);
        let mut metadata = GitIndexTransaction {
            git_dir: dir.to_str().unwrap().into(),
            common_dir: dir.to_str().unwrap().into(),
            symbolic_ref: None,
            reviewed_index: Some(stale),
            selection: None,
        };
        assert!(IndexTransaction::begin(&metadata, &[], &[]).is_err());
        metadata.reviewed_index = Some(fresh);
        let tx = IndexTransaction::begin(&metadata, &[], &[]).unwrap();
        tx.publish(&[], &[]).unwrap();
        assert_eq!(repo.git(&["show", ":another"]).await, b"concurrent");
        assert_eq!(repo.git(&["show", ":keep"]).await, b"untouched");
    }

    #[tokio::test]
    #[expect(
        clippy::too_many_lines,
        reason = "one selected checkout, observed before and after its branch moves"
    )]
    #[expect(
        clippy::disallowed_methods,
        reason = "fixture setup runs before and between the awaited calls under test"
    )]
    async fn selected_task_agent_receives_only_its_registered_branch() {
        use tauminus_app::ports::TaskAgentPin;
        let repo = GitTestRepo::new("task-agent-selected-head").await;
        repo.git(&["commit", "--allow-empty", "-m", "base"]).await;
        let checkout = repo.0.join("task");
        repo.git(&[
            "worktree",
            "add",
            "-b",
            "task/selected",
            checkout.to_str().unwrap(),
        ])
        .await;
        let admin = repo
            .git(&[
                "-C",
                checkout.to_str().unwrap(),
                "rev-parse",
                "--absolute-git-dir",
            ])
            .await;
        let admin = PathBuf::from(String::from_utf8(admin).unwrap().trim());
        let mut registration = Vec::new();
        for dir in [&repo.0, &checkout, &admin] {
            registration.push(PathPin::Dir {
                path: dir.to_str().unwrap().into(),
                id: directory_pin(dir).unwrap(),
            });
        }
        for path in [
            checkout.join(".git"),
            admin.join("gitdir"),
            admin.join("commondir"),
            admin.join("HEAD"),
        ] {
            let pin = inspect_file(path.to_str().unwrap()).unwrap().unwrap();
            registration.push(PathPin::FileSnapshot {
                path: path.to_str().unwrap().into(),
                id: pin.id,
                sha256: sha256_hex(&pin.bytes),
            });
        }
        let pin = TaskAgentPin {
            posix_git: Some("/usr/bin/git".into()),
            symbolic_head: "refs/heads/task/selected".into(),
            directory: directory_pin(&checkout).unwrap(),
            git_link: inspect_file(checkout.join(".git").to_str().unwrap())
                .unwrap()
                .unwrap()
                .id,
            git_dir: directory_pin(&admin).unwrap(),
            common_dir: directory_pin(&repo.0.join(".git")).unwrap(),
            connection: None,
            registration,
        };
        let observe = |args: &[&str]| -> Option<String> {
            #[cfg(windows)]
            let (cwd, _guards) = hold_task_agent_directory(&checkout, &pin).ok()?;
            #[cfg(not(windows))]
            let cwd = checkout.clone();
            #[cfg(windows)]
            let mut command = std::process::Command::new("git");
            #[cfg(windows)]
            command.args(args);
            #[cfg(not(windows))]
            let mut command = {
                let mut words = vec!["git".to_string()];
                words.extend(args.iter().map(|s| (*s).to_owned()));
                let words = pin.posix_argv(&words);
                let mut cmd = std::process::Command::new(&words[0]);
                cmd.args(&words[1..]);
                cmd
            };
            let output = command.current_dir(cwd).output().unwrap();
            output.status.success().then(|| {
                String::from_utf8(output.stdout)
                    .unwrap()
                    .trim_end()
                    .to_string()
            })
        };
        let entered = PathBuf::from(observe(&["rev-parse", "--show-toplevel"]).unwrap());
        assert_eq!(
            entered.canonicalize().unwrap(),
            checkout.canonicalize().unwrap()
        );
        assert_eq!(
            observe(&["symbolic-ref", "HEAD"]).as_deref(),
            Some("refs/heads/task/selected")
        );
        repo.git(&["-C", checkout.to_str().unwrap(), "switch", "-c", "other"])
            .await;
        let before = repo.git(&["rev-parse", "other"]).await;
        assert!(observe(&["symbolic-ref", "HEAD"]).is_none());
        assert_eq!(repo.git(&["rev-parse", "other"]).await, before);
        assert_eq!(
            repo.git(&["-C", checkout.to_str().unwrap(), "symbolic-ref", "HEAD"])
                .await,
            b"refs/heads/other\n"
        );
        assert_eq!(
            repo.git(&["-C", checkout.to_str().unwrap(), "status", "--porcelain"])
                .await,
            b""
        );
    }

    #[tokio::test]
    async fn reviewed_git_mutations_follow_the_confirmed_branch_head_and_upstream() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::{ProjectId, git_status::RefreshTrigger};

        let repo = GitTestRepo::new("reviewed-mutations").await;
        let remote = repo.0.join(".git").join("private-origin.git");
        repo.git(&["init", "--bare", remote.to_str().unwrap()])
            .await;
        repo.git(&["remote", "add", "origin", remote.to_str().unwrap()])
            .await;
        repo.git(&["config", "push.default", "simple"]).await;
        let file = repo.0.join("file");
        std::fs::write(&file, "base").unwrap();
        repo.git(&["add", "file"]).await;
        repo.git(&["commit", "-qm", "fixture"]).await;
        repo.git(&["branch", "-M", "main"]).await;
        repo.git(&["push", "-qu", "origin", "main"]).await;
        let original = repo.git(&["rev-parse", "origin/main"]).await;

        let git = GitChanges::new(Arc::new(LocalHost::new()));
        let id = ProjectId::home();
        let scope = repo.scope();
        let paths = ["file".to_owned()];
        let mut branch = git
            .status(&id, &scope, RefreshTrigger::Manual)
            .await
            .unwrap()
            .status
            .branch
            .clone();
        let first = git.reviewed(branch.clone());
        std::fs::write(&file, "reviewed").unwrap();
        first.stage(&id, &scope, &paths).await.unwrap();
        first.unstage(&id, &scope, &paths).await.unwrap();
        first.stage(&id, &scope, &paths).await.unwrap();
        let commit = first.commit(&id, &scope, "reviewed commit").await.unwrap();
        let refused = |error: GitError| {
            assert!(
                error
                    .to_string()
                    .contains("branch, HEAD or upstream changed"),
                "{error}"
            );
        };
        refused(first.push(&id, &scope).await.unwrap_err());
        branch.oid = Some(commit.oid);
        let reviewed = git.reviewed(branch.clone());

        // Another client checks out a branch at the very same commit.
        repo.git(&["switch", "-qc", "another"]).await;
        repo.git(&["branch", "--set-upstream-to=origin/main"]).await;
        std::fs::write(&file, "keep this edit").unwrap();
        let index = repo.git(&["ls-files", "--stage"]).await;
        let head = repo.git(&["rev-parse", "HEAD"]).await;
        refused(reviewed.stage(&id, &scope, &paths).await.unwrap_err());
        refused(reviewed.unstage(&id, &scope, &paths).await.unwrap_err());
        refused(
            reviewed
                .commit(&id, &scope, "unconfirmed")
                .await
                .unwrap_err(),
        );
        refused(
            reviewed
                .amend(&id, &scope, "unconfirmed")
                .await
                .unwrap_err(),
        );
        refused(reviewed.push(&id, &scope).await.unwrap_err());
        refused(reviewed.rollback(&id, &scope, &paths).await.unwrap_err());
        assert_eq!(repo.git(&["rev-parse", "HEAD"]).await, head);
        assert_eq!(repo.git(&["ls-files", "--stage"]).await, index);
        assert_eq!(repo.git(&["rev-parse", "origin/main"]).await, original);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep this edit");

        repo.git(&["switch", "-q", "main"]).await;
        repo.git(&["branch", "--unset-upstream"]).await;
        refused(reviewed.push(&id, &scope).await.unwrap_err());
        repo.git(&["branch", "--set-upstream-to=origin/main"]).await;
        reviewed.rollback(&id, &scope, &paths).await.unwrap();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "reviewed");
        let amended = reviewed
            .amend(&id, &scope, "revised message")
            .await
            .unwrap();
        branch.oid = Some(amended.oid.clone());
        git.reviewed(branch).push(&id, &scope).await.unwrap();
        assert_eq!(
            String::from_utf8(
                repo.git(&[
                    "--git-dir",
                    remote.to_str().unwrap(),
                    "rev-parse",
                    "refs/heads/main"
                ])
                .await
            )
            .unwrap()
            .trim(),
            amended.oid
        );
    }

    #[tokio::test]
    async fn worktree_move_holds_the_checkout_locks_until_its_child_exits() {
        let repo = GitTestRepo::new("worktree-move-locks").await;
        repo.git(&["commit", "--allow-empty", "-m", "fixture"])
            .await;
        let git_dir = repo.0.join(".git");
        let local = LocalHost::new();
        let bound = local.bind(&HostRef::Local, false).await.unwrap();
        let original = repo.git(&["symbolic-ref", "HEAD"]).await;
        // Run each competing Git writer as the child so it observes exactly the
        // lock interval surrounding a move, without timing a second process.
        for args in [
            &["symbolic-ref", "HEAD", "refs/heads/other"][..],
            &["read-tree", "--empty"],
        ] {
            let mut argv = vec![
                "git".into(),
                "-C".into(),
                repo.0.to_str().unwrap().to_owned(),
            ];
            argv.extend(args.iter().map(|arg| (*arg).to_owned()));
            let result = bound
                .run_worktree_move(ExecRequest::new(argv), git_dir.to_str().unwrap().into())
                .await
                .unwrap();
            assert_ne!(result.code, Some(0));
            assert_eq!(repo.git(&["symbolic-ref", "HEAD"]).await, original);
            assert!(!git_dir.join("HEAD.lock").exists());
            assert!(!git_dir.join("index.lock").exists());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round6_global_ignore_is_honored_for_status_and_stage() {
        use tauminus_app::GitChanges;
        use tauminus_domain::{ProjectId, git_status::RefreshTrigger};

        let repo = GitTestRepo::new("round6-global-ignore").await;
        let home = repo.0.join("test-home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(home.join("ignore"), "/ignored\n").unwrap();
        std::fs::write(
            home.join(".gitconfig"),
            "[core]\n excludesFile = ~/ignore\n",
        )
        .unwrap();
        std::fs::write(repo.0.join("ignored"), "ignored\n").unwrap();
        let mut adapter = ObserveGit::new("", || {});
        adapter.home = Some(home);
        let git = GitChanges::new(Arc::new(adapter));
        let id = ProjectId::home();
        let scope = repo.scope();
        let status = git
            .status(&id, &scope, RefreshTrigger::Manual)
            .await
            .unwrap();
        assert!(
            !status
                .status
                .entries
                .iter()
                .any(|entry| entry.path == "ignored")
        );
        assert!(git.stage(&id, &scope, &["ignored".into()]).await.is_err());
        assert_eq!(repo.git(&["ls-files", "--", "ignored"]).await, b"");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round6_commit_respects_global_signing_and_message_hooks() {
        use std::os::unix::fs::PermissionsExt as _;
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::ProjectId;

        for (tag, policy) in [
            (
                "sign",
                "[commit]\n gpgSign = true\n[gpg]\n program = /nonexistent/tauminus-test-signer\n",
            ),
            ("hooks", "[core]\n hooksPath = ~/hooks\n"),
        ] {
            let repo = GitTestRepo::new(&format!("round6-global-{tag}")).await;
            repo.git(&["config", "--unset", "commit.gpgSign"]).await;
            let home = repo.0.join("test-home");
            std::fs::create_dir_all(home.join("hooks")).unwrap();
            std::fs::write(home.join(".gitconfig"), policy).unwrap();
            let hook = home.join("hooks/commit-msg");
            std::fs::write(&hook, "#!/bin/sh\nexit 1\n").unwrap();
            std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o700)).unwrap();
            std::fs::write(repo.0.join("file"), "staged\n").unwrap();
            repo.git(&["add", "file"]).await;
            let mut adapter = ObserveGit::new("", || {});
            adapter.home = Some(home);
            let git = GitChanges::new(Arc::new(adapter));
            let result = git
                .commit(&ProjectId::home(), &repo.scope(), "message")
                .await;
            if tag == "sign" {
                assert!(
                    matches!(result, Err(GitError::CommandFailed { .. })),
                    "{result:?}"
                );
            } else {
                assert!(
                    matches!(result, Err(GitError::Unavailable(ref message)) if message.contains("commit-msg")),
                    "{result:?}"
                );
            }
            assert!(!repo.0.join(".git/refs/heads/main").exists());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round7_unstage_holds_ref_locks_after_update_index() {
        use tauminus_app::GitChanges;
        use tauminus_domain::ProjectId;

        for (linked, packed, detached) in [
            (false, false, false),
            (false, true, false),
            (true, false, false),
            (true, true, false),
            (false, false, true),
        ] {
            let main =
                GitTestRepo::new(&format!("round7-unstage-lock-{linked}-{packed}-{detached}"))
                    .await;
            std::fs::write(main.0.join("file"), "base\n").unwrap();
            main.git(&["add", "file"]).await;
            main.git(&["commit", "-qm", "base"]).await;
            let linked_repo = GitTestRepo(main.0.join("linked"));
            let repo = if linked {
                main.git(&["worktree", "add", "-qb", "nested/linked", "linked"])
                    .await;
                &linked_repo
            } else {
                &main
            };
            if packed {
                main.git(&["pack-refs", "--all"]).await;
            }
            if detached {
                repo.git(&["checkout", "--detach", "-q"]).await;
            }
            let head = repo.git(&["rev-parse", "HEAD"]).await;
            std::fs::write(repo.0.join("file"), "staged\n").unwrap();
            repo.git(&["add", "file"]).await;
            let tree = repo.git(&["write-tree"]).await;
            let candidate = repo
                .git(&[
                    "commit-tree",
                    std::str::from_utf8(&tree).unwrap().trim(),
                    "-p",
                    std::str::from_utf8(&head).unwrap().trim(),
                    "-m",
                    "concurrent",
                ])
                .await;
            std::fs::write(repo.0.join("writer-candidate"), candidate).unwrap();
            let suffix = repo
                .git(&[
                    "rev-parse",
                    "--path-format=absolute",
                    "--git-path",
                    "index.lock",
                ])
                .await;
            let lock = PathBuf::from(String::from_utf8(suffix).unwrap().trim());
            let mut adapter =
                ObserveGit::intercept("update-index", Some("--index-info"), false, async {
                    Ok(())
                });
            adapter.wrapper = Some((
                repo.0.clone(),
                concat!(
                    r#"root=$1; shift; "$@" || exit $?; cd "$root" || exit 90; unset GIT_INDEX_FILE; "#,
                    r#"old=$(git rev-parse HEAD) && new=$(cat writer-candidate) || exit 91; "#,
                    r#"if git update-ref HEAD "$new" "$old"; then exit 92; fi; "#,
                    r#"if git update-ref --no-deref HEAD "$new" "$old"; then exit 93; fi; "#,
                    r#"if git symbolic-ref -q HEAD >/dev/null && git pack-refs --all; then exit 94; fi; "#,
                    r#"if git commit -qm concurrent; then exit 95; fi; "#,
                    r#"touch writer-checked"#,
                ),
            ));
            let git = GitChanges::new(Arc::new(adapter));
            let result = git
                .unstage(&ProjectId::home(), &repo.scope(), &["file".into()])
                .await;
            assert_eq!(repo.git(&["rev-parse", "HEAD"]).await, head);
            result.unwrap();
            assert!(repo.0.join("writer-checked").is_file());
            assert_eq!(repo.git(&["diff", "--cached"]).await, b"");
            assert_ne!(repo.git(&["diff", "--", "file"]).await, b"");
            assert!(!lock.exists());
            if linked && packed {
                assert!(!main.0.join(".git/refs/heads/nested").exists());
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round7_commit_cleanup_honors_global_comments() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::ProjectId;

        let version = git_test_version(std::ffi::OsStr::new("git")).await;
        for (comment, core) in [
            ("# comment", ""),
            ("; comment", "[core]\n commentChar = \";\"\n"),
            ("// comment", "[core]\n commentString = //\n"),
        ] {
            if version < (2, 45) && comment.starts_with("//") {
                continue;
            }
            let repo = GitTestRepo::new(&format!("round7-cleanup-{}", comment.as_bytes()[0])).await;
            let home = repo.0.join("test-home");
            std::fs::create_dir(&home).unwrap();
            std::fs::write(
                home.join(".gitconfig"),
                format!("[commit]\n cleanup = strip\n{core}"),
            )
            .unwrap();
            std::fs::write(repo.0.join("file"), "base\n").unwrap();
            repo.git(&["add", "file"]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            let head = repo.git(&["rev-parse", "HEAD"]).await;
            std::fs::write(repo.0.join("file"), "staged\n").unwrap();
            repo.git(&["add", "file"]).await;
            let mut adapter = ObserveGit::new("", || {});
            adapter.home = Some(home.clone());
            let git = GitChanges::new(Arc::new(adapter));
            let id = ProjectId::home();
            let scope = repo.scope();
            let rejected = git.commit(&id, &scope, comment).await;
            assert!(
                matches!(rejected, Err(GitError::EmptyCommitMessage)),
                "{rejected:?}"
            );
            assert_eq!(repo.git(&["rev-parse", "HEAD"]).await, head);

            let message = format!("{comment}\nsubject\n");
            git.commit(&id, &scope, &message).await.unwrap();
            let actual = repo.git(&["log", "-1", "--format=%B"]).await;
            let input = home.join("message");
            std::fs::write(&input, message).unwrap();
            let head = std::str::from_utf8(&head).unwrap().trim();
            repo.git(&["reset", "--soft", head]).await;
            let output = Command::new("git")
                .arg("-C")
                .arg(&repo.0)
                .env("HOME", &home)
                .args(["commit", "-qF", input.to_str().unwrap()])
                .output()
                .await
                .unwrap();
            assert!(output.status.success(), "{:?}", output.stderr);
            assert_eq!(actual, b"subject\n\n");
            assert_eq!(actual, repo.git(&["log", "-1", "--format=%B"]).await);
        }
    }

    #[cfg(unix)]
    async fn assert_noninteractive_commit_matches_git(
        tag: &str,
        config: &str,
        message: &str,
        expected: Option<&[u8]>,
    ) {
        assert_commit_matches_git(std::ffi::OsStr::new("git"), tag, config, message, expected)
            .await;
    }

    #[cfg(unix)]
    #[expect(
        clippy::print_stdout,
        reason = "parity verification records HEAD and %B"
    )]
    async fn assert_commit_matches_git(
        program: &std::ffi::OsStr,
        tag: &str,
        config: &str,
        message: &str,
        expected: Option<&[u8]>,
    ) {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::ProjectId;

        let repo = GitTestRepo::new(tag).await;
        std::fs::write(repo.0.join("file"), "base\n").unwrap();
        repo.git(&["add", "file"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        let base = repo.git(&["rev-parse", "HEAD"]).await;
        std::fs::write(repo.0.join("file"), "staged\n").unwrap();
        repo.git(&["add", "file"]).await;

        let home = repo.0.join("test-home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(home.join(".gitconfig"), config).unwrap();
        let input = home.join("message");
        std::fs::write(&input, message).unwrap();
        let native = Command::new(program)
            .arg("-C")
            .arg(&repo.0)
            .env("HOME", &home)
            .env("XDG_CONFIG_HOME", home.join("xdg"))
            .args(["commit", "-q", "-F", "-"])
            .stdin(std::fs::File::open(&input).unwrap())
            .output()
            .await
            .unwrap();
        let native_head = repo.git(&["rev-parse", "HEAD"]).await;
        assert_eq!(
            native.status.success(),
            expected.is_some(),
            "{tag}: {native:?}"
        );
        assert_eq!(native_head != base, expected.is_some(), "{tag}");
        let native_message = if let Some(expected) = expected {
            let stored = repo.git(&["log", "-1", "--format=%B"]).await;
            assert_eq!(stored, expected, "{tag}");
            repo.git(&[
                "reset",
                "--soft",
                std::str::from_utf8(&base).unwrap().trim(),
            ])
            .await;
            Some(stored)
        } else {
            None
        };

        let mut adapter = ObserveGit::new("", || {});
        adapter.home = Some(home);
        adapter.executable = Some(program.to_owned());
        let result = GitChanges::new(Arc::new(adapter))
            .commit(&ProjectId::home(), &repo.scope(), message)
            .await;
        let actual_head = repo.git(&["rev-parse", "HEAD"]).await;
        let actual_message = if actual_head == base {
            None
        } else {
            Some(repo.git(&["log", "-1", "--format=%B"]).await)
        };
        let message_text = |message: Option<&[u8]>| {
            message.map(|bytes| String::from_utf8(bytes.to_vec()).unwrap())
        };
        println!(
            "{tag} base={:?} native HEAD={:?} %B={:?} status={} stdout={:?} stderr={:?}",
            std::str::from_utf8(&base).unwrap().trim_end(),
            std::str::from_utf8(&native_head).unwrap().trim_end(),
            message_text(native_message.as_deref()),
            native.status,
            String::from_utf8_lossy(&native.stdout),
            String::from_utf8_lossy(&native.stderr),
        );
        println!(
            "{tag} Tauminus HEAD={:?} %B={:?} result={result:?}",
            std::str::from_utf8(&actual_head).unwrap().trim_end(),
            message_text(actual_message.as_deref()),
        );
        assert_eq!(actual_head != base, expected.is_some(), "{tag}: {result:?}");
        assert_eq!(actual_message, native_message, "{tag}");
        if native_message.is_some() {
            result.unwrap();
        } else {
            assert!(
                matches!(result, Err(GitError::Unavailable(reason)) if reason.contains("comment"))
            );
        }
    }

    #[cfg(unix)]
    #[expect(
        clippy::print_stdout,
        reason = "parity verification records the Git executable"
    )]
    async fn git_test_version(program: &std::ffi::OsStr) -> (u32, u32) {
        let output = Command::new(program)
            .arg("--version")
            .output()
            .await
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = std::str::from_utf8(&output.stdout).unwrap();
        println!("{}: {}", program.to_string_lossy(), text.trim_end());
        let mut version = text.strip_prefix("git version ").unwrap().split('.');
        (
            version.next().unwrap().parse().unwrap(),
            version.next().unwrap().parse().unwrap(),
        )
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commit_comment_policy_matches_each_real_git_version() {
        let system_git = std::ffi::OsStr::new("git");
        let git_244 = std::env::var_os("TAUMINUS_TEST_GIT_244");
        for (label, program) in [("system", Some(system_git)), ("git244", git_244.as_deref())] {
            let Some(program) = program else { continue };
            let version = git_test_version(program).await;
            if label == "git244" {
                assert_eq!(version, (2, 44));
            }
            for (case, alias, message, expected) in [
                (
                    "trailing-hash",
                    "",
                    "subject\n\n# note\n",
                    if version < (2, 51) {
                        &b"subject\n\n# note\n\n"[..]
                    } else {
                        &b"subject\n\n"[..]
                    },
                ),
                (
                    "slash-alias",
                    " commentString = //\n",
                    "// note\n# note\n",
                    if version < (2, 45) {
                        &b"// note\n# note\n\n"[..]
                    } else {
                        &b"# note\n\n"[..]
                    },
                ),
                (
                    "semicolon-alias",
                    " commentString = \";\"\n",
                    "; note\n# note\n",
                    if version < (2, 45) {
                        &b"; note\n# note\n\n"[..]
                    } else {
                        &b"# note\n\n"[..]
                    },
                ),
            ] {
                assert_commit_matches_git(
                    program,
                    &format!("comment-{label}-{case}"),
                    &format!("[commit]\n cleanup = strip\n[core]\n commentChar = AuTo\n{alias}"),
                    message,
                    Some(expected),
                )
                .await;
            }
            let custom_scissors =
                "subject\n// ------------------------ >8 ------------------------\n# note\nbody\n";
            let expected = if version == (2, 51) {
                &b"subject\n// ------------------------ >8 ------------------------\nbody\n\n"[..]
            } else {
                &b"subject\n// ------------------------ >8 ------------------------\n# note\nbody\n\n"[..]
            };
            assert_commit_matches_git(
                program,
                &format!("comment-{label}-custom-scissors"),
                "[commit]\n cleanup = strip\n[core]\n commentString = //\n commentChar = auto\n",
                custom_scissors,
                Some(expected),
            )
            .await;
            let scissors = "subject\n# ------------------------ >8 ------------------------\n# a\n; b\n@ c\n! d\n$ e\n% f\n^ g\n& h\n| i\n: j\n";
            for mode in ["strip", "whitespace", "scissors", "verbatim", "default"] {
                let expected = if version < (2, 51) {
                    None
                } else if mode == "strip" {
                    Some("subject\n; b\n@ c\n! d\n$ e\n% f\n^ g\n& h\n| i\n: j\n\n".to_owned())
                } else {
                    Some(format!("{scissors}\n"))
                };
                assert_commit_matches_git(
                    program,
                    &format!("comment-{label}-{mode}-scissors"),
                    &format!("[commit]\n cleanup = {mode}\n[core]\n commentChar = auto\n"),
                    scissors,
                    expected.as_deref().map(str::as_bytes),
                )
                .await;
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round8_commit_scissors_keeps_literal_lines() {
        assert_noninteractive_commit_matches_git(
            "round8-scissors",
            "[commit]\n cleanup = scissors\n",
            "\n# literal  \n# ------------------------ >8 ------------------------\nbelow\n\n",
            Some(b"# literal\n# ------------------------ >8 ------------------------\nbelow\n\n"),
        )
        .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round8_commit_auto_comment_keeps_literal_hash() {
        assert_noninteractive_commit_matches_git(
            "round8-auto-hash",
            "[commit]\n cleanup = strip\n[core]\n commentChar = auto\n",
            "# only a hash line  \n\n",
            Some(b"# only a hash line\n\n"),
        )
        .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round8_commit_auto_comment_uses_last_alias() {
        let version = git_test_version(std::ffi::OsStr::new("git")).await;
        assert_noninteractive_commit_matches_git(
            "round8-auto-first-alias",
            "[commit]\n cleanup = strip\n[core]\n commentChar = auto\n commentString = //\n",
            "// discarded\n# literal\n",
            Some(if version < (2, 45) {
                b"// discarded\n# literal\n\n"
            } else {
                b"# literal\n\n"
            }),
        )
        .await;
        assert_noninteractive_commit_matches_git(
            "round8-auto-last-alias",
            "[commit]\n cleanup = strip\n[core]\n commentString = //\n commentChar = AuTo\n",
            "# literal\n// kept\n",
            Some(b"# literal\n// kept\n\n"),
        )
        .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round8_commit_auto_comment_refuses_exhausted_candidates() {
        assert_noninteractive_commit_matches_git(
            "round8-auto-exhausted",
            "[commit]\n cleanup = strip\n[core]\n commentChar = auto\n",
            "# line\n; line\n@ line\n! line\n$ line\n% line\n^ line\n& line\n| line\n: line\n",
            None,
        )
        .await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round9_commit_auto_comment_excludes_trailing_hash_block() {
        let config = "[commit]\n cleanup = strip\n[core]\n commentChar = auto\n";
        let trailing = if git_test_version(std::ffi::OsStr::new("git")).await < (2, 51) {
            &b"subject\n\n# trailing note\n\n"[..]
        } else {
            &b"subject\n\n"[..]
        };
        for (tag, input, expected) in [
            ("lf", "subject\n\n# trailing note\n", trailing),
            ("crlf", "subject\r\n\r\n# trailing note\r\n", trailing),
            (
                "middle",
                "subject\n\n# middle\n\nbody\n\n# trailing\n",
                &b"subject\n\n# middle\n\nbody\n\n# trailing\n\n"[..],
            ),
        ] {
            assert_noninteractive_commit_matches_git(
                &format!("round9-auto-{tag}"),
                config,
                input,
                Some(expected),
            )
            .await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commit_auto_comment_matches_git_scissors_and_conflict_boundaries() {
        let config = "[commit]\n cleanup = strip\n[core]\n commentChar = auto\n";
        let full_scan = git_test_version(std::ffi::OsStr::new("git")).await < (2, 51);
        for (tag, input, expected) in [
            (
                "cut",
                "subject\n# ------------------------ >8 ------------------------\n; keep\n",
                "subject\n; keep\n\n",
            ),
            (
                "all-after-cut",
                "subject\n# ------------------------ >8 ------------------------\n# a\n; b\n@ c\n! d\n$ e\n% f\n^ g\n& h\n| i\n: j\n",
                "subject\n; b\n@ c\n! d\n$ e\n% f\n^ g\n& h\n| i\n: j\n\n",
            ),
            (
                "cut-first",
                "# ------------------------ >8 ------------------------\n; discard\n# keep\n",
                "# ------------------------ >8 ------------------------\n# keep\n\n",
            ),
            (
                "cut-crlf",
                "subject\r\n# ------------------------ >8 ------------------------ \t\r\n; keep\r\n",
                "subject\n; keep\n\n",
            ),
            (
                "cut-no-lf",
                "subject\n# ------------------------ >8 ------------------------",
                "subject\n\n",
            ),
            (
                "cut-extra-text",
                "subject\n# ------------------------ >8 ------------------------ extra\n; keep\n",
                "subject\n# ------------------------ >8 ------------------------ extra\n; keep\n\n",
            ),
            (
                "legacy-tail",
                "subject\n# note\nConflicts:\n\tname\n# discard\n",
                "subject\nConflicts:\n\tname\n\n",
            ),
            (
                "legacy-middle",
                "subject\n# keep\nConflicts:\n\tname\nbody\n# keep too\n",
                "subject\n# keep\nConflicts:\n\tname\nbody\n# keep too\n\n",
            ),
            (
                "commented-conflicts",
                "subject\n# Conflicts:\n\tname\n# keep\n",
                "subject\n# Conflicts:\n\tname\n# keep\n\n",
            ),
            (
                "all-comments",
                "# first\n# second\n",
                "# first\n# second\n\n",
            ),
            (
                "line-start-cr",
                "subject\r# keep\n; keep\n",
                "subject\r# keep\n; keep\n\n",
            ),
        ] {
            let legacy = match tag {
                "all-after-cut" => None,
                "cut-crlf" => Some(
                    "subject\n# ------------------------ >8 ------------------------\n; keep\n\n"
                        .to_owned(),
                ),
                "cut-no-lf" => Some(format!("{input}\n\n")),
                "cut" | "cut-first" | "legacy-tail" => Some(format!("{input}\n")),
                _ => Some(expected.to_owned()),
            };
            let expected = if full_scan {
                legacy.as_deref()
            } else {
                Some(expected)
            };
            assert_noninteractive_commit_matches_git(
                tag,
                config,
                input,
                expected.map(str::as_bytes),
            )
            .await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commit_auto_comment_uses_verbatim_bytes_for_the_scissors_marker() {
        let config = "[commit]\n cleanup = verbatim\n[core]\n commentChar = auto\n";
        let candidates = "# a\n; b\n@ c\n! d\n$ e\n% f\n^ g\n& h\n| i\n: j\n";
        let cut_line = "subject\n# ------------------------ >8 ------------------------";
        let exact = format!("{cut_line}\n{candidates}");
        let stored = format!("{exact}\n");
        let honors_cutoff = git_test_version(std::ffi::OsStr::new("git")).await >= (2, 51);
        assert_noninteractive_commit_matches_git(
            "verbatim-exact-cut",
            config,
            &exact,
            honors_cutoff.then_some(stored.as_bytes()),
        )
        .await;
        for (tag, ending) in [("verbatim-space-cut", " \n"), ("verbatim-crlf-cut", "\r\n")] {
            assert_noninteractive_commit_matches_git(
                tag,
                config,
                &format!("{cut_line}{ending}{candidates}"),
                None,
            )
            .await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round9_commit_auto_comment_exhaustion_applies_to_all_modes() {
        for mode in ["scissors", "whitespace", "default", "verbatim"] {
            assert_noninteractive_commit_matches_git(
                &format!("round9-auto-exhausted-{mode}"),
                &format!("[commit]\n cleanup = {mode}\n[core]\n commentChar = auto\n"),
                "# line\n; line\n@ line\n! line\n$ line\n% line\n^ line\n& line\n| line\n: line\n",
                None,
            )
            .await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round7_commit_rejects_an_invalid_cleanup_mode() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::ProjectId;

        let repo = GitTestRepo::new("round7-invalid-cleanup-mode").await;
        let home = repo.0.join("test-home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(
            home.join(".gitconfig"),
            "[commit]\n cleanup = \" strip \"\n",
        )
        .unwrap();
        std::fs::write(repo.0.join("file"), "staged\n").unwrap();
        repo.git(&["add", "file"]).await;
        let mut adapter = ObserveGit::new("", || {});
        adapter.home = Some(home);
        let git = GitChanges::new(Arc::new(adapter));
        let result = git
            .commit(&ProjectId::home(), &repo.scope(), "subject")
            .await;
        assert!(
            matches!(result, Err(GitError::Unavailable(message)) if message.contains("cleanup"))
        );
        assert_ne!(repo.git(&["diff", "--cached"]).await, b"");
    }

    #[tokio::test]
    async fn round6_unstage_accepts_a_missing_unborn_index() {
        use tauminus_app::GitChanges;
        use tauminus_domain::ProjectId;

        let repo = GitTestRepo::new("round6-unstage-missing-index").await;
        repo.git(&["symbolic-ref", "HEAD", "refs/heads/nested/unborn"])
            .await;
        std::fs::write(repo.0.join("file"), "untracked\n").unwrap();
        let git = GitChanges::new(Arc::new(LocalHost::new()));
        git.unstage(&ProjectId::home(), &repo.scope(), &["file".into()])
            .await
            .unwrap();
        assert!(!repo.0.join(".git/index").exists());
        assert!(!repo.0.join(".git/index.lock").exists());
        assert!(!repo.0.join(".git/HEAD.lock").exists());
        assert!(!repo.0.join(".git/refs/heads/nested").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round6_status_rejects_changed_builtin_conversion() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::{ProjectId, git_status::RefreshTrigger};

        let repo = GitTestRepo::new("round6-crlf").await;
        std::fs::write(repo.0.join(".gitattributes"), "file -text\n").unwrap();
        std::fs::write(repo.0.join("file"), b"one\r\ntwo\r\n").unwrap();
        repo.git(&["add", ".gitattributes", "file"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(repo.0.join(".gitattributes"), "file text\n").unwrap();
        std::fs::File::open(repo.0.join("file"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(10))
            .unwrap();
        assert!(
            String::from_utf8_lossy(&repo.git(&["status", "--porcelain"]).await)
                .lines()
                .any(|line| line == " M file")
        );
        let git = GitChanges::new(Arc::new(LocalHost::new()));
        assert!(matches!(
            git.status(&ProjectId::home(), &repo.scope(), RefreshTrigger::Manual)
                .await,
            Err(GitError::Unavailable(_))
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round6_status_rejects_ignored_nested_macro_use() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::{ProjectId, git_status::RefreshTrigger};

        let repo = GitTestRepo::new("round6-ignored-macro").await;
        std::fs::create_dir(repo.0.join("nested")).unwrap();
        std::fs::write(
            repo.0.join(".gitattributes"),
            "[attr]normalize text\nnested/file -text\n",
        )
        .unwrap();
        std::fs::write(repo.0.join(".gitignore"), "/nested/.gitattributes\n").unwrap();
        std::fs::write(repo.0.join("nested/file"), b"one\r\ntwo\r\n").unwrap();
        repo.git(&["add", "."]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(repo.0.join("nested/.gitattributes"), "file normalize\n").unwrap();
        std::fs::File::open(repo.0.join("nested/file"))
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(10))
            .unwrap();
        assert!(
            String::from_utf8_lossy(&repo.git(&["status", "--porcelain"]).await)
                .lines()
                .any(|line| line == " M nested/file")
        );
        let git = GitChanges::new(Arc::new(LocalHost::new()));
        assert!(matches!(
            git.status(&ProjectId::home(), &repo.scope(), RefreshTrigger::Manual)
                .await,
            Err(GitError::Unavailable(_))
        ));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round6_reftable_never_reports_an_unborn_snapshot() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffScope, RefreshTrigger},
        };

        // Git 2.46 added the migration command used to build this fixture.
        if git_test_version(std::ffi::OsStr::new("git")).await < (2, 46) {
            return;
        }
        let repo = GitTestRepo::new("round6-reftable").await;
        repo.git(&["refs", "migrate", "--ref-format=reftable"])
            .await;
        std::fs::write(repo.0.join("file"), "base\n").unwrap();
        repo.git(&["add", "file"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(repo.0.join("file"), "change\n").unwrap();
        let git = GitChanges::new(Arc::new(LocalHost::new()));
        let id = ProjectId::home();
        let scope = repo.scope();
        assert!(
            matches!(git.status(&id, &scope, RefreshTrigger::Manual).await,
            Err(GitError::Unavailable(message)) if message.contains("ref storage"))
        );
        assert!(
            matches!(git.diff(&id, &scope, "file", DiffScope::Head).await,
            Err(GitError::Unavailable(message)) if message.contains("ref storage"))
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round6_split_index_reads_preserve_live_metadata() {
        use std::os::unix::fs::MetadataExt as _;
        use tauminus_app::GitChanges;
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffScope, RefreshTrigger},
        };

        let repo = GitTestRepo::new("round6-split-index").await;
        std::fs::write(repo.0.join("file"), "base\n").unwrap();
        repo.git(&["add", "file"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        repo.git(&["update-index", "--split-index"]).await;
        let dir = repo.0.join(".git");
        let shared = std::fs::read_dir(&dir)
            .unwrap()
            .map(Result::unwrap)
            .find(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("sharedindex.")
            })
            .unwrap()
            .path();
        std::fs::File::open(&shared)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - Duration::from_secs(20))
            .unwrap();
        let state = |path: &Path| {
            let meta = std::fs::metadata(path).unwrap();
            (
                std::fs::read(path).unwrap(),
                meta.modified().unwrap(),
                meta.ctime(),
                meta.ctime_nsec(),
                meta.mode(),
            )
        };
        let index = dir.join("index");
        let before = (state(&index), state(&shared));
        std::fs::write(repo.0.join("file"), "change\n").unwrap();
        let git = GitChanges::new(Arc::new(LocalHost::new()));
        let id = ProjectId::home();
        let scope = repo.scope();
        git.status(&id, &scope, RefreshTrigger::Manual)
            .await
            .unwrap();
        git.diff(&id, &scope, "file", DiffScope::Head)
            .await
            .unwrap();
        assert_eq!((state(&index), state(&shared)), before);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round12_passive_reads_refuse_global_clean_filter() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffScope, RefreshTrigger},
        };

        let repo = GitTestRepo::new("global-clean-filter").await;
        let root = &repo.0;
        let home = root.join("home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(root.join(".gitattributes"), "norm.txt filter=norm\n").unwrap();
        std::fs::write(root.join("norm.txt"), "HELLO\n").unwrap();
        repo.git(&["add", ".gitattributes", "norm.txt"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(
            home.join(".gitconfig"),
            "[filter \"norm\"]\n clean = touch helper-ran; exit 1\n required = true\n",
        )
        .unwrap();
        std::fs::write(root.join("norm.txt"), "hello\n").unwrap();
        let mut adapter = ObserveGit::new("", || {});
        adapter.home = Some(home);
        let git = GitChanges::new(Arc::new(adapter));
        let scope = &repo.scope();
        let id = ProjectId::home();
        let status = git.status(&id, scope, RefreshTrigger::Manual).await;
        assert!(!root.join("helper-ran").exists());
        assert!(
            matches!(status, Err(GitError::Unavailable(message)) if message.contains("clean filters"))
        );
        for diff_scope in [DiffScope::Unstaged, DiffScope::Head] {
            let diff = git.diff(&id, scope, "norm.txt", diff_scope).await;
            assert!(!root.join("helper-ran").exists());
            assert!(
                matches!(diff, Err(GitError::Unavailable(message)) if message.contains("clean filters"))
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round16_global_attributes_preserve_builtin_conversion() {
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, DiffStats, GitFileState, RefreshTrigger},
        };

        let repo = GitTestRepo::new("external-conversion").await;
        let root = &repo.0;
        let home = root.join(".git/home");
        std::fs::create_dir(&home).unwrap();
        repo.git(&["config", "core.autocrlf", "false"]).await;
        std::fs::write(root.join("norm.txt"), b"before\r\n").unwrap();
        std::fs::write(root.join("plain.txt"), "before\n").unwrap();
        repo.git(&["add", "norm.txt", "plain.txt"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        for (key, value) in [
            ("diff.opaque.command", "touch helper-ran"),
            ("diff.opaque.textconv", "touch helper-ran"),
            ("filter.opaque.clean", "touch helper-ran"),
            ("diff.external", "touch helper-ran"),
        ] {
            repo.git(&["config", key, value]).await;
        }
        std::fs::write(root.join("norm.txt"), b"before\r\n").unwrap();
        std::fs::File::open(root.join("norm.txt"))
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
        let mut adapter = ObserveGit::new("", || {});
        adapter.home = Some(home.clone());
        let git = tauminus_app::GitChanges::new(Arc::new(adapter));
        let scope = &repo.scope();
        let id = ProjectId::home();
        let status = git
            .status(&id, scope, RefreshTrigger::Manual)
            .await
            .unwrap();
        assert!(
            status
                .status
                .entries
                .iter()
                .all(|entry| entry.path != "norm.txt")
        );

        std::fs::write(
            home.join(".gitconfig"),
            "[core]\n attributesFile = ~/attributes\n excludesFile = ~/ignore\n",
        )
        .unwrap();
        std::fs::write(home.join("ignore"), "/ignored\n").unwrap();
        std::fs::write(root.join("ignored"), "ignored\n").unwrap();
        std::fs::write(
            home.join("attributes"),
            "norm.txt text\n*.txt diff=opaque\n",
        )
        .unwrap();
        let status = git
            .status(&id, scope, RefreshTrigger::Manual)
            .await
            .unwrap();
        assert!(status.status.entries.iter().any(|entry| {
            entry.path == "norm.txt" && !entry.staged && entry.state == GitFileState::Modified
        }));
        assert!(
            status
                .status
                .entries
                .iter()
                .all(|entry| entry.path != "ignored")
        );
        for diff_scope in [DiffScope::Head, DiffScope::Unstaged] {
            let diff = git.diff(&id, scope, "norm.txt", diff_scope).await.unwrap();
            assert!(
                matches!(
                    diff.content,
                    DiffContent::Patch { ref hunks, stats: DiffStats { additions: 1, deletions: 1, binary: false } }
                        if !hunks.is_empty()
                ),
                "{diff_scope:?}: {diff:?}"
            );
        }
        repo.git(&["rm", "--cached", "-f", "plain.txt"]).await;
        std::fs::write(root.join("plain.txt"), "after\n").unwrap();
        let diff = git
            .diff(&id, scope, "plain.txt", DiffScope::Head)
            .await
            .unwrap();
        assert!(
            matches!(
                diff.content,
                DiffContent::Patch {
                    stats: DiffStats {
                        additions: 1,
                        deletions: 1,
                        binary: false
                    },
                    ..
                }
            ),
            "{diff:?}"
        );
        assert!(!root.join("helper-ran").exists());
    }

    #[tokio::test]
    async fn round18_required_filter_without_clean_or_process_helper() {
        use tauminus_app::GitError;
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, RefreshTrigger},
        };

        let repo = GitTestRepo::new("r18-required").await;
        let root = &repo.0;
        let home = root.join(".git/home");
        std::fs::create_dir(&home).unwrap();
        let global = home.join(".gitconfig");
        let file = root.join("norm.txt");
        std::fs::write(root.join(".gitattributes"), "norm.txt filter=missing\n").unwrap();
        std::fs::write(&file, "before\n").unwrap();
        repo.git(&["add", ".gitattributes", "norm.txt"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        repo.git(&["config", "filter.missing.smudge", "touch helper-ran"])
            .await;
        let mut adapter = ObserveGit::new("", || {});
        adapter.home = Some(home);
        let git = tauminus_app::GitChanges::new(Arc::new(adapter));
        let scope = &repo.scope();
        let id = ProjectId::home();

        for (required, available) in [("true", false), ("maybe", false), ("true", true)] {
            if available {
                repo.git(&["config", "--local", "filter.missing.required", "false"])
                    .await;
            }
            std::fs::write(
                &global,
                format!("[filter \"missing\"]\n required = {required}\n"),
            )
            .unwrap();
            // Windows sets a time only through a handle that may write attributes.
            std::fs::File::options()
                .write(true)
                .open(&file)
                .unwrap()
                .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1))
                .unwrap();
            let native_status = Command::new("git")
                .env("GIT_CONFIG_GLOBAL", &global)
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .current_dir(root)
                .args(["--no-optional-locks", "status", "--porcelain"])
                .output()
                .await
                .unwrap();
            assert_eq!(
                native_status.status.code(),
                Some(if available { 0 } else { 128 })
            );
            assert!(native_status.stdout.is_empty(), "{native_status:?}");

            let status = git.status(&id, scope, RefreshTrigger::Manual).await;
            if available {
                assert_eq!(status.unwrap().status.entries.as_slice(), []);
            } else {
                assert!(
                    matches!(status, Err(GitError::Unavailable(_))),
                    "{status:?}"
                );
            }
            for diff_scope in [DiffScope::Unstaged, DiffScope::Head] {
                let diff = git.diff(&id, scope, "norm.txt", diff_scope).await;
                if available {
                    assert!(matches!(diff.unwrap().content, DiffContent::Empty));
                } else {
                    assert!(matches!(diff, Err(GitError::Unavailable(_))), "{diff:?}");
                }
            }
            assert!(!root.join("helper-ran").exists());
        }
    }

    #[tokio::test]
    async fn round18_conversion_config_matches_native_git() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, RefreshTrigger},
        };

        let repo = GitTestRepo::new("r18-conversion").await;
        let root = &repo.0;
        repo.git(&["config", "core.autocrlf", "true"]).await;
        let config_path = root.join(".git/config");
        let original_config = std::fs::read_to_string(&config_path).unwrap();
        let file = root.join("norm.txt");
        std::fs::write(&file, b"before\r\n").unwrap();
        repo.git(&["add", "norm.txt"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        assert_eq!(repo.git(&["show", "HEAD:norm.txt"]).await, b"before\n");
        // Windows sets a time only through a handle that may write attributes.
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();

        let git = GitChanges::new(Arc::new(LocalHost::new()));
        let scope = &repo.scope();
        let id = ProjectId::home();
        for (autocrlf, encodings, clean) in [
            ("", " = \"\"", Some(false)),
            ("2", r#" = "UTF-8\tSHIFT-JIS""#, Some(true)),
            ("maybe", " = \"\"", None),
            ("false", "", None),
        ] {
            std::fs::write(
                &config_path,
                format!("{original_config}\n[core]\n autocrlf = {autocrlf}\n checkRoundtripEncoding{encodings}\n"),
            )
            .unwrap();
            let native_status = Command::new("git")
                .current_dir(root)
                .args(["--no-optional-locks", "status", "--porcelain"])
                .output()
                .await
                .unwrap();
            assert_eq!(
                native_status.status.code(),
                Some(if clean.is_some() { 0 } else { 128 })
            );

            let status = git.status(&id, scope, RefreshTrigger::Manual).await;
            if let Some(clean) = clean {
                assert_eq!(native_status.stdout.is_empty(), clean, "{native_status:?}");
                assert_eq!(status.unwrap().status.entries.is_empty(), clean);
            } else {
                assert!(
                    matches!(status, Err(GitError::Unavailable(_))),
                    "{status:?}"
                );
            }
            for diff_scope in [DiffScope::Unstaged, DiffScope::Head] {
                let diff = git.diff(&id, scope, "norm.txt", diff_scope).await;
                if let Some(clean) = clean {
                    assert_eq!(matches!(diff.unwrap().content, DiffContent::Empty), clean);
                } else {
                    assert!(matches!(diff, Err(GitError::Unavailable(_))), "{diff:?}");
                }
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round17_global_autocrlf_and_repo_override_preserve_clean_reads() {
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, RefreshTrigger},
        };

        let repo = GitTestRepo::new("r17-autocrlf").await;
        let root = &repo.0;
        let home = &root.join(".git/home");
        std::fs::create_dir(home).unwrap();
        let global = home.join(".gitconfig");
        std::fs::write(&global, "[core]\n autocrlf = true\n").unwrap();
        let file = root.join("norm.txt");
        std::fs::write(&file, b"before\r\n").unwrap();
        for args in [&["add", "norm.txt"][..], &["commit", "-qm", "normalized"]] {
            let out = Command::new("git")
                .env("GIT_CONFIG_GLOBAL", &global)
                .current_dir(root)
                .args(args)
                .output()
                .await
                .unwrap();
            assert!(out.status.success(), "{out:?}");
        }
        assert_eq!(repo.git(&["show", "HEAD:norm.txt"]).await, b"before\n");
        let mut adapter = ObserveGit::new("", || {});
        adapter.home = Some(home.clone());
        let git = tauminus_app::GitChanges::new(Arc::new(adapter));
        let scope = &repo.scope();
        let id = ProjectId::home();

        for override_global in [false, true] {
            if override_global {
                repo.git(&["config", "--local", "core.autocrlf", "false"])
                    .await;
            }
            std::fs::File::open(&file)
                .unwrap()
                .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1))
                .unwrap();
            let status = git
                .status(&id, scope, RefreshTrigger::Manual)
                .await
                .unwrap();
            if override_global {
                let [entry] = status.status.entries.as_slice() else {
                    panic!("expected one modified path: {status:?}");
                };
                assert_eq!(entry.path, "norm.txt");
                assert!(!entry.staged);
                assert_eq!(
                    entry.state,
                    tauminus_domain::git_status::GitFileState::Modified
                );
            } else {
                assert!(status.status.entries.is_empty(), "{status:?}");
            }
            for diff_scope in [DiffScope::Head, DiffScope::Unstaged] {
                let diff = git.diff(&id, scope, "norm.txt", diff_scope).await.unwrap();
                assert_eq!(
                    matches!(diff.content, DiffContent::Empty),
                    !override_global,
                    "{diff:?}"
                );
            }

            // Staged removal with the file still present exercises the private comparison index.
            repo.git(&["rm", "--cached", "-f", "norm.txt"]).await;
            let diff = git
                .diff(&id, scope, "norm.txt", DiffScope::Head)
                .await
                .unwrap();
            assert_eq!(
                matches!(diff.content, DiffContent::Empty),
                !override_global,
                "{diff:?}"
            );
            repo.git(&["reset", "-q", "HEAD", "--", "norm.txt"]).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round17_status_refuses_a_clean_filter_on_byte_identical_tracked_content() {
        use tauminus_app::GitError;
        use tauminus_domain::{ProjectId, git_status::RefreshTrigger};

        let repo = GitTestRepo::new("r17-clean-filter").await;
        let root = &repo.0;
        let home = &root.join(".git/home");
        std::fs::create_dir(home).unwrap();
        repo.git(&["config", "core.autocrlf", "false"]).await;
        let file = root.join("norm.txt");
        std::fs::write(&file, b"lowercase\n").unwrap();
        repo.git(&["add", "norm.txt"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(
            root.join(".git/external-attributes"),
            "norm.txt filter=upper\n",
        )
        .unwrap();
        let config = home.join(".gitconfig");
        std::fs::write(
            &config,
            "[core]\n attributesFile = .git/external-attributes\n[filter \"upper\"]\n clean = touch helper-ran && tr '[:lower:]' '[:upper:]'\n",
        )
        .unwrap();
        std::fs::File::open(&file)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
        for (clean, expected) in [
            (
                "filter.upper.clean=tr '[:lower:]' '[:upper:]'",
                b" M norm.txt\n".as_slice(),
            ),
            ("filter.upper.clean=", b"".as_slice()),
        ] {
            let out = Command::new("git")
                .env("GIT_CONFIG_GLOBAL", &config)
                .current_dir(root)
                .args([
                    "-c",
                    clean,
                    "--no-optional-locks",
                    "status",
                    "--porcelain",
                    "--",
                    "norm.txt",
                ])
                .output()
                .await
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            assert_eq!(out.stdout, expected);
        }
        let mut adapter = ObserveGit::new("", || {});
        adapter.home = Some(home.clone());
        let git = tauminus_app::GitChanges::new(Arc::new(adapter));
        let scope = &repo.scope();
        let result = git
            .status(&ProjectId::home(), scope, RefreshTrigger::Manual)
            .await;
        assert!(!root.join("helper-ran").exists());
        assert!(
            matches!(result, Err(GitError::Unavailable(message)) if message.contains("clean filters"))
        );
    }

    #[cfg(unix)]
    fn git_241_wrapper(home: &Path) -> PathBuf {
        use std::os::unix::fs::PermissionsExt as _;

        let wrapper = home.join("git");
        std::fs::write(
            &wrapper,
            r#"#!/bin/sh
attributes="$HOME/system-gitattributes"
if test -d "$HOME/prefix"; then
    attributes="$HOME/prefix/etc/gitattributes"
fi
case "$*" in
    *" --exec-path")
        printf "%s/libexec/git-core\n" "$HOME/prefix"
        exit 0 ;;
    *" var GIT_ATTR_SYSTEM"|*" var GIT_CONFIG_GLOBAL")
        printf 'usage: git var (-l | <variable>)\n' >&2
        exit 129 ;;
    *" --version")
        printf 'git version 2.41.0\n'
        exit 0 ;;
esac
if test "$GIT_ATTR_NOSYSTEM" != 1 && test -f "$attributes"; then
    export GIT_ATTR_SYSTEM="$attributes"
    # Git var reports the path but Git does not use it as an override.
    # The fixture has no user attributes, so use their slot for system rules.
    for arg do
        shift
        case "$arg" in
            core.attributesFile=*) arg="core.attributesFile=$GIT_ATTR_SYSTEM" ;;
        esac
        set -- "$@" "$arg"
    done
fi
case "$*" in
    *" check-attr -z diff text crlf ident eol working-tree-encoding -- x.dat")
        if test -f "$HOME/comparison-gitattributes"; then
            phase=before
            if test -f "$HOME/comparison-index"; then phase=after; fi
            git "$@" > "$HOME/attributes-$phase" || exit $?
            exec cat "$HOME/attributes-$phase"
        fi
        git "$@" || exit $?
        printf "x.dat diff=opaque\n" > "$attributes"
        exit $? ;;
    *" diff "*" --numstat"*" -- x.dat")
        if test -f "$HOME/comparison-gitattributes"; then
            printf '%s\n' "${GIT_INDEX_FILE##*/}" > "$HOME/comparison-index" || exit $?
            cp "$attributes" "$attributes.original" || exit $?
            cp "$HOME/comparison-gitattributes" "$attributes" || exit $?
            git "$@"
            status=$?
            mv "$attributes.original" "$attributes" || exit $?
            exit "$status"
        fi ;;
esac
exec git "$@"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        wrapper
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round20_git_241_rejects_a_mid_diff_system_attributes_change() {
        use tauminus_app::GitError;
        use tauminus_domain::{ProjectId, git_status::DiffScope};

        for (pinned, compare_blob) in [(false, false), (true, false), (false, true)] {
            let repo = GitTestRepo::new(&format!("r20-git241-{pinned}-{compare_blob}")).await;
            let root = &repo.0;
            let home = &root.join(".git/home");
            std::fs::create_dir(home).unwrap();
            let attributes = if pinned {
                std::fs::create_dir_all(home.join("prefix/etc")).unwrap();
                home.join("prefix/etc/gitattributes")
            } else {
                home.join("system-gitattributes")
            };
            let file = root.join("x.dat");
            std::fs::write(&file, "before\n").unwrap();
            repo.git(&["add", "x.dat"]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            if compare_blob {
                repo.git(&["rm", "--cached", "x.dat"]).await;
            }
            std::fs::write(&file, "after\n").unwrap();
            repo.git(&["config", "diff.original.binary", "true"]).await;
            repo.git(&["config", "diff.opaque.binary", "true"]).await;
            std::fs::write(&attributes, "x.dat diff=original\n").unwrap();
            let mut adapter = ObserveGit::new("", || {});
            adapter.home = Some(home.clone());
            adapter.executable = Some(git_241_wrapper(home).into_os_string());
            let git = tauminus_app::GitChanges::new(Arc::new(adapter));
            let scope = &repo.scope();
            let result = git
                .diff(&ProjectId::home(), scope, "x.dat", DiffScope::Head)
                .await;
            assert_eq!(
                std::fs::read_to_string(&attributes).unwrap(),
                "x.dat diff=opaque\n"
            );
            let expected = if pinned {
                "repository directory or attribute policy changed during operation"
            } else {
                "Git system attributes changed during comparison"
            };
            assert!(
                matches!(&result, Err(GitError::Unavailable(message)) if message == expected),
                "pinned={pinned}, compare_blob={compare_blob}: {result:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn git_241_rejects_a_transient_set_rule() {
        assert_git_241_sentinel_comparison("diff=set", "diff", "diff.set.binary", "true").await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn git_241_rejects_a_transient_unset_rule() {
        assert_git_241_sentinel_comparison("-diff", "diff=unset", "diff.unset.binary", "false")
            .await;
    }

    #[cfg(unix)]
    async fn assert_git_241_sentinel_comparison(
        original: &str,
        temporary: &str,
        config: &str,
        binary: &str,
    ) {
        use tauminus_app::GitError;
        use tauminus_domain::{ProjectId, git_status::DiffScope};

        for compare_blob in [false, true] {
            let repo = GitTestRepo::new(&format!("r21-git241-{original}-{compare_blob}")).await;
            let root = &repo.0;
            let home = &root.join(".git/home");
            std::fs::create_dir(home).unwrap();
            let attributes = home.join("system-gitattributes");
            let alternate = home.join("comparison-gitattributes");
            let file = root.join("x.dat");
            std::fs::write(&file, "before\n").unwrap();
            repo.git(&["add", "x.dat"]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            if compare_blob {
                repo.git(&["rm", "--cached", "x.dat"]).await;
            }
            std::fs::write(&file, "after\n").unwrap();
            repo.git(&["config", config, binary]).await;

            let original_rule = format!("x.dat {original}\n");
            std::fs::write(&attributes, &original_rule).unwrap();
            std::fs::write(&alternate, format!("x.dat {temporary}\n")).unwrap();
            let repo_ref = &repo;
            let check_attrs = |file: &Path| {
                let config = format!("core.attributesFile={}", file.display());
                async move {
                    repo_ref
                        .git(&[
                            "-c",
                            &config,
                            "check-attr",
                            "-z",
                            "diff",
                            "text",
                            "crlf",
                            "ident",
                            "eol",
                            "working-tree-encoding",
                            "--",
                            "x.dat",
                        ])
                        .await
                }
            };
            let expected = check_attrs(&attributes).await;
            assert_eq!(expected, check_attrs(&alternate).await);

            let mut adapter = ObserveGit::new("", || {});
            adapter.home = Some(home.clone());
            adapter.executable = Some(git_241_wrapper(home).into_os_string());
            let git = tauminus_app::GitChanges::new(Arc::new(adapter));
            let scope = &repo.scope();
            let result = git
                .diff(&ProjectId::home(), scope, "x.dat", DiffScope::Head)
                .await;
            assert_eq!(std::fs::read_to_string(&attributes).unwrap(), original_rule);
            assert_eq!(
                std::fs::read(home.join("attributes-before")).unwrap(),
                expected
            );
            assert!(
                matches!(result, Err(GitError::Unavailable(_))),
                "compare_blob={compare_blob}: {result:?}"
            );
            assert!(!home.join("comparison-index").exists());
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round17_git_241_supports_git_changes_with_system_attributes() {
        use tauminus_app::GitError;
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, DiffStats, GitFileState, RefreshTrigger},
        };

        let repo = GitTestRepo::new("r17-git241").await;
        let root = &repo.0;
        let home = &root.join(".git/home");
        std::fs::create_dir(home).unwrap();
        repo.git(&["config", "core.autocrlf", "false"]).await;
        let norm = root.join("norm.txt");
        std::fs::write(&norm, b"before\r\n").unwrap();
        std::fs::write(root.join("clean.txt"), b"lowercase\n").unwrap();
        repo.git(&["add", "norm.txt", "clean.txt"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(&norm, b"after\r\n").unwrap();

        let wrapper = git_241_wrapper(home);

        let mut adapter = ObserveGit::new("", || {});
        adapter.home = Some(home.clone());
        adapter.executable = Some(wrapper.into_os_string());
        let git = tauminus_app::GitChanges::new(Arc::new(adapter));
        let scope = &repo.scope();
        let id = ProjectId::home();
        let paths = ["norm.txt".into()];
        let status = git
            .status(&id, scope, RefreshTrigger::Manual)
            .await
            .unwrap();
        assert!(status.status.entries.iter().any(|entry| {
            entry.path == "norm.txt" && !entry.staged && entry.state == GitFileState::Modified
        }));
        let diff = git
            .diff(&id, scope, "norm.txt", DiffScope::Head)
            .await
            .unwrap();
        assert!(
            matches!(diff.content, DiffContent::Patch { .. }),
            "{diff:?}"
        );

        git.stage(&id, scope, &paths).await.unwrap();
        assert_eq!(repo.git(&["show", ":norm.txt"]).await, b"after\r\n");
        git.unstage(&id, scope, &paths).await.unwrap();
        assert_eq!(repo.git(&["show", ":norm.txt"]).await, b"before\r\n");
        git.stage(&id, scope, &paths).await.unwrap();
        let commit = git.commit(&id, scope, "ordinary change").await.unwrap();
        assert_eq!(commit.summary, "ordinary change");
        assert_eq!(repo.git(&["show", "HEAD:norm.txt"]).await, b"after\r\n");

        // Changing only the system policy makes the existing CRLF blob differ.
        let attributes = home.join("system-gitattributes");
        std::fs::write(&attributes, "norm.txt text\n").unwrap();
        std::fs::File::open(&norm)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(1))
            .unwrap();
        let status = git
            .status(&id, scope, RefreshTrigger::Manual)
            .await
            .unwrap();
        assert!(status.status.entries.iter().any(|entry| {
            entry.path == "norm.txt" && !entry.staged && entry.state == GitFileState::Modified
        }));
        for comparison in [DiffScope::Head, DiffScope::Unstaged] {
            let diff = git.diff(&id, scope, "norm.txt", comparison).await.unwrap();
            assert!(
                matches!(
                    diff.content,
                    DiffContent::Patch {
                        stats: DiffStats {
                            additions: 1,
                            deletions: 1,
                            binary: false,
                        },
                        ..
                    }
                ),
                "{comparison:?}: {diff:?}"
            );
        }

        std::fs::write(&attributes, "clean.txt filter=normalize\n").unwrap();
        std::fs::write(
            home.join(".gitconfig"),
            "[filter \"normalize\"]\n clean = touch helper-ran && tr '[:lower:]' '[:upper:]'\n",
        )
        .unwrap();
        let status = git.status(&id, scope, RefreshTrigger::Manual).await;
        assert!(
            matches!(status, Err(GitError::Unavailable(ref message)) if message.contains("clean filters")),
            "{status:?}"
        );
        for comparison in [DiffScope::Head, DiffScope::Unstaged] {
            let diff = git.diff(&id, scope, "clean.txt", comparison).await;
            assert!(
                matches!(diff, Err(GitError::Unavailable(ref message)) if message.contains("clean filters")),
                "{comparison:?}: {diff:?}"
            );
        }
        assert!(!root.join("helper-ran").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round15_external_attributes_require_active_clean_filters() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffScope, RefreshTrigger},
        };

        let repo = GitTestRepo::new("external-clean-filter").await;
        let root = &repo.0;
        let home = root.join(".git/home");
        std::fs::create_dir(&home).unwrap();
        let attributes = root.join(".git/external-attributes");
        std::fs::write(root.join("norm.txt"), "HELLO\n").unwrap();
        repo.git(&["add", "norm.txt"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(&attributes, "norm.txt filter=normalize\n").unwrap();
        std::fs::write(
            home.join(".gitconfig"),
            "[core]\n attributesFile = .git/external-attributes\n[filter \"normalize\"]\n clean = touch helper-ran && tr '[:lower:]' '[:upper:]'\n",
        )
        .unwrap();
        std::fs::write(root.join("norm.txt"), "hello\n").unwrap();
        let mut adapter = ObserveGit::new("", || {});
        adapter.home = Some(home.clone());
        let git = GitChanges::new(Arc::new(adapter));
        let scope = &repo.scope();
        let id = ProjectId::home();
        let native = Command::new("git")
            .env("GIT_CONFIG_GLOBAL", home.join(".gitconfig"))
            .arg("-C")
            .arg(root)
            .args(["-c", "filter.normalize.clean=tr '[:lower:]' '[:upper:]'"])
            .args([
                "--no-optional-locks",
                "status",
                "--porcelain",
                "--",
                "norm.txt",
            ])
            .output()
            .await
            .unwrap();
        assert!(native.status.success(), "{native:?}");
        assert!(native.stdout.is_empty(), "{native:?}");
        for symlink in [false, true] {
            if symlink {
                let target = attributes.with_extension("real");
                std::fs::rename(&attributes, &target).unwrap();
                std::os::unix::fs::symlink(target, &attributes).unwrap();
            }
            let status = git.status(&id, scope, RefreshTrigger::Manual).await;
            let unstaged = git.diff(&id, scope, "norm.txt", DiffScope::Unstaged).await;
            let head = git.diff(&id, scope, "norm.txt", DiffScope::Head).await;
            assert!(!root.join("helper-ran").exists());
            assert!(
                matches!(status, Err(GitError::Unavailable(_))),
                "{status:?}"
            );
            assert!(
                matches!(unstaged, Err(GitError::Unavailable(_))),
                "{unstaged:?}"
            );
            assert!(matches!(head, Err(GitError::Unavailable(_))), "{head:?}");
        }
    }

    #[tokio::test]
    async fn changes_reads_ignore_user_config_and_preserve_the_index() {
        use tauminus_app::GitChanges;
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffLineKind, DiffScope, GitFileState, RefreshTrigger},
        };

        let repo = GitTestRepo::new("changes-modified-file").await;
        let file = repo.0.join("README.md");
        std::fs::write(&file, "before\n").unwrap();
        repo.git(&["add", "README.md"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(&file, "after\n").unwrap();
        let index = repo.0.join(".git/index");
        let original_index = std::fs::read(&index).unwrap();

        // This order file would make the diff fail if it inherited the user's config.
        let home = repo.0.join(".git");
        std::fs::write(
            home.join(".gitconfig"),
            "[diff]\n orderFile = missing-order-file\n",
        )
        .unwrap();
        let mut host = ObserveGit::new("", || {});
        host.home = Some(home);
        let git = GitChanges::new(Arc::new(host));
        let id = ProjectId::home();
        let scope = repo.scope();
        let status = git
            .status_with_counts(&id, &scope, RefreshTrigger::Manual, true)
            .await
            .unwrap();
        let [entry] = &status.status.entries[..] else {
            panic!("expected one modified file: {:?}", status.status.entries);
        };
        assert_eq!(entry.path, "README.md");
        assert_eq!(entry.state, GitFileState::Modified);
        assert!(!entry.staged);

        let diff = git
            .diff(&id, &scope, &entry.path, DiffScope::Unstaged)
            .await
            .unwrap();
        let DiffContent::Patch { hunks, .. } = diff.content else {
            panic!("expected a patch for README.md");
        };
        let lines: Vec<_> = hunks
            .iter()
            .flat_map(|hunk| &hunk.lines)
            .map(|line| (line.kind, line.text.as_str()))
            .collect();
        assert_eq!(
            lines,
            [
                (DiffLineKind::Deletion, "before"),
                (DiffLineKind::Addition, "after")
            ]
        );
        assert_eq!(std::fs::read(index).unwrap(), original_index);
    }

    #[tokio::test]
    async fn round15_explicit_null_attributes_keeps_text_diffs() {
        use tauminus_app::GitChanges;
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope},
        };

        let repo = GitTestRepo::new("null-attributes").await;
        let root = &repo.0;
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        repo.git(&["config", "core.attributesFile", null]).await;
        std::fs::write(root.join("file.txt"), "before\n").unwrap();
        repo.git(&["add", "file.txt"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(root.join("file.txt"), "after\n").unwrap();
        let git = GitChanges::new(Arc::new(LocalHost::new()));
        let scope = &repo.scope();
        let diff = git
            .diff(&ProjectId::home(), scope, "file.txt", DiffScope::Head)
            .await
            .unwrap();
        assert!(matches!(diff.content, DiffContent::Patch { ref hunks, .. } if !hunks.is_empty()));
    }

    #[tokio::test]
    async fn round15_unset_driver_and_negative_diff_keep_distinct_meanings() {
        use tauminus_app::GitChanges;
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, DiffStats},
        };

        let repo = GitTestRepo::new("unset-driver").await;
        let root = &repo.0;
        std::fs::write(
            root.join(".git/external-attributes"),
            "literal.dat diff=unset\nnegative.dat -diff\n",
        )
        .unwrap();
        let paths = ["literal.dat", "negative.dat"];
        for path in paths {
            std::fs::write(root.join(path), "before\n").unwrap();
        }
        repo.git(&["add", "."]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        repo.git(&["config", "diff.unset.binary", "false"]).await;
        repo.git(&["config", "core.attributesFile", ".git/external-attributes"])
            .await;
        for path in paths {
            std::fs::write(root.join(path), "after\n").unwrap();
        }
        let git = GitChanges::new(Arc::new(LocalHost::new()));
        let scope = &repo.scope();
        let id = ProjectId::home();
        for recreated in [false, true] {
            if recreated {
                repo.git(&["rm", "--cached", "-f", "--", "literal.dat", "negative.dat"])
                    .await;
            }
            let literal = git
                .diff(&id, scope, "literal.dat", DiffScope::Head)
                .await
                .unwrap();
            assert!(
                matches!(literal.content, DiffContent::Patch { ref hunks, stats: DiffStats { additions: 1, deletions: 1, binary: false } } if !hunks.is_empty()),
                "recreated={recreated}: {literal:?}"
            );
            let negative = git
                .diff(&id, scope, "negative.dat", DiffScope::Head)
                .await
                .unwrap();
            assert!(
                matches!(negative.content, DiffContent::Binary { .. }),
                "recreated={recreated}: {negative:?}"
            );
        }
    }

    #[tokio::test]
    async fn round14_external_attributes_keep_binary_diffs_and_disable_helpers() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, DiffStats},
        };

        let repo = GitTestRepo::new("external-binary").await;
        let root = &repo.0;
        let attributes = root.join(".git/external-attributes");
        std::fs::write(root.join("data.dat"), "plain text before\n").unwrap();
        repo.git(&["add", "data.dat"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(root.join("data.dat"), "plain text staged\n").unwrap();
        repo.git(&["add", "data.dat"]).await;
        std::fs::write(root.join("data.dat"), "plain text after\n").unwrap();
        repo.git(&["config", "core.attributesFile", ".git/external-attributes"])
            .await;
        for (key, value) in [
            ("diff.opaque.binary", "true"),
            ("diff.opaque.command", "touch helper-ran"),
            ("diff.opaque.textconv", "touch helper-ran"),
            ("filter.opaque.clean", "touch helper-ran"),
            ("diff.external", "touch helper-ran"),
        ] {
            repo.git(&["config", key, value]).await;
        }
        let git = GitChanges::new(Arc::new(LocalHost::new()));
        let scope = &repo.scope();
        let id = ProjectId::home();
        for rule in ["*.dat -diff\n", "*.dat diff=opaque\n"] {
            std::fs::write(&attributes, rule).unwrap();
            for diff_scope in [DiffScope::Head, DiffScope::Staged, DiffScope::Unstaged] {
                let diff = git.diff(&id, scope, "data.dat", diff_scope).await.unwrap();
                assert_eq!(
                    diff.content,
                    DiffContent::Binary {
                        stats: DiffStats {
                            additions: 0,
                            deletions: 0,
                            binary: true
                        }
                    },
                    "{rule} {diff_scope:?}"
                );
                assert!(!root.join("helper-ran").exists());
            }
        }
        std::fs::remove_file(&attributes).unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("data.dat"), &attributes).unwrap();
            assert!(matches!(
                git.diff(&id, scope, "data.dat", DiffScope::Unstaged).await,
                Err(GitError::Unavailable(_))
            ));
            std::fs::remove_file(&attributes).unwrap();
        }
        std::fs::create_dir(&attributes).unwrap();
        assert!(matches!(
            git.diff(&id, scope, "data.dat", DiffScope::Unstaged).await,
            Err(GitError::Unavailable(_))
        ));
        assert!(!root.join("helper-ran").exists());
    }

    #[tokio::test]
    async fn round14_literal_driver_names_preserve_ordinary_patches() {
        use tauminus_app::GitChanges;
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, DiffStats},
        };

        let repo = GitTestRepo::new("literal-driver").await;
        let root = &repo.0;
        let attributes = root.join(".git/external-attributes");
        std::fs::write(
            root.join(".gitattributes"),
            "*.one diff=unspecified\n*.two diff=set\nforced.txt diff\n",
        )
        .unwrap();
        let paths = ["file.one", "file.two", "plain.txt", "forced.txt"];
        for path in paths {
            std::fs::write(root.join(path), "plain text before\n").unwrap();
        }
        repo.git(&["add", "."]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        repo.git(&["config", "core.attributesFile", ".git/external-attributes"])
            .await;
        for path in paths {
            std::fs::write(root.join(path), "plain text staged\n").unwrap();
        }
        repo.git(&["add", "file.one", "file.two", "plain.txt", "forced.txt"])
            .await;
        for path in paths {
            std::fs::write(root.join(path), "plain text after\n").unwrap();
        }
        let untracked = ["new.one", "new.two", "new.txt"];
        for path in untracked {
            std::fs::write(root.join(path), "plain untracked text\n").unwrap();
        }
        #[cfg(unix)]
        let git = {
            let home = root.join(".git/home");
            std::fs::create_dir(&home).unwrap();
            std::fs::write(
                home.join(".gitconfig"),
                "[diff \"unspecified\"]\n binary = true\n[diff \"set\"]\n binary = true\n",
            )
            .unwrap();
            let mut adapter = ObserveGit::new("", || {});
            adapter.home = Some(home);
            GitChanges::new(Arc::new(adapter))
        };
        #[cfg(windows)]
        let git = {
            repo.git(&["config", "diff.unspecified.binary", "true"])
                .await;
            repo.git(&["config", "diff.set.binary", "true"]).await;
            GitChanges::new(Arc::new(LocalHost::new()))
        };
        let scope = &repo.scope();
        let id = ProjectId::home();
        for diff_scope in [DiffScope::Staged, DiffScope::Unstaged, DiffScope::Head] {
            let extra: &[&str] = if diff_scope == DiffScope::Staged {
                &[]
            } else {
                &untracked
            };
            for path in paths.into_iter().chain(extra.iter().copied()) {
                let diff = git.diff(&id, scope, path, diff_scope).await.unwrap();
                if matches!(path, "plain.txt" | "forced.txt" | "new.txt") {
                    assert!(
                        matches!(diff.content, DiffContent::Patch { ref hunks, .. } if !hunks.is_empty()),
                        "{path}: {diff:?}"
                    );
                } else {
                    assert_eq!(
                        diff.content,
                        DiffContent::Binary {
                            stats: DiffStats {
                                additions: 0,
                                deletions: 0,
                                binary: true
                            }
                        },
                        "{path} {diff_scope:?}"
                    );
                }
            }
            if diff_scope == DiffScope::Unstaged {
                let mut remove = vec!["rm", "--cached", "-f", "--"];
                remove.extend(paths);
                repo.git(&remove).await;
            }
        }
        for driver in ["unspecified", "set"] {
            std::fs::write(&attributes, format!("plain.txt diff={driver}\n")).unwrap();
            let diff = git
                .diff(&id, scope, "plain.txt", DiffScope::Head)
                .await
                .unwrap();
            assert!(
                matches!(diff.content, DiffContent::Binary { .. }),
                "{diff:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round12_recreated_text_uses_named_binary_diff_driver() {
        use tauminus_app::GitChanges;
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, DiffStats},
        };

        let repo = GitTestRepo::new("binary-driver").await;
        let root = &repo.0;
        std::fs::write(root.join(".gitattributes"), "*.dat diff=opaque\n").unwrap();
        std::fs::write(root.join("data.dat"), "plain text before\n").unwrap();
        repo.git(&["add", ".gitattributes", "data.dat"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        repo.git(&["rm", "--cached", "data.dat"]).await;
        std::fs::write(root.join("data.dat"), "plain text after\n").unwrap();
        repo.git(&["config", "diff.opaque.binary", "true"]).await;
        let git = GitChanges::new(Arc::new(LocalHost::new()));
        let scope = &repo.scope();
        let diff = git
            .diff(&ProjectId::home(), scope, "data.dat", DiffScope::Head)
            .await
            .unwrap();
        assert!(
            matches!(
                diff.content,
                DiffContent::Binary {
                    stats: DiffStats {
                        additions: 0,
                        deletions: 0,
                        binary: true
                    }
                }
            ),
            "{diff:?}"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round13_binary_driver_applies_to_all_diff_scopes() {
        use std::os::unix::fs::PermissionsExt as _;
        use tauminus_app::GitChanges;
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, DiffStats},
        };

        let repo = GitTestRepo::new("binary-all-scopes").await;
        let root = &repo.0;
        let home = root.join(".git/home");
        std::fs::create_dir(&home).unwrap();
        std::fs::write(
            root.join(".gitattributes"),
            "*.dat diff=opaque\n*.raw -diff\n",
        )
        .unwrap();
        std::fs::write(root.join("data.dat"), "plain text before\n").unwrap();
        repo.git(&["add", ".gitattributes", "data.dat"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(root.join("data.dat"), "plain text staged\n").unwrap();
        repo.git(&["add", "data.dat"]).await;
        std::fs::write(root.join("data.dat"), "plain text unstaged\n").unwrap();
        std::fs::write(root.join("new.dat"), "untracked text\n").unwrap();
        std::fs::write(root.join("new.raw"), "untracked text\n").unwrap();

        let helper = root.join(".git/diff-helper");
        let marker = root.join("helper-ran");
        std::fs::write(&helper, "#!/bin/sh\ntouch helper-ran\n").unwrap();
        std::fs::set_permissions(&helper, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::write(
            home.join(".gitconfig"),
            "[diff \"opaque\"]\n binary = true\n command = ./.git/diff-helper\n textconv = ./.git/diff-helper\n",
        )
        .unwrap();
        let mut adapter = ObserveGit::new("", || {});
        adapter.home = Some(home);
        let git = GitChanges::new(Arc::new(adapter));
        let scope = &repo.scope();
        let id = ProjectId::home();
        let mut failures = Vec::new();
        for (path, diff_scope) in [
            ("data.dat", DiffScope::Head),
            ("data.dat", DiffScope::Staged),
            ("data.dat", DiffScope::Unstaged),
            ("new.dat", DiffScope::Head),
            ("new.dat", DiffScope::Unstaged),
            ("new.raw", DiffScope::Head),
            ("new.raw", DiffScope::Unstaged),
        ] {
            let diff = git.diff(&id, scope, path, diff_scope).await.unwrap();
            if diff.content
                != (DiffContent::Binary {
                    stats: DiffStats {
                        binary: true,
                        ..DiffStats::default()
                    },
                })
            {
                failures.push((diff_scope, diff));
            }
        }
        assert!(!marker.exists());
        assert!(failures.is_empty(), "{failures:#?}");
        assert_eq!(
            git.diff(&id, scope, "new.dat", DiffScope::Staged)
                .await
                .unwrap()
                .content,
            DiffContent::Empty
        );
    }

    #[tokio::test]
    async fn round13_ordinary_git_diffs_keep_builtin_conversion() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope},
        };

        let repo = GitTestRepo::new("diff-conversion").await;
        let path = "text.txt";
        std::fs::write(repo.0.join(".gitattributes"), "*.txt text eol=lf\n").unwrap();
        std::fs::write(repo.0.join(path), "before\n").unwrap();
        repo.git(&["add", ".gitattributes", path]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(repo.0.join(path), "staged\r\n").unwrap();
        repo.git(&["add", path]).await;
        std::fs::write(repo.0.join(path), "unstaged\r\n").unwrap();

        let git = GitChanges::new(Arc::new(LocalHost::new()));
        let id = ProjectId::home();
        let scope = &repo.scope();
        for diff_scope in [DiffScope::Head, DiffScope::Staged, DiffScope::Unstaged] {
            let diff = git.diff(&id, scope, path, diff_scope).await.unwrap();
            assert!(
                matches!(diff.content, DiffContent::Patch { .. }),
                "{diff:?}"
            );
        }
        repo.git(&["rm", "--cached", "-f", path]).await;
        assert!(matches!(
            git.diff(&id, scope, path, DiffScope::Head).await,
            Err(GitError::Unavailable(message)) if message.contains("content conversion")
        ));
    }

    #[tokio::test]
    async fn round7_large_head_blob_comparison_uses_patch_size_and_line_counts() {
        use tauminus_app::GitChanges;
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, DiffStats},
        };

        let repo = GitTestRepo::new("round6-large-recreated").await;
        let path = "nested/file with spaces";
        std::fs::create_dir(repo.0.join("nested")).unwrap();
        let old = "a".repeat(1023) + "\n";
        let new = "b".repeat(1023) + "\n";
        let body = old.repeat(130 * 1024);
        let file = repo.0.join(path);
        std::fs::write(&file, body).unwrap();
        repo.git(&["add", path]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        repo.git(&["rm", "--cached", path]).await;
        let index = repo.0.join(".git/index");
        let index_before = std::fs::read(&index).unwrap();
        let git = GitChanges::new(Arc::new(LocalHost::new()));
        let id = ProjectId::home();
        let scope = repo.scope();
        let diff = || git.diff(&id, &scope, path, DiffScope::Head);
        assert!(matches!(diff().await.unwrap().content, DiffContent::Empty));
        let mut edited = std::fs::OpenOptions::new().write(true).open(&file).unwrap();
        std::io::Write::write_all(&mut edited, new.as_bytes()).unwrap();
        assert!(matches!(
            diff().await.unwrap().content,
            DiffContent::Patch {
                stats: DiffStats {
                    additions: 1,
                    deletions: 1,
                    ..
                },
                ..
            }
        ));
        edited.set_len(127 * 1024 * 1024).unwrap();
        assert!(matches!(
            diff().await.unwrap().content,
            DiffContent::TooLarge {
                stats: Some(DiffStats {
                    additions: 1,
                    deletions: 3073,
                    binary: false,
                }),
                ..
            }
        ));
        assert_eq!(std::fs::read(index).unwrap(), index_before);
        assert!(!repo.0.join(".git/index.lock").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round8_head_comparison_matches_git_file_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        use tauminus_app::GitChanges;
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, DiffStats},
        };

        for (before, after, file_mode, changed) in [
            (0o644, 0o454, true, false),
            (0o644, 0o445, true, false),
            (0o755, 0o644, true, true),
            (0o644, 0o755, true, true),
            (0o755, 0o644, false, false),
            (0o644, 0o755, false, false),
        ] {
            let repo =
                GitTestRepo::new(&format!("round8-executable-{before}-{after}-{file_mode}")).await;
            let file = repo.0.join("file");
            std::fs::write(&file, b"same bytes\n").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(before)).unwrap();
            repo.git(&["add", "file"]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            repo.git(&[
                "config",
                "core.fileMode",
                if file_mode { "true" } else { "false" },
            ])
            .await;
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(after)).unwrap();
            assert_eq!(!repo.git(&["diff", "--", "file"]).await.is_empty(), changed);
            repo.git(&["rm", "--cached", "file"]).await;
            let git = GitChanges::new(Arc::new(LocalHost::new()));
            let diff = git
                .diff(&ProjectId::home(), &repo.scope(), "file", DiffScope::Head)
                .await
                .unwrap();
            if !changed {
                assert!(
                    matches!(diff.content, DiffContent::Empty),
                    "{before:o} -> {after:o}, fileMode={file_mode}: {diff:?}"
                );
                continue;
            }
            assert!(
                matches!(
                    diff.content,
                    DiffContent::Patch {
                        stats: DiffStats {
                            additions: 0,
                            deletions: 0,
                            binary: false
                        },
                        ..
                    }
                ),
                "{diff:?}"
            );
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn round9_head_comparison_matches_git_file_mode() {
        use std::os::unix::fs::PermissionsExt as _;
        use tauminus_app::GitChanges;
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffScope, DiffStats},
        };

        for changed in [false, true] {
            let repo = GitTestRepo::new(&format!("round9-global-filemode-{changed}")).await;
            let file = repo.0.join("file");
            std::fs::write(&file, b"same bytes\n").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
            repo.git(&["add", "file"]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            let home = repo.0.join("test-home");
            std::fs::create_dir(&home).unwrap();
            std::fs::write(home.join(".gitconfig"), "[core]\n fileMode = false\n").unwrap();
            repo.git(&["config", "--local", "--unset", "core.fileMode"])
                .await;
            if changed {
                repo.git(&["config", "--local", "core.fileMode", "true"])
                    .await;
            }
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            let native = Command::new("git")
                .arg("-C")
                .arg(&repo.0)
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", home.join("xdg"))
                .args(["diff", "--", "file"])
                .output()
                .await
                .unwrap();
            assert!(native.status.success(), "{native:?}");
            assert_eq!(!native.stdout.is_empty(), changed);
            repo.git(&["rm", "--cached", "file"]).await;
            let mut adapter = ObserveGit::new("", || {});
            adapter.home = Some(home);
            let git = GitChanges::new(Arc::new(adapter));
            let diff = git
                .diff(&ProjectId::home(), &repo.scope(), "file", DiffScope::Head)
                .await
                .unwrap();
            if !changed {
                assert!(matches!(diff.content, DiffContent::Empty), "{diff:?}");
                continue;
            }
            assert!(
                matches!(
                    diff.content,
                    DiffContent::Patch {
                        stats: DiffStats {
                            additions: 0,
                            deletions: 0,
                            binary: false
                        },
                        ..
                    }
                ),
                "{diff:?}"
            );
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn round7_windows_git_directories_refuse_parent_acl_inheritance() {
        use crate::local_fs::{git_test_dacl, set_test_dacl};

        let repo = GitTestRepo::new("round7-win-acl").await;
        let git_dir = repo.0.join(".git");
        std::fs::write(repo.0.join("file"), b"base\n").unwrap();
        repo.git(&["add", "file"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        set_test_dacl(&git_dir, "D:P(A;OICI;GA;;;WD)");
        let control = git_dir.join("inherited-control");
        std::fs::create_dir(&control).unwrap();
        assert!(git_test_dacl(&control).contains(";;;WD)"));
        let assert_private = |dir: &Path| {
            let dacl = git_test_dacl(dir);
            assert!(dacl.starts_with("D:P"), "{dacl}");
            assert_eq!(dacl.matches("(A;OICI;").count(), 3, "{dacl}");
            assert!(dacl.contains(";;;SY)") && dacl.contains(";;;BA)"), "{dacl}");
            assert!(!dacl.contains(";;;WD)"), "{dacl}");
        };
        let path = git_dir.to_str().unwrap();
        let mut argv = ["git", "--git-dir", path, "rev-parse", "HEAD"].map(str::to_owned);
        let policy = windows_snapshot_policy(&git_dir);
        let snapshot = GitSnapshotDir::prepare_at(&git_dir, &policy, &mut argv).unwrap();
        assert_private(snapshot.path());
        let frozen_dir = Path::new(&argv[2]);
        let private_file = frozen_dir.join("config");
        let inherited = git_test_dacl(&private_file);
        assert!(
            inherited.contains(";;;SY)") && !inherited.contains(";;;WD)"),
            "{inherited}"
        );
        let junction = frozen_dir.join("objects");
        assert!(junction.join("info").is_dir());
        let frozen_head = LocalHost::new()
            .run(&HostRef::Local, ExecRequest::new(argv.to_vec()))
            .await
            .unwrap();
        assert_eq!(frozen_head.code, Some(0));
        assert_eq!(frozen_head.stdout, repo.git(&["rev-parse", "HEAD"]).await);
        let snapshot_path = snapshot.path().to_owned();
        drop(snapshot);
        assert!(!snapshot_path.exists());
        assert!(git_dir.join("objects/info").is_dir());

        let transaction = IndexTransaction::begin(
            &GitIndexTransaction {
                reviewed_index: None,
                git_dir: git_dir.to_str().unwrap().into(),
                common_dir: git_dir.to_str().unwrap().into(),
                symbolic_ref: Some("refs/heads/main".into()),
                selection: None,
            },
            &[],
            &[],
        )
        .unwrap();
        let temp_index = transaction.temporary_index();
        assert_private(temp_index.parent().unwrap());
        let staged_acl = git_test_dacl(&temp_index);
        assert!(staged_acl.starts_with("D:P"), "{staged_acl}");
        assert!(
            !staged_acl.contains(";;;WD)") && !staged_acl.contains(";;;AU)"),
            "{staged_acl}"
        );
        drop(transaction);
        assert!(!temp_index.exists());
    }

    #[cfg(windows)]
    fn windows_index_transaction(git_dir: &Path) -> IndexTransaction {
        let path = git_dir.to_str().unwrap();
        IndexTransaction::begin(
            &GitIndexTransaction {
                reviewed_index: None,
                git_dir: path.into(),
                common_dir: path.into(),
                symbolic_ref: None,
                selection: None,
            },
            &[],
            &[],
        )
        .unwrap()
    }

    #[cfg(windows)]
    const CRASH_GIT_DIR: &str = "TAUMINUS_TEST_CRASH_GIT_DIR";

    #[cfg(windows)]
    #[test]
    fn windows_index_prepublication_crash_child() {
        let Some(path) = std::env::var_os(CRASH_GIT_DIR) else {
            return;
        };
        let transaction = windows_index_transaction(Path::new(&path));
        let temporary = transaction.temporary_index();
        std::fs::copy(Path::new(&path).join("empty-index-fixture"), &temporary).unwrap();
        transaction
            .worktree_locks
            .protect_git_index(&temporary)
            .unwrap();
        transaction
            .worktree_locks
            .publish_git_index_with(&temporary, transaction.had_index, || {
                // Terminate without running Drop for the stage, locks or private directory.
                std::process::exit(73);
            })
            .unwrap();
        panic!("publication passed the crash point");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_index_failure_and_crash_preserve_the_live_index() {
        for had_index in [false, true] {
            assert_windows_index_recovery(had_index).await;
        }
    }

    #[cfg(windows)]
    async fn assert_windows_index_recovery(had_index: bool) {
        use crate::local_fs::{git_test_dacl, git_test_link_count, set_test_dacl};
        use tauminus_app::GitChanges;
        use tauminus_domain::ProjectId;

        let repo = GitTestRepo::new(if had_index {
            "win-existing-index"
        } else {
            "win-first-index"
        })
        .await;
        let git_dir = repo.0.join(".git");
        let index = git_dir.join("index");
        set_test_dacl(&git_dir, "D:P(A;OICI;GA;;;WD)");
        std::fs::write(repo.0.join("file"), b"staged\n").unwrap();
        repo.git(&["add", "file"]).await;
        let original = std::fs::read(&index).unwrap();
        repo.git(&["update-index", "--force-remove", "--", "file"])
            .await;
        let empty = std::fs::read(&index).unwrap();
        std::fs::write(git_dir.join("empty-index-fixture"), &empty).unwrap();
        let original_acl = if had_index {
            std::fs::write(&index, &original).unwrap();
            set_test_dacl(&index, "D:P(A;;GA;;;WD)(A;;GR;;;AU)");
            let dacl = git_test_dacl(&index);
            assert!(dacl.contains(";;;AU)"), "{dacl}");
            Some(dacl)
        } else {
            std::fs::remove_file(&index).unwrap();
            None
        };
        let assert_original = || {
            if let Some(acl) = &original_acl {
                assert_eq!(std::fs::read(&index).unwrap(), original);
                assert_eq!(git_test_dacl(&index), *acl);
                assert_eq!(git_test_link_count(&index), 1);
            } else {
                assert_eq!(
                    std::fs::symlink_metadata(&index).unwrap_err().kind(),
                    std::io::ErrorKind::NotFound
                );
            }
        };
        let expected_acl = {
            let transaction = windows_index_transaction(&git_dir);
            let expected_acl = original_acl.clone().unwrap_or_else(|| {
                let acl = git_test_dacl(&git_dir.join("index.lock"));
                assert!(acl.contains(";;;WD)"), "{acl}");
                acl
            });
            assert_windows_index_prepublication_failure(
                &transaction,
                &git_dir,
                &empty,
                &expected_acl,
                assert_original,
            );
            expected_acl
        };

        let child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "local_host::cancellation_tests::windows_index_prepublication_crash_child",
            ])
            .env(CRASH_GIT_DIR, &git_dir)
            .output()
            .await
            .unwrap();
        assert_eq!(child.status.code(), Some(73), "{child:?}");
        assert_original();
        let orphan = windows_index_stages(&git_dir).pop().unwrap();
        assert_eq!(std::fs::read(&orphan).unwrap(), empty);
        assert_eq!(git_test_link_count(&orphan), 1);
        assert_eq!(git_test_dacl(&orphan), expected_acl);
        for lock in ["index.lock", "HEAD.lock"] {
            std::fs::remove_file(git_dir.join(lock)).unwrap();
        }

        let git = GitChanges::new(Arc::new(LocalHost::new()));
        git.unstage(&ProjectId::home(), &repo.scope(), &["file".into()])
            .await
            .unwrap();
        if !had_index {
            assert_original();
            let retry = windows_index_transaction(&git_dir);
            std::fs::write(retry.temporary_index(), &empty).unwrap();
            retry.publish(&[], &[]).unwrap();
        }
        assert_eq!(repo.git(&["ls-files", "--stage"]).await, b"");
        assert_eq!(git_test_dacl(&index), expected_acl);
        assert_eq!(git_test_link_count(&index), 1);
        assert_eq!(windows_index_stages(&git_dir), [orphan]);
    }

    #[cfg(windows)]
    fn assert_windows_index_prepublication_failure(
        transaction: &IndexTransaction,
        git_dir: &Path,
        empty: &[u8],
        expected_acl: &str,
        assert_original: impl Fn(),
    ) {
        use crate::local_fs::git_test_dacl;

        let temporary = transaction.temporary_index();
        std::fs::write(&temporary, empty).unwrap();
        transaction
            .worktree_locks
            .protect_git_index(&temporary)
            .unwrap();
        let error = transaction
            .worktree_locks
            .publish_git_index_with(&temporary, transaction.had_index, || {
                assert_original();
                let stages = windows_index_stages(git_dir);
                assert_eq!(stages.len(), 1);
                assert_eq!(git_test_dacl(&stages[0]), expected_acl);
                assert_eq!(
                    std::fs::File::open(&stages[0]).unwrap_err().raw_os_error(),
                    Some(32)
                );
                let private = git_test_dacl(&temporary);
                assert!(
                    private.starts_with("D:P") && !private.contains(";;;WD)"),
                    "{private}"
                );
                Err(std::io::Error::other("injected prepublication failure"))
            })
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("injected prepublication failure")
        );
        assert_original();
        assert_eq!(windows_index_stages(git_dir), [] as [PathBuf; 0]);
    }

    #[cfg(windows)]
    fn windows_index_stages(git_dir: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(git_dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("tm-stage.")
            })
            .collect()
    }

    #[cfg(windows)]
    fn windows_snapshot_policy(git_dir: &Path) -> GitReadSnapshot {
        let path = git_dir.to_str().unwrap();
        let config = git_dir.join("config");
        let config_path = config.to_str().unwrap();
        let baseline = inspect_file(config_path).unwrap().unwrap();
        GitReadSnapshot {
            git_dir: path.into(),
            common_dir: path.into(),
            config: PathPin::FileSnapshot {
                path: config_path.into(),
                id: baseline.id,
                sha256: sha256_hex(&baseline.bytes),
            },
            worktree_config: PathPin::Absent {
                path: git_dir.join("config.worktree").to_str().unwrap().into(),
            },
            info_attributes: PathPin::Absent {
                path: git_dir.join("info/attributes").to_str().unwrap().into(),
            },
            excludes_file: None,
            attributes_file: None,
            untracked_comparison: false,
            blob_comparison: None,
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn round6_windows_read_uses_frozen_git_dir() {
        let repo = GitTestRepo::new("round6-win-snapshot").await;
        repo.git(&["config", "core.abbrev", "12"]).await;
        let git_dir = repo.0.join(".git");
        let path = git_dir.to_str().unwrap();
        let mut request = ExecRequest::new(
            ["git", "--git-dir", path, "rev-parse", "--absolute-git-dir"]
                .map(str::to_owned)
                .to_vec(),
        );
        request.git_snapshot = Some(windows_snapshot_policy(&git_dir));
        let output = LocalHost::new()
            .run(&HostRef::Local, request.clone())
            .await
            .unwrap();
        assert_eq!(output.code, Some(0));
        assert!(String::from_utf8_lossy(&output.stdout).contains("tm-git."));

        let mut argv = [
            "git",
            "--git-dir",
            path,
            "config",
            "--local",
            "--get",
            "core.abbrev",
        ]
        .map(str::to_owned);
        let snapshot =
            GitSnapshotDir::prepare(request.git_snapshot.as_ref().unwrap(), &mut argv).unwrap();
        assert_ne!(argv[2], path);
        repo.git(&["config", "core.abbrev", "8"]).await;
        let frozen = LocalHost::new()
            .run(&HostRef::Local, ExecRequest::new(argv.to_vec()))
            .await
            .unwrap();
        assert_eq!(frozen.code, Some(0));
        assert_eq!(frozen.stdout.trim_ascii(), b"12");
        drop(snapshot);
        assert_eq!(
            repo.git(&["config", "--local", "--get", "core.abbrev"])
                .await
                .trim_ascii(),
            b"8"
        );
        assert!(git_dir.join("objects").is_dir());
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn stage_does_not_recurse_when_a_selected_file_becomes_a_directory() {
        for (tag, tracked, deletion) in [
            ("untracked-to-dir", false, false),
            ("tracked-to-dir", true, false),
            ("tracked-to-dir-with-deletion", true, true),
            ("untracked-to-dir-with-deletion", false, true),
        ] {
            let repo = GitTestRepo::new(tag).await;
            let target = repo.0.join("target");
            if tracked {
                std::fs::write(&target, "before\n").unwrap();
            }
            std::fs::write(repo.0.join("deleted"), "old\n").unwrap();
            repo.git(&["add", "."]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            std::fs::write(&target, "modified file\n").unwrap();
            let before = repo.git(&["ls-files", "--stage"]).await;
            let mut paths = vec!["target".into()];
            if deletion {
                std::fs::remove_file(repo.0.join("deleted")).unwrap();
                paths.push("deleted".into());
            }
            // Cover both the former command and the exact-path replacement.
            let adapter = ObserveGit::intercept("update-index", None, true, async move {
                std::fs::remove_file(&target).unwrap();
                std::fs::create_dir(&target).unwrap();
                std::fs::write(target.join("secret.txt"), "never stage this\n").unwrap();
                Ok(())
            });
            let git = tauminus_app::GitChanges::new(Arc::new(adapter));
            let outcome = git
                .stage(&tauminus_domain::ProjectId::home(), &repo.scope(), &paths)
                .await;
            let after = repo.git(&["ls-files", "--stage"]).await;
            assert!(
                !String::from_utf8_lossy(&after).contains("secret.txt"),
                "{tag}"
            );
            if !tracked || !deletion {
                assert!(outcome.is_err(), "{tag}: {outcome:?}");
                assert_eq!(before, after, "{tag}");
            }
        }
    }

    #[tokio::test]
    async fn unstage_exact_deletion_with_independent_added_descendant() {
        let repo = GitTestRepo::new("unstage-independent-descendant").await;
        let parent = repo.0.join("target");
        std::fs::write(&parent, b"original file").unwrap();
        repo.git(&["add", "target"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        let original = repo.git(&["ls-files", "-s", "-z"]).await;
        std::fs::remove_file(&parent).unwrap();
        std::fs::create_dir(&parent).unwrap();
        let child = parent.join("child");
        std::fs::write(&child, b"unrelated staged bytes").unwrap();
        repo.git(&["add", "-A"]).await;
        let staged = repo.git(&["diff", "--cached", "--name-status", "-M"]).await;
        assert_eq!(staged, b"D\ttarget\nA\ttarget/child\n");
        let before = repo.git(&["ls-files", "-s", "-z"]).await;
        std::fs::write(&child, b"newer worktree bytes").unwrap();
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        let id = tauminus_domain::ProjectId::home();
        let scope = repo.scope();
        assert!(git.unstage(&id, &scope, &["target".into()]).await.is_err());
        assert_eq!(repo.git(&["ls-files", "-s", "-z"]).await, before);
        git.unstage(&id, &scope, &["target".into(), "target/child".into()])
            .await
            .unwrap();
        assert_eq!(repo.git(&["ls-files", "-s", "-z"]).await, original);
        assert_eq!(std::fs::read(child).unwrap(), b"newer worktree bytes");
    }

    #[tokio::test]
    async fn unstage_rename_with_a_separate_deletion_at_its_destination() {
        for (destination, deleted) in [("target", "target/child"), ("target/child", "target")] {
            let tag = format!("rename-destination-{}", destination.replace('/', "-"));
            let repo = GitTestRepo::new(&tag).await;
            let root = &repo.0;
            let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
            let scope = &repo.scope();
            if deleted == "target/child" {
                std::fs::create_dir(root.join("target")).unwrap();
                std::fs::write(root.join("target/sibling"), b"independent sibling").unwrap();
            }
            std::fs::write(root.join("old.txt"), b"rename source").unwrap();
            std::fs::write(root.join(deleted), b"separate deletion").unwrap();
            repo.git(&["add", "."]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            std::fs::write(root.join("keep"), b"unrelated staging").unwrap();
            repo.git(&["add", "keep"]).await;
            if deleted == "target/child" {
                repo.git(&["rm", "--", "target/sibling"]).await;
            }
            let with_deletion_restored = repo.git(&["ls-files", "-s", "-z"]).await;
            repo.git(&["rm", "--", deleted]).await;
            let with_deletion_staged = repo.git(&["ls-files", "-s", "-z"]).await;
            if destination == "target/child" {
                std::fs::create_dir(root.join("target")).unwrap();
            }
            std::fs::rename(root.join("old.txt"), root.join(destination)).unwrap();
            let id = tauminus_domain::ProjectId::home();
            for (endpoint, together) in [(destination, false), ("old.txt", true)] {
                std::fs::write(root.join(destination), b"rename source").unwrap();
                repo.git(&["add", "-A"]).await;
                let staged = repo.git(&["diff", "--cached", "--name-status", "-M"]).await;
                assert!(
                    std::str::from_utf8(&staged)
                        .unwrap()
                        .lines()
                        .any(|line| line == format!("R100\told.txt\t{destination}"))
                );
                std::fs::write(root.join(destination), b"newer worktree bytes").unwrap();
                let mut selection = vec![endpoint.to_owned()];
                if together {
                    selection.push(deleted.to_owned());
                }
                git.unstage(&id, scope, &selection).await.unwrap();
                let expected = if together {
                    &with_deletion_restored
                } else {
                    &with_deletion_staged
                };
                assert_eq!(&repo.git(&["ls-files", "-s", "-z"]).await, expected);
                assert_eq!(
                    std::fs::read(root.join(destination)).unwrap(),
                    b"newer worktree bytes"
                );
                assert!(!root.join("old.txt").exists());
            }
        }
    }

    #[tokio::test]
    async fn inspect_file_distinguishes_blocked_children_from_unsafe_final_entries() {
        let repo = GitTestRepo::new("inspect-blocked-child").await;
        let blocker = repo.0.join("large-file");
        std::fs::File::create(&blocker)
            .unwrap()
            .set_len(MAX_PINNED_FILE_BYTES as u64 + 1)
            .unwrap();
        assert!(
            inspect_file(blocker.join(".gitattributes").to_str().unwrap())
                .unwrap()
                .is_none()
        );
        assert!(inspect_file(blocker.to_str().unwrap()).is_err());
        assert!(inspect_file(repo.0.to_str().unwrap()).is_err());
        #[cfg(unix)]
        {
            let link = repo.0.join("link");
            std::os::unix::fs::symlink(&blocker, &link).unwrap();
            assert!(inspect_file(link.to_str().unwrap()).is_err());
        }
    }

    #[tokio::test]
    async fn stage_exact_file_directory_replacements() {
        use tauminus_domain::git_status::{DiffContent, DiffScope};

        for (removed, added) in [
            ("target[ab]", "target[ab]/child"),
            ("target[ab]/child", "target[ab]"),
        ] {
            let tag = format!("stage-df-{}", removed.replace('/', "-"));
            let repo = GitTestRepo::new(&tag).await;
            let root = &repo.0;
            let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
            let scope = &repo.scope();
            if removed == "target[ab]/child" {
                std::fs::create_dir(root.join("target[ab]")).unwrap();
            }
            std::fs::write(root.join(removed), b"removed blob\n").unwrap();
            repo.git(&["add", "."]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            std::fs::remove_file(root.join(removed)).unwrap();
            if removed == "target[ab]" {
                std::fs::create_dir(root.join("target[ab]")).unwrap();
            } else {
                std::fs::remove_dir(root.join("target[ab]")).unwrap();
            }
            std::fs::write(root.join(added), b"replacement blob\n").unwrap();
            std::fs::create_dir(root.join("plain")).unwrap();
            std::fs::write(root.join("plain/nested"), b"unselected").unwrap();
            std::fs::write(root.join("extra"), b"another selected file").unwrap();
            std::fs::write(root.join("keep"), b"preexisting staged blob").unwrap();
            repo.git(&["add", "keep"]).await;
            let initial = repo.git(&["write-tree"]).await;
            let initial = std::str::from_utf8(&initial).unwrap().trim();
            std::fs::write(root.join("keep"), b"newer worktree bytes").unwrap();
            let id = tauminus_domain::ProjectId::home();
            assert!(git.stage(&id, scope, &["plain".into()]).await.is_err());
            for scope_kind in [DiffScope::Unstaged, DiffScope::Head, DiffScope::Staged] {
                if scope_kind == DiffScope::Staged {
                    repo.git(&["--literal-pathspecs", "add", "-A", "--", "target[ab]"])
                        .await;
                }
                for (name, text, additions, deletions) in [
                    (removed, "removed blob", 0, 1),
                    (added, "replacement blob", 1, 0),
                ] {
                    let diff = git.diff(&id, scope, name, scope_kind).await.unwrap();
                    let DiffContent::Patch { hunks, stats } = diff.content else {
                        panic!("expected patch for {name} in {scope_kind:?}");
                    };
                    assert_eq!((stats.additions, stats.deletions), (additions, deletions));
                    let lines: Vec<_> = hunks
                        .iter()
                        .flat_map(|h| h.lines.iter().map(|l| l.text.as_str()))
                        .collect();
                    assert_eq!(lines, [text], "{name} in {scope_kind:?}");
                }
                assert!(git.diff(&id, scope, "plain", scope_kind).await.is_err());
            }
            for selected in [
                vec![removed],
                vec![added],
                vec![removed, added],
                vec![added, removed],
                vec!["extra", added, removed],
            ] {
                repo.git(&["read-tree", initial]).await;
                let request = selected.iter().map(|p| (*p).to_owned()).collect::<Vec<_>>();
                let result = git.stage(&id, scope, &request).await;
                let actual = repo.git(&["write-tree"]).await;
                repo.git(&["read-tree", initial]).await;
                if selected.contains(&removed) {
                    result.unwrap();
                    repo.git(&["update-index", "--force-remove", "--", removed])
                        .await;
                    for path in selected.iter().filter(|p| **p != removed) {
                        repo.git(&["update-index", "--add", "--", path]).await;
                    }
                } else {
                    assert!(result.is_err(), "{selected:?}");
                }
                assert_eq!(actual, repo.git(&["write-tree"]).await, "{selected:?}");
                assert_eq!(
                    std::fs::read(root.join(added)).unwrap(),
                    b"replacement blob\n"
                );
                assert_eq!(
                    std::fs::read(root.join("keep")).unwrap(),
                    b"newer worktree bytes"
                );
            }
        }
    }

    #[tokio::test]
    async fn unstage_rename_with_a_separate_child_at_its_source() {
        assert_unstage_rename_with_replaced_source("target", "target/child").await;
    }

    #[tokio::test]
    async fn unstage_rename_with_a_separate_parent_at_its_source() {
        assert_unstage_rename_with_replaced_source("target/child", "target").await;
    }

    async fn assert_unstage_rename_with_replaced_source(source: &str, replacement: &str) {
        let tag = format!("rename-source-{}", source.replace('/', "-"));
        let repo = GitTestRepo::new(&tag).await;
        let root = &repo.0;
        if source == "target/child" {
            std::fs::create_dir(root.join("target")).unwrap();
            std::fs::write(root.join("target/sibling"), b"sibling bytes").unwrap();
        }
        std::fs::write(root.join(source), b"original blob").unwrap();
        repo.git(&["add", "target"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(root.join("keep"), b"independent staged change").unwrap();
        repo.git(&["add", "keep"]).await;
        if source == "target/child" {
            repo.git(&["rm", "--", "target/sibling"]).await;
        }
        let expected_tree = repo.git(&["write-tree"]).await;
        std::fs::rename(root.join(source), root.join("moved")).unwrap();
        if source == "target" {
            std::fs::create_dir(root.join("target")).unwrap();
        } else {
            std::fs::remove_dir(root.join("target")).unwrap();
        }
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        let id = tauminus_domain::ProjectId::home();
        let scope = &repo.scope();
        for together in [true, false] {
            std::fs::write(root.join("moved"), b"original blob").unwrap();
            std::fs::write(root.join(replacement), b"independently staged bytes").unwrap();
            repo.git(&["add", "-A", "--", "target", "moved"]).await;
            let staged = repo.git(&["diff", "--cached", "--name-status", "-M"]).await;
            assert!(
                String::from_utf8(staged)
                    .unwrap()
                    .lines()
                    .any(|line| line == format!("R100\t{source}\tmoved"))
            );
            let before = repo.git(&["write-tree"]).await;
            std::fs::write(root.join("moved"), b"newer destination").unwrap();
            std::fs::write(root.join(replacement), b"newer replacement").unwrap();
            assert!(git.unstage(&id, scope, &["moved".into()]).await.is_err());
            assert_eq!(repo.git(&["write-tree"]).await, before);
            assert_eq!(
                repo.git(&["show", &format!(":{replacement}")]).await,
                b"independently staged bytes"
            );
            if together {
                git.unstage(&id, scope, &["moved".into(), replacement.into()])
                    .await
                    .unwrap();
            } else {
                git.unstage(&id, scope, &[replacement.into()])
                    .await
                    .unwrap();
                git.unstage(&id, scope, &[source.into()]).await.unwrap();
            }
            assert_eq!(repo.git(&["write-tree"]).await, expected_tree);
            assert_eq!(
                std::fs::read(root.join("moved")).unwrap(),
                b"newer destination"
            );
            assert_eq!(
                std::fs::read(root.join(replacement)).unwrap(),
                b"newer replacement"
            );
            assert!(!root.join(".git/index.lock").exists());
        }
    }

    #[tokio::test]
    async fn diff_old_side_of_staged_rename_into_its_former_path() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::{
            ProjectId,
            git_status::{DiffContent, DiffLineKind, DiffScope},
        };

        let repo = GitTestRepo::new("diff-nested-rename").await;
        let root = &repo.0;
        std::fs::write(root.join("target"), b"original content\n").unwrap();
        repo.git(&["add", "target"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::rename(root.join("target"), root.join("moved")).unwrap();
        std::fs::create_dir_all(root.join("target/other")).unwrap();
        std::fs::rename(root.join("moved"), root.join("target/child")).unwrap();
        std::fs::write(root.join("target/other/sibling"), b"separately staged\n").unwrap();
        repo.git(&["add", "-A"]).await;
        std::fs::write(root.join("target/child"), b"original content\nnew edit\n").unwrap();
        std::fs::write(root.join("target/loose"), b"untracked\n").unwrap();
        let head = repo.git(&["rev-parse", "HEAD"]).await;
        let index = std::fs::read(root.join(".git/index")).unwrap();

        let git = GitChanges::new(Arc::new(LocalHost::new()));
        let project = repo.scope();
        let id = ProjectId::home();
        let diff = |path, scope| git.diff(&id, &project, path, scope);
        for (scope, added_at_dest) in [(DiffScope::Staged, 0), (DiffScope::Head, 1)] {
            let old = diff("target", scope).await.unwrap();
            assert_eq!(old.path, "target");
            assert_eq!(old.orig_path, None);
            let DiffContent::Patch { hunks, stats } = old.content else {
                panic!("expected deletion of the old file in {scope:?}");
            };
            assert_eq!((stats.additions, stats.deletions), (0, 1));
            assert_eq!(hunks[0].lines[0].kind, DiffLineKind::Deletion);
            assert_eq!(hunks[0].lines[0].text, "original content");
            let dest = diff("target/child", scope).await.unwrap();
            assert_eq!(dest.path, "target/child");
            assert_eq!(dest.orig_path.as_deref(), Some("target"));
            let DiffContent::Patch { stats, .. } = dest.content else {
                panic!("expected the rename at the destination in {scope:?}");
            };
            assert_eq!((stats.additions, stats.deletions), (added_at_dest, 0));
        }
        assert_eq!(
            diff("target", DiffScope::Unstaged).await.unwrap().content,
            DiffContent::Empty
        );
        for (path, scope, added) in [
            ("target/child", DiffScope::Unstaged, "new edit"),
            (
                "target/other/sibling",
                DiffScope::Staged,
                "separately staged",
            ),
            ("target/loose", DiffScope::Unstaged, "untracked"),
        ] {
            let result = diff(path, scope).await.unwrap();
            assert_eq!(result.path, path);
            assert_eq!(result.orig_path, None);
            let DiffContent::Patch { hunks, stats } = result.content else {
                panic!("expected an addition for {path}");
            };
            assert_eq!((stats.additions, stats.deletions), (1, 0));
            assert!(
                hunks[0]
                    .lines
                    .iter()
                    .any(|line| line.kind == DiffLineKind::Addition && line.text == added)
            );
        }
        for path in ["target/other", "target/", "target/../target"] {
            assert!(
                matches!(
                    diff(path, DiffScope::Head).await,
                    Err(GitError::InvalidPath(_))
                ),
                "{path}"
            );
        }
        assert!(matches!(
            git.stage(&id, &project, &["target".into()]).await,
            Err(GitError::InvalidPath(_))
        ));
        assert_eq!(repo.git(&["rev-parse", "HEAD"]).await, head);
        assert_eq!(std::fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(
            std::fs::read(root.join("target/child")).unwrap(),
            b"original content\nnew edit\n"
        );
        assert_eq!(
            std::fs::read(root.join("target/other/sibling")).unwrap(),
            b"separately staged\n"
        );
        assert_eq!(
            std::fs::read(root.join("target/loose")).unwrap(),
            b"untracked\n"
        );
    }

    #[tokio::test]
    async fn unstage_nested_rename_from_parent_to_child() {
        assert_nested_rename_unstages("target", "target/child").await;
    }

    #[tokio::test]
    async fn unstage_nested_rename_from_child_to_parent() {
        assert_nested_rename_unstages("target/child", "target").await;
    }

    async fn assert_nested_rename_unstages(source: &str, dest: &str) {
        let repo = GitTestRepo::new(&format!("unstage-rename-{}", source.replace('/', "-"))).await;
        let root = &repo.0;
        if source.contains('/') {
            std::fs::create_dir(root.join("target")).unwrap();
        }
        std::fs::write(root.join(source), b"committed bytes").unwrap();
        repo.git(&["add", "--", source]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::create_dir(root.join("other")).unwrap();
        std::fs::write(root.join("other/keep"), b"independent staged bytes").unwrap();
        repo.git(&["add", "--", "other/keep"]).await;
        let expected_tree = repo.git(&["write-tree"]).await;
        std::fs::remove_file(root.join(source)).unwrap();
        if dest.contains('/') {
            std::fs::create_dir(root.join("target")).unwrap();
        } else {
            std::fs::remove_dir(root.join("target")).unwrap();
        }
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        for selected in [dest, source] {
            std::fs::write(root.join(dest), b"committed bytes").unwrap();
            repo.git(&["add", "-A", "--", "target"]).await;
            let staged = repo.git(&["diff", "--cached", "--name-status", "-M"]).await;
            assert!(
                String::from_utf8(staged)
                    .unwrap()
                    .lines()
                    .any(|line| line == format!("R100\t{source}\t{dest}"))
            );
            std::fs::write(root.join(dest), b"newer working copy").unwrap();
            let before = repo.git(&["write-tree"]).await;
            let id = tauminus_domain::ProjectId::home();
            assert!(
                git.unstage(&id, &repo.scope(), &["other".into()])
                    .await
                    .is_err()
            );
            assert_eq!(repo.git(&["write-tree"]).await, before);
            if dest.contains('/') {
                let sibling = "target/sibling";
                std::fs::write(root.join(sibling), b"separately staged sibling").unwrap();
                repo.git(&["add", "--", sibling]).await;
                let with_sibling = repo.git(&["write-tree"]).await;
                std::fs::write(root.join(sibling), b"newer sibling edit").unwrap();
                assert!(
                    git.unstage(&id, &repo.scope(), &[selected.into()])
                        .await
                        .is_err()
                );
                assert_eq!(repo.git(&["write-tree"]).await, with_sibling);
                assert_eq!(
                    std::fs::read(root.join(sibling)).unwrap(),
                    b"newer sibling edit"
                );
                repo.git(&["restore", "--staged", "--", sibling]).await;
                std::fs::remove_file(root.join(sibling)).unwrap();
            }
            git.unstage(&id, &repo.scope(), &[selected.into()])
                .await
                .unwrap();
            assert_eq!(repo.git(&["write-tree"]).await, expected_tree, "{selected}");
            assert_eq!(
                std::fs::read(root.join(dest)).unwrap(),
                b"newer working copy"
            );
            assert!(!root.join(".git/index.lock").exists());
        }
    }

    #[tokio::test]
    async fn unstage_preserves_unselected_index_entries_on_file_directory_conflicts() {
        for restore_child in [false, true] {
            let repo = GitTestRepo::new(&format!("unstage-conflict-{restore_child}")).await;
            let parent = repo.0.join("target");
            let child = parent.join("child");
            let (selected, concurrent) = if restore_child {
                std::fs::create_dir(&parent).unwrap();
                ("target/child", "target")
            } else {
                ("target", "target/child")
            };
            std::fs::write(repo.0.join(selected), "base\n").unwrap();
            std::fs::write(repo.0.join("also"), "base\n").unwrap();
            repo.git(&["add", "--", "also", selected]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            std::fs::write(repo.0.join(selected), "first staged change\n").unwrap();
            std::fs::write(repo.0.join("also"), "keep this staged\n").unwrap();
            repo.git(&["add", "--", "also", selected]).await;
            let root = repo.0.clone();
            let adapter =
                ObserveGit::intercept("update-index", Some("--index-info"), true, async move {
                    if restore_child {
                        std::fs::remove_file(&child).unwrap();
                        std::fs::remove_dir(&parent).unwrap();
                    } else {
                        std::fs::remove_file(&parent).unwrap();
                        std::fs::create_dir(&parent).unwrap();
                    }
                    let file = root.join(concurrent);
                    std::fs::write(&file, "independently staged\n").unwrap();
                    assert!(
                        Command::new("git")
                            .arg("-C")
                            .arg(&root)
                            .args(["add", "-A"])
                            .status()
                            .await
                            .unwrap()
                            .success()
                    );
                    std::fs::write(&file, "newer worktree edit\n").unwrap();
                    Ok(())
                });
            let git = tauminus_app::GitChanges::new(Arc::new(adapter));
            let result = git
                .unstage(
                    &tauminus_domain::ProjectId::home(),
                    &repo.scope(),
                    &["also".into(), selected.into()],
                )
                .await;
            assert_eq!(
                std::fs::read(repo.0.join(concurrent)).unwrap(),
                b"newer worktree edit\n"
            );
            assert_eq!(
                repo.git(&["ls-files", "-z"]).await,
                format!("also\0{concurrent}\0").as_bytes(),
                "{selected}: {result:?}"
            );
            assert_eq!(
                repo.git(&["show", &format!(":{concurrent}")]).await,
                b"independently staged\n"
            );
            assert!(result.is_err(), "{selected}: {result:?}");
            assert_eq!(repo.git(&["show", ":also"]).await, b"keep this staged\n");
            assert!(!repo.0.join(".git/index.lock").exists());
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn unstage_preserves_a_descendant_staged_after_preflight() {
        let repo = GitTestRepo::new("unstage-exact-path").await;
        repo.git(&["commit", "--allow-empty", "-qm", "base"]).await;
        let target = repo.0.join("target");
        std::fs::write(&target, "staged\n").unwrap();
        repo.git(&["add", "target"]).await;
        let root = repo.0.clone();
        let adapter = ObserveGit::intercept("update-index", None, true, async move {
            std::fs::remove_file(&target).unwrap();
            std::fs::create_dir(&target).unwrap();
            std::fs::write(target.join("child"), "stage this separately\n").unwrap();
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(root)
                    .args(["add", "-A"])
                    .status()
                    .await
                    .unwrap()
                    .success()
            );
            Ok(())
        });
        let git = tauminus_app::GitChanges::new(Arc::new(adapter));
        git.unstage(
            &tauminus_domain::ProjectId::home(),
            &repo.scope(),
            &["target".into()],
        )
        .await
        .unwrap();
        assert_eq!(repo.git(&["ls-files"]).await, b"target/child\n");
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn passive_reads_refuse_content_requiring_an_active_clean_filter() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::git_status::{DiffScope, RefreshTrigger};

        let repo = GitTestRepo::new("canonical-clean-filter").await;
        repo.git(&[
            "config",
            "filter.norm.clean",
            "printf ran >> marker; tr a-z A-Z",
        ])
        .await;
        std::fs::write(repo.0.join(".gitattributes"), "*.txt filter=norm\n").unwrap();
        std::fs::write(repo.0.join("norm.txt"), "hello\n").unwrap();
        std::fs::write(repo.0.join("plain.rs"), "before\n").unwrap();
        repo.git(&["add", ".gitattributes", "norm.txt", "plain.rs"])
            .await;
        repo.git(&["commit", "-qm", "base"]).await;
        assert_eq!(repo.git(&["show", "HEAD:norm.txt"]).await, b"HELLO\n");
        let file = repo.0.join("norm.txt");
        std::fs::File::open(&file)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(10))
            .unwrap();
        assert_eq!(
            repo.git(&["status", "--porcelain=v2", "--untracked-files=no"])
                .await,
            b""
        );
        let marker = repo.0.join("marker");
        assert!(marker.exists());
        std::fs::remove_file(&marker).unwrap();
        std::fs::File::open(&file)
            .unwrap()
            .set_modified(std::time::SystemTime::UNIX_EPOCH + Duration::from_secs(20))
            .unwrap();
        let git = GitChanges::new(Arc::new(LocalHost::new()));
        let id = tauminus_domain::ProjectId::home();
        let scope = repo.scope();
        let status = git.status(&id, &scope, RefreshTrigger::Manual).await;
        assert!(
            matches!(status, Err(GitError::Unavailable(message)) if message.contains("clean filters"))
        );
        for mode in [DiffScope::Unstaged, DiffScope::Head] {
            let result = git.diff(&id, &scope, "norm.txt", mode).await;
            assert!(
                matches!(result, Err(GitError::Unavailable(message)) if message.contains("clean filters"))
            );
        }
        assert!(
            git.diff(&id, &scope, "norm.txt", DiffScope::Staged)
                .await
                .is_ok()
        );
        std::fs::write(repo.0.join("plain.rs"), "unfiltered change\n").unwrap();
        assert!(
            git.diff(&id, &scope, "plain.rs", DiffScope::Unstaged)
                .await
                .is_ok()
        );
        assert!(!marker.exists());
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn attribute_discovery_is_bounded_by_matching_paths_in_large_trees() {
        use std::io::Write as _;
        use tauminus_app::GitChanges;
        use tauminus_domain::git_status::{
            DiffContent, DiffScope, MAX_STATUS_BYTES, RefreshTrigger,
        };

        for (tag, format, count, with_attrs) in [
            ("large-clean-tree", "sha1", 90_000, false),
            ("large-nested-attributes", "sha256", 26_000, true),
        ] {
            let repo = GitTestRepo::new(tag).await;
            if format == "sha256" {
                std::fs::remove_dir_all(repo.0.join(".git")).unwrap();
                repo.git(&["init", "-q", "--object-format=sha256"]).await;
            }
            let mut import = std::process::Command::new("git")
                .arg("-C")
                .arg(&repo.0)
                .args(["fast-import", "--quiet"])
                .stdin(Stdio::piped())
                .spawn()
                .unwrap();
            let mut input = std::io::BufWriter::new(import.stdin.take().unwrap());
            let rule = "/tracked.dat -diff\n";
            write!(
                input,
                "blob\nmark :1\ndata 5\nbase\n\nblob\nmark :2\ndata {}\n{rule}\n",
                rule.len()
            )
            .unwrap();
            let target = repo.git(&["symbolic-ref", "HEAD"]).await;
            write!(
                input,
                "commit {}\ncommitter Test <test@example.net> 1000000000 +0000\ndata 4\nbase\n",
                String::from_utf8_lossy(&target).trim()
            )
            .unwrap();
            let prefix = "x".repeat(115);
            for n in 0..count {
                writeln!(input, "M 100644 :1 bulk/{:03}/{prefix}-{n:05}", n / 1000).unwrap();
            }
            let directories = ["", "dir/sub/", ".hidden/"];
            if with_attrs {
                for dir in directories {
                    writeln!(
                        input,
                        "M 100644 :2 {dir}.gitattributes\nM 100644 :1 {dir}tracked.dat"
                    )
                    .unwrap();
                }
            }
            input.write_all(b"\ndone\n").unwrap();
            input.flush().unwrap();
            drop(input);
            assert!(import.wait().unwrap().success());
            repo.git(&["reset", "--hard", "-q", "HEAD"]).await;
            if !with_attrs {
                assert!(repo.git(&["ls-tree", "-rz", "HEAD"]).await.len() > MAX_STATUS_BYTES);
            }
            let git = GitChanges::new(Arc::new(LocalHost::new()));
            let id = tauminus_domain::ProjectId::home();
            let scope = repo.scope();
            let status = git
                .status(&id, &scope, RefreshTrigger::Manual)
                .await
                .unwrap();
            assert!(!status.status.truncated);
            assert_eq!(status.status.entries, []);
            if with_attrs {
                for dir in directories {
                    let path = format!("{dir}tracked.dat");
                    std::fs::write(repo.0.join(&path), "changed\n").unwrap();
                    let diff = git.diff(&id, &scope, &path, DiffScope::Head).await.unwrap();
                    assert!(
                        matches!(diff.content, DiffContent::Binary { .. }),
                        "{path}: {diff:?}"
                    );
                    let attributes = repo.0.join(format!("{dir}.gitattributes"));
                    std::fs::write(&attributes, "/tracked.dat filter=inactive\n").unwrap();
                    assert!(matches!(
                        git.diff(&id, &scope, &path, DiffScope::Head).await,
                        Err(tauminus_app::GitError::Unavailable(_))
                    ));
                    std::fs::write(attributes, rule).unwrap();
                }
            }
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn attribute_discovery_leaves_unrelated_partial_clone_blobs_missing() {
        use tauminus_domain::git_status::RefreshTrigger;

        let origin = GitTestRepo::new("blobless-origin").await;
        std::fs::write(origin.0.join("tracked"), "content stays on the server\n").unwrap();
        origin
            .git(&["config", "uploadpack.allowFilter", "true"])
            .await;
        origin.git(&["add", "."]).await;
        origin.git(&["commit", "-qm", "base"]).await;
        let clone = GitTestRepo::new("blobless-clone").await;
        std::fs::remove_dir_all(clone.0.join(".git")).unwrap();
        let url = format!("file://{}", origin.0.display());
        clone
            .git(&[
                "clone",
                "-q",
                "--no-checkout",
                "--filter=blob:none",
                &url,
                ".",
            ])
            .await;
        let missing_blobs = || async {
            clone
                .git(&["rev-list", "--objects", "--missing=print", "HEAD"])
                .await
                .split(|byte| *byte == b'\n')
                .filter(|line| line.starts_with(b"?"))
                .map(<[u8]>::to_vec)
                .collect::<Vec<_>>()
        };
        let before = missing_blobs().await;
        assert_eq!(before.len(), 1);
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        git.status(
            &tauminus_domain::ProjectId::home(),
            &clone.scope(),
            RefreshTrigger::Manual,
        )
        .await
        .unwrap();
        assert_eq!(missing_blobs().await, before);
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn late_attribute_sources_are_excluded_or_rejected_before_git_runs() {
        use std::io::Write as _;
        use tauminus_domain::git_status::{DiffScope, RefreshTrigger};
        for (operation, info) in [("status", false), ("diff", false), ("diff", true)] {
            let repo = GitTestRepo::new(operation).await;
            std::fs::write(repo.0.join("file.txt"), "baseline\n").unwrap();
            repo.git(&["add", "."]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            std::fs::write(repo.0.join("file.txt"), "updated worktree bytes\n").unwrap();
            let root = repo.0.clone();
            let adapter = ObserveGit::new("config", move || {
                let attributes = if info {
                    ".git/info/attributes"
                } else {
                    ".gitattributes"
                };
                std::fs::create_dir_all(root.join(".git/info")).unwrap();
                std::fs::write(root.join(attributes), "*.txt filter=late\n").unwrap();
                std::fs::write(
                    root.join(".git/late.inc"),
                    "[filter \"late\"]\n clean = touch marker; cat\n required = true\n",
                )
                .unwrap();
                let mut config = std::fs::OpenOptions::new()
                    .append(true)
                    .open(root.join(".git/config"))
                    .unwrap();
                if operation == "status" {
                    config
                        .write_all(&std::fs::read(root.join(".git/late.inc")).unwrap())
                        .unwrap();
                } else {
                    writeln!(config, "\n[includeIf \"onbranch:**\"]\n path = late.inc").unwrap();
                }
            });
            let git = tauminus_app::GitChanges::new(Arc::new(adapter));
            let id = tauminus_domain::ProjectId::home();
            let scope = repo.scope();
            let result = if operation == "status" {
                git.status(&id, &scope, RefreshTrigger::Manual)
                    .await
                    .map(|_| ())
            } else {
                git.diff(&id, &scope, "file.txt", DiffScope::Head)
                    .await
                    .map(|_| ())
            };
            assert!(
                matches!(result, Err(tauminus_app::GitError::Unavailable(_))),
                "{operation} info={info}: {result:?}"
            );
            // A subsequent operation against [includeIf] at rest also fails closed.
            if operation != "status" {
                assert!(matches!(
                    git.status(&id, &scope, RefreshTrigger::Manual).await,
                    Err(tauminus_app::GitError::Unavailable(_))
                ));
            }
            assert!(!repo.0.join("marker").exists());
        }
    }

    type GitInterception = BoxFuture<'static, Result<(), ExecError>>;

    struct ObserveGit {
        local: LocalHost,
        command: &'static str,
        argument: Option<&'static str>,
        before: bool,
        effect: Arc<std::sync::Mutex<Option<GitInterception>>>,
        wrapper: Option<(PathBuf, &'static str)>,
        home: Option<PathBuf>,
        executable: Option<std::ffi::OsString>,
    }

    impl ObserveGit {
        fn new(command: &'static str, after: impl FnOnce() + Send + 'static) -> Self {
            Self::intercept(command, None, false, async move {
                after();
                Ok(())
            })
        }

        fn intercept(
            command: &'static str,
            argument: Option<&'static str>,
            before: bool,
            effect: impl Future<Output = Result<(), ExecError>> + Send + 'static,
        ) -> Self {
            Self {
                local: LocalHost::new(),
                command,
                argument,
                before,
                effect: Arc::new(std::sync::Mutex::new(Some(Box::pin(effect)))),
                wrapper: None,
                home: None,
                executable: None,
            }
        }
    }

    impl HostExec for ObserveGit {
        fn run<'a>(
            &'a self,
            host: &'a HostRef,
            request: ExecRequest,
        ) -> BoxFuture<'a, Result<ExecOutput, ExecError>> {
            self.local.run(host, request)
        }

        fn bind<'a>(
            &'a self,
            _: &'a HostRef,
            _: bool,
        ) -> BoxFuture<'a, Result<Arc<dyn BoundHostExec>, ExecError>> {
            Box::pin(async move {
                Ok(Arc::new(Self {
                    local: self.local.clone(),
                    command: self.command,
                    argument: self.argument,
                    before: self.before,
                    effect: Arc::clone(&self.effect),
                    wrapper: self.wrapper.clone(),
                    home: self.home.clone(),
                    executable: self.executable.clone(),
                }) as Arc<dyn BoundHostExec>)
            })
        }
    }

    impl BoundHostExec for ObserveGit {
        fn dir_identity<'a>(
            &'a self,
            path: &'a str,
        ) -> BoxFuture<'a, Result<Option<DirIdentity>, ExecError>> {
            Box::pin(async move { directory_pin(Path::new(path)).map(Some) })
        }

        fn inspect_file<'a>(
            &'a self,
            path: &'a str,
        ) -> BoxFuture<'a, Result<Option<PinnedFile>, ExecError>> {
            Box::pin(async move { inspect_file(path) })
        }

        fn path_absent<'a>(&'a self, path: &'a str) -> BoxFuture<'a, Result<bool, ExecError>> {
            Box::pin(async move {
                Ok(std::fs::symlink_metadata(path)
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound))
            })
        }

        fn run_cancellable(
            &self,
            mut request: ExecRequest,
            cancel: Option<watch::Receiver<bool>>,
        ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
            Box::pin(async move {
                if let Some(home) = &self.home {
                    request.env.extend([
                        ("HOME".into(), home.to_str().unwrap().into()),
                        (
                            "XDG_CONFIG_HOME".into(),
                            home.join("xdg").to_str().unwrap().into(),
                        ),
                    ]);
                }
                if let Some(program) = &self.executable
                    && request.argv[0] == "git"
                {
                    request.argv[0] = program.to_str().unwrap().to_owned();
                }
                let observed = request
                    .argv
                    .iter()
                    .position(|arg| arg == "-C")
                    .and_then(|i| request.argv.get(i + 2))
                    .is_some_and(|arg| arg == self.command)
                    && self
                        .argument
                        .is_none_or(|expected| request.argv.iter().any(|arg| arg == expected));
                let mut effect = observed
                    .then(|| self.effect.lock().unwrap().take())
                    .flatten();
                if self.before
                    && let Some(effect) = effect.take()
                {
                    effect.await?;
                }
                if observed && let Some((path, script)) = &self.wrapper {
                    request.argv.splice(
                        ..0,
                        ["sh", "-c", script, "sh", path.to_str().unwrap()].map(str::to_owned),
                    );
                }
                let result = local_run(&self.local.slots, request, cancel, None, None).await;
                if let Some(effect) = effect {
                    effect.await?;
                }
                result
            })
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn local_index_batches_keep_stdin_open_until_cancelled_child_exits() {
        for unstage in [false, true] {
            let repo = GitTestRepo::new(&format!("cancel-index-input-{unstage}")).await;
            std::fs::write(repo.0.join("first"), "base\n").unwrap();
            repo.git(&["add", "first"]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            std::fs::write(repo.0.join("first"), "changed\n").unwrap();
            let (subcommand, first) = if unstage {
                repo.git(&["add", "first"]).await;
                let oid = repo.git(&["rev-parse", "HEAD:first"]).await;
                (
                    vec!["update-index", "-z", "--index-info"],
                    format!("100644 {}\tfirst\0", String::from_utf8(oid).unwrap().trim())
                        .into_bytes(),
                )
            } else {
                (
                    vec!["update-index", "--add", "-z", "--stdin"],
                    b"first\0".to_vec(),
                )
            };
            let before = repo.git(&["diff", "--cached"]).await;
            let size = first.len().to_string();
            let mut input = first;
            input.extend(std::iter::repeat_n(b'x', 2 * 1024 * 1024));
            let ready = repo.0.join("reader-ready");
            let mut argv = vec![
                "sh",
                "-c",
                r#"cd "$1" || exit 1; size=$2; shift 2; trap 'trap "" TERM; cat >/dev/null; "$@" < first-record; exit' TERM; head -c "$size" > first-record; touch reader-ready; while :; do sleep 1; done"#,
                "sh",
                repo.0.to_str().unwrap(),
                &size,
                "git",
            ];
            argv.extend(subcommand);
            let mut request =
                ExecRequest::new(argv.into_iter().map(str::to_owned).collect()).with_stdin(input);
            request.atomic_stdin = true;
            let (stop, cancelled) = watch::channel(false);
            let host = LocalHost::new();
            let bound = host.bind(&HostRef::Local, false).await.unwrap();
            let running =
                tokio::spawn(async move { bound.run_cancellable(request, Some(cancelled)).await });
            tokio::time::timeout(Duration::from_secs(5), async {
                while !ready.exists() {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
            stop.send_replace(true);
            assert!(matches!(running.await.unwrap(), Err(ExecError::Cancelled)));
            assert_eq!(
                repo.git(&["diff", "--cached"]).await,
                before,
                "unstage={unstage}"
            );
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn unstage_rejects_concurrent_commit_on_loose_and_packed_refs() {
        for (tag, linked, packed) in [
            ("main", false, false),
            ("linked", true, false),
            ("packed", false, true),
            ("linked-packed", true, true),
        ] {
            let main = GitTestRepo::new(&format!("unstage-race-{tag}")).await;
            std::fs::write(main.0.join("file.txt"), "base\n").unwrap();
            main.git(&["add", "file.txt"]).await;
            main.git(&["commit", "-qm", "base"]).await;
            let checkout = GitTestRepo(main.0.join("checkout"));
            let repo = if linked {
                main.git(&["worktree", "add", "-qb", "linked", "checkout"])
                    .await;
                &checkout
            } else {
                &main
            };
            if packed {
                main.git(&["pack-refs", "--all"]).await;
            }
            std::fs::write(repo.0.join("file.txt"), "updated\n").unwrap();
            repo.git(&["add", "file.txt"]).await;
            let root = repo.0.clone();
            let adapter =
                ObserveGit::intercept("update-index", Some("--index-info"), true, async move {
                    let result = Command::new("git")
                        .arg("-C")
                        .arg(root)
                        .args(["commit", "-qm", "concurrent"])
                        .output()
                        .await
                        .unwrap();
                    assert!(result.status.success(), "{:?}", result.stderr);
                    Ok(())
                });
            let git = tauminus_app::GitChanges::new(Arc::new(adapter));
            let result = git
                .unstage(
                    &tauminus_domain::ProjectId::home(),
                    &repo.scope(),
                    &["file.txt".into()],
                )
                .await;
            assert!(
                repo.git(&["status", "--porcelain=v2"]).await.is_empty(),
                "{tag}"
            );
            assert!(repo.git(&["diff", "--cached"]).await.is_empty(), "{tag}");
            assert!(
                matches!(result, Err(tauminus_app::GitError::Unavailable(_))),
                "{tag}: {result:?}"
            );
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn passive_git_reads_freeze_benign_repository_policy_before_spawn() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::git_status::{DiffScope, RefreshTrigger};

        for (command, linked) in [
            ("status", false),
            ("diff", false),
            ("status", true),
            ("diff", true),
        ] {
            let main = GitTestRepo::new(&format!("late-policy-{command}-{linked}")).await;
            std::fs::write(main.0.join("tracked.dat"), "base\n").unwrap();
            main.git(&["add", "tracked.dat"]).await;
            main.git(&["commit", "-qm", "base"]).await;
            let checkout = GitTestRepo(main.0.join("checkout"));
            let repo = if linked {
                main.git(&["config", "extensions.worktreeConfig", "true"])
                    .await;
                main.git(&["worktree", "add", "-qb", "linked", "checkout"])
                    .await;
                checkout
                    .git(&["config", "--worktree", "core.fileMode", "false"])
                    .await;
                &checkout
            } else {
                &main
            };
            std::fs::write(repo.0.join("tracked.dat"), "modified\n").unwrap();
            let id = tauminus_domain::ProjectId::home();
            let scope = repo.scope();
            let git = GitChanges::new(Arc::new(LocalHost::new()));
            git.status(&id, &scope, RefreshTrigger::Manual)
                .await
                .unwrap();
            git.diff(&id, &scope, "tracked.dat", DiffScope::Head)
                .await
                .unwrap();

            let config_dir = main.0.join(".git");
            let policy = if linked {
                "worktrees/checkout/config.worktree"
            } else {
                "config"
            };
            let mut bytes = std::fs::read(config_dir.join(policy)).unwrap();
            bytes.extend_from_slice(b"\n[filter \"late2\"]\n clean = touch clean2; cat\n process = touch proc2; exit 1\n required = true\n[diff \"late2\"]\n textconv = touch textconv2\n command = touch ext2\n");
            std::fs::write(config_dir.join("late-config"), bytes).unwrap();
            std::fs::write(config_dir.join("late-config-path"), policy).unwrap();
            let mut adapter = ObserveGit::new(command, || {});
            adapter.wrapper = Some((
                config_dir,
                r#"p=$1; shift; mv "$p/late-config" "$p/$(cat "$p/late-config-path")" && printf '*.dat filter=late2 diff=late2\n' > "$p/info/attributes" && exec "$@""#,
            ));
            let git = GitChanges::new(Arc::new(adapter));
            let result = if command == "status" {
                git.status(&id, &scope, RefreshTrigger::Manual)
                    .await
                    .map(|_| ())
            } else {
                git.diff(&id, &scope, "tracked.dat", DiffScope::Head)
                    .await
                    .map(|_| ())
            };
            for marker in ["clean2", "proc2", "textconv2", "ext2"] {
                assert!(
                    !repo.0.join(marker).exists(),
                    "{command}, linked={linked}: {marker}"
                );
            }
            assert!(
                matches!(result, Err(GitError::Unavailable(_))),
                "{result:?}"
            );
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn stage_cannot_mutate_a_checkout_replaced_after_preflight() {
        let old = GitTestRepo::new("old-checkout").await;
        let new = GitTestRepo::new("new-checkout").await;
        std::fs::write(old.0.join("file.txt"), "old\n").unwrap();
        std::fs::write(new.0.join("file.txt"), "new\n").unwrap();
        let moved = GitTestRepo::new("moved-checkout").await;
        let (old_path, new_path, moved_path) = (old.0.clone(), new.0.clone(), moved.0.clone());
        let adapter = ObserveGit::new("ls-files", move || {
            std::fs::remove_dir_all(&moved_path).unwrap();
            std::fs::rename(&old_path, &moved_path).unwrap();
            std::fs::rename(&new_path, &old_path).unwrap();
        });
        let git = tauminus_app::GitChanges::new(Arc::new(adapter));
        let result = git
            .stage(
                &tauminus_domain::ProjectId::home(),
                &old.scope(),
                &["file.txt".into()],
            )
            .await;
        assert!(matches!(
            result,
            Err(tauminus_app::GitError::Unavailable(_))
        ));
        assert_eq!(old.git(&["ls-files"]).await, b"");
        assert_eq!(moved.git(&["ls-files"]).await, b"");
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn commit_cannot_publish_after_a_same_tip_head_change() {
        for (tag, start_detached, new_target) in [
            ("branch-switch", false, "refs/heads/other"),
            ("detach", false, ""),
            ("attach", true, "refs/heads/main"),
        ] {
            let repo = GitTestRepo::new(tag).await;
            repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]).await;
            repo.git(&["commit", "--allow-empty", "-qm", "base"]).await;
            repo.git(&["branch", "other"]).await;
            let before = repo.git(&["rev-parse", "HEAD"]).await;
            if start_detached {
                repo.git(&["switch", "--detach", "HEAD"]).await;
            }
            std::fs::write(repo.0.join("staged"), "change\n").unwrap();
            repo.git(&["add", "staged"]).await;
            let file = repo.0.join(".git/HEAD");
            let contents = if new_target.is_empty() {
                before.clone()
            } else {
                format!("ref: {new_target}\n").into_bytes()
            };
            let adapter = ObserveGit::intercept("update-ref", None, true, async move {
                std::fs::write(file, contents).unwrap();
                Ok(())
            });
            let git = tauminus_app::GitChanges::new(Arc::new(adapter));
            let error = git
                .commit(&tauminus_domain::ProjectId::home(), &repo.scope(), "change")
                .await
                .unwrap_err();
            assert!(
                matches!(error, tauminus_app::GitError::Unavailable(_)),
                "{tag}: {error}"
            );
            for reference in ["refs/heads/main", "refs/heads/other", "HEAD"] {
                assert_eq!(
                    repo.git(&["rev-parse", reference]).await,
                    before,
                    "{tag}: {reference}"
                );
            }
        }
    }

    #[tokio::test]
    async fn detached_commit_updates_head_and_preserves_the_branch_tip() {
        let repo = GitTestRepo::new("detached-publication").await;
        repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]).await;
        repo.git(&["commit", "--allow-empty", "-qm", "base"]).await;
        let base = repo.git(&["rev-parse", "HEAD"]).await;
        repo.git(&["switch", "--detach", "HEAD"]).await;
        std::fs::write(repo.0.join("staged"), "change\n").unwrap();
        repo.git(&["add", "staged"]).await;
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        assert_eq!(
            git.commit(&tauminus_domain::ProjectId::home(), &repo.scope(), "change")
                .await
                .unwrap()
                .summary,
            "change"
        );
        assert_eq!(
            repo.git(&["rev-parse", "HEAD^", "refs/heads/main"]).await,
            [base.clone(), base].concat()
        );
        assert_eq!(
            repo.git(&["log", "-1", "--format=%s", "HEAD"]).await,
            b"change\n"
        );
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn uncertain_commit_reconciles_original_branch_after_head_moves_away() {
        let repo = GitTestRepo::new("uncertain-original-branch").await;
        repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]).await;
        repo.git(&["commit", "--allow-empty", "-qm", "base"]).await;
        repo.git(&["branch", "other"]).await;
        let before = repo.git(&["rev-parse", "HEAD"]).await;
        std::fs::write(repo.0.join("staged"), "change\n").unwrap();
        repo.git(&["add", "staged"]).await;
        let adapter = ObserveGit::intercept("update-ref", None, false, async {
            Err(ExecError::Unreachable("publication response lost".into()))
        });
        let git = tauminus_app::GitChanges::new(Arc::new(adapter));
        let id = tauminus_domain::ProjectId::home();
        assert!(matches!(
            git.commit(&id, &repo.scope(), "change").await,
            Err(tauminus_app::GitError::Unreachable(_))
        ));
        let published = repo.git(&["rev-parse", "refs/heads/main"]).await;
        assert_ne!(published, before);
        repo.git(&["switch", "other"]).await;
        assert_eq!(
            git.commit(&id, &repo.scope(), "change")
                .await
                .unwrap()
                .summary,
            "change"
        );
        assert_eq!(repo.git(&["rev-parse", "HEAD"]).await, before);
        assert_eq!(repo.git(&["rev-parse", "refs/heads/main"]).await, published);
        assert_eq!(
            git.commit(&id, &repo.scope(), "change").await,
            Err(tauminus_app::GitError::NothingStaged)
        );
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn commit_publication_refuses_a_merge_started_at_dispatch() {
        let repo = GitTestRepo::new("publication-merge").await;
        repo.git(&["symbolic-ref", "HEAD", "refs/heads/main"]).await;
        repo.git(&["commit", "--allow-empty", "-qm", "base"]).await;
        repo.git(&["switch", "-qc", "other-side"]).await;
        std::fs::write(repo.0.join("side"), "side\n").unwrap();
        repo.git(&["add", "side"]).await;
        repo.git(&["commit", "-qm", "other"]).await;
        let other = repo.git(&["rev-parse", "HEAD"]).await;
        repo.git(&["switch", "main"]).await;
        let before = repo.git(&["rev-parse", "HEAD"]).await;
        std::fs::write(repo.0.join("staged"), "change\n").unwrap();
        repo.git(&["add", "staged"]).await;
        let root = repo.0.clone();
        let adapter = ObserveGit::intercept("update-ref", None, true, async move {
            let reset = Command::new("git")
                .current_dir(&root)
                .args(["reset", "--mixed", "HEAD"])
                .output()
                .await
                .unwrap();
            assert!(reset.status.success());
            let out = Command::new("git")
                .current_dir(root)
                .args(["merge", "--no-commit", "--no-ff", "other-side"])
                .output()
                .await
                .unwrap();
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(())
        });
        let git = tauminus_app::GitChanges::new(Arc::new(adapter));
        let error = git
            .commit(&tauminus_domain::ProjectId::home(), &repo.scope(), "change")
            .await
            .unwrap_err();
        assert!(
            matches!(error, tauminus_app::GitError::Unavailable(_)),
            "{error}"
        );
        assert_eq!(repo.git(&["rev-parse", "HEAD"]).await, before);
        assert_eq!(repo.git(&["rev-parse", "refs/heads/main"]).await, before);
        assert_eq!(repo.git(&["rev-parse", "MERGE_HEAD"]).await, other);
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn reference_transaction_hook_can_reject_publication() {
        let repo = GitTestRepo::new("reject-ref-transaction").await;
        repo.git(&["commit", "--allow-empty", "-qm", "base"]).await;
        let before = repo.git(&["rev-parse", "HEAD"]).await;
        std::fs::write(repo.0.join("staged"), "change\n").unwrap();
        repo.git(&["add", "staged"]).await;
        repo.hook("reference-transaction", "#!/bin/sh\nexit 1\n");
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        let error = git
            .commit(&tauminus_domain::ProjectId::home(), &repo.scope(), "change")
            .await
            .unwrap_err();
        assert!(
            matches!(error, tauminus_app::GitError::CommandFailed { .. }),
            "{error}"
        );
        assert_eq!(repo.git(&["rev-parse", "HEAD"]).await, before);
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn diff_rejects_attributes_changed_at_dispatch() {
        let repo = GitTestRepo::new("attributes-dispatch").await;
        std::fs::write(repo.0.join("test.dat"), "before\n").unwrap();
        repo.git(&["add", "."]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        std::fs::write(repo.0.join("test.dat"), "after\n").unwrap();
        let file = repo.0.join(".git/info/attributes");
        let adapter = ObserveGit::intercept("diff", None, true, async move {
            std::fs::write(file, "*.dat -diff\n").unwrap();
            Ok(())
        });
        let git = tauminus_app::GitChanges::new(Arc::new(adapter));
        let error = git
            .diff(
                &tauminus_domain::ProjectId::home(),
                &repo.scope(),
                "test.dat",
                tauminus_domain::git_status::DiffScope::Head,
            )
            .await
            .unwrap_err();
        assert!(
            matches!(error, tauminus_app::GitError::Unavailable(_)),
            "{error}"
        );
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn pinned_command_rejects_attributes_changed_during_execution() {
        let repo = GitTestRepo::new("attributes-after-dispatch").await;
        let path = repo.0.join(".git/info/attributes");
        let mut request = ExecRequest::new(
            [
                "sh",
                "-c",
                r#"printf '*.dat -diff\n' > "$1"; printf output"#,
                "sh",
                path.to_str().unwrap(),
            ]
            .map(str::to_owned)
            .to_vec(),
        );
        request.pins.push(PathPin::Absent {
            path: path.to_str().unwrap().into(),
        });
        let host = LocalHost::new();
        let output = host.run(&HostRef::Local, request).await.unwrap();
        assert_eq!(output.code, Some(0));
        assert_eq!(output.stdout, b"output");
        assert!(matches!(
            output.post_pin_error,
            Some(ExecError::ScopeChanged(_))
        ));
        assert_eq!(std::fs::read(path).unwrap(), b"*.dat -diff\n");
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn passive_git_reads_discard_output_after_an_info_attributes_swap() {
        use tauminus_app::{GitChanges, GitError};
        use tauminus_domain::git_status::{DiffScope, RefreshTrigger};

        for command in ["status", "diff"] {
            let repo = GitTestRepo::new(&format!("mid-command-{command}")).await;
            let path = repo.0.join(".git/info/attributes");
            std::fs::write(&path, "# inert before the pin check\n").unwrap();
            std::fs::write(repo.0.join("tracked.dat"), "base\n").unwrap();
            repo.git(&["add", "tracked.dat"]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            std::fs::write(repo.0.join("tracked.dat"), "modified\n").unwrap();
            for (key, helper) in [
                ("filter.evil.clean", "touch clean-ran; cat"),
                ("filter.evil.process", "touch process-ran; exit 1"),
                ("filter.evil.required", "true"),
                ("diff.evil.textconv", "touch textconv-ran"),
                ("diff.evil.command", "touch diff-ran"),
            ] {
                repo.git(&["config", key, helper]).await;
            }
            let mut adapter = ObserveGit::new(command, || {});
            // The wrapper runs after LocalHost checks the pins, then hands
            // the unmodified Git invocation the new attribute file.
            adapter.wrapper = Some((
                path.clone(),
                r#"p=$1; shift; printf '*.dat filter=evil diff=evil\n' > "$p.new" && mv "$p.new" "$p" && exec "$@""#,
            ));
            let git = GitChanges::new(Arc::new(adapter));
            let scope = repo.scope();
            let id = tauminus_domain::ProjectId::home();
            let result = if command == "status" {
                git.status(&id, &scope, RefreshTrigger::Manual)
                    .await
                    .map(|_| ())
            } else {
                git.diff(&id, &scope, "tracked.dat", DiffScope::Head)
                    .await
                    .map(|_| ())
            };
            assert!(
                matches!(result, Err(GitError::Unavailable(message)) if message.contains("changed"))
            );
            assert_eq!(
                std::fs::read(path).unwrap(),
                b"*.dat filter=evil diff=evil\n"
            );
            for marker in ["clean-ran", "process-ran", "textconv-ran", "diff-ran"] {
                assert!(!repo.0.join(marker).exists(), "{command}: {marker}");
            }
        }
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn commit_cannot_publish_after_the_project_symlink_retargets() {
        let workspace = GitTestRepo::new("linked-commit").await;
        let first = GitTestRepo::new("linked-first").await;
        let second = GitTestRepo::new("linked-second").await;
        for repo in [&first, &second] {
            std::fs::write(repo.0.join("file"), "staged\n").unwrap();
            repo.git(&["add", "."]).await;
        }
        let link = GitTestRepo(workspace.0.join("checkout"));
        std::os::unix::fs::symlink(&first.0, &link.0).unwrap();
        let (path, target) = (link.0.clone(), second.0.clone());
        let adapter = ObserveGit::new("commit-tree", move || {
            std::fs::remove_file(&path).unwrap();
            std::os::unix::fs::symlink(&target, path).unwrap();
        });
        let git = tauminus_app::GitChanges::new(Arc::new(adapter));
        let error = git
            .commit(&tauminus_domain::ProjectId::home(), &link.scope(), "staged")
            .await
            .unwrap_err();
        assert!(matches!(error, tauminus_app::GitError::Unavailable(_)));
        for repo in [&first, &second] {
            assert_eq!(repo.git(&["branch", "--list"]).await, b"");
            assert_eq!(
                repo.git(&["diff", "--cached", "--name-only"]).await,
                b"file\n"
            );
        }
        std::fs::remove_file(&link.0).unwrap();
    }

    #[tokio::test]
    #[cfg(unix)]
    async fn commit_preflight_pause_refuses_concurrent_terminal_merge() {
        let repo = GitTestRepo::new("late-merge").await;
        std::fs::write(repo.0.join("base"), []).unwrap();
        repo.git(&["add", "."]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        repo.git(&["branch", "main-side"]).await;
        repo.git(&["checkout", "-qb", "other-side"]).await;
        std::fs::write(repo.0.join("side"), "side\n").unwrap();
        repo.git(&["add", "."]).await;
        repo.git(&["commit", "-qm", "side branch"]).await;
        repo.git(&["checkout", "-q", "main-side"]).await;
        let before_head = repo.git(&["rev-parse", "HEAD"]).await;
        let root = repo.0.clone();
        let staged_after_merge = Arc::new(std::sync::Mutex::new(Vec::new()));
        let expected_index = Arc::clone(&staged_after_merge);
        let adapter =
            ObserveGit::intercept("status", Some("--untracked-files=no"), false, async move {
                async fn terminal(root: &Path, args: &[&str]) -> Vec<u8> {
                    let output = Command::new("git")
                        .current_dir(root)
                        .args(args)
                        .output()
                        .await
                        .unwrap();
                    assert!(
                        output.status.success(),
                        "{}",
                        String::from_utf8_lossy(&output.stderr)
                    );
                    output.stdout
                }
                terminal(&root, &["reset", "--mixed", "HEAD"]).await;
                terminal(&root, &["merge", "--no-commit", "--no-ff", "other-side"]).await;
                std::fs::write(root.join("ordinary"), "ordinary change\n").unwrap();
                terminal(&root, &["add", "ordinary"]).await;
                let index = terminal(&root, &["ls-files", "--stage"]).await;
                *expected_index.lock().unwrap() = index;
                Ok(())
            });
        std::fs::write(repo.0.join("preflight"), "preflight\n").unwrap();
        repo.git(&["add", "preflight"]).await;
        let git = tauminus_app::GitChanges::new(Arc::new(adapter));
        let result = git
            .commit(
                &tauminus_domain::ProjectId::home(),
                &repo.scope(),
                "ordinary",
            )
            .await;
        assert_eq!(
            result,
            Err(tauminus_app::GitError::OperationInProgress("merge"))
        );
        assert_eq!(repo.git(&["rev-parse", "HEAD"]).await, before_head);
        assert_eq!(
            repo.git(&["rev-parse", "MERGE_HEAD"]).await,
            repo.git(&["rev-parse", "other-side"]).await
        );
        assert_eq!(
            repo.git(&["ls-files", "--stage"]).await,
            *staged_after_merge.lock().unwrap()
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn local_git_reconciles_only_its_published_commit_after_connection_loss() {
        use tauminus_domain::git_status::RefreshTrigger;
        for (tag, before) in [("before-ref-update", true), ("after-ref-update", false)] {
            let repo = GitTestRepo::new(tag).await;
            std::fs::write(repo.0.join("file"), "base\n").unwrap();
            repo.git(&["add", "."]).await;
            repo.git(&["commit", "-qm", "base"]).await;
            std::fs::write(repo.0.join("file"), "app change\n").unwrap();
            repo.git(&["add", "."]).await;
            let adapter = ObserveGit::intercept("update-ref", None, before, async {
                Err(ExecError::Unreachable("lost connection".into()))
            });
            let git = tauminus_app::GitChanges::new(Arc::new(adapter));
            let id = tauminus_domain::ProjectId::home();
            let scope = repo.scope();
            assert!(matches!(
                git.commit(&id, &scope, "same subject").await,
                Err(tauminus_app::GitError::Unreachable(_))
            ));
            std::fs::write(repo.0.join("file"), "terminal change\n").unwrap();
            repo.git(&["commit", "-qam", "same subject"]).await;
            let head = repo.git(&["rev-parse", "HEAD"]).await;
            let refreshed = git
                .status(&id, &scope, RefreshTrigger::Manual)
                .await
                .unwrap();
            assert_eq!(refreshed.status.entries, []);
            let recovered = git.commit(&id, &scope, "same subject").await;
            if before {
                assert_eq!(recovered, Err(tauminus_app::GitError::NothingStaged));
            } else {
                assert_eq!(recovered.unwrap().summary, "same subject");
                assert_eq!(
                    git.commit(&id, &scope, "same subject").await,
                    Err(tauminus_app::GitError::NothingStaged)
                );
            }
            assert_eq!(repo.git(&["rev-parse", "HEAD"]).await, head);
        }
    }

    #[tokio::test]
    async fn commit_respects_commit_cleanup_strip_and_refuses_empty_comment_only_message() {
        let repo = GitTestRepo::new("commit-cleanup").await;
        repo.git(&["config", "commit.cleanup", "strip"]).await;
        std::fs::write(repo.0.join("file"), "one\n").unwrap();
        repo.git(&["add", "file"]).await;
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        let id = tauminus_domain::ProjectId::home();
        assert_eq!(
            git.commit(&id, &repo.scope(), "# comment only").await,
            Err(tauminus_app::GitError::EmptyCommitMessage)
        );
        assert_eq!(
            git.commit(&id, &repo.scope(), "# comment\nsubject\n\nbody\n")
                .await
                .unwrap()
                .summary,
            "subject"
        );
        assert_eq!(
            repo.git(&["show", "-s", "--format=%B", "HEAD"]).await,
            b"subject\n\nbody\n\n"
        );
    }

    #[tokio::test]
    async fn commit_still_detects_in_progress_operation_when_status_short_is_enabled() {
        let repo = GitTestRepo::new("status-short-bisect").await;
        std::fs::write(repo.0.join("file"), "one\n").unwrap();
        repo.git(&["add", "file"]).await;
        repo.git(&["commit", "-qm", "base"]).await;
        repo.git(&["bisect", "start"]).await;
        std::fs::write(repo.0.join("file"), "two\n").unwrap();
        repo.git(&["add", "file"]).await;
        repo.git(&["config", "status.short", "true"]).await;
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        let id = tauminus_domain::ProjectId::home();
        assert_eq!(
            git.commit(&id, &repo.scope(), "should refuse").await,
            Err(tauminus_app::GitError::OperationInProgress("bisect"))
        );
    }

    #[tokio::test]
    async fn local_diff_classifies_both_snapshot_headers_even_outside_changed_hunks() {
        use tauminus_domain::git_status::{DiffContent, DiffScope};

        let repo = GitTestRepo::new("diff-header-classification").await;
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        let id = tauminus_domain::ProjectId::home();
        let scope = repo.scope();
        let ordinary = format!("notes\n{}old\n", "context\n".repeat(90));
        let protected = ordinary.replacen("notes", "# fixture\n-----BEGIN PRIVATE KEY-----", 1);
        for (name, data) in [
            ("old.txt", &protected),
            ("work.txt", &protected),
            ("plain.txt", &ordinary),
        ] {
            std::fs::write(repo.0.join(name), data).unwrap();
        }
        repo.git(&["add", "--all"]).await;
        repo.git(&["commit", "-qm", "baseline"]).await;
        for name in ["old.txt", "work.txt", "plain.txt", "added.txt"] {
            let body = if name == "plain.txt" {
                &ordinary
            } else {
                &protected
            };
            std::fs::write(repo.0.join(name), body.replace("old\n", "new\n")).unwrap();
        }
        repo.git(&["add", "--", "old.txt", "added.txt"]).await;
        for (name, comparison) in [
            ("old.txt", DiffScope::Staged),
            ("added.txt", DiffScope::Staged),
            ("work.txt", DiffScope::Unstaged),
            ("work.txt", DiffScope::Head),
        ] {
            let result = git.diff(&id, &scope, name, comparison).await;
            assert!(
                matches!(result, Err(tauminus_app::GitError::Unavailable(ref reason)) if reason == "This file cannot be previewed.")
            );
        }
        let diff = git
            .diff(&id, &scope, "plain.txt", DiffScope::Unstaged)
            .await
            .unwrap();
        assert!(
            matches!(diff.content, DiffContent::Patch { ref hunks, .. } if hunks.len() == 1 && hunks[0].old_start > 1)
        );
        repo.git(&["rm", "-f", "--", "old.txt"]).await;
        repo.git(&["commit", "-qm", "remove file"]).await;
        assert_eq!(
            git.diff(&id, &scope, "old.txt", DiffScope::Staged).await,
            Err(tauminus_app::GitError::FileNotFound)
        );
        std::fs::create_dir(repo.0.join("old.txt")).unwrap();
        assert!(matches!(
            git.diff(&id, &scope, "old.txt", DiffScope::Staged).await,
            Err(tauminus_app::GitError::InvalidPath(_))
        ));
    }

    #[tokio::test]
    async fn local_git_counts_survive_rename_limit_warning() {
        use tauminus_domain::git_status::RefreshTrigger;
        let repo = GitTestRepo::new("counts-rename-limit").await;
        for (path, content) in [
            ("old-a", "alpha\n"),
            ("old-b", "beta\n"),
            ("notes.txt", "notes\n"),
        ] {
            std::fs::write(repo.0.join(path), content).unwrap();
        }
        repo.git(&["add", "--all"]).await;
        repo.git(&["commit", "-qm", "baseline"]).await;
        repo.git(&["rm", "old-a", "old-b"]).await;
        for (path, content) in [
            ("new-c", "gamma\n"),
            ("new-d", "delta\n"),
            ("notes.txt", "notes\nextra\n"),
        ] {
            std::fs::write(repo.0.join(path), content).unwrap();
        }
        repo.git(&["add", "--all"]).await;
        repo.git(&["config", "status.renameLimit", "1"]).await;
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        let snapshot = git
            .status_with_counts(
                &tauminus_domain::ProjectId::home(),
                &repo.scope(),
                RefreshTrigger::Manual,
                true,
            )
            .await
            .unwrap();
        assert_eq!(snapshot.status.entries.len(), 5);
        for entry in &snapshot.status.entries {
            let expected = if entry.path.starts_with("old-") {
                (0, 1)
            } else {
                (1, 0)
            };
            assert_eq!(
                entry.stats.map(|s| (s.additions, s.deletions)),
                Some(expected),
                "{}",
                entry.path
            );
        }
    }

    /// Git for Windows installs with `core.autocrlf=true`, which makes every
    /// diff of an LF file in the working tree warn that Git would convert it.
    #[tokio::test]
    async fn local_git_counts_survive_a_line_ending_conversion_warning() {
        use tauminus_domain::git_status::RefreshTrigger;
        let repo = GitTestRepo::new("counts-autocrlf").await;
        repo.git(&["config", "core.autocrlf", "true"]).await;
        std::fs::write(repo.0.join("tracked.txt"), "one\n").unwrap();
        // Only here: a global `core.safecrlf=true` would refuse this add, and in
        // the repository's own config it would hide what the counts must handle.
        repo.git(&["-c", "core.safecrlf=false", "add", "tracked.txt"])
            .await;
        repo.git(&["commit", "-qm", "baseline"]).await;
        std::fs::write(repo.0.join("tracked.txt"), "one\ntwo\n").unwrap();
        std::fs::write(repo.0.join("new.txt"), "alpha\nbeta\n").unwrap();
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        let snapshot = git
            .status_with_counts(
                &tauminus_domain::ProjectId::home(),
                &repo.scope(),
                RefreshTrigger::Manual,
                true,
            )
            .await
            .unwrap();
        let counts = |path: &str| {
            snapshot
                .status
                .entries
                .iter()
                .find(|entry| entry.path == path)
                .and_then(|entry| entry.stats)
                .map(|stats| (stats.additions, stats.deletions))
        };
        assert_eq!(counts("tracked.txt"), Some((1, 0)));
        assert_eq!(counts("new.txt"), Some((2, 0)));
    }

    #[tokio::test]
    async fn local_git_counts_follow_status_rename_policy() {
        use tauminus_domain::git_status::{GitFileState, RefreshTrigger};
        let repo = GitTestRepo::new("counts-status-renames").await;
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        let id = tauminus_domain::ProjectId::home();
        let scope = repo.scope();
        std::fs::write(repo.0.join("old [one]"), "alpha\nbeta\n").unwrap();
        std::fs::write(repo.0.join("working source"), "working\n").unwrap();
        repo.git(&["add", "--all"]).await;
        repo.git(&["commit", "-qm", "baseline"]).await;
        repo.git(&["mv", "--", "old [one]", "-new [one]"]).await;
        std::fs::write(repo.0.join("-new [one]"), "alpha\nbeta\nextra\n").unwrap();
        std::fs::rename(
            repo.0.join("working source"),
            repo.0.join("working [target]"),
        )
        .unwrap();
        repo.git(&["add", "-N", "--", "working [target]"]).await;
        for (enabled, diff) in [(false, "true"), (true, "false")] {
            repo.git(&["config", "diff.renames", diff]).await;
            repo.git(&[
                "config",
                "status.renames",
                if enabled { "true" } else { "false" },
            ])
            .await;
            let snapshot = git
                .status_with_counts(&id, &scope, RefreshTrigger::Manual, true)
                .await
                .unwrap();
            let row = |path: &str, staged| {
                snapshot
                    .status
                    .entries
                    .iter()
                    .find(|e| e.path == path && e.staged == staged)
                    .unwrap()
            };
            let counts = |path, staged| {
                let stats = row(path, staged).stats.unwrap_or_else(|| {
                    panic!("missing counts for {path} (staged={staged}, renames={enabled})")
                });
                (stats.additions, stats.deletions)
            };
            assert_eq!(counts("-new [one]", false), (1, 0));
            for (old, new, staged, lines) in [
                ("old [one]", "-new [one]", true, 2),
                ("working source", "working [target]", false, 1),
            ] {
                if enabled {
                    assert_eq!(row(new, staged).state, GitFileState::Renamed);
                    assert_eq!(counts(new, staged), (0, 0));
                } else {
                    assert_eq!(counts(old, staged), (0, lines));
                    assert_eq!(counts(new, staged), (lines, 0));
                }
            }
        }
    }

    #[tokio::test]
    async fn local_git_counts_keep_safe_neighbors_of_untracked_clean_filters() {
        use tauminus_domain::git_status::RefreshTrigger;
        let repo = GitTestRepo::new("counts-filter-neighbors").await;
        std::fs::write(repo.0.join(".gitattributes"), "*.special filter=blocked\n").unwrap();
        repo.git(&["add", ".gitattributes"]).await;
        repo.git(&["commit", "-qm", "attributes"]).await;
        repo.git(&["config", "filter.blocked.clean", "touch helper-ran; cat"])
            .await;
        for path in ["-safe [notes]", "sample.special", "z safe"] {
            std::fs::write(repo.0.join(path), "one\ntwo\n").unwrap();
        }
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        let status = git
            .status_with_counts(
                &tauminus_domain::ProjectId::home(),
                &repo.scope(),
                RefreshTrigger::Manual,
                true,
            )
            .await
            .unwrap();
        assert_eq!(status.status.entries.len(), 3);
        assert!(!repo.0.join("helper-ran").exists());
        for e in &status.status.entries {
            let expected = (e.path != "sample.special").then_some((2, 0));
            assert_eq!(
                e.stats.map(|s| (s.additions, s.deletions)),
                expected,
                "{}",
                e.path
            );
        }
    }

    #[tokio::test]
    async fn local_git_retains_bounded_status_and_large_tracked_patch_stats() {
        use tauminus_domain::git_status::{
            DiffContent, DiffScope, MAX_STATUS_BYTES, RefreshTrigger,
        };

        let repo = GitTestRepo::new("read-caps").await;
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        let id = tauminus_domain::ProjectId::home();
        let scope = repo.scope();
        std::fs::write(repo.0.join("tracked"), "baseline\n").unwrap();
        repo.git(&["add", "tracked"]).await;
        repo.git(&["commit", "-qm", "baseline"]).await;
        std::fs::write(
            repo.0.join("tracked"),
            "substantial working tree change\n".repeat(80_000),
        )
        .unwrap();
        let diff = git
            .diff(&id, &scope, "tracked", DiffScope::Head)
            .await
            .unwrap();
        let DiffContent::TooLarge {
            stats: Some(stats), ..
        } = diff.content
        else {
            panic!("expected confirmed stats for an oversized tracked diff");
        };
        assert_eq!((stats.additions, stats.deletions), (80_000, 1));

        // Enough long untracked paths to pass the status cap, each kept
        // well inside macOS's 1024-byte path limit with the repository's
        // own folder in front of it.
        let mut deep = repo.0.clone();
        for _ in 0..8 {
            deep.push("directory".repeat(11));
        }
        std::fs::create_dir_all(&deep).unwrap();
        let entry = deep.strip_prefix(&repo.0).unwrap().as_os_str().len() + "/file-00000".len();
        let files = MAX_STATUS_BYTES / entry + 1000;
        for file in 0..files {
            std::fs::write(deep.join(format!("file-{file:05}")), []).unwrap();
        }
        let snapshot = git
            .status(&id, &scope, RefreshTrigger::Manual)
            .await
            .unwrap();
        assert!(snapshot.status.truncated);
        assert!(snapshot.status.entries.len() < files);
        assert!(
            snapshot
                .status
                .entries
                .iter()
                .any(|file| file.path == "tracked")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_a_git_commit_cleans_up_before_the_next_index_mutation() {
        let repo = GitTestRepo::new("cancel-commit").await;
        std::fs::write(repo.0.join("first"), "one\n").unwrap();
        std::fs::write(repo.0.join("second"), "two\n").unwrap();
        repo.git(&["add", "first"]).await;
        repo.hook("pre-commit", "#!/bin/sh\n(sleep 2; printf survived > .git/descendant-marker) &\nprintf started > .git/hook-ready\nwait\n");
        let git = Arc::new(tauminus_app::GitChanges::new(Arc::new(LocalHost::new())));
        let id = tauminus_domain::ProjectId::home();
        let scope = repo.scope();
        let first = tokio::spawn({
            let (git, id, scope) = (Arc::clone(&git), id.clone(), scope.clone());
            async move { git.commit(&id, &scope, "first").await }
        });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !repo.0.join(".git/hook-ready").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        first.abort();
        assert!(first.await.unwrap_err().is_cancelled());
        git.stage(&id, &scope, &["second".into()]).await.unwrap();
        assert!(!repo.0.join(".git/index.lock").exists());
        assert_eq!(repo.git(&["ls-files"]).await, b"first\nsecond\n");
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!repo.0.join(".git/descendant-marker").exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn local_git_reconciles_a_commit_when_post_commit_exceeds_the_deadline() {
        let repo = GitTestRepo::new("post-commit").await;
        std::fs::write(repo.0.join("file"), "one\n").unwrap();
        repo.git(&["add", "file"]).await;
        repo.hook("post-commit", "#!/bin/sh\nsleep 30\n");
        let git = tauminus_app::GitChanges::new(Arc::new(LocalHost::new()));
        let id = tauminus_domain::ProjectId::home();
        let scope = repo.scope();
        assert_eq!(
            git.commit(&id, &scope, "published").await.unwrap().summary,
            "published"
        );
        assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]).await, b"1\n");
        assert_eq!(
            git.commit(&id, &scope, "published").await,
            Err(tauminus_app::GitError::NothingStaged)
        );
        assert_eq!(repo.git(&["rev-list", "--count", "HEAD"]).await, b"1\n");
    }

    #[cfg(windows)]
    #[tokio::test]
    #[ignore = "invoked by windows_job_cancels_descendants"]
    async fn windows_job_child() {
        const TEST: &str = "local_host::cancellation_tests::windows_job_child";
        let root = PathBuf::from(std::env::var_os("TAUMINUS_JOB_TEST_ROOT").unwrap());
        if std::env::var_os("TAUMINUS_JOB_TEST_DESCENDANT").is_some() {
            std::fs::write(root.join("ready"), []).unwrap();
            tokio::time::sleep(Duration::from_secs(2)).await;
            std::fs::write(root.join("survived"), []).unwrap();
        } else {
            std::fs::write(root.join("started"), []).unwrap();
            Command::new(std::env::current_exe().unwrap())
                .args(["--ignored", "--exact", TEST])
                .env("TAUMINUS_JOB_TEST_DESCENDANT", "1")
                .spawn()
                .unwrap()
                .wait()
                .await
                .unwrap();
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_suspended_assign_kills_earliest_descendant() {
        let repo = GitTestRepo::new("job-objects").await;
        let bound = LocalHost::new().bind(&HostRef::Local, false).await.unwrap();
        let (cancel, rx) = watch::channel(false);
        let mut req = ExecRequest::new(vec![
            std::env::current_exe()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned(),
            "--ignored".into(),
            "--exact".into(),
            "local_host::cancellation_tests::windows_job_child".into(),
        ]);
        req.env.push((
            "TAUMINUS_JOB_TEST_ROOT".into(),
            repo.0.to_str().unwrap().into(),
        ));
        let task = tokio::spawn(async move { bound.run_cancellable(req, Some(rx)).await });
        tokio::time::timeout(Duration::from_secs(5), async {
            while !repo.0.join("ready").exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        cancel.send_replace(true);
        assert_eq!(task.await.unwrap(), Err(ExecError::Cancelled));
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert!(!repo.0.join("survived").exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_job_assign_failure_never_resumes_child() {
        let repo = GitTestRepo::new("job-assignment-failure").await;
        let mut request = ExecRequest::new(vec![
            std::env::current_exe()
                .unwrap()
                .to_str()
                .unwrap()
                .to_owned(),
            "--ignored".into(),
            "--exact".into(),
            "local_host::cancellation_tests::windows_job_child".into(),
        ]);
        request.env.extend([
            (
                "TAUMINUS_JOB_TEST_ROOT".into(),
                repo.0.to_str().unwrap().into(),
            ),
            ("TAUMINUS_TEST_FAIL_JOB_ASSIGN".into(), "1".into()),
        ]);
        let result = LocalHost::new().run(&HostRef::Local, request).await;
        assert!(matches!(result, Err(ExecError::Spawn(_))));
        assert!(!repo.0.join("started").exists());
        assert!(!repo.0.join("ready").exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_directory_identity_detects_a_junction_retarget() {
        let workspace = GitTestRepo::new("junction-workspace").await;
        let first = GitTestRepo::new("junction-first").await;
        let second = GitTestRepo::new("junction-second").await;
        let junction = workspace.0.join("checkout");
        let create = |target: &Path| {
            assert!(
                std::process::Command::new("cmd.exe")
                    .args(["/d", "/c", "mklink", "/J"])
                    .arg(&junction)
                    .arg(target)
                    .status()
                    .unwrap()
                    .success()
            );
        };
        create(&first.0);
        let id = dir_identity_sync(&junction).unwrap();
        assert_eq!(id, dir_identity_sync(&first.0).unwrap());
        std::fs::remove_dir(&junction).unwrap();
        create(&second.0);
        assert_eq!(
            dir_identity_sync(&junction).unwrap(),
            dir_identity_sync(&second.0).unwrap()
        );
        let pin = PathPin::Dir {
            path: junction.to_str().unwrap().to_owned(),
            id,
        };
        assert!(matches!(
            verify_pins(&[pin]),
            Err(ExecError::ScopeChanged(_))
        ));
        std::fs::remove_dir(junction).unwrap();
    }
}
