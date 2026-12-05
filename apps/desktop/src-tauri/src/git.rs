// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Changes commands. Project IDs are resolved by the backend before Git runs.

use std::sync::Arc;

use serde::{Deserialize, Serialize};
use specta::Type;
use tauminus_app::{CachedGitStatus, GitChanges, GitError, ProjectScope};
use tauminus_domain::ProjectId;
use tauminus_domain::git_status::{
    DiffContent, DiffHunk, DiffLine, DiffLineKind, DiffScope, DiffStats, FileDiff, GitBranch,
    GitFileState, GitStatusEntry, RefreshTrigger,
};
use tauri::State;

use crate::ipc::{CommandError, ErrorCode};
use crate::projects::ProjectsState;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum GitRefreshTriggerSpec {
    OpenChanges,
    EditorSaved,
    CommandEnded,
    AgentTurnEnded,
    Manual,
}

impl From<GitRefreshTriggerSpec> for RefreshTrigger {
    fn from(trigger: GitRefreshTriggerSpec) -> Self {
        match trigger {
            GitRefreshTriggerSpec::OpenChanges => Self::OpenChanges,
            GitRefreshTriggerSpec::EditorSaved => Self::EditorSaved,
            GitRefreshTriggerSpec::CommandEnded => Self::CommandEnded,
            GitRefreshTriggerSpec::AgentTurnEnded => Self::AgentTurnEnded,
            GitRefreshTriggerSpec::Manual => Self::Manual,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum GitDiffScopeSpec {
    Head,
    TabHead,
    Staged,
    Unstaged,
}

impl From<GitDiffScopeSpec> for DiffScope {
    fn from(scope: GitDiffScopeSpec) -> Self {
        match scope {
            GitDiffScopeSpec::Head => Self::Head,
            GitDiffScopeSpec::TabHead => Self::TabHead,
            GitDiffScopeSpec::Staged => Self::Staged,
            GitDiffScopeSpec::Unstaged => Self::Unstaged,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum GitFileStateSpec {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    Conflicted,
}

impl From<GitFileState> for GitFileStateSpec {
    fn from(state: GitFileState) -> Self {
        match state {
            GitFileState::Modified => Self::Modified,
            GitFileState::Added => Self::Added,
            GitFileState::Deleted => Self::Deleted,
            GitFileState::Renamed => Self::Renamed,
            GitFileState::Untracked => Self::Untracked,
            GitFileState::Conflicted => Self::Conflicted,
        }
    }
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GitBranchView {
    name: Option<String>,
    oid: Option<String>,
    detached: bool,
    upstream: Option<String>,
    ahead: u32,
    behind: u32,
}

impl From<GitBranch> for GitBranchView {
    fn from(branch: GitBranch) -> Self {
        Self {
            name: branch.name,
            oid: branch.oid,
            detached: branch.detached,
            upstream: branch.upstream,
            ahead: branch.ahead,
            behind: branch.behind,
        }
    }
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GitStatusEntryView {
    path: String,
    orig_path: Option<String>,
    state: GitFileStateSpec,
    staged: bool,
    exact_path: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stats: Option<GitDiffStatsView>,
}

impl From<GitStatusEntry> for GitStatusEntryView {
    fn from(entry: GitStatusEntry) -> Self {
        Self {
            path: entry.path,
            orig_path: entry.orig_path,
            state: entry.state.into(),
            staged: entry.staged,
            exact_path: entry.exact_path,
            stats: entry.stats.map(Into::into),
        }
    }
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GitStatusView {
    repo_root: String,
    branch: GitBranchView,
    entries: Vec<GitStatusEntryView>,
    truncated: bool,
    stale: bool,
}

impl From<CachedGitStatus> for GitStatusView {
    fn from(cached: CachedGitStatus) -> Self {
        let status = Arc::unwrap_or_clone(cached.status);
        Self {
            repo_root: status.repo_root,
            branch: status.branch.into(),
            entries: status.entries.into_iter().map(Into::into).collect(),
            truncated: status.truncated,
            stale: cached.stale,
        }
    }
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GitDiffStatsView {
    additions: u32,
    deletions: u32,
    binary: bool,
}

impl From<DiffStats> for GitDiffStatsView {
    fn from(stats: DiffStats) -> Self {
        Self {
            additions: stats.additions,
            deletions: stats.deletions,
            binary: stats.binary,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) enum GitDiffLineKindSpec {
    Context,
    Addition,
    Deletion,
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GitDiffLineView {
    kind: GitDiffLineKindSpec,
    old_line: Option<u32>,
    new_line: Option<u32>,
    text: String,
    no_newline: bool,
}

impl From<DiffLine> for GitDiffLineView {
    fn from(line: DiffLine) -> Self {
        let kind = match line.kind {
            DiffLineKind::Context => GitDiffLineKindSpec::Context,
            DiffLineKind::Addition => GitDiffLineKindSpec::Addition,
            DiffLineKind::Deletion => GitDiffLineKindSpec::Deletion,
        };
        Self {
            kind,
            old_line: line.old_line,
            new_line: line.new_line,
            text: line.text,
            no_newline: line.no_newline,
        }
    }
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GitDiffHunkView {
    header: String,
    old_start: u32,
    old_count: u32,
    new_start: u32,
    new_count: u32,
    lines: Vec<GitDiffLineView>,
}

impl From<DiffHunk> for GitDiffHunkView {
    fn from(hunk: DiffHunk) -> Self {
        Self {
            header: hunk.header,
            old_start: hunk.old_start,
            old_count: hunk.old_count,
            new_start: hunk.new_start,
            new_count: hunk.new_count,
            lines: hunk.lines.into_iter().map(Into::into).collect(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(crate) enum GitDiffContentView {
    Empty,
    Conflicted,
    Patch {
        hunks: Vec<GitDiffHunkView>,
        stats: GitDiffStatsView,
    },
    Binary {
        stats: GitDiffStatsView,
    },
    TooLarge {
        limit_bytes: u32,
        stats: Option<GitDiffStatsView>,
    },
}

impl From<DiffContent> for GitDiffContentView {
    fn from(content: DiffContent) -> Self {
        match content {
            DiffContent::Empty => Self::Empty,
            DiffContent::Conflicted => Self::Conflicted,
            DiffContent::Patch { hunks, stats } => Self::Patch {
                hunks: hunks.into_iter().map(Into::into).collect(),
                stats: stats.into(),
            },
            DiffContent::Binary { stats } => Self::Binary {
                stats: stats.into(),
            },
            DiffContent::TooLarge { limit_bytes, stats } => Self::TooLarge {
                limit_bytes,
                stats: stats.map(Into::into),
            },
        }
    }
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GitDiffView {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    metadata: Vec<String>,
    path: String,
    orig_path: Option<String>,
    content: GitDiffContentView,
}

impl From<FileDiff> for GitDiffView {
    fn from(diff: FileDiff) -> Self {
        Self {
            metadata: diff.metadata,
            path: diff.path,
            orig_path: diff.orig_path,
            content: diff.content.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Type)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GitCommitView {
    summary: String,
    branch: Option<String>,
    file_count: Option<u32>,
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn git_status(
    projects: State<'_, ProjectsState>,
    git: State<'_, Arc<GitChanges>>,
    project_id: String,
    trigger: GitRefreshTriggerSpec,
    with_counts: Option<bool>,
) -> Result<GitStatusView, CommandError> {
    let (id, scope) = resolve_project(&projects, &project_id)?;
    git.status_with_counts(&id, &scope, trigger.into(), with_counts.unwrap_or(false))
        .await
        .map(Into::into)
        .map_err(CommandError::from)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn git_diff(
    projects: State<'_, ProjectsState>,
    git: State<'_, Arc<GitChanges>>,
    project_id: String,
    path: String,
    scope: Option<GitDiffScopeSpec>,
) -> Result<GitDiffView, CommandError> {
    let (id, project) = resolve_project(&projects, &project_id)?;
    git.diff(
        &id,
        &project,
        &path,
        scope.map(Into::into).unwrap_or_default(),
    )
    .await
    .map(Into::into)
    .map_err(CommandError::from)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn git_stage(
    projects: State<'_, ProjectsState>,
    git: State<'_, Arc<GitChanges>>,
    project_id: String,
    paths: Vec<String>,
) -> Result<(), CommandError> {
    let (id, scope) = resolve_project(&projects, &project_id)?;
    git.stage(&id, &scope, &paths)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn git_unstage(
    projects: State<'_, ProjectsState>,
    git: State<'_, Arc<GitChanges>>,
    project_id: String,
    paths: Vec<String>,
) -> Result<(), CommandError> {
    let (id, scope) = resolve_project(&projects, &project_id)?;
    git.unstage(&id, &scope, &paths)
        .await
        .map_err(CommandError::from)
}

#[tauri::command]
#[specta::specta]
pub(crate) async fn git_commit(
    projects: State<'_, ProjectsState>,
    git: State<'_, Arc<GitChanges>>,
    project_id: String,
    message: String,
) -> Result<GitCommitView, CommandError> {
    let (id, scope) = resolve_project(&projects, &project_id)?;
    let result = git
        .commit(&id, &scope, &message)
        .await
        .map_err(CommandError::from)?;
    Ok(GitCommitView {
        summary: result.summary,
        branch: result.branch,
        file_count: result.file_count,
    })
}

fn resolve_project(
    projects: &ProjectsState,
    project_id: &str,
) -> Result<(ProjectId, ProjectScope), CommandError> {
    let id = ProjectId::parse(project_id)
        .map_err(|e| CommandError::new(ErrorCode::InvalidArgument, e.to_string()))?;
    let project = projects
        .projects()?
        .find(&id)
        .map_err(|e| CommandError::new(ErrorCode::NotFound, e.to_string()))?;
    Ok((
        id,
        ProjectScope {
            host: project.host,
            root: project.path,
        },
    ))
}

impl From<GitError> for CommandError {
    fn from(error: GitError) -> Self {
        let code = match error {
            GitError::NotARepository => ErrorCode::NotARepository,
            GitError::FileNotFound => ErrorCode::GitFileAbsent,
            GitError::NothingStaged | GitError::OperationInProgress(_) => ErrorCode::NotAllowed,
            GitError::EmptyCommitMessage
            | GitError::InvalidCommitMessage
            | GitError::InvalidPath(_)
            | GitError::InvalidSelection => ErrorCode::InvalidArgument,
            GitError::Unreachable(_) => ErrorCode::ConnectFailed,
            GitError::Unavailable(_) | GitError::ScopeChanged(_) => ErrorCode::Unavailable,
            GitError::TimedOut => ErrorCode::TimedOut,
            GitError::Parse(_) => ErrorCode::ProtocolError,
            GitError::CommandFailed { .. } => ErrorCode::Internal,
        };
        Self::new(code, error.to_string())
    }
}
