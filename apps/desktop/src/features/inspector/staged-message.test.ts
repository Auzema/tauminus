// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it } from "vitest";
import type { GitStatusEntryView, GitStatusView } from "@/ipc/git.ts";
import { draftIncludedMessage, draftRequest, stagedMessage } from "./staged-message.ts";

const entry = (path: string): GitStatusEntryView => ({
  path,
  origPath: null,
  staged: true,
  exactPath: true,
  state: "modified",
});

it("distinguishes binary changes and unavailable counts from zero line changes", () => {
  const draft = stagedMessage([
    { ...entry("icon.png"), state: "added", stats: { binary: true, additions: 0, deletions: 0 } },
    { ...entry("old.txt"), state: "deleted" },
    { ...entry("mode.txt"), stats: { binary: false, additions: 0, deletions: 0 } },
  ]);
  expect(draft).toBe(
    "Update 3 staged files\n\n- Add icon.png (binary)\n- Delete old.txt\n- Update mode.txt (+0, -0)",
  );
});

it("keeps unusual names on their own line and bounds the draft for a large stage", () => {
  const entries = Array.from({ length: 15 }, (_, i) => entry(i + "-readme"));
  entries[0] = entry("hello\nworld");
  expect(stagedMessage(entries)).toContain("- Update hello\\u{000A}world\n");
  expect(stagedMessage(entries)).toMatch(/- Update 11-readme\n… and 3 more$/u);
  expect(stagedMessage([entry("a".repeat(2000))]).length).toBeLessThan(400);
  expect(stagedMessage([])).toBe("");
});

const fixture = (entries: GitStatusEntryView[]): GitStatusView => ({
  reviewId: "fixture",
  repoRoot: "/demo",
  branch: { name: "main", oid: "1111111", upstream: null, detached: false, ahead: 0, behind: 0 },
  entries,
  truncated: false,
  stale: false,
});

it("asks for the commit's index plan and keeps counts only for a single measured part", () => {
  const count = { binary: false, additions: 2, deletions: 1 };
  const status = fixture([
    { ...entry("mixed.txt"), stats: count },
    { ...entry("mixed.txt"), staged: false, stats: { ...count, additions: 9 } },
    { ...entry("both.txt"), stats: count },
    { ...entry("both.txt"), staged: false, stats: count },
    { ...entry("left out.txt"), staged: false, stats: count },
    { ...entry("new.txt"), state: "untracked", staged: false, stats: count },
  ]);
  // Left alone, the mixed file goes in with its staged part only.
  const request = draftRequest(
    status,
    new Map([
      ["both.txt", true],
      ["new.txt", true],
    ]),
  );
  expect(request.plan).toEqual({ stage: ["both.txt", "new.txt"], unstage: [] });
  expect(request.counted.map((part) => [part.path, part.staged])).toEqual([
    ["mixed.txt", true],
    ["new.txt", false],
  ]);
  // The backend names what the tree changes; a file Git adds keeps its count.
  expect(
    draftIncludedMessage(
      [entry("both.txt"), entry("mixed.txt"), { ...entry("new.txt"), state: "added" }],
      request.counted,
    ),
  ).toBe(
    "Update 3 files\n\n- Update both.txt\n- Update mixed.txt (+2, -1)\n- Add new.txt (+2, -1)",
  );
  expect(() =>
    draftRequest(
      status,
      new Map([
        ["mixed.txt", false],
        ["both.txt", false],
      ]),
    ),
  ).toThrow("A complete set of included files without conflicts is required");
  expect(() => draftRequest({ ...status, stale: true }, new Map())).toThrow(
    "A complete set of included files without conflicts is required",
  );
});

it("names only what the proposed tree changes when a file's edits cancel", () => {
  // a.txt: staged edit, working copy back at HEAD. Fully checked, it commits HEAD's contents.
  const status = fixture([entry("a.txt"), { ...entry("a.txt"), staged: false }, entry("b.txt")]);
  const request = draftRequest(status, new Map([["a.txt", true]]));
  expect(request.plan).toEqual({ stage: ["a.txt"], unstage: [] });
  expect(draftIncludedMessage([entry("b.txt")], request.counted)).toBe(
    "Update b.txt\n\n- Update b.txt",
  );
  expect(() => draftIncludedMessage([], request.counted)).toThrow(
    "The included files match the last commit. There is nothing to draft.",
  );
});

it("drops a count whose part names a different change than the tree", () => {
  const counted = [{ ...entry("f.txt"), stats: { binary: false, additions: 3, deletions: 0 } }];
  expect(draftIncludedMessage([{ ...entry("f.txt"), state: "deleted" }], counted)).toBe(
    "Delete f.txt\n\n- Delete f.txt",
  );
  expect(
    draftIncludedMessage([{ ...entry("f.txt"), state: "renamed", origPath: "e.txt" }], counted),
  ).toBe("Rename e.txt to f.txt\n\n- Rename e.txt to f.txt");
});
