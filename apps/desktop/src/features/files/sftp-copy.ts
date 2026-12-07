// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { EntryView, FilesClient, Listing } from "@/ipc/index.ts";
import { joinPath } from "./files-store.ts";

export interface Location {
  host: string;
  session?: number | undefined;
  path: string;
}
export type Picked = Pick<EntryView, "name" | "kind"> &
  Partial<Pick<EntryView, "mode" | "modified">>;
export async function listAt(client: FilesClient, loc: Location): Promise<Listing> {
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
export interface CopySource {
  source: Location;
  entry: Picked;
}

interface PlannedEntry extends CopySource {
  depth: number;
}

const MAX_ENTRIES = 100_000;
const MAX_PATH_CHARS = 16 * 1024 * 1024;
const MAX_DEPTH = 128;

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
    const { entries } = await listAt(client, source);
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

export async function copyRoots(
  client: FilesClient,
  roots: readonly CopySource[],
  dest: Location,
  replace: boolean,
  ids: number[],
  onDirectory?: () => void,
) {
  const plan = await planCopy(client, roots, dest);
  await queuePlan(client, plan, dest, replace, ids, onDirectory);
}

async function queuePlan(
  client: FilesClient,
  plan: readonly PlannedEntry[],
  dest: Location,
  replace: boolean,
  ids: number[],
  onDirectory?: () => void,
) {
  const directories: { id: number; start: number; depth: number }[] = [];
  const parents = [dest.path];
  async function seal(depth: number) {
    while (directories.length && directories[directories.length - 1]!.depth >= depth) {
      const dir = directories[directories.length - 1]!;
      // oxlint-disable-next-line no-await-in-loop -- register descendants before their parent.
      await client.localChange({
        kind: "sealDirectory",
        id: dir.id,
        children: ids.slice(dir.start),
      });
      directories.pop();
    }
  }
  try {
    for (const { entry, source, depth } of plan) {
      // oxlint-disable-next-line no-await-in-loop -- close completed subtrees in postorder.
      await seal(depth);
      const path = joinPath(source.path, entry.name);
      const into = parents[depth]!;
      const target = joinPath(into, entry.name);
      if (entry.kind === "file") {
        // oxlint-disable-next-line no-await-in-loop -- queue each file in selection order.
        ids.push(await copyFile(client, { ...source, path }, { ...dest, path: into }, replace));
        continue;
      }
      const mkdir = {
        kind: "transferMkdir" as const,
        parent: into,
        name: entry.name,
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
        directories.push({ id, start: ids.length, depth });
      }
      onDirectory?.();
      parents[depth + 1] = workPath;
    }
    await seal(0);
  } catch (error) {
    // An open ancestor is incomplete. Its staged descendants cannot be published.
    const root = directories[0];
    if (root) await client.cancelGroup(ids.slice(root.start - 1));
    throw error;
  }
}

export interface CopyRoot {
  host: string;
  parent: string;
  name: string;
  kind: Picked["kind"];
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

  finish(group: CopyGroup, listed: ReadonlySet<number> | undefined) {
    const previous = this.#state.groups;
    const groups = group.ids.length
      ? [...(listed ? previous.filter((g) => g.ids.some((id) => listed.has(id))) : previous), group]
      : previous;
    this.#publish({ ...this.#state, groups, working: false });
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
      for (const entry of (await listAt(client, source)).entries) {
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
  const plan = await planCopy(client, entries, { ...destination, path });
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
    ? await client.change(handle(destination), mkdir)
    : await client.localChange(mkdir);
  if (
    !receipt ||
    typeof receipt !== "object" ||
    !receipt.workPath ||
    canonical(receipt.workPath) === canonical(path)
  ) {
    if (typeof receipt === "number") await client.cancelGroup([receipt]);
    else if (receipt && typeof receipt === "object") await client.cancelGroup([receipt.id]);
    throw new Error(
      "The destination did not provide a private staging directory for this restart.",
    );
  }
  const { id: wrapper, workPath: work } = receipt;
  ids.push(wrapper);
  created();
  try {
    await queuePlan(client, plan, { ...destination, path: work }, false, ids, created);
    await client.localChange({ kind: "sealDirectory", id: wrapper, children: ids.slice(1) });
  } catch (error) {
    if (ids.length) await client.cancelGroup(ids);
    throw error;
  }
}
