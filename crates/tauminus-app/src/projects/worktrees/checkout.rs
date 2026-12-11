// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{
    TaskWorktree, TaskWorktreeError, WorktreeRepository, directory_pin, file_pin, git_path,
    inspect_git_file, optional_file_pin, pin_orchestration_repository, pinned_read,
    registered_checkout,
};
use crate::agents::OrchestrationPermit;
use crate::ports::{
    BoundHostExec, ExecError, ExecOutput, ExecRequest, GitReadSnapshot, MAX_PINNED_FILE_BYTES,
    PathPin,
};
use sha2::{Digest as _, Sha256};
use std::time::Duration;
use tauminus_domain::HostPath;

pub(super) async fn create(
    bound: &dyn BoundHostExec,
    root: &HostPath,
    tree: &TaskWorktree,
    checked: Option<(&WorktreeRepository, &mut Vec<PathPin>)>,
    permit: Option<&OrchestrationPermit>,
    origin: &[PathPin],
) -> Result<(), TaskWorktreeError> {
    let Some((repo, pins)) = checked else {
        return register(bound, root, tree, None, None, origin).await;
    };
    let (before, signature) = review_config(bound, root, repo, pins, &tree.branch).await?;
    register(
        bound,
        root,
        tree,
        Some((pins, &before.config)),
        permit,
        origin,
    )
    .await?;
    let finish = async {
        let current = optional_file_pin(bound, &git_path(&repo.common_dir, "config")?).await?;
        if current != before.config {
            // Git can write the task branch's tracking settings during registration.
            // Rebind that file only if every other effective setting stayed the same.
            pins.retain(|pin| pin != &before.config);
            pins.push(current);
            let (_, updated) = review_config(bound, root, repo, pins, &tree.branch).await?;
            if updated != signature {
                return Err(TaskWorktreeError::ProjectChanged);
            }
        }
        populate(bound, root, &repo.common_dir, tree, pins, permit).await
    };
    finish
        .await
        .map_err(|source| TaskWorktreeError::CheckoutIncomplete {
            branch: tree.branch.clone(),
            path: tree.path.to_string(),
            source: Box::new(source),
        })
}

fn isolate_config(request: &mut ExecRequest) {
    request.env.extend([
        ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ("GIT_CONFIG_SYSTEM".into(), "/dev/null".into()),
        ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
        ("GIT_NO_LAZY_FETCH".into(), "1".into()),
        ("GIT_ALLOW_PROTOCOL".into(), String::new()),
    ]);
    request
        .argv
        .splice(1..1, ["-c".into(), "submodule.recurse=false".into()]);
}

async fn mutate(
    bound: &dyn BoundHostExec,
    tree: &TaskWorktree,
    request: ExecRequest,
    permit: Option<&OrchestrationPermit>,
) -> Result<ExecOutput, TaskWorktreeError> {
    let output = match permit {
        Some(permit) => bound.run_orchestrated(request, permit.clone()).await,
        None => bound.run(request).await,
    }
    .map_err(|source| match source {
        ExecError::ScopeChanged(_) | ExecError::Spawn(_) => TaskWorktreeError::Execution(source),
        other => interrupted(tree, other),
    })?;
    if let Some(source) = output.post_pin_error {
        return Err(interrupted(tree, source));
    }
    if output.code.is_none() {
        return Err(interrupted(
            tree,
            ExecError::Unresolved("Git ended without an exit status.".into()),
        ));
    }
    Ok(output)
}

fn interrupted(tree: &TaskWorktree, source: ExecError) -> TaskWorktreeError {
    TaskWorktreeError::Interrupted {
        branch: tree.branch.clone(),
        path: tree.path.to_string(),
        source,
    }
}

async fn branch_exists(
    bound: &dyn BoundHostExec,
    check: ExecRequest,
    reference: &str,
) -> Result<bool, ExecError> {
    let out = bound.run(check).await?;
    if let Some(source) = out.post_pin_error {
        return Err(source);
    }
    if out.code == Some(0) && !out.truncated && !out.stopped_at_cap && out.stderr.is_empty() {
        if out.stdout.is_empty() {
            return Ok(false);
        }
        if out.stdout.strip_suffix(b"\n") == Some(reference.as_bytes()) {
            return Ok(true);
        }
    }
    Err(ExecError::Unresolved(
        "Git could not verify the task ref.".into(),
    ))
}

async fn register(
    bound: &dyn BoundHostExec,
    root: &HostPath,
    tree: &TaskWorktree,
    pins: Option<(&[PathPin], &PathPin)>,
    permit: Option<&OrchestrationPermit>,
    origin: &[PathPin],
) -> Result<(), TaskWorktreeError> {
    let mut args = vec!["worktree", "add"];
    if pins.is_some() {
        args.push("--no-checkout");
    }
    args.extend(["-b", tree.branch.as_str(), "--", tree.path.as_str(), "HEAD"]);
    let mut request = crate::project_git::request(root, &args, 16_384, Duration::from_secs(120));
    let reference = format!("refs/heads/{}", tree.branch);
    let mut check = crate::project_git::request(
        root,
        &[
            "branch",
            "--list",
            "--format=%(refname)",
            "--",
            &tree.branch,
        ],
        1024,
        Duration::from_secs(10),
    )
    .with_stderr(256);
    if let Some((pins, config)) = pins {
        isolate_config(&mut check);
        check.pins = pins.to_vec();
        isolate_config(&mut request);
        request
            .pins
            .extend(pins.iter().filter(|pin| *pin != config).cloned());
        request.dispatch_pins.push(config.clone());
    }
    // Setup review pins on the source checkout hold through the registration.
    request.pins.extend_from_slice(origin);
    request.dispatch_pins.push(PathPin::Absent {
        path: tree.path.to_string(),
    });
    if branch_exists(bound, check.clone(), &reference)
        .await
        .map_err(TaskWorktreeError::Execution)?
    {
        return Err(TaskWorktreeError::BranchExists);
    }
    if mutate(bound, tree, request, permit).await?.code == Some(0) {
        return Ok(());
    }
    // Git can write the branch before failing to create the sibling directory.
    let source = match branch_exists(bound, check, &reference).await {
        Ok(false) => return Err(TaskWorktreeError::Create),
        Ok(true) => ExecError::Unresolved("The task ref appeared during registration.".into()),
        Err(source) => source,
    };
    Err(interrupted(tree, source))
}

fn snapshot_request(
    root: &HostPath,
    snapshot: &GitReadSnapshot,
    pins: &[PathPin],
    args: &[&str],
) -> ExecRequest {
    let mut request =
        crate::project_git::request(root, args, 16_384, Duration::from_secs(120)).with_stderr(4096);
    isolate_config(&mut request);
    request.argv.splice(
        1..1,
        [
            "--no-replace-objects".into(),
            "--git-dir".into(),
            snapshot.git_dir.clone(),
            "--work-tree".into(),
            root.to_string(),
        ],
    );
    request.git_snapshot = Some(snapshot.clone());
    request.pins = pins.to_vec();
    request
}

/// Validate the same config bytes Git will use, including the new worktree's per-worktree config.
async fn review_config(
    bound: &dyn BoundHostExec,
    root: &HostPath,
    repo: &WorktreeRepository,
    pins: &mut Vec<PathPin>,
    branch: &str,
) -> Result<(GitReadSnapshot, [u8; 32]), TaskWorktreeError> {
    let info = git_path(&repo.common_dir, "info")?;
    let snapshot = GitReadSnapshot {
        git_dir: repo.git_dir.to_string(),
        common_dir: repo.common_dir.to_string(),
        config: optional_file_pin(bound, &git_path(&repo.common_dir, "config")?).await?,
        worktree_config: optional_file_pin(bound, &git_path(&repo.git_dir, "config.worktree")?)
            .await?,
        info_attributes: optional_file_pin(bound, &git_path(&info, "attributes")?).await?,
        excludes_file: None,
        attributes_file: None,
        blob_comparison: None,
        untracked_comparison: false,
    };
    for pin in [
        &snapshot.config,
        &snapshot.worktree_config,
        &snapshot.info_attributes,
    ] {
        if !pins.contains(pin) {
            pins.push(pin.clone());
        }
    }
    let mut probe = snapshot_request(
        root,
        &snapshot,
        pins,
        &["config", "--no-includes", "--null", "--list"],
    );
    probe.max_output = 4 * MAX_PINNED_FILE_BYTES;
    let out = bound
        .run(probe)
        .await
        .map_err(TaskWorktreeError::Execution)?;
    if let Some(source) = out.post_pin_error {
        return Err(TaskWorktreeError::Execution(source));
    }
    if !super::complete_read(&out) {
        return Err(TaskWorktreeError::Check);
    }
    Ok((snapshot, config_signature(&out.stdout, branch)?))
}

fn config_signature(entries: &[u8], branch: &str) -> Result<[u8; 32], TaskWorktreeError> {
    let tracking = format!("branch.{branch}.");
    let mut signature = Sha256::new();
    for entry in entries
        .strip_suffix(&[0])
        .ok_or(TaskWorktreeError::Check)?
        .split(|&b| b == 0)
    {
        let key = entry.split(|&b| b == b'\n').next().unwrap_or_default();
        let variable = key.rsplit(|&b| b == b'.').next().unwrap_or_default();
        if (key.starts_with(b"filter.") && matches!(variable, b"clean" | b"smudge" | b"process"))
            || key == b"include.path"
            || (key.starts_with(b"includeif.") && variable == b"path")
        {
            return Err(TaskWorktreeError::CheckoutConfig);
        }
        if key
            .strip_prefix(tracking.as_bytes())
            .is_some_and(|name| matches!(name, b"remote" | b"merge" | b"rebase"))
        {
            continue;
        }
        signature.update(entry);
        signature.update([0]);
    }
    Ok(signature.finalize().into())
}

struct CheckedTaskCheckout {
    pins: Vec<PathPin>,
    repo: WorktreeRepository,
    commit: String,
}

async fn checked_task_checkout(
    bound: &dyn BoundHostExec,
    root: &HostPath,
    common: &HostPath,
    tree: &TaskWorktree,
    source_pins: &[PathPin],
) -> Result<CheckedTaskCheckout, TaskWorktreeError> {
    let mut pins = source_pins.to_vec();
    pins.push(directory_pin(bound, &tree.path).await?);
    let branch = format!("refs/heads/{}", tree.branch);
    let head = format!("ref: {branch}");
    let repo = pin_orchestration_repository(bound, &tree.path, &mut pins, None).await?;
    if repo.common_dir != *common || repo.git_dir == *common {
        return Err(TaskWorktreeError::Selection);
    }
    let head_path = git_path(&repo.git_dir, "HEAD")?;
    let file = inspect_git_file(bound, &head_path).await?;
    let actual = file
        .bytes
        .strip_suffix(b"\r\n")
        .or_else(|| file.bytes.strip_suffix(b"\n"));
    if actual == Some(head.as_bytes()) {
        // A branch can advance while its worktree's symbolic HEAD stays the same.
        let refs = git_path(&git_path(common, "refs")?, "heads")?;
        let ref_path = tree
            .branch
            .split('/')
            .try_fold(refs, |dir, name| git_path(&dir, name))?;
        let loose = optional_file_pin(bound, &ref_path).await?;
        if matches!(loose, PathPin::Absent { .. }) {
            pins.push(optional_file_pin(bound, &git_path(common, "packed-refs")?).await?);
        }
        pins.push(loose);
    } else {
        if actual != Some(b"ref: refs/heads/.invalid") {
            return Err(TaskWorktreeError::Selection);
        }
        let format = pinned_read(
            bound,
            &tree.path,
            &["rev-parse", "--show-ref-format"],
            64,
            &pins,
        )
        .await?;
        if !matches!(format.stdout.as_slice(), b"reftable\n" | b"reftable\r\n") {
            return Err(TaskWorktreeError::Selection);
        }
        for admin in [&repo.git_dir, common] {
            let stack = git_path(admin, "reftable")?;
            pins.push(directory_pin(bound, &stack).await?);
            let list = git_path(&stack, "tables.list")?;
            pins.push(file_pin(&list, &inspect_git_file(bound, &list).await?));
        }
    }
    let listed = pinned_read(
        bound,
        root,
        &["worktree", "list", "--porcelain", "-z"],
        1024 * 1024,
        &pins,
    )
    .await?;
    let (_, selected, commit) =
        registered_checkout(&tree.path, &listed.stdout).ok_or(TaskWorktreeError::Selection)?;
    if selected != head {
        return Err(TaskWorktreeError::Selection);
    }
    Ok(CheckedTaskCheckout { pins, repo, commit })
}

async fn populate(
    bound: &dyn BoundHostExec,
    root: &HostPath,
    common: &HostPath,
    tree: &TaskWorktree,
    source_pins: &mut Vec<PathPin>,
    permit: Option<&OrchestrationPermit>,
) -> Result<(), TaskWorktreeError> {
    let mut checkout = checked_task_checkout(bound, root, common, tree, source_pins).await?;
    let (snapshot, _) = review_config(
        bound,
        &tree.path,
        &checkout.repo,
        &mut checkout.pins,
        &tree.branch,
    )
    .await?;
    // One-tree merge refuses to overwrite a file created after registration.
    let mut request = snapshot_request(
        &tree.path,
        &snapshot,
        &checkout.pins,
        &["read-tree", "-m", "-u", &checkout.commit],
    );
    let index = git_path(&checkout.repo.git_dir, "index")?.to_string();
    request.env.push(("GIT_INDEX_FILE".into(), index.clone()));
    request.dispatch_pins.push(PathPin::Absent { path: index });
    if mutate(bound, tree, request, permit).await?.code != Some(0) {
        return Err(TaskWorktreeError::CheckoutFiles);
    }
    // Setup must use the same checkout, branch and config that supplied these files.
    *source_pins = checkout.pins;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::BoxFuture;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use tauminus_domain::OsFamily;
    use tauminus_domain::agent_orchestration::request::RunOutcome;

    struct RegistrationReplies(Mutex<VecDeque<(&'static str, ExecOutput)>>);

    impl BoundHostExec for RegistrationReplies {
        fn run_cancellable(
            &self,
            request: ExecRequest,
            _: Option<tokio::sync::watch::Receiver<bool>>,
        ) -> BoxFuture<'_, Result<ExecOutput, ExecError>> {
            let (expected, output) = self
                .0
                .lock()
                .unwrap()
                .pop_front()
                .expect("unexpected Git call");
            assert!(
                request.argv.iter().any(|arg| arg == expected),
                "{:?}",
                request.argv
            );
            Box::pin(async move { Ok(output) })
        }
    }

    fn output(code: Option<i32>) -> ExecOutput {
        ExecOutput {
            code,
            post_pin_error: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            truncated: false,
            stopped_at_cap: false,
        }
    }

    async fn register_with(replies: Vec<(&'static str, ExecOutput)>) -> TaskWorktreeError {
        let bound = RegistrationReplies(Mutex::new(replies.into()));
        let root = HostPath::parse(OsFamily::Posix, "/project").unwrap();
        let tree = TaskWorktree {
            branch: "task/review".into(),
            path: HostPath::parse(OsFamily::Posix, "/project-task-review").unwrap(),
            identity: None,
        };
        let error = register(&bound, &root, &tree, None, None, &[])
            .await
            .unwrap_err();
        assert!(bound.0.into_inner().unwrap().is_empty());
        error
    }

    #[tokio::test]
    async fn sent_registration_without_an_exit_status_or_final_pins_is_unconfirmed() {
        for (code, post_pin_error) in [
            (None, None),
            (
                Some(0),
                Some(ExecError::ScopeChanged("checkout moved".into())),
            ),
        ] {
            let error = register_with(vec![
                ("branch", output(Some(0))),
                (
                    "add",
                    ExecOutput {
                        post_pin_error,
                        ..output(code)
                    },
                ),
            ])
            .await;
            assert!(
                matches!(&error, TaskWorktreeError::Interrupted { branch, path, .. }
                if branch == "task/review" && path == "/project-task-review")
            );
            assert_eq!(RunOutcome::from(&error), RunOutcome::Unconfirmed);
        }
    }

    #[tokio::test]
    async fn failed_registration_checks_whether_the_task_ref_appeared() {
        let present = || ExecOutput {
            stdout: b"refs/heads/task/review\n".to_vec(),
            ..output(Some(0))
        };
        let collision = register_with(vec![("branch", present())]).await;
        assert!(matches!(collision, TaskWorktreeError::BranchExists));
        for (after, expected) in [
            (output(Some(0)), RunOutcome::Refused),
            (present(), RunOutcome::Unconfirmed),
            (output(Some(1)), RunOutcome::Unconfirmed),
            (output(None), RunOutcome::Unconfirmed),
            (
                ExecOutput {
                    truncated: true,
                    ..present()
                },
                RunOutcome::Unconfirmed,
            ),
            (
                ExecOutput {
                    stderr: b"warning".to_vec(),
                    ..output(Some(0))
                },
                RunOutcome::Unconfirmed,
            ),
            (
                ExecOutput {
                    stdout: b"refs/heads/task/other\n".to_vec(),
                    ..output(Some(0))
                },
                RunOutcome::Unconfirmed,
            ),
        ] {
            let error = register_with(vec![
                ("branch", output(Some(0))),
                ("add", output(Some(128))),
                ("branch", after),
            ])
            .await;
            assert_eq!(RunOutcome::from(&error), expected, "{error}");
        }
    }
}
