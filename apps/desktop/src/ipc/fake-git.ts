// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type {
  GitClient,
  GitCommitView,
  GitDiffScopeSpec,
  GitDiffView,
  GitFileStateSpec,
  GitStatusEntryView,
  GitRefreshTriggerSpec,
  GitStatusView,
} from "./git.ts";
import { SessionCommandError } from "./sessions.ts";

const encoder = new TextEncoder();

function entry(
  path: string,
  state: GitFileStateSpec,
  staged = false,
  origPath: string | null = null,
): GitStatusEntryView {
  return { path, state, staged, origPath, exactPath: true };
}

function validatePath(path: string) {
  if (
    encoder.encode(path).length > 4096 ||
    path.includes("\0") ||
    path.split("/").some((part) => part === "" || part === "." || part === "..")
  ) {
    throw invalid("Expected a repository-relative path");
  }
}

function invalid(message: string): SessionCommandError {
  return new SessionCommandError({ code: "invalid_argument", message });
}

export class FakeGitClient implements GitClient {
  readonly #projects = new Map<string, GitStatusView>();
  readonly #tracked = new Map<string, Set<string>>();

  #project(projectId: string): GitStatusView {
    if (projectId === "not-a-repository" || projectId === "home") {
      throw new SessionCommandError({
        code: "not_a_repository",
        message: "The project folder is not in a Git repository",
      });
    }
    const existing = this.#projects.get(projectId);
    if (existing) return existing;
    const status: GitStatusView = {
      repoRoot: "/demo",
      branch: {
        name: "main",
        upstream: null,
        oid: "1111111",
        detached: false,
        ahead: 0,
        behind: 0,
      },
      entries: [
        entry("README.md", "modified"),
        entry("new notes.txt", "untracked"),
        entry("conflict.txt", "conflicted"),
        entry("new name.txt", "renamed", true, "old name.txt"),
        entry("renamed in worktree.txt", "renamed", false, "worktree original.txt"),
        entry("image.png", "modified"),
        entry("large.txt", "modified"),
        entry("large untracked.txt", "untracked"),
      ],
      truncated: false,
      stale: false,
    };
    this.#projects.set(projectId, status);
    this.#tracked.set(
      projectId,
      new Set(
        status.entries.flatMap((file) => {
          if (file.origPath !== null) return [file.origPath];
          return file.state === "untracked" ? [] : [file.path];
        }),
      ),
    );
    return status;
  }

  status(
    projectId: string,
    _trigger: GitRefreshTriggerSpec,
    withCounts = false,
  ): Promise<GitStatusView> {
    return Promise.resolve().then(() => {
      const status = structuredClone(this.#project(projectId));
      if (withCounts)
        for (const file of status.entries) {
          if (file.state !== "conflicted" && file.path !== "large untracked.txt") {
            file.stats =
              file.path === "large.txt"
                ? { additions: 200000, deletions: 2, binary: false }
                : { additions: 1, deletions: 0, binary: file.path === "image.png" };
          }
        }
      return status;
    });
  }

  diff(projectId: string, path: string, scope: GitDiffScopeSpec = "head"): Promise<GitDiffView> {
    return Promise.resolve().then(() => {
      validatePath(path);
      const entries = this.#project(projectId).entries;
      const file = entries.find(
        (candidate) =>
          candidate.path === path &&
          (scope === "head" ||
            scope === "tabHead" ||
            candidate.state === "conflicted" ||
            candidate.staged === (scope === "staged")),
      );
      const diff = { path, origPath: file?.origPath ?? null };
      if (!file) {
        if (
          !this.#tracked.get(projectId)?.has(path) &&
          !entries.some((candidate) => candidate.path === path || candidate.origPath === path)
        ) {
          const directory = [
            ...(this.#tracked.get(projectId) ?? []),
            ...entries.map((candidate) => candidate.path),
          ].some((filePath) => filePath.startsWith(path + "/"));
          if (directory) throw invalid("Git path identifies a directory");
          throw new SessionCommandError({
            code: "git_file_absent",
            message: "Git path does not identify a file",
          });
        }
        return { ...diff, content: { kind: "empty" } };
      }
      if (file.state === "conflicted" && scope !== "head") {
        return { ...diff, content: { kind: "conflicted" } };
      }
      if (path === "image.png") {
        return {
          ...diff,
          content: { kind: "binary", stats: { additions: 0, deletions: 0, binary: true } },
        };
      }
      if (path === "large.txt" || path === "large untracked.txt") {
        return {
          ...diff,
          content: {
            kind: "tooLarge",
            limitBytes: 2_097_152,
            stats:
              path === "large.txt" ? { additions: 200_000, deletions: 2, binary: false } : null,
          },
        };
      }
      const additions =
        file.state === "conflicted"
          ? ["<<<<<<< HEAD", "Updated content", "=======", "Incoming content", ">>>>>>> branch"]
          : ["Updated content"];
      return {
        ...diff,
        content: {
          kind: "patch",
          stats: { additions: additions.length, deletions: 0, binary: false },
          hunks: [
            {
              header:
                additions.length === 1 ? "@@ -0,0 +1 @@" : `@@ -0,0 +1,${additions.length} @@`,
              oldStart: 0,
              oldCount: 0,
              newStart: 1,
              newCount: additions.length,
              lines: additions.map((text, index) => ({
                kind: "addition" as const,
                text,
                oldLine: null,
                newLine: index + 1,
                noNewline: false,
              })),
            },
          ],
        },
      };
    });
  }

  stage(projectId: string, paths: readonly string[]): Promise<void> {
    return this.#updateIndex(projectId, paths, true);
  }

  unstage(projectId: string, paths: readonly string[]): Promise<void> {
    return this.#updateIndex(projectId, paths, false);
  }

  #updateIndex(projectId: string, paths: readonly string[], staged: boolean): Promise<void> {
    return Promise.resolve().then(() => {
      if (!paths.length || paths.length > 20_000)
        throw invalid("Select between 1 and 20,000 files");
      paths.forEach(validatePath);
      const status = this.#project(projectId);
      const selected = new Set(paths);
      for (const file of status.entries) {
        if (file.staged === staged || file.origPath === null) continue;
        if (selected.has(file.path) || selected.has(file.origPath)) selected.add(file.path);
      }
      const entries = status.entries.filter(
        (file) =>
          !selected.has(file.path) ||
          !status.entries.some((other) => other.path === file.path && other.staged !== staged) ||
          file.staged !== staged,
      );
      status.entries = entries.flatMap((file) => {
        if (!selected.has(file.path) || file.staged === staged) return [file];
        if (!staged && file.state === "renamed" && file.origPath !== null) {
          return [entry(file.origPath, "deleted"), entry(file.path, "untracked")];
        }
        if (file.state === "untracked" || file.state === "added") {
          file.state = staged ? "added" : "untracked";
        } else if (file.state === "conflicted" && staged) {
          file.state = "modified";
        }
        file.staged = staged;
        return [file];
      });
    });
  }

  commit(projectId: string, message: string): Promise<GitCommitView> {
    return Promise.resolve().then(() => {
      const text = message.trim();
      if (!text || message.includes("\0") || encoder.encode(message).length > 64 * 1024) {
        throw invalid("Enter a valid commit message");
      }
      const status = this.#project(projectId);
      if (status.entries.some(({ state }) => state === "conflicted")) {
        throw new SessionCommandError({
          code: "not_allowed",
          message: "Git conflict resolution is in progress",
        });
      }
      if (!status.entries.some(({ staged }) => staged)) {
        throw new SessionCommandError({
          code: "not_allowed",
          message: "No staged changes to commit",
        });
      }
      const tracked = this.#tracked.get(projectId);
      for (const file of status.entries.filter(({ staged }) => staged)) {
        if (file.origPath !== null) tracked?.delete(file.origPath);
        if (file.state === "deleted") tracked?.delete(file.path);
        else tracked?.add(file.path);
      }
      const fileCount = new Set(status.entries.filter((e) => e.staged).map((e) => e.path)).size;
      status.entries = status.entries.filter(({ staged }) => !staged);
      if (status.branch.upstream !== null) status.branch.ahead += 1;
      return { branch: status.branch.name, fileCount, summary: text.split("\n", 1)[0] ?? text };
    });
  }
}

const shared = new FakeGitClient();

export interface FakeGitFixture extends GitClient {
  saved(this: void, project: string, path: string, text: string): Promise<void>;
}

declare global {
  /** A repository supplied by a browser integration test, including its editor writes. */
  var tauminusGitFixture: FakeGitFixture | undefined;
}

export function sharedFakeGit(): GitClient {
  return globalThis.tauminusGitFixture ?? shared;
}
