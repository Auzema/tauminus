// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::sync::Arc;
use std::time::Duration;

use tauminus_domain::{HostPath, HostRef, ProjectId};
use thiserror::Error;

use super::{Projects, ProjectsError};
use crate::ProjectScope;
use crate::git_changes::{GitChanges, GitError};
use crate::ports::{
    BoundHostExec, DirIdentity, ExecError, ExecOutput, PathPin, PinnedFile, ProjectFs, sha256_hex,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskWorktree {
    pub branch: String,
    pub path: HostPath,
}

#[derive(Debug, Error)]
pub enum TaskWorktreeError {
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
        "Git could not create the worktree. Check that the branch and folder are available and that the project has a commit."
    )]
    Create,
    #[error("The worktree folder already exists. Move it or use a different task name.")]
    Occupied,
    #[error("The task branch already exists. Inspect it in Git or choose a different task name.")]
    BranchExists,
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

fn task_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name.as_bytes()[0].is_ascii_alphanumeric()
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

fn location(root: &HostPath, name: &str) -> Option<HostPath> {
    let repo = root.file_name()?;
    root.parent()?.join(&format!("{repo}-task-{name}")).ok()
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
        let path = location(&root, name).ok_or(TaskWorktreeError::Repository)?;
        let branch = format!("task/{name}");
        let bound = self
            .exec
            .bind(&HostRef::Local, false)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        if !bound
            .path_absent(path.as_str())
            .await
            .map_err(TaskWorktreeError::Execution)?
        {
            return Err(TaskWorktreeError::Occupied);
        }
        let mut request = crate::project_git::request(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                &branch,
                "--",
                path.as_str(),
                "HEAD",
            ],
            16_384,
            Duration::from_secs(120),
        );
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
        request.dispatch_pins.push(PathPin::Absent {
            path: path.as_str().to_owned(),
        });
        let output = bound
            .run(request)
            .await
            .map_err(|source| TaskWorktreeError::Interrupted {
                branch: branch.clone(),
                path: path.as_str().to_owned(),
                source,
            })?;
        if output.code != Some(0) {
            let reference = format!("refs/heads/{branch}");
            let check = crate::project_git::request(
                &root,
                &["show-ref", "--verify", "--quiet", &reference],
                1024,
                Duration::from_secs(10),
            );
            let checked = bound
                .run(check)
                .await
                .map_err(TaskWorktreeError::Execution)?;
            return Err(if checked.code == Some(0) {
                TaskWorktreeError::BranchExists
            } else {
                TaskWorktreeError::Create
            });
        }
        Ok(TaskWorktree { branch, path })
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
