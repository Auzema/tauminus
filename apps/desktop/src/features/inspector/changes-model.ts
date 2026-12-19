// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Changes panel's lists, after the reference's IDE commit panel: Merge
// Conflicts, Changes and Unversioned Files, each file once, with a checkbox
// that includes it in the next commit. Git's index stays the truth: what a
// file's box shows starts from it, and a commit stages and unstages only
// the files whose box the person changed. Pure.

import type { GitDiffScopeSpec, GitFileStateSpec, GitStatusEntryView } from "@/ipc/git.ts";

type ChangeGroupId = "conflicts" | "changes" | "unversioned";
const GROUP_LABEL: Record<ChangeGroupId, string> = {
  conflicts: "Merge Conflicts",
  changes: "Changes",
  unversioned: "Unversioned Files",
};
const ORDER: readonly ChangeGroupId[] = ["conflicts", "changes", "unversioned"];

/** One changed path, its index and working tree parts merged. */
export interface FileChange {
  readonly path: string;
  readonly origPath: string | null;
  readonly state: GitFileStateSpec;
  /** Git reports a part of it in the index. */
  readonly staged: boolean;
  /** Git reports a part of it in the working tree. */
  readonly unstaged: boolean;
  readonly exactPath: boolean;
  readonly entries: readonly GitStatusEntryView[];
}

function append<T>(groups: Map<string, T[]>, key: string, item: T) {
  const items = groups.get(key);
  if (items) items.push(item);
  else groups.set(key, [item]);
}

/** Each path once; the working tree's state names it when both parts exist. O(n). */
export function mergeEntries(entries: readonly GitStatusEntryView[]): FileChange[] {
  const by = new Map<string, GitStatusEntryView[]>();
  for (const entry of entries) append(by, entry.path, entry);
  const changes: FileChange[] = [];
  for (const parts of by.values()) {
    const first = parts[0]!;
    let { state, origPath, staged, exactPath } = first;
    let unstaged = !staged;
    for (let i = 1; i < parts.length; i++) {
      const part = parts[i]!;
      if (part.state === "conflicted" || (!unstaged && !part.staged && state !== "conflicted"))
        state = part.state;
      origPath ??= part.origPath;
      staged ||= part.staged;
      unstaged ||= !part.staged;
      exactPath &&= part.exactPath;
    }
    const conflicted = state === "conflicted";
    changes.push({
      path: first.path,
      origPath,
      state,
      staged: !conflicted && staged,
      unstaged: conflicted || unstaged,
      exactPath,
      entries: parts,
    });
  }
  return changes;
}

const groupOf = (c: FileChange): ChangeGroupId =>
  c.state === "conflicted"
    ? "conflicts"
    : c.state === "untracked" && !c.staged
      ? "unversioned"
      : "changes";

interface ChangeGroup {
  readonly id: ChangeGroupId;
  readonly label: string;
  readonly items: readonly FileChange[];
}

/** Non-empty lists in the reference's order, files by path. O(n log n). */
export function changeGroups(changes: readonly FileChange[]): ChangeGroup[] {
  const lists: Record<ChangeGroupId, FileChange[]> = {
    conflicts: [],
    changes: [],
    unversioned: [],
  };
  for (const change of changes) lists[groupOf(change)].push(change);
  return ORDER.filter((id) => lists[id].length).map((id) => ({
    id,
    label: GROUP_LABEL[id],
    items: lists[id].toSorted((a, b) => a.path.localeCompare(b.path)),
  }));
}

/** A conflicted file, or one Git cannot name exactly, cannot go into a commit from here. */
export const includable = (c: FileChange) => c.state !== "conflicted" && c.exactPath;

type Check = "on" | "off" | "mixed";

/**
 * What a file's box shows before the person touches it. With anything in
 * the index it mirrors the index (a partly staged file is mixed); with an
 * empty index every tracked change is in, as the reference starts, and
 * unversioned files stay out.
 */
function baseCheck(c: FileChange, indexUsed: boolean): Check {
  if (indexUsed) return c.staged ? (c.unstaged ? "mixed" : "on") : "off";
  if (!includable(c)) return "off";
  return groupOf(c) === "unversioned" ? "off" : "on";
}

export const indexUsed = (changes: readonly FileChange[]) => changes.some((c) => c.staged);

/** A file's box: the person's choice, else its base. */
export function fileCheck(
  c: FileChange,
  picked: ReadonlyMap<string, boolean>,
  index: boolean,
): Check {
  // Read-only rows still show what Git reports in the index.
  const choice = includable(c) ? picked.get(c.path) : undefined;
  return choice === undefined ? baseCheck(c, index) : choice ? "on" : "off";
}

/** A list or folder box over editable files and read-only staged entries. */
export function groupCheck(
  items: readonly FileChange[],
  picked: ReadonlyMap<string, boolean>,
  index: boolean,
): Check {
  let state: Check | undefined;
  for (const item of items) {
    if (!includable(item) && !item.staged) continue;
    const check = fileCheck(item, picked, index);
    if (check === "mixed" || (state && state !== check)) return "mixed";
    state = check;
  }
  return state ?? "off";
}

/** Files that go into the commit, fully or in part. */
export function includedCount(
  changes: readonly FileChange[],
  picked: ReadonlyMap<string, boolean>,
  index: boolean,
): number {
  let count = 0;
  for (const change of changes) if (fileCheck(change, picked, index) !== "off") count++;
  return count;
}

/**
 * What to tell Git before a commit so the index holds what the boxes show:
 * stage a file that is in and has working-tree changes, unstage one that is
 * out and has staged changes. A mixed file the person left alone keeps its
 * index as it is. O(n).
 */
export function indexPlan(
  changes: readonly FileChange[],
  picked: ReadonlyMap<string, boolean>,
  index: boolean,
): { stage: string[]; unstage: string[] } {
  const stage: string[] = [];
  const unstage: string[] = [];
  for (const c of changes) {
    if (!includable(c)) continue;
    const check = fileCheck(c, picked, index);
    if (check === "on" && c.unstaged) stage.push(c.path);
    else if (check === "off" && c.staged) unstage.push(c.path);
  }
  return { stage, unstage };
}

/** The diff a file opens: the index, the working tree, or both against HEAD. */
export function diffScope(c: FileChange): GitDiffScopeSpec {
  if (c.staged && c.unstaged) return "head";
  return c.staged ? "staged" : "unstaged";
}

/* ---------- Rows ---------- */

export interface ChangeRow {
  readonly key: string;
  readonly kind: "group" | "dir" | "file";
  readonly depth: number;
  readonly group: ChangeGroupId;
  readonly label: string;
  readonly parent: string | null;
  /** The files under the row; the file itself for a file row. */
  readonly items: readonly FileChange[];
  readonly open: boolean;
  readonly change?: FileChange;
}

const groupKey = (id: ChangeGroupId) => `g:${id}`;
/** Unversioned Files starts closed; everything else open. */
const isShut = (shut: ReadonlyMap<string, boolean>, key: string) =>
  shut.get(key) ?? key === groupKey("unversioned");

const dirOf = (path: string) => path.slice(0, Math.max(0, path.lastIndexOf("/")));
export const baseName = (path: string) => path.slice(path.lastIndexOf("/") + 1);

/** Files by parent folder: root files first, then folders by name. */
function byDirectory(items: readonly FileChange[]): { dir: string; items: FileChange[] }[] {
  const m = new Map<string, FileChange[]>();
  for (const c of items) append(m, dirOf(c.path), c);
  return [...m]
    .toSorted(([a], [b]) => (a === "" ? -1 : b === "" ? 1 : a.localeCompare(b)))
    .map(([dir, list]) => ({ dir, items: list }));
}

/** Visible rows: list headers, folder nodes when grouped by directory, files. O(n). */
export function changeRows(
  groups: readonly ChangeGroup[],
  byDir: boolean,
  shut: ReadonlyMap<string, boolean>,
): ChangeRow[] {
  const out: ChangeRow[] = [];
  for (const g of groups) {
    const gk = groupKey(g.id);
    const open = !isShut(shut, gk);
    out.push({
      key: gk,
      kind: "group",
      depth: 0,
      group: g.id,
      label: g.label,
      parent: null,
      items: g.items,
      open,
    });
    if (!open) continue;
    const file = (c: FileChange, depth: number, parent: string): ChangeRow => ({
      key: `f:${g.id}:${c.path}`,
      kind: "file",
      depth,
      group: g.id,
      label: baseName(c.path),
      parent,
      items: [c],
      open: false,
      change: c,
    });
    if (!byDir) {
      for (const c of g.items) out.push(file(c, 1, gk));
      continue;
    }
    for (const d of byDirectory(g.items)) {
      if (!d.dir) {
        for (const c of d.items) out.push(file(c, 1, gk));
        continue;
      }
      const dk = `d:${g.id}:${d.dir}`;
      const dOpen = !isShut(shut, dk);
      out.push({
        key: dk,
        kind: "dir",
        depth: 1,
        group: g.id,
        label: d.dir,
        parent: gk,
        items: d.items,
        open: dOpen,
      });
      if (dOpen) for (const c of d.items) out.push(file(c, 2, dk));
    }
  }
  return out;
}

/** Every list and folder node, for Expand all and Collapse all. */
export function nodeKeys(groups: readonly ChangeGroup[], byDir: boolean): string[] {
  return groups.flatMap((g) => [
    groupKey(g.id),
    ...(byDir
      ? byDirectory(g.items)
          .filter((d) => d.dir)
          .map((d) => `d:${g.id}:${d.dir}`)
      : []),
  ]);
}

/** Whether a list, or a folder node shown, is open: the toolbar then offers Collapse all. */
export const anyOpen = (
  groups: readonly ChangeGroup[],
  byDir: boolean,
  shut: ReadonlyMap<string, boolean>,
) => nodeKeys(groups, byDir).some((k) => !isShut(shut, k));

type ChangeAction = { kind: "focus" | "toggle" | "open" | "check"; i: number } | null;

/** Up, Down, Home and End move; Right opens or enters a node; Left closes it or goes to its parent; Space checks; Enter opens a diff or toggles. */
export function changesKey(rows: readonly ChangeRow[], i: number, key: string): ChangeAction {
  const r = rows[i];
  if (!r) return null;
  if (key === "ArrowDown") return { kind: "focus", i: Math.min(rows.length - 1, i + 1) };
  if (key === "ArrowUp") return { kind: "focus", i: Math.max(0, i - 1) };
  if (key === "Home") return { kind: "focus", i: 0 };
  if (key === "End") return { kind: "focus", i: rows.length - 1 };
  if (key === " ") return { kind: "check", i };
  if (key === "Enter") return { kind: r.kind === "file" ? "open" : "toggle", i };
  if (key === "ArrowRight") {
    if (r.kind === "file") return null;
    if (!r.open) return { kind: "toggle", i };
    return rows[i + 1]?.parent === r.key ? { kind: "focus", i: i + 1 } : null;
  }
  if (key === "ArrowLeft") {
    if (r.kind !== "file" && r.open) return { kind: "toggle", i };
    const j = rows.findIndex((x) => x.key === r.parent);
    return j >= 0 ? { kind: "focus", i: j } : null;
  }
  return null;
}

/**
 * What Roll back returns to HEAD for the selected row, or why it cannot: a
 * file as it is (its state may still refuse), a list or folder only its
 * modified and deleted files.
 */
export function rollbackTarget(row: ChangeRow | undefined): {
  items: FileChange[];
  reason: string;
} {
  if (!row) return { items: [], reason: "Select a file or a list to roll back" };
  if (row.kind === "file") return { items: [...row.items], reason: "" };
  const items = row.items.filter(
    (c) => (c.state === "modified" || c.state === "deleted") && c.exactPath,
  );
  if (items.length) return { items, reason: "" };
  return {
    items,
    reason:
      row.group === "unversioned"
        ? "Unversioned files have no committed version to roll back to"
        : row.group === "conflicts"
          ? "Resolve the conflict, or abort the merge in a terminal"
          : "Nothing here has a committed version to roll back to",
  };
}
