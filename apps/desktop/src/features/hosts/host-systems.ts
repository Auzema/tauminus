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
//      per window. After a failed read, a row that asks once RETRY_MS has
//      passed reads again; until then the row keeps its generic icon.
//   2. Every inventory the app's preflight client returns (a check run from
//      Add host, Settings or the palette, a read by the launcher) updates the
//      host at once, so a row follows a check without asking again.
//   3. A read that started before a newer inventory arrived is dropped, so the
//      system shown never goes back to an older check.
//   4. A check that did not find the system keeps the one found before: a
//      host that was offline for one check keeps its mark.
//
// Cost: a lookup is one map probe. At most SYSTEM_REQUESTS reads run at once;
// the rest wait in a queue. Memory is one entry per host a row asked about.

import { linuxSystemName } from "@/design/brand.ts";
import type { InventoryView, PreflightClient } from "@/ipc/index.ts";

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

export class HostSystems {
  /** The client the app uses: the given one, with every inventory it returns kept here. */
  readonly client: PreflightClient | undefined;
  readonly #inner: PreflightClient | undefined;
  readonly #now: () => number;
  /** The system per host; `null` once a read answered without one. */
  readonly #known = new Map<string, string | null>();
  /** Bumped by every inventory kept for a host, so an older read is dropped. */
  readonly #version = new Map<string, number>();
  /** Hosts asked about and not failed; a failed one holds when it failed. */
  readonly #asked = new Map<string, number | "asked">();
  readonly #queue: string[] = [];
  #running = 0;
  readonly #listeners = new Set<() => void>();

  constructor(inner: PreflightClient | undefined, now: () => number = Date.now) {
    this.#inner = inner;
    this.#now = now;
    this.client = inner && {
      get: async (host) => this.#keep(host, await inner.get(host)),
      run: async (host) => this.#keep(host, await inner.run(host)),
      setDefaultShell: async (host, path) =>
        this.#keep(host, await inner.setDefaultShell(host, path)),
    };
  }

  subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  /** The system of a saved host, or `undefined` while it is not known. */
  system(host: string): string | undefined {
    return this.#known.get(host) ?? undefined;
  }

  /** Reads the host's kept checks unless it was asked already (rule 1). */
  request(host: string): void {
    if (!this.#inner) return;
    const asked = this.#asked.get(host);
    if (asked === "asked" || (asked !== undefined && this.#now() - asked < RETRY_MS)) return;
    this.#asked.set(host, "asked");
    this.#queue.push(host);
    this.#pump();
  }

  #pump(): void {
    const inner = this.#inner;
    if (!inner) return;
    while (this.#running < SYSTEM_REQUESTS) {
      const host = this.#queue.shift();
      if (host === undefined) return;
      this.#running++;
      const version = this.#version.get(host) ?? 0;
      void inner
        .get(host)
        .then(
          (view) => {
            // Rule 3: a newer inventory came in while this read ran.
            if ((this.#version.get(host) ?? 0) === version) this.#keep(host, view);
          },
          () => this.#asked.set(host, this.#now()),
        )
        .finally(() => {
          this.#running--;
          this.#pump();
        });
    }
  }

  #keep(host: string | null, view: InventoryView): InventoryView {
    if (host === null) return view;
    // A host the client answered for needs no read of its own.
    this.#asked.set(host, "asked");
    this.#version.set(host, (this.#version.get(host) ?? 0) + 1);
    const found = systemOf(view);
    const before = this.#known.get(host);
    // Rule 4: a check without the system keeps the one found before.
    const next = found ?? before ?? null;
    if (next !== before) {
      this.#known.set(host, next);
      for (const listener of this.#listeners) listener();
    }
    return view;
  }
}
