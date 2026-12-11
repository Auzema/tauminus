// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type AddedProjectView,
  type ForgeView,
  type BrowseView,
  type CheckFor,
  type FamilyView,
  type FolderView,
  type PathCheckView,
  type PathReason,
  type ProjectMarkView,
  type GitView,
  type ProblemKind,
  type ProjectAddInput,
  type ProjectCheck,
  type ProjectMoveResult,
  type ProjectMoveTargetSpec as ProjectMoveTarget,
  type ProjectForge,
  type ProjectOriginView,
  type ProjectView,
  type TaskWorktreeView,
  commands,
} from "./bindings.ts";
import { type PromptHandler, SessionCommandError, promptChannel } from "./sessions.ts";

export type {
  AddedProjectView,
  ForgeView,
  BrowseView,
  CheckFor,
  FamilyView,
  FolderView,
  PathCheckView,
  PathReason,
  ProjectMarkView,
  GitView,
  ProblemKind,
  ProjectAddInput,
  ProjectCheck,
  ProjectMoveTarget,
  ProjectForge,
  ProjectOriginView,
  ProjectView,
  TaskWorktreeView,
};

/** The most projects in all, and on one host. A path is at most 4 KiB. */
export const MAX_PROJECTS = 2000;
export const MAX_PROJECTS_PER_HOST = 512;
export const MAX_PATH_BYTES = 4096;
/** Folders one browse returns; the rest are counted in `more`. */
export const BROWSE_LIMIT = 5000;

/**
 * Projects: a folder on a host. Every change returns the whole list, Home
 * first, then the others by host and `order`. A failed command throws a
 * `SessionCommandError`; a message that starts with `path:` or `name:` names
 * the form field it belongs to.
 */
export interface ProjectsClient {
  /** Reads the published list. A refresh also picks up changes saved by other windows. */
  list(options?: { refresh?: boolean }): Promise<ProjectView[]>;
  /** Committed local project IDs for placing a new terminal after a move or removal. */
  localTerminalProjectIds(): Promise<string[]>;
  taskWorktrees(id: string): Promise<TaskWorktreeView[]>;
  createWorktree(id: string, expectedPath: string, name: string): Promise<TaskWorktreeView>;
  /** Moves the checkout to a private folder and detaches its HEAD. */
  removeWorktree(id: string, expectedPath: string, branch: string, path: string): Promise<string>;
  /** Checks that the folder exists and can be listed, then reads its Git root. */
  add(input: ProjectAddInput): Promise<AddedProjectView>;
  rename(id: string, name: string): Promise<ProjectView[]>;
  /** Also how the user chooses the path again when the folder moved. */
  setPath(id: string, path: string): Promise<ProjectView[]>;
  /** Takes the project out of the list; nothing is deleted on the host. */
  remove(id: string): Promise<ProjectView[]>;
  /** To `position` among the projects of its own host. */
  move(id: string, position: number): Promise<ProjectView[]>;
  /** Relative to a sibling anchor or direction on its own host, resolved under the backend lock. */
  moveRelative(id: string, target: ProjectMoveTarget): Promise<ProjectMoveResult>;
  /** Whether the folder works now (or why not), and its Git root and branch. */
  check(id: string): Promise<ProjectCheck>;
  /**
   * The forge of the project's `origin` remote and, for GitHub, its owner.
   * The remote URL itself stays in the backend.
   */
  forge(id: string): Promise<ProjectForge>;
  /**
   * A GitHub owner's avatar as a `data:` URL, or `null` when the setting is
   * off or the fetch failed. The backend fetches and caches the image; the
   * webview never contacts the forge.
   */
  ownerAvatar(owner: string): Promise<string | null>;
  /**
   * The folders inside `path` on a host (`null`: This computer), or inside
   * the account's home folder when `path` is `null`. One listing per call.
   * A host that cannot be reached throws `unavailable`.
   */
  browse(host: string | null, path: string | null): Promise<BrowseView>;
  /** Checks a typed folder without saving anything. */
  checkPath(target: CheckFor, path: string): Promise<PathCheckView>;
  /**
   * Logs in to saved host `host` for browsing, asking `onPrompt` whatever
   * the login needs. A browse or check never asks: a host that needs a
   * password is `unavailable` until this succeeds.
   */
  connect(host: string, onPrompt: PromptHandler): Promise<void>;
}

/** The form field a failed command belongs to, when its message names one. */
export function errorField(error: unknown): "path" | "name" | null {
  if (!(error instanceof Error)) return null;
  if (error.message.startsWith("path: ")) return "path";
  if (error.message.startsWith("name: ")) return "name";
  return null;
}

type Result<T> = Promise<
  | { status: "ok"; data: T }
  | { status: "error"; error: { code: SessionCommandError["code"]; message: string } }
>;

async function unwrap<T>(result: Result<T>): Promise<T> {
  const outcome = await result;
  if (outcome.status === "error") throw new SessionCommandError(outcome.error);
  return outcome.data;
}

export const tauriProjects: ProjectsClient = {
  list: ({ refresh = false } = {}) => unwrap(commands.projectsList(refresh)),
  localTerminalProjectIds: () => unwrap(commands.localTerminalProjectIds()),
  taskWorktrees: (id) => unwrap(commands.projectTaskWorktrees(id)),
  createWorktree: (id, expectedPath, name) =>
    unwrap(commands.projectCreateWorktree(id, expectedPath, name)),
  removeWorktree: (id, expectedPath, branch, path) =>
    unwrap(commands.projectRemoveWorktree(id, expectedPath, branch, path)),
  add: (input) => unwrap(commands.projectAdd(input)),
  rename: (id, name) => unwrap(commands.projectRename(id, name)),
  setPath: (id, path) => unwrap(commands.projectSetPath(id, path)),
  remove: (id) => unwrap(commands.projectRemove(id)),
  move: (id, position) => unwrap(commands.projectMove(id, position)),
  moveRelative: (id, target) => unwrap(commands.projectMoveRelative(id, target)),
  check: (id) => unwrap(commands.projectCheck(id)),
  forge: (id) => unwrap(commands.projectForge(id)),
  ownerAvatar: (owner) => unwrap(commands.forgeAvatar(owner)),
  browse: (host, path) => unwrap(commands.projectBrowse(host, path)),
  checkPath: (target, path) => unwrap(commands.projectCheckPath(target, path)),
  connect: (host, onPrompt) =>
    unwrap(commands.projectConnect(host, promptChannel(onPrompt))).then(() => {}),
};
