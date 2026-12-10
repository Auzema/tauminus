// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The operating system of each saved host, as the `os` check of its last
// preflight found it (`Windows`, or what `uname -s` prints, such as `Linux`
// or `Darwin`), with a distribution mark when Linux reports a known ID. The
// backend keeps each host's checks; this store only reads them.
//
// Rules, tested in host-systems.test.ts:
//
//   1. A row asks when it mounts; the store reads a host's kept checks once
//      per destination. A mounted row retries a failed read after RETRY_MS.
//   2. Every inventory the app's preflight client returns (a check run from
//      Add host, Settings or the palette, a read by the launcher) updates the
//      host at once, so a row follows a check without asking again.
//   3. The newest OS observation wins for the current destination. A live
//      result wins a tie against a cached read; like requests use start order.
//   4. A check that did not find the system keeps the one found before: a
//      host that was offline for one check keeps its mark.
//
// Cost: a lookup is one map probe. At most SYSTEM_REQUESTS reads run at once;
// the remaining stored reads wait in a queue.

import { linuxSystemName } from "@/design/brand.ts";
import type { ConnectionDefaults } from "@/features/settings-dialog/hub.ts";
import type {
  GroupView,
  HostsView,
  HostView,
  InventoryView,
  PreflightClient,
  SettingsSpec,
} from "@/ipc/index.ts";

/** Reads in flight at once. */
export const SYSTEM_REQUESTS = 4;
/** When a read that failed is asked again. */
export const RETRY_MS = 60_000;

function observation(inventory: InventoryView) {
  const probe = inventory.probes.find((p) => p.group === "os");
  if (probe?.status !== "found") return undefined;
  const os = probe.data[0];
  if (!os?.name) return undefined;
  return {
    system: os.name === "Linux" ? linuxSystemName(os.distroId) : os.name,
    at: os.observedMs ?? probe.observedMs ?? -1,
  };
}

/** The system the `os` check found, or `undefined` when it found none. */
export function systemOf(inventory: InventoryView): string | undefined {
  return observation(inventory)?.system;
}

interface StoredRead {
  result: Promise<InventoryView>;
  required: boolean;
  start(): void;
  cancel(): void;
}

interface HostSystem {
  mark?: { system: string; at: number; stored: boolean; order: number };
  generation: number;
  version: number;
  read?: StoredRead;
  /** Infinity while reading or after success. A failure records its retry deadline. */
  nextRead: number;
  timer?: ReturnType<typeof setTimeout>;
  listeners: Set<() => void>;
}

/** The resolved route and account matter even when the saved host ID is unchanged. */
function targetKey(
  host: HostView,
  groups: ReadonlyMap<string, GroupView>,
  defaults: ConnectionDefaults,
  identityUsers: ReadonlyMap<string, string | null>,
): string {
  const levels = [host.settings];
  for (let id = host.group; id && levels.length <= groups.size;) {
    const group = groups.get(id);
    if (!group) break;
    levels.push(group.settings);
    id = group.parent;
  }
  const setting = <K extends keyof SettingsSpec>(key: K) =>
    levels.find((level) => level[key] != null)?.[key];
  // A vault-supplied user can leave the display target unresolved.
  const target = host.target ?? [
    host.address,
    setting("user"),
    setting("port"),
    setting("route"),
    setting("jumps"),
    setting("methods"),
    setting("identityFiles"),
    setting("identitiesOnly"),
    setting("identityAgent"),
  ];
  if (host.protocol === "telnet") return JSON.stringify([host.protocol, target]);
  const identity = setting("identity") || defaults.identity;
  // An explicit route or jump list (including an empty list) overrides the Connections jump.
  const jump = setting("jumps") == null && setting("route") == null ? defaults.jump : "";
  return JSON.stringify([host.protocol, target, identity, identityUsers.get(identity), jump]);
}

export class HostSystems {
  readonly client: PreflightClient | undefined;
  readonly #inner: PreflightClient | undefined;
  readonly #entries = new Map<string | null, HostSystem>();
  readonly #queue = new Set<StoredRead>();
  #targets?: Map<string, string>;
  #running = 0;

  constructor(inner: PreflightClient | undefined) {
    this.#inner = inner;
    this.client = inner && {
      get: (host) => this.#stored(host, true),
      run: (host) => this.#read(host, () => inner.run(host)),
      setDefaultShell: (host, path) => this.#read(host, () => inner.setDefaultShell(host, path)),
    };
  }

  #entry(host: string | null): HostSystem {
    let entry = this.#entries.get(host);
    if (!entry) {
      entry = { generation: 0, version: 0, nextRead: 0, listeners: new Set() };
      this.#entries.set(host, entry);
    }
    return entry;
  }

  system(host: string): string | undefined {
    return this.#entries.get(host)?.mark?.system;
  }

  /** Only mounted rows keep a queued read or a retry timer alive. */
  watch(host: string, listener: () => void): () => void {
    if (!this.client) return () => {};
    const entry = this.#entry(host);
    entry.listeners.add(listener);
    this.#schedule(host, entry);
    return () => {
      entry.listeners.delete(listener);
      if (!entry.listeners.size) {
        this.#cancel(entry, false);
        if (this.#targets && !this.#targets.has(host)) this.#entries.delete(host);
      }
    };
  }

  /** A successful host list is authoritative even while its rows are unmounted. */
  retain(
    view: HostsView,
    defaults: (id: string) => ConnectionDefaults,
    identityUsers: ReadonlyMap<string, string | null>,
  ): void {
    if (!this.client) return;
    const groups = new Map(view.groups.map((group) => [group.id, group]));
    const previous = this.#targets;
    this.#targets = new Map(
      view.hosts.map((host) => [
        host.id,
        targetKey(host, groups, defaults(host.id), identityUsers),
      ]),
    );
    for (const [id, entry] of this.#entries) {
      if (id === null || (previous && previous.get(id) === this.#targets.get(id))) continue;
      this.#cancel(entry, true);
      entry.generation++;
      entry.version++;
      entry.nextRead = 0;
      delete entry.mark;
      if (!this.#targets.has(id) && !entry.listeners.size) this.#entries.delete(id);
      for (const listener of entry.listeners) listener();
      this.#schedule(id, entry);
    }
  }

  #cancel(entry: HostSystem, destinationChanged: boolean): void {
    clearTimeout(entry.timer);
    delete entry.timer;
    const read = entry.read;
    if (!read || (!destinationChanged && (read.required || !this.#queue.has(read)))) return;
    delete entry.read;
    if (this.#queue.delete(read)) read.cancel();
  }

  #schedule(host: string, entry: HostSystem): void {
    if (!entry.listeners.size || entry.nextRead === Infinity) return;
    if (this.#targets && !this.#targets.has(host)) return;
    const delay = entry.nextRead - Date.now();
    if (delay > 0) {
      entry.timer ??= setTimeout(() => {
        delete entry.timer;
        this.#schedule(host, entry);
      }, delay);
      return;
    }
    void this.#stored(host, false).catch(() => {});
  }

  /** Rows can withdraw a queued lookup; an explicit caller still needs its result. */
  #stored(host: string | null, required: boolean): Promise<InventoryView> {
    const entry = this.#entry(host);
    if (entry.read) {
      if (required) entry.read.required = true;
      return entry.read.result;
    }
    let start!: () => void;
    let cancel!: () => void;
    const result = new Promise<InventoryView>((resolve, reject) => {
      cancel = () => reject(new Error("The queued inventory read is no longer current."));
      start = () =>
        resolve(
          this.#read(host, () => this.#inner!.get(host), true).finally(() => {
            if (entry.read === read) delete entry.read;
            this.#running--;
            this.#pump();
          }),
        );
    });
    const read: StoredRead = { result, required, start, cancel };
    entry.read = read;
    this.#queue.add(read);
    this.#pump();
    return result;
  }

  #pump(): void {
    for (const read of this.#queue) {
      if (this.#running >= SYSTEM_REQUESTS) return;
      this.#queue.delete(read);
      this.#running++;
      read.start();
    }
  }

  async #read(
    host: string | null,
    load: () => Promise<InventoryView>,
    stored = false,
  ): Promise<InventoryView> {
    if (host === null || (this.#targets && !this.#targets.has(host))) return load();
    const entry = this.#entry(host);
    const generation = entry.generation;
    const version = ++entry.version;
    clearTimeout(entry.timer);
    delete entry.timer;
    entry.nextRead = Infinity;
    try {
      const view = await load();
      const found = observation(view);
      if (entry.generation === generation && found) {
        const last = entry.mark;
        if (
          !last ||
          found.at > last.at ||
          (found.at === last.at && (stored === last.stored ? version > last.order : !stored))
        ) {
          entry.mark = { ...found, stored, order: version };
          if (found.system !== last?.system) {
            for (const listener of entry.listeners) listener();
          }
        }
      }
      return view;
    } catch (error) {
      if (entry.version === version) {
        entry.nextRead = Date.now() + RETRY_MS;
        this.#schedule(host, entry);
      }
      throw error;
    }
  }
}
