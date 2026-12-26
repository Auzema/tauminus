// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

mod branch_actions;
mod checkout;
mod setup;

use std::sync::Arc;
use std::time::Duration;

use tauminus_domain::git_status::{DiffScope, FileDiff};
use tauminus_domain::{HostPath, HostRef, Project, ProjectId};
use thiserror::Error;

use super::{Projects, ProjectsError};
use crate::ProjectScope;
use crate::git_changes::{GitChanges, GitError, ProjectAtDispatch};
use crate::ports::{
    BoundHostExec, DirIdentity, ExecError, ExecOutput, PathPin, PinnedFile, ProjectFs,
    ProjectStore, StoreLock, sha256_hex,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktree {
    pub branch: String,
    pub path: HostPath,
    pub identity: Option<String>,
}

/// A checkout made for one agent, with what its end needs to decide about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentWorktree {
    pub project: ProjectId,
    pub tree: TaskWorktree,
    /// The commit the branch started at.
    pub base: String,
}

/// What became of an agent's checkout at the agent's end.
#[derive(Debug)]
pub enum AgentWorktreeEnd {
    /// The checkout and its branch are gone.
    Removed,
    /// The branch stays, and so does the checkout unless Git failed part way through.
    Kept {
        path: HostPath,
        branch: String,
        why: TaskWorktreeError,
    },
    /// The checkout is gone, and Git did not confirm that the branch is.
    BranchLeft {
        branch: String,
        error: TaskWorktreeError,
    },
}

/// A Git view scoped to one verified, registered checkout on the selected host.
pub struct TaskCheckout {
    /// Keeps the project selected while it is held: a local checkout holds it, a saved host's
    /// does not and takes it again when a write is queued.
    project_guard: Option<StoreLock>,
    store: Arc<dyn ProjectStore>,
    project_root: HostPath,
    bound: Arc<dyn BoundHostExec>,
    identity: String,
    git: GitChanges,
    project: ProjectId,
    scope: ProjectScope,
    pins: Vec<PathPin>,
}

/// `GitChanges` performs several discovery and content reads. Each must reach the
/// same executor that verified the registered row, even if SSH reconnects.
struct SelectedExec {
    host: HostRef,
    bound: Arc<dyn BoundHostExec>,
}

impl crate::ports::HostExec for SelectedExec {
    fn run<'a>(
        &'a self,
        host: &'a HostRef,
        request: crate::ports::ExecRequest,
    ) -> crate::ports::BoxFuture<'a, Result<ExecOutput, ExecError>> {
        Box::pin(async move { self.bind(host, true).await?.run(request).await })
    }

    fn bind<'a>(
        &'a self,
        host: &'a HostRef,
        _: bool,
    ) -> crate::ports::BoxFuture<'a, Result<Arc<dyn BoundHostExec>, ExecError>> {
        Box::pin(async move {
            if host != &self.host {
                return Err(ExecError::ScopeChanged(
                    "The selected task host changed.".into(),
                ));
            }
            Ok(Arc::clone(&self.bound))
        })
    }
}

impl std::fmt::Debug for TaskCheckout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskCheckout")
            .field("project", &self.project)
            .finish_non_exhaustive()
    }
}

impl TaskCheckout {
    /// The host whose checkout this is.
    #[must_use]
    pub fn host(&self) -> &HostRef {
        &self.scope.host
    }

    /// Whether this checkout keeps the project selected, as a local checkout does.
    fn holds_project(&self) -> bool {
        self.project_guard.is_some()
    }

    /// Take the selected project when a single write is queued on a saved host. The
    /// SSH reads before it run without the project list lock, which other windows
    /// wait for only briefly.
    fn project_dispatch(&self) -> crate::ports::LocalSetupDispatch {
        let store = Arc::clone(&self.store);
        let id = self.project.clone();
        let host = self.scope.host.clone();
        let root = self.project_root.clone();
        Box::new(move || {
            Box::pin(async move {
                let (guard, saved) = store.hold_project(&id).await.map_err(|_| {
                    ExecError::ScopeChanged("Could not verify the selected project.".into())
                })?;
                if !saved.is_some_and(|p| p.host == host && p.path == root) {
                    return Err(ExecError::ScopeChanged(
                        TaskWorktreeError::ProjectChanged.to_string(),
                    ));
                }
                Ok(guard)
            })
        })
    }

    /// Preview the saved contents of a conflicted file or apply the exact approved resolution.
    ///
    /// # Errors
    /// Returns an error if the file, index or checkout changed or Git declined the update.
    pub async fn review_conflict(
        &self,
        path: &str,
        approved: Option<&str>,
        filesystem: Arc<dyn ProjectFs>,
    ) -> Result<String, GitError> {
        let at_dispatch = || self.project_dispatch();
        let guarded = approved.is_some() && !self.holds_project();
        if guarded {
            // A saved host's checkout is resolved without the project list lock. Confirm the
            // checkout again before the writes, and let each write take the project as it is
            // queued, as a merge and a push do: a project removed or moved meanwhile writes
            // nothing.
            self.confirm_identity().await?;
        }
        self.git
            .task_conflict(
                &self.project,
                filesystem,
                &self.scope,
                &self.pins,
                path,
                approved,
                guarded.then_some(&at_dispatch as ProjectAtDispatch<'_>),
            )
            .await
    }

    pub async fn status(&self) -> Result<crate::CachedGitStatus, GitError> {
        let status = self
            .git
            .task_status(&self.project, &self.scope, &self.pins)
            .await?;
        self.confirm_identity().await?;
        Ok(status)
    }

    pub async fn diff(&self, path: &str, comparison: DiffScope) -> Result<FileDiff, GitError> {
        let diff = self
            .git
            .task_diff(&self.project, &self.scope, &self.pins, path, comparison)
            .await?;
        self.confirm_identity().await?;
        Ok(diff)
    }

    pub async fn pull_request_text(&self, base: &str) -> Result<String, GitError> {
        let text = self
            .git
            .pinned_pull_request_text(&self.project, &self.scope, base, &self.pins)
            .await?;
        self.confirm_identity().await?;
        Ok(text)
    }

    pub async fn committed_diff(&self, base: &str) -> Result<crate::CommittedComparison, GitError> {
        let patch = self
            .git
            .task_committed_diff(&self.project, &self.scope, base, &self.pins)
            .await?;
        self.confirm_identity().await?;
        Ok(patch)
    }

    /// Read one committed file against `base`, for a preview or to verify a line note.
    pub async fn committed_file(
        &self,
        base: &str,
        path: &str,
    ) -> Result<crate::CommittedFile, GitError> {
        let file = self
            .git
            .task_committed_file(&self.project, &self.scope, base, path, &self.pins)
            .await?;
        self.confirm_identity().await?;
        Ok(file)
    }

    /// Verify the selected checkout still exists after an asynchronous task inspection.
    ///
    /// # Errors
    /// Returns a scope change if the checkout directory or its Git link was replaced.
    pub async fn confirm_identity(&self) -> Result<(), GitError> {
        let current = match checked_identity(self.bound.as_ref(), &self.scope.root).await {
            Ok(identity) => Some(match self.bound.ssh_connection_generation() {
                Some(generation) => format!("{generation}:{identity}"),
                None => identity,
            }),
            Err(TaskWorktreeError::HostBusy) => {
                return Err(ExecError::Unreachable(crate::ports::EXEC_CHANNELS_BUSY.into()).into());
            }
            Err(_) => None,
        };
        if current.as_deref() != Some(self.identity.as_str()) {
            return Err(GitError::ScopeChanged(
                TaskWorktreeError::Selection.to_string(),
            ));
        }
        let projects =
            self.store.read_committed().await.map_err(|_| {
                GitError::Unavailable("Could not verify the selected project.".into())
            })?;
        if !projects
            .get(&self.project)
            .is_some_and(|p| p.host == self.scope.host && p.path == self.project_root)
        {
            return Err(GitError::ScopeChanged(
                TaskWorktreeError::ProjectChanged.to_string(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Error)]
pub enum TaskWorktreeError {
    #[error(
        "Choose an HTTPS origin without embedded credentials, or a Git service on the loopback interface."
    )]
    PushDestination,
    #[error(
        "Choose an HTTPS origin without embedded credentials. A Git service on the host's loopback interface is open to its other users."
    )]
    RemotePushDestination,
    #[error("Choose an existing integration branch with an exact Git branch name.")]
    ActionInput,
    #[error("The source or destination changed. Review the action again.")]
    ActionChanged,
    #[error("The destination is already at the task commit.")]
    ActionUpToDate,
    #[error("The destination has diverged. A fast-forward is unavailable.")]
    ActionDiverged,
    #[error("The destination branch is checked out. Select an inactive integration branch.")]
    ActionCheckedOut,
    #[error("Git could not confirm the operation. Refresh both branches before retrying.")]
    ActionFailed,
    #[error(
        "Git started this update, but its final result is unknown. Refresh the destination before retrying."
    )]
    ActionUnconfirmed,
    #[error(transparent)]
    Project(#[from] ProjectsError),
    #[error("Choose a local project whose folder is the root of a Git working tree.")]
    Repository,
    #[error("The project folder changed. Reopen Task worktrees to review the new location.")]
    ProjectChanged,
    #[error(
        "Use a task name of 1 to 64 letters, digits, hyphens or underscores, starting with a letter or digit."
    )]
    Name,
    #[error(
        "Worktree setup must contain up to eight JSON argument arrays, each beginning with an absolute executable path."
    )]
    SetupConfig,
    #[error(
        "The project's setup commands changed. Review them again before creating the worktree."
    )]
    SetupChanged,
    #[error(
        "Git could not create the worktree. Check that the branch and folder are available and that the project has a commit."
    )]
    Create,
    #[error("The worktree folder already exists. Move it or use a different task name.")]
    Occupied,
    #[error("The task branch already exists. Inspect it in Git or choose a different task name.")]
    BranchExists,
    #[error("No saved project on this computer has the Git repository of this folder.")]
    NoProject,
    #[error(
        "Several saved projects share the Git repository of this folder. Keep one of them saved and try again."
    )]
    SeveralProjects,
    #[error("The task branch no longer points at the commit it started at.")]
    Committed,
    #[error(
        "Git could not remove the worktree. Check its lock and whether a program still uses the folder."
    )]
    Remove,
    #[error("Git could not delete the task branch. Inspect it in Git.")]
    BranchDelete,
    #[error("Git could not list the project's worktrees.")]
    List,
    #[error("The selected task worktree changed. Reopen Task worktrees and select it again.")]
    Selection,
    #[error("Git could not verify a clean checkout. Check the worktree with Git before retrying.")]
    Check,
    #[error(
        "The worktree has changes. Commit tracked changes or move untracked and ignored files out of the folder before retrying."
    )]
    Dirty,
    #[error(
        "Git index flags can hide changes. Inspect the worktree and clear assume-unchanged or skip-worktree flags before retrying."
    )]
    HiddenChanges,
    #[error(
        "Git could not safely verify the checkout. Inspect its clean filters and attributes before retrying."
    )]
    Policy(#[source] GitError),
    #[error(
        "Could not create a private recovery folder beside the checkout. Check folder permissions before retrying."
    )]
    RecoveryFolder,
    #[error(
        "Git could not finish removing the checkout. Check its lock and inspect {original} and the recovery folder {recovery} before retrying."
    )]
    RecoveryInterrupted {
        original: HostPath,
        recovery: HostPath,
    },
    #[error("Git did not finish the request. Refresh the worktree list before trying again.")]
    Execution(#[source] ExecError),
    #[error("The host is running too many commands. Nothing was changed. Try again.")]
    HostBusy,
    #[error("The host is not connected. Connect to it, then review the action again.")]
    HostOffline,
    #[error(
        "Git did not confirm the checkout. Inspect branch {branch} and folder {path} before retrying."
    )]
    Interrupted {
        branch: String,
        path: String,
        #[source]
        source: ExecError,
    },
}

use tauminus_domain::agent_orchestration::request::valid_task_name as task_name;

fn location(root: &HostPath, name: &str) -> Option<HostPath> {
    let repo = root.file_name()?;
    root.parent()?.join(&format!("{repo}-task-{name}")).ok()
}

/// The task checkout for `name` beside `root`, while nothing is at its path.
/// Callers check before taking the project-list lock when they can; Git's
/// registration pins the path absent again at dispatch.
async fn free_destination(
    root: &HostPath,
    name: &str,
    bound: &dyn BoundHostExec,
) -> Result<TaskWorktree, TaskWorktreeError> {
    if !task_name(name) {
        return Err(TaskWorktreeError::Name);
    }
    let path = location(root, name).ok_or(TaskWorktreeError::Repository)?;
    if !bound
        .path_absent(path.as_str())
        .await
        .map_err(TaskWorktreeError::Execution)?
    {
        return Err(TaskWorktreeError::Occupied);
    }
    Ok(TaskWorktree {
        branch: format!("task/{name}"),
        path,
        identity: None,
    })
}

impl Projects {
    /// Other directories that identify the Git worktree containing the selected local folder.
    pub async fn local_worktree_directories(
        &self,
        folder: &HostPath,
    ) -> Result<Vec<HostPath>, TaskWorktreeError> {
        let bound = self
            .exec
            .bind(&HostRef::Local, false)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        let bound = bound.as_ref();
        let mut directories = Vec::new();
        for parent in folder.ancestors().iter().rev() {
            if bound
                .path_absent(git_path(parent, ".git")?.as_str())
                .await
                .map_err(TaskWorktreeError::Execution)?
            {
                continue;
            }
            let mut pins = vec![directory_pin(bound, folder).await?];
            if parent != folder {
                pins.push(directory_pin(bound, parent).await?);
                directories.push(parent.clone());
            }
            let repo = worktree_repository(bound, parent, &pins, None).await?;
            if repo.common_dir != repo.git_dir {
                directories.push(repo.git_dir);
            }
            directories.push(repo.common_dir);
            break;
        }
        Ok(directories)
    }

    async fn local_task_root(
        &self,
        id: &ProjectId,
        expected_path: Option<&str>,
    ) -> Result<HostPath, TaskWorktreeError> {
        let project = self.find(id)?;
        if expected_path.is_some_and(|path| path != project.path.as_str()) {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        if project.host != HostRef::Local || id.is_home() {
            return Err(TaskWorktreeError::Repository);
        }
        let root = self
            .git(&project.host, &project.path)
            .await
            .filter(|git| git.confirmed && git.root == project.path)
            .ok_or(TaskWorktreeError::Repository)?;
        Ok(root.root)
    }

    /// Creates a task checkout for an agent working in `folder` on this computer: a new
    /// branch at that folder's commit, beside the one saved project of its repository.
    /// `digits` name it when no `name` is given. No setup command runs.
    pub async fn create_agent_worktree(
        &self,
        folder: &HostPath,
        name: Option<&str>,
        digits: &str,
    ) -> Result<AgentWorktree, TaskWorktreeError> {
        let name = name.unwrap_or(digits);
        if !task_name(name) {
            return Err(TaskWorktreeError::Name);
        }
        let bound = self
            .exec
            .bind(&HostRef::Local, false)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        let bound = bound.as_ref();
        let (project, common) = self.repository_project(folder, bound).await?;
        let root = self
            .local_task_root(&project.id, Some(project.path.as_str()))
            .await?;
        let pins = [
            directory_pin(bound, &root).await?,
            directory_pin(bound, &common).await?,
        ];
        let head = pinned_read(
            bound,
            folder,
            &["rev-parse", "--verify", "HEAD^{commit}"],
            256,
            &[],
        )
        .await
        .map_err(|_| TaskWorktreeError::Create)?;
        let base = object_id(&head.stdout)
            .ok_or(TaskWorktreeError::Create)?
            .to_owned();
        let tree = self
            .add_task_checkout(
                &project.id,
                &HostRef::Local,
                &root,
                (name, &base),
                &pins,
                bound,
            )
            .await?;
        Ok(AgentWorktree {
            project: project.id,
            tree,
            base,
        })
    }

    /// The one saved project of this computer that is a working tree of the repository
    /// `folder` is in, with that repository's common Git directory. Directories are compared
    /// by identity, because Git and the saved list may spell one differently.
    async fn repository_project(
        &self,
        folder: &HostPath,
        bound: &dyn BoundHostExec,
    ) -> Result<(Project, HostPath), TaskWorktreeError> {
        let common = common_directory(bound, folder)
            .await?
            .ok_or(TaskWorktreeError::NoProject)?;
        let repository = directory_identity(bound, &common).await?;
        self.refresh().await?;
        let mut found = None;
        for project in self.snapshot().iter() {
            // Only the root of a working tree has `.git`; a folder inside one is no match.
            let dot_git = git_path(&project.path, ".git")?;
            if project.host != HostRef::Local
                || !matches!(bound.path_absent(dot_git.as_str()).await, Ok(false))
            {
                continue;
            }
            let Some(other) = common_directory(bound, &project.path).await? else {
                continue;
            };
            if matches!(bound.dir_identity(other.as_str()).await, Ok(Some(id)) if id == repository)
                && found.replace(project.clone()).is_some()
            {
                return Err(TaskWorktreeError::SeveralProjects);
            }
        }
        Ok((found.ok_or(TaskWorktreeError::NoProject)?, common))
    }

    /// Removes an agent's checkout and then its branch, only if the agent left nothing in
    /// them: the same registered checkout, on its branch, at its first commit, with no
    /// changed, untracked or ignored file. Any doubt keeps both, and nothing is forced.
    pub async fn finish_agent_worktree(&self, worktree: &AgentWorktree) -> AgentWorktreeEnd {
        let branch = worktree.tree.branch.clone();
        match self.remove_agent_checkout(worktree).await {
            Ok(Ok(())) => AgentWorktreeEnd::Removed,
            Ok(Err(error)) => AgentWorktreeEnd::BranchLeft { branch, error },
            Err(why) => AgentWorktreeEnd::Kept {
                path: worktree.tree.path.clone(),
                branch,
                why,
            },
        }
    }

    /// The outer error left the branch in place. The inner one is from deleting it, after
    /// the checkout was removed.
    async fn remove_agent_checkout(
        &self,
        worktree: &AgentWorktree,
    ) -> Result<Result<(), TaskWorktreeError>, TaskWorktreeError> {
        let AgentWorktree {
            project: id,
            tree,
            base,
        } = worktree;
        // Without its identity, a new checkout at the same path and commit looks the same.
        let identity = tree
            .identity
            .as_deref()
            .ok_or(TaskWorktreeError::Selection)?;
        let root = self.local_task_root(id, None).await?;
        let checkout = selected_path(&root, &tree.branch, tree.path.as_str())?;
        let _writers = self.hold_task_project(id, &root).await?;
        let bound = self
            .exec
            .bind(&HostRef::Local, false)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        let bound = bound.as_ref();
        let (mut pins, _, _) = checkout_pins(bound, &root, &checkout, Some(identity)).await?;
        let repository =
            Self::verify_registered_checkout(bound, &root, &checkout, &tree.branch, &pins).await?;
        let shared = [
            directory_pin(bound, &root).await?,
            directory_pin(bound, &repository.common_dir).await?,
        ];
        pins.extend(shared.clone());
        pins.push(directory_pin(bound, &repository.git_dir).await?);
        pin_selected_head(
            bound,
            &checkout,
            &repository.git_dir,
            &tree.branch,
            &mut pins,
        )
        .await?;
        let head = pinned_read(
            bound,
            &checkout,
            &["rev-parse", "--verify", "HEAD^{commit}"],
            256,
            &pins,
        )
        .await?;
        if object_id(&head.stdout) != Some(base.as_str()) {
            return Err(TaskWorktreeError::Committed);
        }
        verify_index_flags(bound, &checkout, &pins).await?;
        let scope = ProjectScope {
            host: HostRef::Local,
            root: checkout.clone(),
        };
        if !GitChanges::new(Arc::clone(&self.exec))
            .task_checkout_is_clean(id, &scope, &pins)
            .await
            .map_err(TaskWorktreeError::Policy)?
        {
            return Err(TaskWorktreeError::Dirty);
        }

        let mut remove = crate::project_git::request(
            &root,
            &["worktree", "remove", "--", checkout.as_str()],
            16_384,
            Duration::from_secs(120),
        );
        // Git deletes what these name, so they are checked only up to dispatch.
        remove.dispatch_pins = pins;
        let removed = bound
            .run(remove)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        if removed.code != Some(0) {
            return Err(TaskWorktreeError::Remove);
        }
        // Naming the old commit keeps a branch that moved after the checks.
        let reference = format!("refs/heads/{}", tree.branch);
        let mut delete = crate::project_git::request(
            &root,
            &["update-ref", "-d", &reference, base],
            16_384,
            Duration::from_secs(15),
        );
        delete.dispatch_pins = shared.into();
        Ok(match bound.run(delete).await {
            Ok(output) if output.code == Some(0) => Ok(()),
            Ok(_) => Err(TaskWorktreeError::BranchDelete),
            Err(error) => Err(TaskWorktreeError::Execution(error)),
        })
    }

    /// Creates a new branch and sibling checkout without reusing an existing branch.
    pub async fn create_task_worktree(
        &self,
        id: &ProjectId,
        expected_path: &str,
        name: &str,
    ) -> Result<TaskWorktree, TaskWorktreeError> {
        self.create_task_worktree_checked(id, expected_path, name, &[])
            .await
    }

    async fn create_task_worktree_checked(
        &self,
        id: &ProjectId,
        expected_path: &str,
        name: &str,
        origin: &[PathPin],
    ) -> Result<TaskWorktree, TaskWorktreeError> {
        if !task_name(name) {
            return Err(TaskWorktreeError::Name);
        }
        let root = self.local_task_root(id, Some(expected_path)).await?;
        let bound = self
            .exec
            .bind(&HostRef::Local, false)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        self.add_task_checkout(
            id,
            &HostRef::Local,
            &root,
            (name, "HEAD"),
            origin,
            bound.as_ref(),
        )
        .await
    }

    async fn add_task_checkout(
        &self,
        id: &ProjectId,
        host: &HostRef,
        root: &HostPath,
        (name, start): (&str, &str),
        origin: &[PathPin],
        bound: &dyn BoundHostExec,
    ) -> Result<TaskWorktree, TaskWorktreeError> {
        // Other windows may save the project list while the destination is
        // checked; Git's dispatch pins it absent again under the lock below.
        let mut tree = free_destination(root, name, bound).await?;
        // Other windows have their own published snapshot. Keep their project-file
        // writers excluded from the authoritative read through Git's mutation.
        let (_writers, saved) = self
            .store
            .hold_project(id)
            .await
            .map_err(ProjectsError::from)?;
        if !saved.is_some_and(|project| project.host == *host && project.path == *root) {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        checkout::register(bound, root, &tree, start, origin).await?;
        tree.identity = task_agent_identity(bound, &tree.path).await;
        Ok(tree)
    }

    /// Pin the selected saved project to its live SSH connection and repository directories.
    async fn remote_task_source(
        &self,
        id: &ProjectId,
        expected_path: &str,
        host: &HostRef,
    ) -> Result<(Arc<dyn BoundHostExec>, HostPath, String, Vec<PathPin>), TaskWorktreeError> {
        let project = self.find(id)?;
        let HostRef::Saved(host_id) = host else {
            return Err(TaskWorktreeError::ProjectChanged);
        };
        if id.is_home() || project.host != *host || project.path.as_str() != expected_path {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        let bound = self
            .exec
            .bind(host, true)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        let generation = bound
            .ssh_connection_generation()
            .ok_or(TaskWorktreeError::ProjectChanged)?;
        let (source, pins) = setup::source_pins(bound.as_ref(), &project.path).await?;
        let identity = format!("{host_id}:{generation}:{source}");
        Ok((bound, project.path, identity, pins))
    }

    /// Review the saved host and the checkout on its current authenticated connection.
    pub async fn remote_worktree_source(
        &self,
        id: &ProjectId,
        expected_path: &str,
        host: &HostRef,
    ) -> Result<String, TaskWorktreeError> {
        Ok(self.remote_worktree_setup(id, expected_path, host).await?.0)
    }

    /// Create the reviewed SSH checkout without executing setup commands.
    pub async fn create_remote_task_worktree(
        &self,
        id: &ProjectId,
        expected_path: &str,
        host: &HostRef,
        name: &str,
        reviewed: &str,
    ) -> Result<TaskWorktree, TaskWorktreeError> {
        self.create_remote_with_setup(id, expected_path, host, name, reviewed, None)
            .await
            .map(|(tree, _)| tree)
    }

    /// Git's registered worktrees are the source of truth, including after restart.
    pub async fn task_worktrees(
        &self,
        id: &ProjectId,
    ) -> Result<Vec<TaskWorktree>, TaskWorktreeError> {
        let project = self.find(id)?;
        if matches!(project.host, HostRef::Saved(_)) {
            let (bound, root, _, pins) = self
                .remote_task_source(id, project.path.as_str(), &project.host)
                .await?;
            let output = pinned_read(
                bound.as_ref(),
                &root,
                &["worktree", "list", "--porcelain", "-z"],
                1024 * 1024,
                &pins,
            )
            .await?;
            let mut entries = registered_tasks(&root, &output.stdout);
            for entry in &mut entries {
                entry.identity = task_agent_identity(bound.as_ref(), &entry.path).await;
            }
            return Ok(entries);
        }
        let root = self.local_task_root(id, None).await?;
        let mut entries = self.task_worktrees_at(&root).await?;
        if !entries.is_empty() {
            let bound = self
                .exec
                .bind(&HostRef::Local, false)
                .await
                .map_err(TaskWorktreeError::Execution)?;
            for entry in &mut entries {
                entry.identity = checkout_identity(bound.as_ref(), &entry.path).await;
            }
        }
        Ok(entries)
    }

    async fn task_worktrees_at(
        &self,
        root: &HostPath,
    ) -> Result<Vec<TaskWorktree>, TaskWorktreeError> {
        let request = crate::project_git::request(
            root,
            &["worktree", "list", "--porcelain", "-z"],
            1024 * 1024,
            Duration::from_secs(15),
        );
        let output = self
            .exec
            .run(&HostRef::Local, request)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        if output.code != Some(0) || output.truncated {
            return Err(TaskWorktreeError::List);
        }
        Ok(registered_tasks(root, &output.stdout))
    }

    async fn hold_task_project(
        &self,
        id: &ProjectId,
        root: &HostPath,
    ) -> Result<StoreLock, TaskWorktreeError> {
        let (guard, saved) = self
            .store
            .hold_project(id)
            .await
            .map_err(ProjectsError::from)?;
        if !saved.is_some_and(|project| project.host == HostRef::Local && project.path == *root) {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        Ok(guard)
    }

    async fn verify_registered_checkout(
        bound: &dyn BoundHostExec,
        root: &HostPath,
        checkout: &HostPath,
        branch: &str,
        pins: &[PathPin],
    ) -> Result<WorktreeRepository, TaskWorktreeError> {
        let list = pinned_read(
            bound,
            root,
            &["worktree", "list", "--porcelain", "-z"],
            1024 * 1024,
            pins,
        )
        .await?;
        if !registered_tasks(root, &list.stdout)
            .iter()
            .any(|entry| entry.path == *checkout && entry.branch == branch)
        {
            return Err(TaskWorktreeError::Selection);
        }
        let root_repo = worktree_repository(bound, root, pins, None).await?;
        let head = format!("refs/heads/{branch}");
        let repository = worktree_repository(bound, checkout, pins, Some(&head)).await?;
        if root_repo.common_dir != repository.common_dir || root_repo.git_dir == repository.git_dir
        {
            return Err(TaskWorktreeError::Selection);
        }
        Ok(repository)
    }

    /// Keep the durable project selected until the native launcher has admitted the child.
    #[expect(
        clippy::too_many_lines,
        reason = "one admission: each check of the project, checkout and agent precedes the launch it guards"
    )]
    pub async fn task_agent_target(
        &self,
        id: &ProjectId,
        host: &HostRef,
        expected_root: &str,
        branch: &str,
        path: &str,
        identity: &str,
    ) -> Result<(StoreLock, crate::ports::TaskAgentPin), TaskWorktreeError> {
        let project = self.find(id)?;
        if project.host != *host || project.path.as_str() != expected_root || id.is_home() {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        let root = project.path;
        let checked = selected_path(&root, branch, path)?;
        let bound = self
            .exec
            .bind(host, true)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        let connection = bound.ssh_connection_generation();
        let posix_git = if root.family() == tauminus_domain::OsFamily::Posix {
            let argv = vec![
                "/usr/bin/env".into(),
                "-i".into(),
                "PATH=/usr/bin:/bin".into(),
                crate::ports::FORWARD_PATH_WORD.into(),
                "/bin/sh".into(),
                "-c".into(),
                include_str!("worktrees/task_git.sh").into(),
                "tauminus-git".into(),
                root.as_str().into(),
                checked.as_str().into(),
                "/usr/bin/git".into(),
                "/bin/git".into(),
                "/usr/local/bin/git".into(),
                "/opt/homebrew/bin/git".into(),
            ];
            let mut probe = crate::ports::ExecRequest::new(argv)
                .limited(8192, Duration::from_secs(10))
                .with_stderr(1024);
            probe.trusted_launch = true;
            probe.forward_path = true;
            let result = bound
                .run(probe)
                .await
                .map_err(TaskWorktreeError::Execution)?;
            let path = std::str::from_utf8(&result.stdout)
                .ok()
                .and_then(|s| s.strip_suffix('\n'))
                .filter(|p| {
                    complete_read(&result) && crate::ports::TaskAgentPin::valid_posix_git(p)
                })
                .ok_or(TaskWorktreeError::Check)?;
            Some(path.to_owned())
        } else {
            None
        };
        let local_identity = match (host, connection) {
            (HostRef::Local, None) => identity,
            (HostRef::Saved(_), Some(generation)) => {
                let (prefix, value) = identity
                    .split_once(':')
                    .ok_or(TaskWorktreeError::Selection)?;
                if prefix.parse::<u64>().ok() != Some(generation) {
                    return Err(TaskWorktreeError::Selection);
                }
                value
            }
            _ => return Err(TaskWorktreeError::Selection),
        };
        let (guard, saved) = self
            .store
            .hold_project(id)
            .await
            .map_err(ProjectsError::from)?;
        if !saved.is_some_and(|p| p.host == *host && p.path == root) {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        let (mut pins, directory, git_link) =
            checkout_pins(bound.as_ref(), &root, &checked, Some(local_identity)).await?;
        let repository =
            Self::verify_registered_checkout(bound.as_ref(), &root, &checked, branch, &pins)
                .await?;
        let git_dir = directory_identity(bound.as_ref(), &repository.git_dir).await?;
        let common_dir = directory_identity(bound.as_ref(), &repository.common_dir).await?;
        // Ask Git again with all of those identities pinned before passing them to the launcher.
        pins.push(PathPin::Dir {
            path: repository.git_dir.to_string(),
            id: git_dir,
        });
        pins.push(PathPin::Dir {
            path: repository.common_dir.to_string(),
            id: common_dir,
        });
        for name in ["gitdir", "commondir"] {
            let path = git_path(&repository.git_dir, name)?;
            pins.push(file_pin(
                &path,
                &inspect_git_file(bound.as_ref(), &path).await?,
            ));
        }
        pin_selected_head(
            bound.as_ref(),
            &checked,
            &repository.git_dir,
            branch,
            &mut pins,
        )
        .await?;
        let symbolic_head = format!("refs/heads/{branch}");
        if Self::verify_registered_checkout(bound.as_ref(), &root, &checked, branch, &pins).await?
            != repository
        {
            return Err(TaskWorktreeError::Selection);
        }
        Ok((
            guard,
            crate::ports::TaskAgentPin {
                posix_git,
                symbolic_head,
                directory,
                git_link,
                git_dir,
                common_dir,
                connection,
                registration: pins,
            },
        ))
    }

    /// Resolve a row for a reviewed write, on this computer or on the project's SSH host.
    /// A local project stays selected until the returned checkout is dropped. A saved
    /// host's write takes the project when it is queued, and the host must still be on
    /// the connection that listed the row.
    pub async fn task_checkout(
        &self,
        id: &ProjectId,
        expected_path: &str,
        branch: &str,
        path: &str,
        identity: &str,
    ) -> Result<TaskCheckout, TaskWorktreeError> {
        self.open_task_checkout(id, expected_path, branch, path, identity, true)
            .await
    }

    /// Resolve a row for inspection on the same live connection that listed it.
    pub async fn task_read_checkout(
        &self,
        id: &ProjectId,
        expected_path: &str,
        branch: &str,
        path: &str,
        identity: &str,
    ) -> Result<TaskCheckout, TaskWorktreeError> {
        self.open_task_checkout(id, expected_path, branch, path, identity, false)
            .await
    }

    async fn open_task_checkout(
        &self,
        id: &ProjectId,
        expected_path: &str,
        branch: &str,
        path: &str,
        identity: &str,
        hold: bool,
    ) -> Result<TaskCheckout, TaskWorktreeError> {
        let (guard, project) = if hold {
            let (guard, project) = self
                .store
                .hold_project(id)
                .await
                .map_err(ProjectsError::from)?;
            (Some(guard), project)
        } else {
            let list = self
                .store
                .read_committed()
                .await
                .map_err(ProjectsError::from)?;
            (None, list.get(id).cloned())
        };
        let saved = project
            .filter(|p| !id.is_home() && p.path.as_str() == expected_path)
            .ok_or(TaskWorktreeError::ProjectChanged)?;
        let root = saved.path;
        let host = saved.host;
        // SSH reads take many round trips. Release the project list for them; the
        // write takes the project again when its channel is queued.
        let guard = guard.filter(|_| host == HostRef::Local);
        let checkout = selected_path(&root, branch, path)?;
        let bound = self
            .exec
            .bind(&host, host != HostRef::Local)
            .await
            .map_err(|error| match (&host, error) {
                (_, error) if error.is_busy() => TaskWorktreeError::HostBusy,
                (HostRef::Saved(_), ExecError::Unreachable(_)) => TaskWorktreeError::HostOffline,
                (_, error) => TaskWorktreeError::Execution(error),
            })?;
        let native_identity = match (&host, bound.ssh_connection_generation()) {
            (HostRef::Local, None) => identity,
            (HostRef::Saved(_), Some(generation)) => identity
                .strip_prefix(&format!("{generation}:"))
                .ok_or(TaskWorktreeError::Selection)?,
            _ => return Err(TaskWorktreeError::Selection),
        };
        let (mut pins, _, _) =
            checkout_pins(bound.as_ref(), &root, &checkout, Some(native_identity)).await?;
        let repository = worktree_repository(bound.as_ref(), &checkout, &pins, None).await?;
        pins.push(directory_pin(bound.as_ref(), &repository.common_dir).await?);
        pins.push(directory_pin(bound.as_ref(), &repository.git_dir).await?);
        for name in ["gitdir", "commondir"] {
            let path = git_path(&repository.git_dir, name)?;
            pins.push(file_pin(
                &path,
                &inspect_git_file(bound.as_ref(), &path).await?,
            ));
        }
        pin_selected_head(
            bound.as_ref(),
            &checkout,
            &repository.git_dir,
            branch,
            &mut pins,
        )
        .await?;
        if Self::verify_registered_checkout(bound.as_ref(), &root, &checkout, branch, &pins).await?
            != repository
        {
            return Err(TaskWorktreeError::Selection);
        }
        Ok(TaskCheckout {
            project_guard: guard,
            store: Arc::clone(&self.store),
            project_root: root,
            bound: Arc::clone(&bound),
            identity: identity.to_owned(),
            git: GitChanges::new(Arc::new(SelectedExec {
                host: host.clone(),
                bound,
            })),
            project: id.clone(),
            scope: ProjectScope {
                host,
                root: checkout,
            },
            pins,
        })
    }

    /// Moves a clean task checkout to a detached recovery worktree.
    pub async fn remove_task_worktree(
        &self,
        id: &ProjectId,
        expected_path: &str,
        branch: &str,
        path: &str,
        filesystem: Arc<dyn ProjectFs>,
        recovery_nonce: u128,
    ) -> Result<HostPath, TaskWorktreeError> {
        let root = self.local_task_root(id, Some(expected_path)).await?;
        let checkout = selected_path(&root, branch, path)?;
        let _writers = self.hold_task_project(id, &root).await?;
        let bound = self
            .exec
            .bind(&HostRef::Local, false)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        let (mut pins, checkout_id, _) =
            checkout_pins(bound.as_ref(), &root, &checkout, None).await?;
        let repository =
            Self::verify_registered_checkout(bound.as_ref(), &root, &checkout, branch, &pins)
                .await?;
        let head = format!("refs/heads/{branch}");
        let repository_pins = [
            directory_pin(bound.as_ref(), &repository.common_dir).await?,
            directory_pin(bound.as_ref(), &repository.git_dir).await?,
        ];
        pins.extend(repository_pins.clone());
        verify_index_flags(bound.as_ref(), &checkout, &pins).await?;
        let scope = ProjectScope {
            host: HostRef::Local,
            root: checkout.clone(),
        };
        let git = GitChanges::new(Arc::clone(&self.exec));
        if !git
            .task_checkout_is_clean(id, &scope, &pins)
            .await
            .map_err(TaskWorktreeError::Policy)?
        {
            return Err(TaskWorktreeError::Dirty);
        }
        pins.push(selected_head_pin(bound.as_ref(), &repository.git_dir, &head).await?);
        let recovery =
            WorktreeRecovery::prepare(filesystem, &checkout, bound.as_ref(), recovery_nonce)
                .await?;
        recovery
            .relocate(bound.as_ref(), &root, &checkout, &repository.git_dir, pins)
            .await?;
        recovery
            .detach(
                bound.as_ref(),
                checkout_id,
                &repository,
                &head,
                repository_pins,
            )
            .await
            .map_err(|_| recovery.interrupted(&checkout))?;
        Ok(recovery.saved)
    }
}

struct WorktreeRecovery {
    folder_pin: PathPin,
    saved: HostPath,
}

impl WorktreeRecovery {
    async fn prepare(
        filesystem: Arc<dyn ProjectFs>,
        checkout: &HostPath,
        bound: &dyn BoundHostExec,
        nonce: u128,
    ) -> Result<Self, TaskWorktreeError> {
        let parent = checkout.parent().ok_or(TaskWorktreeError::RecoveryFolder)?;
        let folder = parent
            .join(&format!(".tauminus-recovery-{nonce:032x}"))
            .map_err(|_| TaskWorktreeError::RecoveryFolder)?;
        let saved = folder
            .join("checkout")
            .map_err(|_| TaskWorktreeError::RecoveryFolder)?;
        let parent_fs = filesystem
            .bind_root(parent.as_str())
            .await
            .map_err(|_| TaskWorktreeError::RecoveryFolder)?;
        parent_fs
            .mkdir_with_mode(folder.as_str(), 0o700)
            .await
            .map_err(|_| TaskWorktreeError::RecoveryFolder)?;
        let folder_pin = directory_pin(bound, &folder)
            .await
            .map_err(|_| TaskWorktreeError::RecoveryFolder)?;
        Ok(Self { folder_pin, saved })
    }

    fn interrupted(&self, checkout: &HostPath) -> TaskWorktreeError {
        TaskWorktreeError::RecoveryInterrupted {
            original: checkout.clone(),
            recovery: self.saved.clone(),
        }
    }

    async fn relocate(
        &self,
        bound: &dyn BoundHostExec,
        root: &HostPath,
        checkout: &HostPath,
        git_dir: &HostPath,
        mut pins: Vec<PathPin>,
    ) -> Result<(), TaskWorktreeError> {
        let mut relocate = crate::project_git::request(
            root,
            &[
                "worktree",
                "move",
                "--",
                checkout.as_str(),
                self.saved.as_str(),
            ],
            16_384,
            Duration::from_secs(120),
        );
        pins.extend([
            self.folder_pin.clone(),
            PathPin::Absent {
                path: self.saved.as_str().to_owned(),
            },
        ]);
        relocate.dispatch_pins = pins;
        let moved = bound
            .run_worktree_move(relocate, git_dir.as_str().to_owned())
            .await
            .map_err(|error| match error {
                ExecError::ScopeChanged(_) => TaskWorktreeError::Selection,
                _ => self.interrupted(checkout),
            })?;
        if moved.code != Some(0) {
            return Err(self.interrupted(checkout));
        }
        Ok(())
    }

    async fn detach(
        &self,
        bound: &dyn BoundHostExec,
        checkout_id: DirIdentity,
        repository: &WorktreeRepository,
        head: &str,
        repository_pins: [PathPin; 2],
    ) -> Result<(), TaskWorktreeError> {
        let link = git_path(&self.saved, ".git")?;
        let mut pins = Vec::from(repository_pins);
        pins.extend([
            self.folder_pin.clone(),
            PathPin::Dir {
                path: self.saved.as_str().to_owned(),
                id: checkout_id,
            },
            file_pin(&link, &inspect_git_file(bound, &link).await?),
        ]);
        if worktree_repository(bound, &self.saved, &pins, Some(head)).await? != *repository {
            return Err(TaskWorktreeError::Selection);
        }
        pins.push(selected_head_pin(bound, &repository.git_dir, head).await?);
        let tip = pinned_read(
            bound,
            &self.saved,
            &["rev-parse", "--verify", "HEAD^{commit}"],
            256,
            &pins,
        )
        .await?;
        let oid = object_id(&tip.stdout).ok_or(TaskWorktreeError::Selection)?;

        // Detach only this checkout's HEAD. Keeping its registration preserves
        // the index, including stage-only writes, and reserves its Git directory.
        let mut detach = crate::project_git::request(
            &self.saved,
            &[
                "--git-dir",
                repository.git_dir.as_str(),
                "--work-tree",
                self.saved.as_str(),
                "update-ref",
                "--no-deref",
                "HEAD",
                oid,
                oid,
            ],
            16_384,
            Duration::from_secs(15),
        );
        detach.dispatch_pins = pins;
        let result = bound
            .run(detach)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        if !complete_read(&result) {
            return Err(TaskWorktreeError::Check);
        }
        Ok(())
    }
}

/// A full object id as `rev-parse` prints it. Only that may become a Git argument.
fn object_id(stdout: &[u8]) -> Option<&str> {
    let id = std::str::from_utf8(stdout)
        .ok()?
        .trim_end_matches(['\r', '\n']);
    (matches!(id.len(), 40 | 64) && id.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(id)
}

/// The common Git directory of the repository `folder` is in, or `None` when Git finds none.
async fn common_directory(
    bound: &dyn BoundHostExec,
    folder: &HostPath,
) -> Result<Option<HostPath>, TaskWorktreeError> {
    let request = crate::project_git::request(
        folder,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
        16_384,
        Duration::from_secs(15),
    );
    let output = bound.run(request).await.map_err(exec_failure)?;
    Ok(std::str::from_utf8(&output.stdout)
        .ok()
        .filter(|_| output.code == Some(0) && !output.truncated)
        .and_then(|text| text.lines().next())
        .and_then(|line| super::parse_root(folder.family(), line)))
}

/// A busy SSH connection refused the command before the host ran it. Report that
/// separately so the caller knows nothing changed and can try again.
fn exec_failure(error: ExecError) -> TaskWorktreeError {
    if error.is_busy() {
        TaskWorktreeError::HostBusy
    } else {
        TaskWorktreeError::Execution(error)
    }
}

/// Keep a busy refusal distinct from a changed selection.
fn or_busy<T>(
    result: Result<Option<T>, ExecError>,
    otherwise: TaskWorktreeError,
) -> Result<T, TaskWorktreeError> {
    match result {
        Ok(Some(value)) => Ok(value),
        Err(error) if error.is_busy() => Err(TaskWorktreeError::HostBusy),
        _ => Err(otherwise),
    }
}

fn selected_path(root: &HostPath, branch: &str, path: &str) -> Result<HostPath, TaskWorktreeError> {
    branch
        .strip_prefix("task/")
        .filter(|name| task_name(name))
        .and_then(|name| location(root, name))
        .filter(|checkout| super::parse_root(root.family(), path).as_ref() == Some(checkout))
        .ok_or(TaskWorktreeError::Selection)
}

async fn task_agent_identity(bound: &dyn BoundHostExec, checkout: &HostPath) -> Option<String> {
    let identity = checkout_identity(bound, checkout).await?;
    Some(match bound.ssh_connection_generation() {
        Some(generation) => format!("{generation}:{identity}"),
        None => identity,
    })
}

async fn checkout_identity(bound: &dyn BoundHostExec, checkout: &HostPath) -> Option<String> {
    checked_identity(bound, checkout).await.ok()
}

/// The checkout's identity, or why it could not be read, keeping a busy host distinct.
async fn checked_identity(
    bound: &dyn BoundHostExec,
    checkout: &HostPath,
) -> Result<String, TaskWorktreeError> {
    let directory = directory_identity(bound, checkout).await?;
    let link = git_path(checkout, ".git")?;
    let file = inspect_git_file(bound, &link).await?;
    Ok(selection_identity(directory, &file))
}

fn selection_identity(directory: DirIdentity, link: &PinnedFile) -> String {
    let generation = link
        .generation
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos());
    format!(
        "{:x}-{:x}-{:x}-{:x}-{generation:x}-{}",
        directory.device,
        directory.inode,
        link.id.device,
        link.id.inode,
        sha256_hex(&link.bytes)
    )
}

fn head_line(file: &PinnedFile) -> Option<&[u8]> {
    file.bytes
        .strip_suffix(b"\n")
        .map(|s| s.strip_suffix(b"\r").unwrap_or(s))
}

async fn selected_head_pin(
    bound: &dyn BoundHostExec,
    git_dir: &HostPath,
    head: &str,
) -> Result<PathPin, TaskWorktreeError> {
    let path = git_path(git_dir, "HEAD")?;
    let file = inspect_git_file(bound, &path).await?;
    if head_line(&file) != Some(format!("ref: {head}").as_bytes()) {
        return Err(TaskWorktreeError::Selection);
    }
    Ok(file_pin(&path, &file))
}

async fn pin_selected_head(
    bound: &dyn BoundHostExec,
    checkout: &HostPath,
    git_dir: &HostPath,
    branch: &str,
    pins: &mut Vec<PathPin>,
) -> Result<(), TaskWorktreeError> {
    let head_path = git_path(git_dir, "HEAD")?;
    let head_file = inspect_git_file(bound, &head_path).await?;
    let line = head_line(&head_file);
    pins.push(file_pin(&head_path, &head_file));
    if line == Some(format!("ref: refs/heads/{branch}").as_bytes()) {
        return Ok(());
    }
    if line != Some(b"ref: refs/heads/.invalid") {
        return Err(TaskWorktreeError::Selection);
    }
    let format = pinned_read(
        bound,
        checkout,
        &["rev-parse", "--show-ref-format"],
        64,
        pins,
    )
    .await?;
    if format
        .stdout
        .strip_suffix(b"\n")
        .map(|s| s.strip_suffix(b"\r").unwrap_or(s))
        != Some(b"reftable")
    {
        return Err(TaskWorktreeError::Selection);
    }
    // Git publishes immutable ref tables by replacing this worktree's stack list.
    // The caller reads the actual branch again with the list pinned.
    let stack = git_path(git_dir, "reftable")?;
    pins.push(directory_pin(bound, &stack).await?);
    let list = git_path(&stack, "tables.list")?;
    pins.push(file_pin(&list, &inspect_git_file(bound, &list).await?));
    Ok(())
}

async fn checkout_pins(
    bound: &dyn BoundHostExec,
    root: &HostPath,
    checkout: &HostPath,
    expected_identity: Option<&str>,
) -> Result<(Vec<PathPin>, DirIdentity, DirIdentity), TaskWorktreeError> {
    let checkout_id = directory_identity(bound, checkout).await?;
    let link = git_path(checkout, ".git")?;
    let file = inspect_git_file(bound, &link).await?;
    if expected_identity.is_some_and(|id| id != selection_identity(checkout_id, &file)) {
        return Err(TaskWorktreeError::Selection);
    }
    let pins = vec![
        directory_pin(bound, root).await?,
        PathPin::Dir {
            path: checkout.as_str().to_owned(),
            id: checkout_id,
        },
        file_pin(&link, &file),
    ];
    Ok((pins, checkout_id, file.id))
}

fn git_path(dir: &HostPath, name: &str) -> Result<HostPath, TaskWorktreeError> {
    dir.join(name).map_err(|_| TaskWorktreeError::Selection)
}

async fn inspect_git_file(
    bound: &dyn BoundHostExec,
    path: &HostPath,
) -> Result<PinnedFile, TaskWorktreeError> {
    or_busy(
        bound.inspect_file(path.as_str()).await,
        TaskWorktreeError::Selection,
    )
}

fn file_pin(path: &HostPath, file: &PinnedFile) -> PathPin {
    PathPin::FileSnapshot {
        path: path.as_str().to_owned(),
        id: file.id,
        sha256: sha256_hex(&file.bytes),
    }
}

async fn directory_pin(
    bound: &dyn BoundHostExec,
    path: &HostPath,
) -> Result<PathPin, TaskWorktreeError> {
    Ok(PathPin::Dir {
        path: path.as_str().to_owned(),
        id: directory_identity(bound, path).await?,
    })
}

async fn directory_identity(
    bound: &dyn BoundHostExec,
    path: &HostPath,
) -> Result<DirIdentity, TaskWorktreeError> {
    or_busy(
        bound.dir_identity(path.as_str()).await,
        TaskWorktreeError::Selection,
    )
}

#[derive(PartialEq, Eq)]
struct WorktreeRepository {
    common_dir: HostPath,
    git_dir: HostPath,
}

async fn worktree_repository(
    bound: &dyn BoundHostExec,
    checkout: &HostPath,
    pins: &[PathPin],
    expected_head: Option<&str>,
) -> Result<WorktreeRepository, TaskWorktreeError> {
    let mut args = vec![
        "rev-parse",
        "--path-format=absolute",
        "--show-toplevel",
        "--git-common-dir",
        "--absolute-git-dir",
    ];
    if expected_head.is_some() {
        args.extend(["--symbolic-full-name", "HEAD"]);
    }
    let output = pinned_read(bound, checkout, &args, 16_384, pins)
        .await
        .map_err(|error| match error {
            TaskWorktreeError::HostBusy => error,
            _ => TaskWorktreeError::Selection,
        })?;
    let mut lines = std::str::from_utf8(&output.stdout)
        .map_err(|_| TaskWorktreeError::Selection)?
        .lines();
    let parse = |line| super::parse_root(checkout.family(), line);
    let root = lines.next().and_then(parse);
    let common = lines.next().and_then(parse);
    let git_dir = lines.next().and_then(parse);
    if root.as_ref() != Some(checkout) || lines.next() != expected_head || lines.next().is_some() {
        return Err(TaskWorktreeError::Selection);
    }
    Ok(WorktreeRepository {
        common_dir: common.ok_or(TaskWorktreeError::Selection)?,
        git_dir: git_dir.ok_or(TaskWorktreeError::Selection)?,
    })
}

async fn verify_index_flags(
    bound: &dyn BoundHostExec,
    checkout: &HostPath,
    pins: &[PathPin],
) -> Result<(), TaskWorktreeError> {
    // Status and unforced removal can both miss changes to paths marked with
    // these index flags. Refuse to remove when Git may be hiding a change.
    let index = pinned_read(
        bound,
        checkout,
        &["ls-files", "-v", "-z"],
        8 * 1024 * 1024,
        pins,
    )
    .await?;
    if !index.stdout.is_empty() {
        let records = index
            .stdout
            .strip_suffix(&[0])
            .ok_or(TaskWorktreeError::Check)?;
        for record in records.split(|&b| b == 0) {
            let [tag, b' ', _, ..] = record else {
                return Err(TaskWorktreeError::Check);
            };
            if *tag == b'S' || tag.is_ascii_lowercase() {
                return Err(TaskWorktreeError::HiddenChanges);
            }
        }
    }
    Ok(())
}

async fn pinned_read(
    bound: &dyn BoundHostExec,
    path: &HostPath,
    args: &[&str],
    cap: usize,
    pins: &[PathPin],
) -> Result<ExecOutput, TaskWorktreeError> {
    let mut request =
        crate::project_git::request(path, args, cap, Duration::from_secs(15)).with_stderr(4096);
    request.pins = pins.to_vec();
    let output = bound.run(request).await.map_err(|error| {
        if error.is_busy() {
            TaskWorktreeError::HostBusy
        } else {
            TaskWorktreeError::Check
        }
    })?;
    if !complete_read(&output) {
        return Err(TaskWorktreeError::Check);
    }
    Ok(output)
}

fn complete_read(output: &ExecOutput) -> bool {
    output.code == Some(0)
        && !output.truncated
        && !output.stopped_at_cap
        && output.post_pin_error.is_none()
        && output.stderr.is_empty()
}

fn registered_tasks(root: &HostPath, output: &[u8]) -> Vec<TaskWorktree> {
    let mut path = None;
    let mut trees = Vec::new();
    for raw in output.split(|byte| *byte == 0) {
        if raw.is_empty() {
            path = None;
        } else if let Some(folder) = raw.strip_prefix(b"worktree ") {
            path = std::str::from_utf8(folder)
                .ok()
                .and_then(|p| super::parse_root(root.family(), p));
        } else if let Some(branch) = raw.strip_prefix(b"branch refs/heads/task/") {
            let Some(name) = std::str::from_utf8(branch)
                .ok()
                .filter(|name| task_name(name))
            else {
                continue;
            };
            if let Some(path) = path
                .take()
                .filter(|p| location(root, name).as_ref() == Some(p))
            {
                trees.push(TaskWorktree {
                    branch: format!("task/{name}"),
                    path,
                    identity: None,
                });
            }
        }
    }
    trees
}

#[cfg(test)]
mod tests {
    use super::*;

    use tauminus_domain::OsFamily;

    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a synchronous test, with no async runtime to block"
    )]
    fn task_git_uses_the_physical_installation_from_absolute_host_path_entries() {
        use std::os::unix::fs::PermissionsExt as _;
        use std::os::unix::fs::symlink;
        use std::process::Command;

        let scratch = tempfile::tempdir().unwrap();
        let relative = scratch.path().join("relative");
        let installation = scratch.path().join("private tools");
        std::fs::create_dir(&relative).unwrap();
        std::fs::create_dir(&installation).unwrap();
        symlink("/bin/sh", relative.join("git")).unwrap();
        let git = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join("git"))
            .find(|path| path.is_file())
            .unwrap()
            .canonicalize()
            .unwrap();
        symlink(&git, installation.join("git")).unwrap();
        let select = |path: &str, defaults: &[&std::path::Path]| {
            Command::new("/bin/sh")
                .args(["-c", include_str!("worktrees/task_git.sh"), "tauminus-git"])
                .arg(scratch.path())
                .arg(&relative)
                .args(defaults)
                .env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("TAUMINUS_OLDPATH", path)
                .current_dir(scratch.path())
                .output()
                .unwrap()
        };
        let fallback = relative.join("git");
        let selected = select(
            &format!(":relative:{}", installation.display()),
            &[&fallback],
        );
        assert!(selected.status.success(), "{selected:?}");
        assert_eq!(selected.stdout, format!("{}\n", git.display()).as_bytes());
        let refused = select("relative::.", &[]);
        assert_eq!(refused.status.code(), Some(1));
        assert_eq!(refused.stdout, b"");

        let fallback_only = select("relative::.", &[&fallback]);
        assert!(fallback_only.status.success());
        assert_eq!(
            fallback_only.stdout,
            format!("{}\n", std::fs::canonicalize("/bin/sh").unwrap().display()).as_bytes()
        );

        // A default location can also be an alias into a checkout. Check the target.
        std::fs::create_dir(scratch.path().join(".git")).unwrap();
        let tool = scratch.path().join("fixture-git");
        std::fs::write(&tool, b"#!/bin/sh\nexit 0\n").unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        let alias = scratch.path().join("default-git");
        symlink(&tool, &alias).unwrap();
        let refused = select("", &[&alias]);
        assert_eq!(refused.status.code(), Some(1));
        assert_eq!(refused.stdout, b"");
    }

    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "a synchronous test, with no async runtime to block"
    )]
    fn task_git_distinguishes_the_homebrew_keg_from_the_selected_checkout() {
        let scratch = tempfile::tempdir().unwrap();
        let result = std::process::Command::new("/bin/sh")
            .args([
                "-c",
                include_str!("worktrees/task_git_homebrew_test.sh"),
                "fixture",
            ])
            .arg(scratch.path())
            .arg(include_str!("worktrees/task_git.sh"))
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
    }

    #[test]
    fn discovers_task_worktrees_from_git_for_windows_porcelain() {
        let root = HostPath::parse(OsFamily::Windows, "C:/Work/notes").unwrap();
        let data = b"worktree /c/Work/notes\0branch refs/heads/main\0\0worktree /c/Work/notes-task-review\0branch refs/heads/task/review\0\0worktree /d/elsewhere\0branch refs/heads/task/other\0\0";
        assert_eq!(
            registered_tasks(&root, data),
            [TaskWorktree {
                identity: None,
                branch: "task/review".into(),
                path: HostPath::parse(OsFamily::Windows, "C:/Work/notes-task-review").unwrap(),
            }]
        );
    }
}
