// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The sidebar's host tree as a flat list of visible rows (spec 7.4, 7.5):
// This computer first, then saved hosts; a host's projects under it; a
// project's tabs under the project. Each row knows its level, its place
// among its siblings and its parent row, which is what an ARIA tree with
// flat rows and a virtual list both need.
//
// Cost: `indexTree` is O(P + T) for P projects and T tabs. `treeRows` is
// O(H + V) for H hosts and V visible rows: a closed branch costs nothing
// below it. `keyAction` is O(1) and `firstVisible` O(log n).

import type { HostView, ProjectView } from "@/ipc/index.ts";

import { type NodeKey, hostKey, projectKey } from "./tree-state.ts";

/** A host row: This computer has no id and no saved host behind it. */
export interface HostNode {
  readonly id: string | null;
  readonly label: string;
  readonly guarded: boolean;
  readonly saved: HostView | undefined;
}

/** What the tree needs of a tab. */
export interface TabRef {
  readonly id: string;
  readonly host: string | null;
  readonly project: string;
}

interface RowBase {
  readonly key: string;
  readonly level: 1 | 2 | 3;
  /** 1-based place among the rows that share its parent. */
  readonly pos: number;
  readonly size: number;
  /** Index of the parent row in the list; -1 for a host. */
  readonly parent: number;
}

export type Row =
  | (RowBase & { readonly kind: "host"; readonly host: HostNode; readonly open: boolean })
  | (RowBase & {
      readonly kind: "project";
      readonly host: HostNode;
      readonly project: ProjectView;
      readonly open: boolean;
      readonly tmux: boolean;
    })
  | (RowBase & { readonly kind: "tab"; readonly project: ProjectView; readonly tab: TabRef })
  | (RowBase & { readonly kind: "addProject"; readonly host: HostNode })
  | (RowBase & {
      readonly kind: "newTerminal";
      readonly host: HostNode;
      readonly project: ProjectView;
    });

/** A row's height on a coarse pointer, where its buttons are 40 px targets. */
export const COARSE_ROW = 44;

/**
 * Row heights in pixels, for the virtual list: host 32, project 30, the
 * rest 28; every row 44 on a coarse pointer.
 */
export function rowHeight(row: Row, coarse = false): number {
  if (coarse) return COARSE_ROW;
  if (row.kind === "host") return 32;
  if (row.kind === "project") return 30;
  return 28;
}

/** Projects by host and tabs by project, built once per change. */
export interface TreeIndex {
  readonly projects: ReadonlyMap<string, readonly ProjectView[]>;
  readonly tabs: ReadonlyMap<string, readonly TabRef[]>;
}

const where = (host: string | null, project: string) => `${host ?? ""}/${project}`;

/** Groups projects by host, keeping their order, and tabs by project. O(P + T). */
export function indexTree(projects: readonly ProjectView[], tabs: readonly TabRef[]): TreeIndex {
  const byHost = new Map<string, ProjectView[]>();
  for (const project of projects) {
    const key = project.host ?? "";
    const list = byHost.get(key);
    if (list) list.push(project);
    else byHost.set(key, [project]);
  }
  const byProject = new Map<string, TabRef[]>();
  for (const tab of tabs) {
    const key = where(tab.host, tab.project);
    const list = byProject.get(key);
    if (list) list.push(tab);
    else byProject.set(key, [tab]);
  }
  return { projects: byHost, tabs: byProject };
}

export function projectsOf(index: TreeIndex, host: string | null): readonly ProjectView[] {
  return index.projects.get(host ?? "") ?? [];
}

export function tabsOf(index: TreeIndex, project: ProjectView): readonly TabRef[] {
  return index.tabs.get(where(project.host, project.id)) ?? [];
}

/**
 * The visible rows. A host with no project shows Add project; an open
 * project with no tab shows New terminal. `tmuxTabs` names the tabs that
 * hold a tmux pane.
 */
export function treeRows(
  hosts: readonly HostNode[],
  index: TreeIndex,
  isOpen: (key: NodeKey) => boolean,
  tmuxTabs: ReadonlySet<string> = new Set(),
): Row[] {
  const rows: Row[] = [];
  hosts.forEach((host, h) => {
    const hostAt = rows.length;
    const open = isOpen(hostKey(host.id));
    rows.push({
      kind: "host",
      key: hostKey(host.id),
      level: 1,
      pos: h + 1,
      size: hosts.length,
      parent: -1,
      host,
      open,
    });
    if (!open) return;
    const projects = projectsOf(index, host.id);
    if (projects.length === 0) {
      rows.push({
        kind: "addProject",
        key: `a:${host.id ?? ""}`,
        level: 2,
        pos: 1,
        size: 1,
        parent: hostAt,
        host,
      });
      return;
    }
    projects.forEach((project, p) => {
      const projectAt = rows.length;
      const tabs = tabsOf(index, project);
      const projectOpen = isOpen(projectKey(project.id));
      rows.push({
        kind: "project",
        key: projectKey(project.id),
        level: 2,
        pos: p + 1,
        size: projects.length,
        parent: hostAt,
        host,
        project,
        open: projectOpen,
        tmux: tabs.some((tab) => tmuxTabs.has(tab.id)),
      });
      if (!projectOpen) return;
      if (tabs.length === 0) {
        rows.push({
          kind: "newTerminal",
          key: `n:${project.id}`,
          level: 3,
          pos: 1,
          size: 1,
          parent: projectAt,
          host,
          project,
        });
        return;
      }
      tabs.forEach((tab, t) => {
        rows.push({
          kind: "tab",
          key: `t:${tab.id}`,
          level: 3,
          pos: t + 1,
          size: tabs.length,
          parent: projectAt,
          project,
          tab,
        });
      });
    });
  });
  return rows;
}

/** What a key press on a row asks for. */
export type KeyAction =
  | { readonly kind: "focus"; readonly index: number }
  | { readonly kind: "toggle"; readonly index: number }
  | { readonly kind: "activate"; readonly index: number }
  | undefined;

/**
 * The tree's keys (WAI-ARIA tree view): Up and Down move a row, Home and
 * End go to the first and last row, Right opens a closed branch or moves
 * to its first child, Left closes an open branch or moves to the parent,
 * Enter and Space do what a click on the row does. O(1).
 */
export function keyAction(rows: readonly Row[], index: number, key: string): KeyAction {
  const row = rows[index];
  if (!row) return undefined;
  const last = rows.length - 1;
  const branch = row.kind === "host" || row.kind === "project";
  switch (key) {
    case "ArrowDown":
      return { kind: "focus", index: Math.min(index + 1, last) };
    case "ArrowUp":
      return { kind: "focus", index: Math.max(index - 1, 0) };
    case "Home":
      return { kind: "focus", index: 0 };
    case "End":
      return { kind: "focus", index: last };
    case "ArrowRight":
      if (!branch) return undefined;
      if (!row.open) return { kind: "toggle", index };
      return rows[index + 1]?.parent === index ? { kind: "focus", index: index + 1 } : undefined;
    case "ArrowLeft":
      if (branch && row.open) return { kind: "toggle", index };
      return row.parent >= 0 ? { kind: "focus", index: row.parent } : undefined;
    case "Enter":
    case " ":
      return { kind: "activate", index };
    default:
      return undefined;
  }
}

/**
 * The first row whose bottom is below `top`, by binary search over the
 * rows' running offsets. O(log n).
 */
export function firstVisible(offsets: readonly number[], top: number): number {
  let lo = 0;
  // offsets holds one more entry than there are rows: the total height.
  let hi = Math.max(0, offsets.length - 2);
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    // offsets[mid + 1] is the bottom of row mid.
    if ((offsets[mid + 1] ?? Infinity) <= top) lo = mid + 1;
    else hi = mid;
  }
  return lo;
}

/** Running top offsets of the rows, with the total height last. O(n). */
export function rowOffsets(rows: readonly Row[], coarse = false): number[] {
  const offsets = Array.from<number>({ length: rows.length + 1 });
  offsets[0] = 0;
  rows.forEach((row, i) => {
    offsets[i + 1] = (offsets[i] ?? 0) + rowHeight(row, coarse);
  });
  return offsets;
}
