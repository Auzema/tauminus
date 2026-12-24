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

/** A plain path below the project: no empty, `.` or `..` part, no backslash. */
export const projectRelative = (path: string): boolean =>
  !!path &&
  !path.startsWith("/") &&
  !path.includes("\\") &&
  !path.split("/").some((p) => !p || p === ".." || p === ".");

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
  /** The folder the rows start at (the shell's), relative to the project. */
  #start = "";
  /** The shell's folder the tree moves to once it is listed. */
  #next = "";
  /**
   * Starts the tree at `path`: it is indexed, refreshed and expanded like the
   * root, so a folder the shell entered through a link, or made after its
   * parent was listed, shows its files.
   */
  setStart(path: string): void {
    // A start that is not a plain project-relative path shows the project
    // root: a forged prompt report must never break the tree.
    const start = path && projectRelative(path) ? path : "";
    if (start === this.#start) return;
    const left = this.#start;
    this.#start = start;
    if (this.#next === start) this.#next = "";
    // The folder the tree no longer starts at was listed for the shell, not
    // opened: a failure to list it (say, Permission denied) says nothing
    // about the folder shown now, so its card goes. Opening it lists it
    // again. A connection failure stays: it tells the host is down.
    const leftFolder = left ? this.#state.folders.get(left) : undefined;
    if (leftFolder?.state === "failed" && !leftFolder.offline && !this.#state.open.has(left)) {
      const folders = new Map(this.#state.folders);
      folders.set(left, {
        entries: leftFolder.entries,
        state: "stale",
        more: leftFolder.more ?? 0,
      });
      this.#state = { ...this.#state, folders };
    }
    this.#set({
      index: createTreeIndex(this.#state.folders, this.#state.changes, undefined, start),
    });
  }
  get start(): string {
    return this.#start;
  }
  /**
   * Lists the shell's folder the tree is about to start at, without opening
   * or saving it. Until then it is kept as the start is: a listing above it
   * cannot mark it stale, so a link shows once the tree moves there.
   */
  async follow(path: string): Promise<boolean> {
    if (!projectRelative(path)) return false;
    if (path !== this.#start) this.#next = path;
    // The shell is in this folder whatever the person did since: a Refresh
    // or Collapse all while an older listing was in flight must not drop
    // the listing that replaces it, or the folder stays stale and the tree
    // never moves there. So an older listing is waited out and the folder
    // listed afresh, without the intent check a chained listing makes.
    const activation = this.#activation;
    for (;;) {
      const pending = this.#pending.get(path);
      if (!pending || pending.revision === this.#revision) return this.list(path);
      await pending.task.catch(() => false);
      if (this.#disposed || !this.#active || activation !== this.#activation) return false;
    }
  }
  /**
   * Whether `child` is the start folder (or the next one) or below it while
   * `path` is above it. A listing of `path` proves nothing about them: the
   * start is a root, which its parent may list as a link or not list yet.
   */
  #startBelow(path: string, child: string): boolean {
    return [this.#start, this.#next].some(
      (start) =>
        !!start &&
        start !== path &&
        (!path || start.startsWith(`${path}/`)) &&
        (child === start || child.startsWith(`${start}/`)),
    );
  }
  #set(next: Partial<TreeSnapshot>, publish = true) {
    this.#state = { ...this.#state, ...next };
    if (next.folders || next.changes)
      this.#state = {
        ...this.#state,
        index: createTreeIndex(
          this.#state.folders,
          this.#state.changes,
          this.#state.index,
          this.#start,
        ),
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
    const remote = this.project.host !== null;
    const ok = await this.list("", remote, activation);
    if (!pass.current()) return;
    // The folder the tree starts at is listed whether or not it is open, and
    // a project root that cannot be listed does not stop it, as in Refresh.
    const start = this.#start;
    const started = start ? await this.list(start, remote, activation) : ok;
    if (!pass.current() || (!ok && !started)) return;
    // The shell moved on, but a Refresh and a tab switch dropped that listing.
    if (this.#next) await this.list(this.#next, false, activation);
    if (!pass.current()) return;
    if ((await this.#restore(pass, ok ? "" : start, start)) && ok && started) this.#finish(pass);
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
  /**
   * Lists saved open folders whose parents are listed; stops on any
   * cancellation. `done` was just listed by the caller and is not asked again.
   */
  async #restore(pass: ListingPass, parentPath = "", done = ""): Promise<boolean> {
    let complete = true;
    for (const path of [...this.#state.open]
      .filter((candidate) => !parentPath || candidate.startsWith(`${parentPath}/`))
      .filter((candidate) => !done || candidate !== done)
      .toSorted((a, b) => a.split("/").length - b.split("/").length)) {
      if (!pass.current()) return false;
      const parent = path.slice(0, Math.max(0, path.lastIndexOf("/")));
      if (
        path &&
        this.#state.open.has(path) &&
        (path === this.#start ||
          ((!parent || this.#state.open.has(parent)) &&
            this.#state.folders.get(parent)?.state === "ready" &&
            this.#state.folders
              .get(parent)
              ?.entries.some(
                (e) => e.kind === "dir" && e.rawName === path.slice(path.lastIndexOf("/") + 1),
              )))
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
    let targetCurrent = this.captureIntent();
    const recovery = [...this.#state.folders.values()].some((folder) => folder.offline);
    const pass = this.#pass(recovery);
    // A child Reconnect cannot certify the child through disconnected ancestors.
    // The start folder is a root: below it the chain starts again from it.
    const start = this.#start;
    const from = start && (path === start || path.startsWith(`${start}/`)) ? start : "";
    const paths = recovery
      ? [
          ...new Set([
            "",
            from,
            ...path
              .slice(from.length)
              .split("/")
              .filter(Boolean)
              .map((_, i, parts) => join(from, parts.slice(0, i + 1).join("/"))),
          ]),
        ]
      : [path];
    let rootFailed = false;
    for (const target of paths) {
      if (!pass.current() || !targetCurrent(path)) return false;
      // The start folder lists without its parent naming it as a folder.
      if (target && target !== start) {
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
      if (!pass.current()) return false;
      // The start is a root of its own: a project root that cannot be listed
      // does not stop it, as in Refresh. That failure closes what was opened
      // below the root, so intent is taken again from here.
      if (!ok && !target && from) {
        rootFailed = true;
        targetCurrent = this.captureIntent();
        continue;
      }
      if (!ok || !targetCurrent(path)) return false;
    }
    // A listing above the start leaves it alone, so a Reconnect through
    // another folder lists it too: it is neither offline nor kept from Refresh.
    if (recovery && start && !paths.includes(start)) {
      await this.list(start, true);
      if (!pass.current() || !targetCurrent(path)) return false;
    }
    const restored = await this.#restore(pass, recovery ? "" : path);
    if (!targetCurrent(path)) return false;
    if (restored && !rootFailed) this.#finish(pass);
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
          if (this.#startBelow(path, child)) continue;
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
          if (
            child !== path &&
            (!path || child.startsWith(`${path}/`)) &&
            !this.#startBelow(path, child) &&
            folder.offline
          )
            folders.set(child, {
              ...folder,
              state: folder.state === "failed" ? "failed" : "stale",
              offline: false,
            });
        // A listing that answers proves the host is up: a connection failure
        // elsewhere is past. Cached rows stay, still marked offline, until
        // their folder is listed again; a folder without any offers Retry.
        for (const [child, folder] of folders)
          if (child !== path && folder.state === "failed" && folder.offline)
            folders.set(
              child,
              folder.entries.length > 0
                ? { ...folder, state: "stale" }
                : { ...folder, offline: false },
            );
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
            if (
              (!path || child === path || child.startsWith(`${path}/`)) &&
              !this.#startBelow(path, child)
            ) {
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
    const start = this.#start;
    if (this.#state.expansion === "running" || this.#state.folders.get(start)?.state !== "ready")
      return;
    const pass = this.#pass();
    if (!pass.current()) return;
    const run = ++this.#expandRun;
    const before = this.#state.open;
    const current = () => run === this.#expandRun && pass.current() && this.#state.open === before;
    // From a followed folder, it and its parents are saved too, as a toggle
    // saves them: a saved folder whose parent is not saved is dropped at the
    // next start and skipped by Reconnect.
    let open = start ? this.#opening(start, true) : new Set(before);
    if (start && this.#limits && !this.#canOpen(open)) open = new Set(before);
    const parents = [start];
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
    if (path && path !== this.#start) {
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
    const captured = this.captureIntent();
    const ok = await this.list("", true);
    // A root that cannot be listed cancels what was opened below it, but the
    // start is a root of its own: its open folders are listed as usual.
    const current = ok ? captured : this.captureIntent();
    // The folder the tree starts at is listed again whether or not it is open
    // (Collapse all closes it), and below it the open folders as usual. It is
    // a root, so a project root that cannot be listed does not stop it.
    const start = this.#start;
    if (!pass.current() || (!ok && !start)) return;
    let complete = ok;
    const reachable = new Set<string>(ok ? [""] : []);
    const unavailable = new Set<string>(ok ? [] : [""]);
    if (start) {
      const listed = await this.list(start, true);
      if (!pass.current()) return;
      if (listed) reachable.add(start);
      else {
        unavailable.add(start);
        complete = false;
      }
    }
    for (const path of open) {
      if (!pass.current()) return;
      if (path === start || !current(path) || !this.#state.open.has(path)) continue;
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
      } else if (!start.startsWith(`${path}/`)) {
        // A parent of the start stays saved even when its own parent names
        // it as a link: the start is reached without it, as Expand all saved it.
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
    if (!projectRelative(path)) throw new Error("Enter a project-relative path.");
  }
  /** Opens every ancestor of `path`; false if cancelled by a newer intent or a listing failed. */
  async #openParents(
    path: string,
    current: (path: string) => boolean,
    includeTarget = false,
  ): Promise<boolean> {
    if (!this.#canOpen(this.#opening(path, includeTarget))) return false;
    // Below the folder the tree starts at, the walk starts there: it is a
    // root of its own, so a folder above it that cannot be listed is no stop.
    const start = this.#start;
    const from = start && path.startsWith(`${start}/`) ? start : "";
    let parent = from;
    const parts = path
      .slice(from ? from.length + 1 : 0)
      .split("/")
      .slice(0, includeTarget ? undefined : -1);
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
/**
 * Project root, pressed per project: it holds while that project's shell
 * stays in the folder it was pressed in. It is kept outside the trees and
 * panes, so a switch to another project and back, a new connection context
 * or a remount keeps it.
 */
class RootChoices {
  #choices: ReadonlyMap<string, string> = new Map();
  readonly #listeners = new Set<() => void>();
  subscribe = (fn: () => void) => {
    this.#listeners.add(fn);
    return () => this.#listeners.delete(fn);
  };
  getSnapshot = (): ReadonlyMap<string, string> => this.#choices;
  /** Shows `project` from its root while its shell is in `folder`. */
  hold(project: string, folder: string): void {
    if (this.#choices.get(project) === folder) return;
    this.#set(new Map(this.#choices).set(project, folder));
  }
  /** The project's shell reported another folder: it is followed again. */
  release(project: string, folder: string): void {
    if (this.#choices.get(project) !== folder) return;
    const next = new Map(this.#choices);
    next.delete(project);
    this.#set(next);
  }
  #set(next: ReadonlyMap<string, string>): void {
    this.#choices = next;
    for (const fn of this.#listeners) fn();
  }
}
export class InspectorStore {
  readonly #trees = new Map<string, ProjectTree>();
  /** Folders outside a project, at most one per project; kept apart so the project's tree stays. */
  readonly #folders = new Map<string, ProjectTree>();
  readonly rootChoices = new RootChoices();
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
  /**
   * The tree of `root`, a folder outside `project` on its host, read through
   * the client's read-only folder view; `undefined` where there is none.
   * The project's own tree stays alive meanwhile, listings and all; only an
   * earlier folder of the same project is let go.
   */
  folderTree(project: ProjectView, root: string, context = ""): ProjectTree | undefined {
    const client = this.client.folder?.({ host: project.host, root, context });
    if (!client) return undefined;
    const name =
      root
        .replace(/[\\/]+$/u, "")
        .split(/[\\/]/u)
        .pop() || root;
    const key = JSON.stringify([project.id, project.host, root, context]);
    for (const [prior, tree] of this.#folders)
      if (tree.project.id === project.id && prior !== key) {
        tree.dispose();
        this.#folders.delete(prior);
      }
    let tree = this.#folders.get(key);
    if (!tree) {
      tree = new ProjectTree({ ...project, path: root, name }, client, context);
      this.#folders.set(key, tree);
    }
    return tree;
  }
}
