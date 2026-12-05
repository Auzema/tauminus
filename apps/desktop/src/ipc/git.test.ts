// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";

import { FakeGitClient } from "./fake-git.ts";
import { tauriGit } from "./git.ts";

afterEach(() => {
  vi.unstubAllGlobals();
  vi.unstubAllEnvs();
});

it.each([undefined, true])(
  "forwards the count request (%s) and preserves git_status errors",
  async (withCounts) => {
    vi.stubGlobal("window", { crypto: globalThis.crypto });
    mockIPC((command, args) => {
      expect(command).toBe("git_status");
      expect(args).toEqual({
        projectId: "plain",
        trigger: "manual",
        withCounts: withCounts ?? false,
      });
      return Promise.reject({ code: "not_a_repository", message: "No Git repository" });
    });
    await expect(tauriGit.status("plain", "manual", withCounts)).rejects.toMatchObject({
      code: "not_a_repository",
      message: "No Git repository",
    });
  },
);

it("stages, unstages, and commits files in the fake project", async () => {
  const git = new FakeGitClient();
  await expect(git.status("not-a-repository", "manual")).rejects.toMatchObject({
    code: "not_a_repository",
  });
  const { entries } = await git.status("demo", "manual");
  const fresh = entries.find((entry) => entry.state === "untracked");
  if (!fresh) throw new Error("Expected an untracked file");
  await git.stage("demo", [fresh.path]);
  expect((await git.status("demo", "manual")).entries).toContainEqual(
    expect.objectContaining({ path: fresh.path, state: "added", staged: true }),
  );
  await git.unstage("demo", [
    fresh.path,
    ...entries.filter((entry) => entry.staged).map(({ path }) => path),
  ]);
  await expect(git.commit("demo", " \n")).rejects.toMatchObject({ code: "invalid_argument" });
  await expect(git.commit("demo", "subject")).rejects.toMatchObject({ code: "not_allowed" });
  await git.stage("demo", [fresh.path]);
  await git.stage("demo", ["conflict.txt"]);
  await expect(git.commit("demo", "subject\n\nbody")).resolves.toMatchObject({
    summary: "subject",
  });
  expect((await git.status("demo", "manual")).entries.some(({ path }) => path === fresh.path)).toBe(
    false,
  );
  expect((await git.status("another", "manual")).entries).toContainEqual(fresh);
});

it("returns only metadata for fake binary and oversized diffs", async () => {
  const git = new FakeGitClient();
  await expect(git.diff("demo", "image.png")).resolves.toMatchObject({
    content: { kind: "binary", stats: { binary: true } },
  });
  await expect(git.diff("demo", "large.txt")).resolves.toMatchObject({
    content: { kind: "tooLarge", limitBytes: 2_097_152 },
  });
  await expect(git.diff("demo", "large untracked.txt")).resolves.toMatchObject({
    content: { kind: "tooLarge", limitBytes: 2_097_152, stats: null },
  });
});

it("rejects unknown paths and distinguishes clean tracked files from missing paths", async () => {
  const git = new FakeGitClient();
  await expect(git.diff("demo", "missing.txt")).rejects.toMatchObject({
    code: "git_file_absent",
  });
  await expect(git.diff("demo", "../missing.txt")).rejects.toMatchObject({
    code: "invalid_argument",
  });
  await git.stage("demo", ["conflict.txt"]);
  await git.commit("demo", "resolve");
  await expect(git.diff("demo", "conflict.txt")).resolves.toMatchObject({
    content: { kind: "empty" },
  });
});

it("refuses to commit when conflicts remain even if other files are staged", async () => {
  const git = new FakeGitClient();
  await expect(git.commit("demo", "subject")).rejects.toMatchObject({ code: "not_allowed" });
});

it("unstages both sides of a rename without touching an unrelated staged file", async () => {
  const git = new FakeGitClient();
  await git.stage("demo", ["README.md"]);
  await git.unstage("demo", ["new name.txt"]);
  const status = await git.status("demo", "manual");
  expect(status.entries).toEqual(
    expect.arrayContaining([
      { path: "old name.txt", origPath: null, state: "deleted", staged: false, exactPath: true },
      { path: "new name.txt", origPath: null, state: "untracked", staged: false, exactPath: true },
      { path: "README.md", origPath: null, state: "modified", staged: true, exactPath: true },
    ]),
  );
});

it("reports a conflict for index diffs and conflict markers for the HEAD diff", async () => {
  const git = new FakeGitClient();
  await Promise.all(
    (["staged", "unstaged", "tabHead"] as const).map((scope) =>
      expect(git.diff("demo", "conflict.txt", scope)).resolves.toMatchObject({
        content: { kind: "conflicted" },
      }),
    ),
  );
  const { content } = await git.diff("demo", "conflict.txt", "head");
  expect(content.kind).toBe("patch");
  if (content.kind !== "patch") throw new Error("Expected a conflict marker patch");
  expect(content.hunks.flatMap(({ lines }) => lines.map(({ text }) => text))).toEqual(
    expect.arrayContaining(["<<<<<<< HEAD", "=======", ">>>>>>> branch"]),
  );
});

it("keeps the ahead count at zero without an upstream", async () => {
  const git = new FakeGitClient();
  await git.stage("demo", ["conflict.txt"]);
  await git.commit("demo", "subject");
  expect((await git.status("demo", "manual")).branch.ahead).toBe(0);
});

it("shares the same fake Git state across independently requested clients", async () => {
  vi.stubEnv("MODE", "e2e");
  const { gitClient } = await import("./index.ts");
  const first = await gitClient();
  const second = await gitClient();
  await first.stage("shared-git", ["README.md"]);
  expect((await second.status("shared-git", "manual")).entries).toContainEqual(
    expect.objectContaining({ path: "README.md", staged: true }),
  );
});
