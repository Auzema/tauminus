// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Files in memory for end-to-end tests. Only the `e2e` build loads it. Each
// side is a tree of folders and files; a transfer copies a file between
// them over a few ticks, and a drop can be simulated through
// `window.tauminusTestDrop(paths)`.

import { numberedCopyName } from "./file-names.ts";
import type {
  ChangeSpec,
  DroppedFiles,
  EntryView,
  FilesClient,
  Listing,
  TransferView,
} from "./files.ts";

interface Node {
  dir: boolean;
  size: number;
  mode: number;
  modified?: number;
}

type Tree = Map<string, Node>;

function tree(entries: [string, Node][]): Tree {
  return new Map(entries);
}

const FILE = (size: number): Node => ({ dir: false, size, mode: 0o644 });
const DIR: Node = { dir: true, size: 0, mode: 0o755 };

function parentOf(path: string): string | null {
  if (path === "/") return null;
  const at = path.lastIndexOf("/");
  return at <= 0 ? "/" : path.slice(0, at);
}

function join(dir: string, name: string): string {
  return dir.endsWith("/") ? `${dir}${name}` : `${dir}/${name}`;
}

function nameOf(path: string): string {
  return path.slice(path.lastIndexOf("/") + 1);
}

function listing(nodes: Tree, path: string): Listing {
  const node = nodes.get(path);
  if (!node?.dir) throw new Error(`no folder ${path}`);
  const entries: EntryView[] = [];
  for (const [p, n] of nodes) {
    if (p !== path && parentOf(p) === path) {
      entries.push({
        name: nameOf(p),
        kind: n.dir ? "dir" : "file",
        size: n.size,
        modified: n.modified ?? 0,
        mode: n.mode,
      });
    }
  }
  return { path, parent: parentOf(path), entries };
}

declare global {
  interface Window {
    tauminusTestDrop?: (paths: string[], x?: number, y?: number) => void;
    tauminusFileSize?: (side: "remote" | "local", path: string) => number | undefined;
  }
}

/** How the in-memory queue behaves. */
export interface FakeFilesOptions {
  /** Transfers moving at once, as `files.concurrent` sets it; 3 by default. */
  readonly concurrent?: number;
  /** Milliseconds between steps of a running transfer; 100 by default. */
  readonly tickMs?: number;
  /** Steps a file takes from nothing to whole; 4 by default. */
  readonly steps?: number;
  /** Names of files whose first transfer fails half way; a retry goes through. */
  readonly failOnce?: readonly string[];
  /** Names of files whose every transfer fails half way, a retry included. */
  readonly failAlways?: readonly string[];
  /** Reason reported by failed transfers. */
  readonly failureReason?: string;
  /** The warning a cancelled transfer that had moved bytes gets once its cleanup ends, as when its part file could not be removed. */
  readonly leftoverOnCancel?: string;
  /**
   * Finished rows kept after the view acknowledged them, as `files.historyKeep`
   * sets it; 200 by default. A row stays until acknowledged, and a Failed row
   * until retried, cancelled or cleared, as the backend does.
   */
  readonly historyKeep?: number;
}

/** A transfer the fake runs: its view and what it needs to land the file. */
interface Job {
  originalName: string;
  view: TransferView;
  publication?: number;
  directory?: { mode: number; modified: number; children?: number[]; publishAs?: string };
  source: Node;
  to: Tree;
  target: string;
  conflicts: boolean;
  overwrite: boolean;
  /** Steps taken so far; kept across a pause as the part file is. */
  step: number;
  /** When the current run began, in ms, for the speed. */
  since: number;
  doneAtStart: number;
}

const SPEED_AFTER_MS = 3000;

/** A promise for the outcome of `work`, rejected when it throws. */
function settled<T>(work: () => T): Promise<T> {
  try {
    return Promise.resolve(work());
  } catch (error) {
    return Promise.reject(error instanceof Error ? error : new Error(String(error)));
  }
}

const attempt = (work: () => void): Promise<void> => settled(work);

export function fakeFiles(options: FakeFilesOptions = {}): FilesClient {
  const limit = Math.min(8, Math.max(1, options.concurrent ?? 3));
  const tickMs = options.tickMs ?? 100;
  const steps = Math.max(1, options.steps ?? 4);
  const failing = new Set(options.failOnce ?? []);
  const local = tree([
    ["/", DIR],
    ["/home", DIR],
    ["/home/me", DIR],
    ["/home/me/notes.txt", FILE(1200)],
    ["/home/me/photos", DIR],
    ["/home/me/photos/cat.jpg", FILE(48_000)],
  ]);
  const remote = tree([
    ["/", DIR],
    ["/home", DIR],
    ["/home/ops", DIR],
    ["/home/ops/app.log", FILE(5_000_000)],
    ["/home/ops/deploy", DIR],
    ["/home/ops/deploy/run.sh", FILE(300)],
  ]);
  /** In queue order: ids only grow. */
  const jobs = new Map<number, Job>();
  /** Finished rows the view acknowledged. */
  const delivered = new Set<number>();
  const historyKeep = options.historyKeep ?? 200;
  let next = 1;
  /** Each open file session, with the saved host it browses. */
  const sessions = new Map<number, string>();
  let drop: ((files: DroppedFiles) => void) | undefined;
  let timer: ReturnType<typeof setInterval> | undefined;
  if (typeof window !== "undefined") {
    window.tauminusTestDrop = (paths, x = 0, y = 0) => drop?.({ paths, x, y });
    window.tauminusFileSize = (side, path) => (side === "local" ? local : remote).get(path)?.size;
  }

  const kind = (job: Job) => job.view.status.kind;
  const pruneHistory = () => {
    const finished = [...jobs.values()].filter((job) => {
      if (!delivered.has(job.view.id)) return false;
      const owner = job.publication === undefined ? undefined : jobs.get(job.publication);
      return !owner || kind(owner) === "cancelled";
    });
    for (const job of finished.slice(0, Math.max(0, finished.length - historyKeep))) {
      jobs.delete(job.view.id);
      delivered.delete(job.view.id);
    }
  };

  const set = (job: Job, patch: Partial<TransferView>) => {
    job.view = { ...job.view, ...patch, revision: job.view.revision + 1 };
  };

  /** Starts queued jobs, oldest first, while fewer than the limit run. */
  const schedule = () => {
    let running = [...jobs.values()].filter((j) => kind(j) === "transferring").length;
    for (const job of jobs.values()) {
      if (running >= limit) break;
      if (kind(job) !== "queued") continue;
      if (
        job.directory &&
        (!job.directory.children ||
          job.directory.children.some((id) => {
            const child = jobs.get(id);
            return (
              child &&
              (child.view.cleaning || !["completed", "cancelled", "skipped"].includes(kind(child)))
            );
          }))
      )
        continue;
      running += 1;
      set(job, { status: { kind: "transferring" }, resume: null, note: null });
      job.since = Date.now();
      job.doneAtStart = job.view.done ?? 0;
    }
  };

  const advance = (job: Job) => {
    if (job.directory) {
      const final = job.directory.publishAs ?? job.target;
      if (job.directory.publishAs) {
        if (job.to.has(final)) {
          set(job, { status: { kind: "failed", reason: final + " already exists" } });
          return;
        }
        for (const [path, node] of job.to) {
          if (path === job.target || path.startsWith(job.target + "/")) {
            job.to.delete(path);
            job.to.set(final + path.slice(job.target.length), node);
          }
        }
      }
      job.to.set(final, {
        ...DIR,
        mode: job.directory.mode,
        modified: job.directory.modified,
      });
      set(job, { status: { kind: "completed" } });
      for (const child of jobs.values()) {
        if (child.publication === job.view.id) {
          delete child.publication;
          delivered.delete(child.view.id);
          set(child, { publicationPending: false });
        }
      }
      return;
    }
    const total = job.source.size;
    job.step += 1;
    const always = options.failAlways?.includes(job.view.name) === true;
    if ((always || failing.has(job.view.name)) && job.step >= Math.ceil(steps / 2)) {
      failing.delete(job.view.name);
      set(job, {
        status: { kind: "failed", reason: options.failureReason ?? "the connection closed" },
        done: Math.ceil((total * job.step) / steps),
        resume: { kind: "from", offset: Math.ceil((total * job.step) / steps) },
        speed: null,
        secondsLeft: null,
      });
      return;
    }
    const done = Math.min(total, Math.ceil((total * job.step) / steps));
    if (done >= total) {
      const existing = job.to.get(job.target);
      if (job.conflicts && existing && (!job.overwrite || existing.dir)) {
        set(job, {
          status: {
            kind: "conflict",
            can_replace: !existing.dir,
            reason: job.target + " already exists",
          },
        });
        return;
      }
      job.to.set(job.target, { ...job.source });
      set(job, { done, status: { kind: "completed" }, speed: null, secondsLeft: null });
      return;
    }
    const elapsed = Date.now() - job.since;
    const known = elapsed >= SPEED_AFTER_MS && done > job.doneAtStart;
    const speed = known ? ((done - job.doneAtStart) * 1000) / elapsed : null;
    set(job, {
      done,
      speed,
      secondsLeft: speed === null ? null : Math.ceil((total - done) / speed),
    });
  };

  const tick = () => {
    for (const job of jobs.values()) if (kind(job) === "transferring") advance(job);
    schedule();
    const live = [...jobs.values()].some((j) => ["queued", "transferring"].includes(kind(j)));
    if (!live && timer !== undefined) {
      clearInterval(timer);
      timer = undefined;
    }
  };

  const run = () => {
    schedule();
    timer ??= setInterval(tick, tickMs);
  };

  const start = (
    id: number,
    direction: "download" | "upload" | "copy",
    from: Tree,
    path: string,
    to: Tree,
    into: string,
    overwrite: boolean,
    directory?: Job["directory"],
    origins: readonly number[] = [],
    chosenName?: string,
  ): number => {
    const host = sessions.get(id);
    if (id !== 0 && host === undefined) throw new Error("no such file session");
    const sourceHosts = origins.map((origin) => {
      const saved = sessions.get(origin);
      if (saved === undefined) throw new Error("no such file session");
      return saved;
    });
    const source = from.get(path);
    if (!source || (source.dir && directory === undefined))
      throw new Error(`${path} is not a file`);
    const name = chosenName ?? nameOf(path);
    const target = join(into, name);
    if (chosenName === undefined && !overwrite && to.has(target))
      throw new Error(`${target} already exists`);
    const taken = [...jobs.values()].some(
      (j) =>
        j.target === target &&
        j.to === to &&
        ["queued", "transferring", "paused", "conflict"].includes(j.view.status.kind),
    );
    if (taken) throw new Error(`${target} is already being transferred`);
    const transfer = next++;
    const logical = directory?.publishAs ?? target;
    const parent = [...jobs.values()]
      .filter(
        (job) => job.to === to && job.directory?.publishAs && logical.startsWith(job.target + "/"),
      )
      .toSorted((a, b) => b.target.length - a.target.length)[0];
    const publication = parent && (parent.publication ?? parent.view.id);
    const view: TransferView = {
      id: transfer,
      session: id,
      direction,
      name: nameOf(logical),
      source: path,
      destination: parent ? parent.view.destination + logical.slice(parent.target.length) : logical,
      publicationPending: publication !== undefined,
      hosts: [...new Set(host === undefined ? sourceHosts : [host, ...sourceHosts])],
      done: 0,
      total: source.size,
      resumedFrom: 0,
      status: { kind: "queued" },
      note: null,
      stopping: false,
      resume: null,
      speed: null,
      secondsLeft: null,
      leftover: null,
      cleaning: false,
      revision: 0,
    };
    jobs.set(transfer, {
      originalName: nameOf(path),
      view,
      source,
      to,
      target,
      conflicts: chosenName !== undefined,
      overwrite,
      step: 0,
      since: 0,
      doneAtStart: 0,
      ...(directory === undefined ? {} : { directory }),
      ...(publication === undefined ? {} : { publication }),
    });
    run();
    return transfer;
  };

  /** Pause, resume and retry: what each state allows. */
  const move = (transfer: number, from: string[], to: "queued" | "paused", action: string) => {
    const job = jobs.get(transfer);
    if (!job) throw new Error("no such transfer");
    if (!from.includes(kind(job)))
      throw new Error(`a transfer that is ${kind(job)} cannot ${action}`);
    set(job, { status: { kind: to }, note: null, speed: null, secondsLeft: null });
    if (to === "paused") {
      const done = job.view.done ?? 0;
      set(job, { resume: done > 0 ? { kind: "from", offset: done } : null });
    } else {
      set(job, { resumedFrom: job.view.done ?? 0 });
    }
    run();
  };

  const cancel = (transfer: number): boolean => {
    const job = jobs.get(transfer);
    if (!job || !["queued", "transferring", "paused", "failed", "conflict"].includes(kind(job)))
      return false;
    // The part file goes with it, but not before the call answers: the row
    // says it is being cleaned, and a later tick ends that and, when the
    // options say the file stayed, sets the warning.
    const cleaned = (job.view.done ?? 0) > 0;
    job.step = 0;
    set(job, {
      status: { kind: "cancelled" },
      done: 0,
      resume: null,
      note: null,
      speed: null,
      secondsLeft: null,
      cleaning: cleaned,
    });
    if (cleaned) {
      setTimeout(() => {
        set(job, { cleaning: false, leftover: options.leftoverOnCancel ?? null });
      }, tickMs * 3);
    }
    pruneHistory();
    schedule();
    return true;
  };

  const change = (
    c: ChangeSpec,
    nodes = remote,
    session = 0,
  ): number | void | { id: number; workPath: string } => {
    switch (c.kind) {
      case "transferMkdir": {
        const path = join(c.parent, c.name);
        if (nodes.has(path)) throw new Error(path + " already exists");
        const workPath = join(c.parent, ".tauminus-copy-" + crypto.randomUUID());
        nodes.set(workPath, { ...DIR, mode: 0o700 });
        const id = start(
          session,
          "copy",
          nodes,
          workPath,
          nodes,
          c.parent,
          true,
          {
            mode: (c.mode ?? 0o700) & 0o777,
            modified: c.modified ?? 0,
            publishAs: path,
          },
          c.source_sessions,
        );
        return { id, workPath };
      }
      case "sealDirectory": {
        const job = jobs.get(c.id);
        if (job?.directory) job.directory.children = c.children;
        run();
        return;
      }
      case "mkdir":
        if (nodes.has(c.path)) throw new Error(`${c.path} exists`);
        nodes.set(c.path, DIR);
        return;
      case "removeFile":
      case "removeDir":
        if (!nodes.delete(c.path)) throw new Error(`no ${c.path}`);
        return;
      case "rename": {
        const node = nodes.get(c.from);
        if (!node) throw new Error(`no ${c.from}`);
        nodes.delete(c.from);
        nodes.set(c.to, node);
        return;
      }
      case "chmod": {
        const node = nodes.get(c.path);
        if (!node) throw new Error(`no ${c.path}`);
        nodes.set(c.path, { ...node, mode: c.mode });
        return;
      }
    }
  };

  return {
    open: (host) => {
      if (host === "") return Promise.reject(new Error("no host"));
      const id = next++;
      sessions.set(id, host);
      return Promise.resolve({ id, home: "/home/ops" });
    },
    // Transfers go on: they do not depend on the session that queued them.
    close: (id) => {
      sessions.delete(id);
      return Promise.resolve();
    },
    list: (_id, path) => {
      try {
        return Promise.resolve(listing(remote, path === "." ? "/home/ops" : path));
      } catch (error) {
        return Promise.reject(error instanceof Error ? error : new Error(String(error)));
      }
    },
    change: (_id, c) => {
      try {
        return Promise.resolve(change(c, remote, _id));
      } catch (error) {
        return Promise.reject(error instanceof Error ? error : new Error(String(error)));
      }
    },
    localList: (path) => {
      try {
        return Promise.resolve(listing(local, path));
      } catch (error) {
        return Promise.reject(error instanceof Error ? error : new Error(String(error)));
      }
    },
    localEntry: (path) =>
      settled(() => {
        const item = local.get(path);
        if (!item) throw new Error("The selected file is missing.");
        return {
          name: nameOf(path),
          kind: item.dir ? "dir" : "file",
          size: item.size,
          modified: item.modified ?? 0,
          mode: item.mode,
        };
      }),
    existingEntries: (session, folder, names, fingerprint = false) => {
      const nodes = session === null ? local : remote;
      const requested = new Set(names);
      return settled(() => {
        const matches = listing(nodes, folder).entries.filter(({ name }) => requested.has(name));
        for (const entry of matches) {
          entry.canReplace = entry.kind === "file";
          entry.digest = fingerprint && entry.kind === "file" ? "00".repeat(32) : null;
        }
        return matches;
      });
    },
    localChange: (c) => settled(() => change(c, local)),
    pick: (folder) => Promise.resolve([folder ? "/home/me/photos" : "/home/me/notes.txt"]),
    localCopy: (path, into) => settled(() => start(0, "download", local, path, local, into, false)),
    localHome: () => Promise.resolve("/home/me"),
    download: (id, path, into, overwrite) =>
      settled(() => start(id, "download", remote, path, local, into, overwrite)),
    upload: (id, path, into, overwrite) =>
      settled(() => start(id, "upload", local, path, remote, into, overwrite)),
    // The fake has one remote tree: a copy goes from it into it.
    copy: (from, path, to, into, overwrite) => {
      if (!sessions.has(from)) return Promise.reject(new Error("no such file session"));
      return settled(() =>
        start(to, "copy", remote, path, remote, into, overwrite, undefined, [from]),
      );
    },
    copyFile: (spec) =>
      settled(() => {
        const { from, to, path, into, name, replace } = spec;
        if (from != null && !sessions.has(from)) throw new Error("no such file session");
        return start(
          to ?? from ?? 0,
          to == null ? "download" : from == null ? "upload" : "copy",
          from == null ? local : remote,
          path,
          to == null ? local : remote,
          into,
          replace != null,
          undefined,
          from != null && to != null ? [from] : [],
          name,
        );
      }),
    resolve: (transfer, revision, choice) =>
      attempt(() => {
        const job = jobs.get(transfer);
        if (!job || kind(job) !== "conflict" || job.view.revision !== revision)
          throw new Error("The conflict has changed.");
        if (choice === "skip") {
          set(job, { status: { kind: "skipped" } });
          run();
          return;
        }
        job.overwrite = choice === "replace";
        if (choice === "keepBoth") {
          const old = job.view.name;
          const parent = job.target.slice(0, -old.length);
          let name: string;
          let count = 0;
          do {
            count += 1;
            name = numberedCopyName(job.originalName, count);
          } while (job.to.has(parent + name));
          job.target = parent + name;
          set(job, { name, destination: job.target });
        }
        job.step = 0;
        set(job, { done: 0, status: { kind: "queued" } });
        run();
      }),
    // A read alone delivers nothing: a finished row stays until acknowledged.
    transferRecovery: () => Promise.resolve([]),
    transfers: () => Promise.resolve([...jobs.values()].map((j) => j.view)),
    ackTransfers: (acks) => {
      for (const { id, revision } of acks) {
        const job = jobs.get(id);
        // A row still being cleaned, or changed since the revision, is not handled yet.
        if (
          job &&
          ["completed", "cancelled", "skipped"].includes(kind(job)) &&
          !job.view.cleaning &&
          job.view.revision === revision
        ) {
          delivered.add(id);
        }
      }
      pruneHistory();
      return Promise.resolve();
    },
    cancel: (transfer) => Promise.resolve(cancel(transfer)),
    cancelGroup: (group) => Promise.resolve(group.filter((id) => cancel(id)).length),
    pause: (transfer) =>
      attempt(() => move(transfer, ["queued", "transferring"], "paused", "pause")),
    resume: (transfer) => attempt(() => move(transfer, ["paused"], "queued", "resume")),
    retry: (transfer) => attempt(() => move(transfer, ["failed"], "queued", "retry")),
    clearHistory: () => {
      let removed = 0;
      const directories = [...jobs.values()].filter(
        (job) => job.directory && !["completed", "cancelled", "skipped"].includes(kind(job)),
      );
      for (const [id, job] of jobs) {
        if (
          ["failed", "cancelled"].includes(kind(job)) &&
          directories.some((parent) =>
            parent.directory?.children
              ? parent.directory.children.includes(id)
              : id > parent.view.id,
          )
        )
          continue;
        if (["completed", "failed", "cancelled"].includes(kind(job))) {
          jobs.delete(id);
          delivered.delete(id);
          removed += 1;
        }
      }
      return Promise.resolve(removed);
    },
    onDrop: (onDrop) => {
      drop = onDrop;
      return Promise.resolve();
    },
  };
}
