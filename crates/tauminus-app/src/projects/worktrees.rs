// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

mod checkout;
mod remote;

use std::sync::Arc;
use std::time::Duration;

use tauminus_domain::agent_orchestration::OrchestrationDirectory;
use tauminus_domain::{
    HostPath, HostRef, OrchestrationError, Project, ProjectId, SessionKey, WorktreeCreateRequest,
};
use thiserror::Error;

use super::{Projects, ProjectsError};
use crate::ProjectScope;
use crate::agents::OrchestrationStart;
use crate::git_changes::{GitChanges, GitError};
use crate::ports::{
    BoundHostExec, DirIdentity, ExecError, ExecOutput, PathPin, PinnedFile, ProjectFs,
    ProjectStore, SshConnection, StoreLock, sha256_hex,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktree {
    pub branch: String,
    pub path: HostPath,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrchestratedTaskWorktree {
    pub worktree: TaskWorktree,
    pub authorized_setup_commands: Vec<String>,
}

/// The committed project whose checkout and policy were inspected.
pub(crate) struct SavedProjectBinding {
    store: Arc<dyn ProjectStore>,
    id: ProjectId,
    name: tauminus_domain::Label,
    scope: ProjectScope,
}

impl SavedProjectBinding {
    pub(crate) fn new(store: Arc<dyn ProjectStore>, project: &Project) -> Self {
        Self {
            store,
            id: project.id.clone(),
            name: project.name.clone(),
            scope: ProjectScope {
                host: project.host.clone(),
                root: project.path.clone(),
            },
        }
    }

    /// Exclude project edits from the authoritative recheck through mutation admission.
    pub(crate) async fn hold(&self) -> Result<StoreLock, TaskWorktreeError> {
        let (writers, saved) = self
            .store
            .hold_project(&self.id)
            .await
            .map_err(ProjectsError::from)?;
        if !saved.is_some_and(|project| {
            project.host == self.scope.host && project.path == self.scope.root
        }) {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        Ok(writers)
    }
}

impl PartialEq for SavedProjectBinding {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.store, &other.store) && self.id == other.id && self.scope == other.scope
    }
}

impl Eq for SavedProjectBinding {}

/// The selected checkout and the identities needed to revalidate it at dispatch.
pub struct OrchestrationCheckout {
    pub path: HostPath,
    pub pins: Vec<PathPin>,
    pub policy: OrchestrationStart,
    project: Arc<SavedProjectBinding>,
    root_directories: Vec<OrchestrationDirectory>,
    host: Arc<dyn BoundHostExec>,
}

struct OriginalCheckout<'a> {
    root: &'a str,
    login: &'a str,
    connection: &'a Arc<dyn SshConnection>,
}

impl<'a> OriginalCheckout<'a> {
    fn new(
        directories: &'a [OrchestrationDirectory],
        login: Option<&'a str>,
        connection: Option<&'a Arc<dyn SshConnection>>,
    ) -> Result<Self, OrchestrationError> {
        Ok(Self {
            connection: connection.ok_or(OrchestrationError::NotAuthorized)?,
            login: login.ok_or(OrchestrationError::CrossHostDenied)?,
            root: &directories
                .first()
                .ok_or(OrchestrationError::CrossProjectDenied)?
                .path,
        })
    }
}

impl OrchestrationCheckout {
    /// Label from the committed project that supplied this checkout.
    #[must_use]
    pub fn project_name(&self) -> &str {
        self.project.name.as_str()
    }

    /// Moves the filesystem pins and the saved project binding to the launcher.
    pub fn take_checked_checkout(&mut self) -> crate::ports::CheckedAgentCheckout {
        crate::ports::CheckedAgentCheckout::new(
            std::mem::take(&mut self.pins),
            self.host.ssh_connection(),
            self.host.ssh_binding().map(str::to_owned),
            Arc::clone(&self.project),
            self.root_directories.clone(),
        )
    }
}

impl std::fmt::Debug for OrchestrationCheckout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OrchestrationCheckout")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Error)]
pub enum TaskWorktreeError {
    #[error(transparent)]
    Project(#[from] ProjectsError),
    #[error(transparent)]
    Orchestration(#[from] OrchestrationError),
    #[error("Choose a local project whose folder is the root of a Git working tree.")]
    Repository,
    #[error("The project folder changed. Reopen Task worktrees to review the new location.")]
    ProjectChanged,
    #[error(
        "Use a task name of 1 to 64 letters, digits, hyphens or underscores, starting with a letter or digit."
    )]
    Name,
    #[error(
        "Git could not create the worktree. Check that the branch and folder are available and that the project has a commit."
    )]
    Create,
    #[error("The worktree folder already exists. Move it or use a different task name.")]
    Occupied,
    #[error("The task branch already exists. Inspect it in Git or choose a different task name.")]
    BranchExists,
    #[error(
        "Agent worktree creation requires project Git configuration without external checkout filters or included config files."
    )]
    CheckoutConfig,
    #[error("Git could not populate the working files and index.")]
    CheckoutFiles,
    #[error(
        "Git registered {branch} at {path}. Inspect the checkout and its index before retrying. {source}"
    )]
    CheckoutIncomplete {
        branch: String,
        path: String,
        #[source]
        source: Box<TaskWorktreeError>,
    },
    #[error("Git could not list the project's worktrees.")]
    List,
    #[error("The selected task worktree changed. Reopen Task worktrees and select it again.")]
    Selection,
    #[error("The reviewed setup commands changed. Review the checkout again.")]
    SetupChanged,
    #[error("Setup command {command} {reason}")]
    SetupFailed { command: usize, reason: String },
    #[error("Worktree {branch} was created in {path}. Setup stopped: {reason}")]
    CreatedSetup {
        branch: String,
        path: HostPath,
        reason: String,
    },
    #[error("The project's orchestration settings are invalid.")]
    OrchestrationPolicy,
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

/// Read only the shared local config of the saved project, with includes disabled.
async fn orchestration_policy(
    bound: &dyn BoundHostExec,
    root: &HostPath,
    pins: &[PathPin],
) -> Result<OrchestrationStart, TaskWorktreeError> {
    let mut request = crate::project_git::request(
        root,
        &[
            "config",
            "--local",
            "--no-includes",
            "--null",
            "--get-regexp",
            "^tauminus\\.worktreesetup$",
        ],
        16 * 1024,
        Duration::from_secs(10),
    )
    .with_stderr(1024);
    request.pins = pins.to_vec();
    let output = bound
        .run(request)
        .await
        .map_err(TaskWorktreeError::Execution)?;
    if output.truncated
        || output.stopped_at_cap
        || output.post_pin_error.is_some()
        || !output.stderr.is_empty()
    {
        return Err(TaskWorktreeError::OrchestrationPolicy);
    }
    if output.code == Some(1) && output.stdout.is_empty() {
        return Ok(OrchestrationStart::default());
    }
    if output.code != Some(0) {
        return Err(TaskWorktreeError::OrchestrationPolicy);
    }
    let records = std::str::from_utf8(&output.stdout)
        .ok()
        .and_then(|s| s.strip_suffix('\0'))
        .ok_or(TaskWorktreeError::OrchestrationPolicy)?;
    let mut policy = OrchestrationStart::default();
    for record in records.split('\0') {
        let (key, value) = record
            .split_once('\n')
            .ok_or(TaskWorktreeError::OrchestrationPolicy)?;
        match key {
            "tauminus.worktreesetup" if policy.setup_commands.len() < 8 => {
                let argv: Vec<String> = serde_json::from_str(value)
                    .map_err(|_| TaskWorktreeError::OrchestrationPolicy)?;
                if argv.len() > 32
                    || argv
                        .iter()
                        .any(|arg| arg.len() > 4096 || arg.chars().any(char::is_control))
                    || argv
                        .first()
                        .is_none_or(|program| HostPath::parse(root.family(), program).is_err())
                {
                    return Err(TaskWorktreeError::OrchestrationPolicy);
                }
                policy.setup_commands.push(value.to_owned());
            }
            _ => return Err(TaskWorktreeError::OrchestrationPolicy),
        }
    }
    Ok(policy)
}

impl Projects {
    /// Resolve the saved folder or one of its registered checkouts and read the project policy.
    pub async fn orchestration_checkout(
        &self,
        id: &ProjectId,
        host: &HostRef,
        folder: Option<&str>,
    ) -> Result<OrchestrationCheckout, TaskWorktreeError> {
        self.orchestration_checkout_on(id, host, folder, None, true)
            .await
    }

    /// Recheck the checkout the user reviewed before passing its pins to the launcher.
    pub async fn recheck_reviewed_checkout(
        &self,
        reviewed: &mut OrchestrationCheckout,
    ) -> Result<crate::ports::CheckedAgentCheckout, TaskWorktreeError> {
        let project = &reviewed.project;
        let connection = reviewed.host.ssh_connection();
        let original = match project.scope.host {
            HostRef::Saved(_) => Some(OriginalCheckout::new(
                &reviewed.root_directories,
                reviewed.policy.host_binding.as_deref(),
                connection.as_ref(),
            )?),
            HostRef::Local => None,
        };
        let mut current = self
            .orchestration_checkout_on(
                &project.id,
                &project.scope.host,
                Some(reviewed.path.as_str()),
                original,
                true,
            )
            .await?;
        if reviewed.policy != current.policy {
            return Err(TaskWorktreeError::SetupChanged);
        }
        let checked = current.take_checked_checkout();
        if reviewed.path != current.path
            || reviewed.project_name() != current.project_name()
            || reviewed.take_checked_checkout() != checked
        {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        Ok(checked)
    }

    /// Resolve a worker's checkout on the connection that registered its parent.
    pub async fn received_worker_checkout(
        &self,
        agents: &crate::agents::AgentSessions,
        request: &crate::agents::run_requests::RunRequest,
    ) -> Result<OrchestrationCheckout, TaskWorktreeError> {
        if !matches!(
            request.operation(),
            crate::agents::run_requests::RunOperation::StartWorker { .. }
        ) {
            return Err(OrchestrationError::NotAuthorized.into());
        }
        let caller = request.caller();
        let (grant, folder) = caller.checkout_scope(agents)?;
        let original = match grant.host_id {
            HostRef::Saved(_) => Some(OriginalCheckout::new(
                &grant.root_directories,
                grant.host_binding.as_deref(),
                caller.ssh_connection(),
            )?),
            HostRef::Local => None,
        };
        self.orchestration_checkout_on(
            &grant.project_id,
            &grant.host_id,
            folder.as_deref(),
            original,
            true,
        )
        .await
    }

    async fn orchestration_checkout_on(
        &self,
        id: &ProjectId,
        host: &HostRef,
        folder: Option<&str>,
        original: Option<OriginalCheckout<'_>>,
        read_policy: bool,
    ) -> Result<OrchestrationCheckout, TaskWorktreeError> {
        if id.is_home() {
            return Err(OrchestrationError::MissingProject.into());
        }
        let saved = self
            .store
            .read_committed()
            .await
            .map_err(ProjectsError::from)?;
        let project = saved
            .get(id)
            .ok_or(OrchestrationError::CrossProjectDenied)?;
        if project.host != *host {
            return Err(OrchestrationError::CrossHostDenied.into());
        }
        if let Some(original) = &original
            && original.root != project.path.as_str()
        {
            return Err(OrchestrationError::CrossProjectDenied.into());
        }
        let binding = Arc::new(SavedProjectBinding::new(Arc::clone(&self.store), project));
        drop(saved);
        let root = &binding.scope.root;
        let selected = folder
            .map(|path| HostPath::parse(root.family(), path))
            .transpose()
            .map_err(|_| OrchestrationError::CrossProjectDenied)?
            .unwrap_or_else(|| root.clone());
        let bound = self
            .exec
            .bind(host, true)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        if matches!(host, HostRef::Saved(_)) && bound.ssh_binding().is_none() {
            return Err(OrchestrationError::CrossHostDenied.into());
        }
        if let Some(original) = original
            && (Some(original.login) != bound.ssh_binding()
                || !bound
                    .ssh_connection()
                    .is_some_and(|current| Arc::ptr_eq(&current, original.connection)))
        {
            return Err(OrchestrationError::CrossHostDenied.into());
        }
        Self::inspect_orchestration_checkout(bound, binding, selected, read_policy).await
    }

    async fn inspect_orchestration_checkout(
        bound: Arc<dyn BoundHostExec>,
        binding: Arc<SavedProjectBinding>,
        selected: HostPath,
        read_policy: bool,
    ) -> Result<OrchestrationCheckout, TaskWorktreeError> {
        let root = &binding.scope.root;
        let exec = bound.as_ref();
        let mut pins = vec![directory_pin(exec, root).await?];
        let marker = git_path(root, ".git")?;
        let mut root_pins = pins.len();
        let (path, mut policy) = if exec
            .path_absent(marker.as_str())
            .await
            .map_err(TaskWorktreeError::Execution)?
        {
            if &selected != root {
                return Err(OrchestrationError::CrossProjectDenied.into());
            }
            pins.push(PathPin::Absent {
                path: marker.as_str().to_owned(),
            });
            (selected, OrchestrationStart::default())
        } else {
            let root_repo = pin_orchestration_repository(exec, root, &mut pins, None).await?;
            root_pins = pins.len();
            let path = if &selected == root {
                selected
            } else {
                let list = pinned_read(
                    exec,
                    root,
                    &["worktree", "list", "--porcelain", "-z"],
                    1024 * 1024,
                    &pins,
                )
                .await?;
                let (path, head, _) = registered_checkout(&selected, &list.stdout)
                    .ok_or(OrchestrationError::CrossProjectDenied)?;
                pins.push(directory_pin(exec, &path).await?);
                let repo =
                    pin_orchestration_repository(exec, &path, &mut pins, Some(&head)).await?;
                if repo.common_dir != root_repo.common_dir || repo.git_dir == root_repo.git_dir {
                    return Err(OrchestrationError::CrossProjectDenied.into());
                }
                path
            };
            pins.push(optional_file_pin(exec, &git_path(&root_repo.common_dir, "config")?).await?);
            let policy = if read_policy {
                orchestration_policy(exec, root, &pins).await?
            } else {
                OrchestrationStart::default()
            };
            (path, policy)
        };
        policy.host_binding = exec.ssh_binding().map(str::to_owned);
        // Registered worktrees share the saved root's directory identities for grant rechecks.
        let root_directories = pins[..root_pins]
            .iter()
            .filter_map(|pin| match pin {
                PathPin::Dir { path, id } => Some(OrchestrationDirectory {
                    path: path.clone(),
                    device: id.device,
                    inode: id.inode,
                }),
                _ => None,
            })
            .collect();
        Ok(OrchestrationCheckout {
            root_directories,
            path,
            policy,
            pins,
            project: binding,
            host: bound,
        })
    }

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

    /// Creates a new branch and sibling checkout after verifying the parent
    /// agent session's orchestration grant (spec 26-R4, 26-R5).
    #[cfg(any(test, feature = "testing"))]
    pub async fn create_orchestrated_task_worktree(
        &self,
        agents: &crate::agents::AgentSessions,
        parent_session: &SessionKey,
        id: &ProjectId,
        expected_path: &str,
        name: &str,
        run_setup_commands: bool,
    ) -> Result<OrchestratedTaskWorktree, TaskWorktreeError> {
        self.create_worktree_for_run(
            agents,
            parent_session,
            id,
            expected_path,
            name,
            run_setup_commands,
            None,
        )
        .await
    }

    /// A received request derives the original checkout and the parent from the
    /// authenticated grant. The caller registration follows Git to dispatch.
    pub async fn create_received_worktree(
        &self,
        agents: &crate::agents::AgentSessions,
        request: &crate::agents::run_requests::RunRequest,
    ) -> Result<OrchestratedTaskWorktree, TaskWorktreeError> {
        let crate::agents::run_requests::RunOperation::CreateWorktree { name, run_setup } =
            request.operation()
        else {
            return Err(OrchestrationError::NotAuthorized.into());
        };
        let grant = request
            .caller()
            .grant(agents)
            .map_err(|_| OrchestrationError::NotAuthorized)?;
        let root = grant
            .root_directories
            .first()
            .ok_or(OrchestrationError::CrossProjectDenied)?;
        self.create_worktree_for_run(
            agents,
            &grant.parent_session,
            &grant.project_id,
            &root.path,
            name,
            *run_setup,
            Some(request.caller()),
        )
        .await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the existing checkout inputs and its optional native caller"
    )]
    async fn create_worktree_for_run(
        &self,
        agents: &crate::agents::AgentSessions,
        parent_session: &SessionKey,
        id: &ProjectId,
        expected_path: &str,
        name: &str,
        run_setup_commands: bool,
        caller: Option<&crate::agents::run_requests::VerifiedRunCaller>,
    ) -> Result<OrchestratedTaskWorktree, TaskWorktreeError> {
        let host = &parent_session.host;
        let (mut authorized, mut permit) = agents
            .worktree_dispatch(&WorktreeCreateRequest {
                parent_session: parent_session.clone(),
                project_id: id.clone(),
                host_id: host.clone(),
                run_setup_commands,
            })
            .map_err(|error| match error {
                crate::agents::AgentError::Orchestration(err) => {
                    TaskWorktreeError::Orchestration(err)
                }
                _ => TaskWorktreeError::Orchestration(OrchestrationError::NotAuthorized),
            })?;
        if let Some(caller) = caller {
            permit.bind_caller(caller)?;
        }
        if matches!(host, HostRef::Saved(_)) {
            return self
                .create_remote_for_run(name, run_setup_commands, authorized, permit)
                .await;
        }
        let mut checked = self.orchestration_checkout(id, host, None).await?;
        if checked.root_directories != authorized.root_directories {
            return Err(OrchestrationError::CrossProjectDenied.into());
        }
        if checked.path.as_str() != expected_path {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        let repo =
            worktree_repository(checked.host.as_ref(), &checked.path, &checked.pins, None).await?;
        authorized
            .setup_commands
            .retain(|cmd| checked.policy.setup_commands.contains(cmd));
        let _writers = checked.project.hold().await?;
        let worktree = self
            .create_in_checkout(
                &checked.path,
                name,
                &checked.host,
                Some((&repo, &mut checked.pins)),
                Some(permit),
            )
            .await?;
        Ok(OrchestratedTaskWorktree {
            worktree,
            authorized_setup_commands: authorized.setup_commands,
        })
    }

    /// Creates a new branch and sibling checkout without reusing an existing branch.
    pub async fn create_task_worktree(
        &self,
        id: &ProjectId,
        expected_path: &str,
        name: &str,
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
        // Other windows have their own published snapshot. Keep their project-file
        // writers excluded from the authoritative read through Git's mutation.
        let (_writers, saved) = self
            .store
            .hold_project(id)
            .await
            .map_err(ProjectsError::from)?;
        if !saved.is_some_and(|project| project.host == HostRef::Local && project.path == root) {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        self.create_in_checkout(&root, name, &bound, None, None)
            .await
    }

    async fn create_in_checkout(
        &self,
        root: &HostPath,
        name: &str,
        bound: &Arc<dyn BoundHostExec>,
        checked: Option<(&WorktreeRepository, &mut Vec<PathPin>)>,
        permit: Option<crate::agents::OrchestrationPermit>,
    ) -> Result<TaskWorktree, TaskWorktreeError> {
        if !task_name(name) {
            return Err(TaskWorktreeError::Name);
        }
        let path = location(root, name).ok_or(TaskWorktreeError::Repository)?;
        let branch = format!("task/{name}");
        if !bound
            .path_absent(path.as_str())
            .await
            .map_err(TaskWorktreeError::Execution)?
        {
            return Err(TaskWorktreeError::Occupied);
        }
        let tree = TaskWorktree { branch, path };
        checkout::create(bound.as_ref(), root, &tree, checked, permit.as_ref()).await?;
        Ok(tree)
    }

    /// Git's registered worktrees are the source of truth, including after restart.
    pub async fn task_worktrees(
        &self,
        id: &ProjectId,
    ) -> Result<Vec<TaskWorktree>, TaskWorktreeError> {
        let root = self.local_task_root(id, None).await?;
        self.task_worktrees_at(&root).await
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
        let checkout = branch
            .strip_prefix("task/")
            .filter(|name| task_name(name))
            .and_then(|name| location(&root, name))
            .filter(|checkout| super::parse_root(root.family(), path).as_ref() == Some(checkout))
            .ok_or(TaskWorktreeError::Selection)?;

        let (_writers, saved) = self
            .store
            .hold_project(id)
            .await
            .map_err(ProjectsError::from)?;
        if !saved.is_some_and(|project| project.host == HostRef::Local && project.path == root) {
            return Err(TaskWorktreeError::ProjectChanged);
        }

        let bound = self
            .exec
            .bind(&HostRef::Local, false)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        let (mut pins, checkout_id) = removal_pins(bound.as_ref(), &root, &checkout).await?;
        if !self
            .task_worktrees_at(&root)
            .await?
            .iter()
            .any(|entry| entry.path == checkout && entry.branch == branch)
        {
            return Err(TaskWorktreeError::Selection);
        }

        // Git can list a stale registration after an external move. Verify the
        // checkout itself still belongs to this repository and branch.
        let root_repo = worktree_repository(bound.as_ref(), &root, &pins, None).await?;
        let head = format!("refs/heads/{branch}");
        let repository = worktree_repository(bound.as_ref(), &checkout, &pins, Some(&head)).await?;
        if root_repo.common_dir != repository.common_dir || root_repo.git_dir == repository.git_dir
        {
            return Err(TaskWorktreeError::Selection);
        }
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
        let oid = std::str::from_utf8(&tip.stdout)
            .map_err(|_| TaskWorktreeError::Selection)?
            .trim_end_matches(['\r', '\n']);
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(TaskWorktreeError::Selection);
        }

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

async fn selected_head_pin(
    bound: &dyn BoundHostExec,
    git_dir: &HostPath,
    head: &str,
) -> Result<PathPin, TaskWorktreeError> {
    let head_path = git_path(git_dir, "HEAD")?;
    let head_file = inspect_git_file(bound, &head_path).await?;
    let symbolic = format!("ref: {head}");
    if head_file
        .bytes
        .strip_suffix(b"\n")
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        != Some(symbolic.as_bytes())
    {
        return Err(TaskWorktreeError::Selection);
    }
    Ok(file_pin(&head_path, &head_file))
}

async fn removal_pins(
    bound: &dyn BoundHostExec,
    root: &HostPath,
    checkout: &HostPath,
) -> Result<(Vec<PathPin>, DirIdentity), TaskWorktreeError> {
    let checkout_id = directory_identity(bound, checkout).await?;
    let link = git_path(checkout, ".git")?;
    let file = inspect_git_file(bound, &link).await?;
    let pins = vec![
        directory_pin(bound, root).await?,
        PathPin::Dir {
            path: checkout.as_str().to_owned(),
            id: checkout_id,
        },
        file_pin(&link, &file),
    ];
    Ok((pins, checkout_id))
}

fn git_path(dir: &HostPath, name: &str) -> Result<HostPath, TaskWorktreeError> {
    dir.join(name).map_err(|_| TaskWorktreeError::Selection)
}

async fn inspect_git_file(
    bound: &dyn BoundHostExec,
    path: &HostPath,
) -> Result<PinnedFile, TaskWorktreeError> {
    bound
        .inspect_file(path.as_str())
        .await
        .ok()
        .flatten()
        .ok_or(TaskWorktreeError::Selection)
}

fn file_pin(path: &HostPath, file: &PinnedFile) -> PathPin {
    PathPin::FileSnapshot {
        path: path.as_str().to_owned(),
        id: file.id,
        sha256: sha256_hex(&file.bytes),
    }
}

async fn optional_file_pin(
    bound: &dyn BoundHostExec,
    path: &HostPath,
) -> Result<PathPin, TaskWorktreeError> {
    Ok(
        match bound
            .inspect_file(path.as_str())
            .await
            .map_err(TaskWorktreeError::Execution)?
        {
            Some(file) => file_pin(path, &file),
            None => PathPin::Absent {
                path: path.as_str().to_owned(),
            },
        },
    )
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
    bound
        .dir_identity(path.as_str())
        .await
        .ok()
        .flatten()
        .ok_or(TaskWorktreeError::Selection)
}

#[derive(PartialEq, Eq)]
struct WorktreeRepository {
    common_dir: HostPath,
    git_dir: HostPath,
}

async fn pin_orchestration_repository(
    bound: &dyn BoundHostExec,
    checkout: &HostPath,
    pins: &mut Vec<PathPin>,
    expected_head: Option<&str>,
) -> Result<WorktreeRepository, TaskWorktreeError> {
    let repo = worktree_repository(bound, checkout, pins, None).await?;
    let marker = git_path(checkout, ".git")?;
    if marker != repo.git_dir {
        // Only a registered linked worktree has an independent back-pointer.
        if repo.git_dir == repo.common_dir {
            return Err(TaskWorktreeError::Selection);
        }
        pins.push(file_pin(&marker, &inspect_git_file(bound, &marker).await?));
    }
    pins.push(directory_pin(bound, &repo.git_dir).await?);
    pins.push(optional_file_pin(bound, &git_path(&repo.git_dir, "commondir")?).await?);
    if repo.git_dir != repo.common_dir {
        let backlink = git_path(&repo.git_dir, "gitdir")?;
        let file = inspect_git_file(bound, &backlink).await?;
        pins.push(file_pin(&backlink, &file));
        pins.push(directory_pin(bound, &repo.common_dir).await?);
        let target = std::str::from_utf8(&file.bytes)
            .map_err(|_| TaskWorktreeError::Selection)?
            .trim_end_matches(['\r', '\n']);
        // Git resolves relative back-pointers from the administrative directory.
        let registered = if let Some(path) = super::parse_root(checkout.family(), target) {
            path
        } else {
            let resolved = pinned_read(
                bound,
                checkout,
                &["rev-parse", "--path-format=absolute", "--git-path", target],
                16_384,
                pins,
            )
            .await?;
            std::str::from_utf8(&resolved.stdout)
                .ok()
                .and_then(|text| {
                    super::parse_root(checkout.family(), text.trim_end_matches(['\r', '\n']))
                })
                .ok_or(TaskWorktreeError::Selection)?
        };
        if registered != marker
            || repo.git_dir.parent() != Some(git_path(&repo.common_dir, "worktrees")?)
        {
            return Err(TaskWorktreeError::Selection);
        }
    }
    let path = git_path(&repo.git_dir, "HEAD")?;
    let head = inspect_git_file(bound, &path).await?;
    if expected_head.is_some_and(|expected| {
        head.bytes
            .strip_suffix(b"\r\n")
            .or_else(|| head.bytes.strip_suffix(b"\n"))
            != Some(expected.as_bytes())
    }) {
        return Err(TaskWorktreeError::Selection);
    }
    pins.push(file_pin(&path, &head));
    // The first read locates the metadata. Repeat it with those identities held.
    if worktree_repository(bound, checkout, pins, None).await? != repo {
        return Err(TaskWorktreeError::Selection);
    }
    Ok(repo)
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
        .map_err(|_| TaskWorktreeError::Selection)?;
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
    let output = bound
        .run(request)
        .await
        .map_err(|_| TaskWorktreeError::Check)?;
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

/// The checkout path and HEAD declared by Git, including ordinary and detached worktrees.
fn registered_checkout(selected: &HostPath, output: &[u8]) -> Option<(HostPath, String, String)> {
    let mut path = None;
    let mut oid: Option<&str> = None;
    for field in output.split(|&byte| byte == 0) {
        if let Some(folder) = field.strip_prefix(b"worktree ") {
            path = std::str::from_utf8(folder)
                .ok()
                .and_then(|folder| super::parse_root(selected.family(), folder))
                .filter(|path| path == selected);
            oid = None;
        } else if field.is_empty() {
            path = None;
        } else if let Some(checkout) = &path {
            if let Some(branch) = field.strip_prefix(b"branch refs/heads/") {
                return Some((
                    checkout.clone(),
                    format!("ref: refs/heads/{}", std::str::from_utf8(branch).ok()?),
                    oid?.to_owned(),
                ));
            }
            if let Some(commit) = field.strip_prefix(b"HEAD ") {
                oid = std::str::from_utf8(commit).ok().filter(|s| {
                    matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
                });
            } else if field == b"detached" {
                let commit = oid?.to_owned();
                return Some((checkout.clone(), commit.clone(), commit));
            }
        }
    }
    None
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

    #[test]
    fn discovers_task_worktrees_from_git_for_windows_porcelain() {
        let root = HostPath::parse(OsFamily::Windows, "C:/Work/notes").unwrap();
        let data = b"worktree /c/Work/notes\0branch refs/heads/main\0\0worktree /c/Work/notes-task-review\0branch refs/heads/task/review\0\0worktree /d/elsewhere\0branch refs/heads/task/other\0\0";
        assert_eq!(
            registered_tasks(&root, data),
            [TaskWorktree {
                branch: "task/review".into(),
                path: HostPath::parse(OsFamily::Windows, "C:/Work/notes-task-review").unwrap(),
            }]
        );
    }
}
