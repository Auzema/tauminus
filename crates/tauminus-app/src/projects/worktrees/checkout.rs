// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{TaskWorktree, TaskWorktreeError};
use crate::ports::{BoundHostExec, ExecError, ExecOutput, ExecRequest, PathPin};
use std::time::Duration;
use tauminus_domain::HostPath;

async fn mutate(
    bound: &dyn BoundHostExec,
    tree: &TaskWorktree,
    request: ExecRequest,
) -> Result<ExecOutput, TaskWorktreeError> {
    let output = bound.run(request).await.map_err(|source| match source {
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

pub(super) async fn register(
    bound: &dyn BoundHostExec,
    root: &HostPath,
    tree: &TaskWorktree,
    start: &str,
    origin: &[PathPin],
) -> Result<(), TaskWorktreeError> {
    let args = [
        "worktree",
        "add",
        "-b",
        tree.branch.as_str(),
        "--",
        tree.path.as_str(),
        start,
    ];
    let mut request = crate::project_git::request(root, &args, 16_384, Duration::from_secs(120));
    let reference = format!("refs/heads/{}", tree.branch);
    let check = crate::project_git::request(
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
    if mutate(bound, tree, request).await?.code == Some(0) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::BoxFuture;
    use std::collections::VecDeque;
    use std::sync::Mutex;
    use tauminus_domain::OsFamily;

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
        let error = register(&bound, &root, &tree, "HEAD", &[])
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
        for (after, unconfirmed) in [
            (output(Some(0)), false),
            (present(), true),
            (output(Some(1)), true),
            (output(None), true),
            (
                ExecOutput {
                    truncated: true,
                    ..present()
                },
                true,
            ),
            (
                ExecOutput {
                    stderr: b"warning".to_vec(),
                    ..output(Some(0))
                },
                true,
            ),
            (
                ExecOutput {
                    stdout: b"refs/heads/task/other\n".to_vec(),
                    ..output(Some(0))
                },
                true,
            ),
        ] {
            let error = register_with(vec![
                ("branch", output(Some(0))),
                ("add", output(Some(128))),
                ("branch", after),
            ])
            .await;
            assert_eq!(
                matches!(error, TaskWorktreeError::Interrupted { .. }),
                unconfirmed,
                "{error}"
            );
        }
    }
}
