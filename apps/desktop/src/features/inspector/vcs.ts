// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Git status as the file tree colours it, after the reference: a file by
// its own state, a folder by what sits below it. Pure.

import type { Change } from "@/ipc/inspector.ts";

export type VcsStatus = "modified" | "added" | "deleted" | "renamed" | "unversioned" | "conflicted";

export const VCS_WORD: Record<VcsStatus, string> = {
  modified: "Modified",
  added: "Added",
  deleted: "Deleted",
  renamed: "Renamed",
  unversioned: "Unversioned",
  conflicted: "Conflicted",
};

/** Keyed by the status list, which the store replaces on every read; renders reuse it. */
const statusCache = new WeakMap<readonly Change[], Map<string, VcsStatus>>();

const CONFLICT = new Set(["DD", "AU", "UD", "UA", "DU", "AA", "UU"]);

/** A porcelain XY code as one state; the more telling letter wins. O(1). */
export function vcsOf(code: string): VcsStatus {
  const xy = code.padEnd(2, " ").slice(0, 2);
  if (xy === "??") return "unversioned";
  if (CONFLICT.has(xy)) return "conflicted";
  const t = xy.trim();
  if (t.includes("R") || t.includes("C")) return "renamed";
  if (t.includes("A")) return "added";
  if (t.includes("D") && !t.includes("M")) return "deleted";
  return "modified";
}

/**
 * Each folder with a change below it, the root as "": unversioned when
 * everything below is untracked, modified otherwise. O(n · depth).
 */
export function folderStatuses(changes: readonly Change[]): ReadonlyMap<string, VcsStatus> {
  const cached = statusCache.get(changes);
  if (cached) return cached;
  const out = new Map<string, VcsStatus>();
  statusCache.set(changes, out);
  for (const c of changes) {
    const untracked = vcsOf(c.status) === "unversioned";
    const parts = c.path.split("/");
    for (let i = 0; i < parts.length; i++) {
      const dir = parts.slice(0, i).join("/");
      if (!untracked) out.set(dir, "modified");
      else if (!out.has(dir)) out.set(dir, "unversioned");
    }
  }
  return out;
}

/** At most this many paths are asked about at once: one folder's entries. */
const IGNORE_QUERY_MAX = 2_000;

/**
 * The project folder's path inside its repository, ending in "/" ("" at the
 * top), or undefined when the project is not inside `repoRoot`. Both are
 * Git roots (forward slashes, no trailing slash).
 */
export function projectPrefix(projectRoot: string, repoRoot: string): string | undefined {
  if (projectRoot === repoRoot) return "";
  return projectRoot.startsWith(repoRoot + "/")
    ? projectRoot.slice(repoRoot.length + 1) + "/"
    : undefined;
}

/** Whether `path` (project-relative) or a folder above it is in `ignored`. O(depth). */
export function isIgnored(ignored: ReadonlySet<string>, path: string): boolean {
  if (ignored.size === 0) return false;
  for (let end = path.length; end > 0; end = path.lastIndexOf("/", end - 1)) {
    if (ignored.has(path.slice(0, end))) return true;
  }
  return false;
}

/**
 * The repository paths to ask Git about for one listed folder: its entries
 * not already dimmed through a folder above, capped at [`IGNORE_QUERY_MAX`].
 */
export function ignoreQuery(
  prefix: string,
  folder: string,
  names: readonly string[],
  ignored: ReadonlySet<string>,
): string[] {
  if (folder && isIgnored(ignored, folder)) return [];
  const base = folder ? `${folder}/` : "";
  return names.slice(0, IGNORE_QUERY_MAX).map((name) => prefix + base + name);
}
