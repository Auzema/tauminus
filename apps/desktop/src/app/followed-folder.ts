// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** What the Files tree knows of the project shown and its shells. */
export interface FollowInput {
  /** The project the Inspector shows. */
  readonly projectId: string | undefined;
  /** Whether the focused pane runs a shell. */
  readonly focusedShell: boolean;
  /** Whether the focused pane belongs to the project shown. */
  readonly ownShell: boolean;
  /** The folder the focused shell's prompt reported. */
  readonly shellFolder: string | undefined;
  /** Whether any pane of the project shown still runs a shell. */
  readonly projectShells: boolean;
}

/**
 * The folder kept for each project after this render: the focused shell's,
 * while that shell belongs to the project. A project with no shell pane
 * left keeps none, so the tree does not stay in a closed shell's folder.
 * Returns `follows` itself when nothing changes.
 */
export function nextFollows(
  follows: ReadonlyMap<string, string | undefined>,
  { projectId, focusedShell, ownShell, shellFolder, projectShells }: FollowInput,
): ReadonlyMap<string, string | undefined> {
  if (projectId === undefined) return follows;
  if (focusedShell && ownShell) {
    if (follows.has(projectId) && follows.get(projectId) === shellFolder) return follows;
    return new Map(follows).set(projectId, shellFolder);
  }
  if (projectShells || !follows.has(projectId)) return follows;
  const next = new Map(follows);
  next.delete(projectId);
  return next;
}
