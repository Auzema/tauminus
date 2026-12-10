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
//   3. Only the latest call started for the current destination can change its mark.
//   4. A check that did not find the system keeps the one found before: a
//      host that was offline for one check keeps its mark.
//
// Cost: a lookup is one map probe. At most SYSTEM_REQUESTS reads run at once;
// the remaining mounted hosts wait in a queue.

import { linuxSystemName } from "@/design/brand.ts";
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

/** The system the `os` check found, or `undefined` when it found none. */
export function systemOf(inventory: InventoryView): string | undefined {
  const probe = inventory.probes.find((p) => p.group === "os");
  if (probe?.status !== "found") return undefined;
  const os = probe.data[0];
  return os?.name === "Linux" ? linuxSystemName(os.distroId) : os?.name || undefined;
}

interface HostSystem {
  system?: string;
  version: number;
  /** Infinity while reading or after success. A failure records its retry deadline. */
  nextRead: number;
  timer?: ReturnType<typeof setTimeout>;
  listeners: Set<() => void>;
}

/** The resolved route and account matter even when the saved host ID is unchanged. */
function targetKey(host: HostView, groups: ReadonlyMap<string, GroupView>): string {
  const levels = [host.settings];
  for (let id = host.group; id && levels.length <= groups.size;) {
    const group = groups.get(id);
    if (!group) break;
    levels.push(group.settings);
    id = group.parent;
  }
  const setting = (key: keyof SettingsSpec) => levels.find((level) => level[key] != null)?.[key];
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
  return JSON.stringify([host.protocol, target, setting("identity")]);
}

export class HostSystems {
  readonly client: PreflightClient | undefined;
  readonly #entries = new Map<string, HostSystem>();
  readonly #queue = new Set<string>();
  #targets?: Map<string, string>;
  #running = 0;

  constructor(inner: PreflightClient | undefined) {
    this.client = inner && {
      get: (host) => this.#read(host, () => inner.get(host)),
      run: (host) => this.#read(host, () => inner.run(host)),
      setDefaultShell: (host, path) => this.#read(host, () => inner.setDefaultShell(host, path)),
    };
  }

  #entry(host: string): HostSystem {
    let entry = this.#entries.get(host);
    if (!entry) {
      entry = { version: 0, nextRead: 0, listeners: new Set() };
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
    return () => {
      entry.listeners.delete(listener);
      if (!entry.listeners.size) {
        this.#cancel(host, entry);
        if (this.#targets && !this.#targets.has(host)) this.#entries.delete(host);
      }
    };
  }

  /** A successful host list is authoritative even while its rows are unmounted. */
  retain(view: HostsView): void {
    if (!this.client) return;
    const groups = new Map(view.groups.map((group) => [group.id, group]));
    const previous = this.#targets;
    this.#targets = new Map(view.hosts.map((host) => [host.id, targetKey(host, groups)]));
    for (const [id, entry] of this.#entries) {
      if (previous && previous.get(id) === this.#targets.get(id)) continue;
      this.#cancel(id, entry);
      entry.version++;
      entry.nextRead = 0;
      delete entry.system;
      if (!this.#targets.has(id) && !entry.listeners.size) this.#entries.delete(id);
      for (const listener of entry.listeners) listener();
      this.#schedule(id, entry);
    }
  }

  #cancel(host: string, entry: HostSystem): void {
    this.#queue.delete(host);
    clearTimeout(entry.timer);
    delete entry.timer;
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
    this.#queue.add(host);
    this.#pump();
  }

  #pump(): void {
    for (const host of this.#queue) {
      if (this.#running >= SYSTEM_REQUESTS) return;
      this.#queue.delete(host);
      this.#running++;
      void this.client!.get(host)
        .catch(() => {})
        .finally(() => {
          this.#running--;
          this.#pump();
        });
    }
  }

  async #read(host: string | null, load: () => Promise<InventoryView>): Promise<InventoryView> {
    if (host === null || (this.#targets && !this.#targets.has(host))) return load();
    const entry = this.#entry(host);
    const version = ++entry.version;
    this.#cancel(host, entry);
    entry.nextRead = Infinity;
    try {
      const view = await load();
      const found = systemOf(view);
      if (entry.version === version && found && found !== entry.system) {
        entry.system = found;
        for (const listener of entry.listeners) listener();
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
