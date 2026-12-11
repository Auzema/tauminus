// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { execFile } from "node:child_process";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { promisify } from "node:util";
import type { Page } from "@playwright/test";
import type { GitBranchView, GitStatusEntryView } from "../../src/ipc/git.ts";

import type { FakeGitFixture as Repository } from "../../src/ipc/fake-git.ts";
declare global {
  interface Window {
    m7Status: Repository["status"];
    m7Diff: Repository["diff"];
    m7Stage: Repository["stage"];
    m7Unstage: Repository["unstage"];
    m7SelectCommitTree: Repository["selectCommitTree"];
    m7CommitTreeChanges: Repository["commitTreeChanges"];
    m7Commit: Repository["commit"];
    m7Push: Repository["push"];
    m7Rollback: Repository["rollback"];
    m7HeadMessage: Repository["headMessage"];
    m7Ignored: Repository["ignored"];
    m7PullRequestText: Repository["pullRequestText"];
    m7Saved: Repository["saved"];
  }
}

function changedIndex() {
  return Error("The Git index or selected contents changed. Refresh Changes and review again.");
}

/** The Inspector and the Git panel share one scratch worktree with one tracked text file. */
export async function demoRepository(page: Page, root: string, original: string) {
  const path = "README.md";
  await mkdir(root, { recursive: true });
  const gitWithIndex = async (index: string | undefined, ...args: string[]) =>
    (
      await promisify(execFile)("git", args, {
        cwd: root,
        env: index ? { ...process.env, GIT_INDEX_FILE: index } : process.env,
      })
    ).stdout;
  const git = (...args: string[]) => gitWithIndex(undefined, ...args);
  const fileStatus = () => git("status", "--porcelain=v1", "--", path);
  const contents = () => readFile(join(root, path), "utf8");
  await git("init", "--quiet", "--initial-branch=main");
  await git("config", "user.name", "Tauminus demo");
  await git("config", "user.email", "demo@example.invalid");
  await git("config", "core.autocrlf", "false");
  await git("config", "commit.gpgsign", "false");
  await writeFile(join(root, path), original);
  await git("add", "--", path);
  await git("commit", "--quiet", "-m", "Initial README");

  const verify = (project: string, paths: readonly string[] = []) => {
    if (project !== "project-1" || paths.some((file) => file !== path))
      throw Error("Unexpected demo target");
  };
  const branch = async (): Promise<GitBranchView> => {
    const name = (await git("branch", "--show-current")).trim() || null;
    return {
      name,
      oid: (await git("rev-parse", "HEAD")).trim(),
      upstream: null,
      ahead: 0,
      behind: 0,
      detached: name === null,
    };
  };
  const verifyReview = async (review: GitBranchView) => {
    const current = await branch();
    if (
      review.name !== current.name ||
      review.oid !== current.oid ||
      review.upstream !== current.upstream
    )
      throw Error("The Git branch, HEAD or upstream changed. Refresh Changes and review again.");
  };
  let finishSave!: () => void;
  let observe!: () => void;
  const observedPendingSave = new Promise<void>((resolve) => {
    observe = resolve;
  });
  let saving = false;
  const pending = new Promise<void>((resolve) => {
    finishSave = resolve;
  });
  const noUpstream = (project: string): Promise<never> => {
    verify(project);
    return Promise.reject(new Error("main has no upstream branch; push it once from a terminal"));
  };
  const repo = {
    saved: async (project, file, text) => {
      verify(project, [file]);
      saving = true;
      await pending;
      await writeFile(join(root, file), text);
      saving = false;
    },
    status: async (project) => {
      verify(project);
      const state = await fileStatus();
      if (saving && !state) observe();
      const entries: GitStatusEntryView[] = [];
      for (const [column, staged] of [
        [0, true],
        [1, false],
      ] as const) {
        if (state[column] === "M")
          entries.push({ path, origPath: null, staged, exactPath: true, state: "modified" });
      }
      return {
        reviewId: state,
        repoRoot: "/demo",
        entries,
        truncated: false,
        stale: false,
        branch: await branch(),
      };
    },
    diff: async (project, file, scope) => {
      verify(project, [file]);
      const args = scope === "staged" ? ["--cached"] : scope === "unstaged" ? [] : ["HEAD"];
      const patch = await git("diff", "--no-ext-diff", "--unified=0", ...args, "--", file);
      if (!patch) return { path: file, origPath: null, content: { kind: "empty" } };
      // This repository's only edit appends one line. Use Git's hunk and line number.
      const result = /^(@@ -(\d+),0 \+(\d+)(?:,1)? @@)[^\n]*\n\+([^\n]*)$/mu.exec(patch);
      if (!result) throw Error("Unexpected demo patch: " + patch);
      const [, header = "", oldLine, firstLine, line = ""] = result;
      const newStart = Number(firstLine);
      return {
        path: file,
        origPath: null,
        content: {
          kind: "patch",
          stats: { additions: 1, deletions: 0, binary: false },
          hunks: [
            {
              header,
              oldStart: Number(oldLine),
              oldCount: 0,
              newStart,
              newCount: 1,
              lines: [
                {
                  kind: "addition",
                  text: line,
                  oldLine: null,
                  newLine: newStart,
                  noNewline: false,
                },
              ],
            },
          ],
        },
      };
    },
    pullRequestText: async (project, base) => {
      verify(project);
      if (base !== "main") throw Error("Base branch not found in this checkout");
      throw Error("This branch has no committed changes relative to the base");
    },
    stage: async (project, paths, review) => {
      await verifyReview(review);
      verify(project, paths);
      await git("add", "--", ...paths);
    },
    unstage: async (project, paths, review) => {
      await verifyReview(review);
      verify(project, paths);
      await git("restore", "--staged", "--", ...paths);
    },
    selectCommitTree: async (project, stage, unstage, statusId, review, expected) => {
      verify(project, [...stage, ...unstage]);
      await verifyReview(review);
      const before = (await git("write-tree")).trim();
      if ((await fileStatus()) !== statusId || (expected && expected.before !== before))
        throw changedIndex();
      const select = async (index?: string) => {
        if (unstage.length) await gitWithIndex(index, "restore", "--staged", "--", ...unstage);
        if (stage.length) await gitWithIndex(index, "add", "--", ...stage);
        return (await gitWithIndex(index, "write-tree")).trim();
      };
      const scratch = await mkdtemp(join(root, ".git", "selection-"));
      try {
        const index = join(scratch, "index");
        await gitWithIndex(index, "read-tree", before);
        const after = await select(index);
        if (expected && (expected.after !== after || (await select()) !== after))
          throw changedIndex();
        return { before, after };
      } finally {
        await rm(scratch, { recursive: true, force: true });
      }
    },
    commitTreeChanges: async (project, tree, parent) => {
      verify(project);
      if (!parent || parent !== (await branch()).oid) throw changedIndex();
      // The demo starts with one committed README and only edits that file.
      const status = (await git("diff", "--name-status", parent, tree, "--", path)).trimEnd();
      if (!status) return [];
      if (status !== `M\t${path}`) throw Error("Unexpected demo tree change: " + status);
      return [{ path, origPath: null, staged: true, exactPath: true, state: "modified" }];
    },
    commit: async (project, message, amend, review, expectedTree) => {
      await verifyReview(review);
      verify(project);
      if (expectedTree !== undefined && (await git("write-tree")).trim() !== expectedTree)
        throw changedIndex();
      await git("commit", "--quiet", ...(amend ? ["--amend"] : []), "-m", message);
      return {
        oid: (await git("rev-parse", "HEAD")).trim(),
        branch: review.name,
        fileCount: 1,
        summary: (await git("log", "-1", "--format=%s")).trimEnd(),
      };
    },
    push: noUpstream,
    headMessage: async (project) => {
      verify(project);
      return (await git("log", "-1", "--format=%B")).replace(/\n+$/u, "");
    },
    rollback: async (project, paths, review) => {
      await verifyReview(review);
      verify(project, paths);
      await git("restore", "--source=HEAD", "--staged", "--worktree", "--", ...paths);
    },
    // check-ignore exits 1 when nothing asked about is ignored.
    ignored: async (project, paths) => {
      verify(project, paths);
      if (!paths.length) return [];
      try {
        return (await git("check-ignore", "-z", "--", ...paths)).split("\0").filter(Boolean);
      } catch (error) {
        if (error instanceof Error && "code" in error && error.code === 1) return [];
        throw error;
      }
    },
  } satisfies Repository;
  await Promise.all([
    page.exposeFunction("m7Status", repo.status),
    page.exposeFunction("m7Diff", repo.diff),
    page.exposeFunction("m7Stage", repo.stage),
    page.exposeFunction("m7Unstage", repo.unstage),
    page.exposeFunction("m7SelectCommitTree", repo.selectCommitTree),
    page.exposeFunction("m7CommitTreeChanges", repo.commitTreeChanges),
    page.exposeFunction("m7Commit", repo.commit),
    page.exposeFunction("m7Push", repo.push),
    page.exposeFunction("m7Rollback", repo.rollback),
    page.exposeFunction("m7HeadMessage", repo.headMessage),
    page.exposeFunction("m7Ignored", repo.ignored),
    page.exposeFunction("m7PullRequestText", repo.pullRequestText),
    page.exposeFunction("m7Saved", repo.saved),
  ]);
  await page.addInitScript(() => {
    window.tauminusGitFixture = {
      status: (...args) => window.m7Status(...args),
      diff: (...args) => window.m7Diff(...args),
      stage: (...args) => window.m7Stage(...args),
      unstage: (...args) => window.m7Unstage(...args),
      selectCommitTree: (...args) => window.m7SelectCommitTree(...args),
      commitTreeChanges: (...args) => window.m7CommitTreeChanges(...args),
      commit: (...args) => window.m7Commit(...args),
      push: (...args) => window.m7Push(...args),
      rollback: (...args) => window.m7Rollback(...args),
      headMessage: (...args) => window.m7HeadMessage(...args),
      ignored: (...args) => window.m7Ignored(...args),
      pullRequestText: (...args) => window.m7PullRequestText(...args),
      saved: (...args) => window.m7Saved(...args),
    };
  });
  return { git, contents, finishSave, observedPendingSave };
}
