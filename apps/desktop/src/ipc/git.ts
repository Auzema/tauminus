// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { commands } from "./bindings.ts";
import type {
  CommandError,
  GitCommitView,
  GitDiffScopeSpec,
  GitDiffView,
  GitRefreshTriggerSpec,
  GitStatusView,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type {
  GitBranchView,
  GitCommitView,
  GitDiffContentView,
  GitDiffHunkView,
  GitDiffLineKindSpec,
  GitDiffLineView,
  GitDiffStatsView,
  GitDiffScopeSpec,
  GitDiffView,
  GitFileStateSpec,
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
  stage(projectId: string, paths: readonly string[]): Promise<void>;
  unstage(projectId: string, paths: readonly string[]): Promise<void>;
  commit(projectId: string, message: string): Promise<GitCommitView>;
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
  stage: (projectId, paths) => unwrap(commands.gitStage(projectId, [...paths])).then(() => {}),
  unstage: (projectId, paths) => unwrap(commands.gitUnstage(projectId, [...paths])).then(() => {}),
  commit: (projectId, message) => unwrap(commands.gitCommit(projectId, message)),
};
