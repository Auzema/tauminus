// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt::Write as _;

use super::{
    CommitTarget, GitChanges, GitError, GitHost, MAX_DIFF_BYTES, MAX_STATUS_BYTES, ProjectScope,
    SMALL_OUTPUT, check,
};
use tauminus_domain::{
    ProjectId,
    git_status::{DiffStats, FileDiff, visit_numstat_z},
};

/// Changed files listed in one committed comparison. Previews are read one file at a time.
pub const MAX_COMMITTED_FILES: usize = 1000;

/// One changed file of a committed comparison, described by the listing alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedEntry {
    /// The repository path, or a lossy rendering when Git reported a name that is not UTF-8.
    pub path: String,
    pub stats: DiffStats,
    /// Why this file has no preview. The listing never carries file content.
    pub unavailable: Option<String>,
}

/// Committed changes from the merge base to the task branch head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedComparison {
    pub merge_base: String,
    pub head: String,
    /// Changed files in Git order, at most `MAX_COMMITTED_FILES`.
    pub files: Vec<CommittedEntry>,
    /// Changed files Git listed. Past the listing byte limit this counts complete records only,
    /// a lower bound, and `total_known` is false.
    pub total_files: usize,
    /// Whether `total_files` is every changed file: false when the listing reached its byte limit.
    pub total_known: bool,
    /// Set when `files` omits changed files.
    pub truncated: bool,
}

impl CommittedComparison {
    /// A listing of `total_files` complete records, `files` the first of them. A `capped`
    /// listing stopped at its byte limit, so more files exist than it counted.
    fn listed(
        merge_base: String,
        head: String,
        files: Vec<CommittedEntry>,
        total_files: usize,
        capped: bool,
    ) -> Self {
        Self {
            merge_base,
            head,
            truncated: capped || total_files > files.len(),
            files,
            total_files,
            total_known: !capped,
        }
    }
}

/// The preview of one committed file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommittedPreview {
    /// A patch, or `TooLarge` without hunks past the 2 MiB per-file limit.
    Diff(FileDiff),
    /// The file cannot be previewed, for the given reason. No content is returned.
    Unavailable(String),
}

/// One committed file read against the current merge base and head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommittedFile {
    pub merge_base: String,
    pub head: String,
    pub preview: CommittedPreview,
}

const PROTECTED_FILE: &str = "This file cannot be previewed.";

struct BranchRange {
    base_ref: String,
    tip: String,
    head_ref: String,
    head: String,
    ancestor: String,
}

impl GitChanges {
    /// Prepare editable local PR text for the committed branch. No fetch, push or publication.
    ///
    /// # Errors
    /// Refuses missing, ambiguous or moving branches and incomplete comparisons.
    pub async fn pull_request_text(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        base: &str,
    ) -> Result<String, GitError> {
        self.pinned_pull_request_text(id, scope, base, &[]).await
    }

    pub(crate) async fn pinned_pull_request_text(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        base: &str,
        pins: &[crate::ports::PathPin],
    ) -> Result<String, GitError> {
        let state = self.project(id, scope)?;
        let _operation = state.operation.lock().await;
        let host = GitHost::inspect_pinned(self.exec.as_ref(), &state, false, pins).await?;
        host.pull_request_text(base).await
    }
    /// List the committed changes against `base` with one numstat read.
    pub(crate) async fn task_committed_diff(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        base: &str,
        pins: &[crate::ports::PathPin],
    ) -> Result<CommittedComparison, GitError> {
        let state = self.project(id, scope)?;
        let _operation = state.operation.lock().await;
        let host = GitHost::inspect_pinned(self.exec.as_ref(), &state, true, pins).await?;
        let range = host.branch_range(base).await?;
        let (files, total_files, capped) =
            host.committed_listing(&range.ancestor, &range.head).await?;
        host.confirm_range(&range).await?;
        Ok(CommittedComparison::listed(
            range.ancestor,
            range.head,
            files,
            total_files,
            capped,
        ))
    }

    /// Read one committed file against `base`, with the 2 MiB per-file limit.
    pub(crate) async fn task_committed_file(
        &self,
        id: &ProjectId,
        scope: &ProjectScope,
        base: &str,
        path: &str,
        pins: &[crate::ports::PathPin],
    ) -> Result<CommittedFile, GitError> {
        let state = self.project(id, scope)?;
        let _operation = state.operation.lock().await;
        let host = GitHost::inspect_pinned(self.exec.as_ref(), &state, true, pins).await?;
        let range = host.branch_range(base).await?;
        let preview = host
            .committed_preview(&range.ancestor, &range.head, path)
            .await?;
        host.confirm_range(&range).await?;
        Ok(CommittedFile {
            merge_base: range.ancestor,
            head: range.head,
            preview,
        })
    }
}

impl GitHost<'_> {
    async fn pull_request_text(&self, base: &str) -> Result<String, GitError> {
        let range = self.branch_range(base).await?;
        let branch = range
            .head_ref
            .strip_prefix("refs/heads/")
            .ok_or_else(|| GitError::Unavailable("Select a local branch".into()))?;
        let text = self
            .draft_for_range(
                &range.base_ref,
                &range.tip,
                branch,
                &range.ancestor,
                &range.head,
            )
            .await?;
        self.confirm_range(&range).await?;
        Ok(text)
    }

    async fn branch_range(&self, base: &str) -> Result<BranchRange, GitError> {
        if base.is_empty() || base.len() > 1024 || base.chars().any(char::is_control) {
            return Err(GitError::Unavailable(
                "Enter a local base branch or a remote-tracking ref".into(),
            ));
        }
        let base_ref = if base.starts_with("refs/remotes/") || base.starts_with("refs/heads/") {
            base.to_owned()
        } else {
            format!("refs/heads/{base}")
        };
        let valid = self
            .runner
            .read(&["check-ref-format", &base_ref], SMALL_OUTPUT)
            .await?;
        if valid.code != Some(0) || valid.truncated {
            return Err(GitError::Unavailable("Invalid base branch name".into()));
        }
        let initial = self.head_state().await?;
        let (CommitTarget::Symbolic(head_ref), Some(head)) = initial else {
            return Err(GitError::Unavailable(
                "Check out a branch with a commit before drafting a pull request".into(),
            ));
        };
        let tip = self.ref_oid(&base_ref).await?.ok_or_else(|| {
            GitError::Unavailable("Base branch not found in this checkout".into())
        })?;
        let ancestor = self.parse_oid(
            self.runner
                .read(&["merge-base", &tip, &head], SMALL_OUTPUT)
                .await?,
        )?;
        Ok(BranchRange {
            base_ref,
            tip,
            head_ref,
            head,
            ancestor,
        })
    }

    async fn confirm_range(&self, range: &BranchRange) -> Result<(), GitError> {
        let (reference, oid) = self.head_state().await?;
        if !matches!(reference, CommitTarget::Symbolic(name) if name == range.head_ref)
            || oid.as_ref() != Some(&range.head)
            || self.ref_oid(&range.base_ref).await?.as_ref() != Some(&range.tip)
        {
            return Err(GitError::ScopeChanged(
                "The branch changed. Refresh the comparison.".into(),
            ));
        }
        Ok(())
    }

    async fn draft_for_range(
        &self,
        base_ref: &str,
        tip: &str,
        branch: &str,
        ancestor: &str,
        head: &str,
    ) -> Result<String, GitError> {
        let output = check(
            self.runner
                .read(
                    &[
                        "diff",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--no-relative",
                        "--ignore-submodules=none",
                        "--no-renames",
                        "--numstat",
                        "-z",
                        ancestor,
                        head,
                        "--",
                    ],
                    MAX_DIFF_BYTES,
                )
                .await?,
            false,
        )?;
        if output.truncated || output.stopped_at_cap {
            return Err(GitError::Unavailable(
                "The branch comparison exceeds the draft size limit".into(),
            ));
        }
        if output.stdout.is_empty() {
            return Err(GitError::Unavailable(
                "This branch has no committed changes relative to the base".into(),
            ));
        }
        let mut count = 0_usize;
        let mut files = String::new();
        visit_numstat_z(&output.stdout, |path, _, stats| {
            count += 1;
            if count <= 12 {
                let name = String::from_utf8_lossy(path);
                // Indented Markdown code keeps names literal when pasted into a forge.
                let _ = write!(files, "    {}  ", name.escape_debug());
                if stats.binary {
                    files.push_str("(binary)\n");
                } else {
                    let _ = writeln!(files, "(+{}, -{})", stats.additions, stats.deletions);
                }
            }
        })?;
        if count > 12 {
            let _ = writeln!(files, "    … and {} more paths", count - 12);
        }
        Ok(format!(
            "## Summary\n\nCommitted changes in {count} {}.\n\n    Base: {} ({tip})\n    Head: {} ({head})\n\n## Changed paths\n\n{files}",
            if count == 1 { "path" } else { "paths" },
            base_ref.escape_debug(),
            branch.escape_debug()
        ))
    }

    /// The first `MAX_COMMITTED_FILES` changed paths with their counts, the number of complete
    /// records Git listed, and whether the listing reached its byte limit. A name that cannot
    /// be previewed is listed as unavailable; the listing itself never fails on one file.
    async fn committed_listing(
        &self,
        old: &str,
        head: &str,
    ) -> Result<(Vec<CommittedEntry>, usize, bool), GitError> {
        let listing = check(
            self.runner
                .read(
                    &[
                        "diff",
                        "--no-ext-diff",
                        "--no-textconv",
                        "--numstat",
                        "--no-renames",
                        "--no-relative",
                        "-z",
                        old,
                        head,
                        "--",
                    ],
                    MAX_STATUS_BYTES,
                )
                .await?,
            false,
        )?;
        let capped = listing.truncated || listing.stopped_at_cap;
        let family = self.repo().identity.toplevel.family();
        let (files, total) = committed_entries(&listing.stdout, capped, family)?;
        Ok((files, total, capped))
    }

    /// Read one committed file. A patch over the per-file limit comes back without hunks;
    /// a protected name or private-key content comes back unavailable, without content.
    async fn committed_preview(
        &self,
        old: &str,
        head: &str,
        path: &str,
    ) -> Result<CommittedPreview, GitError> {
        use tauminus_domain::git_status::parse_diff_with_numstat;
        super::operand(self.repo().identity.toplevel.family(), path)?;
        if super::protected_git_filename(path) {
            return Ok(CommittedPreview::Unavailable(PROTECTED_FILE.to_owned()));
        }
        let mut args = super::diff_args();
        args.extend(["--no-renames", "--numstat", old, head, "--"]);
        let exact = super::exact_diff_pathspec(path);
        args.push(&exact);
        let mut request = self.runner.request(&args, super::DIFF_OUTPUT, true, false);
        request
            .env
            .retain(|(name, _)| name != "GIT_LITERAL_PATHSPECS");
        request
            .env
            .push(("GIT_LITERAL_PATHSPECS".into(), "0".into()));
        let output = check(self.runner.read_request(request.clone()).await?, false)?;
        let cut = output.truncated || output.stopped_at_cap;
        let diff = parse_diff_with_numstat(path, &output.stdout, cut)?;
        match self
            .check_diff_content(&diff, &output, request, false)
            .await
        {
            Ok(()) => Ok(CommittedPreview::Diff(diff)),
            // The private-key check refuses with this message; keep the reason, drop the patch.
            Err(GitError::Unavailable(reason)) if reason == PROTECTED_FILE => {
                Ok(CommittedPreview::Unavailable(reason))
            }
            Err(error) => Err(error),
        }
    }
}

/// The first `MAX_COMMITTED_FILES` entries of a `git diff --numstat -z` listing and the number
/// of complete records in it. A `capped` listing may end inside a record: only the records up
/// to its last NUL count. A name that cannot be previewed on a host of `family` is listed as
/// unavailable. O(n) in the listing.
fn committed_entries(
    stdout: &[u8],
    capped: bool,
    family: tauminus_domain::OsFamily,
) -> Result<(Vec<CommittedEntry>, usize), GitError> {
    // Each record ends with NUL without renames.
    let complete = if capped {
        stdout
            .iter()
            .rposition(|&b| b == 0)
            .map_or(&[][..], |end| &stdout[..=end])
    } else {
        stdout
    };
    let mut total = 0_usize;
    let mut files = Vec::new();
    visit_numstat_z(complete, |name, _, stats| {
        total += 1;
        if files.len() >= MAX_COMMITTED_FILES {
            return;
        }
        let (path, unavailable) = match std::str::from_utf8(name) {
            Err(_) => (
                String::from_utf8_lossy(name).into_owned(),
                Some("The filename is not UTF-8.".to_owned()),
            ),
            Ok(path) if super::operand(family, path).is_err() => (
                path.to_owned(),
                Some("The filename is not valid on this host.".to_owned()),
            ),
            Ok(path) if super::protected_git_filename(path) => {
                (path.to_owned(), Some(PROTECTED_FILE.to_owned()))
            }
            Ok(path) => (path.to_owned(), None),
        };
        files.push(CommittedEntry {
            path,
            stats,
            unavailable,
        });
    })?;
    Ok((files, total))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauminus_domain::OsFamily;

    #[test]
    fn a_listing_cut_at_its_byte_cap_keeps_only_complete_records() {
        let listing = b"1\t1\ta.txt\x002\t0\tb.txt\x003\t1\tc.t";
        let (files, total) = committed_entries(listing, true, OsFamily::Posix).unwrap();
        assert_eq!(total, 2);
        assert_eq!(
            files.iter().map(|f| f.path.as_str()).collect::<Vec<_>>(),
            ["a.txt", "b.txt"]
        );
        assert!(files.iter().all(|f| f.unavailable.is_none()));
        // A listing cut before its first NUL lists nothing.
        assert_eq!(
            committed_entries(b"1\t1\ta.t", true, OsFamily::Posix).unwrap(),
            (Vec::new(), 0)
        );
        // The same bytes from a listing that was not cut are malformed.
        assert!(committed_entries(listing, false, OsFamily::Posix).is_err());
    }

    #[test]
    fn a_listing_cut_at_its_byte_cap_reports_its_total_as_unknown() {
        let listing = b"1\t1\ta.txt\x002\t0\tb.txt\x003\t1\tc.t";
        let (files, total) = committed_entries(listing, true, OsFamily::Posix).unwrap();
        let cut = CommittedComparison::listed("base".into(), "head".into(), files, total, true);
        assert_eq!(cut.total_files, 2);
        assert!(!cut.total_known, "two complete records are a lower bound");
        assert!(cut.truncated);
        // A complete listing knows its total, whether or not every file is returned.
        let whole = b"1\t1\ta.txt\x002\t0\tb.txt\x00";
        let (files, total) = committed_entries(whole, false, OsFamily::Posix).unwrap();
        let listed = CommittedComparison::listed("base".into(), "head".into(), files, total, false);
        assert!(listed.total_known);
        assert!(!listed.truncated);
        assert_eq!(listed.total_files, 2);
    }

    #[test]
    fn a_name_the_host_cannot_take_is_listed_without_a_preview() {
        let listing = b"1\t0\tdir\\..\\notes.txt\x001\t0\tok.txt\x00";
        let (files, total) = committed_entries(listing, false, OsFamily::Windows).unwrap();
        assert_eq!(total, 2);
        assert_eq!(files[0].path, "dir\\..\\notes.txt");
        assert_eq!(
            files[0].unavailable.as_deref(),
            Some("The filename is not valid on this host.")
        );
        assert_eq!(files[1].unavailable, None);
        // On a POSIX host a backslash is part of the name.
        let (files, _) = committed_entries(listing, false, OsFamily::Posix).unwrap();
        assert_eq!(files[0].unavailable, None);
    }
}
