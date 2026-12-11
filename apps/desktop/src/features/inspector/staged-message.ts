// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { displayName } from "@/features/hosts/project-dialog.ts";
import type { GitStatusEntryView, GitStatusView } from "@/ipc/git.ts";
import { fileCheck, indexPlan, indexUsed, mergeEntries } from "./changes-model.ts";

/** Keep the draft editable even for repositories with a large index or long paths. */
function pathLabel(path: string): string {
  const label = Array.from(displayName(path));
  return label.length <= 160 ? label.join("") : label.slice(0, 159).join("") + "…";
}

function describe(entry: GitStatusEntryView): string {
  const path = pathLabel(entry.path);
  switch (entry.state) {
    case "added":
    case "untracked":
      return "Add " + path;
    case "deleted":
      return "Delete " + path;
    case "renamed":
      return entry.origPath ? `Rename ${pathLabel(entry.origPath)} to ${path}` : "Rename " + path;
    default:
      return "Update " + path;
  }
}

/** Both draft controls require a fresh, complete index for the selected checkout. */
export function draftStagedMessage(status: GitStatusView): string {
  const staged = status.entries.filter((row) => row.staged);
  if (
    status.truncated ||
    status.stale ||
    !staged.length ||
    staged.some((row) => !row.exactPath) ||
    status.entries.some((row) => row.state === "conflicted")
  )
    throw new Error(
      "A complete staged change without conflicts is required to draft a commit message.",
    );
  return stagedMessage(staged);
}

/**
 * What Draft commit message asks the backend for: the index plan the commit
 * would apply, and the line counts Git measured for a file whose committed
 * change is one status part alone (its staged part, or its only part).
 * Read from a fresh status. O(n).
 */
export function draftRequest(
  status: GitStatusView,
  picked: ReadonlyMap<string, boolean>,
): { plan: ReturnType<typeof indexPlan>; counted: GitStatusEntryView[] } {
  const changes = mergeEntries(status.entries);
  const index = indexUsed(changes);
  const included = changes.filter((change) => fileCheck(change, picked, index) !== "off");
  if (
    status.truncated ||
    status.stale ||
    !included.length ||
    included.some((change) => !change.exactPath) ||
    changes.some((change) => change.state === "conflicted")
  )
    throw new Error(
      "A complete set of included files without conflicts is required to draft a commit message.",
    );
  const counted = included.flatMap((change) => {
    const only = change.entries.length === 1 ? change.entries[0] : undefined;
    const part =
      fileCheck(change, picked, index) === "mixed"
        ? change.entries.find((entry) => entry.staged)
        : only;
    return part?.stats ? [part] : [];
  });
  return { plan: indexPlan(changes, picked, index), counted };
}

/** Git names a file new to the commit "added" whether it was staged or not. */
const committedKind = (state: GitStatusEntryView["state"]) =>
  state === "untracked" ? "added" : state;

/**
 * The draft for the files the proposed commit tree changes against HEAD, as
 * the backend lists them. A file keeps the line counts of `counted` when its
 * change there is the same one. O(n).
 */
export function draftIncludedMessage(
  changed: readonly GitStatusEntryView[],
  counted: readonly GitStatusEntryView[],
): string {
  if (!changed.length)
    throw new Error("The included files match the last commit. There is nothing to draft.");
  const stats = new Map(counted.map((entry) => [entry.path, entry]));
  return stagedMessage(
    changed.map((entry) => {
      const part = stats.get(entry.path);
      const same =
        part && committedKind(part.state) === entry.state && part.origPath === entry.origPath;
      return { ...entry, stats: same ? (part.stats ?? null) : null };
    }),
    "files",
  );
}

export function stagedMessage(
  entries: readonly GitStatusEntryView[],
  files = "staged files",
): string {
  const first = entries[0];
  if (!first) return "";
  const title = entries.length === 1 ? describe(first) : `Update ${entries.length} ${files}`;
  const shown = entries.slice(0, 12);
  const lines = shown.map((entry) => {
    const { stats } = entry;
    const count = !stats
      ? ""
      : stats.binary
        ? " (binary)"
        : ` (+${stats.additions}, -${stats.deletions})`;
    return "- " + describe(entry) + count;
  });
  if (entries.length > shown.length) lines.push(`… and ${entries.length - shown.length} more`);
  return title + "\n\n" + lines.join("\n");
}
