// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Project Git operations through bounded host exec requests.
//! Issue #181 wires the Changes view, editor saves, OSC-133, and agent-turn refreshes.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use tauminus_domain::git_status::{
    DiffContent, DiffScope, DiffStats, EMPTY_TREE_SHA1, EMPTY_TREE_SHA256, FileDiff,
    GIT_TIMEOUT_MS, GitBranch, GitFileState, GitMessageError, GitParseError, GitPathError,
    GitStatus, GitStatusEntry, MAX_COMMIT_MESSAGE_BYTES, MAX_DIFF_BYTES, MAX_STATUS_BYTES,
    MAX_STATUS_ENTRIES, MAX_STDERR_BYTES, REFRESH_DEBOUNCE_MS, RefreshDirective, RefreshSchedule,
    RefreshTrigger, cap_stderr, is_git_missing, is_not_a_repository, parse_diff_with_numstat,
    parse_status, parse_tree_changes, validate_commit_message, validate_repo_path,
};
use tauminus_domain::{HostPath, HostRef, OsFamily, ProjectId};
use thiserror::Error;
use tokio::sync::{Mutex as AsyncMutex, OnceCell, OwnedMutexGuard, watch};
use tokio::time::Instant;

use crate::ports::{
    BoundHostExec, ExecError, ExecOutput, ExecRequest, GitBlobComparison, GitIndexTransaction,
    GitReadSnapshot, HostExec, MAX_PINNED_FILE_BYTES, PathPin, PinnedFile, exec_cancelled,
    sha256_hex,
};
use crate::project_files::ProjectScope;
mod pull_request;
pub use pull_request::{
    CommittedComparison, CommittedEntry, CommittedFile, CommittedPreview, MAX_COMMITTED_FILES,
};
mod task_conflict;
pub(crate) use task_conflict::ProjectAtDispatch;

const SMALL_OUTPUT: usize = 16 * 1024;
/// A push talks to the network, so it gets longer than a local Git command.
const PUSH_TIMEOUT_MS: u64 = 120_000;
/// Deleted files one roll back checks, one host round trip per path and folder.
const MAX_ROLLBACK_DELETED: usize = 200;
const MAX_BATCH_BYTES: usize = 6 * 1024;
const MAX_BATCH_PATHS: usize = 128;

const GIT_ENV_REMOVE: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_COMMON_DIR",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CONFIG*",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_EXTERNAL_DIFF",
    "GIT_ATTR_SOURCE",
    "GIT_ATTR_GLOBAL",
    "GIT_ATTR_SYSTEM",
    "GIT_ATTR_NOSYSTEM",
    "GIT_DIFF_OPTS",
    "GIT_ASKPASS",
    "GIT_EXEC_PATH",
    "GIT_PAGER",
    "GIT_EDITOR",
    "GIT_SEQUENCE_EDITOR",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    "LC_ALL",
];

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GitError {
    #[error("the project folder is not in a Git repository")]
    NotARepository,
    #[error("there are no staged changes to commit")]
    NothingStaged,
    #[error("there are no commits to push")]
    NothingToPush,
    #[error("Git {0} is in progress")]
    OperationInProgress(&'static str),
    #[error("enter a commit message")]
    EmptyCommitMessage,
    #[error("commit message exceeds 64 KiB or contains a NUL byte")]
    InvalidCommitMessage,
    #[error(transparent)]
    InvalidPath(#[from] GitPathError),
    #[error("the Git file is no longer present")]
    FileNotFound,
    #[error("select between 1 and 20,000 file paths")]
    InvalidSelection,
    #[error("{0}")]
    CommitUnconfirmed(Box<Self>),
    #[error("Git did not finish in time")]
    TimedOut,
    #[error("{0}")]
    Unreachable(String),
    #[error("{0}")]
    Unavailable(String),
    #[error("{0}")]
    ScopeChanged(String),
    #[error("{0}")]
    Parse(String),
    #[error("Git isn't installed on this host. Install it, then retry")]
    NotInstalled,
    #[error("git {}: {stderr}", code.map_or_else(|| "stopped without an exit status".to_owned(), |code| format!("exited with status {code}")))]
    CommandFailed { code: Option<i32>, stderr: String },
}

impl From<GitParseError> for GitError {
    fn from(error: GitParseError) -> Self {
        Self::Parse(error.to_string())
    }
}

impl From<ExecError> for GitError {
    fn from(error: ExecError) -> Self {
        match error {
            ExecError::TimedOut => Self::TimedOut,
            ExecError::Unreachable(_) if error.is_busy() => {
                Self::Unreachable("The host is running too many commands. Try again.".into())
            }
            ExecError::Unreachable(message) => Self::Unreachable(message),
            ExecError::Spawn(message) | ExecError::Unresolved(message) => {
                Self::Unavailable(message)
            }
            ExecError::ScopeChanged(message) => Self::ScopeChanged(message),
            ExecError::Cancelled => Self::Unavailable("Git operation was cancelled".into()),
        }
    }
}

/// What a push sent: the commits of `branch` now on `upstream`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PushResult {
    pub branch: String,
    pub upstream: String,
    pub commits: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitResult {
    pub oid: String,
    pub summary: String,
    pub branch: Option<String>,
    pub file_count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedGitStatus {
    pub status: Arc<GitStatus>,
    /// Digest of the exact porcelain v2 records shown in the inspector.
    pub review_id: String,
    pub stale: bool,
}

type ScopeLookup = Arc<dyn Fn(&ProjectId) -> Option<ProjectScope> + Send + Sync>;

type RepoKey = (HostRef, HostPath);

type StatusResult = Result<CachedGitStatus, GitError>;

#[derive(Default)]
struct Cache {
    repo: Option<RepoIdentity>,
    pending_commit: Option<UncertainCommit>,
    // A reviewed commit can succeed even if the renderer never receives its reply.
    last_reviewed_commit: Option<UncertainCommit>,
    last_status: Option<StatusSnapshot>,
    refresh: RefreshSchedule,
    pending: Option<watch::Sender<Option<StatusResult>>>,
    worker_active: bool,
    counts_pending: bool,
    offline_epoch: u64,
    retired: bool,
}

impl Cache {
    fn finish_commit(&mut self, published: bool) {
        if let Some(attempt) = self.pending_commit.take()
            && published
        {
            self.last_reviewed_commit = attempt.tree.is_some().then_some(attempt);
        }
    }
}

struct StatusSnapshot {
    value: CachedGitStatus,
    last_used: u64,
    approx_bytes: usize,
}

struct ProjectGitState {
    scope: ProjectScope,
    id: ProjectId,
    lookup: Arc<OnceLock<ScopeLookup>>,
    registry: Weak<Mutex<ProjectRegistry>>,
    operation: Arc<AsyncMutex<()>>,
    cache: Mutex<Cache>,
    queued: watch::Sender<()>,
    retired: watch::Sender<bool>,
    clock: Instant,
}

impl ProjectGitState {
    fn new(
        id: ProjectId,
        scope: ProjectScope,
        operation: Arc<AsyncMutex<()>>,
        git: &GitChanges,
    ) -> Self {
        Self {
            scope,
            id,
            lookup: Arc::clone(&git.scope_lookup),
            registry: Arc::downgrade(&git.projects),
            operation,
            cache: Mutex::new(Cache::default()),
            queued: watch::channel(()).0,
            retired: watch::channel(false).0,
            clock: Instant::now(),
        }
    }

    fn check_scope(&self) -> Result<(), GitError> {
        if self
            .lookup
            .get()
            .is_some_and(|lookup| lookup(&self.id).as_ref() != Some(&self.scope))
        {
            self.retire();
        }
        if *self.retired.borrow() {
            return Err(GitError::Unavailable("project scope changed".into()));
        }
        Ok(())
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn elapsed_ms(&self) -> u64 {
        milliseconds(self.clock.elapsed())
    }

    fn mark_stale(&self) {
        if let Some(status) = &mut self.cache().last_status {
            status.value.stale = true;
        }
    }

    fn invalidate_repository(&self) {
        let mut cache = self.cache();
        cache.repo = None;
        cache.last_status = None;
    }

    fn observe_error(&self, error: &GitError) {
        match error {
            GitError::CommitUnconfirmed(cause) => self.observe_error(cause),
            GitError::Unreachable(_) | GitError::TimedOut => self.mark_stale(),
            GitError::NotARepository | GitError::ScopeChanged(_) => self.invalidate_repository(),
            _ => (),
        }
    }

    fn retire(&self) {
        let mut cache = self.cache();
        cache.retired = true;
        self.retired.send_replace(true);
        cache.refresh.clear_pending();
        cache.last_status = None;
        cache.pending_commit = None;
        cache.last_reviewed_commit = None;
        if let Some(pending) = cache.pending.take() {
            pending.send_replace(Some(Err(GitError::Unavailable(
                "project scope changed".into(),
            ))));
        }
        self.queued.send_replace(());
    }
}

fn milliseconds(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

const MAX_CACHED_PROJECTS: usize = 64;
const MAX_CACHED_STATUS_ENTRIES: usize = 50_000;
const MAX_CACHED_STATUS_BYTES: usize = 24 * 1024 * 1024;

#[derive(Default)]
struct ProjectRegistry {
    states: HashMap<ProjectId, Arc<ProjectGitState>>,
    operations: HashMap<ProjectId, Weak<AsyncMutex<()>>>,
    fences: HashMap<ProjectId, usize>,
    stamp: u64,
    unresolved_writes: HashMap<RepoKey, watch::Receiver<bool>>,
    repo_operations: HashMap<RepoKey, Weak<AsyncMutex<()>>>,
}

impl ProjectRegistry {
    fn check_write(&mut self, key: &RepoKey) -> Result<(), ExecError> {
        self.unresolved_writes
            .retain(|_, resolution| !*resolution.borrow());
        if self.unresolved_writes.contains_key(key) {
            return Err(ExecError::Unresolved(
                "a previous remote Git write remains unresolved".into(),
            ));
        }
        Ok(())
    }

    fn used(&mut self) -> u64 {
        self.stamp = self.stamp.saturating_add(1);
        self.stamp
    }

    #[cfg(test)]
    fn store(&mut self, state: &ProjectGitState, value: CachedGitStatus) {
        let mut cache = state.cache();
        if cache.retired {
            return;
        }
        self.store_locked(&mut cache, value);
        drop(cache);
        self.evict();
    }

    fn store_locked(&mut self, cache: &mut Cache, value: CachedGitStatus) {
        let status = &value.status;
        let approx_bytes = size_of::<GitStatus>()
            + status.repo_root.capacity()
            + [
                &status.branch.name,
                &status.branch.oid,
                &status.branch.upstream,
            ]
            .into_iter()
            .flatten()
            .map(String::capacity)
            .sum::<usize>()
            + status.entries.capacity() * size_of::<GitStatusEntry>()
            + status
                .entries
                .iter()
                .map(|entry| {
                    entry.path.capacity() + entry.orig_path.as_ref().map_or(0, String::capacity)
                })
                .sum::<usize>();
        cache.last_status = Some(StatusSnapshot {
            value,
            last_used: self.used(),
            approx_bytes,
        });
    }

    fn evict(&mut self) {
        let mut snapshots: Vec<_> = self
            .states
            .values()
            .filter_map(|state| {
                let cache = state.cache();
                let snapshot = cache.last_status.as_ref()?;
                Some((
                    snapshot.last_used,
                    snapshot.value.status.entries.len(),
                    snapshot.approx_bytes,
                    state,
                ))
            })
            .collect();
        snapshots.sort_unstable_by_key(|snapshot| snapshot.0);
        let mut count = snapshots.len();
        let mut entries: usize = snapshots.iter().map(|snapshot| snapshot.1).sum();
        let mut bytes: usize = snapshots.iter().map(|snapshot| snapshot.2).sum();
        for (_, entry_count, byte_count, state) in snapshots {
            if count <= MAX_CACHED_PROJECTS
                && entries <= MAX_CACHED_STATUS_ENTRIES
                && bytes <= MAX_CACHED_STATUS_BYTES
            {
                break;
            }
            state.cache().last_status = None;
            count -= 1;
            entries -= entry_count;
            bytes -= byte_count;
        }
        self.prune();
    }

    fn prune(&mut self) {
        self.states.retain(|_, state| {
            if Arc::strong_count(state) > 1 {
                return true;
            }
            let cache = state.cache();
            cache.last_status.is_some()
                || cache.pending_commit.is_some()
                || cache.last_reviewed_commit.is_some()
                || cache.worker_active
        });
        self.operations
            .retain(|_, operation| operation.strong_count() > 0);
        self.repo_operations
            .retain(|_, operation| operation.strong_count() > 0);
    }
}

/// Git state belongs to the project. A scheduled refresh or mutation owns
/// its host lease independently of its caller.
#[derive(Clone)]
pub struct GitChanges {
    review: Option<GitBranch>,
    commit_tree: Option<String>,
    exec: Arc<dyn HostExec>,
    debounce: Duration,
    projects: Arc<Mutex<ProjectRegistry>>,
    scope_lookup: Arc<OnceLock<ScopeLookup>>,
}

impl std::fmt::Debug for GitChanges {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitChanges")
            .field("debounce", &self.debounce)
            .finish_non_exhaustive()
    }
}

impl GitChanges {
    #[must_use]
    pub fn new(exec: Arc<dyn HostExec>) -> Self {
        Self {
            review: None,
            commit_tree: None,
            exec,
            debounce: Duration::from_millis(REFRESH_DEBOUNCE_MS),
            projects: Arc::default(),
            scope_lookup: Arc::default(),
        }
    }

    pub(crate) async fn task_status(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        pins: &[PathPin],
    ) -> Result<CachedGitStatus, GitError> {
        let state = self.project(id, scope)?;
        let git = GitHost::inspect_pinned(self.exec.as_ref(), &state, true, pins).await?;
        let (mut status, review_id) = git.read_status().await.map_err(public_error)?;
        git.populate_counts(&mut status)
            .await
            .map_err(public_error)?;
        Ok(CachedGitStatus {
            status: Arc::new(status),
            review_id,
            stale: false,
        })
    }

    pub(crate) async fn task_diff(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        pins: &[PathPin],
        path: &str,
        comparison: DiffScope,
    ) -> Result<FileDiff, GitError> {
        let path = operand(scope.root.family(), path)?;
        let state = self.project(id, scope)?;
        GitHost::inspect_pinned(self.exec.as_ref(), &state, true, pins)
            .await?
            .diff(&path, comparison)
            .await
            .map_err(public_error)
    }

    /// Bind subsequent mutations to the branch snapshot shown by the Changes panel.
    #[must_use]
    pub fn reviewed(&self, branch: GitBranch) -> Self {
        Self {
            review: Some(branch),
            ..self.clone()
        }
    }

    /// Binds commit and amend to the immutable tree that was confirmed.
    #[must_use]
    pub fn with_commit_tree(mut self, tree: Option<String>) -> Self {
        self.commit_tree = tree;
        self
    }

    /// Verify a disposable checkout using the same sealed policy as the Changes panel.
    pub(crate) async fn task_checkout_is_clean(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        pins: &[PathPin],
    ) -> Result<bool, GitError> {
        let state = self.project(id, scope)?;
        let git = GitHost::inspect_pinned(self.exec.as_ref(), &state, true, pins).await?;
        // The complete index and attributes must be safe before asking for
        // status. Neither this check nor the sealed read runs clean helpers.
        git.check_status_clean_filters(&GitStatus::default())
            .await?;
        let status = git
            .runner
            .read(
                &[
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--untracked-files=all",
                    "--ignored",
                    "--ignore-submodules=none",
                ],
                MAX_STATUS_BYTES,
            )
            .await?;
        if status.truncated
            || status.stopped_at_cap
            || status.code != Some(0)
            || !status.stderr.is_empty()
        {
            return Err(GitError::Unavailable(
                "Git did not return a complete checkout status".into(),
            ));
        }
        Ok(status.stdout.is_empty())
    }

    pub fn attach_scope_lookup(&self, lookup: ScopeLookup) {
        let _ = self.scope_lookup.set(lookup);
    }

    fn project(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
    ) -> Result<Arc<ProjectGitState>, GitError> {
        let mut projects = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
        if projects.fences.contains_key(id)
            || self
                .scope_lookup
                .get()
                .is_some_and(|lookup| lookup(id).as_ref() != Some(scope))
        {
            return Err(GitError::Unavailable("project scope changed".into()));
        }
        let used = projects.used();
        if let Some(state) = projects.states.get(id) {
            if state.scope == *scope {
                if let Some(snapshot) = &mut state.cache().last_status {
                    snapshot.last_used = used;
                }
                return Ok(Arc::clone(state));
            }
            state.retire();
        }
        projects.prune();
        let operation = projects
            .operations
            .get(id)
            .and_then(Weak::upgrade)
            .unwrap_or_else(|| Arc::new(AsyncMutex::new(())));
        projects
            .operations
            .insert(id.clone(), Arc::downgrade(&operation));
        let state = Arc::new(ProjectGitState::new(
            id.clone(),
            scope.clone(),
            operation,
            self,
        ));
        projects.states.insert(id.clone(), Arc::clone(&state));
        Ok(state)
    }

    /// Invalidates a deleted project or a project whose path has changed.
    pub fn forget(&self, id: &ProjectId) {
        let mut projects = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(state) = projects.states.remove(id) {
            state.retire();
        }
        projects.prune();
    }

    /// Queue a status refresh and return its result. A connection failure or
    /// timeout returns the previous result marked stale when available.
    ///
    /// # Errors
    /// Returns the Git or host error when the refresh cannot produce a result.
    pub async fn status(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        trigger: RefreshTrigger,
    ) -> StatusResult {
        self.status_with_counts(id, scope, trigger, false).await
    }

    /// Coalesces a Changes-panel count request with the same repository status read.
    ///
    /// # Errors
    /// Returns the status error. Optional counts can be unavailable independently.
    pub async fn status_with_counts(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        trigger: RefreshTrigger,
        with_counts: bool,
    ) -> StatusResult {
        let state = self.project(id, scope)?;
        if scope.host != HostRef::Local {
            let live = tokio::time::timeout(
                Duration::from_millis(GIT_TIMEOUT_MS),
                self.exec.is_live(&scope.host),
            )
            .await;
            let error = match live {
                Ok(Ok(true)) => None,
                Ok(Ok(false)) => Some(GitError::Unreachable("not connected".into())),
                Ok(Err(error @ ExecError::Unreachable(_))) => Some(error.into()),
                Ok(Err(error)) => return Err(error.into()),
                Err(_) => Some(GitError::TimedOut),
            };
            if let Some(error) = error {
                let mut cache = state.cache();
                if cache.retired {
                    return Err(GitError::Unavailable("project scope changed".into()));
                }
                if let Some(snapshot) = &mut cache.last_status {
                    snapshot.value.stale = true;
                }
                cache.refresh.clear_pending();
                cache.counts_pending = false;
                cache.offline_epoch = cache.offline_epoch.wrapping_add(1);
                let result = cache
                    .last_status
                    .as_ref()
                    .map(|snapshot| snapshot.value.clone())
                    .ok_or(error);
                if let Some(pending) = cache.pending.take() {
                    pending.send_replace(Some(result.clone()));
                }
                return result;
            }
        }
        let mut done = {
            let mut cache = state.cache();
            if cache.retired {
                return Err(GitError::Unavailable("project scope changed".into()));
            }
            cache.counts_pending |= with_counts;
            let done = cache
                .pending
                .get_or_insert_with(|| watch::channel(None).0)
                .subscribe();
            cache
                .refresh
                .queue(trigger, state.elapsed_ms(), milliseconds(self.debounce));
            state.queued.send_replace(());
            if !cache.worker_active {
                cache.worker_active = true;
                tokio::spawn(refresh_worker(
                    Arc::clone(&self.exec),
                    Arc::clone(&self.projects),
                    Arc::clone(&state),
                ));
            }
            done
        };
        let result = done
            .wait_for(Option::is_some)
            .await
            .map_err(|_| GitError::Unavailable("Git refresh stopped".into()))?;
        result
            .clone()
            .ok_or_else(|| GitError::Unavailable("Git refresh stopped".into()))?
    }

    /// # Errors
    /// Returns a validation error, or the cause of a failed Git read.
    pub async fn diff(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        path: &str,
        comparison: DiffScope,
    ) -> Result<FileDiff, GitError> {
        let path = operand(scope.root.family(), path)?;
        let state = self.project(id, scope)?;
        let _operation = state.operation.lock().await;
        state.check_scope()?;
        let result = async {
            GitHost::inspect(&*self.exec, &state, false)
                .await?
                .diff(&path, comparison)
                .await
        }
        .await;
        if let Err(error) = &result {
            state.observe_error(error);
        }
        result.map_err(public_error)
    }

    /// The last commit's message, for an amend to start from; `None` before
    /// the first commit.
    ///
    /// # Errors
    /// Returns an error when Git cannot read it.
    pub async fn head_message(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
    ) -> Result<Option<String>, GitError> {
        let state = self.project(id, scope)?;
        let _operation = state.operation.lock().await;
        state.check_scope()?;
        let result = async {
            GitHost::inspect(&*self.exec, &state, false)
                .await?
                .head_message()
                .await
        }
        .await;
        if let Err(error) = &result {
            state.observe_error(error);
        }
        result.map_err(public_error)
    }

    /// The files a commit of `tree` changes against `parent`, the HEAD of
    /// the reviewed status (`None` on an unborn branch, compared with the
    /// empty tree), renames found. `tree` comes from
    /// [`Self::select_commit_tree`], so this names exactly what the Changes
    /// panel's commit would record. Read only: the index is not touched.
    ///
    /// # Errors
    /// Returns an error for an invalid object id, a HEAD that moved away
    /// from `parent`, more than [`MAX_STATUS_ENTRIES`] files, or when Git
    /// cannot answer.
    pub async fn commit_tree_changes(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        tree: &str,
        parent: Option<&str>,
    ) -> Result<Vec<GitStatusEntry>, GitError> {
        let state = self.project(id, scope)?;
        let _operation = state.operation.lock().await;
        state.check_scope()?;
        let result = async {
            GitHost::inspect(&*self.exec, &state, false)
                .await?
                .tree_changes(tree, parent)
                .await
        }
        .await;
        if let Err(error) = &result {
            state.observe_error(error);
        }
        result.map_err(public_error)
    }

    /// Which of `paths` (repository-relative, as status reports them) Git
    /// ignores, so the Files tree can dim them. Asked for the entries of
    /// one listed folder at a time, at most 2,000; tracked
    /// files are never reported. Read only: the index is not touched.
    ///
    /// # Errors
    /// Returns an error for invalid paths or when Git cannot answer.
    pub async fn ignored(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        paths: &[String],
    ) -> Result<Vec<String>, GitError> {
        if paths.is_empty() {
            return Ok(Vec::new());
        }
        if paths.len() > MAX_IGNORE_QUERY {
            return Err(GitError::InvalidSelection);
        }
        let mut paths = paths
            .iter()
            .map(|path| operand(scope.root.family(), path))
            .collect::<Result<Vec<_>, _>>()?;
        paths.sort_unstable();
        paths.dedup();
        let state = self.project(id, scope)?;
        let _operation = state.operation.lock().await;
        state.check_scope()?;
        let result = async {
            GitHost::inspect(&*self.exec, &state, false)
                .await?
                .ignored(&paths)
                .await
        }
        .await;
        if let Err(error) = &result {
            state.observe_error(error);
        }
        result.map_err(public_error)
    }

    /// # Errors
    /// Returns an error for invalid paths or a failed Git index update.
    pub async fn stage(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        paths: &[String],
    ) -> Result<(), GitError> {
        self.update_index(id, scope, paths, IndexOp::Stage).await
    }

    /// # Errors
    /// Returns an error for invalid paths or a failed Git index update.
    pub async fn unstage(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        paths: &[String],
    ) -> Result<(), GitError> {
        self.update_index(id, scope, paths, IndexOp::Unstage).await
    }

    async fn update_index(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        paths: &[String],
        operation: IndexOp,
    ) -> Result<(), GitError> {
        if paths.is_empty() || paths.len() > MAX_STATUS_ENTRIES {
            return Err(GitError::InvalidSelection);
        }
        let paths = index_operands(scope.root.family(), paths)?;
        let state = self.project(id, scope)?;
        let exec = Arc::clone(&self.exec);
        let review = self.review.clone();
        mutate(state, move |state, cancel| async move {
            GitHost::inspect(&*exec, &state, false)
                .await?
                .update_index(&paths, operation, review.as_ref(), cancel)
                .await
        })
        .await
    }

    /// Prepares the selected tree for confirmation or applies that same selection.
    /// The host compares both sides of an apply while holding the index lock.
    ///
    /// # Errors
    /// Returns an error when the reviewed status, branch, index or selected content changed.
    pub async fn select_commit_tree(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        stage: &[String],
        unstage: &[String],
        status_id: String,
        expected: Option<(String, String)>,
    ) -> Result<(String, String), GitError> {
        let Some(review) = self.review.clone() else {
            return Err(changed_review());
        };
        if !valid_oid(&status_id, 64)
            || stage.len().saturating_add(unstage.len()) > MAX_STATUS_ENTRIES
        {
            return Err(GitError::InvalidSelection);
        }
        let stage = index_operands(scope.root.family(), stage)?;
        let unstage = index_operands(scope.root.family(), unstage)?;
        if stage.iter().any(|p| unstage.binary_search(p).is_ok()) {
            return Err(GitError::InvalidSelection);
        }
        let project = self.project(id, scope)?;
        let exec = Arc::clone(&self.exec);
        mutate(project, move |project, cancel| async move {
            let host = GitHost::inspect(&*exec, &project, false).await?;
            host.select_commit_tree(&stage, &unstage, &review, &status_id, expected, cancel)
                .await
        })
        .await
    }

    /// # Errors
    /// Returns an error for an invalid message, empty index, or failed Git command.
    pub async fn commit(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        message: &str,
    ) -> Result<CommitResult, GitError> {
        self.commit_as(id, scope, message, false).await
    }

    /// Replaces the last commit with one of what is staged and `message`.
    ///
    /// # Errors
    /// As [`Self::commit`], and when there is no commit yet or the last
    /// commit is already on the branch's upstream, which would need a force push.
    pub async fn amend(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        message: &str,
    ) -> Result<CommitResult, GitError> {
        self.commit_as(id, scope, message, true).await
    }

    /// Pushes the current branch's commits to its configured upstream, never
    /// forced.
    ///
    /// # Errors
    /// Returns an error for a detached HEAD, a branch without an upstream, a
    /// branch behind its upstream, nothing to push, or a failed push.
    pub async fn push(&self, id: &ProjectId, scope: &ProjectScope) -> Result<PushResult, GitError> {
        let state = self.project(id, scope)?;
        let exec = Arc::clone(&self.exec);
        let review = self.review.clone();
        mutate(state, move |state, cancel| async move {
            let pushed = GitHost::inspect(&*exec, &state, false)
                .await?
                .push(review.as_ref(), cancel)
                .await?;
            if state
                .cache()
                .last_reviewed_commit
                .as_ref()
                .is_some_and(|last| last.result.branch.as_deref() == Some(&pushed.branch))
            {
                state.cache().last_reviewed_commit = None;
            }
            Ok(pushed)
        })
        .await
    }

    /// Returns tracked files to their version in HEAD, in the index and the
    /// working tree. Their local changes are lost.
    ///
    /// # Errors
    /// Returns an error for invalid paths, a path that is untracked, added,
    /// renamed or in conflict, or a failed Git command.
    pub async fn rollback(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        paths: &[String],
    ) -> Result<(), GitError> {
        if paths.is_empty() || paths.len() > MAX_STATUS_ENTRIES {
            return Err(GitError::InvalidSelection);
        }
        let mut paths = paths
            .iter()
            .map(|path| operand(scope.root.family(), path))
            .collect::<Result<Vec<_>, _>>()?;
        paths.sort_unstable();
        paths.dedup();
        if paths.iter().map(|path| path.len() + 1).sum::<usize>() > MAX_STATUS_BYTES {
            return Err(GitError::InvalidSelection);
        }
        let state = self.project(id, scope)?;
        let exec = Arc::clone(&self.exec);
        let review = self.review.clone();
        mutate(state, move |state, cancel| async move {
            GitHost::inspect(&*exec, &state, false)
                .await?
                .rollback(&paths, review.as_ref(), cancel)
                .await
        })
        .await
    }

    async fn commit_as(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        message: &str,
        amend: bool,
    ) -> Result<CommitResult, GitError> {
        validate_commit_message(message).map_err(|error| match error {
            GitMessageError::Empty => GitError::EmptyCommitMessage,
            GitMessageError::Invalid => GitError::InvalidCommitMessage,
        })?;
        let state = self.project(id, scope)?;
        let exec = Arc::clone(&self.exec);
        let review = self.review.clone();
        let message = message.to_owned();
        let tree = self.commit_tree.clone();
        mutate(state, move |state, cancel| async move {
            let review = review.as_ref();
            let tree = tree.as_deref();
            let outcome = async {
                GitHost::inspect(&*exec, &state, false)
                    .await?
                    .commit(&message, amend, review, tree, cancel)
                    .await
            }
            .await;
            outcome.map_err(|error| {
                let cache = state.cache();
                if tree.is_some()
                    && [&cache.pending_commit, &cache.last_reviewed_commit]
                        .into_iter()
                        .flatten()
                        .any(|attempt| attempt.matches(&message, amend, review, tree))
                {
                    GitError::CommitUnconfirmed(Box::new(error))
                } else {
                    error
                }
            })
        })
        .await
    }
}

/// Serializes changes to project locations against in-flight Git mutations.
pub trait ProjectScopeFence: Send + Sync + 'static {
    fn fence<'a>(&'a self, ids: &'a [ProjectId]) -> crate::ports::BoxFuture<'a, ScopeFenceGuard>;
}

#[derive(Debug)]
pub struct ScopeFenceGuard {
    _operations: Vec<OwnedMutexGuard<()>>,
    _fence: ScopeIdsDropGuard,
}

struct ScopeIdsDropGuard {
    registry: Arc<Mutex<ProjectRegistry>>,
    ids: Vec<ProjectId>,
}

impl std::fmt::Debug for ScopeIdsDropGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScopeIdsDropGuard")
            .field("ids", &self.ids)
            .finish_non_exhaustive()
    }
}

impl Drop for ScopeIdsDropGuard {
    fn drop(&mut self) {
        let mut registry = self.registry.lock().unwrap_or_else(PoisonError::into_inner);
        for id in &self.ids {
            if let Some(count) = registry.fences.get_mut(id) {
                *count -= 1;
                if *count == 0 {
                    registry.fences.remove(id);
                }
            }
        }
        registry.prune();
    }
}

impl ProjectScopeFence for GitChanges {
    fn fence<'a>(&'a self, ids: &'a [ProjectId]) -> crate::ports::BoxFuture<'a, ScopeFenceGuard> {
        Box::pin(async move {
            let mut ids = ids.to_vec();
            ids.sort_unstable();
            ids.dedup();
            let operations = {
                let mut registry = self.projects.lock().unwrap_or_else(PoisonError::into_inner);
                ids.iter()
                    .map(|id| {
                        *registry.fences.entry(id.clone()).or_default() += 1;
                        if let Some(state) = registry.states.remove(id) {
                            state.retire();
                        }
                        let operation = registry.operations.entry(id.clone()).or_default();
                        let lock = operation.upgrade().unwrap_or_default();
                        *operation = Arc::downgrade(&lock);
                        lock
                    })
                    .collect::<Vec<_>>()
            };
            let fence = ScopeIdsDropGuard {
                registry: Arc::clone(&self.projects),
                ids,
            };
            let mut guards = Vec::with_capacity(operations.len());
            for lock in operations {
                guards.push(lock.lock_owned().await);
            }
            ScopeFenceGuard {
                _operations: guards,
                _fence: fence,
            }
        })
    }
}

/// Paths a Files tree asks about at once: the entries of one folder.
pub(crate) const MAX_IGNORE_QUERY: usize = 2_000;

/// `check-ignore -z` output: each path ends with a NUL. A path that is not
/// UTF-8 cannot have come from the view and is dropped.
fn parse_ignored(stdout: &[u8]) -> Vec<String> {
    stdout
        .split(|&byte| byte == 0)
        .filter(|path| !path.is_empty())
        .filter_map(|path| std::str::from_utf8(path).ok())
        .map(str::to_owned)
        .collect()
}

fn operand(family: OsFamily, path: &str) -> Result<String, GitPathError> {
    validate_repo_path(family, path)?;
    Ok(if family == OsFamily::Windows {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    })
}

/// Git reports normalized repository-relative paths, while the classifier expects a basename.
fn protected_git_filename(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    tauminus_domain::project_files::is_private_key(name, &[])
}

fn index_operands(family: OsFamily, paths: &[String]) -> Result<Vec<String>, GitError> {
    let mut paths = paths
        .iter()
        .map(|path| operand(family, path))
        .collect::<Result<Vec<_>, _>>()?;
    paths.sort_unstable();
    paths.dedup();
    if paths.iter().map(|path| path.len() + 1).sum::<usize>() > MAX_STATUS_BYTES {
        return Err(GitError::InvalidSelection);
    }
    Ok(paths)
}

async fn mutate<T, F>(
    state: Arc<ProjectGitState>,
    work: impl FnOnce(Arc<ProjectGitState>, watch::Receiver<bool>) -> F + Send + 'static,
) -> Result<T, GitError>
where
    T: Send + 'static,
    F: Future<Output = Result<T, GitError>> + Send + 'static,
{
    let guard = Arc::clone(&state.operation).lock_owned().await;
    state.check_scope()?;
    // Dropping the sender signals the bound adapter, while the owner keeps
    // the operation lock until the adapter has reaped the command.
    let (_alive, cancel) = watch::channel(false);
    tokio::spawn(async move {
        let _guard = guard;
        let (stop, stopped) = watch::channel(false);
        let work = work(Arc::clone(&state), stopped);
        tokio::pin!(work);
        let result = tokio::select! {
            biased;
            () = exec_cancelled(Some(cancel)) => {
                stop.send_replace(true);
                work.await
            }
            () = exec_cancelled(Some(state.retired.subscribe())) => {
                stop.send_replace(true);
                work.await
            }
            result = &mut work => result,
        };
        if let Err(error) = &result {
            state.observe_error(error);
        }
        result.map_err(public_error)
    })
    .await
    .map_err(|error| GitError::Unavailable(error.to_string()))?
}

async fn refresh_worker(
    exec: Arc<dyn HostExec>,
    projects: Arc<Mutex<ProjectRegistry>>,
    state: Arc<ProjectGitState>,
) {
    let mut changes = state.queued.subscribe();
    loop {
        changes.borrow_and_update();
        let (directive, pending, manual, counts, admitted_epoch) = {
            let mut cache = state.cache();
            let manual = cache.refresh.manual_pending();
            let directive = cache.refresh.poll(state.elapsed_ms());
            let (pending, manual) = match directive {
                RefreshDirective::Idle => {
                    cache.worker_active = false;
                    (None, false)
                }
                RefreshDirective::WaitUntil(_) => (None, false),
                RefreshDirective::RunNow => (cache.pending.take(), manual),
            };
            let counts =
                directive == RefreshDirective::RunNow && std::mem::take(&mut cache.counts_pending);
            (directive, pending, manual, counts, cache.offline_epoch)
        };
        match directive {
            RefreshDirective::WaitUntil(deadline) => {
                tokio::select! {
                    () = tokio::time::sleep_until(state.clock + Duration::from_millis(deadline)) => (),
                    _ = changes.changed() => (),
                }
            }
            RefreshDirective::RunNow => {
                let _operation = state.operation.lock().await;
                let discarded = {
                    let cache = state.cache();
                    (cache.offline_epoch != admitted_epoch).then(|| {
                        cache
                            .last_status
                            .as_ref()
                            .map(|snapshot| snapshot.value.clone())
                            .ok_or_else(|| GitError::Unreachable("not connected".into()))
                    })
                };
                let result = match discarded {
                    Some(result) => result,
                    None => {
                        refresh(&*exec, &projects, &state, !manual, counts, admitted_epoch).await
                    }
                };
                if let Some(pending) = pending {
                    pending.send_replace(Some(result));
                }
                state.cache().refresh.complete();
            }
            RefreshDirective::Idle => {
                drop(state);
                projects
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .prune();
                return;
            }
        }
    }
}

async fn refresh(
    exec: &dyn HostExec,
    projects: &Mutex<ProjectRegistry>,
    state: &ProjectGitState,
    passive: bool,
    with_counts: bool,
    admitted_epoch: u64,
) -> StatusResult {
    let result = async {
        state.check_scope()?;
        let git = GitHost::inspect(exec, state, passive).await?;
        let (mut status, review_id) = git.read_status().await?;
        if with_counts {
            // Keep partial results if an optional count reaches the refresh budget.
            if let Ok(Err(
                error @ (GitError::ScopeChanged(_)
                | GitError::NotARepository
                | GitError::Unreachable(_)
                | GitError::TimedOut),
            )) = tokio::time::timeout(
                Duration::from_millis(GIT_TIMEOUT_MS),
                git.populate_counts(&mut status),
            )
            .await
            {
                return Err(error);
            }
        }
        Ok((status, review_id))
    }
    .await;
    match result {
        Ok((status, review_id)) => {
            state.check_scope()?;
            let mut projects = projects.lock().unwrap_or_else(PoisonError::into_inner);
            let mut cache = state.cache();
            if cache.retired {
                return Err(GitError::Unavailable("project scope changed".into()));
            }
            if cache.offline_epoch != admitted_epoch {
                return cache
                    .last_status
                    .as_ref()
                    .map(|snapshot| snapshot.value.clone())
                    .ok_or_else(|| GitError::Unreachable("not connected".into()));
            }
            let result = CachedGitStatus {
                status: Arc::new(status),
                review_id,
                stale: false,
            };
            projects.store_locked(&mut cache, result.clone());
            drop(cache);
            projects.evict();
            Ok(result)
        }
        Err(error) => {
            state.observe_error(&error);
            if matches!(error, GitError::TimedOut | GitError::Unreachable(_))
                && let Some(last) = state.cache().last_status.as_ref()
            {
                return Ok(last.value.clone());
            }
            Err(public_error(error))
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum IndexOp {
    Stage,
    Unstage,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RepoIdentity {
    toplevel: HostPath,
    git_dir: HostPath,
    common_dir: HostPath,
    directories: Vec<PathPin>,
}

struct Repo {
    identity: RepoIdentity,
    empty_tree: &'static str,
    file_mode: bool,
    conversion: ConversionConfig,
    attr_source: String,
    tracked_attributes: HashMap<Vec<u8>, Option<Arc<[u8]>>>,
    read_snapshot: Option<GitReadSnapshot>,
    external_attributes: ExternalAttributes,
    isolate_system_attributes: bool,
    filters: Vec<String>,
    active_clean_filters: BTreeSet<String>,
    tracked_filter_names: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CommitTarget {
    Symbolic(String),
    Detached,
}

#[derive(Default)]
struct GitWriteDispatch {
    pins: Vec<PathPin>,
    index_transaction: Option<GitIndexTransaction>,
    /// A worktree file the transaction stages, as (checkout root, relative path).
    contained_file: Option<(String, String)>,
    /// Takes the selected project when the write is queued, for a caller that does not hold it.
    project: Option<crate::ports::LocalSetupDispatch>,
    /// Replaces the local command timeout, for a command that uses the network.
    timeout: Option<Duration>,
    /// Added to the command's environment.
    env: Vec<(String, String)>,
}

#[derive(Clone)]
struct UncertainCommit {
    review: Option<GitBranch>,
    tree: Option<String>,
    repo: RepoIdentity,
    target: CommitTarget,
    /// It replaces the commit it was made over instead of following it.
    amend: bool,
    expected_oid: String,
    message: String,
    result: CommitResult,
}

impl UncertainCommit {
    fn matches(
        &self,
        message: &str,
        amend: bool,
        review: Option<&GitBranch>,
        tree: Option<&str>,
    ) -> bool {
        self.message == message
            && self.amend == amend
            && self.tree.as_deref() == tree
            && match (review, self.review.as_ref()) {
                (Some(current), Some(previous)) => check_review(Some(current), previous).is_ok(),
                (None, None) => true,
                _ => false,
            }
    }
}

struct GitHost<'a> {
    runner: GitRunner<'a>,
    project: &'a ProjectGitState,
}

#[derive(Default)]
struct DiffAttributePolicy {
    binary: bool,
    binary_drivers: BTreeMap<String, &'static str>,
    requires_conversion: bool,
    pre_system_attrs: Option<Vec<u8>>,
}

const DIFF_ATTRIBUTES: [&str; 6] = [
    "diff",
    "text",
    "crlf",
    "ident",
    "eol",
    "working-tree-encoding",
];
const SENTINEL_DRIVER_KEYS: [&str; 3] = [
    "diff.unspecified.binary",
    "diff.set.binary",
    "diff.unset.binary",
];

fn valid_diff_driver_name(driver: &str) -> bool {
    !driver.is_empty() && !driver.contains('=') && !driver.chars().any(char::is_control)
}

fn binary_driver_value(value: &[u8]) -> Result<&'static str, GitError> {
    match value {
        b"true" => Ok("true"),
        b"false" => Ok("false"),
        value if value.eq_ignore_ascii_case(b"auto") => Ok("auto"),
        _ => Err(invalid_attributes()),
    }
}

fn sentinel_driver_values(drivers: &BTreeMap<String, &'static str>) -> (bool, bool, bool) {
    let [unspecified, set, unset] =
        SENTINEL_DRIVER_KEYS.map(|key| drivers.get(key) == Some(&"true"));
    (unspecified, set, unset)
}

#[derive(Default)]
struct ExternalAttributes {
    _user_bytes: Option<Vec<u8>>,
    system_bytes: Option<Vec<u8>>,
}

impl ExternalAttributes {
    fn verify_sentinel_drivers(&self, rules: &[&str]) -> Result<(), GitError> {
        if let Some(bytes) = &self.system_bytes {
            attribute_rules(bytes, |_, attrs| {
                if rules.iter().any(|rule| attrs.contains(rule)) {
                    return Err(invalid_attributes());
                }
                Ok(())
            })?;
        }
        Ok(())
    }
}

impl DiffAttributePolicy {
    fn classify(&self, diff: &mut FileDiff) {
        if self.binary && !matches!(diff.content, DiffContent::Empty) {
            diff.content = DiffContent::Binary {
                stats: DiffStats {
                    binary: true,
                    ..DiffStats::default()
                },
            };
        }
    }
}

struct GitRunner<'a> {
    exec: Arc<dyn BoundHostExec>,
    cwd: &'a HostPath,
    project: &'a ProjectGitState,
    repo: Option<Repo>,
    passive: bool,
    pins: Vec<PathPin>,
}

impl<'a> GitHost<'a> {
    async fn inspect(
        exec: &dyn HostExec,
        project: &'a ProjectGitState,
        passive: bool,
    ) -> Result<Self, GitError> {
        Self::inspect_pinned(exec, project, passive, &[]).await
    }

    async fn inspect_pinned(
        exec: &dyn HostExec,
        project: &'a ProjectGitState,
        passive: bool,
        pins: &[PathPin],
    ) -> Result<Self, GitError> {
        project.check_scope()?;
        let scope = &project.scope;
        if scope.host == HostRef::Local && scope.root.is_network() {
            return Err(GitError::Unavailable(
                "a network share cannot be read as a local repository".into(),
            ));
        }
        let exec = tokio::time::timeout(
            Duration::from_millis(GIT_TIMEOUT_MS),
            exec.bind(&scope.host, scope.host != HostRef::Local),
        )
        .await
        .map_err(|_| GitError::TimedOut)??;
        let mut runner = GitRunner {
            exec,
            cwd: &scope.root,
            project,
            repo: None,
            passive,
            pins: pins.to_vec(),
        };
        runner.pin_dir(&scope.root).await?;
        let discovery = check(
            runner
                .read(
                    &[
                        "rev-parse",
                        "--show-toplevel",
                        "--absolute-git-dir",
                        "--show-object-format",
                        "--is-inside-work-tree",
                        "--path-format=absolute",
                        "--git-path",
                        "info/attributes",
                        "--git-path",
                        "config",
                        "--git-path",
                        "config.worktree",
                    ],
                    SMALL_OUTPUT,
                )
                .await?,
            false,
        )?;
        let (mut repo, [attributes, config, worktree_config]) =
            parse_discovery(scope.root.family(), &discovery)?;
        runner.pin_dir(&repo.identity.toplevel).await?;
        runner.pin_dir(&repo.identity.git_dir).await?;
        runner.pin_dir(&repo.identity.common_dir).await?;
        repo.identity.directories.clone_from(&runner.pins);
        runner.probe_attr_source(&repo.attr_source).await?;
        runner.repo = Some(repo);
        runner
            .load_snapshot(&config, &worktree_config, &attributes)
            .await?;
        let repo = runner.repo.as_ref().expect("repository discovered");
        {
            let mut cache = project.cache();
            if cache.retired {
                return Err(GitError::Unavailable("project scope changed".into()));
            }
            if cache.repo.as_ref() != Some(&repo.identity) {
                cache.last_status = None;
                cache.repo = Some(repo.identity.clone());
            }
            if cache
                .pending_commit
                .as_ref()
                .is_some_and(|pending| pending.repo != repo.identity)
            {
                cache.pending_commit = None;
            }
            if cache
                .last_reviewed_commit
                .as_ref()
                .is_some_and(|last| last.repo != repo.identity)
            {
                cache.last_reviewed_commit = None;
            }
        }
        let mut git = Self { runner, project };
        git.load_attributes().await?;
        Ok(git)
    }

    async fn load_attributes(&mut self) -> Result<(), GitError> {
        let config = self
            .runner
            .read_policy(
                &["config", "--null", "--get-regexp", FILTER_CONFIG_KEYS],
                MAX_PINNED_FILE_BYTES,
            )
            .await?;
        let (mut names, active_clean_filters) = configured_filters(&config)?;
        let mut tracked_filter_names = BTreeSet::new();
        let mut paths = HashMap::new();
        let head = self.ref_oid("HEAD^{commit}").await?;
        if let Some(oid) = &head {
            self.tracked_attributes(oid, &mut tracked_filter_names, &mut paths)
                .await?;
        }
        for name in &tracked_filter_names {
            add_filter(&mut names, name)?;
        }
        let repo = self.runner.repo.as_mut().expect("repository discovered");
        if let Some(oid) = head {
            repo.attr_source = format!("--attr-source={oid}");
        }
        repo.tracked_attributes = paths;
        repo.tracked_filter_names = tracked_filter_names;
        repo.active_clean_filters = active_clean_filters;
        repo.filters = names
            .into_iter()
            .flat_map(|name| {
                ["clean=", "smudge=", "process=", "required=false"]
                    .map(|suffix| format!("filter.{name}.{suffix}"))
            })
            .collect();
        Ok(())
    }

    async fn tracked_attributes(
        &self,
        head: &str,
        names: &mut BTreeSet<String>,
        paths: &mut HashMap<Vec<u8>, Option<Arc<[u8]>>>,
    ) -> Result<(), GitError> {
        let mut request = self.runner.request(
            &[
                "diff-tree",
                "-r",
                "-z",
                "--raw",
                "--no-renames",
                "--no-abbrev",
                self.repo().empty_tree,
                head,
                "--",
                ":(top).gitattributes",
                ":(glob,top)**/.gitattributes",
            ],
            MAX_STATUS_BYTES,
            true,
            false,
        );
        // These are the only Git pathspecs authored by the application.
        request
            .env
            .retain(|(name, _)| name != "GIT_LITERAL_PATHSPECS");
        request
            .env
            .push(("GIT_LITERAL_PATHSPECS".into(), "0".into()));
        let tree = check(self.runner.read_request(request).await?, false)?;
        let mut records = nul_records(&tree).ok_or_else(invalid_attributes)?;
        let mut blobs = HashMap::<_, Arc<[u8]>>::new();
        while let Some(header) = records.next() {
            let path = records
                .next()
                .filter(|path| attribute_path(path))
                .ok_or_else(invalid_attributes)?;
            let header = std::str::from_utf8(header).map_err(|_| invalid_attributes())?;
            let [":000000", mode, _, oid, "A"] = header.split(' ').collect::<Vec<_>>()[..] else {
                return Err(invalid_attributes());
            };
            if !matches!(mode, "100644" | "100755") {
                paths.insert(path.to_vec(), None);
                continue;
            }
            if !valid_oid(oid, self.repo().empty_tree.len()) {
                return Err(invalid_attributes());
            }
            if let Some(blob) = blobs.get(oid) {
                paths.insert(path.to_vec(), Some(Arc::clone(blob)));
                continue;
            }
            if blobs.len() == 256 {
                return Err(invalid_attributes());
            }
            let blob = self.read_attribute_blob(oid).await?;
            attribute_rules(&blob, |pattern, attrs| {
                for attr in attrs {
                    if let Some(name) = attr.strip_prefix("filter=") {
                        if pattern.starts_with("[attr]") {
                            return Err(invalid_attributes());
                        }
                        add_filter(names, name)?;
                    }
                }
                Ok(())
            })?;
            let blob = Arc::<[u8]>::from(blob);
            blobs.insert(oid, Arc::clone(&blob));
            paths.insert(path.to_vec(), Some(blob));
        }
        Ok(())
    }

    async fn read_attribute_blob(&self, object: &str) -> Result<Vec<u8>, GitError> {
        let out = check(
            self.runner
                .read(&["cat-file", "blob", object], MAX_PINNED_FILE_BYTES + 1)
                .await?,
            false,
        )?;
        if out.truncated || out.stdout.len() > MAX_PINNED_FILE_BYTES {
            return Err(invalid_attributes());
        }
        Ok(out.stdout)
    }

    fn repo(&self) -> &Repo {
        self.runner.repo.as_ref().expect("repository inspected")
    }

    fn check_active(&self) -> Result<(), GitError> {
        self.runner.check_active()
    }

    async fn write(
        &self,
        args: &[&str],
        input: Option<Vec<u8>>,
        hooks: bool,
        cancel: watch::Receiver<bool>,
    ) -> Result<ExecOutput, ExecError> {
        self.write_pinned(args, input, hooks, cancel, GitWriteDispatch::default())
            .await
    }

    fn repo_key(&self) -> RepoKey {
        (
            self.project.scope.host.clone(),
            self.repo().identity.common_dir.clone(),
        )
    }

    fn check_repo_write(&self) -> Result<(), GitError> {
        if let Some(registry) = self.project.registry.upgrade() {
            registry
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .check_write(&self.repo_key())?;
        }
        Ok(())
    }

    async fn write_pinned(
        &self,
        args: &[&str],
        input: Option<Vec<u8>>,
        hooks: bool,
        cancel: watch::Receiver<bool>,
        dispatch: GitWriteDispatch,
    ) -> Result<ExecOutput, ExecError> {
        let key = self.repo_key();
        let registry = self.project.registry.upgrade();
        let lock = registry.as_ref().map(|registry| {
            let mut registry = registry.lock().unwrap_or_else(PoisonError::into_inner);
            registry.prune();
            let slot = registry.repo_operations.entry(key.clone()).or_default();
            let lock = slot.upgrade().unwrap_or_default();
            *slot = Arc::downgrade(&lock);
            lock
        });
        let _guard = if let Some(lock) = lock {
            Some(lock.lock_owned().await)
        } else {
            None
        };
        self.check_active()
            .map_err(|error| ExecError::ScopeChanged(error.to_string()))?;
        if *cancel.borrow() || cancel.has_changed().is_err() {
            return Err(ExecError::Cancelled);
        }
        if let Some(registry) = &registry {
            registry
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .check_write(&key)?;
        }
        let result = self
            .runner
            .write(args, input, hooks, cancel, dispatch)
            .await;
        if matches!(result, Err(ExecError::Unresolved(_)))
            && let Some(registry) = &registry
        {
            let resolution = self
                .runner
                .exec
                .pending_resolution()
                .unwrap_or_else(|| watch::channel(false).1);
            let mut registry = registry.lock().unwrap_or_else(PoisonError::into_inner);
            registry
                .unresolved_writes
                .retain(|_, entry| !*entry.borrow());
            registry.unresolved_writes.insert(key, resolution);
        }
        result
    }

    async fn read_status(&self) -> Result<(GitStatus, String), GitError> {
        let out = self.status_output(&[], true).await?;
        let mut status = parse_status(&out.stdout, out.truncated)?;
        let review_id = sha256_hex(&out.stdout);
        self.check_status_clean_filters(&status).await?;
        self.repo()
            .identity
            .toplevel
            .as_str()
            .clone_into(&mut status.repo_root);
        Ok((status, review_id))
    }

    async fn status_for(
        &self,
        paths: &[&str],
        include_untracked: bool,
    ) -> Result<GitStatus, GitError> {
        let out = self.status_output(paths, include_untracked).await?;
        Ok(parse_status(&out.stdout, out.truncated)?)
    }

    async fn status_output(
        &self,
        paths: &[&str],
        include_untracked: bool,
    ) -> Result<ExecOutput, GitError> {
        let mut args = vec![
            "status",
            "--porcelain=v2",
            "-z",
            if include_untracked {
                "--untracked-files=all"
            } else {
                "--untracked-files=no"
            },
            "--ignore-submodules=dirty",
        ];
        if paths.is_empty() {
            args.push("--branch");
        } else {
            args.push("--");
            args.extend(paths);
        }
        check(self.runner.read(&args, MAX_STATUS_BYTES).await?, false)
    }

    async fn check_status_clean_filters(&self, status: &GitStatus) -> Result<(), GitError> {
        let active = &self.repo().active_clean_filters;
        self.check_status_attributes(status, true).await?;
        if status.truncated && !active.is_disjoint(&self.repo().tracked_filter_names) {
            return Err(clean_filter_status_error());
        }
        if active.is_empty() {
            return Ok(());
        }
        let mut paths = BTreeSet::new();
        for entry in &status.entries {
            if !entry.staged
                && matches!(entry.state, GitFileState::Modified | GitFileState::Renamed)
            {
                if !entry.exact_path {
                    return Err(clean_filter_status_error());
                }
                paths.insert(entry.path.as_str());
                paths.extend(entry.orig_path.as_deref());
            }
        }
        // Disabling helpers can hide modifications. Check the complete
        // index as well as the paths reported by the isolated status.
        let tracked = self
            .runner
            .read(&["ls-files", "-z", "--cached"], MAX_STATUS_BYTES)
            .await?;
        if tracked.code != Some(0) || !tracked.stderr.is_empty() {
            return Err(clean_filter_status_error());
        }
        for path in nul_records(&tracked).ok_or_else(clean_filter_status_error)? {
            let path = std::str::from_utf8(path).map_err(|_| clean_filter_status_error())?;
            if path.is_empty() {
                return Err(clean_filter_status_error());
            }
            paths.insert(path);
        }
        let paths: Vec<_> = paths.into_iter().collect();
        if self.uses_active_clean_filter(&paths).await? {
            return Err(clean_filter_status_error());
        }
        Ok(())
    }

    async fn check_status_attributes(
        &self,
        status: &GitStatus,
        ignore_comments: bool,
    ) -> Result<(), GitError> {
        let unsafe_change = || {
            GitError::Unavailable(
                "uncommitted or ignored .gitattributes changes Git content conversion".into(),
            )
        };
        // Include ignored files and independent of the status entry cap.
        let mut request = self.runner.request(
            &[
                "ls-files",
                "-z",
                "--cached",
                "--others",
                "--",
                ":(icase,top).gitattributes",
                ":(glob,icase,top)**/.gitattributes",
            ],
            MAX_PINNED_FILE_BYTES,
            true,
            false,
        );
        request
            .env
            .retain(|(name, _)| name != "GIT_LITERAL_PATHSPECS");
        request
            .env
            .push(("GIT_LITERAL_PATHSPECS".into(), "0".into()));
        let files = check(self.runner.read_request(request).await?, false)?;
        let mut paths = changed_attribute_paths(&status.entries)
            .map_err(|_| unsafe_change())?
            .into_iter()
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        for path in nul_records(&files)
            .ok_or_else(unsafe_change)?
            .chain(self.repo().tracked_attributes.keys().map(Vec::as_slice))
        {
            let path = std::str::from_utf8(path).map_err(|_| unsafe_change())?;
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
            if !name.eq_ignore_ascii_case(".gitattributes") {
                return Err(unsafe_change());
            }
            validate_repo_path(self.repo().identity.toplevel.family(), path)
                .map_err(|_| unsafe_change())?;
            // Read the exact spelling Git opens. On a case-sensitive
            // filesystem this safely ignores uppercase lookalikes.
            paths.insert(if parent.is_empty() {
                ".gitattributes".to_owned()
            } else {
                format!("{parent}/.gitattributes")
            });
        }
        if paths.len() > 256 {
            return Err(unsafe_change());
        }
        let operands = paths.iter().map(String::as_str).collect::<Vec<_>>();
        let mut remaining = operands.as_slice();
        while !remaining.is_empty() {
            let (batch, rest) = next_batch(remaining);
            remaining = rest;
            let limited;
            let entries = if status.truncated {
                limited = self.status_for(batch, true).await?;
                if limited.truncated {
                    return Err(unsafe_change());
                }
                &limited.entries
            } else {
                &status.entries
            };
            for path in batch {
                self.check_attribute_file(path, entries, ignore_comments)
                    .await
                    .map_err(|_| unsafe_change())?;
            }
        }
        Ok(())
    }

    async fn uses_active_clean_filter(&self, mut paths: &[&str]) -> Result<bool, GitError> {
        if self.repo().active_clean_filters.is_empty() {
            return Ok(false);
        }
        while !paths.is_empty() {
            let (batch, remaining) = next_batch(paths);
            paths = remaining;
            if !self.active_clean_filter_batch(batch).await?.is_empty() {
                return Ok(true);
            }
        }
        Ok(false)
    }

    async fn active_clean_filter_batch<'p>(
        &self,
        batch: &[&'p str],
    ) -> Result<BTreeSet<&'p str>, GitError> {
        let active = &self.repo().active_clean_filters;
        if active.is_empty() {
            return Ok(BTreeSet::new());
        }
        let mut input = Vec::new();
        for path in batch {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        let out = self
            .runner
            .read_attribute_policy_input(
                &["check-attr", "-z", "--stdin", "filter"],
                MAX_PINNED_FILE_BYTES,
                Some(input),
            )
            .await?;
        if out.code != Some(0) || !out.stderr.is_empty() {
            return Err(invalid_attributes());
        }
        let mut fields = nul_records(&out).ok_or_else(invalid_attributes)?;
        let mut filtered = BTreeSet::new();
        for path in batch {
            if fields.next() != Some(path.as_bytes()) || fields.next() != Some(b"filter") {
                return Err(invalid_attributes());
            }
            let value = std::str::from_utf8(fields.next().ok_or_else(invalid_attributes)?)
                .map_err(|_| invalid_attributes())?;
            if active.contains(value) {
                filtered.insert(*path);
            }
        }
        if fields.next().is_some() {
            return Err(invalid_attributes());
        }
        Ok(filtered)
    }

    async fn verify_diff_path(&self, path: &str) -> Result<GitStatus, GitError> {
        match self
            .verify_batch(
                &[path],
                |entry, path| entry.path == path || is_staged_rename_source(entry, path),
                |_| GitError::FileNotFound,
            )
            .await
        {
            Err(GitError::FileNotFound) => {
                let file = repo_file(&self.repo().identity.toplevel, path)?;
                if self.runner.exec.path_absent(file.as_str()).await? {
                    Err(GitError::FileNotFound)
                } else {
                    Err(GitPathError.into())
                }
            }
            result => result,
        }
    }

    async fn diff(&self, path: &str, scope: DiffScope) -> Result<FileDiff, GitError> {
        let path_status = self.verify_diff_path(path).await?;
        if scope != DiffScope::Head
            && path_status.entries.iter().any(|entry| {
                entry.path == path && entry.exact_path && entry.state == GitFileState::Conflicted
            })
        {
            return Ok(FileDiff {
                metadata: Vec::new(),
                path: path.to_owned(),
                orig_path: None,
                content: DiffContent::Conflicted,
            });
        }
        let scope = if scope == DiffScope::TabHead {
            DiffScope::Head
        } else {
            scope
        };
        self.compare_file(path, scope, path_status).await
    }

    async fn compare_file(
        &self,
        path: &str,
        scope: DiffScope,
        path_status: GitStatus,
    ) -> Result<FileDiff, GitError> {
        let status = self.status_for(&[], true).await?;
        let entries = path_status
            .entries
            .iter()
            .filter(|entry| entry.path == path && entry.exact_path);
        let orig = status
            .entries
            .iter()
            .filter(|entry| {
                entry.path == path
                    && entry.exact_path
                    && entry.state == GitFileState::Renamed
                    && (scope == DiffScope::Head || entry.staged == (scope == DiffScope::Staged))
            })
            .filter_map(|entry| entry.orig_path.as_deref())
            .find(|source| {
                validate_repo_path(self.repo().identity.toplevel.family(), source).is_ok()
            });
        self.check_diff_attributes(path, orig, &status, scope)
            .await?;
        let untracked = entries
            .clone()
            .any(|entry| entry.state == GitFileState::Untracked);
        let removed_from_index = entries
            .clone()
            .any(|entry| entry.staged && entry.state == GitFileState::Deleted)
            || status
                .entries
                .iter()
                .any(|entry| is_staged_rename_source(entry, path));
        let head = if status.truncated && scope == DiffScope::Head {
            self.head().await?
        } else {
            status.branch.oid
        };
        if let Some(head) = head
            .as_deref()
            .filter(|_| scope == DiffScope::Head && untracked && removed_from_index)
        {
            let policy = self.diff_attribute_policy(path, None).await?;
            return self
                .diff_head_blob_to_worktree(path, head, path, None, &policy)
                .await;
        }
        let policy = self.diff_attribute_policy(path, orig).await?;
        let mut request = self.file_diff_request(
            scope,
            head.as_deref(),
            path,
            orig,
            path_status.entries.iter().chain(&status.entries),
            &policy,
        );
        let mut out = check(self.runner.read_request(request.clone()).await?, false)?;
        let mut no_index = false;
        self.verify_diff_attributes(path, orig, &policy).await?;
        if scope != DiffScope::Staged && untracked && !out.truncated && out.stdout.is_empty() {
            let operand = format!("./{path}");
            let mut args = diff_args();
            args.extend(["--numstat", "--no-index", "--", "/dev/null", &operand]);
            request = self.diff_request(&args, &policy);
            no_index = true;
            out = check(self.runner.read_request(request.clone()).await?, true)?;
            self.verify_diff_attributes(path, orig, &policy).await?;
        }
        let mut diff = match parse_diff_with_numstat(path, &out.stdout, out.truncated) {
            Err(GitParseError::MultipleFiles) if scope == DiffScope::Head => {
                let (Some(source), Some(head)) = (orig, head.as_deref()) else {
                    return Err(GitParseError::MultipleFiles.into());
                };
                return self
                    .diff_head_blob_to_worktree(path, head, source, Some(source), &policy)
                    .await;
            }
            result => result?,
        };
        policy.classify(&mut diff);
        if !matches!(diff.content, DiffContent::Empty) && diff.orig_path.is_none() {
            diff.orig_path = orig.map(str::to_owned);
        }
        self.check_diff_content(&diff, &out, request, no_index)
            .await?;
        Ok(diff)
    }

    fn file_diff_request<'s>(
        &self,
        scope: DiffScope,
        head: Option<&str>,
        path: &str,
        orig: Option<&str>,
        mut entries: impl Iterator<Item = &'s GitStatusEntry>,
        policy: &DiffAttributePolicy,
    ) -> ExecRequest {
        let mut args = diff_args();
        args.push("--numstat");
        match scope {
            DiffScope::Head | DiffScope::TabHead => {
                args.push(head.unwrap_or(self.repo().empty_tree));
            }
            DiffScope::Staged => args.push("--cached"),
            DiffScope::Unstaged => (),
        }
        args.push("--");
        let endpoints: Vec<_> = std::iter::once(path).chain(orig).collect();
        let needs_exact = entries.any(|entry| {
            endpoints.iter().any(|endpoint| {
                entry
                    .path
                    .strip_prefix(*endpoint)
                    .is_some_and(|tail| tail.starts_with('/'))
            })
        });
        let exact_args: Vec<_> = if needs_exact {
            endpoints.iter().map(|p| exact_diff_pathspec(p)).collect()
        } else {
            Vec::new()
        };
        if needs_exact {
            args.extend(exact_args.iter().map(String::as_str));
        } else {
            args.extend(endpoints);
        }
        let mut request = self.diff_request(&args, policy);
        if needs_exact {
            request
                .env
                .retain(|(name, _)| name != "GIT_LITERAL_PATHSPECS");
            request
                .env
                .push(("GIT_LITERAL_PATHSPECS".into(), "0".into()));
        }
        request
    }

    /// Classify both exact Git inputs before releasing any hunk or function context.
    async fn check_diff_content(
        &self,
        diff: &FileDiff,
        out: &ExecOutput,
        mut request: ExecRequest,
        no_index: bool,
    ) -> Result<(), GitError> {
        use tauminus_domain::git_status::{diff_blob_pair, diff_snapshot_headers};
        use tauminus_domain::project_files::is_private_key;
        let protected = || GitError::Unavailable("This file cannot be previewed.".into());
        let names = [Some(diff.path.as_str()), diff.orig_path.as_deref()];
        if names.into_iter().flatten().any(protected_git_filename) {
            return Err(protected());
        }
        if !matches!(&diff.content, DiffContent::Patch { hunks, .. } if !hunks.is_empty()) {
            return Ok(());
        }
        let headers =
            if let Some(headers) = diff_snapshot_headers(&out.stdout, false, out.truncated) {
                headers
            } else {
                // The ordinary hunk starts below the header. Read bounded full context with
                // identical operands and conversion policy. Full blob IDs tie this read to
                // the patch even if an external process changes the worktree or index.
                let pair = diff_blob_pair(&out.stdout).ok_or_else(protected)?;
                // Avoid signed context arithmetic overflow in older Git versions.
                let context = request
                    .argv
                    .iter_mut()
                    .find(|arg| arg.as_str() == "--unified=3")
                    .ok_or_else(protected)?;
                *context = "--unified=1048576".into();
                let full = check(self.runner.read_request(request).await?, no_index)?;
                if diff_blob_pair(&full.stdout) != Some(pair) {
                    return Err(GitError::ScopeChanged(
                        "Git content changed while reading the diff.".into(),
                    ));
                }
                diff_snapshot_headers(&full.stdout, true, full.truncated).ok_or_else(protected)?
            };
        if headers.iter().any(|bytes| is_private_key("", bytes)) {
            return Err(protected());
        }
        Ok(())
    }

    fn diff_request(&self, args: &[&str], policy: &DiffAttributePolicy) -> ExecRequest {
        let mut request = self.runner.request(args, DIFF_OUTPUT, true, false);
        request.argv.splice(
            1..1,
            policy
                .binary_drivers
                .iter()
                .flat_map(|(key, binary)| ["-c".into(), format!("{key}={binary}")]),
        );
        request
    }

    async fn check_diff_attributes(
        &self,
        path: &str,
        orig: Option<&str>,
        status: &GitStatus,
        scope: DiffScope,
    ) -> Result<(), GitError> {
        let mut files = vec![path];
        files.extend(orig);
        if scope != DiffScope::Staged && self.uses_active_clean_filter(&files).await? {
            return Err(GitError::Unavailable(
                "Git clean filters cannot be evaluated during safe read-only comparisons; inspect this file in the terminal".into(),
            ));
        }
        if attribute_path(path.as_bytes()) {
            return Ok(());
        }
        let unsafe_change = || {
            GitError::Unavailable(
                "uncommitted or ignored .gitattributes changes file diff semantics; commit or review .gitattributes first".into(),
        )
        };
        let mut paths = BTreeSet::from([".gitattributes".to_owned()]);
        for path in files {
            paths.extend(
                path.match_indices('/')
                    .map(|(end, _)| format!("{}/.gitattributes", &path[..end])),
            );
        }
        // A truncated or filtered status does not make an on-disk attribute
        // file invisible. Status only supplies the extra staged changes.
        let changed = changed_attribute_paths(&status.entries).map_err(|_| unsafe_change())?;
        let limited;
        let entries = if status.truncated {
            paths.extend(changed.into_iter().map(str::to_owned));
            let operands = paths.iter().map(String::as_str).collect::<Vec<_>>();
            limited = self.status_for(&operands, true).await?;
            if limited.truncated {
                return Err(unsafe_change());
            }
            &limited.entries
        } else {
            &status.entries
        };
        paths.extend(
            changed_attribute_paths(entries)
                .map_err(|_| unsafe_change())?
                .into_iter()
                .map(str::to_owned),
        );
        for attr_path in paths {
            self.check_attribute_file(&attr_path, entries, false)
                .await
                .map_err(|_| unsafe_change())?;
        }
        Ok(())
    }

    async fn check_attribute_file(
        &self,
        path: &str,
        entries: &[GitStatusEntry],
        ignore_comments: bool,
    ) -> Result<(), GitError> {
        let repo = self.repo();
        let fallback;
        let head = match repo.tracked_attributes.get(path.as_bytes()) {
            Some(Some(blob)) => Some(blob.as_ref()),
            Some(None) => {
                let source = repo.attr_source.trim_start_matches("--attr-source=");
                fallback = self
                    .read_attribute_blob(&format!("{source}:{path}"))
                    .await?;
                Some(fallback.as_slice())
            }
            None => None,
        };
        let validate = |bytes: Option<&[u8]>| {
            if ignore_comments {
                // A changed attribute name can invoke a macro defined in
                // another file, so compare all rules that Git might apply.
                if !attribute_rule_lines(bytes.unwrap_or_default())
                    .eq(attribute_rule_lines(head.unwrap_or_default()))
                {
                    return Err(invalid_attributes());
                }
            } else if let Some(head) = head {
                if bytes != Some(head) {
                    return Err(invalid_attributes());
                }
            } else if let Some(bytes) = bytes {
                attribute_rules(bytes, |_, _| Err(invalid_attributes()))?;
            }
            Ok(())
        };
        if let Some(entry) = entries.iter().find(|entry| {
            entry.staged && (entry.path == path || entry.orig_path.as_deref() == Some(path))
        }) {
            if entry.path == path && entry.state != GitFileState::Deleted {
                validate(Some(&self.read_attribute_blob(&format!(":{path}")).await?))?;
            } else {
                validate(None)?;
            }
        }
        let file = self.inspect_worktree_attribute(path).await?;
        validate(file.as_ref().map(|file| file.bytes.as_slice()))
    }

    async fn inspect_worktree_attribute(&self, path: &str) -> Result<Option<PinnedFile>, GitError> {
        let path = repo_file(&self.repo().identity.toplevel, path)?;
        Ok(self.runner.exec.inspect_file(path.as_str()).await?)
    }

    async fn diff_head_blob_to_worktree(
        &self,
        path: &str,
        head: &str,
        head_path: &str,
        orig_path: Option<&str>,
        policy: &DiffAttributePolicy,
    ) -> Result<FileDiff, GitError> {
        if !policy.binary && policy.requires_conversion {
            return Err(GitError::Unavailable(
                "Git attributes require content conversion for this comparison".into(),
            ));
        }
        let tree = check(
            self.runner
                .read(&["ls-tree", "-z", head, "--", head_path], SMALL_OUTPUT)
                .await?,
            false,
        )?;
        let (head_executable, head_object) =
            comparison_tree_entry(&tree, head_path, self.repo().empty_tree.len()).ok_or_else(
                || GitError::Unavailable("HEAD comparison requires a regular Git blob".into()),
            )?;
        let root = &self.repo().identity.toplevel;
        let worktree_file = repo_file(root, path)?;
        let mut args = diff_args();
        args.extend(["--numstat", "--", path]);
        let mut request = self.diff_request(&args, policy);
        request
            .argv
            .splice(1..1, ["-c".into(), "core.splitIndex=false".into()]);
        for (end, _) in path.match_indices('/') {
            let ancestor = repo_file(root, &path[..end])?;
            let ancestor = ancestor.as_str();
            match self.runner.exec.dir_identity(ancestor).await {
                Ok(Some(id)) => request.pins.push(PathPin::Dir {
                    path: ancestor.into(),
                    id,
                }),
                Ok(None) => (),
                Err(ExecError::ScopeChanged(_))
                    if self.runner.exec.path_absent(ancestor).await? =>
                {
                    request.pins.push(PathPin::Absent {
                        path: ancestor.into(),
                    });
                    break;
                }
                Err(error) => return Err(error.into()),
            }
        }
        request
            .git_snapshot
            .as_mut()
            .ok_or_else(invalid_attributes)?
            .blob_comparison = Some(GitBlobComparison {
            head_object: head_object.to_owned(),
            head_executable,
            worktree_file: worktree_file.as_str().to_owned(),
        });
        let out = check(self.runner.read_request(request.clone()).await?, false)?;
        self.verify_diff_attributes(path, orig_path, policy).await?;
        let mut diff = parse_diff_with_numstat(path, &out.stdout, out.truncated)?;
        policy.classify(&mut diff);
        diff.orig_path = orig_path.map(str::to_owned);
        self.check_diff_content(&diff, &out, request, false).await?;
        Ok(diff)
    }

    async fn read_diff_attributes(
        &self,
        path: &str,
        orig: Option<&str>,
    ) -> Result<ExecOutput, GitError> {
        let mut args = vec!["check-attr", "-z"];
        args.extend(DIFF_ATTRIBUTES);
        args.extend(["--", path]);
        args.extend(orig);
        // Git echoes both paths for every attribute.
        let cap = SMALL_OUTPUT + DIFF_ATTRIBUTES.len() * (path.len() + orig.map_or(0, str::len));
        self.runner
            .read_attribute_policy_input(&args, cap, None)
            .await
    }

    async fn verify_diff_attributes(
        &self,
        path: &str,
        orig: Option<&str>,
        policy: &DiffAttributePolicy,
    ) -> Result<(), GitError> {
        let Some(before) = &policy.pre_system_attrs else {
            return Ok(());
        };
        let after = self.read_diff_attributes(path, orig).await?;
        if after.code != Some(0)
            || after.truncated
            || !after.stderr.is_empty()
            || &after.stdout != before
        {
            return Err(GitError::Unavailable(
                "Git system attributes changed during comparison".into(),
            ));
        }
        Ok(())
    }

    async fn diff_attribute_policy(
        &self,
        path: &str,
        orig: Option<&str>,
    ) -> Result<DiffAttributePolicy, GitError> {
        // Keep conversion attributes from the same lookup for the private HEAD
        // comparison. Ordinary diffs let Git apply built-in conversions.
        let attrs = self.read_diff_attributes(path, orig).await?;
        if attrs.code != Some(0) || !attrs.stderr.is_empty() {
            return Err(invalid_attributes());
        }
        let mut fields = nul_records(&attrs).ok_or_else(invalid_attributes)?;
        let mut result = DiffAttributePolicy::default();
        let mut drivers = BTreeSet::new();
        let mut saw_unspecified = false;
        let mut saw_set = false;
        let mut unset_paths = Vec::new();
        for path in [Some(path), orig].into_iter().flatten() {
            for name in DIFF_ATTRIBUTES {
                let (Some(actual_path), Some(actual_name), Some(value)) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    return Err(invalid_attributes());
                };
                if actual_path != path.as_bytes() || actual_name != name.as_bytes() {
                    return Err(invalid_attributes());
                }
                match (name, value) {
                    ("diff", b"unset") => unset_paths.push(path),
                    ("diff", b"unspecified") => saw_unspecified = true,
                    ("diff", b"set") => saw_set = true,
                    (_, b"unset" | b"unspecified") => (),
                    ("diff", driver) => {
                        drivers.insert(driver);
                    }
                    _ => result.requires_conversion = true,
                }
            }
        }
        if fields.next().is_some() {
            return Err(invalid_attributes());
        }
        drop(fields);
        let legacy_system = !self.repo().isolate_system_attributes;
        if legacy_system {
            // Git 2.41 can read a system attributes path we cannot discover.
            // Carry every configured driver in case the effective rule changes.
            result.binary_drivers = self
                .runner
                .binary_driver_config(r"^diff\..*\.binary$", MAX_PINNED_FILE_BYTES)
                .await?;
        }
        for driver in drivers {
            let driver = std::str::from_utf8(driver).map_err(|_| invalid_attributes())?;
            if !valid_diff_driver_name(driver) {
                return Err(invalid_attributes());
            }
            let key = format!("diff.{driver}.binary");
            if legacy_system {
                result.binary |= result.binary_drivers.get(&key) == Some(&"true");
                continue;
            }
            let policy = self
                .runner
                .read_policy(
                    &["config", "--type=bool-or-str", "--get", &key],
                    SMALL_OUTPUT,
                )
                .await?;
            match (
                policy.code,
                policy.stdout.as_slice(),
                policy.stderr.as_slice(),
            ) {
                (Some(0), raw, []) if !policy.truncated => {
                    let value = raw
                        .strip_suffix(b"\r\n")
                        .or_else(|| raw.strip_suffix(b"\n"))
                        .ok_or_else(invalid_attributes)?;
                    let value = binary_driver_value(value)?;
                    result.binary |= value == "true";
                    result.binary_drivers.insert(key, value);
                }
                (Some(1), [], []) if !policy.truncated => {}
                _ => return Err(invalid_attributes()),
            }
        }
        result.pre_system_attrs = legacy_system.then_some(attrs.stdout);
        if saw_unspecified || saw_set || !unset_paths.is_empty() {
            self.apply_sentinel_diff_policy(&mut result, saw_unspecified, saw_set, &unset_paths)
                .await?;
        }
        Ok(result)
    }

    async fn apply_sentinel_diff_policy(
        &self,
        result: &mut DiffAttributePolicy,
        saw_unspecified: bool,
        saw_set: bool,
        unset_paths: &[&str],
    ) -> Result<(), GitError> {
        let external = &self.repo().external_attributes;
        let legacy_system = result.pre_system_attrs.is_some();
        let (unspecified, set, unset) = if legacy_system {
            sentinel_driver_values(&result.binary_drivers)
        } else {
            self.runner.sentinel_binary_config().await?
        };
        // On Git 2.41 an unknown system file can change between lookups.
        // Bare attributes and equally named drivers can yield identical output.
        if legacy_system && ((saw_unspecified && unspecified) || (saw_set && set)) {
            return Err(invalid_attributes());
        }
        let mut external_rules = Vec::new();
        for (active, rule, key) in [
            (
                saw_unspecified && unspecified,
                "diff=unspecified",
                "diff.unspecified.binary",
            ),
            (saw_set && set, "diff=set", "diff.set.binary"),
        ] {
            if active {
                external_rules.push(rule);
                result.binary_drivers.insert(key.to_owned(), "true");
            }
        }
        if !unset_paths.is_empty() {
            if unset {
                result.binary = true;
                result
                    .binary_drivers
                    .insert("diff.unset.binary".to_owned(), "true");
            } else if (legacy_system || external.system_bytes.is_some())
                && self.has_external_diff_unset(unset_paths).await?
            {
                // The system file supplies an ambiguous "unset". Legacy Git cannot
                // identify that file, and changing -diff to diff=unset is invisible
                // even to a second check-attr. Neither text nor binary is verified.
                if legacy_system {
                    return Err(invalid_attributes());
                }
                external_rules.push("diff=unset");
                result.binary = true;
            }
        }
        if !external_rules.is_empty() {
            external.verify_sentinel_drivers(&external_rules)?;
        }
        Ok(())
    }

    async fn has_external_diff_unset(&self, paths: &[&str]) -> Result<bool, GitError> {
        // Git prints the same value for -diff and diff=unset. If the
        // isolated lookup agrees, Git can distinguish the snapshotted rules
        // during the isolated diff itself.
        let mut args = vec!["check-attr", "-z", "diff", "--"];
        args.extend_from_slice(paths);
        let cap = SMALL_OUTPUT + paths.iter().map(|path| path.len()).sum::<usize>();
        let mut request = self.runner.request(&args, cap, true, false);
        if !self.repo().isolate_system_attributes {
            request.env.push(("GIT_ATTR_NOSYSTEM".into(), "1".into()));
        }
        let attrs = self.runner.read_request(request).await?;
        if attrs.code != Some(0) || !attrs.stderr.is_empty() {
            return Err(invalid_attributes());
        }
        let mut fields = nul_records(&attrs).ok_or_else(invalid_attributes)?;
        let mut external_unset = false;
        for path in paths {
            if fields.next() != Some(path.as_bytes()) || fields.next() != Some(b"diff") {
                return Err(invalid_attributes());
            }
            external_unset |= fields.next().ok_or_else(invalid_attributes)? != b"unset";
        }
        if fields.next().is_some() {
            return Err(invalid_attributes());
        }
        Ok(external_unset)
    }

    async fn update_index(
        &self,
        paths: &[String],
        operation: IndexOp,
        review: Option<&GitBranch>,
        cancel: watch::Receiver<bool>,
    ) -> Result<(), GitError> {
        self.check_repo_write()?;
        let status = self.index_selection_status().await?;
        let (args, input, dispatch) = self.index_update(paths, operation, review, &status).await?;
        self.project.mark_stale();
        let out = self
            .write_pinned(args, Some(input), false, cancel, dispatch)
            .await?;
        self.finish_index_update(&out)
    }

    async fn index_update(
        &self,
        paths: &[String],
        operation: IndexOp,
        review: Option<&GitBranch>,
        status: &GitStatus,
    ) -> Result<(&'static [&'static str], Vec<u8>, GitWriteDispatch), GitError> {
        let review_pins = self.review_pins(review, &status.branch).await?;
        if review.is_some() {
            check_staged_names(status)?;
        }
        let staged = operation == IndexOp::Unstage;
        let selected: HashSet<&str> = paths.iter().map(String::as_str).collect();
        let mut unique = selected.clone();
        let mut unstage_paths = UnstagePaths::default();
        for entry in status
            .entries
            .iter()
            .filter(|entry| entry.staged == staged && entry.state == GitFileState::Renamed)
        {
            if let Some(source) = entry.orig_path.as_deref()
                && (selected.contains(entry.path.as_str()) || selected.contains(source))
            {
                if !entry.exact_path {
                    return Err(GitPathError.into());
                }
                validate_repo_path(self.repo().identity.toplevel.family(), source)?;
                validate_repo_path(self.repo().identity.toplevel.family(), &entry.path)?;
                if staged {
                    unstage_paths.head_files.insert(source);
                    unstage_paths.destinations.insert(entry.path.as_str());
                }
                unique.extend([entry.path.as_str(), source]);
            }
        }
        let mut paths: Vec<_> = unique.into_iter().collect();
        paths.sort_unstable();
        let byte_count = paths.iter().map(|path| path.len() + 1).sum::<usize>();
        if byte_count > MAX_STATUS_BYTES {
            return Err(GitError::InvalidSelection);
        }
        let lossy_paths = lossy_status_paths(&status.entries);
        if staged {
            unstage_paths.include_selected_changes(&status.entries, &paths);
        }
        let stage_removals = if operation == IndexOp::Stage {
            stage_removal_paths(&status.entries)
        } else {
            HashSet::new()
        };
        let to_verify: Vec<_> = paths
            .iter()
            .copied()
            .filter(|path| {
                !unstage_paths.head_files.contains(path)
                    && !unstage_paths.index_only.contains(path)
                    && !unstage_paths.destinations.contains(path)
                    && (!stage_removals.contains(path) || lossy_paths.contains(path))
            })
            .collect();
        self.verify_paths(&to_verify, operation == IndexOp::Stage, |path| {
            operation == IndexOp::Stage && !lossy_paths.contains(path)
        })
        .await?;
        let mut input = Vec::with_capacity(byte_count);
        let mut dispatch = GitWriteDispatch::default();
        let args: &[&str] = match operation {
            IndexOp::Stage => {
                dispatch.pins.extend(
                    self.repo()
                        .read_snapshot
                        .iter()
                        .flat_map(|snapshot| snapshot.excludes_file.iter().cloned()),
                );
                stage_input(&paths, &stage_removals, &mut input)
            }
            IndexOp::Unstage => {
                dispatch = self
                    .unstage_dispatch(
                        &paths,
                        &unstage_paths,
                        status.branch.oid.as_deref(),
                        &mut input,
                    )
                    .await?;
                &["update-index", "-z", "--index-info"]
            }
        };
        dispatch.pins.extend(review_pins);
        Ok((args, input, dispatch))
    }

    fn finish_index_update(&self, out: &ExecOutput) -> Result<(), GitError> {
        if let Some(error) = &out.post_pin_error {
            if matches!(error, ExecError::ScopeChanged(_)) {
                self.project.invalidate_repository();
            }
            if out.code == Some(0) {
                return Err(GitError::Unavailable(
                    "Git index update exited cleanly, but repository scope could not be revalidated afterwards; refresh status to verify".into(),
                ));
            }
        }
        check_write(out)
    }

    async fn select_commit_tree(
        &self,
        stage: &[String],
        unstage: &[String],
        branch: &GitBranch,
        status_id: &str,
        expected: Option<(String, String)>,
        cancel: watch::Receiver<bool>,
    ) -> Result<(String, String), GitError> {
        self.check_repo_write()?;
        // The snapshot precedes the status check. The host rechecks its tree under lock.
        let before = self.parse_oid(self.runner.read(&["write-tree"], SMALL_OUTPUT).await?)?;
        if expected
            .as_ref()
            .is_some_and(|(from, to)| from != &before || !valid_oid(to, before.len()))
        {
            return Err(changed_index());
        }
        let out = self.status_output(&[], true).await?;
        let status = parse_status(&out.stdout, out.truncated)?;
        check_review(Some(branch), &status.branch)?;
        if status.truncated || sha256_hex(&out.stdout) != status_id {
            return Err(changed_index());
        }
        self.check_commit_state(&status).await?;
        let (_, input, mut dispatch) = self
            .index_update(unstage, IndexOp::Unstage, Some(branch), &status)
            .await?;
        let (args, stage_paths, staging) = self
            .index_update(stage, IndexOp::Stage, None, &status)
            .await?;
        dispatch.pins.extend(staging.pins);
        let applying = expected.is_some();
        dispatch
            .index_transaction
            .as_mut()
            .expect("unstage uses a locked index")
            .selection = Some(crate::ports::GitIndexSelection {
            before: before.clone(),
            after: expected.map(|(_, tree)| tree),
            stage_paths,
            stage_removals: args.contains(&"--remove"),
        });
        let out = self
            .write_pinned(
                &crate::ports::GitIndexSelection::INDEX_INFO,
                Some(input),
                false,
                cancel,
                dispatch,
            )
            .await?;
        if out.code == Some(123) {
            return Err(changed_index());
        }
        self.finish_index_update(&out)?;
        let after = self.parse_oid(out)?;
        if applying {
            self.project.mark_stale();
        }
        Ok((before, after))
    }

    async fn index_selection_status(&self) -> Result<GitStatus, GitError> {
        let mut status = self.status_for(&[], true).await?;
        if status.truncated {
            status = self.status_for(&[], false).await?;
        }
        // A truncated tracked scan could omit a rename partner.
        if status.truncated {
            return Err(GitError::Unavailable(
                "Git status exceeds the index selection limit".into(),
            ));
        }
        Ok(status)
    }

    async fn unstage_dispatch(
        &self,
        paths: &[&str],
        unstage_paths: &UnstagePaths<'_>,
        status_head: Option<&str>,
        input: &mut Vec<u8>,
    ) -> Result<GitWriteDispatch, GitError> {
        let (target, expected_head) = self.head_state().await?;
        if expected_head.as_deref() != status_head {
            return Err(GitError::Unavailable(
                "Git HEAD changed while preparing to unstage; refresh and retry".into(),
            ));
        }
        self.unstage_input(paths, unstage_paths, expected_head.as_deref(), input)
            .await?;
        let pins = self.head_pins(&target, expected_head.as_deref()).await?;
        let identity = &self.repo().identity;
        let symbolic_ref = match target {
            CommitTarget::Detached => None,
            CommitTarget::Symbolic(reference) => {
                let path = reference
                    .split('/')
                    .try_fold(identity.common_dir.clone(), |parent, name| {
                        parent.join(name)
                    })
                    .map_err(|_| GitPathError)?;
                match pins.get(1) {
                    Some(
                        PathPin::Absent { path: pinned }
                        | PathPin::FileSnapshot { path: pinned, .. },
                    ) if parse_root(path.family(), pinned).as_ref() == Some(&path) => (),
                    _ => {
                        return Err(GitError::Unavailable(
                            "unsupported Git HEAD reference location".into(),
                        ));
                    }
                }
                Some(reference)
            }
        };
        let index_transaction = Some(GitIndexTransaction {
            reviewed_index: None,
            git_dir: identity.git_dir.as_str().to_owned(),
            common_dir: identity.common_dir.as_str().to_owned(),
            symbolic_ref,
            selection: None,
        });
        Ok(GitWriteDispatch {
            pins,
            index_transaction,
            ..Default::default()
        })
    }

    async fn unstage_input(
        &self,
        mut paths: &[&str],
        unstage_paths: &UnstagePaths<'_>,
        head: Option<&str>,
        input: &mut Vec<u8>,
    ) -> Result<(), GitError> {
        let zero = format!("0 {}", "0".repeat(self.repo().empty_tree.len()));
        let mut restorations = Vec::new();
        while !paths.is_empty() {
            let (candidate, _) = next_batch(paths);
            // Combining a directory and a descendant in one ls-tree pathspec
            // can recursively list unrelated siblings or suppress a file record.
            let count = candidate
                .iter()
                .position(|path| {
                    path.match_indices('/')
                        .any(|(slash, _)| candidate.binary_search(&&path[..slash]).is_ok())
                })
                .unwrap_or(candidate.len());
            let (batch, remaining) = paths.split_at(count);
            paths = remaining;
            let mut entries = HashMap::new();
            if let Some(head) = head
                && batch.iter().any(|p| unstage_paths.can_have_head_file(p))
            {
                let mut args = vec!["ls-tree", "-z", head, "--"];
                args.extend(
                    batch
                        .iter()
                        .copied()
                        .filter(|p| unstage_paths.can_have_head_file(p)),
                );
                let mut expected: HashSet<&str> = args[4..].iter().copied().collect();
                let out = check(self.runner.read(&args, SMALL_OUTPUT * 2).await?, false)?;
                for record in nul_records(&out).ok_or(GitPathError)? {
                    let mut fields = record.splitn(2, |byte| *byte == b'\t');
                    let header = std::str::from_utf8(fields.next().ok_or(GitPathError)?)
                        .map_err(|_| GitPathError)?;
                    let path = std::str::from_utf8(fields.next().ok_or(GitPathError)?)
                        .map_err(|_| GitPathError)?;
                    let [mode, kind, oid] = header.split(' ').collect::<Vec<_>>()[..] else {
                        return Err(GitPathError.into());
                    };
                    if !valid_oid(oid, zero.len() - 2) || !expected.remove(path) {
                        return Err(GitPathError.into());
                    }
                    if (mode, kind) == ("040000", "tree")
                        && unstage_paths.destinations.contains(path)
                    {
                        // The rename created an exact file at a HEAD directory.
                        // Removing this index entry must not restore its children.
                        continue;
                    }
                    if !matches!(
                        (mode, kind),
                        ("100644" | "100755" | "120000", "blob") | ("160000", "commit")
                    ) {
                        return Err(GitPathError.into());
                    }
                    entries.insert(path.to_owned(), format!("{mode} {oid}"));
                }
            }
            for path in batch {
                let mode_oid = match entries.get(*path) {
                    Some(record) => record,
                    None if unstage_paths.head_files.contains(path) => {
                        return Err(GitPathError.into());
                    }
                    None => &zero,
                };
                let records = if mode_oid == &zero {
                    &mut *input
                } else {
                    &mut restorations
                };
                records.extend_from_slice(mode_oid.as_bytes());
                records.push(b'\t');
                records.extend_from_slice(path.as_bytes());
                records.push(0);
            }
        }
        input.extend(restorations);
        Ok(())
    }

    async fn verify_batch(
        &self,
        batch: &[&str],
        matches_status_file: impl Fn(&GitStatusEntry, &str) -> bool,
        missing_error: impl Fn(&str) -> GitError,
    ) -> Result<GitStatus, GitError> {
        let status = self.status_for(batch, true).await?;
        if status.truncated {
            return Err(GitPathError.into());
        }
        let mut args = vec![
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--directory",
            "--",
        ];
        args.extend(batch);
        let files = check(self.runner.read(&args, MAX_STATUS_BYTES).await?, false)?;
        if files.truncated || (!files.stdout.is_empty() && !files.stdout.ends_with(b"\0")) {
            return Err(GitPathError.into());
        }
        for path in batch {
            if !path.ends_with('/')
                && status
                    .entries
                    .iter()
                    .any(|entry| entry.exact_path && matches_status_file(entry, path))
                && !status.entries.iter().any(|entry| {
                    !entry.exact_path
                        && (entry.path == *path || entry.orig_path.as_deref() == Some(*path))
                })
            {
                continue;
            }
            verify_file(path, &status, &files.stdout, || missing_error(path))?;
        }
        Ok(status)
    }

    async fn verify_paths(
        &self,
        mut paths: &[&str],
        exact_status_files: bool,
        missing_is_command_failure: impl Fn(&str) -> bool,
    ) -> Result<(), GitError> {
        while !paths.is_empty() {
            let (batch, remaining) = next_batch(paths);
            paths = remaining;
            self.verify_batch(
                batch,
                |entry, path| exact_status_files && entry.path == path,
                |path| {
                    if missing_is_command_failure(path) {
                        GitError::CommandFailed {
                            code: None,
                            stderr: format!("Git path does not identify a file: {path}"),
                        }
                    } else {
                        GitPathError.into()
                    }
                },
            )
            .await?;
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one reviewed commit or amend, from its checks to its receipt"
    )]
    async fn commit(
        &self,
        message: &str,
        amend: bool,
        review: Option<&GitBranch>,
        expected_tree: Option<&str>,
        cancel: watch::Receiver<bool>,
    ) -> Result<CommitResult, GitError> {
        self.check_repo_write()?;
        let pending = self.project.cache().pending_commit.clone();
        if let Some(pending) = pending.filter(|p| p.repo == self.repo().identity) {
            let published = self.reconcile_commit(&pending).await?;
            self.check_active()?;
            self.project.cache().finish_commit(published);
            if published
                && pending.tree.is_none()
                && pending.matches(message, amend, review, expected_tree)
            {
                return self.confirm_receipt(pending).await;
            }
        }
        // For a reviewed submission the caller can lose even a successful IPC reply.
        // Its original HEAD and selected tree distinguish a retry from a fresh commit.
        let receipt = self
            .project
            .cache()
            .last_reviewed_commit
            .as_ref()
            .filter(|p| {
                p.repo == self.repo().identity && p.matches(message, amend, review, expected_tree)
            })
            .cloned();
        if let Some(receipt) = receipt {
            return self.confirm_receipt(receipt).await;
        }
        let (target, before_head) = self.head_state().await?;
        let status = if review.is_some() {
            self.index_selection_status().await?
        } else {
            self.status_for(&[], true).await?
        };
        if let Some(review) = review
            && (target != branch_target(review)? || before_head != review.oid)
        {
            return Err(changed_review());
        }
        let pins = self.review_pins(review, &status.branch).await?;
        check_staged_names(&status)?;
        self.check_commit_state(&status).await?;
        let parents = if amend {
            Some(self.amend_parents(before_head.as_deref(), &status).await?)
        } else {
            None
        };
        let staged = if status.entries.iter().any(|entry| entry.staged) {
            true
        } else if status.truncated {
            let diff = self
                .runner
                .read(
                    &[
                        "diff",
                        "--cached",
                        "--quiet",
                        "--no-ext-diff",
                        "--no-textconv",
                    ],
                    SMALL_OUTPUT,
                )
                .await?;
            check(diff, true)?.code == Some(1)
        } else {
            false
        };
        // An amend may change only the message.
        if !staged && !amend {
            return Err(GitError::NothingStaged);
        }
        if let Some(tree) = expected_tree
            && self.parse_oid(self.runner.read(&["write-tree"], SMALL_OUTPUT).await?)? != tree
        {
            return Err(changed_index());
        }
        let (cleaned, mut result) = self.clean_commit_message(message).await?;
        let sign = self.commit_signing().await?;
        self.check_message_hooks().await?;
        self.project.mark_stale();
        check_hook(
            &self
                .write_pinned(
                    &["hook", "run", "--ignore-missing", "pre-commit"],
                    None,
                    true,
                    cancel.clone(),
                    GitWriteDispatch {
                        pins,
                        ..Default::default()
                    },
                )
                .await?,
        )?;

        self.check_active()?;
        self.check_commit_state_fast().await?;
        if self.head_state().await? != (target.clone(), before_head.clone()) {
            return Err(GitError::Unavailable(
                "Git HEAD changed during commit".into(),
            ));
        }
        let tree = self.parse_oid(
            self.write(&["write-tree"], None, false, cancel.clone())
                .await?,
        )?;
        if expected_tree.is_some_and(|expected| expected != tree) {
            return Err(changed_index());
        }
        let expected_oid = match &parents {
            Some(parents) => {
                let head = before_head.as_deref().unwrap_or_default();
                self.amend_commit(head, parents, &tree, cleaned, sign, &cancel)
                    .await?
            }
            None => {
                self.create_commit(before_head.as_deref(), &tree, cleaned, sign, &cancel)
                    .await?
            }
        };
        if review.is_some() {
            // Hooks or another Git client can stage files after the status read.
            // Check the immutable tree that is about to be published.
            let previous = before_head.as_deref().unwrap_or(self.repo().empty_tree);
            let names = check(
                self.runner
                    .read(
                        &[
                            "diff-tree",
                            "-r",
                            "--no-renames",
                            "--name-only",
                            "--no-commit-id",
                            "-z",
                            previous,
                            &expected_oid,
                        ],
                        MAX_STATUS_BYTES,
                    )
                    .await?,
                false,
            )?;
            if names.truncated {
                return Err(GitError::Unavailable(
                    "The staged file list is too large to verify".into(),
                ));
            }
            if std::str::from_utf8(&names.stdout).is_err() {
                return Err(unrepresentable_staged_name());
            }
        }
        result.oid.clone_from(&expected_oid);
        result.branch = match &target {
            CommitTarget::Symbolic(reference) => Some(
                reference
                    .strip_prefix("refs/heads/")
                    .unwrap_or(reference)
                    .to_owned(),
            ),
            CommitTarget::Detached => None,
        };
        result.file_count = self.commit_file_count(&expected_oid).await;
        let attempt = UncertainCommit {
            review: review.cloned(),
            tree: expected_tree.map(str::to_owned),
            repo: self.repo().identity.clone(),
            target,
            amend,
            expected_oid,
            message: message.to_owned(),
            result,
        };
        self.publish_commit(attempt, before_head, cancel).await
    }

    async fn commit_file_count(&self, expected_oid: &str) -> Option<u32> {
        // Count the immutable commit produced after pre-commit, including an
        // initial commit. A bounded or unavailable summary cannot undo publication.
        self.runner
            .read(
                &[
                    "diff-tree",
                    "--root",
                    "--no-commit-id",
                    "-r",
                    "--name-only",
                    "-z",
                    "--find-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    expected_oid,
                    "--",
                ],
                1024 * 1024,
            )
            .await
            .ok()
            .and_then(|out| {
                if out.code != Some(0) || out.truncated || !out.stdout.ends_with(&[0]) {
                    return None;
                }
                u32::try_from(nul_records(&out)?.count()).ok()
            })
    }

    async fn clean_commit_message(
        &self,
        message: &str,
    ) -> Result<(Vec<u8>, CommitResult), GitError> {
        let unavailable =
            || GitError::Unavailable("Git commit cleanup policy could not be read".into());
        let mode = self
            .runner
            .read_policy(&["config", "--get", "commit.cleanup"], SMALL_OUTPUT)
            .await
            .map_err(|_| unavailable())?;
        if mode.truncated
            || !mode.stderr.is_empty()
            || !(mode.code == Some(0) || (mode.code == Some(1) && mode.stdout.is_empty()))
        {
            return Err(unavailable());
        }
        let lines =
            utf8_lines(&mode, self.repo().identity.toplevel.family()).map_err(|_| unavailable())?;
        let [mode] = lines.as_slice() else {
            return Err(unavailable());
        };
        let strip: &[&str] = match *mode {
            "verbatim" => &[],
            "strip" => &["stripspace", "--strip-comments"],
            "" | "default" | "whitespace" | "scissors" => &["stripspace"],
            _ => {
                return Err(GitError::Unavailable(
                    "unsupported Git commit.cleanup value".into(),
                ));
            }
        };
        let comment_override = self
            .commit_comment_override(message, !strip.is_empty())
            .await?;
        let input = message.as_bytes().to_vec();
        let cleaned = if strip.is_empty() {
            input
        } else {
            let mut request = self
                .runner
                .request(strip, MAX_COMMIT_MESSAGE_BYTES + 1, true, true)
                .with_stdin(input);
            if *mode == "strip"
                && let Some(config) = comment_override
            {
                request.argv.splice(1..1, ["-c".into(), config]);
            }
            let out = self.runner.read_request(request).await?;
            if out.truncated {
                return Err(GitError::InvalidCommitMessage);
            }
            check(out, false)?.stdout
        };
        let text = std::str::from_utf8(&cleaned).map_err(|_| GitError::InvalidCommitMessage)?;
        if text.trim().is_empty() {
            return Err(GitError::EmptyCommitMessage);
        }
        let result = commit_result(text);
        Ok((cleaned, result))
    }

    async fn commit_comment_override(
        &self,
        message: &str,
        normalize: bool,
    ) -> Result<Option<String>, GitError> {
        let version = self.runner.commit_release().await?;
        let unavailable =
            || GitError::Unavailable("Git commit comment policy could not be read".into());
        let has_comment_string = version >= (2, 45, 0);
        let keys = if has_comment_string {
            r"^(core\.commentchar|core\.commentstring)$"
        } else {
            r"^core\.commentchar$"
        };
        let policy = self
            .runner
            .read_policy(&["config", "--null", "--get-regexp", keys], SMALL_OUTPUT)
            .await
            .map_err(|_| unavailable())?;
        if policy.truncated || !policy.stderr.is_empty() {
            return Err(unavailable());
        }
        if policy.code == Some(1) && policy.stdout.is_empty() {
            return Ok(None);
        }
        let Some(entries) = policy
            .stdout
            .strip_suffix(b"\0")
            .filter(|_| policy.code == Some(0))
        else {
            return Err(unavailable());
        };
        // Git reads the aliases in config order. Git 2.51 still uses the last
        // literal prefix to locate trailing comments when auto is enabled.
        let mut auto = false;
        let mut prefix = &b"#"[..];
        for entry in entries.split(|&byte| byte == 0) {
            let mut entry = entry.splitn(2, |&byte| byte == b'\n');
            let key = entry.next().ok_or_else(unavailable)?;
            let setting = entry.next().ok_or_else(unavailable)?;
            if key != b"core.commentchar" && !(has_comment_string && key == b"core.commentstring") {
                return Err(unavailable());
            }
            auto = setting.eq_ignore_ascii_case(b"auto");
            if !auto {
                if setting.is_empty()
                    || (has_comment_string && setting.contains(&b'\n'))
                    || (!has_comment_string && setting.len() != 1)
                {
                    return Err(unavailable());
                }
                prefix = setting;
            }
        }
        if !auto {
            return Ok(None);
        }
        if version.0 != 2 {
            return Err(GitError::Unavailable(
                "Git commit comment auto-selection is unsupported on this version".into(),
            ));
        }
        // Git runs stripspace before selecting a character except in verbatim mode.
        let normalized;
        let bytes = if normalize {
            let request = self
                .runner
                .request(&["stripspace"], MAX_COMMIT_MESSAGE_BYTES + 1, true, false)
                .with_stdin(message.as_bytes().to_vec());
            let out = self.runner.read_request(request).await?;
            if out.truncated {
                return Err(GitError::InvalidCommitMessage);
            }
            normalized = check(out, false)?.stdout;
            normalized.as_slice()
        } else {
            message.as_bytes()
        };
        let cutoff = if version < (2, 51, 0) {
            bytes.len()
        } else {
            if version >= (2, 52, 0) {
                prefix = b"#";
            }
            // Git tests the first byte even when the scissors cutoff is zero.
            commit_comment_cutoff(bytes, prefix).max(1).min(bytes.len())
        };
        let candidates = &bytes[..cutoff];
        let marker = b"#;@!$%^&|:"
            .iter()
            .copied()
            .find(|&candidate| {
                !candidates
                    .split(|&byte| matches!(byte, b'\n' | b'\r'))
                    .any(|line| line.first() == Some(&candidate))
            })
            .ok_or_else(|| {
                GitError::Unavailable(
                    "Git could not select an unused commit comment character".into(),
                )
            })?;
        Ok(Some(format!("core.commentChar={}", char::from(marker))))
    }

    async fn commit_signing(&self) -> Result<bool, GitError> {
        let signing = check(
            self.runner
                .read_policy(
                    &["config", "--type=bool", "--get", "commit.gpgSign"],
                    SMALL_OUTPUT,
                )
                .await?,
            true,
        )?;
        match (signing.code, signing.stdout.trim_ascii(), signing.truncated) {
            (Some(0), b"true", false) => Ok(true),
            (Some(0), b"false", false) | (Some(1), b"", false) if signing.stderr.is_empty() => {
                Ok(false)
            }
            _ => Err(GitError::Unavailable(
                "Git signing policy could not be determined".into(),
            )),
        }
    }

    async fn check_message_hooks(&self) -> Result<(), GitError> {
        let mut unsupported = false;
        for name in ["prepare-commit-msg", "commit-msg"] {
            let request =
                self.runner
                    .request(&["hook", "list", "-z", name], SMALL_OUTPUT, true, true);
            let out = self.runner.read_request(request).await?;
            if is_not_a_repository(out.code, &out.stderr) {
                return Err(GitError::NotARepository);
            }
            if out.code == Some(129) {
                unsupported = true;
                break;
            }
            if out.code != Some(1) || !out.stdout.is_empty() || out.truncated {
                return Err(GitError::Unavailable(format!(
                    "Git {name} hooks require a terminal commit"
                )));
            }
        }
        if !unsupported {
            return Ok(());
        }
        let family = self.repo().identity.toplevel.family();
        let request = self.runner.request(
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "hooks/prepare-commit-msg",
                "--git-path",
                "hooks/commit-msg",
            ],
            SMALL_OUTPUT,
            true,
            true,
        );
        let paths = check(self.runner.read_request(request).await?, false)?;
        let lines = utf8_lines(&paths, family)?;
        let [prepare, commit_msg] = lines.as_slice() else {
            return Err(GitError::Parse("invalid Git hook location".into()));
        };
        for (name, path) in [
            ("prepare-commit-msg", *prepare),
            ("commit-msg", *commit_msg),
        ] {
            let path = parse_root(family, path)
                .ok_or_else(|| GitError::Parse("invalid Git hook location".into()))?;
            if !self.runner.exec.path_absent(path.as_str()).await? {
                return Err(GitError::Unavailable(format!(
                    "Git {name} hooks require a terminal commit"
                )));
            }
        }
        Ok(())
    }

    async fn create_commit(
        &self,
        before_head: Option<&str>,
        tree: &str,
        message: Vec<u8>,
        sign: bool,
        cancel: &watch::Receiver<bool>,
    ) -> Result<String, GitError> {
        if before_head.is_none() && tree == self.repo().empty_tree {
            return Err(GitError::NothingStaged);
        }
        if let Some(head) = before_head {
            let treeish = format!("{head}^{{tree}}");
            let parent_tree = self.parse_oid(
                self.runner
                    .read(&["rev-parse", "--verify", &treeish], SMALL_OUTPUT)
                    .await?,
            )?;
            if tree == parent_tree {
                return Err(GitError::NothingStaged);
            }
        }
        let mut args = vec!["commit-tree"];
        if let Some(head) = before_head {
            args.extend(["-p", head]);
        }
        args.push(if sign { "-S" } else { "--no-gpg-sign" });
        args.push(tree);
        self.parse_oid(
            self.write(&args, Some(message), false, cancel.clone())
                .await?,
        )
    }

    /// Writes the index as a commit on `parents`, the parents of the commit it replaces.
    async fn amend_commit(
        &self,
        head: &str,
        parents: &[String],
        tree: &str,
        message: Vec<u8>,
        sign: bool,
        cancel: &watch::Receiver<bool>,
    ) -> Result<String, GitError> {
        // As `git commit --amend`, the commit keeps the author of the one it replaces.
        let author = self.commit_author(head).await?;
        let mut args = vec!["commit-tree"];
        for parent in parents {
            args.extend(["-p", parent.as_str()]);
        }
        args.push(if sign { "-S" } else { "--no-gpg-sign" });
        args.push(tree);
        self.parse_oid(
            self.write_pinned(
                &args,
                Some(message),
                false,
                cancel.clone(),
                GitWriteDispatch {
                    env: author,
                    ..Default::default()
                },
            )
            .await?,
        )
    }

    /// The paths among `paths` that Git ignores, in its order. `check-ignore`
    /// exits 1 when none is ignored, which is an answer, not a failure.
    async fn ignored(&self, paths: &[String]) -> Result<Vec<String>, GitError> {
        let mut args = vec!["check-ignore", "-z", "--"];
        args.extend(paths.iter().map(String::as_str));
        let out = check(self.runner.read(&args, MAX_STATUS_BYTES).await?, true)?;
        Ok(parse_ignored(&out.stdout))
    }

    async fn tree_changes(
        &self,
        tree: &str,
        parent: Option<&str>,
    ) -> Result<Vec<GitStatusEntry>, GitError> {
        let empty = self.repo().empty_tree;
        if !valid_oid(tree, empty.len()) || parent.is_some_and(|oid| !valid_oid(oid, empty.len())) {
            return Err(GitError::InvalidSelection);
        }
        // The tree was built on the reviewed HEAD; a newer parent would
        // count another commit's changes as this one's.
        if self.head().await?.as_deref() != parent {
            return Err(GitError::Unavailable(
                "The branch moved. Refresh and draft again.".into(),
            ));
        }
        let out = check(
            self.runner
                .read(
                    &[
                        "diff-tree",
                        "-r",
                        "-z",
                        "--name-status",
                        "--find-renames",
                        "--no-ext-diff",
                        "--no-textconv",
                        parent.unwrap_or(empty),
                        tree,
                        "--",
                    ],
                    MAX_STATUS_BYTES,
                )
                .await?,
            false,
        )?;
        if out.truncated {
            return Err(GitError::Unavailable(
                "The proposed commit changes too many files to list".into(),
            ));
        }
        Ok(parse_tree_changes(&out.stdout, false)?)
    }

    /// HEAD's full message, without its final newline; `None` before the first commit.
    async fn head_message(&self) -> Result<Option<String>, GitError> {
        let Some(head) = self.head().await? else {
            return Ok(None);
        };
        let out = check(
            self.runner
                .read(
                    &[
                        "log",
                        "-1",
                        "--no-show-signature",
                        "--format=%B",
                        &head,
                        "--",
                    ],
                    MAX_COMMIT_MESSAGE_BYTES + 2,
                )
                .await?,
            false,
        )?;
        if out.truncated {
            return Err(GitError::InvalidCommitMessage);
        }
        let text = String::from_utf8(out.stdout)
            .map_err(|_| GitError::Parse("the last commit message is not UTF-8".into()))?;
        // `%B` ends the message with a newline of its own.
        Ok(Some(text.trim_end_matches('\n').to_owned()))
    }

    /// The author of commit `head`, as `GIT_AUTHOR_*` variables.
    async fn commit_author(&self, head: &str) -> Result<Vec<(String, String)>, GitError> {
        let invalid = || GitError::Parse("invalid Git commit author".into());
        let out = check(
            self.runner
                .read(
                    &[
                        "log",
                        "-1",
                        "--no-mailmap",
                        "--date=raw",
                        "--no-show-signature",
                        "--format=%an%x00%ae%x00%ad",
                        head,
                        "--",
                    ],
                    SMALL_OUTPUT,
                )
                .await?,
            false,
        )?;
        let text = std::str::from_utf8(&out.stdout).map_err(|_| invalid())?;
        let line = text.strip_suffix('\n').unwrap_or(text);
        let [name, email, date] = line.split('\0').collect::<Vec<_>>()[..] else {
            return Err(invalid());
        };
        if out.truncated || [name, email, date].iter().any(|field| field.contains('\n')) {
            return Err(invalid());
        }
        Ok(vec![
            ("GIT_AUTHOR_NAME".into(), name.into()),
            ("GIT_AUTHOR_EMAIL".into(), email.into()),
            ("GIT_AUTHOR_DATE".into(), date.into()),
        ])
    }

    /// The parents an amend of `head` commits on: HEAD's own, when HEAD is not
    /// yet on the branch's upstream.
    async fn amend_parents(
        &self,
        head: Option<&str>,
        status: &GitStatus,
    ) -> Result<Vec<String>, GitError> {
        let Some(head) = head else {
            return Err(GitError::Unavailable(
                "there is no commit to amend yet".into(),
            ));
        };
        if status.branch.upstream.is_some() && status.branch.ahead == 0 {
            return Err(GitError::Unavailable(
                "the last commit is already pushed; amending it needs a force push from a terminal"
                    .into(),
            ));
        }
        self.commit_parents(head).await
    }

    /// The parents of commit `head`, in order; none for a root commit.
    async fn commit_parents(&self, head: &str) -> Result<Vec<String>, GitError> {
        let out = check(
            self.runner
                .read(&["rev-list", "--parents", "-n", "1", head], SMALL_OUTPUT)
                .await?,
            false,
        )?;
        let length = self.repo().empty_tree.len();
        let lines = utf8_lines(&out, self.repo().identity.toplevel.family())?;
        let [line] = lines.as_slice() else {
            return Err(GitError::Parse("invalid Git commit parents".into()));
        };
        let mut oids = line.split(' ');
        if out.truncated || oids.next() != Some(head) {
            return Err(GitError::Parse("invalid Git commit parents".into()));
        }
        oids.map(|oid| {
            if valid_oid(oid, length) {
                Ok(oid.to_owned())
            } else {
                Err(GitError::Parse("invalid Git commit parents".into()))
            }
        })
        .collect()
    }

    /// Pushes the branch's commits to its configured upstream branch, never
    /// forced; Git's own pre-push hook runs as it would in a terminal.
    async fn push(
        &self,
        review: Option<&GitBranch>,
        cancel: watch::Receiver<bool>,
    ) -> Result<PushResult, GitError> {
        self.check_repo_write()?;
        self.check_commit_state_fast().await?;
        let status = self.status_for(&[], false).await?;
        let branch = status.branch;
        let pins = self.review_pins(review, &branch).await?;
        let name = match branch.name {
            Some(name) if !branch.detached => name,
            _ => {
                return Err(GitError::Unavailable(
                    "a detached HEAD has no branch to push; push from a terminal".into(),
                ));
            }
        };
        let Some(upstream) = branch.upstream else {
            return Err(GitError::Unavailable(format!(
                "{name} has no upstream branch; push it once from a terminal with git push -u"
            )));
        };
        if branch.behind > 0 {
            return Err(GitError::Unavailable(format!(
                "{name} is behind {upstream}; pull in a terminal first"
            )));
        }
        if branch.ahead == 0 {
            return Err(GitError::NothingToPush);
        }
        let Some(oid) = branch
            .oid
            .filter(|oid| valid_oid(oid, self.repo().empty_tree.len()))
        else {
            return Err(GitError::Parse("invalid Git HEAD".into()));
        };
        let (remote, merge) = self.push_destination(&name, &upstream).await?;
        // The commit status read, so a commit made since is not pushed unseen.
        let refspec = format!("{oid}:{merge}");
        self.project.mark_stale();
        let out = self
            .write_pinned(
                &["push", "--porcelain", "--", &remote, &refspec],
                None,
                true,
                cancel,
                GitWriteDispatch {
                    pins,
                    timeout: Some(Duration::from_millis(PUSH_TIMEOUT_MS)),
                    ..Default::default()
                },
            )
            .await?;
        check_write(&out)?;
        Ok(PushResult {
            branch: name,
            upstream,
            commits: branch.ahead,
        })
    }

    /// Where `git push` would send `branch`: its remote and the branch there.
    /// Only a destination that is the branch's own upstream qualifies, as
    /// `push.default`, `remote.pushDefault` and `branch.<name>.pushRemote`
    /// resolve it; anything else is left to a terminal. The names are the
    /// upstream's: `%(push:remoteref)` is empty without a push refspec.
    async fn push_destination(
        &self,
        branch: &str,
        expected_upstream: &str,
    ) -> Result<(String, String), GitError> {
        let elsewhere = || {
            GitError::Unavailable(format!(
                "{branch} pushes somewhere other than its upstream; push from a terminal"
            ))
        };
        let unavailable = || GitError::Unavailable("Git push destination could not be read".into());
        let reference = format!("refs/heads/{branch}");
        let out = self
            .runner
            .read_policy(
                &[
                    "for-each-ref",
                    "--format=%(upstream:short)%00%(upstream)%00%(push)%00%(upstream:remotename)%00%(upstream:remoteref)",
                    "--",
                    &reference,
                ],
                SMALL_OUTPUT,
            )
            .await
            .map_err(|_| unavailable())?;
        let out = check(out, false).map_err(|_| unavailable())?;
        let text = std::str::from_utf8(&out.stdout).map_err(|_| unavailable())?;
        let Some(line) = text.strip_suffix('\n').filter(|line| !line.contains('\n')) else {
            return Err(unavailable());
        };
        let [short, upstream, push, remote, target] = line.split('\0').collect::<Vec<_>>()[..]
        else {
            return Err(unavailable());
        };
        if short != expected_upstream {
            return Err(changed_review());
        }
        if out.truncated || push.is_empty() || push != upstream {
            return Err(elsewhere());
        }
        // A remote name never reads as an option; "." is the repository itself.
        if remote.is_empty()
            || remote == "."
            || remote.starts_with('-')
            || remote.chars().any(|c| c.is_whitespace() || c.is_control())
            || target
                .strip_prefix("refs/heads/")
                .is_none_or(|name| name.is_empty() || name.chars().any(char::is_control))
        {
            return Err(elsewhere());
        }
        Ok((remote.to_owned(), target.to_owned()))
    }

    /// Returns `paths` to HEAD in the index and the working tree. Only files
    /// HEAD holds and that are modified or deleted qualify; nothing else is touched.
    async fn rollback(
        &self,
        paths: &[String],
        review: Option<&GitBranch>,
        cancel: watch::Receiver<bool>,
    ) -> Result<(), GitError> {
        self.check_repo_write()?;
        let version = self.runner.read(&["--version"], 256).await?;
        if git_release(&version).is_none_or(|release| release < (2, 26, 0)) {
            return Err(GitError::Unavailable(
                "rolling back needs Git 2.26 or later on the host".into(),
            ));
        }
        self.check_commit_state_fast().await?;
        let status = self.index_selection_status().await?;
        check_review(review, &status.branch)?;
        let selected: HashSet<&str> = paths.iter().map(String::as_str).collect();
        let mut found = HashSet::new();
        for entry in &status.entries {
            let source = entry.orig_path.as_deref();
            if !selected.contains(entry.path.as_str())
                && !source.is_some_and(|s| selected.contains(s))
            {
                continue;
            }
            match entry.state {
                GitFileState::Modified | GitFileState::Deleted if entry.exact_path => {
                    found.insert(entry.path.as_str());
                }
                GitFileState::Untracked => {
                    return Err(GitError::Unavailable(format!(
                        "{} is not in Git yet, so it has no version to roll back to",
                        entry.path
                    )));
                }
                GitFileState::Added => {
                    return Err(GitError::Unavailable(format!(
                        "{} is new in this commit, so it has no version to roll back to; unstage it instead",
                        entry.path
                    )));
                }
                GitFileState::Conflicted => {
                    return Err(GitError::OperationInProgress("conflict resolution"));
                }
                GitFileState::Renamed => {
                    return Err(GitError::Unavailable(format!(
                        "{} was renamed; roll it back from a terminal",
                        entry.path
                    )));
                }
                GitFileState::Modified | GitFileState::Deleted => {
                    return Err(GitPathError.into());
                }
            }
        }
        if found.len() != selected.len() {
            return Err(GitError::Unavailable(
                "a selected file has no change to roll back; refresh and retry".into(),
            ));
        }
        self.check_deleted_paths(&status, &selected).await?;
        // The files return to the commit the status read, never a HEAD moved since.
        let (target, head) = self.head_state().await?;
        let Some(head) = head.filter(|head| status.branch.oid.as_deref() == Some(head.as_str()))
        else {
            return Err(GitError::Unavailable(
                "Git HEAD changed while preparing to roll back; refresh and retry".into(),
            ));
        };
        if review.is_some() && target != branch_target(&status.branch)? {
            return Err(changed_review());
        }
        let pins = self.head_pins(&target, Some(&head)).await?;
        let source = format!("--source={head}");
        let mut input = Vec::new();
        for path in paths {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
        self.project.mark_stale();
        let out = self
            .write_pinned(
                &[
                    "restore",
                    &source,
                    "--staged",
                    "--worktree",
                    "--pathspec-from-file=-",
                    "--pathspec-file-nul",
                ],
                Some(input),
                false,
                cancel,
                GitWriteDispatch {
                    pins,
                    ..Default::default()
                },
            )
            .await?;
        check_write(&out)
    }

    /// A deleted file comes back only where nothing stands in its way: Git
    /// would replace whatever is at its path, or a file where a folder of its
    /// path belongs, and so lose data nobody selected.
    async fn check_deleted_paths(
        &self,
        status: &GitStatus,
        selected: &HashSet<&str>,
    ) -> Result<(), GitError> {
        let deleted: Vec<&str> = status
            .entries
            .iter()
            .filter(|entry| {
                entry.state == GitFileState::Deleted && selected.contains(entry.path.as_str())
            })
            .map(|entry| entry.path.as_str())
            .collect();
        if deleted.len() > MAX_ROLLBACK_DELETED {
            return Err(GitError::Unavailable(format!(
                "roll back more than {MAX_ROLLBACK_DELETED} deleted files from a terminal"
            )));
        }
        let toplevel = &self.repo().identity.toplevel;
        let mut folders = HashSet::new();
        for path in deleted {
            let in_the_way = || {
                GitError::Unavailable(format!(
                    "something else is now at {path}; roll it back from a terminal"
                ))
            };
            if !self
                .runner
                .exec
                .path_absent(repo_file(toplevel, path)?.as_str())
                .await?
            {
                return Err(in_the_way());
            }
            let mut end = 0;
            while let Some(slash) = path[end..].find('/') {
                end += slash;
                let folder = &path[..end];
                end += 1;
                if !folders.insert(folder) {
                    continue;
                }
                // A link where the folder belongs shows as an untracked file.
                if status
                    .entries
                    .iter()
                    .any(|entry| entry.state == GitFileState::Untracked && entry.path == folder)
                {
                    return Err(in_the_way());
                }
                let full = repo_file(toplevel, folder)?;
                let exec = &self.runner.exec;
                if !exec.path_absent(full.as_str()).await?
                    && !matches!(exec.dir_identity(full.as_str()).await, Ok(Some(_)))
                {
                    return Err(in_the_way());
                }
            }
        }
        Ok(())
    }

    async fn publish_commit(
        &self,
        attempt: UncertainCommit,
        before_head: Option<String>,
        cancel: watch::Receiver<bool>,
    ) -> Result<CommitResult, GitError> {
        self.check_commit_state_fast().await?;
        if self.head_state().await? != (attempt.target.clone(), before_head.clone()) {
            return Err(GitError::Unavailable(
                "Git HEAD changed during commit".into(),
            ));
        }
        let pins = self
            .publication_pins(&attempt.target, before_head.as_deref())
            .await?;
        let prefix = reflog_prefix(attempt.amend, before_head.is_none());
        let reflog = format!("{prefix}: {}", attempt.result.summary);
        let old_value = before_head.unwrap_or_else(|| "0".repeat(attempt.expected_oid.len()));
        {
            let mut cache = self.project.cache();
            if cache.retired {
                return Err(GitError::Unavailable("project scope changed".into()));
            }
            cache.pending_commit = Some(attempt.clone());
        }
        let mut args = vec!["update-ref"];
        let reference = match &attempt.target {
            CommitTarget::Symbolic(reference) => reference,
            CommitTarget::Detached => {
                args.push("--no-deref");
                "HEAD"
            }
        };
        args.extend([
            "--create-reflog",
            "-m",
            &reflog,
            reference,
            &attempt.expected_oid,
            &old_value,
        ]);
        let outcome = self
            .write_pinned(
                &args,
                None,
                true,
                cancel.clone(),
                GitWriteDispatch {
                    pins,
                    ..Default::default()
                },
            )
            .await;

        let result = match outcome {
            Ok(ref out) if out.post_pin_error.is_some() => {
                if matches!(out.post_pin_error, Some(ExecError::ScopeChanged(_))) {
                    self.project.invalidate_repository();
                }
                if matches!(self.reconcile_commit(&attempt).await, Ok(true)) {
                    Ok(attempt.result)
                } else {
                    let detail = if out.code == Some(0) {
                        "Git commit exited cleanly, but post-commit repository verification failed"
                    } else {
                        "Git commit outcome could not be verified"
                    };
                    return Err(GitError::Unavailable(format!(
                        "{detail}; retry will reconcile before creating a new commit"
                    )));
                }
            }
            Ok(ref out) if out.code == Some(0) => Ok(attempt.result),
            Err(error @ (ExecError::Unreachable(_) | ExecError::Unresolved(_))) => {
                return Err(error.into());
            }
            Ok(ref out) if out.code.is_some() => check_write(out).map(|()| attempt.result),
            Err(error @ (ExecError::Spawn(_) | ExecError::ScopeChanged(_))) => Err(error.into()),
            uncertain => {
                if self.reconcile_commit(&attempt).await? {
                    Ok(attempt.result)
                } else {
                    uncertain
                        .map_err(GitError::from)
                        .and_then(|out| check_write(&out))
                        .map(|()| attempt.result)
                }
            }
        };
        self.project.cache().finish_commit(result.is_ok());
        if result.is_ok() {
            let _ = self
                .write(
                    &["hook", "run", "--ignore-missing", "post-commit"],
                    None,
                    true,
                    cancel,
                )
                .await;
        }
        result
    }

    async fn publication_pins(
        &self,
        target: &CommitTarget,
        before: Option<&str>,
    ) -> Result<Vec<PathPin>, GitError> {
        let args = [
            "rev-parse",
            "--path-format=absolute",
            "--git-path",
            "MERGE_HEAD",
            "--git-path",
            "CHERRY_PICK_HEAD",
            "--git-path",
            "REVERT_HEAD",
            "--git-path",
            "REBASE_HEAD",
            "--git-path",
            "rebase-merge",
            "--git-path",
            "rebase-apply",
            "--git-path",
            "BISECT_LOG",
        ];
        let out = check(self.runner.read(&args, SMALL_OUTPUT).await?, false)?;
        let family = self.repo().identity.toplevel.family();
        let paths = utf8_lines(&out, family)?;
        if paths.len() != 7 {
            return Err(GitError::Parse("incomplete Git operation paths".into()));
        }
        let paths = paths.into_iter().map(|line| {
            parse_root(family, line)
                .ok_or_else(|| GitError::Parse("invalid Git operation path".into()))
        });
        let mut pins = self.head_pins(target, before).await?;
        for path in paths {
            pins.push(PathPin::Absent {
                path: path?.as_str().to_owned(),
            });
        }
        Ok(pins)
    }

    async fn review_pins(
        &self,
        review: Option<&GitBranch>,
        actual: &GitBranch,
    ) -> Result<Vec<PathPin>, GitError> {
        check_review(review, actual)?;
        if review.is_none() {
            return Ok(Vec::new());
        }
        self.head_pins(&branch_target(actual)?, actual.oid.as_deref())
            .await
    }

    async fn head_pins(
        &self,
        target: &CommitTarget,
        before: Option<&str>,
    ) -> Result<Vec<PathPin>, GitError> {
        let changed = || {
            GitError::Unavailable("Git HEAD changed or its reference storage is unsupported".into())
        };
        let mut args = vec!["rev-parse", "--path-format=absolute", "--git-path", "HEAD"];
        if let CommitTarget::Symbolic(reference) = target {
            args.extend(["--git-path", reference, "--git-path", "packed-refs"]);
        }
        let out = check(self.runner.read(&args, SMALL_OUTPUT).await?, false)?;
        let family = self.repo().identity.toplevel.family();
        let lines = utf8_lines(&out, family)?;
        if lines.len()
            != if matches!(target, CommitTarget::Symbolic(_)) {
                3
            } else {
                1
            }
        {
            return Err(changed());
        }
        let parse = |line| {
            parse_root(family, line)
                .map(|path| path.as_str().to_owned())
                .ok_or_else(changed)
        };
        let path = parse(lines[0])?;
        let file = self
            .runner
            .exec
            .inspect_file(&path)
            .await?
            .ok_or_else(changed)?;
        let expected = match target {
            CommitTarget::Symbolic(reference) => format!("ref: {reference}"),
            CommitTarget::Detached => before.ok_or_else(changed)?.to_owned(),
        };
        if file.bytes.trim_ascii_end() != expected.as_bytes() {
            return Err(changed());
        }
        let mut pins = vec![file_snapshot(path, &file)];
        if let CommitTarget::Symbolic(reference) = target {
            let loose = parse(lines[1])?;
            if let Some(file) = self.runner.exec.inspect_file(&loose).await? {
                if Some(file.bytes.trim_ascii()) != before.map(str::as_bytes) {
                    return Err(changed());
                }
                pins.push(file_snapshot(loose, &file));
                return Ok(pins);
            }
            pins.push(PathPin::Absent { path: loose });
            let packed = parse(lines[2])?;
            let file = self.runner.exec.inspect_file(&packed).await.map_err(|_| {
                GitError::Unavailable("Git packed-refs could not be safely inspected".into())
            })?;
            if let Some(file) = file {
                let mut entries = file.bytes.split(|byte| *byte == b'\n').filter_map(|line| {
                    let mut fields = line.trim_ascii_end().splitn(2, |byte| *byte == b' ');
                    let (oid, name) = (fields.next()?, fields.next()?);
                    (name == reference.as_bytes()).then_some(oid)
                });
                if entries.next() != before.map(str::as_bytes) || entries.next().is_some() {
                    return Err(changed());
                }
                pins.push(file_snapshot(packed, &file));
            } else if before.is_some() {
                return Err(changed());
            } else {
                pins.push(PathPin::Absent { path: packed });
            }
        }
        Ok(pins)
    }

    async fn head_state(&self) -> Result<(CommitTarget, Option<String>), GitError> {
        let out = self
            .runner
            .read(&["symbolic-ref", "-q", "HEAD"], SMALL_OUTPUT)
            .await?;
        let target = if out.code == Some(1) && !out.truncated {
            CommitTarget::Detached
        } else {
            let out = check(out, false)?;
            let lines = utf8_lines(&out, self.repo().identity.toplevel.family())?;
            match lines.as_slice() {
                [reference] if reference.starts_with("refs/") && reference.len() > 5 => {
                    CommitTarget::Symbolic((*reference).to_owned())
                }
                _ => return Err(GitError::Parse("invalid Git HEAD reference".into())),
            }
        };
        Ok((target, self.head().await?))
    }

    async fn head(&self) -> Result<Option<String>, GitError> {
        self.ref_oid("HEAD").await
    }

    async fn ref_oid(&self, reference: &str) -> Result<Option<String>, GitError> {
        let out = self
            .runner
            .read(
                &["rev-parse", "--verify", "-q", "--end-of-options", reference],
                SMALL_OUTPUT,
            )
            .await?;
        if out.code == Some(1) && !out.truncated {
            return Ok(None);
        }
        self.parse_oid(out).map(Some)
    }

    fn parse_oid(&self, mut out: ExecOutput) -> Result<String, GitError> {
        if let Some(error) = out.post_pin_error.take() {
            return Err(error.into());
        }
        let out = check(out, false)?;
        let oid = std::str::from_utf8(&out.stdout).unwrap_or_default().trim();
        if out.truncated || !valid_oid(oid, self.repo().empty_tree.len()) {
            return Err(GitError::Parse("invalid Git object identifier".into()));
        }
        Ok(oid.to_owned())
    }

    async fn confirm_receipt(&self, attempt: UncertainCommit) -> Result<CommitResult, GitError> {
        if let Some(mut after) = attempt.review {
            after.oid = Some(attempt.expected_oid);
            let status = self.status_for(&[], false).await?;
            if let Err(error) = check_review(Some(&after), &status.branch) {
                self.project.cache().last_reviewed_commit = None;
                return Err(error);
            }
        }
        Ok(attempt.result)
    }

    async fn reconcile_commit(&self, attempt: &UncertainCommit) -> Result<bool, GitError> {
        let tip = match &attempt.target {
            CommitTarget::Symbolic(reference) => self.ref_oid(reference).await?,
            CommitTarget::Detached => {
                let (target, oid) = self.head_state().await?;
                if target != CommitTarget::Detached {
                    return Ok(false);
                }
                oid
            }
        };
        let Some(head) = tip else { return Ok(false) };
        let out = self
            .runner
            .read(
                &["merge-base", "--is-ancestor", &attempt.expected_oid, &head],
                SMALL_OUTPUT,
            )
            .await?;
        if out.code == Some(128) && !is_not_a_repository(out.code, &out.stderr) {
            let object = format!("{}^{{commit}}", attempt.expected_oid);
            let exists = self
                .runner
                .read(&["rev-parse", "--verify", "-q", &object], SMALL_OUTPUT)
                .await?;
            if exists.code == Some(1) && !exists.truncated {
                return Ok(false);
            }
        }
        Ok(check(out, true)?.code == Some(0))
    }

    async fn check_commit_state(&self, status: &GitStatus) -> Result<(), GitError> {
        if status
            .entries
            .iter()
            .any(|entry| entry.state == GitFileState::Conflicted)
            || (status.truncated
                && !check(
                    self.runner
                        .read(&["ls-files", "--unmerged"], SMALL_OUTPUT)
                        .await?,
                    false,
                )?
                .stdout
                .is_empty())
        {
            return Err(GitError::OperationInProgress("conflict resolution"));
        }
        self.check_commit_state_fast().await
    }

    async fn check_commit_state_fast(&self) -> Result<(), GitError> {
        let refs = [
            ("MERGE_HEAD", "merge"),
            ("CHERRY_PICK_HEAD", "cherry-pick"),
            ("REVERT_HEAD", "revert"),
            ("REBASE_HEAD", "rebase"),
        ];
        let out = check(
            self.runner
                .read_input(
                    &["cat-file", "--batch-check=%(objecttype)"],
                    SMALL_OUTPUT,
                    b"MERGE_HEAD\nCHERRY_PICK_HEAD\nREVERT_HEAD\nREBASE_HEAD\n".to_vec(),
                )
                .await?,
            false,
        )?;
        let lines = utf8_lines(&out, self.repo().identity.toplevel.family())?;
        if lines.len() != refs.len() {
            return Err(GitError::Parse("incomplete Git operation check".into()));
        }
        for ((reference, operation), line) in refs.into_iter().zip(lines) {
            if line.strip_suffix(" missing") != Some(reference) {
                return Err(GitError::OperationInProgress(operation));
            }
        }
        let out = check(
            self.runner
                .read(
                    &[
                        "status",
                        "--long",
                        "--no-ahead-behind",
                        "--untracked-files=no",
                        "--ignore-submodules=all",
                    ],
                    SMALL_OUTPUT,
                )
                .await?,
            false,
        )?;
        // Git prints operation notices before the lists of changed paths.
        // A large index can truncate the lists without truncating the notice.
        let text = String::from_utf8_lossy(&out.stdout);
        for line in text.lines() {
            if matches!(
                line,
                "Changes to be committed:" | "Changes not staged for commit:"
            ) {
                return Ok(());
            }
            let op = if line.starts_with("You are currently ") && line.contains("rebasing")
                || line.starts_with("interactive rebase in progress")
                || line.starts_with("rebase in progress")
            {
                "rebase"
            } else if line.starts_with("You are in the middle of an am session") {
                "am"
            } else if line.starts_with("You are currently bisecting") {
                "bisect"
            } else if line.starts_with("All conflicts fixed but you are still merging")
                || line.starts_with("You are still merging")
            {
                "merge"
            } else if line.starts_with("You are currently cherry-picking") {
                "cherry-pick"
            } else if line.starts_with("You are currently reverting") {
                "revert"
            } else if line == "Unmerged paths:" || line.starts_with("You have unmerged paths") {
                "conflict resolution"
            } else {
                continue;
            };
            return Err(GitError::OperationInProgress(op));
        }
        if out.truncated {
            return Err(GitError::Parse("incomplete Git operation status".into()));
        }
        Ok(())
    }
}

const FILTER_CONFIG_KEYS: &str = r"^(core\.worktree|filter\..*\.(clean|smudge|process|required))$";
const CONVERSION_CONFIG_KEYS: &str = r"^core\.(autocrlf|eol|checkroundtripencoding)$";
const DIFF_OUTPUT: usize = MAX_DIFF_BYTES + 8192;

fn file_snapshot(path: String, file: &PinnedFile) -> PathPin {
    PathPin::FileSnapshot {
        path,
        id: file.id,
        sha256: sha256_hex(&file.bytes),
    }
}

fn repo_file(root: &HostPath, path: &str) -> Result<HostPath, GitPathError> {
    path.split('/')
        .try_fold(root.clone(), |dir, name| dir.join(name))
        .map_err(|_| GitPathError)
}

fn diff_args() -> Vec<&'static str> {
    vec![
        "diff",
        "--no-ext-diff",
        "--no-textconv",
        "--no-color",
        "--no-relative",
        "--ignore-submodules=dirty",
        "-M",
        "--patch",
        "--unified=3",
        "--inter-hunk-context=0",
        "--full-index",
        "--output-indicator-new=+",
        "--output-indicator-old=-",
        "--output-indicator-context= ",
    ]
}

fn comparison_tree_entry<'a>(
    output: &'a ExecOutput,
    path: &str,
    oid_len: usize,
) -> Option<(bool, &'a str)> {
    let mut records = nul_records(output)?;
    let mut fields = records.next()?.splitn(2, |byte| *byte == b'\t');
    let header = std::str::from_utf8(fields.next()?).ok()?;
    if fields.next()? != path.as_bytes() || records.next().is_some() {
        return None;
    }
    let executable = header.starts_with("100755 blob ");
    let oid = header.strip_prefix(if executable {
        "100755 blob "
    } else {
        "100644 blob "
    })?;
    valid_oid(oid, oid_len).then_some((executable, oid))
}

#[derive(Default)]
struct UnstagePaths<'a> {
    head_files: HashSet<&'a str>,
    destinations: HashSet<&'a str>,
    index_only: HashSet<&'a str>,
}

impl<'a> UnstagePaths<'a> {
    fn include_selected_changes(&mut self, entries: &'a [GitStatusEntry], paths: &[&str]) {
        for entry in entries.iter().filter(|entry| {
            entry.staged && entry.exact_path && paths.binary_search(&entry.path.as_str()).is_ok()
        }) {
            match entry.state {
                GitFileState::Added => {
                    self.index_only.insert(&entry.path);
                }
                GitFileState::Deleted => {
                    self.head_files.insert(&entry.path);
                }
                _ => (),
            }
        }
    }

    fn can_have_head_file(&self, path: &str) -> bool {
        !self.index_only.contains(path)
            && !path
                .match_indices('/')
                .any(|(slash, _)| self.head_files.contains(&path[..slash]))
    }
}

fn verify_file(
    path: &str,
    status: &GitStatus,
    files: &[u8],
    missing_error: impl FnOnce() -> GitError,
) -> Result<(), GitError> {
    let operand = path.as_bytes();
    let descendant = |file: &[u8]| {
        file.strip_prefix(operand)
            .is_some_and(|rest| rest.starts_with(b"/"))
    };
    let mut exact = false;
    for file in files.split(|byte| *byte == 0) {
        if descendant(file) {
            return Err(GitPathError.into());
        }
        exact |= file == operand;
    }
    let mut lossy = false;
    for entry in &status.entries {
        if descendant(entry.path.as_bytes()) {
            return Err(GitPathError.into());
        }
        if entry.path == path || entry.orig_path.as_deref() == Some(path) {
            exact |= entry.exact_path;
            lossy |= !entry.exact_path;
        }
    }
    if exact {
        Ok(())
    } else if lossy {
        Err(GitPathError.into())
    } else {
        Err(missing_error())
    }
}

fn git_release(version: &ExecOutput) -> Option<(u32, u32, u32)> {
    if version.code != Some(0)
        || version.truncated
        || version.stopped_at_cap
        || !version.stderr.is_empty()
    {
        return None;
    }
    let line = std::str::from_utf8(&version.stdout).ok()?;
    let release = line
        .strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))?
        .strip_prefix("git version ")?;
    let number = |part: &str| {
        if !part.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        part.parse::<u32>().ok()
    };
    let (major, rest) = release.split_once('.')?;
    let (minor, rest) = rest.split_once('.')?;
    let (patch, suffix) = rest.split_at(rest.bytes().take_while(u8::is_ascii_digit).count());
    if let Some(build) = suffix.strip_prefix(".windows.") {
        number(build)?;
    } else if let Some(build) = suffix
        .strip_prefix(" (Apple Git-")
        .and_then(|build| build.strip_suffix(')'))
    {
        for part in build.split('.') {
            number(part)?;
        }
    } else if !suffix.is_empty() {
        return None;
    }
    Some((number(major)?, number(minor)?, number(patch)?))
}

/// Git's `wt_status_locate_end` and `ignored_log_message_bytes` use
/// LF-delimited lines and treat a trailing run starting at byte zero as absent.
fn commit_comment_cutoff(message: &[u8], prefix: &[u8]) -> usize {
    const SCISSORS: &[u8] = b" ------------------------ >8 ------------------------\n";
    let mut trailing = 0;
    let mut offset = 0;
    let mut old_conflicts = false;
    for line in message.split_inclusive(|&byte| byte == b'\n') {
        let uncommented = line.strip_prefix(prefix);
        if uncommented == Some(SCISSORS) {
            break;
        }
        if line == b"\n" || uncommented.is_some() {
            if trailing == 0 {
                trailing = offset;
            }
        } else if line == b"Conflicts:\n" {
            old_conflicts = true;
            if trailing == 0 {
                trailing = offset;
            }
        } else if !(old_conflicts && line.starts_with(b"\t")) && trailing != 0 {
            trailing = 0;
            old_conflicts = false;
        }
        offset += line.len();
    }
    if trailing == 0 { offset } else { trailing }
}

/// The reflog entry's prefix, as `git commit` writes it.
fn reflog_prefix(amend: bool, initial: bool) -> &'static str {
    if amend {
        "commit (amend)"
    } else if initial {
        "commit (initial)"
    } else {
        "commit"
    }
}

fn changed_index() -> GitError {
    GitError::Unavailable(
        "The Git index or selected contents changed. Refresh Changes and review again.".into(),
    )
}

fn changed_review() -> GitError {
    GitError::Unavailable(
        "The Git branch, HEAD or upstream changed. Refresh Changes and review again.".into(),
    )
}

fn check_review(review: Option<&GitBranch>, actual: &GitBranch) -> Result<(), GitError> {
    if review.is_some_and(|r| {
        r.name != actual.name
            || r.detached != actual.detached
            || r.oid != actual.oid
            || r.upstream != actual.upstream
    }) {
        return Err(changed_review());
    }
    Ok(())
}

fn branch_target(branch: &GitBranch) -> Result<CommitTarget, GitError> {
    match (&branch.name, branch.detached) {
        (Some(name), false) => Ok(CommitTarget::Symbolic(format!("refs/heads/{name}"))),
        (None, true) => Ok(CommitTarget::Detached),
        _ => Err(changed_review()),
    }
}

fn unrepresentable_staged_name() -> GitError {
    GitError::Unavailable("A staged filename cannot be displayed exactly. Unstage it in a terminal before committing or amending.".into())
}

fn check_staged_names(status: &GitStatus) -> Result<(), GitError> {
    // Different Git paths can share a display name when decoding loses bytes.
    let lossy = lossy_status_paths(&status.entries);
    if status.entries.iter().any(|e| {
        e.staged
            && (lossy.contains(e.path.as_str())
                || e.orig_path
                    .as_deref()
                    .is_some_and(|path| lossy.contains(path)))
    }) {
        return Err(unrepresentable_staged_name());
    }
    Ok(())
}

fn commit_result(message: &str) -> CommitResult {
    CommitResult {
        oid: String::new(),
        branch: None,
        file_count: None,
        summary: message
            .trim()
            .lines()
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_owned(),
    }
}

fn nul_records(out: &ExecOutput) -> Option<impl Iterator<Item = &[u8]>> {
    if out.truncated || (!out.stdout.is_empty() && !out.stdout.ends_with(b"\0")) {
        return None;
    }
    Some(
        out.stdout
            .split_inclusive(|byte| *byte == 0)
            .map(|record| &record[..record.len() - 1]),
    )
}

fn valid_oid(oid: &str, length: usize) -> bool {
    oid.len() == length && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn next_batch<'a, 'b>(paths: &'a [&'b str]) -> (&'a [&'b str], &'a [&'b str]) {
    let mut bytes = 0;
    let len = paths
        .iter()
        .take(MAX_BATCH_PATHS)
        .take_while(|path| {
            bytes += path.len() + 1;
            bytes <= MAX_BATCH_BYTES
        })
        .count();
    paths.split_at(len.max(1))
}

fn utf8_lines(out: &ExecOutput, family: OsFamily) -> Result<Vec<&str>, GitError> {
    let invalid = || GitError::Parse("Git returned incomplete or invalid text".into());
    if out.truncated {
        return Err(invalid());
    }
    let text = std::str::from_utf8(&out.stdout).map_err(|_| invalid())?;
    let text = text.strip_suffix('\n').unwrap_or(text);
    Ok(text
        .split('\n')
        .map(|line| {
            if family == OsFamily::Windows {
                line.strip_suffix('\r').unwrap_or(line)
            } else {
                line
            }
        })
        .collect())
}

fn parse_discovery(family: OsFamily, out: &ExecOutput) -> Result<(Repo, [HostPath; 3]), GitError> {
    let invalid = || GitError::Parse("Git did not report a complete worktree identity".into());
    let lines = utf8_lines(out, family)?;
    let [
        root,
        git_dir,
        format,
        "true",
        attributes,
        config,
        worktree_config,
    ] = lines.as_slice()
    else {
        return Err(invalid());
    };
    let empty_tree = match *format {
        "sha1" => EMPTY_TREE_SHA1,
        "sha256" => EMPTY_TREE_SHA256,
        _ => return Err(invalid()),
    };
    let info_attributes = parse_root(family, attributes).ok_or_else(invalid)?;
    let common_dir = info_attributes
        .parent()
        .and_then(|info| info.parent())
        .ok_or_else(invalid)?;
    let paths = [
        info_attributes,
        parse_root(family, config).ok_or_else(invalid)?,
        parse_root(family, worktree_config).ok_or_else(invalid)?,
    ];
    Ok((
        Repo {
            identity: RepoIdentity {
                toplevel: parse_root(family, root).ok_or_else(invalid)?,
                git_dir: parse_root(family, git_dir).ok_or_else(invalid)?,
                common_dir,
                directories: Vec::new(),
            },
            empty_tree,
            file_mode: family == OsFamily::Posix,
            conversion: ConversionConfig::default(),
            attr_source: format!("--attr-source={empty_tree}"),
            tracked_attributes: HashMap::new(),
            read_snapshot: None,
            external_attributes: ExternalAttributes::default(),
            isolate_system_attributes: true,
            filters: Vec::new(),
            active_clean_filters: BTreeSet::new(),
            tracked_filter_names: BTreeSet::new(),
        },
        paths,
    ))
}

fn parse_git_bool(value: Option<&str>) -> Option<bool> {
    let Some(value) = value else {
        return Some(true);
    };
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(true),
        "" | "false" | "no" | "off" => Some(false),
        _ => value.parse::<i64>().ok().map(|number| number != 0),
    }
}

#[derive(Default)]
struct ConversionConfig {
    autocrlf: Option<&'static str>,
    eol: Option<&'static str>,
    check_roundtrip_encoding: Option<String>,
}

impl ConversionConfig {
    fn unavailable() -> GitError {
        GitError::Unavailable(
            "Git content conversion configuration could not be safely read".into(),
        )
    }

    fn rejected_by_git(out: &ExecOutput) -> bool {
        // Git can validate these settings during discovery, before the snapshot exists.
        out.code == Some(128)
            && out.stderr.split(|byte| *byte == b'\n').any(|line| {
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                line == b"error: missing value for 'core.checkroundtripencoding'"
                    || (line.starts_with(b"fatal: bad boolean config value '")
                        && line.ends_with(b"' for 'core.autocrlf'"))
            })
    }

    fn parse(out: &ExecOutput) -> Result<Self, GitError> {
        let invalid = Self::unavailable;
        if !out.stderr.is_empty()
            || !matches!(
                (out.code, out.stdout.is_empty()),
                (Some(0), false) | (Some(1), true)
            )
        {
            return Err(invalid());
        }
        let mut config = Self::default();
        // Git emits records from lowest to highest precedence.
        for entry in nul_records(out).ok_or_else(invalid)? {
            let entry = std::str::from_utf8(entry).map_err(|_| invalid())?;
            let (key, value) = entry
                .split_once('\n')
                .map_or((entry, None), |(key, value)| (key, Some(value)));
            match key {
                "core.autocrlf" => {
                    config.autocrlf =
                        Some(if value.is_some_and(|s| s.eq_ignore_ascii_case("input")) {
                            "input"
                        } else if parse_git_bool(value).ok_or_else(invalid)? {
                            "true"
                        } else {
                            "false"
                        });
                }
                "core.eol" => {
                    config.eol = Some(
                        match value.ok_or_else(invalid)?.to_ascii_lowercase().as_str() {
                            "lf" => "lf",
                            "crlf" => "crlf",
                            "native" => "native",
                            _ => return Err(invalid()),
                        },
                    );
                }
                "core.checkroundtripencoding" => {
                    let encodings = value
                        .ok_or_else(invalid)?
                        .split(|c: char| c == ',' || c.is_ascii_whitespace())
                        .filter(|token| !token.is_empty())
                        .collect::<Vec<_>>();
                    if !encodings
                        .iter()
                        .all(|token| token.bytes().all(|byte| byte.is_ascii_graphic()))
                    {
                        return Err(invalid());
                    }
                    // A canonical list also keeps whitespace control characters out of SSH argv.
                    config.check_roundtrip_encoding = Some(encodings.join(","));
                }
                _ => return Err(invalid()),
            }
        }
        Ok(config)
    }

    fn args(&self) -> impl Iterator<Item = String> {
        [
            ("core.autocrlf", self.autocrlf),
            ("core.eol", self.eol),
            (
                "core.checkRoundtripEncoding",
                self.check_roundtrip_encoding.as_deref(),
            ),
        ]
        .into_iter()
        .filter_map(|(key, value)| value.map(|value| ["-c".into(), format!("{key}={value}")]))
        .flatten()
    }
}

fn configured_filters(out: &ExecOutput) -> Result<(BTreeSet<String>, BTreeSet<String>), GitError> {
    if is_not_a_repository(out.code, &out.stderr) {
        return Err(GitError::NotARepository);
    }
    let invalid =
        || GitError::Unavailable("Git filter configuration could not be safely read".into());
    if out.truncated
        || !matches!(out.code, Some(0 | 1))
        || out.code == Some(1) && !out.stdout.is_empty()
    {
        return Err(invalid());
    }
    let mut names = BTreeSet::new();
    let mut drivers = HashMap::<&str, (bool, bool, bool)>::new();
    // Git emits records from lowest to highest precedence.
    for entry in nul_records(out).ok_or_else(invalid)? {
        let mut fields = entry.splitn(2, |byte| *byte == b'\n');
        let key = fields.next().ok_or_else(invalid)?;
        let value = fields.next();
        let key = std::str::from_utf8(key).map_err(|_| invalid())?;
        if key == "core.worktree" {
            return Err(GitError::Unavailable(
                "Git repositories with core.worktree are unsupported".into(),
            ));
        }
        let (name, property) = key
            .strip_prefix("filter.")
            .and_then(|key| {
                let (name, property) = key.rsplit_once('.')?;
                matches!(property, "clean" | "smudge" | "process" | "required")
                    .then_some((name, property))
            })
            .ok_or_else(invalid)?;
        add_filter(&mut names, name)?;
        let (clean, process, required) = drivers.entry(name).or_default();
        match property {
            "clean" => *clean = value.is_some_and(|bytes| !bytes.is_empty()),
            "process" => *process = value.is_some_and(|bytes| !bytes.is_empty()),
            "required" => {
                let value = value
                    .map(std::str::from_utf8)
                    .transpose()
                    .map_err(|_| invalid())?;
                *required = parse_git_bool(value).ok_or_else(invalid)?;
            }
            _ => (),
        }
    }
    let active = drivers
        .into_iter()
        .filter(|(_, (clean, process, required))| *clean || *process || *required)
        .map(|(name, _)| name.to_owned())
        .collect();
    Ok((names, active))
}

fn add_filter(names: &mut BTreeSet<String>, name: &str) -> Result<(), GitError> {
    if name.contains(['\n', '\r', '=']) || name.is_empty() {
        return Err(invalid_attributes());
    }
    names.insert(name.to_owned());
    if names.len() > 64 {
        return Err(invalid_attributes());
    }
    Ok(())
}

fn invalid_attributes() -> GitError {
    GitError::Unavailable("Git attributes or filter rules could not be safely read".into())
}

fn attribute_path(path: &[u8]) -> bool {
    path == b".gitattributes" || path.ends_with(b"/.gitattributes")
}

fn changed_attribute_paths(entries: &[GitStatusEntry]) -> Result<BTreeSet<&str>, GitError> {
    let mut changed = BTreeSet::new();
    for entry in entries {
        for path in std::iter::once(entry.path.as_str()).chain(entry.orig_path.as_deref()) {
            if attribute_path(path.as_bytes()) {
                if !entry.exact_path {
                    return Err(invalid_attributes());
                }
                changed.insert(path);
            }
        }
    }
    Ok(changed)
}

fn clean_filter_status_error() -> GitError {
    GitError::Unavailable(
        "repository uses Git clean filters that cannot be evaluated safely without running external helpers".into(),
    )
}

fn attribute_rule_lines(bytes: &[u8]) -> impl Iterator<Item = &[u8]> {
    bytes
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(bytes)
        .split(|byte| *byte == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line).trim_ascii_start())
        .filter(|line| !line.is_empty() && !line.starts_with(b"#"))
}

fn attribute_rules(
    bytes: &[u8],
    mut rule: impl FnMut(&str, Vec<&str>) -> Result<(), GitError>,
) -> Result<(), GitError> {
    let text = std::str::from_utf8(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes))
        .map_err(|_| invalid_attributes())?;
    if text.contains('\0') {
        return Err(invalid_attributes());
    }
    for line in text.lines() {
        let line = line.trim_start_matches(|c: char| c.is_ascii_whitespace());
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let end = if let Some(quoted) = line.strip_prefix('"') {
            // Reject encoded patterns conservatively. Git can decode an
            // escaped prefix into an attribute macro name.
            let close = quoted.find('"').ok_or_else(invalid_attributes)?;
            if quoted[..close].contains('\\') {
                return Err(invalid_attributes());
            }
            close + 2
        } else {
            line.find(|c: char| c.is_ascii_whitespace())
                .unwrap_or(line.len())
        };
        let (pattern, attributes) = line.split_at(end);
        if !attributes.starts_with(|c: char| c.is_ascii_whitespace()) {
            return Err(invalid_attributes());
        }
        rule(
            pattern.trim_matches('"'),
            attributes.split_ascii_whitespace().collect(),
        )?;
    }
    Ok(())
}

fn validate_info_attributes(bytes: &[u8]) -> Result<(), GitError> {
    attribute_rules(bytes, |pattern, attrs| {
        if pattern.starts_with("[attr]")
            || attrs.is_empty()
            || attrs.iter().any(|attr| {
                !matches!(
                    *attr,
                    "diff"
                        | "-diff"
                        | "binary"
                        | "text"
                        | "-text"
                        | "text=auto"
                        | "crlf"
                        | "-crlf"
                        | "ident"
                        | "-ident"
                        | "eol=lf"
                        | "eol=crlf"
                        | "-filter"
                        | "!filter"
                ) && !attr
                    .strip_prefix("working-tree-encoding=")
                    .is_some_and(|encoding| {
                        !encoding.is_empty()
                            && encoding.bytes().all(|b| b.is_ascii_graphic() && b != b'=')
                    })
            })
        {
            return Err(invalid_attributes());
        }
        Ok(())
    })
}

fn validate_system_attributes(bytes: &[u8]) -> Result<(), GitError> {
    attribute_rules(bytes, |pattern, attrs| {
        if pattern.starts_with("[attr]")
            || attrs.iter().any(|attr| {
                let name = attr.trim_start_matches(['-', '!']);
                let name = name.split_once('=').map_or(name, |(name, _)| name);
                matches!(
                    name,
                    "filter"
                        | "text"
                        | "crlf"
                        | "ident"
                        | "eol"
                        | "working-tree-encoding"
                        | "binary"
                )
            })
        {
            return Err(invalid_attributes());
        }
        Ok(())
    })
}

fn unsupported_config() -> GitError {
    GitError::Unavailable("Git repository configuration could not be safely read; external config includes are unsupported".into())
}

fn validate_repo_config(bytes: &[u8]) -> Result<(), GitError> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    if bytes.contains(&0) {
        return Err(unsupported_config());
    }
    for line in bytes.split(|byte| *byte == b'\n') {
        if let Some(section) = line.trim_ascii_start().strip_prefix(b"[") {
            let section = section
                .trim_ascii_start()
                .split(|byte| !(byte.is_ascii_alphanumeric() || *byte == b'-'))
                .next()
                .unwrap_or_default();
            if section.eq_ignore_ascii_case(b"include")
                || section.eq_ignore_ascii_case(b"includeif")
            {
                return Err(unsupported_config());
            }
        }
    }
    Ok(())
}

fn validate_config_origins(
    out: &ExecOutput,
    config: &HostPath,
    worktree_config: &HostPath,
) -> Result<(), GitError> {
    let mut fields = nul_records(out).ok_or_else(unsupported_config)?;
    while let Some(origin) = fields.next() {
        let setting = fields.next().ok_or_else(unsupported_config)?;
        if setting == b"extensions.refstorage"
            || setting
                .strip_prefix(b"extensions.refstorage\n")
                .is_some_and(|value| !value.eq_ignore_ascii_case(b"files"))
        {
            return Err(GitError::Unavailable(
                "Git ref storage is unsupported for repository inspection".into(),
            ));
        }
        if origin == b"command line:" {
            continue;
        }
        let file = origin
            .strip_prefix(b"file:")
            .and_then(|file| std::str::from_utf8(file).ok())
            .and_then(|file| parse_root(config.family(), file))
            .ok_or_else(unsupported_config)?;
        if &file != config && &file != worktree_config {
            return Err(unsupported_config());
        }
    }
    Ok(())
}

async fn policy_pin(
    exec: &dyn BoundHostExec,
    path: &HostPath,
    validate: fn(&[u8]) -> Result<(), GitError>,
) -> Result<PathPin, GitError> {
    let path = path.as_str().to_owned();
    let Some(file) = exec.inspect_file(&path).await? else {
        return Ok(PathPin::Absent { path });
    };
    validate(&file.bytes)?;
    Ok(file_snapshot(path, &file))
}

impl GitRunner<'_> {
    fn check_active(&self) -> Result<(), GitError> {
        self.project.check_scope()
    }

    async fn load_snapshot(
        &mut self,
        config: &HostPath,
        worktree_config: &HostPath,
        attributes: &HostPath,
    ) -> Result<(), GitError> {
        let identity = &self.repo.as_ref().expect("repository discovered").identity;
        let mut snapshot = GitReadSnapshot {
            git_dir: identity.git_dir.as_str().to_owned(),
            common_dir: identity.common_dir.as_str().to_owned(),
            config: policy_pin(&*self.exec, config, validate_repo_config).await?,
            worktree_config: policy_pin(&*self.exec, worktree_config, validate_repo_config).await?,
            info_attributes: policy_pin(&*self.exec, attributes, validate_info_attributes).await?,
            excludes_file: None,
            attributes_file: None,
            untracked_comparison: false,
            blob_comparison: None,
        };
        self.pins.extend([
            snapshot.config.clone(),
            snapshot.worktree_config.clone(),
            snapshot.info_attributes.clone(),
        ]);
        let origins = check(
            self.read(
                &["config", "--null", "--show-origin", "--list"],
                MAX_PINNED_FILE_BYTES,
            )
            .await?,
            false,
        )?;
        validate_config_origins(&origins, config, worktree_config)?;
        let default_policy_dir = OnceCell::new();
        snapshot.excludes_file = self.excludes_file(&default_policy_dir).await?;
        self.pins.extend(snapshot.excludes_file.iter().cloned());
        let external_attributes = self
            .load_external_attributes(&mut snapshot, &default_policy_dir)
            .await?;
        let mode = self
            .read_policy(
                &["config", "--type=bool", "--get", "core.fileMode"],
                SMALL_OUTPUT,
            )
            .await?;
        let conversion = self
            .read_policy(
                &["config", "--null", "--get-regexp", CONVERSION_CONFIG_KEYS],
                SMALL_OUTPUT,
            )
            .await?;
        let repo = self.repo.as_mut().expect("repository discovered");
        repo.file_mode = match (mode.code, mode.stdout.as_slice(), mode.stderr.as_slice()) {
            (Some(0), b"true\n" | b"true\r\n", []) if !mode.truncated => true,
            (Some(0), b"false\n" | b"false\r\n", []) if !mode.truncated => false,
            (Some(1), [], []) if !mode.truncated => repo.file_mode,
            _ => {
                return Err(GitError::Unavailable(
                    "Git core.fileMode policy could not be read".into(),
                ));
            }
        };
        repo.conversion = ConversionConfig::parse(&conversion)?;
        repo.read_snapshot = Some(snapshot);
        repo.external_attributes = external_attributes;
        Ok(())
    }

    async fn probe_attr_source(&self, source: &str) -> Result<(), GitError> {
        let mut request = self.request(
            &["rev-parse", "--is-inside-work-tree"],
            SMALL_OUTPUT,
            true,
            false,
        );
        request.argv.insert(1, source.to_owned());
        let out = self.read_request(request).await?;
        if out.code == Some(129) {
            let version = check(self.read(&["--version"], 256).await?, false)?;
            let version = std::str::from_utf8(&version.stdout)
                .ok()
                .and_then(|line| line.trim().strip_prefix("git version "))
                .filter(|line| line.bytes().all(|b| b.is_ascii_graphic() || b == b' '))
                .unwrap_or("unknown");
            return Err(GitError::Unavailable(format!(
                "Git 2.41 or newer with --attr-source support is required for safe read-only Git operations (found {version})"
            )));
        }
        let out = check(out, false)?;
        if out.truncated || !matches!(out.stdout.as_slice(), b"true\n" | b"true\r\n") {
            return Err(GitError::Parse(
                "Git attributes capability probe returned an unexpected result".into(),
            ));
        }
        Ok(())
    }

    async fn pin_dir(&mut self, path: &HostPath) -> Result<(), GitError> {
        self.check_active()?;
        if self
            .pins
            .iter()
            .any(|pin| matches!(pin, PathPin::Dir { path: pinned, .. } if pinned == path.as_str()))
        {
            return Ok(());
        }
        let id = self.exec.dir_identity(path.as_str()).await?;
        self.check_active()?;
        if let Some(id) = id {
            self.pins.push(PathPin::Dir {
                path: path.as_str().to_owned(),
                id,
            });
        }
        Ok(())
    }

    async fn read(&self, args: &[&str], cap: usize) -> Result<ExecOutput, GitError> {
        self.read_request(self.request(args, cap, true, false))
            .await
    }

    async fn read_policy(&self, args: &[&str], cap: usize) -> Result<ExecOutput, GitError> {
        self.read_request(self.request(args, cap, true, true)).await
    }

    async fn read_attribute_policy_input(
        &self,
        args: &[&str],
        cap: usize,
        input: Option<Vec<u8>>,
    ) -> Result<ExecOutput, GitError> {
        let mut request = self.request(args, cap, true, true);
        request.stdin = input;
        self.read_request(request).await
    }

    async fn commit_release(&self) -> Result<(u32, u32, u32), GitError> {
        let unavailable =
            || GitError::Unavailable("Git version could not be verified for commit cleanup".into());
        let output = self
            .read(&["--version"], 256)
            .await
            .map_err(|_| unavailable())?;
        git_release(&output)
            .filter(|version| *version >= (2, 41, 0))
            .ok_or_else(unavailable)
    }

    async fn excludes_file(
        &self,
        default_policy_dir: &OnceCell<Option<String>>,
    ) -> Result<Option<PathPin>, GitError> {
        let invalid = || GitError::Unavailable("Git ignore policy could not be safely read".into());
        let Some(path) = self
            .configured_policy_path("core.excludesFile", "ignore", default_policy_dir, invalid)
            .await?
        else {
            return Ok(None);
        };
        let file = self.exec.inspect_file(&path).await?;
        Ok(Some(match file {
            Some(file) => file_snapshot(path, &file),
            None => PathPin::Absent { path },
        }))
    }

    async fn load_external_attributes(
        &mut self,
        snapshot: &mut GitReadSnapshot,
        default_policy_dir: &OnceCell<Option<String>>,
    ) -> Result<ExternalAttributes, GitError> {
        let user = self
            .configured_policy_path(
                "core.attributesFile",
                "attributes",
                default_policy_dir,
                invalid_attributes,
            )
            .await?;
        let user_bytes = if let Some(path) = user {
            let (pin, bytes) = self.pin_external_attributes(path).await?;
            snapshot.attributes_file = Some(pin);
            bytes
        } else {
            None
        };
        let system = self
            .read_policy(&["var", "GIT_ATTR_SYSTEM"], SMALL_OUTPUT)
            .await?;
        let system = match (
            system.code,
            system.stdout.as_slice(),
            system.stderr.as_slice(),
        ) {
            _ if system.truncated => return Err(invalid_attributes()),
            (Some(129), [], _) => {
                // Git 2.41 cannot report its compiled-in path. Pin standard
                // installation paths while letting Git apply its system rules.
                self.pin_legacy_system_attributes().await?;
                self.repo
                    .as_mut()
                    .expect("repository discovered")
                    .isolate_system_attributes = false;
                None
            }
            (Some(1), [], []) => None,
            (Some(0), _, []) => {
                let lines =
                    utf8_lines(&system, self.cwd.family()).map_err(|_| invalid_attributes())?;
                let [path] = lines.as_slice() else {
                    return Err(invalid_attributes());
                };
                if path.is_empty() {
                    return Err(invalid_attributes());
                }
                self.resolve_policy_path(path, invalid_attributes)?
            }
            _ => return Err(invalid_attributes()),
        };
        let system_bytes = if let Some(path) = system {
            let (_, bytes) = self.pin_external_attributes(path).await?;
            if let Some(bytes) = &bytes {
                validate_system_attributes(bytes)?;
            }
            bytes
        } else {
            None
        };
        Ok(ExternalAttributes {
            _user_bytes: user_bytes,
            system_bytes,
        })
    }

    async fn pin_legacy_system_attributes(&mut self) -> Result<(), GitError> {
        let out = check(self.read(&["--exec-path"], SMALL_OUTPUT).await?, false)
            .map_err(|_| invalid_attributes())?;
        if out.code != Some(0) || !out.stderr.is_empty() || !out.stdout.ends_with(b"\n") {
            return Err(invalid_attributes());
        }
        let family = self.cwd.family();
        let lines = utf8_lines(&out, family).map_err(|_| invalid_attributes())?;
        let [path] = lines.as_slice() else {
            return Err(invalid_attributes());
        };
        let exec_path = parse_root(family, path).ok_or_else(invalid_attributes)?;
        let exec_path = match family {
            OsFamily::Posix => Cow::Borrowed(exec_path.as_str()),
            OsFamily::Windows => Cow::Owned(exec_path.as_str().replace('\\', "/")),
        };
        let mut candidates = BTreeSet::new();
        if family == OsFamily::Posix {
            candidates.insert("/etc/gitattributes".to_owned());
        }
        if let Some(prefix) = ["/libexec/git-core", "/lib/git-core", "/git-core"]
            .into_iter()
            .find_map(|suffix| exec_path.strip_suffix(suffix))
        {
            candidates.insert(format!("{prefix}/etc/gitattributes"));
            if family == OsFamily::Windows
                && let Some(prefix) = ["/mingw64", "/mingw32", "/clangarm64", "/ucrt64"]
                    .into_iter()
                    .find_map(|suffix| prefix.strip_suffix(suffix))
            {
                candidates.insert(format!("{prefix}/etc/gitattributes"));
            }
        }
        for candidate in candidates {
            if let Some(path) = self.resolve_policy_path(&candidate, invalid_attributes)? {
                self.pin_external_attributes(path).await?;
            }
        }
        Ok(())
    }

    async fn pin_external_attributes(
        &mut self,
        path: String,
    ) -> Result<(PathPin, Option<Vec<u8>>), GitError> {
        self.check_active()?;
        let file = self
            .exec
            .inspect_file(&path)
            .await
            .map_err(|_| invalid_attributes())?;
        self.check_active()?;
        let (pin, bytes) = match file {
            Some(file) => (file_snapshot(path, &file), Some(file.bytes)),
            None => (PathPin::Absent { path }, None),
        };
        self.pins.push(pin.clone());
        Ok((pin, bytes))
    }

    async fn sentinel_binary_config(&self) -> Result<(bool, bool, bool), GitError> {
        let drivers = self
            .binary_driver_config(r"^diff\.(unspecified|set|unset)\.binary$", SMALL_OUTPUT)
            .await?;
        if drivers
            .keys()
            .any(|key| !SENTINEL_DRIVER_KEYS.contains(&key.as_str()))
        {
            return Err(invalid_attributes());
        }
        Ok(sentinel_driver_values(&drivers))
    }

    async fn binary_driver_config(
        &self,
        pattern: &str,
        cap: usize,
    ) -> Result<BTreeMap<String, &'static str>, GitError> {
        let config = self
            .read_policy(
                &[
                    "config",
                    "--null",
                    "--type=bool-or-str",
                    "--get-regexp",
                    pattern,
                ],
                cap,
            )
            .await?;
        if !config.stderr.is_empty() {
            return Err(invalid_attributes());
        }
        match config.code {
            Some(1) if config.stdout.is_empty() && !config.truncated => {
                return Ok(BTreeMap::new());
            }
            Some(0) if !config.stdout.is_empty() => (),
            _ => return Err(invalid_attributes()),
        }
        let records = nul_records(&config).ok_or_else(invalid_attributes)?;
        let mut drivers = BTreeMap::new();
        for record in records {
            let mut fields = record.splitn(2, |byte| *byte == b'\n');
            let (Some(key), Some(value)) = (fields.next(), fields.next()) else {
                return Err(invalid_attributes());
            };
            let key = std::str::from_utf8(key).map_err(|_| invalid_attributes())?;
            let driver = key
                .strip_prefix("diff.")
                .and_then(|key| key.strip_suffix(".binary"))
                .filter(|driver| valid_diff_driver_name(driver))
                .ok_or_else(invalid_attributes)?;
            let binary = binary_driver_value(value)?;
            drivers.insert(format!("diff.{driver}.binary"), binary);
        }
        Ok(drivers)
    }

    async fn configured_policy_path(
        &self,
        key: &str,
        default_name: &str,
        default_policy_dir: &OnceCell<Option<String>>,
        invalid: fn() -> GitError,
    ) -> Result<Option<String>, GitError> {
        let out = self
            .read_policy(&["config", "--null", "--path", "--get", key], SMALL_OUTPUT)
            .await?;
        if out.truncated || !out.stderr.is_empty() {
            return Err(invalid());
        }
        match out.code {
            Some(0) => {
                let mut records = nul_records(&out).ok_or_else(invalid)?;
                let path = std::str::from_utf8(records.next().ok_or_else(invalid)?)
                    .map_err(|_| invalid())?;
                if records.next().is_some() {
                    return Err(invalid());
                }
                self.resolve_policy_path(path, invalid)
            }
            Some(1) if out.stdout.is_empty() => {
                let dir = default_policy_dir
                    .get_or_try_init(|| self.default_policy_dir(invalid))
                    .await?;
                let Some(dir) = dir else {
                    return Ok(None);
                };
                self.resolve_policy_path(&format!("{dir}/{default_name}"), invalid)
            }
            _ => Err(invalid()),
        }
    }

    fn resolve_policy_path(
        &self,
        path: &str,
        invalid: fn() -> GitError,
    ) -> Result<Option<String>, GitError> {
        let root = &self
            .repo
            .as_ref()
            .expect("repository discovered")
            .identity
            .toplevel;
        if path.is_empty() || is_null_policy_device(root.family(), path) {
            return Ok(None);
        }
        if path.chars().any(char::is_control) {
            return Err(invalid());
        }
        let path = if let Some(path) = parse_root(root.family(), path) {
            path.as_str().to_owned()
        } else {
            match root.family() {
                OsFamily::Posix if path.starts_with('/') => path.to_owned(),
                OsFamily::Windows
                    if path.starts_with(['/', '\\']) || path.as_bytes().get(1) == Some(&b':') =>
                {
                    return Err(invalid());
                }
                _ => format!("{}/{path}", root.as_str()),
            }
        };
        Ok(Some(path))
    }

    async fn default_policy_dir(
        &self,
        invalid: fn() -> GitError,
    ) -> Result<Option<String>, GitError> {
        let dirs = self
            .read_policy(&["var", "GIT_CONFIG_GLOBAL"], SMALL_OUTPUT)
            .await?;
        if dirs.truncated {
            return Err(invalid());
        }
        if dirs.code == Some(129) && dirs.stdout.is_empty() {
            // Git 2.41 supports attribute-source isolation but lacks this variable.
            self.check_active()?;
            let path = self.exec.default_git_ignore().await?;
            self.check_active()?;
            return Ok(path.and_then(|path| path.strip_suffix("/ignore").map(str::to_owned)));
        }
        if dirs.code == Some(1) && dirs.stdout.is_empty() && dirs.stderr.is_empty() {
            return Ok(None);
        }
        // Git lists the XDG config before ~/.gitconfig, even when it is absent.
        if dirs.code != Some(0) || !dirs.stderr.is_empty() {
            return Err(invalid());
        }
        let lines = utf8_lines(&dirs, self.cwd.family()).map_err(|_| invalid())?;
        let Some(config) = lines.first() else {
            return Ok(None);
        };
        Ok(config
            .strip_suffix("/config")
            .filter(|dir| dir.ends_with("/git"))
            .map(str::to_owned))
    }

    async fn read_input(
        &self,
        args: &[&str],
        cap: usize,
        input: Vec<u8>,
    ) -> Result<ExecOutput, GitError> {
        self.read_request(self.request(args, cap, true, false).with_stdin(input))
            .await
    }

    async fn read_request(&self, request: ExecRequest) -> Result<ExecOutput, GitError> {
        self.check_active()?;
        let result = self
            .exec
            .run_cancellable(request, Some(self.project.retired.subscribe()))
            .await;
        self.check_active()?;
        let mut output = result?;
        if let Some(error) = output.post_pin_error.take() {
            return Err(error.into());
        }
        Ok(output)
    }

    async fn write(
        &self,
        args: &[&str],
        input: Option<Vec<u8>>,
        allow_hooks: bool,
        cancel: watch::Receiver<bool>,
        dispatch: GitWriteDispatch,
    ) -> Result<ExecOutput, ExecError> {
        let mut request = self
            .request(args, SMALL_OUTPUT, false, allow_hooks)
            .drain_stdout();
        request.atomic_stdin = input.is_some();
        request.stdin = input;
        request.dispatch_pins = dispatch.pins;
        request.git_index_transaction = dispatch.index_transaction;
        request.contained_file = dispatch.contained_file;
        if let Some(timeout) = dispatch.timeout {
            request.timeout = timeout;
        }
        request.env.extend(dispatch.env);
        if request.git_index_transaction.is_some() {
            request
                .argv
                .splice(1..1, ["-c".to_owned(), "core.splitIndex=false".to_owned()]);
        }
        match dispatch.project {
            Some(project) => {
                self.exec
                    .run_cancellable_guarded(request, Some(cancel), project)
                    .await
            }
            None => self.exec.run_cancellable(request, Some(cancel)).await,
        }
    }

    fn request(
        &self,
        subcommand: &[&str],
        max_output: usize,
        readonly: bool,
        allow_hooks: bool,
    ) -> ExecRequest {
        let mut argv = vec![
            "git",
            "--no-pager",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "core.quotePath=true",
            "-c",
            "color.status=never",
        ];
        let command = subcommand.first().copied();
        let uses_attributes = readonly && matches!(command, Some("status" | "diff" | "check-attr"));
        let isolate_attributes = uses_attributes && !allow_hooks;
        let snapshot = self
            .repo
            .as_ref()
            .filter(|_| {
                readonly
                    && (!allow_hooks || uses_attributes)
                    && !(command == Some("rev-parse") && subcommand.contains(&"--git-path"))
            })
            .and_then(|repo| repo.read_snapshot.as_ref().map(|snapshot| (repo, snapshot)));
        if !allow_hooks || uses_attributes {
            let hooks = if self.cwd.family() == OsFamily::Windows {
                "core.hooksPath=NUL"
            } else {
                "core.hooksPath=/dev/null"
            };
            argv.extend(["-c", hooks]);
        }
        if command == Some("push") {
            // Keeps the ext:: transport off even where the repository's config
            // allows it. Hooks and the remote's own config still apply, as in a
            // terminal push: this is not an isolation boundary.
            argv.extend(["-c", "protocol.ext.allow=never"]);
        }
        if readonly {
            argv.extend([
                "-c",
                "credential.helper=",
                "-c",
                "diff.external=",
                "--no-optional-locks",
            ]);
        }
        if uses_attributes {
            // Resolve attributes against the original repository so that
            // switching Git directories cannot change includeIf.gitdir policy.
            let attributes =
                if snapshot.is_some_and(|(_, snapshot)| snapshot.attributes_file.is_some()) {
                    "core.attributesFile="
                } else if self.cwd.family() == OsFamily::Windows {
                    "core.attributesFile=NUL"
                } else {
                    "core.attributesFile=/dev/null"
                };
            argv.extend(["-c", attributes]);
        }
        let mut cwd = self.cwd;
        if let Some(repo) = &self.repo {
            if uses_attributes {
                argv.push(&repo.attr_source);
                for filter in &repo.filters {
                    argv.extend(["-c", filter]);
                }
            }
            if readonly && !allow_hooks && matches!(command, Some("status" | "ls-files")) {
                // The adapter substitutes the private copy when policy was found.
                argv.extend(["-c", "core.excludesFile="]);
            }
            cwd = &repo.identity.toplevel;
            argv.extend([
                "--git-dir",
                repo.identity.git_dir.as_str(),
                "--work-tree",
                cwd.as_str(),
            ]);
        }
        argv.extend(["-C", cwd.as_str()]);
        argv.extend_from_slice(subcommand);
        let mut request = ExecRequest::new(argv.into_iter().map(str::to_owned).collect())
            .limited(max_output, Duration::from_millis(GIT_TIMEOUT_MS))
            .with_stderr(MAX_STDERR_BYTES);
        request.live_only = self.passive;
        // check-attr reads the index even with an explicit attribute source,
        // which can refresh the mtime of a live shared index.
        if let Some((repo, snapshot)) = snapshot {
            request.git_snapshot = Some(snapshot.clone());
            request.argv.splice(
                1..1,
                ["-c".into(), format!("core.fileMode={}", repo.file_mode)]
                    .into_iter()
                    .chain(repo.conversion.args()),
            );
        }
        request.pins = self
            .pins
            .iter()
            .filter(|pin| readonly || matches!(pin, PathPin::Dir { .. }))
            .cloned()
            .collect();
        request.env_remove = GIT_ENV_REMOVE
            .iter()
            .map(|name| (*name).to_owned())
            .collect();
        request.env = self.request_env(readonly, isolate_attributes, !allow_hooks);
        request
    }

    fn request_env(
        &self,
        readonly: bool,
        isolate_attributes: bool,
        isolated: bool,
    ) -> Vec<(String, String)> {
        let mut env = [
            ("GIT_TERMINAL_PROMPT", "0"),
            ("LC_MESSAGES", "C"),
            ("LANGUAGE", "C"),
            ("GIT_LITERAL_PATHSPECS", "1"),
            ("GIT_NO_REPLACE_OBJECTS", "1"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect::<Vec<_>>();
        if readonly && isolated {
            // Git for Windows also recognizes /dev/null as an empty config source.
            env.extend([
                ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
                ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
                ("GIT_CONFIG_SYSTEM".into(), "/dev/null".into()),
            ]);
        }
        if readonly {
            env.extend([
                ("GIT_OPTIONAL_LOCKS".into(), "0".into()),
                ("GIT_NO_LAZY_FETCH".into(), "1".into()),
                // Older Git accepts --attr-source but may still try to fetch
                // missing objects. Disable every transport on passive reads.
                ("GIT_ALLOW_PROTOCOL".into(), String::new()),
            ]);
        }
        if isolate_attributes
            && self
                .repo
                .as_ref()
                .is_none_or(|repo| repo.isolate_system_attributes)
        {
            env.push(("GIT_ATTR_NOSYSTEM".into(), "1".into()));
        }
        env
    }
}

/// Quoting the first character forces Git's glob matcher even for ordinary
/// names. Matching then ends at the file, including when a rename partner is
/// a descendant. Every path character with glob syntax is literal data.
fn exact_diff_pathspec(path: &str) -> String {
    let mut pattern = String::from(":(top,glob)");
    for (i, c) in path.char_indices() {
        if i == 0 || matches!(c, '*' | '?' | '[' | ']' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

fn is_staged_rename_source(entry: &GitStatusEntry, path: &str) -> bool {
    entry.exact_path
        && entry.staged
        && entry.state == GitFileState::Renamed
        && entry.orig_path.as_deref() == Some(path)
}

fn lossy_status_paths(entries: &[GitStatusEntry]) -> HashSet<&str> {
    entries
        .iter()
        .filter(|entry| !entry.exact_path)
        .flat_map(|entry| std::iter::once(entry.path.as_str()).chain(entry.orig_path.as_deref()))
        .collect()
}

fn stage_removal_paths(entries: &[GitStatusEntry]) -> HashSet<&str> {
    entries
        .iter()
        .filter(|entry| !entry.staged && entry.exact_path)
        .filter_map(|entry| match entry.state {
            GitFileState::Deleted => Some(entry.path.as_str()),
            GitFileState::Renamed => entry.orig_path.as_deref(),
            _ => None,
        })
        .collect()
}

fn stage_input(
    paths: &[&str],
    removals: &HashSet<&str>,
    input: &mut Vec<u8>,
) -> &'static [&'static str] {
    // Git applies stdin records in order under one index lock. Free the
    // selected index names before adding files that conflict with them.
    let mut write_paths = |remove| {
        for path in paths
            .iter()
            .filter(|path| removals.contains(**path) == remove)
        {
            input.extend_from_slice(path.as_bytes());
            input.push(0);
        }
    };
    write_paths(true);
    write_paths(false);
    let has_removal = paths.iter().any(|path| removals.contains(path));
    if has_removal {
        &["update-index", "--add", "--remove", "-z", "--stdin"]
    } else {
        &["update-index", "--add", "-z", "--stdin"]
    }
}

fn public_error(error: GitError) -> GitError {
    match error {
        GitError::ScopeChanged(message) => GitError::Unavailable(message),
        error => error,
    }
}

fn is_null_policy_device(family: OsFamily, path: &str) -> bool {
    match family {
        OsFamily::Posix => path == "/dev/null",
        OsFamily::Windows => ["NUL", r"\\.\NUL", "//./NUL"]
            .iter()
            .any(|device| path.eq_ignore_ascii_case(device)),
    }
}

fn parse_root(family: OsFamily, path: &str) -> Option<HostPath> {
    // Git compiled for MSYS or Cygwin may report a drive as /c/dir.
    if family == OsFamily::Windows
        && let [b'/', drive, rest @ ..] = path.as_bytes()
        && drive.is_ascii_alphabetic()
        && (rest.is_empty() || rest.starts_with(b"/"))
    {
        let suffix = path.get(2..).filter(|s| !s.is_empty()).unwrap_or("/");
        return HostPath::parse(
            family,
            &format!("{}:{suffix}", char::from(drive.to_ascii_uppercase())),
        )
        .ok();
    }
    HostPath::parse(family, path).ok()
}

fn check(output: ExecOutput, accept_one: bool) -> Result<ExecOutput, GitError> {
    if output.code == Some(0) || (accept_one && output.code == Some(1)) || output.stopped_at_cap {
        Ok(output)
    } else if is_not_a_repository(output.code, &output.stderr) {
        Err(GitError::NotARepository)
    } else if is_git_missing(output.code, &output.stderr) {
        Err(GitError::NotInstalled)
    } else if ConversionConfig::rejected_by_git(&output) {
        Err(ConversionConfig::unavailable())
    } else {
        Err(GitError::CommandFailed {
            code: output.code,
            stderr: cap_stderr(&output.stderr),
        })
    }
}

/// A hook's status is the hook's own: Git ran it, so a 127 means the hook
/// could not find a program, and its stderr says which.
fn check_hook(output: &ExecOutput) -> Result<(), GitError> {
    if output.code == Some(0) {
        return Ok(());
    }
    Err(GitError::CommandFailed {
        code: output.code,
        stderr: cap_stderr(&output.stderr),
    })
}

fn check_write(output: &ExecOutput) -> Result<(), GitError> {
    if is_git_missing(output.code, &output.stderr) {
        return Err(GitError::NotInstalled);
    }
    if output.code != Some(0) {
        return Err(GitError::CommandFailed {
            code: output.code,
            stderr: cap_stderr(&output.stderr),
        });
    }
    Ok(())
}

mod counts;
#[cfg(test)]
mod tests;
