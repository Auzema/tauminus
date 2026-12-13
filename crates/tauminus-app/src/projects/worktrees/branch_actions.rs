// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use super::{TaskCheckout, TaskWorktreeError, pinned_read, worktree_repository};
use crate::ports::ExecRequest;
use std::fmt::Write as _;
use std::time::Duration;

fn changed() -> TaskWorktreeError {
    TaskWorktreeError::ActionChanged
}

/// A busy SSH connection refuses a command before the host runs it, so the write did not start.
fn busy_or(error: &TaskWorktreeError, other: TaskWorktreeError) -> TaskWorktreeError {
    match error {
        TaskWorktreeError::HostBusy => TaskWorktreeError::HostBusy,
        TaskWorktreeError::Execution(source) if source.is_busy() => TaskWorktreeError::HostBusy,
        _ => other,
    }
}

impl TaskCheckout {
    /// Preview or push the selected commit to the same branch on the configured origin.
    /// The destination must be unchanged and the update must be a fast-forward.
    ///
    /// # Errors
    /// Returns an error for a changed selection, an unsupported origin, or an unconfirmed update.
    #[expect(
        clippy::too_many_lines,
        reason = "one reviewed push: the preview the approval must match, then its guarded transport"
    )]
    pub async fn push_branch(
        mut self,
        projects: &crate::Projects,
        project_root: &str,
        branch: &str,
        approved: Option<&str>,
    ) -> Result<String, TaskWorktreeError> {
        let src = format!("refs/heads/{branch}");
        let repo = worktree_repository(
            self.bound.as_ref(),
            &self.scope.root,
            &self.pins,
            Some(&src),
        )
        .await?;
        let head = self.action_oid(&src).await?;
        let url = self.push_url().await?;
        drop(self.project_guard.take());
        let windows = self.scope.root.family() == tauminus_domain::OsFamily::Windows;
        // The selected host's null device, which differs from this computer's for an SSH checkout.
        let null = if windows { "NUL" } else { "/dev/null" };
        let git_transport =
            async |args: Vec<String>, dispatch: Option<crate::ports::LocalSetupDispatch>| {
                let mut argv = vec![
                    "git".to_owned(),
                    "-c".into(),
                    "core.hooksPath=".to_owned() + null,
                    "-c".into(),
                    "credential.helper=".into(),
                    "-c".into(),
                    "http.followRedirects=false".into(),
                ];
                if url.starts_with("https://github.com/") {
                    argv.extend([
                        "-c".into(),
                        "credential.https://github.com.helper=!gh auth git-credential".into(),
                    ]);
                }
                // `git daemon` of Git for Windows stalls a push that multiplexes its
                // report on side-band-64k, so the push would run to its time limit and
                // end unconfirmed. A git:// origin is a loopback service of this computer.
                if windows && url.starts_with("git://") {
                    argv.extend(["-c".into(), "sendpack.sideband=false".into()]);
                }
                argv.extend(args);
                let mut request = ExecRequest::new(argv)
                    .limited(16384, Duration::from_secs(45))
                    .with_stderr(2048);
                request.pins.clone_from(&self.pins);
                request.env_remove = vec!["GIT_*".to_owned(), "SSH_ASKPASS".to_owned()];
                request.env = vec![
                    ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
                    ("GIT_CONFIG_GLOBAL".into(), null.into()),
                    ("GIT_TERMINAL_PROMPT".into(), "0".into()),
                    ("GIT_NO_REPLACE_OBJECTS".into(), "1".into()),
                    (
                        "GIT_ALLOW_PROTOCOL".into(),
                        if url.starts_with("https://") {
                            "https".into()
                        } else {
                            "git".into()
                        },
                    ),
                ];
                let out = self
                    .bound
                    .run_git_transport(
                        request,
                        repo.common_dir.to_string(),
                        head.len() == 64,
                        dispatch,
                    )
                    .await
                    .map_err(super::exec_failure)?;
                if out.code != Some(0)
                    || out.post_pin_error.is_some()
                    || out.truncated
                    || out.stopped_at_cap
                {
                    return Err(TaskWorktreeError::ActionFailed);
                }
                Ok::<Vec<u8>, TaskWorktreeError>(out.stdout)
            };
        let read_tip = async || {
            let bytes = git_transport(
                vec![
                    "ls-remote".into(),
                    "--refs".into(),
                    "--".into(),
                    url.clone(),
                    src.clone(),
                ],
                None,
            )
            .await?;
            if bytes.is_empty() {
                return Ok(None);
            }
            let line = std::str::from_utf8(&bytes)
                .map_err(|_| changed())?
                .trim_end_matches(['\r', '\n']);
            let (oid, remote_ref) = line.split_once('\t').ok_or_else(changed)?;
            if remote_ref != src
                || oid.len() != head.len()
                || !oid.bytes().all(|b| b.is_ascii_hexdigit())
            {
                return Err(changed());
            }
            Ok::<Option<String>, TaskWorktreeError>(Some(oid.to_owned()))
        };
        let before = read_tip().await?;
        if let Some(before) = &before {
            self.check_ancestor(before, &head).await?;
        }
        let preview = format!(
            "Push {src} to {url}\nRemote: {}\nNew commit: {head}\nCheckout: {}",
            before.as_deref().unwrap_or("(new branch)"),
            self.scope.root
        );
        if let Some(approved) = approved {
            if approved != preview {
                return Err(changed());
            }
            let mut current = projects
                .task_checkout(
                    &self.project,
                    project_root,
                    branch,
                    self.scope.root.as_str(),
                    &self.identity,
                )
                .await?;
            if current.push_url().await? != url || current.action_oid(&src).await? != head {
                return Err(changed());
            }
            let lease = format!(
                "--force-with-lease={src}:{}",
                before.as_deref().unwrap_or("")
            );
            let dispatch: crate::ports::LocalSetupDispatch = match current.project_guard.take() {
                Some(guard) => Box::new(move || Box::pin(async move { Ok(guard) })),
                None => current.project_dispatch(),
            };
            git_transport(
                vec![
                    "push".into(),
                    "--porcelain".into(),
                    "--no-follow-tags".into(),
                    "--no-recurse-submodules".into(),
                    lease,
                    "--".into(),
                    url.clone(),
                    format!("{head}:{src}"),
                ],
                Some(dispatch),
            )
            .await
            .map_err(|error| busy_or(&error, TaskWorktreeError::ActionUnconfirmed))?;
            if read_tip()
                .await
                .map_err(|_| TaskWorktreeError::ActionUnconfirmed)?
                .as_deref()
                != Some(&head)
            {
                return Err(TaskWorktreeError::ActionUnconfirmed);
            }
        }
        Ok(preview)
    }
    async fn push_url(&self) -> Result<String, TaskWorktreeError> {
        let bytes = self
            .action_output(self.action_request(&["remote", "get-url", "--push", "--all", "origin"]))
            .await?;
        let address = std::str::from_utf8(&bytes)
            .map_err(|_| TaskWorktreeError::PushDestination)?
            .trim_end_matches(['\r', '\n']);
        push_origin(
            address,
            matches!(self.scope.host, tauminus_domain::HostRef::Saved(_)),
        )
    }

    /// Review and optionally fast-forward an integration branch of the selected checkout's
    /// repository, on this computer or its SSH host, to this task's committed head.
    /// Git refuses a destination in use by a worktree or a non-fast-forward update.
    ///
    /// # Errors
    /// Returns an error if either branch moved or Git could not confirm the reserved update.
    pub async fn merge_to_branch(
        &self,
        branch: &str,
        destination: &str,
        approved: Option<&str>,
    ) -> Result<String, TaskWorktreeError> {
        if !valid_branch(destination) || destination == branch {
            return Err(TaskWorktreeError::ActionInput);
        }
        let target = format!("refs/heads/{destination}");
        let src = format!("refs/heads/{branch}");
        let repo = worktree_repository(
            self.bound.as_ref(),
            &self.scope.root,
            &self.pins,
            Some(&src),
        )
        .await?;
        let head = self.action_oid(&src).await?;
        let before = self.action_oid(&target).await?;
        self.check_ancestor(&before, &head).await?;
        if self.branch_in_use(&target).await? {
            return Err(TaskWorktreeError::ActionCheckedOut);
        }
        let mut preview = format!(
            "Fast-forward {destination} from {before} to {head}\nSource: {branch}\nCheckout: {}",
            self.scope.root
        );
        self.add_changed_paths(&before, &head, &mut preview).await?;
        if let Some(approved) = approved {
            if approved != preview {
                return Err(changed());
            }
            // Git's update-ref transaction atomically verifies the source and the old destination
            // before moving the selected branch. No working tree or index is modified.
            let transaction = format!(
                "start\nverify {src} {head}\nupdate {target} {head} {before}\nprepare\ncommit\n"
            );
            if self.branch_in_use(&target).await? {
                return Err(TaskWorktreeError::ActionCheckedOut);
            }
            let mut req = self.action_request(&["update-ref", "--no-deref", "--stdin"]);
            req.stdin = Some(transaction.into_bytes());
            req.atomic_stdin = true;
            let common = repo.common_dir.to_string();
            let written = if self.holds_project() {
                self.bound
                    .run_git_branch_merge(req, common, destination.to_owned())
                    .await
            } else {
                self.bound
                    .run_git_branch_merge_guarded(
                        req,
                        common,
                        destination.to_owned(),
                        self.project_dispatch(),
                    )
                    .await
            };
            let output = written.map_err(|error| match error {
                _ if error.is_busy() => TaskWorktreeError::HostBusy,
                // The pins or the project are checked before the update is sent.
                crate::ports::ExecError::ScopeChanged(_) => TaskWorktreeError::ActionChanged,
                crate::ports::ExecError::Unresolved(_) => TaskWorktreeError::Execution(error),
                _ => TaskWorktreeError::ActionUnconfirmed,
            })?;
            // The SSH reservation refuses before the update: 120 when Git will not
            // reserve the destination, 122 when the reservation changed.
            match output.code {
                Some(120) => return Err(TaskWorktreeError::ActionCheckedOut),
                Some(122) => return Err(TaskWorktreeError::ActionChanged),
                _ => {}
            }
            if output.code != Some(0)
                || output.post_pin_error.is_some()
                || output.truncated
                || output.stopped_at_cap
            {
                return Err(TaskWorktreeError::ActionUnconfirmed);
            }
            if self
                .action_oid(&target)
                .await
                .map_err(|_| TaskWorktreeError::ActionUnconfirmed)?
                != head
            {
                return Err(TaskWorktreeError::ActionUnconfirmed);
            }
        }
        Ok(preview)
    }

    async fn branch_in_use(&self, target: &str) -> Result<bool, TaskWorktreeError> {
        let output = pinned_read(
            self.bound.as_ref(),
            &self.scope.root,
            &["worktree", "list", "--porcelain", "-z"],
            1024 * 1024,
            &self.pins,
        )
        .await?;
        let line = format!("branch {target}");
        Ok(output
            .stdout
            .split(|&b| b == 0)
            .any(|field| field == line.as_bytes()))
    }
    fn action_request(&self, args: &[&str]) -> ExecRequest {
        let mut req =
            crate::project_git::request(&self.scope.root, args, 64 * 1024, Duration::from_secs(30))
                .with_stderr(2048);
        req.argv.splice(
            1..1,
            ["--no-replace-objects".into(), "--no-lazy-fetch".into()],
        );
        req.pins.clone_from(&self.pins);
        req
    }
    async fn action_output(&self, req: ExecRequest) -> Result<Vec<u8>, TaskWorktreeError> {
        let out = self.bound.run(req).await.map_err(super::exec_failure)?;
        if out.post_pin_error.is_some()
            || out.truncated
            || out.stopped_at_cap
            || out.code != Some(0)
        {
            return Err(TaskWorktreeError::ActionFailed);
        }
        Ok(out.stdout)
    }
    async fn action_oid(&self, reference: &str) -> Result<String, TaskWorktreeError> {
        let bytes = self
            .action_output(self.action_request(&[
                "rev-parse",
                "--verify",
                "--end-of-options",
                reference,
            ]))
            .await?;
        let oid = std::str::from_utf8(&bytes).map_err(|_| changed())?.trim();
        if !(matches!(oid.len(), 40 | 64) && oid.bytes().all(|b| b.is_ascii_hexdigit())) {
            return Err(changed());
        }
        Ok(oid.to_owned())
    }
    async fn check_ancestor(&self, old: &str, new: &str) -> Result<(), TaskWorktreeError> {
        if old == new {
            return Err(TaskWorktreeError::ActionUpToDate);
        }
        let out = self
            .bound
            .run(self.action_request(&["merge-base", "--is-ancestor", old, new]))
            .await
            .map_err(super::exec_failure)?;
        if out.code != Some(0) || out.post_pin_error.is_some() {
            return Err(TaskWorktreeError::ActionDiverged);
        }
        Ok(())
    }
    async fn add_changed_paths(
        &self,
        old: &str,
        new: &str,
        preview: &mut String,
    ) -> Result<(), TaskWorktreeError> {
        let bytes = self
            .action_output(self.action_request(&[
                "diff-tree",
                "--no-commit-id",
                "--no-ext-diff",
                "--no-textconv",
                "--no-renames",
                "--name-only",
                "-r",
                "-z",
                old,
                new,
                "--",
            ]))
            .await?;
        for name in bytes.split(|&b| b == 0).filter(|p| !p.is_empty()) {
            let name = std::str::from_utf8(name).map_err(|_| TaskWorktreeError::ActionInput)?;
            write!(preview, "\n    {}", name.escape_debug()).expect("write to String");
        }
        Ok(())
    }
}

/// The origin rules for a reviewed push, the same for every host: an HTTPS URL without
/// credentials, query or fragment. A `git://` service on the loopback interface is
/// accepted on this computer only, because other accounts on an SSH host can serve its
/// loopback interface. SSH (`ssh://`, `user@host:path`), `file://`, local paths and other
/// `git://` hosts are refused: the push runs with credential helpers and the account's
/// SSH configuration disabled.
fn push_origin(address: &str, saved_host: bool) -> Result<String, TaskWorktreeError> {
    if address.is_empty() || address.len() > 4096 || address.chars().any(char::is_control) {
        return Err(TaskWorktreeError::PushDestination);
    }
    if saved_host && !address.starts_with("https://") {
        return Err(TaskWorktreeError::RemotePushDestination);
    }
    if (address.starts_with("https://") || address.starts_with("git://"))
        && let Ok(url) = url::Url::parse(address)
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
    {
        let loopback_git = url.scheme() == "git"
            && url.host_str().is_some_and(|host| {
                host.trim_start_matches('[')
                    .trim_end_matches(']')
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|address| address.is_loopback())
            });
        if url.scheme() == "https" || loopback_git {
            return Ok(url.to_string());
        }
    }
    Err(TaskWorktreeError::PushDestination)
}

#[expect(
    clippy::case_sensitive_file_extension_comparisons,
    reason = "Git refuses a ref component ending in exactly `.lock`; other cases are valid names"
)]
fn valid_branch(branch: &str) -> bool {
    !branch.is_empty()
        && branch.len() <= 255
        && branch.split('/').all(|part| {
            !part.is_empty()
                && part.as_bytes()[0].is_ascii_alphanumeric()
                && !part.ends_with(".lock")
                && !part.ends_with('.')
                && !part.contains("..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        })
}

#[cfg(test)]
mod tests {
    use super::{TaskWorktreeError, push_origin};

    #[test]
    fn push_origins_follow_the_same_rules_on_this_computer_and_an_ssh_host() {
        for saved_host in [false, true] {
            assert_eq!(
                push_origin("https://github.com/owner/repo.git", saved_host).unwrap(),
                "https://github.com/owner/repo.git"
            );
            for refused in [
                "git@github.com:owner/repo.git",
                "ssh://git@github.com/owner/repo.git",
                "file:///srv/repo.git",
                "/srv/repo.git",
                "../repo.git",
                "git://example.com/repo.git",
                "http://github.com/owner/repo.git",
                "https://token@github.com/owner/repo.git",
                "https://user:secret@github.com/owner/repo.git",
                "https://github.com/owner/repo.git?ref=main",
                "https://github.com/owner/repo.git\nhttps://example.com/x.git",
                "",
            ] {
                assert!(
                    push_origin(refused, saved_host).is_err(),
                    "{refused} on saved host {saved_host}"
                );
            }
        }
        // A loopback git:// service is reachable only by this account on this computer.
        for loopback in ["git://127.0.0.1:9418/repo.git", "git://[::1]/repo.git"] {
            assert!(push_origin(loopback, false).is_ok(), "{loopback}");
            assert!(matches!(
                push_origin(loopback, true),
                Err(TaskWorktreeError::RemotePushDestination)
            ));
        }
        assert!(matches!(
            push_origin("git@github.com:owner/repo.git", true),
            Err(TaskWorktreeError::RemotePushDestination)
        ));
    }
}
