// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Folder traversal is deliberately sequential: verify each parent before its child.
/* oxlint-disable no-await-in-loop */

import type { GitClient } from "@/ipc/git.ts";
import type { InspectorClient, Change, BranchSnapshot } from "@/ipc/inspector.ts";
import type { ProjectView } from "@/ipc/projects.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";
import { type Folder, type TreeIndex, createTreeIndex, join, sorted, traversable } from "./tree.ts";

const EXPAND_LIMIT = 200;
const UNSAVED_NOTICE =
  "Open folders are kept for this session only. Saved preferences could not be read; changes will not be saved until they can be read.";

type VerifiedListing = Pick<Folder, "entries"> & {
  readonly more: number;
  readonly dirs: ReadonlySet<string>;
};
type OfflineFallback = ReadonlyMap<string, VerifiedListing>;
interface ListingPass {
  readonly current: () => boolean;
  readonly proofs?: OfflineFallback;
}

interface TreeSnapshot {
  readonly index: TreeIndex;
  readonly folders: ReadonlyMap<string, Folder>;
  /** Desired persisted expansion; rendering additionally requires a ready listing. */
  readonly open: ReadonlySet<string>;
  readonly changes: readonly Change[];
  readonly git: "unknown" | "loading" | "ready" | "unavailable";
  readonly gitReason: string;
  readonly notice: string;
  readonly expansion: "idle" | "running" | "partial";
  readonly branch: string | null;
  readonly skipped: number;
}

/** One project/root generation. No I/O in the constructor; the visible pane calls load. */
export class ProjectTree {
  readonly project: ProjectView;
  readonly client: InspectorClient;
  readonly #listeners = new Set<() => void>();
  readonly #pending = new Map<string, { revision: number; task: Promise<boolean> }>();
  readonly #verified = new Map<string, VerifiedListing>();
  #branches: Promise<BranchSnapshot | undefined> | undefined;
  #limits: Omit<BranchSnapshot, "paths"> | undefined;
  #branchesApplied = false;
  #preferencesRead = false;
  #unsaved = false;
  readonly #unreadClosed = new Set<string>();
  #active = true;
  #activation = 0;
  #expandRun = 0;
  #writes: Promise<void> = Promise.resolve();
  #revision = 0;
  #intent = 0;
  #collapseSequence = 0;
  readonly #closed = new Map<string, number>();
  readonly #desired = new Map<string, boolean>();
  #refresh: Promise<void> | undefined;
  #disposed = false;
  #gitRevision = 0;
  #state: TreeSnapshot = {
    index: createTreeIndex(new Map(), []),
    folders: new Map(),
    open: new Set(),
    changes: [],
    git: "unknown",
    gitReason: "Refresh to check Git for this folder.",
    notice: "",
    expansion: "idle",
    branch: null,
    skipped: 0,
  };
  readonly context: string;
  constructor(project: ProjectView, client: InspectorClient, context = "") {
    this.project = project;
    this.client = client;
    this.context = context;
  }
  subscribe = (fn: () => void) => {
    this.#listeners.add(fn);
    return () => this.#listeners.delete(fn);
  };
  getSnapshot = (): TreeSnapshot => this.#state;
  #set(next: Partial<TreeSnapshot>, publish = true) {
    this.#state = { ...this.#state, ...next };
    if (next.folders || next.changes)
      this.#state = {
        ...this.#state,
        index: createTreeIndex(this.#state.folders, this.#state.changes, this.#state.index),
      };
    if (publish) for (const fn of this.#listeners) fn();
  }
  dispose(): void {
    this.#disposed = true;
    this.#revision++;
    this.#intent++;
  }
  deactivate(): void {
    this.cancelExpansion();
    this.#active = false;
    this.#intent++;
    this.#desired.clear();
    this.#activation++;
    this.#revision++;
    const folders = new Map(this.#state.folders);
    for (const path of this.#pending.keys()) {
      const folder = folders.get(path);
      if (folder?.state === "loading")
        folders.set(path, { ...folder, state: "stale", offline: false });
    }
    this.#pending.clear();
    this.#set({ folders });
  }
  /** Visible but not on Files: stops automatic listing; explicit user actions still run. */
  suspend(): void {
    this.cancelExpansion();
    this.#active = true;
    this.#activation++;
  }
  async load(): Promise<void> {
    this.#active = true;
    const activation = ++this.#activation;
    const current = () => !this.#disposed && this.#active && activation === this.#activation;
    this.#branches ??= this.client
      .branches(this.project.id, this.project.path, this.context)
      .catch(() => {
        if (!this.#disposed && this.#active) this.#set({ notice: UNSAVED_NOTICE });
        this.#branches = undefined;
        return undefined;
      });
    const snapshot = await this.#branches;
    if (!current()) return;
    this.#limits = snapshot;
    if (!snapshot) this.#set({ notice: UNSAVED_NOTICE });
    if (snapshot) this.#preferencesRead = true;
    const paths = snapshot?.paths ?? [];
    if (!this.#branchesApplied && snapshot) {
      this.#branchesApplied = true;
      // Old saves may contain children of closed parents. Discard those orphaned bits.
      const saved = new Set(paths);
      const open = new Set(
        paths.filter((path) => {
          let parent = path;
          while (parent.includes("/")) {
            parent = parent.slice(0, parent.lastIndexOf("/"));
            if (!saved.has(parent)) return false;
          }
          return !!path;
        }),
      );
      for (const path of open)
        if (
          [...this.#unreadClosed].some((closed) => path === closed || path.startsWith(`${closed}/`))
        )
          open.delete(path);
      const base = new Set(open);
      for (const path of this.#state.open) open.add(path);
      const fits = this.#canOpen(open);
      this.#set({
        open: fits ? open : base,
        notice: fits
          ? ""
          : "Saved folders were restored. Session-only open folders exceeded the saved limits and were closed.",
      });
      if (open.size !== saved.size || this.#unsaved) this.#save();
    } else if (snapshot && this.#unsaved) {
      if (!this.#canOpen(this.#state.open))
        this.#set({
          open: new Set(),
          notice:
            "Session-only open folders exceeded the saved limits and were closed. Your Collapse all choice was preserved.",
        });
      else this.#set({ notice: "" });
      this.#save();
    }
    if (snapshot) this.#unreadClosed.clear();
    if (!current()) return;
    const pass = this.#pass([...this.#state.folders.values()].some((folder) => folder.offline));
    if (!(await this.list("", this.project.host !== null, activation)) || !pass.current()) return;
    if (await this.#restore(pass)) this.#finish(pass);
  }
  #pass(retire = false, scope = ""): ListingPass {
    const revision = this.#revision;
    const activation = this.#activation;
    const intent = this.#intent;
    return {
      current: () =>
        !this.#disposed &&
        this.#active &&
        revision === this.#revision &&
        activation === this.#activation &&
        intent === this.#intent,
      ...(retire
        ? {
            proofs: new Map(
              [...this.#verified].filter(
                ([path]) => !scope || path === scope || path.startsWith(`${scope}/`),
              ),
            ),
          }
        : {}),
    };
  }
  #finish(pass: ListingPass): void {
    if (!pass.current()) return;
    for (const [path, proof] of pass.proofs ?? [])
      if (
        this.#verified.get(path) === proof &&
        this.#state.folders.get(path)?.state !== "ready" &&
        this.#state.folders.get(path)?.state !== "loading"
      )
        this.#verified.delete(path);
  }
  /** Lists saved open folders whose parents are listed; stops on any cancellation. */
  async #restore(pass: ListingPass, parentPath = ""): Promise<boolean> {
    let complete = true;
    for (const path of [...this.#state.open]
      .filter((candidate) => !parentPath || candidate.startsWith(`${parentPath}/`))
      .toSorted((a, b) => a.split("/").length - b.split("/").length)) {
      if (!pass.current()) return false;
      const parent = path.slice(0, Math.max(0, path.lastIndexOf("/")));
      if (
        path &&
        this.#state.open.has(path) &&
        (!parent || this.#state.open.has(parent)) &&
        this.#state.folders.get(parent)?.state === "ready" &&
        this.#state.folders
          .get(parent)
          ?.entries.some(
            (e) => e.kind === "dir" && e.rawName === path.slice(path.lastIndexOf("/") + 1),
          )
      ) {
        const listed = await this.list(path);
        if (!pass.current()) return false;
        if (!listed) complete = false;
      }
    }
    return complete && pass.current();
  }
  /** Force-lists a folder; on success resumes restoring saved open folders beneath it. */
  async relist(path: string): Promise<boolean> {
    this.cancelExpansion();
    const targetCurrent = this.captureIntent();
    const recovery = [...this.#state.folders.values()].some((folder) => folder.offline);
    const pass = this.#pass(recovery);
    // A child Reconnect cannot certify the child through disconnected ancestors.
    const paths = recovery
      ? [
          "",
          ...path
            .split("/")
            .filter(Boolean)
            .map((_, i, parts) => parts.slice(0, i + 1).join("/")),
        ]
      : [path];
    for (const target of paths) {
      if (!pass.current() || !targetCurrent(path)) return false;
      if (target) {
        const parent = target.slice(0, Math.max(0, target.lastIndexOf("/")));
        const folder = this.#state.folders.get(parent);
        if (
          folder?.state !== "ready" ||
          !folder.entries.some(
            (entry) =>
              entry.kind === "dir" &&
              entry.rawName === target.slice(parent ? parent.length + 1 : 0),
          )
        )
          return false;
      }
      const ok = await this.list(target, true);
      if (!ok || !pass.current() || !targetCurrent(path)) return false;
    }
    const restored = await this.#restore(pass, recovery ? "" : path);
    if (!targetCurrent(path)) return false;
    if (restored) this.#finish(pass);
    return pass.current();
  }
  list(path: string, force = false, activation?: number, batch?: number): Promise<boolean> {
    if (
      this.#disposed ||
      !this.#active ||
      (activation !== undefined && (!this.#active || activation !== this.#activation))
    )
      return Promise.resolve(false);
    const pending = this.#pending.get(path);
    if (pending) {
      const pass = this.#pass();
      const revision = this.#revision;
      const generation = this.#activation;
      const current = () =>
        path
          ? pass.current()
          : !this.#disposed &&
            this.#active &&
            revision === this.#revision &&
            generation === this.#activation;
      if (pending.revision !== this.#revision)
        return pending.task.then(() => (current() ? this.list(path, force, activation) : false));
      return force
        ? pending.task.then(() => (current() ? this.list(path, true, activation) : false))
        : pending.task;
    }
    if (
      !force &&
      this.#state.folders.get(path)?.state === "ready" &&
      !this.#state.folders.get(path)?.offline
    )
      return Promise.resolve(true);
    const prior = this.#state.folders.get(path);
    const loadingFolders = new Map(this.#state.folders);
    loadingFolders.set(path, { entries: prior?.entries ?? [], state: "loading" });
    // Expansion publishes once with the resulting open set. A cancellation
    // publishes pending listings and later replies resume normal notifications.
    const publish = () => batch === undefined || batch !== this.#expandRun;
    this.#set({ folders: loadingFolders }, publish());
    const revision = this.#revision;
    const task = this.client
      .list(this.project.id, path)
      .then((listing) => {
        if (revision !== this.#revision || this.#pending.get(path)?.task !== task) return false;
        const folders = new Map(this.#state.folders);
        // A successful parent listing revokes removed/retyped branches and offline
        // descendants. Loading alone never revokes a previously verified listing.
        const entries = sorted(listing.entries).slice(0, 5000);
        const dirs = new Set(
          entries.filter((entry) => entry.kind === "dir").map((entry) => entry.rawName),
        );
        for (const child of folders.keys()) {
          if (child === path || (path && !child.startsWith(`${path}/`))) continue;
          const relative = child.slice(path ? path.length + 1 : 0);
          const name = relative.split("/")[0];
          if (!dirs.has(name!)) {
            this.#verified.delete(child);
            this.#pending.delete(child);
            const folder = folders.get(child);
            if (folder) folders.set(child, { ...folder, state: "stale", offline: false });
          }
        }
        // Online revalidation cannot certify cached descendants from the disconnected session.
        for (const [child, folder] of folders)
          if (child !== path && (!path || child.startsWith(`${path}/`)) && folder.offline)
            folders.set(child, {
              ...folder,
              state: folder.state === "failed" ? "failed" : "stale",
              offline: false,
            });
        folders.set(path, {
          entries,
          state: "ready",
          more: Math.max(0, listing.entries.length - 5000),
        });
        this.#verified.set(path, {
          entries,
          more: Math.max(0, listing.entries.length - 5000),
          dirs,
        });
        this.#set({ folders }, publish());
        return true;
      })
      .catch((error: unknown) => {
        if (revision !== this.#revision || this.#pending.get(path)?.task !== task) return false;
        const folders = new Map(this.#state.folders);
        this.#gitRevision++;
        const offline = error instanceof SessionCommandError && error.code === "connect_failed";
        // Requests may have started before another folder or ancestor was verified.
        // The connection-wide transition must use the latest authoritative proof.
        const connectionCache = offline ? this.#offlinePaths() : new Map<string, VerifiedListing>();
        const cached = connectionCache.get(path);
        if (!offline)
          for (const [child, folder] of folders)
            if (!path || child === path || child.startsWith(`${path}/`)) {
              this.#verified.delete(child);
              if (child !== path) this.#pending.delete(child);
              folders.set(child, { ...folder, state: "stale", offline: false });
            }
        folders.set(path, {
          entries: cached?.entries ?? [],
          more: cached?.more ?? 0,
          state: "failed",
          error: error instanceof Error ? error.message : "The folder could not be listed.",
          offline,
        });
        // Offline caches remain visible, but never become current or bypass a later relist.
        if (offline) {
          this.#revision++;
          const invalidated = new Set([path]);
          // A connection-wide revision invalidates every overlapping request. Settle each
          // loading row now, so its obsolete response cannot strand it without Reconnect.
          for (const [pendingPath, request] of this.#pending) {
            const folder = folders.get(pendingPath);
            if (request.revision !== revision || folder?.state !== "loading") continue;
            invalidated.add(pendingPath);
            const pendingCache = connectionCache.get(pendingPath);
            folders.set(pendingPath, {
              ...folder,
              state: "failed",
              offline: true,
              entries: pendingCache?.entries ?? [],
              more: pendingCache?.more ?? 0,
              error: error instanceof Error ? error.message : "The connection was lost.",
            });
          }
          for (const [child, proof] of connectionCache) {
            if (invalidated.has(child)) continue;
            folders.set(child, {
              ...folders.get(child),
              entries: proof.entries,
              more: proof.more,
              state: "stale",
              offline: true,
            });
          }
          for (const parent of invalidated) {
            this.#cancelBelow(parent);
            this.#pending.delete(parent);
          }
        }
        // Failed folders render closed, while desired branches survive Retry and later saves.
        if (!offline) this.#cancelBelow(path);
        this.#set(
          {
            folders,
            git: "unavailable",
            gitReason: offline
              ? "Offline. Git badges show the last known status."
              : "The folder cannot be read. Git badges show the last known status.",
          },
          offline || publish(),
        );
        return false;
      })
      .finally(() => {
        if (this.#pending.get(path)?.task === task) this.#pending.delete(path);
      });
    this.#pending.set(path, { revision, task });
    return task;
  }
  cancelExpansion(): void {
    if (this.#state.expansion === "idle") return;
    this.#expandRun++;
    this.#set({ expansion: "idle" });
  }
  /** Breadth first. Rebuild the queue from verified listings on continuation:
   * already open folders cost no requests and no stale paths survive a refresh. */
  async expandAll(hidden: boolean, matches?: ReadonlySet<string>): Promise<void> {
    if (this.#state.expansion === "running" || this.#state.folders.get("")?.state !== "ready")
      return;
    const pass = this.#pass();
    if (!pass.current()) return;
    const run = ++this.#expandRun;
    const before = this.#state.open;
    const current = () => run === this.#expandRun && pass.current() && this.#state.open === before;
    const open = new Set(before);
    const parents = [""];
    let remaining = EXPAND_LIMIT;
    let partial = false;
    this.#set({ expansion: "running" });
    try {
      scan: for (const parent of parents) {
        if (!current()) return;
        // The index contains only real directories. Links are explicit user actions.
        const listing = this.#verified.get(parent);
        if (!listing || this.#state.folders.get(parent)?.state !== "ready") continue;
        for (const name of listing.dirs) {
          if (
            !name ||
            name === "." ||
            name === ".." ||
            name.includes("/") ||
            (!hidden && name.startsWith("."))
          )
            continue;
          const path = join(parent, name);
          if (matches && !matches.has(path)) continue;
          const folder = this.#state.folders.get(path);
          // A failed folder already exposes its own Retry action.
          if (folder?.state === "failed") continue;
          if (!open.has(path) || folder?.state !== "ready") {
            if (remaining === 0) {
              partial = true;
              break scan;
            }
            remaining--;
            const alreadyOpen = open.has(path);
            open.add(path);
            if (this.#limits && !this.#canOpen(open)) {
              if (!alreadyOpen) open.delete(path);
              break scan;
            }
            const listed = await this.list(path, false, undefined, run);
            if (!current()) return;
            if (!listed) {
              if (!alreadyOpen) open.delete(path);
              continue;
            }
          }
          parents.push(path);
        }
      }
      if (current() && open.size !== before.size) {
        this.#set({ open }, false);
        this.#save();
      }
    } finally {
      if (run === this.#expandRun && !this.#disposed)
        this.#set({ expansion: partial ? "partial" : "idle" });
    }
  }

  async toggle(path: string): Promise<void> {
    this.cancelExpansion();
    const current = this.captureIntent();
    const pass = this.#pass();
    const expanded = this.#state.open.has(path) && traversable(this.#state.folders.get(path));
    const want = !(this.#desired.get(path) ?? expanded);
    this.#desired.set(path, want);
    if (!want && !this.#state.open.has(path)) return;
    if (!want && this.#state.open.has(path)) {
      this.#set({ open: this.#prune(path) });
      this.#save();
      return;
    }
    if (!this.#canOpen(this.#opening(path, true))) {
      this.#desired.delete(path);
      return;
    }
    const listed = await this.list(path);
    if (!listed && current(path)) this.#desired.delete(path);
    if (listed && current(path) && this.#desired.get(path)) {
      const open = this.#opening(path, true);
      if (!this.#canOpen(open)) {
        this.#desired.delete(path);
        return;
      }
      this.#set({ open });
      this.#save();
      if ([...open].some((child) => child.startsWith(`${path}/`))) await this.#restore(pass, path);
    }
  }
  #canOpen(paths: ReadonlySet<string>): boolean {
    const limits = this.#limits;
    if (!limits) {
      this.#set({
        notice: UNSAVED_NOTICE,
      });
      return true;
    }
    const encoder = new TextEncoder();
    if (
      paths.size > limits.maxCount ||
      [...paths].some((path) => encoder.encode(path).length > limits.maxPathBytes) ||
      encoder.encode(JSON.stringify([...paths])).length > limits.maxPathsBytes
    ) {
      this.#set({
        notice: `Open-folder limit reached: at most ${limits.maxCount} folders, ${limits.maxPathBytes} UTF-8 bytes per path, and ${limits.maxPathsBytes} bytes for the saved path list. Collapse folders before opening more.`,
      });
      return false;
    }
    return true;
  }
  #opening(path: string, includeTarget: boolean): Set<string> {
    const open = new Set(this.#state.open);
    const parts = path.split("/");
    for (let i = 1; i <= parts.length - (includeTarget ? 0 : 1); i++)
      open.add(parts.slice(0, i).join("/"));
    return open;
  }
  #cancelBelow(path: string): void {
    this.#closed.set(path, ++this.#collapseSequence);
    for (const child of this.#desired.keys())
      if (!path || child === path || child.startsWith(`${path}/`)) this.#desired.delete(child);
  }
  #prune(path: string): Set<string> {
    if (!this.#preferencesRead) this.#unreadClosed.add(path);
    this.#cancelBelow(path);
    const belongs = (child: string) => !path || child === path || child.startsWith(`${path}/`);
    const open = new Set(this.#state.open);
    for (const child of open) if (belongs(child)) open.delete(child);
    return open;
  }
  collapse(): void {
    this.cancelExpansion();
    this.#branchesApplied = true;
    this.#intent++;
    this.#desired.clear();
    this.#set({ open: new Set() });
    this.#save();
  }
  #save(): void {
    if (!this.#preferencesRead) {
      this.#unsaved = true;
      this.#canOpen(this.#state.open);
      return;
    }
    if (!this.#canOpen(this.#state.open)) {
      this.#unsaved = true;
      return;
    }
    this.#unsaved = false;
    const paths = [...this.#state.open];
    this.#writes = this.#writes
      .catch(() => {})
      .then(() =>
        this.#disposed
          ? undefined
          : this.client.saveBranches(this.project.id, paths, this.project.path, this.context),
      )
      .catch(() => this.#set({ notice: "The open folders could not be saved." }));
  }
  refresh(): Promise<void> {
    this.#refresh ??= this.#doRefresh().finally(() => {
      this.#refresh = undefined;
    });
    return this.#refresh;
  }
  #cached(
    fallback: OfflineFallback,
    path: string,
    eligible = new Map<string, VerifiedListing | undefined>(),
  ): VerifiedListing | undefined {
    if (eligible.has(path)) return eligible.get(path);
    const listing = fallback.get(path);
    if (!listing || this.#verified.get(path) !== listing) return undefined;
    if (path) {
      const parent = path.slice(0, Math.max(0, path.lastIndexOf("/")));
      if (
        !this.#cached(fallback, parent, eligible)?.dirs.has(
          path.slice(parent ? parent.length + 1 : 0),
        )
      )
        return undefined;
    }
    eligible.set(path, listing);
    return listing;
  }
  #offlinePaths(): OfflineFallback {
    // Visibility changes and superseded requests only change the rendering projection.
    // Authoritative results revoke proof in #verified, independently of that projection.
    const fallback = new Map(this.#verified);
    const eligible = new Map<string, VerifiedListing | undefined>();
    return new Map([...fallback].filter(([path]) => this.#cached(fallback, path, eligible)));
  }
  async #doRefresh(): Promise<void> {
    this.cancelExpansion();
    this.#intent++;
    this.#desired.clear();
    // Old replies cannot mark a listing current after Refresh invalidates its generation.
    this.#revision++;
    this.#set({
      folders: new Map(
        [...this.#state.folders].map(([path, folder]) => [
          path,
          { ...folder, state: "stale" as const, offline: false },
        ]),
      ),
    });
    const pass = this.#pass(true);
    const open = [...this.#state.open].toSorted(
      (a, b) => a.split("/").length - b.split("/").length,
    );
    const current = this.captureIntent();
    const ok = await this.list("", true);
    if (!ok || !pass.current()) return;
    let complete = true;
    const reachable = new Set([""]);
    const unavailable = new Set<string>();
    for (const path of open) {
      if (!pass.current()) return;
      if (!current(path) || !this.#state.open.has(path)) continue;
      const parent = path.slice(0, Math.max(0, path.lastIndexOf("/")));
      // A failed ancestor proves nothing about its descendants; retain their saved intent.
      if (unavailable.has(parent)) {
        unavailable.add(path);
        continue;
      }
      if (
        reachable.has(parent) &&
        this.#state.folders
          .get(parent)
          ?.entries.some(
            (e) => e.kind === "dir" && e.rawName === path.slice(path.lastIndexOf("/") + 1),
          )
      ) {
        const listed = await this.list(path, true);
        if (!pass.current()) return;
        if (listed) reachable.add(path);
        else {
          unavailable.add(path);
          complete = false;
        }
      } else {
        const folders = new Map(this.#state.folders);
        folders.delete(path);
        const next = new Set(this.#state.open);
        next.delete(path);
        this.#set({ folders, open: next });
      }
    }
    if (!pass.current()) return;
    if (complete) this.#finish(pass);
    await this.git();
  }
  async git(): Promise<void> {
    if (this.#state.git === "loading" || this.#disposed || !this.#active) return;
    const revision = ++this.#gitRevision;
    this.#set({ git: "loading" });
    try {
      const result = await this.client.status(this.project.id);
      if (!this.#disposed && revision === this.#gitRevision)
        this.#set({
          changes: result.changes,
          branch: result.branch,
          skipped: result.skipped,
          git: "ready",
          gitReason: "",
        });
    } catch (error) {
      if (!this.#disposed && revision === this.#gitRevision)
        this.#set({
          git: "unavailable",
          gitReason: error instanceof Error ? error.message : "Git is unavailable for this folder.",
        });
    }
  }
  #checkRelative(path: string): void {
    if (
      !path ||
      path.startsWith("/") ||
      path.includes("\\") ||
      path.split("/").some((p) => !p || p === ".." || p === ".")
    )
      throw new Error("Enter a project-relative path.");
  }
  /** Opens every ancestor of `path`; false if cancelled by a newer intent or a listing failed. */
  async #openParents(
    path: string,
    current: (path: string) => boolean,
    includeTarget = false,
  ): Promise<boolean> {
    if (!this.#canOpen(this.#opening(path, includeTarget))) return false;
    let parent = "";
    const parts = path.split("/").slice(0, includeTarget ? undefined : -1);
    for (const part of parts) {
      if (!(await this.list(parent)) || !current(path)) return false;
      const ancestor = parent;
      parent = parent ? `${parent}/${part}` : part;
      const listed = await this.list(parent);
      if (!listed) {
        // A denied target still needs its verified parents visible so its Retry is reachable.
        // The failure cancels the target's traversal; ancestor intent detects user cancellation.
        if (
          this.#state.folders.get(parent)?.state !== "failed" ||
          !current(ancestor) ||
          !this.#canOpen(this.#opening(parent, false))
        )
          return false;
        this.#set({ open: this.#opening(parent, false) });
        this.#save();
        return true;
      }
      if (!current(path)) return false;
    }
    // Another expansion may have consumed the remaining budget while listings were pending.
    // Commit the whole branch only after its final intent and budget checks.
    const open = this.#opening(path, includeTarget);
    if (!current(path) || !this.#canOpen(open)) return false;
    this.#set({ open });
    this.#save();
    return true;
  }
  async reveal(path: string): Promise<boolean> {
    this.#checkRelative(path);
    return this.#openParents(path, this.captureIntent());
  }
  /** Capture before asynchronous target resolution, so later cancellation stays effective. */
  captureIntent(): (path?: string) => boolean {
    const intent = this.#intent;
    const sequence = this.#collapseSequence;
    return (path) => {
      if (intent !== this.#intent || this.#disposed || !this.#active) return false;
      if (path === undefined) return true;
      let ancestor = path;
      while (true) {
        if ((this.#closed.get(ancestor) ?? 0) > sequence) return false;
        if (!ancestor) return true;
        ancestor = ancestor.slice(0, Math.max(0, ancestor.lastIndexOf("/")));
      }
    };
  }
  /** Opens a directory and its ancestors; yields to cancellation of that target. */
  async openDirectory(path: string, current = this.captureIntent()): Promise<boolean> {
    this.#checkRelative(path);
    if (!current(path)) return false;
    return this.#openParents(path, current, true);
  }
}
export class InspectorStore {
  readonly #trees = new Map<string, ProjectTree>();
  readonly client: InspectorClient;
  readonly git: GitClient | undefined;
  constructor(client: InspectorClient, git?: GitClient) {
    this.git = git;
    this.client = client;
  }
  tree(project: ProjectView, context = ""): ProjectTree {
    const key = JSON.stringify([project.id, project.host, project.path, context]);
    for (const [prior, tree] of this.#trees)
      if (tree.project.id === project.id && prior !== key) {
        tree.dispose();
        this.#trees.delete(prior);
      }
    let tree = this.#trees.get(key);
    if (!tree) {
      tree = new ProjectTree(project, this.client, context);
      this.#trees.set(key, tree);
    }
    return tree;
  }
}
