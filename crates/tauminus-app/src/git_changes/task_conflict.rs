// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use crate::ProjectScope;
use crate::git_changes::{
    GitChanges, GitError, GitHost, GitWriteDispatch, SMALL_OUTPUT, check, check_write,
    file_snapshot, operand, protected_git_filename, repo_file,
};
use crate::ports::{GitIndexTransaction, LocalSetupDispatch, PathPin, sha256_hex};
use tauminus_domain::ProjectId;

/// Makes the check that takes the selected project as a write is queued, for a caller that
/// does not hold the project.
pub(crate) type ProjectAtDispatch<'a> = &'a (dyn Fn() -> LocalSetupDispatch + Send + Sync);

impl GitChanges {
    /// Preview or apply a reviewed conflict resolution. With `project`, each write takes the
    /// selected project again when it is queued and runs nothing if it changed.
    #[expect(
        clippy::too_many_arguments,
        reason = "the reviewed checkout, the file, the approval and the project check"
    )]
    pub(crate) async fn task_conflict(
        &self,
        id: &ProjectId,
        filesystem: std::sync::Arc<dyn crate::ports::ProjectFs>,
        scope: &ProjectScope,
        pins: &[PathPin],
        path: &str,
        approved: Option<&str>,
        project: Option<ProjectAtDispatch<'_>>,
    ) -> Result<String, GitError> {
        let path = operand(scope.root.family(), path)?;
        let state = self.project(id, scope)?;
        let _lock = state.operation.lock().await;
        let host = GitHost::inspect_pinned(self.exec.as_ref(), &state, false, pins).await?;
        host.review_conflict(&path, approved, filesystem, project)
            .await
    }
}

impl GitHost<'_> {
    #[expect(
        clippy::too_many_lines,
        reason = "one review: each check feeds the preview the approval must match, then two guarded writes"
    )]
    async fn review_conflict(
        &self,
        path: &str,
        approved: Option<&str>,
        filesystem: std::sync::Arc<dyn crate::ports::ProjectFs>,
        project: Option<ProjectAtDispatch<'_>>,
    ) -> Result<String, GitError> {
        let protected = || GitError::Unavailable("This file cannot be previewed.".into());
        if protected_git_filename(path) {
            return Err(protected());
        }
        let unavailable = || {
            GitError::Unavailable(
                "Choose an unresolved regular text file with a saved resolution of up to 64 KiB."
                    .into(),
            )
        };
        let changed = || {
            GitError::ScopeChanged(
                "The checkout, index or saved file changed. Review the resolution again.".into(),
            )
        };
        let (target, head) = self.head_state().await?;
        let (super::CommitTarget::Symbolic(branch), Some(head)) = (&target, &head) else {
            return Err(unavailable());
        };
        let repo = &self.repo().identity;
        let file_path = repo_file(&repo.toplevel, path)?;
        let index_path = repo.git_dir.join("index").map_err(|_| unavailable())?;
        let index = self
            .runner
            .exec
            .fingerprint_git_index(index_path.as_str())
            .await?;
        let file = self
            .runner
            .exec
            .inspect_file(file_path.as_str())
            .await?
            .ok_or_else(unavailable)?;
        // Open relative to a directory handle before exposing any bytes from the
        // pathname. The pinned executable adapter independently checks the file at publication.
        let root = filesystem
            .bind_root(repo.toplevel.as_str())
            .await
            .map_err(|_| unavailable())?;
        let handle = root
            .open_read(file_path.as_str())
            .await
            .map_err(|_| unavailable())?;
        let bytes = handle
            .read_at(0, crate::ports::MAX_PINNED_FILE_BYTES as u64 + 1)
            .await
            .map_err(|_| unavailable())?;
        if bytes != file.bytes {
            return Err(changed());
        }
        if tauminus_domain::project_files::is_private_key("", &file.bytes) {
            return Err(protected());
        }
        let contents = std::str::from_utf8(&file.bytes).map_err(|_| unavailable())?;
        if contents
            .chars()
            .any(|ch| ch.is_control() && !matches!(ch, '\t' | '\r' | '\n'))
        {
            return Err(unavailable());
        }
        let mut dispatch = self.head_pins(&target, Some(head)).await?;
        dispatch.push(file_snapshot(file_path.to_string(), &file));
        let mut inspect = self.runner.request(
            &["ls-files", "--unmerged", "-z", "--", path],
            SMALL_OUTPUT,
            true,
            true,
        );
        inspect.dispatch_pins.clone_from(&dispatch);
        let entries = check(self.runner.read_request(inspect).await?, false)?;
        if entries.truncated || entries.stdout.is_empty() {
            return Err(unavailable());
        }
        let records = entries.stdout.strip_suffix(&[0]).ok_or_else(unavailable)?;
        let mut resolution_mode = None;
        for record in records.split(|b| *b == 0) {
            let Some(tab) = record.iter().position(|b| *b == b'\t') else {
                return Err(unavailable());
            };
            if &record[tab + 1..] != path.as_bytes()
                || !(record.starts_with(b"100644 ") || record.starts_with(b"100755 "))
            {
                return Err(unavailable());
            }
            let mode = if record.starts_with(b"100755 ") {
                "100755"
            } else {
                "100644"
            };
            if resolution_mode
                .replace(mode)
                .is_some_and(|prior| prior != mode)
            {
                return Err(unavailable());
            }
        }
        let mode = resolution_mode.ok_or_else(unavailable)?;
        let preview = format!(
            "Mark {path} resolved in {branch} at {head}\nIndex {}:{}, SHA-256 {}\nSaved file {} (mode {mode})\n\n{contents}",
            index.id.device,
            index.id.inode,
            index.sha256,
            sha256_hex(&file.bytes)
        );
        let Some(approved) = approved else {
            return Ok(preview);
        };
        if approved != preview {
            return Err(changed());
        }
        // Hash the reviewed bytes without clean filters. The native adapter checks
        // the original index, worktree file and HEAD before publishing its private index.
        let hash = self
            .write_pinned(
                &["hash-object", "-w", "--no-filters", "--stdin"],
                Some(file.bytes.clone()),
                false,
                self.project.retired.subscribe(),
                GitWriteDispatch {
                    project: project.map(|take| take()),
                    ..GitWriteDispatch::default()
                },
            )
            .await?;
        let oid = self.parse_oid(hash)?;
        let entry = format!("{mode} {oid}\t{path}\0").into_bytes();
        let transaction = GitIndexTransaction {
            reviewed_index: Some(index),
            git_dir: repo.git_dir.to_string(),
            common_dir: repo.common_dir.to_string(),
            symbolic_ref: Some(branch.clone()),
            selection: None,
        };
        let out = self
            .write_pinned(
                &["update-index", "-z", "--index-info"],
                Some(entry),
                false,
                self.project.retired.subscribe(),
                GitWriteDispatch {
                    pins: dispatch,
                    index_transaction: Some(transaction),
                    contained_file: Some((repo.toplevel.to_string(), path.to_owned())),
                    project: project.map(|take| take()),
                    ..GitWriteDispatch::default()
                },
            )
            .await
            .map_err(not_staged)?;
        if out.post_pin_error.is_some() {
            return Err(changed());
        }
        check_write(&out)?;
        let recorded = self
            .runner
            .read_policy(&["ls-files", "--stage", "-z", "--", path], SMALL_OUTPUT)
            .await?;
        let expected = format!("{mode} {oid} 0\t{path}\0");
        if recorded.code != Some(0)
            || recorded.post_pin_error.is_some()
            || recorded.truncated
            || recorded.stopped_at_cap
            || recorded.stdout != expected.as_bytes()
        {
            return Err(GitError::Unavailable(
                "Git could not confirm the resolution. Refresh the checkout before retrying."
                    .into(),
            ));
        }
        Ok(preview)
    }
}

/// An SSH host checks, in the shell that stages the entry, that no parent of the file
/// is a link and that the file stays in the checkout. A failed check stages nothing.
fn not_staged(error: crate::ports::ExecError) -> GitError {
    match error {
        crate::ports::ExecError::ScopeChanged(_) => GitError::ScopeChanged(
            "The checkout, index or saved file changed, or the file is reached through a symbolic link or outside the checkout. Nothing was staged. Review the resolution again."
                .into(),
        ),
        error => error.into(),
    }
}
