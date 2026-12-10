// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { withFileAccess, type TransferLocationRequest } from "@/ipc/files.ts";
import { SessionCommandError } from "@/ipc/index.ts";
import type { EntryView, FilesClient, Listing, TransferView } from "@/ipc/index.ts";
import { numberedCopyName } from "@/ipc/file-names.ts";
import { joinPath } from "./files-store.ts";
import { transferDestination } from "./transfer-text.ts";

export interface Location {
  host: string;
  session?: number | undefined;
  path: string;
}
export type Picked = Pick<EntryView, "name" | "kind"> &
  Partial<Pick<EntryView, "mode" | "modified" | "size" | "digest" | "canReplace">>;
async function listAt(client: FilesClient, loc: Location): Promise<Listing> {
  return loc.host ? client.list(handle(loc), loc.path) : client.localList(loc.path);
}
function handle(loc: Location): number {
  if (loc.session === undefined) throw new Error("Connect to browse this host.");
  return loc.session;
}
function copyFile(client: FilesClient, source: Location, dest: Location, replace: boolean) {
  if (!source.host && !dest.host) return client.localCopy(source.path, dest.path);
  if (!source.host) return client.upload(handle(dest), source.path, dest.path, replace);
  if (!dest.host) return client.download(handle(source), source.path, dest.path, replace);
  return client.copy(handle(source), source.path, handle(dest), dest.path, replace);
}
function canonical(path: string) {
  const normalized = (/^[a-z]:|^\\\\/i.test(path) ? path.replaceAll("\\", "/") : path).replace(
    /\/+$/,
    "",
  );
  return /^[A-Za-z]:|^\/\//.test(normalized) ? normalized.toLowerCase() : normalized;
}

/** A browser listing returns the resolved directory as well as its entries. */
async function listSource(client: FilesClient, source: Location): Promise<Listing> {
  const listing = await listAt(client, source);
  // SFTP paths are case-sensitive on some servers. The saved path came
  // from a server listing. Local picker paths may have native aliases.
  if (source.host && listing.path.replace(/\/+$/u, "") !== source.path.replace(/\/+$/u, ""))
    throw new Error("The source folder changed. Choose it again.");
  return listing;
}
export interface CopySource {
  source: Location;
  entry: Picked;
}

interface PlannedEntry extends CopySource {
  depth: number;
}

export type ConflictChoice = "replace" | "skip" | "keepBoth";

export interface CopyConflict {
  index: number;
  incoming: Picked;
  existing: Picked;
  canReplace: boolean;
}

type CopyDecision = {
  name: string;
  replace: Parameters<FilesClient["copyFile"]>[0]["replace"];
};

export type ChooseConflicts = (
  conflicts: readonly CopyConflict[],
  verify: (index: number) => Promise<boolean>,
) => Promise<ReadonlyMap<number, ConflictChoice> | undefined>;

const MAX_ENTRIES = 100_000;
const MAX_PATH_CHARS = 16 * 1024 * 1024;
const MAX_DEPTH = 128;

function withSelection<T>(
  client: FilesClient,
  roots: readonly CopySource[],
  dest: Location,
  action: (selected: FilesClient) => Promise<T>,
) {
  if (!client.authorize || !roots.length) return action(client);
  if (roots.length > MAX_ENTRIES)
    return Promise.reject(new Error("The copy exceeds 100,000 entries."));
  // For a large pane selection the native dialog names the enclosing folders.
  // The regular picker and drop path usually already hold each selected file.
  const folders = roots.length > 256;
  const bySession = new Map<number | null, Set<string>>();
  for (const { source, entry } of roots) {
    const session = source.host ? handle(source) : null;
    const paths = bySession.get(session) ?? new Set<string>();
    paths.add(folders ? source.path : joinPath(source.path, entry.name));
    bySession.set(session, paths);
  }
  const requests: TransferLocationRequest[] = [];
  for (const [session, locations] of bySession) {
    const paths = [...locations];
    for (let start = 0; start < paths.length; start += 16)
      requests.push({ session, paths: paths.slice(start, start + 16), access: "read" });
  }
  if (requests.length)
    requests.push({
      session: dest.host ? handle(dest) : null,
      paths: [dest.path],
      access: "write",
    });
  return withFileAccess(client, requests, action);
}

/** Separate profiles and different paths can share storage. Finish every source listing
 * before creating or queuing anything that could appear in one of those listings. */
async function planCopy(
  client: FilesClient,
  roots: readonly CopySource[],
  dest: Location,
): Promise<PlannedEntry[]> {
  if (roots.length > MAX_ENTRIES) throw new Error("The copy exceeds 100,000 entries.");
  const pending: PlannedEntry[] = [];
  const plan: PlannedEntry[] = [];
  let count = roots.length;
  let pathChars = 0;
  function add(source: Location, entry: Picked, depth: number) {
    if (depth > MAX_DEPTH) throw new Error("The copy exceeds 128 folder levels.");
    pathChars += source.path.length + 1 + entry.name.length;
    if (pathChars > MAX_PATH_CHARS) throw new Error("The copy contains too much path data.");
    if (
      !entry.name ||
      /[/\0]/.test(entry.name) ||
      (((!dest.host && source.host) || /^[A-Za-z]:|^\\\\/.test(source.path)) &&
        entry.name.includes("\\")) ||
      entry.name === "." ||
      entry.name === ".."
    )
      throw new Error("Invalid entry name.");
    if (entry.kind !== "file" && entry.kind !== "dir")
      throw new Error("Only regular files and folders can be copied.");
    pending.push({ source, entry, depth });
  }
  for (let index = roots.length - 1; index >= 0; index--) {
    const { source, entry } = roots[index]!;
    add(source, entry, 0);
    if (source.host === dest.host) {
      const from = canonical(joinPath(source.path, entry.name));
      const into = canonical(joinPath(dest.path, entry.name));
      if (from === into || (entry.kind === "dir" && into.startsWith(from + "/")))
        throw new Error("Choose a destination outside the source.");
    }
  }
  while (pending.length) {
    const item = pending.pop()!;
    plan.push(item);
    if (item.entry.kind !== "dir") continue;
    const source = { ...item.source, path: joinPath(item.source.path, item.entry.name) };
    // oxlint-disable-next-line no-await-in-loop -- bound listing memory and preserve selection order.
    const { entries } = await listSource(client, source);
    count += entries.length;
    if (count > MAX_ENTRIES) throw new Error("The copy exceeds 100,000 entries.");
    for (let index = entries.length - 1; index >= 0; index--) {
      const child = entries[index]!;
      if (child.kind === "file" || child.kind === "dir") add(source, child, item.depth + 1);
    }
  }
  return plan;
}

export function copySelection(
  client: FilesClient,
  source: Location,
  dest: Location,
  entries: readonly Picked[],
  replace: boolean,
  ids: number[],
  onDirectory?: () => void,
): Promise<void> {
  return copyRoots(
    client,
    entries.map((entry) => ({ source, entry })),
    dest,
    replace,
    ids,
    onDirectory,
  );
}

async function copyRoots(
  client: FilesClient,
  roots: readonly CopySource[],
  dest: Location,
  replace: boolean,
  ids: number[],
  onDirectory?: () => void,
) {
  return withSelection(client, roots, dest, async (selected) => {
    const plan = await planCopy(selected, roots, dest);
    await queuePlan(selected, plan, dest, replace, ids, onDirectory);
  });
}

export async function copyWithConflicts(
  client: FilesClient,
  roots: readonly CopySource[],
  dest: Location,
  choose: ChooseConflicts,
  ids: number[],
  onDirectory: () => void,
  canQueue: () => boolean,
  recordRoots: (roots: CopyRoot[]) => void,
) {
  if (roots.length === 0) return;
  return withSelection(client, roots, dest, (selected) =>
    copyApproved(selected, roots, dest, choose, ids, onDirectory, canQueue, recordRoots),
  );
}

async function copyApproved(
  client: FilesClient,
  roots: readonly CopySource[],
  dest: Location,
  choose: ChooseConflicts,
  ids: number[],
  onDirectory: () => void,
  canQueue: () => boolean,
  recordRoots: (roots: CopyRoot[]) => void,
) {
  const plan = await planCopy(client, roots, dest);
  const { path, entries } = await listAt(client, dest);
  if (canonical(path) !== canonical(dest.path))
    throw new Error("The destination folder changed. Choose it again.");
  const occupied = new Map<string, Picked>(entries.map((entry) => [entry.name, entry]));
  const listedFolded = new Set(entries.map(({ name }) => name.toLowerCase()));
  const session = dest.host ? handle(dest) : null;
  const canProbe = (name: string) => session === null || !name.includes("\\");
  const candidates = new Set<string>();
  for (const { depth, entry } of plan) {
    if (depth === 0 && canProbe(entry.name) && listedFolded.has(entry.name.toLowerCase()))
      candidates.add(entry.name);
  }
  const aliases = new Map<string, Picked>();
  const names = [...candidates];
  for (let start = 0; start < names.length; start += 64) {
    // oxlint-disable-next-line no-await-in-loop -- bound destination lookups.
    const found = await client.existingEntries(session, path, names.slice(start, start + 64));
    for (const entry of found) {
      if (occupied.has(entry.name)) occupied.set(entry.name, entry);
      else aliases.set(entry.name, entry);
    }
  }
  const reserved = new Set(occupied.keys());
  const planned = new Set<string>();
  const plannedFolded = new Set<string>();
  const aliasKeys = new Set([...aliases.keys()].map((name) => name.toLowerCase()));
  const reserveFolded = aliases.size > 0 && listedFolded.size === entries.length;
  const conflicts: CopyConflict[] = [];
  for (const [index, { entry, depth }] of plan.entries()) {
    if (depth !== 0) continue;
    const { name } = entry;
    const folded = name.toLowerCase();
    const existing = occupied.get(name) ?? aliases.get(name);
    if (existing) {
      conflicts.push({
        index,
        incoming: entry,
        existing,
        canReplace:
          existing.kind === "file" &&
          existing.canReplace === true &&
          existing.size != null &&
          entry.kind === "file" &&
          !planned.has(name) &&
          !(reserveFolded && aliasKeys.has(folded) && plannedFolded.has(folded)),
      });
    } else {
      occupied.set(name, entry);
    }
    reserved.add(name);
    planned.add(name);
    plannedFolded.add(name.toLowerCase());
  }
  const byIndex = new Map(conflicts.map((conflict) => [conflict.index, conflict]));
  const verified = new Map<number, Picked>();
  const verify = async (index: number) => {
    const conflict = byIndex.get(index);
    if (!conflict?.canReplace || !canQueue()) return false;
    const expected = conflict.existing;
    verified.delete(index);
    const [found] = await client.existingEntries(session, path, [expected.name], true);
    if (
      !canQueue() ||
      !found?.digest ||
      found.canReplace !== true ||
      found.kind !== "file" ||
      found.name !== expected.name ||
      found.size !== expected.size ||
      found.modified !== expected.modified ||
      found.mode !== expected.mode
    )
      return false;
    verified.set(index, found);
    return true;
  };
  const choices = conflicts.length
    ? await choose(conflicts, verify)
    : new Map<number, ConflictChoice>();
  if (!choices || !canQueue()) return;
  const copies = new Map<number, CopyDecision | null>();
  const counters = new Map<string, number>();
  for (const conflict of conflicts) {
    const choice = choices.get(conflict.index);
    if (choice === "skip") {
      copies.set(conflict.index, null);
    } else if (choice === "replace" && conflict.canReplace) {
      const { name, size, modified, mode, digest } = verified.get(conflict.index) ?? {};
      if (!name || size == null || !digest)
        throw new Error("The destination version is unavailable.");
      copies.set(conflict.index, {
        name,
        replace: {
          digest,
          size: String(size),
          modified: modified == null ? null : String(modified),
          mode: mode ?? null,
        },
      });
    } else if (choice === "keepBoth") {
      const original = conflict.incoming.name;
      const base = reserveFolded ? original.toLowerCase() : original;
      let number = counters.get(base) ?? 0;
      let name: string;
      for (;;) {
        number += 1;
        name = numberedCopyName(original, number, conflict.incoming.kind === "dir");
        if (reserved.has(name) || (reserveFolded && plannedFolded.has(name.toLowerCase())))
          continue;
        if (!canProbe(name) || !listedFolded.has(name.toLowerCase())) break;
        // oxlint-disable-next-line no-await-in-loop -- check the candidate's spelling before reserving it.
        const [taken] = await client.existingEntries(session, path, [name]);
        if (!taken) break;
      }
      counters.set(base, number);
      reserved.add(name);
      plannedFolded.add(name.toLowerCase());
      copies.set(conflict.index, { name, replace: null });
    } else {
      throw new Error("Choose an action for every name conflict.");
    }
  }
  if (!canQueue()) return;
  const queuedRoots = new Map<number, CopyRoot>();
  for (const [index, { entry, source, depth }] of plan.entries()) {
    const choice = copies.get(index);
    if (depth === 0 && choice !== null) {
      queuedRoots.set(index, {
        host: source.host,
        parent: source.path,
        name: entry.name,
        kind: entry.kind,
        ...(choice ? { targetName: choice.name } : {}),
      });
    }
  }
  recordRoots([...queuedRoots.values()]);
  await queuePlan(client, plan, dest, false, ids, onDirectory, copies, queuedRoots);
}

async function queuePlan(
  client: FilesClient,
  plan: readonly PlannedEntry[],
  dest: Location,
  replace: boolean,
  ids: number[],
  onDirectory?: () => void,
  choices?: ReadonlyMap<number, CopyDecision | null>,
  roots?: ReadonlyMap<number, CopyRoot>,
  wrapper?: number,
) {
  const directories: { id: number; start: number; depth: number }[] =
    wrapper === undefined ? [] : [{ id: wrapper, start: ids.length, depth: -1 }];
  const parents = [dest.path];
  let skippedDepth = Number.POSITIVE_INFINITY;
  async function seal(depth: number) {
    while (directories.length && directories[directories.length - 1]!.depth >= depth) {
      const dir = directories[directories.length - 1]!;
      // oxlint-disable-next-line no-await-in-loop -- register descendants before their parent.
      await (client.sealDirectory
        ? client.sealDirectory(dir.id)
        : client.localChange({
            kind: "sealDirectory",
            id: dir.id,
            children: ids.slice(dir.start),
          }));
      directories.pop();
    }
  }
  try {
    for (const [index, { entry, source, depth }] of plan.entries()) {
      if (depth > skippedDepth) continue;
      skippedDepth = Number.POSITIVE_INFINITY;
      // oxlint-disable-next-line no-await-in-loop -- close completed subtrees in postorder.
      await seal(depth);
      const choice = choices?.get(index);
      if (choice === null) {
        skippedDepth = depth;
        continue;
      }
      const root = roots?.get(index);
      const name = choice?.name ?? root?.targetName ?? entry.name;
      const path = joinPath(source.path, entry.name);
      const into = parents[depth]!;
      const target = joinPath(into, name);
      if (entry.kind === "file") {
        // oxlint-disable-next-line no-await-in-loop -- queue each file in selection order.
        const id = await (choices
          ? client.copyFile({
              from: source.host ? handle(source) : null,
              path,
              to: dest.host ? handle(dest) : null,
              into,
              name,
              replace: choice?.replace ?? null,
            })
          : copyFile(client, { ...source, path }, { ...dest, path: into }, replace));
        ids.push(id);
        if (root) root.transfer = id;
        continue;
      }
      const mkdir = {
        kind: "transferMkdir" as const,
        ...(depth === 0 && choice && { interactive: true }),
        parent: into,
        name,
        local_source: !source.host,
        ...(source.host && { source_sessions: [handle(source)] }),
        mode: entry.mode ?? null,
        modified: entry.modified ?? null,
      };
      // oxlint-disable-next-line no-await-in-loop -- create the parent before queueing its descendants.
      const result = await (dest.host
        ? client.change(handle(dest), mkdir)
        : client.localChange(mkdir));
      const id = typeof result === "object" && result ? result.id : result;
      const workPath = typeof result === "object" && result ? result.workPath : target;
      if (typeof id === "number") {
        ids.push(id);
        if (root) root.transfer = id;
        directories.push({ id, start: ids.length, depth });
      }
      onDirectory?.();
      parents[depth + 1] = workPath;
    }
    await seal(-1);
  } catch (error) {
    // An open ancestor is incomplete. Its staged descendants cannot be published.
    const root = directories[0];
    if (root) await cancelIncomplete(client, ids.slice(root.start - 1), error);
    throw error;
  }
}

async function cancelIncomplete(client: FilesClient, ids: number[], failure: unknown) {
  // A lost seal may already have committed. Retiring the plan lets the queue
  // discard only unpublished work whose seal was never accepted.
  if (failure instanceof SessionCommandError && failure.code === "unconfirmed") return;
  try {
    if (ids.length) {
      if (client.cancelIncompleteGroup) await client.cancelIncompleteGroup(ids);
      else await client.cancelGroup(ids);
    }
  } catch {
    // Report the copy failure even if the queue could not confirm its cleanup.
  }
}

export interface CopyRoot {
  host: string;
  parent: string;
  name: string;
  kind: Picked["kind"];
  targetName?: string;
  transfer?: number;
}
export interface CopyGroup {
  ids: number[];
  name: "Source" | "Destination";
  host: string;
  path: string;
  roots: CopyRoot[];
}

type CopyPane = CopyGroup["name"];
type CopyError = { host: string; path: string; message: string };

interface CopyState {
  groups: readonly CopyGroup[];
  errors: Partial<Record<CopyPane, CopyError | undefined>>;
  working: boolean;
}

class CopyRegistry {
  readonly #listeners = new Set<() => void>();
  #state: CopyState = { groups: [], errors: {}, working: false };

  getSnapshot = () => this.#state;
  subscribe = (listener: () => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  #publish(state: CopyState) {
    this.#state = state;
    for (const listener of this.#listeners) listener();
  }

  begin(name: CopyPane): boolean {
    if (this.#state.working) return false;
    this.#publish({
      ...this.#state,
      working: true,
      errors: { ...this.#state.errors, [name]: undefined },
    });
    return true;
  }

  report(name: CopyPane, error: CopyError) {
    const previous = this.#state.errors[name];
    const message =
      previous?.host === error.host && previous.path === error.path
        ? previous.message + " " + error.message
        : error.message;
    this.#publish({
      ...this.#state,
      errors: { ...this.#state.errors, [name]: { ...error, message } },
    });
  }

  // A conflict can be resolved while a later member of the batch is still queueing.
  readonly #pendingNames = new Map<number, string | null>();

  resolved = (row: TransferView) => {
    const path = transferDestination(row).path;
    const last = /^[a-z]:|^\\\\/i.test(path)
      ? Math.max(path.lastIndexOf("/"), path.lastIndexOf("\\"))
      : path.lastIndexOf("/");
    const name = row.status.kind === "skipped" ? null : path.slice(last + 1);
    const owner = this.#state.groups.find((group) =>
      group.roots.some((root) => root.transfer === row.id),
    );
    if (!owner) {
      if (this.#state.working) this.#pendingNames.set(row.id, name);
      return;
    }
    const updated = this.#applyNames(owner, new Map([[row.id, name]]));
    const groups = this.#state.groups.map((group) => (group === owner ? updated : group));
    this.#publish({ ...this.#state, groups });
  };

  #applyNames(group: CopyGroup, names: ReadonlyMap<number, string | null>): CopyGroup {
    const roots = group.roots.flatMap((root) => {
      const name = root.transfer === undefined ? undefined : names.get(root.transfer);
      return name === undefined ? [root] : name === null ? [] : [{ ...root, targetName: name }];
    });
    return { ...group, roots };
  }

  finish(group: CopyGroup, listed: ReadonlySet<number> | undefined) {
    if (this.#pendingNames.size) {
      group = this.#applyNames(group, this.#pendingNames);
      this.#pendingNames.clear();
    }
    const previous = this.#state.groups;
    const groups = group.ids.length
      ? [...(listed ? previous.filter((g) => g.ids.some((id) => listed.has(id))) : previous), group]
      : previous;
    this.#publish({ ...this.#state, groups, working: false });
  }

  restarted(id: number) {
    const groups = this.#state.groups.map((group) =>
      group.ids[0] === id ? { ...group, roots: [] } : group,
    );
    this.#publish({ ...this.#state, groups });
  }
}

// A reopened page observes enqueues started by earlier pages using the same backend.
const registries = new WeakMap<FilesClient, CopyRegistry>();
export function copyRegistry(client: FilesClient): CopyRegistry {
  let registry = registries.get(client);
  if (!registry) {
    registry = new CopyRegistry();
    registries.set(client, registry);
  }
  return registry;
}

/** Restart into a newly created directory. No entry in the uncertain tree is opened for writing. */
export async function restartGroup(
  client: FilesClient,
  group: CopyGroup,
  folder: string,
  destination: Location,
  sourceFor: (host: string) => Location | undefined,
  ids: number[],
  created: () => void,
  recordRoots?: (roots: CopyRoot[]) => void,
) {
  if (!folder.trim() || folder === "." || folder === ".." || /[/\\\0]/u.test(folder))
    throw new Error("Choose a new folder name, without path separators.");
  if (group.host !== destination.host)
    throw new Error("Reconnect the original destination host before restarting.");
  const path = joinPath(group.path, folder);
  if (group.roots.some((root) => canonical(joinPath(group.path, root.name)) === canonical(path)))
    throw new Error("Use a folder name different from the original destination.");
  if (group.roots.length > MAX_ENTRIES) throw new Error("The copy exceeds 100,000 entries.");
  const entries: CopySource[] = [];
  // Keep only the requested names from each listing, even for a selection
  // drawn from many large parent directories.
  const listings = new Map<string, Map<string, Picked | undefined>>();
  const read = new Set<string>();
  for (const root of group.roots) {
    if (!root.host) continue;
    const key = JSON.stringify([root.host, root.parent]);
    const wanted = listings.get(key) ?? new Map<string, Picked | undefined>();
    wanted.set(root.name, undefined);
    listings.set(key, wanted);
  }
  async function original(source: Location, name: string) {
    if (!source.host) return client.localEntry(joinPath(source.path, name));
    const key = JSON.stringify([source.host, source.path]);
    const listing = listings.get(key)!;
    if (!read.has(key)) {
      for (const entry of (await listSource(client, source)).entries) {
        if (listing.has(entry.name)) listing.set(entry.name, entry);
      }
      read.add(key);
    }
    return listing.get(name);
  }
  for (const root of group.roots) {
    const live = sourceFor(root.host);
    if (!live) throw new Error("Reconnect the original source host before restarting.");
    const source = { ...live, path: root.parent };
    const from = joinPath(root.parent, root.name);
    if (
      root.host === destination.host &&
      root.kind === "dir" &&
      (canonical(path) === canonical(from) || canonical(path).startsWith(canonical(from) + "/"))
    )
      throw new Error("Choose a destination outside the source.");
    // oxlint-disable-next-line no-await-in-loop -- verify each location before creating the new target
    const entry = await original(source, root.name);
    if (!entry || entry.name !== root.name || entry.kind !== root.kind)
      throw new Error("The original source changed: " + from);
    entries.push({ source, entry });
  }
  return withSelection(client, entries, { ...destination, path: group.path }, async (selected) => {
    const plan = await planCopy(selected, entries, { ...destination, path });
    const restarted = new Map<number, CopyRoot>();
    let rootIndex = 0;
    for (const [index, entry] of plan.entries()) {
      if (entry.depth !== 0) continue;
      const root = group.roots[rootIndex++]!;
      const { transfer: _previous, ...next } = root;
      restarted.set(index, next);
    }
    const mkdir = {
      kind: "transferMkdir" as const,
      parent: group.path,
      name: folder,
      local_source: false,
      source_sessions: [
        ...new Set(entries.flatMap(({ source }) => (source.host ? [handle(source)] : []))),
      ],
      mode: 0o700,
      modified: null,
    };
    const receipt = destination.host
      ? await selected.change(handle(destination), mkdir)
      : await selected.localChange(mkdir);
    if (
      !receipt ||
      typeof receipt !== "object" ||
      !receipt.workPath ||
      canonical(receipt.workPath) === canonical(path)
    ) {
      const failure = new Error(
        "The destination did not provide a private staging directory for this restart.",
      );
      const id = receipt && typeof receipt === "object" ? receipt.id : receipt;
      if (typeof id === "number") await cancelIncomplete(client, [id], failure);
      throw failure;
    }
    const { id: wrapper, workPath: work } = receipt;
    ids.push(wrapper);
    created();
    recordRoots?.([...restarted.values()]);
    await queuePlan(
      selected,
      plan,
      { ...destination, path: work },
      false,
      ids,
      created,
      new Map(),
      restarted,
      wrapper,
    );
  });
}
