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
//   2. Stored reads and live preflight checks update the row. A shell save
//      changes the preference and carries a copy of the stored OS facts.
//   3. A successful write makes subsequent callers read the new inventory.
//      Overlapping live checks use request order, independent of the desktop clock.
//   4. A check that did not find the system keeps the one found before: a
//      host that was offline for one check keeps its mark, and an earlier
//      check that found it still counts when the failed one answers first.
//   5. A host saved without a check (imported, or saved from the form) has
//      no system. Once its row shows it connected, the store reads its system
//      once per run, with the OS-only check: it runs over the open connection,
//      never logs in or prompts, and reads nothing else. One that fails is not
//      retried until the app starts again. Any check that returns the `os`
//      group (a full check, as Add host runs, or the OS-only one) ends the wait.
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
import type { HostLinkClient } from "@/ipc/host-links.ts";

/** Reads in flight at once. */
export const SYSTEM_REQUESTS = 4;
/** When a read that failed is asked again. */
export const RETRY_MS = 60_000;

/** The system the `os` check found, or `undefined` when it found none. */
export function systemOf(inventory: InventoryView): string | undefined {
  const probe = inventory.probes.find((p) => p.group === "os");
  if (probe?.status !== "found") return undefined;
  const os = probe.data[0];
  if (!os?.name) return undefined;
  return os.name === "Linux" ? linuxSystemName(os.distroId) : os.name;
}

interface StoredRead {
  result: Promise<InventoryView>;
  required: boolean;
  shareable: boolean;
  start(): void;
  cancel(): void;
}

interface HostSystem {
  system?: string;
  lastCheck: number;
  generation: number;
  version: number;
  read?: StoredRead;
  /** Infinity while reading or after success. A failure records its retry deadline. */
  nextRead: number;
  /** A stored read came back without the `os` check: the host was never checked. */
  unchecked?: boolean;
  /** Watches the host's link while it waits for its first check. */
  stopLink?: () => void;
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
  // An absent username field means the identity is unavailable. Null is a loaded key-only identity.
  return JSON.stringify([
    host.protocol,
    target,
    { identity, user: identityUsers.get(identity) },
    jump,
  ]);
}

export class HostSystems {
  readonly client: PreflightClient | undefined;
  readonly #inner: PreflightClient | undefined;
  readonly #entries = new Map<string | null, HostSystem>();
  readonly #queue = new Set<StoredRead>();
  readonly #links: HostLinkClient | undefined;
  /** Hosts checked this run because they had no system: never twice. */
  readonly #learned = new Set<string>();
  #targets?: Map<string, string>;
  #running = 0;

  constructor(inner: PreflightClient | undefined, links?: HostLinkClient) {
    this.#inner = inner;
    this.#links = links;
    this.client = inner && {
      get: (host) => this.#stored(host, true),
      run: (host) => this.#read(host, () => inner.run(host)),
      ...(inner.os && {
        os: (host: string | null) => this.#read(host, () => inner.os!(host)),
      }),
      setDefaultShell: async (host, path) => {
        const entry = this.#entry(host);
        const generation = entry.generation;
        const view = await inner.setDefaultShell(host, path);
        const read = entry.read;
        // A pending read can still supply the row's OS, but its shell preference may be stale.
        if (entry.generation === generation && read && !this.#queue.has(read))
          read.shareable = false;
        return view;
      },
    };
  }

  #entry(host: string | null): HostSystem {
    let entry = this.#entries.get(host);
    if (!entry) {
      entry = { generation: 0, version: 0, lastCheck: 0, nextRead: 0, listeners: new Set() };
      this.#entries.set(host, entry);
    }
    return entry;
  }

  system(host: string): string | undefined {
    return this.#entries.get(host)?.system;
  }

  /** Only mounted rows keep a queued read or a retry timer alive. */
  watch(host: string, listener: () => void): () => void {
    if (!this.client) return () => {};
    const entry = this.#entry(host);
    entry.listeners.add(listener);
    this.#schedule(host, entry);
    // The last row going away stopped the wait for its link: a row shown
    // again for a host still never checked starts it again.
    if (entry.unchecked) this.#learnWhenConnected(host, entry);
    return () => {
      entry.listeners.delete(listener);
      if (!entry.listeners.size) {
        entry.stopLink?.();
        delete entry.stopLink;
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
      // A new destination is a host not yet asked this run.
      this.#learned.delete(id);
      entry.stopLink?.();
      delete entry.stopLink;
      delete entry.unchecked;
      entry.generation++;
      entry.version++;
      entry.nextRead = 0;
      delete entry.system;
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
    if (entry.read?.shareable) {
      if (required) entry.read.required = true;
      return entry.read.result;
    }
    let start!: () => void;
    let cancel!: () => void;
    const result = new Promise<InventoryView>((resolve, reject) => {
      cancel = () => reject(new Error("The queued inventory read is no longer current."));
      start = () =>
        resolve(
          this.#read(host, () => this.#inner!.get(host), read).finally(() => {
            if (entry.read === read) delete entry.read;
            this.#running--;
            this.#pump();
          }),
        );
    });
    const read: StoredRead = { result, required, shareable: true, start, cancel };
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

  /** Rule 5: read the system of a never-checked host once, when its link is up. */
  #learnWhenConnected(host: string, entry: HostSystem): void {
    const client = this.client;
    if (!this.#links || !client?.os || entry.stopLink || this.#learned.has(host)) return;
    if (!entry.listeners.size) return;
    let stop: (() => void) | undefined = undefined;
    const done = () => {
      stop?.();
      if (entry.stopLink && entry.stopLink === stop) delete entry.stopLink;
    };
    stop = this.#links.subscribe(
      host,
      (view) => {
        if (view.kind !== "status" || view.connection.kind !== "connected") return;
        if (this.#learned.has(host) || !entry.unchecked) return done();
        this.#learned.add(host);
        done();
        void client.os?.(host).catch(() => {});
      },
      () => done(),
    );
    // The first status can arrive before subscribe returns.
    if (this.#learned.has(host)) stop();
    else entry.stopLink = stop;
  }

  async #read(
    host: string | null,
    load: () => Promise<InventoryView>,
    stored?: StoredRead,
  ): Promise<InventoryView> {
    const entry = this.#entry(host);
    const generation = entry.generation;
    const version = ++entry.version;
    clearTimeout(entry.timer);
    delete entry.timer;
    entry.nextRead = Infinity;
    try {
      const view = await load();
      if (entry.generation !== generation) return view;
      if (stored) {
        if (entry.read !== stored) return view;
      } else {
        // Existing callers get their original snapshot. A queued read has yet to take one.
        if (entry.read && !this.#queue.has(entry.read)) delete entry.read;
        // Rule 4 in request order: a check that found no system never hides an earlier
        // one that did, even when it answers first.
        if (systemOf(view) !== undefined) {
          if (version < entry.lastCheck) return view;
          entry.lastCheck = version;
        }
      }
      if (host === null || (this.#targets && !this.#targets.has(host))) return view;
      const found = systemOf(view);
      if (view.probes.some((p) => p.group === "os")) {
        // Rule 5: a check returned the system's group, so the host needs no other.
        delete entry.unchecked;
        entry.stopLink?.();
        delete entry.stopLink;
      } else if (stored) {
        entry.unchecked = true;
        this.#learnWhenConnected(host, entry);
      }
      if (found && found !== entry.system) {
        entry.system = found;
        for (const listener of entry.listeners) listener();
      }
      return view;
    } catch (error) {
      if (host !== null && entry.version === version && (!stored || entry.read === stored)) {
        entry.nextRead = Date.now() + RETRY_MS;
        this.#schedule(host, entry);
      }
      throw error;
    }
  }
}
