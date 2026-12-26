// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{Projects, TaskWorktree, TaskWorktreeError};
use crate::ports::BoundHostExec;
use crate::ports::{ExecRequest, PathPin};
use std::{fmt::Write as _, sync::Arc, time::Duration};
use tauminus_domain::{HostPath, HostRef, ProjectId};

const CONFIG: &str = "tauminus.worktreeSetup";
const MAX_BYTES: usize = 16 * 1024;

struct SetupDeclaration {
    identity: String,
    pins: Vec<PathPin>,
    commands: Vec<Vec<String>>,
    invalid: bool,
}

struct RemoteDeclaration {
    bound: Arc<dyn BoundHostExec>,
    root: HostPath,
    setup: SetupDeclaration,
}

impl Projects {
    /// Read this repository's local Git settings and identify the source of the review.
    pub async fn worktree_setup(
        &self,
        id: &ProjectId,
        expected_path: &str,
    ) -> Result<(String, Option<Vec<Vec<String>>>), TaskWorktreeError> {
        let declaration = self.setup_declaration(id, expected_path).await?;
        Ok((
            declaration.identity,
            (!declaration.invalid).then_some(declaration.commands),
        ))
    }

    async fn setup_declaration(
        &self,
        id: &ProjectId,
        expected_path: &str,
    ) -> Result<SetupDeclaration, TaskWorktreeError> {
        let root = self.local_task_root(id, Some(expected_path)).await?;
        let _guard = self.hold_task_project(id, &root).await?;
        let bound = self
            .exec
            .bind(&HostRef::Local, false)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        let (identity, pins) = source_pins(bound.as_ref(), &root).await?;
        let (commands, invalid) = match Self::setup_at(bound.as_ref(), &root, &pins).await {
            Ok(commands) => (commands, false),
            Err(TaskWorktreeError::SetupConfig) => (Vec::new(), true),
            Err(error) => return Err(error),
        };
        Ok(SetupDeclaration {
            identity,
            pins,
            commands,
            invalid,
        })
    }

    async fn setup_at(
        bound: &dyn BoundHostExec,
        root: &HostPath,
        pins: &[PathPin],
    ) -> Result<Vec<Vec<String>>, TaskWorktreeError> {
        let mut req = crate::project_git::request(
            root,
            &[
                "config",
                "--local",
                "--no-includes",
                "--null",
                "--get-all",
                CONFIG,
            ],
            MAX_BYTES,
            Duration::from_secs(10),
        )
        .with_stderr(1024);
        req.pins = pins.to_vec();
        let out = bound.run(req).await.map_err(TaskWorktreeError::Execution)?;
        if out.post_pin_error.is_some() {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        if out.truncated || out.stopped_at_cap || !out.stderr.is_empty() {
            return Err(TaskWorktreeError::SetupConfig);
        }
        if out.code == Some(1) && out.stdout.is_empty() {
            return Ok(Vec::new());
        }
        if out.code != Some(0) {
            return Err(TaskWorktreeError::SetupConfig);
        }
        let bytes = out
            .stdout
            .strip_suffix(&[0])
            .ok_or(TaskWorktreeError::SetupConfig)?;
        let mut commands = Vec::new();
        for row in bytes.split(|&b| b == 0) {
            let argv: Vec<String> =
                serde_json::from_slice(row).map_err(|_| TaskWorktreeError::SetupConfig)?;
            if commands.len() == 8
                || argv.len() > 32
                || argv
                    .iter()
                    .any(|a| a.len() > 4096 || a.chars().any(char::is_control))
                || !argv.first().is_some_and(|a| match root.family() {
                    tauminus_domain::OsFamily::Posix => a.starts_with('/'),
                    tauminus_domain::OsFamily::Windows => std::path::Path::new(a).is_absolute(),
                })
            {
                return Err(TaskWorktreeError::SetupConfig);
            }
            commands.push(argv);
        }
        Ok(commands)
    }

    async fn remote_declaration(
        &self,
        id: &ProjectId,
        expected_path: &str,
        host: &HostRef,
    ) -> Result<RemoteDeclaration, TaskWorktreeError> {
        let (bound, root, source, mut pins) =
            self.remote_task_source(id, expected_path, host).await?;
        let repo = super::worktree_repository(bound.as_ref(), &root, &pins, None).await?;
        let mut identity = source;
        let config = super::git_path(&repo.common_dir, "config")?;
        let config_pin = bound
            .git_config_pin(config.as_str())
            .await
            .map_err(TaskWorktreeError::Execution)?;
        let PathPin::RemoteGitConfig {
            id: file_id,
            sha256,
            ..
        } = &config_pin
        else {
            return Err(TaskWorktreeError::ProjectChanged);
        };
        let _ = write!(identity, ":{}:{}:{sha256}", file_id.device, file_id.inode);
        pins.push(config_pin);
        let head = super::git_path(&repo.git_dir, "HEAD")?;
        let file = super::inspect_git_file(bound.as_ref(), &head).await?;
        identity.push(':');
        identity.push_str(&crate::ports::sha256_hex(&file.bytes));
        pins.push(super::file_pin(&head, &file));
        let (commands, invalid) = match Self::setup_at(bound.as_ref(), &root, &pins).await {
            Ok(commands) => (commands, false),
            Err(TaskWorktreeError::SetupConfig) => (Vec::new(), true),
            Err(error) => return Err(error),
        };
        let (_guard, saved) = self
            .store
            .hold_project(id)
            .await
            .map_err(super::ProjectsError::from)?;
        if !saved.is_some_and(|p| p.host == *host && p.path == root) {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        Ok(RemoteDeclaration {
            bound,
            root,
            setup: SetupDeclaration {
                identity,
                pins,
                commands,
                invalid,
            },
        })
    }

    /// Read the declaration from the selected checkout on its current authenticated connection.
    pub async fn remote_worktree_setup(
        &self,
        id: &ProjectId,
        expected_path: &str,
        host: &HostRef,
    ) -> Result<(String, Option<Vec<Vec<String>>>), TaskWorktreeError> {
        let declared = self
            .remote_declaration(id, expected_path, host)
            .await?
            .setup;
        Ok((
            declared.identity,
            (!declared.invalid).then_some(declared.commands),
        ))
    }

    /// Create the selected SSH checkout, optionally running its explicitly approved command list.
    pub async fn create_remote_with_setup(
        &self,
        id: &ProjectId,
        expected_path: &str,
        host: &HostRef,
        name: &str,
        origin: &str,
        approved: Option<&[Vec<String>]>,
    ) -> Result<(TaskWorktree, Result<(), String>), TaskWorktreeError> {
        if !super::task_name(name) {
            return Err(TaskWorktreeError::Name);
        }
        let declaration = self.remote_declaration(id, expected_path, host).await?;
        let setup = &declaration.setup;
        if setup.identity != origin {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        if let Some(commands) = approved
            && (setup.invalid || commands.is_empty() || commands != setup.commands)
        {
            return Err(TaskWorktreeError::SetupChanged);
        }
        let bound = declaration.bound.as_ref();
        let root = &declaration.root;
        let tree = self
            .add_task_checkout(id, host, root, (name, "HEAD"), &setup.pins, bound)
            .await?;
        let result = if approved.is_some() {
            self.setup_remote_checkout(id, host, &declaration, &tree)
                .await
        } else {
            Ok(())
        };
        Ok((tree, result))
    }

    async fn setup_remote_checkout(
        &self,
        id: &ProjectId,
        host: &HostRef,
        declaration: &RemoteDeclaration,
        tree: &TaskWorktree,
    ) -> Result<(), String> {
        let bound = declaration.bound.as_ref();
        let root = &declaration.root;
        let checked = async {
            let generation = bound
                .ssh_connection_generation()
                .ok_or(TaskWorktreeError::Selection)?;
            let identity = tree
                .identity
                .as_deref()
                .and_then(|v| v.split_once(':'))
                .filter(|(prefix, _)| prefix.parse::<u64>().ok() == Some(generation))
                .map(|(_, value)| value)
                .ok_or(TaskWorktreeError::Selection)?;
            let (mut pins, directory, _) =
                super::checkout_pins(bound, root, &tree.path, Some(identity)).await?;
            let repo =
                Self::verify_registered_checkout(bound, root, &tree.path, &tree.branch, &pins)
                    .await?;
            pins.push(super::directory_pin(bound, &repo.git_dir).await?);
            super::pin_selected_head(bound, &tree.path, &repo.git_dir, &tree.branch, &mut pins)
                .await?;
            if Self::verify_registered_checkout(bound, root, &tree.path, &tree.branch, &pins)
                .await?
                != repo
            {
                return Err(TaskWorktreeError::Selection);
            }
            let backlink = super::git_path(&repo.git_dir, "gitdir")?;
            pins.push(super::file_pin(
                &backlink,
                &super::inspect_git_file(bound, &backlink).await?,
            ));
            Ok::<_, TaskWorktreeError>((pins, directory))
        }
        .await
        .map_err(|e| e.to_string())?;
        self.run_setup_commands(id, (host, root), bound, tree, checked, &declaration.setup)
            .await
    }

    /// Create without running commands, preserving the source identified by setup discovery.
    pub async fn create_reviewed_without_setup(
        &self,
        id: &ProjectId,
        expected_path: &str,
        name: &str,
        origin: &str,
    ) -> Result<TaskWorktree, TaskWorktreeError> {
        let declared = self.setup_declaration(id, expected_path).await?;
        if declared.identity != origin {
            return Err(TaskWorktreeError::ProjectChanged);
        }
        self.create_task_worktree_checked(id, expected_path, name, &declared.pins)
            .await
    }

    /// Creates a fresh checkout and runs only the argument lists that were displayed for it.
    /// Once Git has created the checkout, a setup failure is returned alongside that checkout.
    pub async fn create_with_setup(
        &self,
        id: &ProjectId,
        expected_path: &str,
        name: &str,
        reviewed: &(String, Vec<Vec<String>>),
    ) -> Result<(TaskWorktree, Result<(), String>), TaskWorktreeError> {
        let declared = self.setup_declaration(id, expected_path).await?;
        if declared.commands.is_empty()
            || declared.identity != reviewed.0
            || declared.commands != reviewed.1
        {
            return Err(TaskWorktreeError::SetupChanged);
        }
        let tree = self
            .create_task_worktree_checked(id, expected_path, name, &declared.pins)
            .await?;
        let result = self
            .setup_new_checkout(id, expected_path, &tree, &declared)
            .await;
        Ok((tree, result))
    }

    async fn setup_new_checkout(
        &self,
        id: &ProjectId,
        expected_path: &str,
        tree: &TaskWorktree,
        declared: &SetupDeclaration,
    ) -> Result<(), String> {
        let selected = tree
            .identity
            .as_deref()
            .ok_or_else(|| TaskWorktreeError::Selection.to_string())?;
        let checkout = self
            .task_checkout(
                id,
                expected_path,
                &tree.branch,
                tree.path.as_str(),
                selected,
            )
            .await
            .map_err(|e| e.to_string())?;
        let directory = checkout
            .pins
            .iter()
            .find_map(|pin| match pin {
                PathPin::Dir { path, id } if path == tree.path.as_str() => Some(*id),
                _ => None,
            })
            .ok_or_else(|| TaskWorktreeError::Selection.to_string())?;
        let root = self
            .local_task_root(id, Some(expected_path))
            .await
            .map_err(|e| e.to_string())?;
        if Self::setup_at(checkout.bound.as_ref(), &root, &declared.pins)
            .await
            .map_err(|e| e.to_string())?
            != declared.commands
        {
            return Err(TaskWorktreeError::SetupChanged.to_string());
        }
        drop(checkout.project_guard);
        self.run_setup_commands(
            id,
            (&HostRef::Local, &root),
            checkout.bound.as_ref(),
            tree,
            (checkout.pins, directory),
            declared,
        )
        .await
    }

    /// Run the reviewed setup commands in the checkout; each takes the project, saved on
    /// `project` (its host and root), again as it is dispatched.
    async fn run_setup_commands(
        &self,
        id: &ProjectId,
        project: (&HostRef, &HostPath),
        bound: &dyn BoundHostExec,
        tree: &TaskWorktree,
        checkout: (Vec<PathPin>, crate::ports::DirIdentity),
        declared: &SetupDeclaration,
    ) -> Result<(), String> {
        let (host, root) = project;
        let (pins, directory) = checkout;
        for (i, argv) in declared.commands.iter().enumerate() {
            let store = Arc::clone(&self.store);
            let id = id.clone();
            let saved_root = root.clone();
            let saved_host = host.clone();
            let dispatch: crate::ports::LocalSetupDispatch = Box::new(move || {
                Box::pin(async move {
                    let (guard, saved) = store
                        .hold_project(&id)
                        .await
                        .map_err(|e| crate::ports::ExecError::ScopeChanged(e.to_string()))?;
                    if !saved.is_some_and(|p| p.host == saved_host && p.path == saved_root) {
                        return Err(crate::ports::ExecError::ScopeChanged(
                            TaskWorktreeError::ProjectChanged.to_string(),
                        ));
                    }
                    Ok(guard)
                })
            });
            let mut request = ExecRequest::new(argv.clone())
                .limited(4096, Duration::from_secs(60))
                .drain_stdout();
            request.env_remove = crate::project_git::repository_env()
                .map(str::to_owned)
                .collect();
            request.pins.clone_from(&pins);
            request.pins.extend_from_slice(&declared.pins);
            let result = bound
                .run_worktree_setup_guarded(request, tree.path.to_string(), directory, dispatch)
                .await
                .map_err(|e| format!("Setup command {} could not finish: {e}", i + 1))?;
            if let Some(e) = result.post_pin_error {
                return Err(e.to_string());
            }
            if result.code != Some(0) {
                return Err(result.code.map_or_else(
                    || format!("Setup command {} ended without an exit status.", i + 1),
                    |code| format!("Setup command {} exited with status {code}.", i + 1),
                ));
            }
        }
        Ok(())
    }
}

pub(super) async fn source_pins(
    bound: &dyn BoundHostExec,
    root: &HostPath,
) -> Result<(String, Vec<PathPin>), TaskWorktreeError> {
    let root_id = super::directory_identity(bound, root).await?;
    let mut pins = vec![PathPin::Dir {
        path: root.to_string(),
        id: root_id,
    }];
    let repo = super::worktree_repository(bound, root, &pins, None).await?;
    let common = super::directory_identity(bound, &repo.common_dir).await?;
    let admin = super::directory_identity(bound, &repo.git_dir).await?;
    pins.push(PathPin::Dir {
        path: repo.common_dir.to_string(),
        id: common,
    });
    pins.push(PathPin::Dir {
        path: repo.git_dir.to_string(),
        id: admin,
    });
    let dot_git = super::git_path(root, ".git")?;
    if dot_git != repo.git_dir {
        let link = super::inspect_git_file(bound, &dot_git).await?;
        pins.push(super::file_pin(&dot_git, &link));
    }
    let identity = format!(
        "{:x}-{:x}-{:x}-{:x}-{:x}-{:x}",
        root_id.device, root_id.inode, common.device, common.inode, admin.device, admin.inode
    );
    Ok((identity, pins))
}
