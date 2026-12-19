// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
import { expect, it } from "vitest";
import type { GitFileStateSpec, GitStatusEntryView } from "@/ipc/git.ts";
import {
  anyOpen,
  changeGroups,
  changeRows,
  changesKey,
  fileCheck,
  groupCheck,
  includedCount,
  indexPlan,
  indexUsed,
  mergeEntries,
  nodeKeys,
  rollbackTarget,
} from "./changes-model.ts";

const e = (path: string, state: GitFileStateSpec, staged = false): GitStatusEntryView => ({
  path,
  state,
  staged,
  origPath: null,
  exactPath: true,
});
const none = new Map<string, boolean>();

it("lists each path once in Merge Conflicts, Changes and Unversioned Files", () => {
  const changes = mergeEntries([
    e("src/a.ts", "modified", true),
    e("src/a.ts", "modified"),
    e("b.txt", "untracked"),
    e("c.txt", "conflicted"),
    e("added.txt", "added", true),
  ]);
  expect(changes).toHaveLength(4);
  const a = changes.find((c) => c.path === "src/a.ts")!;
  expect([a.staged, a.unstaged]).toEqual([true, true]);
  expect(changeGroups(changes).map((g) => [g.label, g.items.map((c) => c.path)])).toEqual([
    ["Merge Conflicts", ["c.txt"]],
    ["Changes", ["added.txt", "src/a.ts"]],
    ["Unversioned Files", ["b.txt"]],
  ]);
});

it("keeps rename and exactness information across both parts and gives conflicts priority", () => {
  const staged = { ...e("new", "renamed", true), origPath: "old", exactPath: false };
  const work = e("new", "modified");
  const conflict = e("new", "conflicted");
  for (const parts of [
    [staged, work],
    [work, staged],
  ]) {
    expect(mergeEntries(parts)[0]).toMatchObject({
      origPath: "old",
      state: "modified",
      staged: true,
      unstaged: true,
      exactPath: false,
      entries: parts,
    });
  }
  for (const parts of [
    [staged, conflict],
    [conflict, staged],
  ]) {
    expect(mergeEntries(parts)[0]).toMatchObject({
      state: "conflicted",
      staged: false,
      unstaged: true,
      exactPath: false,
    });
  }
});

it("includes every tracked change while the index is empty, then mirrors the index", () => {
  const fresh = mergeEntries([e("a", "modified"), e("b", "untracked"), e("c", "conflicted")]);
  expect(indexUsed(fresh)).toBe(false);
  expect(fresh.map((c) => fileCheck(c, none, false))).toEqual(["on", "off", "off"]);
  expect(includedCount(fresh, none, false)).toBe(1);
  // Ticking the unversioned file and unticking the tracked one stages and unstages only them.
  const picked = new Map([
    ["a", false],
    ["b", true],
  ]);
  expect(indexPlan(fresh, picked, false)).toEqual({ stage: ["b"], unstage: [] });

  const staged = mergeEntries([
    e("a", "modified", true),
    e("a", "modified"),
    e("b", "modified", true),
    e("c", "modified"),
  ]);
  expect(indexUsed(staged)).toBe(true);
  expect(staged.map((c) => fileCheck(c, none, true))).toEqual(["mixed", "on", "off"]);
  expect(groupCheck(staged, none, true)).toBe("mixed");
  // A partly staged file left alone keeps its index; one unticked leaves it.
  expect(indexPlan(staged, none, true)).toEqual({ stage: [], unstage: [] });
  expect(indexPlan(staged, new Map([["a", false]]), true)).toEqual({ stage: [], unstage: ["a"] });
  expect(indexPlan(staged, new Map([["a", true]]), true)).toEqual({ stage: ["a"], unstage: [] });
  expect(
    groupCheck(
      staged,
      new Map([
        ["a", true],
        ["c", true],
      ]),
      true,
    ),
  ).toBe("on");
});

it("groups by directory, starts Unversioned Files closed and folds every node", () => {
  const groups = changeGroups(
    mergeEntries([e("top.md", "modified"), e("src/a.ts", "modified"), e("n/x", "untracked")]),
  );
  const flat = changeRows(groups, false, none);
  expect(flat.map((r) => r.key)).toEqual([
    "g:changes",
    "f:changes:src/a.ts",
    "f:changes:top.md",
    "g:unversioned",
  ]);
  const tree = changeRows(groups, true, none);
  expect(tree.map((r) => [r.kind, r.label, r.depth])).toEqual([
    ["group", "Changes", 0],
    ["file", "top.md", 1],
    ["dir", "src", 1],
    ["file", "a.ts", 2],
    ["group", "Unversioned Files", 0],
  ]);
  expect(nodeKeys(groups, true)).toEqual([
    "g:changes",
    "d:changes:src",
    "g:unversioned",
    "d:unversioned:n",
  ]);
  expect(anyOpen(groups, true, none)).toBe(true);
  const closed = new Map(nodeKeys(groups, true).map((k) => [k, true]));
  expect(anyOpen(groups, true, closed)).toBe(false);
  expect(changeRows(groups, true, closed).map((r) => r.kind)).toEqual(["group", "group"]);
});

it("moves, opens, closes and checks rows from the keyboard", () => {
  const rows = changeRows(
    changeGroups(mergeEntries([e("a", "modified"), e("b", "modified")])),
    false,
    none,
  );
  expect(changesKey(rows, 0, "ArrowDown")).toEqual({ kind: "focus", i: 1 });
  expect(changesKey(rows, 0, "End")).toEqual({ kind: "focus", i: 2 });
  expect(changesKey(rows, 0, "ArrowLeft")).toEqual({ kind: "toggle", i: 0 });
  expect(changesKey(rows, 0, "ArrowRight")).toEqual({ kind: "focus", i: 1 });
  expect(changesKey(rows, 2, "ArrowLeft")).toEqual({ kind: "focus", i: 0 });
  expect(changesKey(rows, 1, "Enter")).toEqual({ kind: "open", i: 1 });
  expect(changesKey(rows, 0, "Enter")).toEqual({ kind: "toggle", i: 0 });
  expect(changesKey(rows, 1, " ")).toEqual({ kind: "check", i: 1 });
  expect(changesKey(rows, 1, "x")).toBeNull();
});

it("rolls back the tracked files of the selected row and says why it cannot", () => {
  const rows = changeRows(
    changeGroups(mergeEntries([e("a", "modified"), e("n", "untracked"), e("c", "conflicted")])),
    false,
    new Map([["g:unversioned", false]]),
  );
  expect(rollbackTarget(undefined).reason).toBe("Select a file or a list to roll back");
  const pick = (key: string) => rows.find((r) => r.key === key);
  expect(rollbackTarget(pick("g:changes")).items.map((c) => c.path)).toEqual(["a"]);
  expect(rollbackTarget(pick("g:unversioned")).reason).toBe(
    "Unversioned files have no committed version to roll back to",
  );
  expect(rollbackTarget(pick("g:conflicts")).reason).toBe(
    "Resolve the conflict, or abort the merge in a terminal",
  );
  // A file row keeps its file; the panel then says why its state cannot roll back.
  expect(rollbackTarget(pick("f:unversioned:n")).items.map((c) => c.state)).toEqual(["untracked"]);
});
