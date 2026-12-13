// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    OrchestratedTaskWorktree, OriginalCheckout, Projects, TaskWorktree, TaskWorktreeError,
    free_destination, task_name, worktree_repository,
};
use crate::agents::OrchestrationPermit;
use crate::ports::{BoundHostExec, ExecRequest, PathPin};
use std::time::Duration;
use tauminus_domain::{AuthorizedWorktree, OrchestrationError};

impl Projects {
    pub(super) async fn create_remote_for_run(
        &self,
        name: &str,
        run_setup: bool,
        authorized: AuthorizedWorktree,
        permit: OrchestrationPermit,
    ) -> Result<OrchestratedTaskWorktree, TaskWorktreeError> {
        if !task_name(name) {
            return Err(TaskWorktreeError::Name);
        }
        let original = OriginalCheckout::new(
            &authorized.root_directories,
            authorized.host_binding.as_deref(),
            permit.ssh_connection(),
        )?;
        let mut checkout = self
            .orchestration_checkout_on(
                &authorized.project_id,
                &authorized.host_id,
                None,
                Some(original),
                run_setup,
            )
            .await?;
        if checkout.root_directories != authorized.root_directories {
            return Err(OrchestrationError::CrossProjectDenied.into());
        }
        let commands = setup_argv(&authorized.setup_commands)?;
        if run_setup && commands != setup_argv(&checkout.policy.setup_commands)? {
            return Err(TaskWorktreeError::SetupChanged);
        }
        let mut checked = checkout.take_checked_checkout();
        let bound = self
            .exec
            .bind_orchestrated(&authorized.host_id, &checked, permit)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        let root = &checkout.path;
        let repo = worktree_repository(bound.as_ref(), root, &checked.pins, None).await?;
        let tree = free_destination(root, name, bound.as_ref()).await?;
        let tree = self
            .create_in_checkout(
                root,
                tree,
                bound.as_ref(),
                Some((&repo, &mut checked.pins)),
                None,
                &[],
            )
            .await?;
        if !commands.is_empty() {
            run_reviewed_setup(bound.as_ref(), &tree, &checked.pins, &commands)
                .await
                .map_err(|error| TaskWorktreeError::CreatedSetup {
                    branch: tree.branch.clone(),
                    path: tree.path.clone(),
                    reason: error.to_string(),
                })?;
        }
        Ok(OrchestratedTaskWorktree {
            worktree: tree,
            authorized_setup_commands: authorized.setup_commands,
        })
    }
}

fn setup_argv(commands: &[String]) -> Result<Vec<Vec<String>>, TaskWorktreeError> {
    commands
        .iter()
        .map(|command| serde_json::from_str(command).map_err(|_| TaskWorktreeError::SetupChanged))
        .collect()
}

/// Keep the checkout directory, its Git back-pointer, the branch and the
/// original declaration pinned through each independently admitted setup argv.
async fn run_reviewed_setup(
    bound: &dyn BoundHostExec,
    tree: &TaskWorktree,
    source_pins: &[PathPin],
    commands: &[Vec<String>],
) -> Result<(), TaskWorktreeError> {
    let directory = source_pins
        .iter()
        .find_map(|pin| match pin {
            PathPin::Dir { path, id } if path == tree.path.as_str() => Some(*id),
            _ => None,
        })
        .ok_or(TaskWorktreeError::Selection)?;

    for (index, argv) in commands.iter().enumerate() {
        let mut request = ExecRequest::new(argv.clone())
            .limited(4096, Duration::from_secs(60))
            .drain_stdout();
        request.env_remove = crate::project_git::repository_env()
            .map(str::to_owned)
            .collect();
        request.pins = source_pins.to_vec();
        let output = bound
            .run_worktree_setup(request, tree.path.to_string(), directory)
            .await
            .map_err(TaskWorktreeError::Execution)?;
        if let Some(error) = output.post_pin_error {
            return Err(TaskWorktreeError::Execution(error));
        }
        if output.code != Some(0) {
            return Err(TaskWorktreeError::SetupFailed {
                command: index + 1,
                reason: output.code.map_or_else(
                    || "ended without an exit status.".to_owned(),
                    |code| format!("exited with status {code}."),
                ),
            });
        }
    }
    Ok(())
}
