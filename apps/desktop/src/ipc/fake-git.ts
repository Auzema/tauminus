// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type {
  GitClient,
  GitBranchView,
  GitCommitTrees,
  GitCommitView,
  GitDiffScopeSpec,
  GitDiffView,
  GitFileStateSpec,
  GitPushView,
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

const FAKE_IGNORED = new Set(["node_modules", "dist", "target", ".env.local"]);

function stagedTree(status: GitStatusView): string {
  return JSON.stringify(status.entries.filter(({ staged }) => staged));
}

function changedIndex(): SessionCommandError {
  return new SessionCommandError({
    code: "unavailable",
    message: "The Git index or selected contents changed. Refresh Changes and review again.",
  });
}

export class FakeGitClient implements GitClient {
  async pullRequestText(projectId: string, base: string): Promise<string> {
    const branch = this.#project(projectId).branch.name;
    if (base === branch || !branch) throw invalid("No branch comparison is available");
    return `## Summary\n\nCompare ${branch} with ${base}.\n`;
  }

  readonly #projects = new Map<string, GitStatusView>();
  readonly #tracked = new Map<string, Set<string>>();
  /** What each previewed commit tree changes against HEAD: its staged entries. */
  readonly #trees = new Map<string, GitStatusEntryView[]>();
  /** The last commit message per project, for an amend. */
  #revision = 0;
  readonly #last = new Map<string, string>();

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
      reviewId: "",
      branch: {
        name: "main",
        // A branch that was never pushed has no upstream.
        upstream: projectId === "no-upstream" ? null : "origin/main",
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
      status.reviewId = JSON.stringify(status.entries);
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

  #reviewed(projectId: string, review?: GitBranchView): GitStatusView {
    const status = this.#project(projectId);
    const branch = status.branch;
    if (
      review &&
      (review.name !== branch.name ||
        review.detached !== branch.detached ||
        review.oid !== branch.oid ||
        review.upstream !== branch.upstream)
    ) {
      throw new SessionCommandError({
        code: "unavailable",
        message: "The Git branch, HEAD or upstream changed. Refresh Changes and review again.",
      });
    }
    return status;
  }

  stage(projectId: string, paths: readonly string[], review?: GitBranchView): Promise<void> {
    return this.#updateIndex(projectId, paths, true, review);
  }

  unstage(projectId: string, paths: readonly string[], review?: GitBranchView): Promise<void> {
    return this.#updateIndex(projectId, paths, false, review);
  }

  #updateIndex(
    projectId: string,
    paths: readonly string[],
    staged: boolean,
    review?: GitBranchView,
  ): Promise<void> {
    return Promise.resolve().then(() => {
      if (!paths.length || paths.length > 20_000)
        throw invalid("Select between 1 and 20,000 files");
      paths.forEach(validatePath);
      const status = this.#reviewed(projectId, review);
      this.#applyIndex(status, paths, staged);
    });
  }

  #applyIndex(status: GitStatusView, paths: readonly string[], staged: boolean) {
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
  }

  async selectCommitTree(
    projectId: string,
    stage: readonly string[],
    unstage: readonly string[],
    statusId: string,
    review: GitBranchView,
    expected: GitCommitTrees | null,
  ): Promise<GitCommitTrees> {
    const status = this.#reviewed(projectId, review);
    const selected = structuredClone(status);
    this.#applyIndex(selected, unstage, false);
    this.#applyIndex(selected, stage, true);
    const trees = { before: stagedTree(status), after: stagedTree(selected) };
    if (
      statusId !== JSON.stringify(status.entries) ||
      (expected && (expected.before !== trees.before || expected.after !== trees.after))
    )
      throw changedIndex();
    if (expected) Object.assign(status, selected);
    this.#trees.set(
      trees.after,
      selected.entries.filter(({ staged }) => staged),
    );
    return trees;
  }

  /** The fake's tree is its staged entries, each one a change against HEAD. */
  commitTreeChanges(
    projectId: string,
    tree: string,
    parent: string | null,
  ): Promise<GitStatusEntryView[]> {
    return Promise.resolve().then(() => {
      if (this.#project(projectId).branch.oid !== parent)
        throw new SessionCommandError({
          code: "unavailable",
          message: "The branch moved. Refresh and draft again.",
        });
      const entries = this.#trees.get(tree);
      if (!entries) throw invalid("Unknown commit tree");
      return entries.map(({ path, origPath, state, exactPath }) => ({
        path,
        origPath,
        state,
        staged: true,
        exactPath,
      }));
    });
  }

  commit(
    projectId: string,
    message: string,
    amend = false,
    review?: GitBranchView,
    expectedTree?: string,
  ): Promise<GitCommitView> {
    return Promise.resolve().then(() => {
      const text = message.trim();
      if (!text || message.includes("\0") || encoder.encode(message).length > 64 * 1024) {
        throw invalid("Enter a valid commit message");
      }
      const status = this.#reviewed(projectId, review);
      if (expectedTree !== undefined && expectedTree !== stagedTree(status)) throw changedIndex();
      if (status.entries.some((e) => e.staged && !e.exactPath)) {
        throw invalid(
          "A staged filename cannot be displayed exactly. Unstage it in a terminal before committing or amending.",
        );
      }
      if (status.entries.some(({ state }) => state === "conflicted")) {
        throw new SessionCommandError({
          code: "not_allowed",
          message: "Git conflict resolution is in progress",
        });
      }
      if (amend && (!this.#last.has(projectId) || status.branch.ahead === 0)) {
        throw new SessionCommandError({
          code: "unavailable",
          message: this.#last.has(projectId)
            ? "The last commit is already pushed; amending it needs a force push from a terminal"
            : "There is no commit to amend yet",
        });
      }
      if (!amend && !status.entries.some(({ staged }) => staged)) {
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
      if (status.branch.upstream !== null && !amend) status.branch.ahead += 1;
      this.#last.set(projectId, text);
      status.branch.oid = (++this.#revision).toString(16).padStart(40, "0");
      return {
        oid: status.branch.oid,
        branch: status.branch.name,
        fileCount,
        summary: text.split("\n", 1)[0] ?? text,
      };
    });
  }

  push(projectId: string, review?: GitBranchView): Promise<GitPushView> {
    return Promise.resolve().then(() => {
      const { branch } = this.#reviewed(projectId, review);
      if (branch.upstream === null || branch.name === null) {
        throw new SessionCommandError({
          code: "unavailable",
          message: "main has no upstream branch; push it once from a terminal with git push -u",
        });
      }
      if (branch.ahead === 0) {
        throw new SessionCommandError({
          code: "not_allowed",
          message: "There are no commits to push",
        });
      }
      const commits = branch.ahead;
      branch.ahead = 0;
      return { branch: branch.name, upstream: branch.upstream, commits };
    });
  }

  headMessage(projectId: string): Promise<string | null> {
    return Promise.resolve().then(() => {
      const { branch } = this.#project(projectId);
      return branch.oid === null ? null : (this.#last.get(projectId) ?? "Initial commit");
    });
  }

  /** Build output and dependencies are ignored here, as a typical .gitignore has them. */
  ignored(projectId: string, paths: readonly string[]): Promise<string[]> {
    return Promise.resolve().then(() => {
      this.#project(projectId);
      if (paths.length > 2_000) throw invalid("Ask about at most 2,000 paths");
      paths.forEach(validatePath);
      const tracked = this.#tracked.get(projectId);
      return paths.filter(
        (path) =>
          !tracked?.has(path) &&
          path.split("/").some((part) => FAKE_IGNORED.has(part) || part.endsWith(".log")),
      );
    });
  }

  rollback(projectId: string, paths: readonly string[], review?: GitBranchView): Promise<void> {
    return Promise.resolve().then(() => {
      if (!paths.length || paths.length > 20_000)
        throw invalid("Select between 1 and 20,000 files");
      paths.forEach(validatePath);
      const status = this.#reviewed(projectId, review);
      const selected = new Set(paths);
      const chosen = status.entries.filter((file) => selected.has(file.path));
      const refused = chosen.find((file) => file.state !== "modified" && file.state !== "deleted");
      if (refused || new Set(chosen.map((file) => file.path)).size !== selected.size) {
        throw new SessionCommandError({
          code: "unavailable",
          message:
            (refused?.path ?? "A selected file") + " has no committed version to roll back to",
        });
      }
      status.entries = status.entries.filter((file) => !selected.has(file.path));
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
