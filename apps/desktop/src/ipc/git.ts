// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { commands } from "./bindings.ts";
import type {
  CommandError,
  GitBranchView,
  GitCommitTrees,
  GitCommitView,
  GitDiffScopeSpec,
  GitDiffView,
  GitPushView,
  GitRefreshTriggerSpec,
  GitStatusEntryView,
  GitStatusView,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type {
  GitBranchView,
  GitCommitTrees,
  GitCommitView,
  GitDiffContentView,
  GitDiffHunkView,
  GitDiffScopeSpec,
  GitDiffView,
  GitFileStateSpec,
  GitPushView,
  GitRefreshTriggerSpec,
  GitStatusEntryView,
  GitStatusView,
} from "./bindings.ts";

export interface GitClient {
  status(
    projectId: string,
    trigger: GitRefreshTriggerSpec,
    withCounts?: boolean,
  ): Promise<GitStatusView>;
  diff(projectId: string, path: string, scope?: GitDiffScopeSpec): Promise<GitDiffView>;
  stage(projectId: string, paths: readonly string[], review: GitBranchView): Promise<void>;
  unstage(projectId: string, paths: readonly string[], review: GitBranchView): Promise<void>;
  selectCommitTree(
    projectId: string,
    stage: readonly string[],
    unstage: readonly string[],
    statusId: string,
    review: GitBranchView,
    expected: GitCommitTrees | null,
  ): Promise<GitCommitTrees>;
  /** With `amend`, the commit replaces the last one, which must not be pushed yet. */
  commit(
    projectId: string,
    message: string,
    amend: boolean,
    review: GitBranchView,
    expectedTree?: string,
  ): Promise<GitCommitView>;
  /**
   * The files a commit of `tree` (from `selectCommitTree`) changes against
   * `parent`, the reviewed HEAD (null on an unborn branch), renames found.
   * Fails when HEAD moved since. Read only; the index is not touched.
   */
  commitTreeChanges(
    projectId: string,
    tree: string,
    parent: string | null,
  ): Promise<GitStatusEntryView[]>;
  /** Pushes the branch to its upstream; never forced. */
  push(projectId: string, review: GitBranchView): Promise<GitPushView>;
  /** Returns tracked files to HEAD; their local changes are lost. */
  rollback(projectId: string, paths: readonly string[], review: GitBranchView): Promise<void>;
  /** The last commit's message, for an amend to start from; null before the first commit. */
  headMessage(projectId: string): Promise<string | null>;
  /**
   * Which of `paths` (repository-relative; the entries of one folder, at
   * most 2,000) Git ignores, for the Files tree to dim. Tracked files are
   * never reported.
   */
  ignored(projectId: string, paths: readonly string[]): Promise<string[]>;
  pullRequestText(projectId: string, base: string): Promise<string>;
}

type Result<T> = Promise<{ status: "ok"; data: T } | { status: "error"; error: CommandError }>;

async function unwrap<T>(result: Result<T>): Promise<T> {
  const outcome = await result;
  if (outcome.status === "error") throw new SessionCommandError(outcome.error);
  return outcome.data;
}

export const tauriGit: GitClient = {
  status: (projectId, trigger, withCounts = false) =>
    unwrap(commands.gitStatus(projectId, trigger, withCounts)),
  diff: (projectId, path, scope) => unwrap(commands.gitDiff(projectId, path, scope ?? null)),
  stage: (projectId, paths, review) =>
    unwrap(commands.gitStage(projectId, [...paths], review)).then(() => {}),
  unstage: (projectId, paths, review) =>
    unwrap(commands.gitUnstage(projectId, [...paths], review)).then(() => {}),
  selectCommitTree: (projectId, stage, unstage, statusId, review, expected) =>
    unwrap(
      commands.gitSelectCommitTree(projectId, review, {
        stage: [...stage],
        unstage: [...unstage],
        statusId,
        expected,
      }),
    ),
  commit: (projectId, message, amend, review, expectedTree) =>
    unwrap(commands.gitCommit(projectId, message, amend, review, expectedTree ?? null)),
  commitTreeChanges: (projectId, tree, parent) =>
    unwrap(commands.gitCommitTreeChanges(projectId, tree, parent)),
  push: (projectId, review) => unwrap(commands.gitPush(projectId, review)),
  rollback: (projectId, paths, review) =>
    unwrap(commands.gitRollback(projectId, [...paths], review)).then(() => {}),
  headMessage: (projectId) => unwrap(commands.gitHeadMessage(projectId)),
  ignored: (projectId, paths) => unwrap(commands.gitIgnored(projectId, [...paths])),
  pullRequestText: (projectId, base) => unwrap(commands.gitPullRequestText(projectId, base)),
};
