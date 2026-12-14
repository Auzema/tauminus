// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The projects the host tree shows, Home first, then by host and order, as
// the backend lists them. Without a client, or while the list cannot be
// read, This computer still shows Home, so its tabs stay in reach.

import type {
  AddedProjectView,
  BrowseView,
  CheckFor,
  PathCheckView,
  ProjectAddInput,
  ProjectCheck,
  ProjectMoveTarget,
  ProjectView,
  ProjectsClient,
} from "@/ipc/index.ts";
import type { GitDiffScopeSpec } from "@/ipc/git.ts";
import type { TaskCheckoutSelection, TaskWorktreeView } from "@/ipc/projects.ts";
import type { PromptHandler } from "@/ipc/sessions.ts";
import { HOME_PROJECT } from "@/features/workspace/workspace.ts";

import type { MoveOutcome } from "./reorder.ts";

type WorktreesListener = (project: ProjectView, entries: readonly TaskWorktreeView[]) => void;
type WorktreeChange = (id: string, read: () => Promise<TaskWorktreeView[]>) => void;

export interface ProjectsSnapshot {
  readonly status: "loading" | "ready" | "failed";
  readonly projects: readonly ProjectView[];
  readonly error?: string;
}

/** Home as the tree shows it when the list is not in. */
export const HOME_ONLY: readonly ProjectView[] = [
  {
    id: HOME_PROJECT,
    host: null,
    hostKnown: true,
    path: "",
    name: "Home",
    origin: { kind: "manual" },
    order: 0,
    home: true,
  },
];

export class ProjectsStore {
  readonly #client: ProjectsClient | undefined;
  readonly #listeners = new Set<() => void>();
  readonly #knownTasks = new Map<
    string,
    { path: string; host: string | null; entries: readonly TaskWorktreeView[] }
  >();
  readonly #worktreesListeners = new Set<WorktreesListener>();
  readonly #worktreeChanges = new Set<WorktreeChange>();
  #snapshot: ProjectsSnapshot;
  #loads = 0;
  #moveQueue: Promise<unknown> = Promise.resolve();

  constructor(client?: ProjectsClient) {
    this.#client = client;
    this.#snapshot = client
      ? { status: "loading", projects: HOME_ONLY }
      : { status: "ready", projects: HOME_ONLY };
  }

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  getSnapshot = (): ProjectsSnapshot => this.#snapshot;

  /**
   * Reads the list again. Only the last of overlapping loads lands. A list
   * that failed shows as loading again while it is read. A launcher can keep
   * its previous list on error and disable the action until the next open.
   * Returns true only when this read supplied the current list.
   */
  async load({ keepOnError = false, refresh = false } = {}): Promise<boolean> {
    if (!this.#client) return false;
    const load = ++this.#loads;
    if (!keepOnError && this.#snapshot.status === "failed")
      this.#set({ status: "loading", projects: HOME_ONLY });
    try {
      const projects = await this.#client.list({ refresh });
      if (load !== this.#loads) return false;
      this.#set({ status: "ready", projects });
      return true;
    } catch (error) {
      if (load !== this.#loads || keepOnError) return false;
      this.#set({
        status: "failed",
        projects: HOME_ONLY,
        error: error instanceof Error ? error.message : String(error),
      });
      return false;
    }
  }

  /** Inspect a local folder without opening a connection to a saved host. */
  async checkLocal(project: ProjectView): Promise<ProjectCheck | undefined> {
    if (project.host === null && project.path) return this.#client?.check(project.id);
    return undefined;
  }

  /** Only interested views read Git. The dialog and tree share one list per change. */
  taskWorktreesChanged(id: string, fallback?: () => Promise<TaskWorktreeView[]>): void {
    let pending: Promise<TaskWorktreeView[]> | undefined;
    const read = () => {
      if (!pending) {
        const request = this.taskWorktrees(id);
        pending = fallback ? request.catch(fallback) : request;
      }
      return pending;
    };
    for (const listener of this.#worktreeChanges) listener(id, read);
  }

  onTaskWorktreesChanged(listener: WorktreeChange): () => void {
    this.#worktreeChanges.add(listener);
    return () => this.#worktreeChanges.delete(listener);
  }

  onTaskWorktrees(listener: WorktreesListener): () => void {
    this.#worktreesListeners.add(listener);
    return () => this.#worktreesListeners.delete(listener);
  }

  /** Share the dialog's Git results with an already expanded project tree. */
  publishTaskWorktrees(project: ProjectView, entries: readonly TaskWorktreeView[]): boolean {
    const current = this.#snapshot.projects.find((p) => p.id === project.id);
    if (current?.path !== project.path || current.host !== project.host) return false;
    this.#knownTasks.set(project.id, { path: project.path, host: project.host, entries });
    for (const listener of this.#worktreesListeners) listener(project, entries);
    return true;
  }

  openFolder(id: string) {
    return this.#needClient().openFolder(id);
  }

  taskWorktrees(id: string) {
    return this.#needClient().taskWorktrees(id);
  }

  /** Rebind an agent's original checkout to the saved host's current SSH connection. */
  async refreshAgentCheckout(hostId: string, original: TaskCheckoutSelection) {
    const sameProject = () =>
      this.#snapshot.projects.some(
        (project) =>
          project.id === original.projectId &&
          project.host === hostId &&
          project.hostKnown &&
          project.path === original.projectPath,
      );
    if (!sameProject()) return undefined;
    const entries = await this.taskWorktrees(original.projectId);
    if (!sameProject()) return undefined;
    const signature = /^\d+:(.+)$/u.exec(original.identity)?.[1];
    const entry = entries.find(
      (item) => item.path === original.path && item.branch === original.branch,
    );
    if (!entry?.identity || !signature || /^\d+:(.+)$/u.exec(entry.identity)?.[1] !== signature)
      return undefined;
    return { ...original, identity: entry.identity };
  }

  /** Capture the registered checkout at command start, before reading any diagnostic. */
  taskPortChecker(id: string, directory: string) {
    const project = this.#snapshot.projects.find((p) => p.id === id && p.host === null);
    const known = this.#knownTasks.get(id);
    if (!project || !known || known.host !== project.host || known.path !== project.path)
      return undefined;
    const windows = /^[a-z]:[\\/]/iu.test(project.path);
    const normalize = (path: string) =>
      windows
        ? path
            .replace(/^\/(?=[a-z]:)/iu, "")
            .replaceAll("\\", "/")
            .replace(/^[A-Z]:/u, (drive) => drive.toLowerCase())
        : path;
    const cwd = normalize(directory);
    const task = known.entries.find((entry) => {
      const root = normalize(entry.path);
      return cwd === root || cwd.startsWith(root + "/");
    });
    if (!task?.identity) return undefined;
    const selection = {
      projectId: id,
      projectPath: project.path,
      branch: task.branch,
      path: task.path,
      identity: task.identity,
    };
    return {
      branch: task.branch,
      identity: task.identity,
      verify: async (port: number) => {
        const occupied = await this.taskPortInUse(selection, port);
        const current = this.#knownTasks.get(id);
        return (
          occupied &&
          current?.path === project.path &&
          current.entries.some(
            (entry) =>
              entry.identity === selection.identity &&
              entry.path === selection.path &&
              entry.branch === selection.branch,
          )
        );
      },
    };
  }

  taskCommittedDiff(selection: TaskCheckoutSelection, base: string) {
    return this.#needClient().taskCommittedDiff(selection, base);
  }

  taskCommittedFile(selection: TaskCheckoutSelection, base: string, path: string) {
    return this.#needClient().taskCommittedFile(selection, base, path);
  }

  taskBranchAction(
    selection: TaskCheckoutSelection,
    destination: string | null,
    approved: string | null,
  ) {
    return this.#needClient().taskBranchAction(selection, destination, approved);
  }

  taskConflictResolution(selection: TaskCheckoutSelection, path: string, approved: string | null) {
    return this.#needClient().taskConflictResolution(selection, path, approved);
  }

  taskPullRequestText(selection: TaskCheckoutSelection, base: string) {
    return this.#needClient().taskPullRequestText(selection, base);
  }

  taskPortInUse(selection: TaskCheckoutSelection, port: number) {
    return this.#needClient().taskPortInUse(selection, port);
  }

  taskStatus(selection: TaskCheckoutSelection) {
    return this.#needClient().taskStatus(selection);
  }

  taskDiff(selection: TaskCheckoutSelection, path: string, scope: GitDiffScopeSpec) {
    return this.#needClient().taskDiff(selection, path, scope);
  }

  worktreeSetup(id: string, expectedPath: string, expectedHost?: string) {
    if (expectedHost !== undefined)
      return this.#needClient().worktreeSetup(id, expectedPath, expectedHost);
    return this.#needClient().worktreeSetup(id, expectedPath);
  }

  createWorktreeWithSetup(
    id: string,
    expectedPath: string,
    name: string,
    reviewed: [string, string[][]],
    expectedHost?: string,
  ) {
    return this.#needClient().createWorktreeWithSetup(
      id,
      expectedPath,
      name,
      reviewed,
      ...(expectedHost === undefined ? [] : [expectedHost]),
    );
  }

  createWorktree(
    id: string,
    expectedPath: string,
    name: string,
    reviewedOrigin?: string,
    expectedHost?: string,
  ) {
    if (expectedHost !== undefined)
      return this.#needClient().createWorktree(
        id,
        expectedPath,
        name,
        reviewedOrigin,
        expectedHost,
      );
    if (reviewedOrigin !== undefined)
      return this.#needClient().createWorktree(id, expectedPath, name, reviewedOrigin);
    return this.#needClient().createWorktree(id, expectedPath, name);
  }

  async removeWorktree(project: ProjectView, entry: TaskWorktreeView): Promise<string> {
    const current = this.#snapshot.projects.find((p) => p.id === project.id);
    if (current?.path !== project.path || current.host !== null)
      throw new Error(
        "The project folder changed. Reopen Task worktrees to review the new location.",
      );
    return this.#needClient().removeWorktree(project.id, project.path, entry.branch, entry.path);
  }

  async remove(id: string): Promise<void> {
    this.#landed(await this.#needClient().remove(id));
  }

  /** Adds a project after the backend checked its folder; lists it at once. */
  async add(input: ProjectAddInput): Promise<AddedProjectView> {
    const added = await this.#needClient().add(input);
    this.#landed(added.projects);
    return added;
  }

  async rename(id: string, name: string): Promise<void> {
    this.#landed(await this.#needClient().rename(id, name));
  }

  /** Open tabs keep their folder: only the project's path changes. */
  async setPath(id: string, path: string): Promise<void> {
    this.#landed(await this.#needClient().setPath(id, path));
  }

  async browse(host: string | null, path: string | null): Promise<BrowseView> {
    return this.#needClient().browse(host, path);
  }

  /** The system folder dialog on This computer; `null` when closed. */
  async chooseLocalFolder(start: string | null): Promise<string | null> {
    return this.#needClient().chooseLocalFolder(start);
  }

  async checkPath(target: CheckFor, path: string): Promise<PathCheckView> {
    return this.#needClient().checkPath(target, path);
  }

  /** Logs in to a saved host for browsing, asking `onPrompt` what it needs. */
  async connect(host: string, onPrompt: PromptHandler): Promise<void> {
    return this.#needClient().connect(host, onPrompt);
  }

  #needClient(): ProjectsClient {
    if (!this.#client) throw new Error("Project storage is unavailable");
    return this.#client;
  }

  /** A list a change returned wins over any load still in flight. */
  #landed(projects: readonly ProjectView[]): void {
    this.#loads++;
    this.#set({ status: "ready", projects });
  }

  /**
   * Moves stored project `id` to 0-based `position` among its host's stored
   * projects, serialized so rapid drags/keys stay ordered and supersede any
   * older in-flight `load()`.
   */
  move(id: string, position: number): Promise<MoveOutcome | undefined> {
    return this.#enqueueMove(async () => {
      if (!this.#client) return undefined;
      const before = this.#snapshot.projects.find((p) => p.id === id);
      if (!before || before.home) return undefined;
      const siblings = this.#storedOnHost(before.host);
      const from = siblings.findIndex((p) => p.id === id);
      if (from < 0 || from === position) return undefined;
      const projects = await this.#client.move(id, position);
      // Invalidate any older load that started before this move committed.
      this.#loads += 1;
      this.#set({ status: "ready", projects });
      const updated = this.#storedOnHost(before.host);
      const index = updated.findIndex((p) => p.id === id);
      return index < 0 || index === from ? undefined : { index, total: updated.length };
    });
  }

  /**
   * Moves stored project `id` before/after `targetId` (or after Home when
   * `targetId === null`), sending the anchor through IPC so the backend
   * resolves it under the same lock that commits sync updates.
   */
  moveRelative(
    id: string,
    targetId: string | null,
    after: boolean,
  ): Promise<MoveOutcome | undefined> {
    return this.#enqueueMove(async () => {
      if (!this.#client) return undefined;
      const before = this.#snapshot.projects.find((p) => p.id === id);
      if (!before || before.home) return undefined;
      const target: ProjectMoveTarget =
        targetId === null
          ? { kind: "afterHome" }
          : after
            ? { kind: "after", id: targetId }
            : { kind: "before", id: targetId };
      const result = await this.#client.moveRelative(id, target);
      this.#loads += 1;
      this.#set({ status: "ready", projects: result.projects });
      if (!result.moved) return undefined;
      const updated = this.#storedOnHost(before.host);
      const index = updated.findIndex((p) => p.id === id);
      return index < 0 ? undefined : { index, total: updated.length };
    });
  }

  /**
   * Moves stored project `id` one slot up (`-1`) or down (`1`) within its own
   * host, sending the direction through IPC so the backend resolves the
   * adjacent sibling under the same lock that commits sync updates.
   */
  step(id: string, delta: -1 | 1): Promise<MoveOutcome | undefined> {
    return this.#enqueueMove(async () => {
      if (!this.#client) return undefined;
      const current = this.#snapshot.projects.find((p) => p.id === id);
      if (!current || current.home) return undefined;
      const target: ProjectMoveTarget = delta < 0 ? { kind: "stepUp" } : { kind: "stepDown" };
      const result = await this.#client.moveRelative(id, target);
      this.#loads += 1;
      this.#set({ status: "ready", projects: result.projects });
      if (!result.moved) return undefined;
      const updated = this.#storedOnHost(current.host);
      const index = updated.findIndex((p) => p.id === id);
      return index < 0 ? undefined : { index, total: updated.length };
    });
  }

  #storedOnHost(host: string | null): ProjectView[] {
    return this.#snapshot.projects.filter((p) => p.host === host && !p.home);
  }

  #enqueueMove<T>(task: () => Promise<T>): Promise<T> {
    const run = this.#moveQueue.then(task, task);
    this.#moveQueue = run.then(
      () => undefined,
      () => undefined,
    );
    return run;
  }

  #set(snapshot: ProjectsSnapshot): void {
    if (this.#knownTasks.size) {
      const local = new Map(
        snapshot.projects.filter((p) => p.host === null).map((p) => [p.id, p.path]),
      );
      for (const [id, known] of this.#knownTasks) {
        if (local.get(id) !== known.path) this.#knownTasks.delete(id);
      }
    }
    this.#snapshot = snapshot;
    for (const listener of this.#listeners) listener();
  }
}
