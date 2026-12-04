// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What the host tree knows of each saved host's sessions: the last answer of
// the backend, whether a scan is running, and why the last one failed (spec
// 6.1, ADR 0044). The backend owns the data. This store only asks, keeps the
// last answer and shows it.
//
// Rules, tested in inventory-store.test.ts including every order of reads and
// scans over one host:
//
//   1. A failed scan keeps the sessions of the last good one. The backend
//      sends both, and a scan call that did not answer at all leaves the last
//      answer as it was and only adds its cause.
//   2. One scan per host at a time: a scan asked while one runs joins it.
//   3. A scan runs after each connect: the link going from not usable to
//      usable (`connected`, or `stateUnavailable` where SSH is up and only the
//      host state is missing). Staying usable runs nothing, and a link that
//      goes down and up again runs one more. Nothing else starts a scan but
//      Rescan and Retry.
//   4. A read (`get`) during which a scan started or ended is dropped, since
//      the backend may have answered it before that scan's result was kept.
//      So the sessions shown never go back to an older scan.
//   5. An answer for a host the tree no longer lists is dropped.
//
// Cost: every operation is O(1) in the number of hosts. A link change costs
// one map lookup, and one scan call when rule 3 says so.

import {
  type HostLinkClient,
  type LinkView,
  type SessionInventoryClient,
  type SessionInventoryView,
  SessionCommandError,
} from "@/ipc/index.ts";

export interface HostInventory {
  readonly scanning: boolean;
  /** The last answer of the backend; kept when a scan fails. */
  readonly view: SessionInventoryView | undefined;
  /** Why a scan call did not answer at all; a failed scan is in `view.failure`. */
  readonly error: string | undefined;
}

const NONE: HostInventory = { scanning: false, view: undefined, error: undefined };

/** What the host row says about its discovery, if anything. */
export type Discovery =
  | { readonly kind: "scanning" }
  | { readonly kind: "failed"; readonly message: string };

export type InventorySnapshot = ReadonlyMap<string, HostInventory>;

/** What a host row says about its sessions in `snapshot`. O(1). */
export function discoveryOf(snapshot: InventorySnapshot, host: string): Discovery | undefined {
  const state = snapshot.get(host) ?? NONE;
  if (state.scanning) return { kind: "scanning" };
  const message = state.error ?? state.view?.failure?.message;
  return message === undefined ? undefined : { kind: "failed", message };
}

/** A link on which a scan can run: SSH is up, with or without the host state. */
export function linkIsUp(link: LinkView | undefined): boolean {
  return link?.kind === "connected" || link?.kind === "stateUnavailable";
}

/** Why Rescan sessions is off, or `undefined` when it can run. */
export function rescanReason(link: LinkView | undefined, scanning: boolean): string | undefined {
  if (scanning) return "A scan of this host is already running";
  switch (link?.kind) {
    case "connected":
    case "stateUnavailable":
      return undefined;
    case "connecting":
      return "The host is connecting";
    case "syncing":
      return "The host state is being read";
    case "reconnecting":
      return "The host is reconnecting";
    case "disabled":
      return "This host is disabled";
    case "removed":
      return "This saved host was removed";
    default:
      return "Connect to this host first";
  }
}

/** The line a Rescan leaves in the notices: runtimes, sessions, new and unassigned. */
export function scanSummary(label: string, view: SessionInventoryView): string {
  const runtimes = view.runtimes
    .filter((r) => r.state !== "absent")
    .map((r) =>
      `${r.kind} ${r.version ?? ""}${r.state === "notRunning" ? " (no server)" : ""}`.trim(),
    );
  const count = view.sessions.length;
  const sessions = `${count} session${count === 1 ? "" : "s"}`;
  const unassigned = view.unassigned === null ? "" : `, ${view.unassigned} unassigned`;
  return `${label}: ${runtimes.join(", ") || "no tmux"}, ${sessions}; ${view.new} new${unassigned}`;
}

interface Watch {
  unsubscribe: () => void;
  up: boolean;
}

export class InventoryStore {
  readonly #client: SessionInventoryClient;
  readonly #links: HostLinkClient | undefined;
  readonly #notify: ((message: string) => void) | undefined;
  readonly #listeners = new Set<() => void>();
  #state: InventorySnapshot = new Map();
  readonly #flights = new Map<string, Promise<void>>();
  /** Counts the starts and ends of scans per host: rule 4. */
  readonly #activity = new Map<string, number>();
  /** Counts the times a host left the tree: rule 5. */
  readonly #epoch = new Map<string, number>();
  readonly #watch = new Map<string, Watch>();

  constructor(
    client: SessionInventoryClient,
    links?: HostLinkClient,
    notify?: (message: string) => void,
  ) {
    this.#client = client;
    this.#links = links;
    this.#notify = notify;
  }

  readonly subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  };

  readonly getSnapshot = (): InventorySnapshot => this.#state;

  state(host: string): HostInventory {
    return this.#state.get(host) ?? NONE;
  }

  /** What the host row says about its sessions: a scan running, or why the last failed. */
  discovery(host: string): Discovery | undefined {
    return discoveryOf(this.#state, host);
  }

  /**
   * Follows these hosts: reads what the backend kept for each new one, scans
   * after each connect, and forgets the ones no longer listed. O(H) per call.
   */
  sync(hosts: readonly string[]): void {
    const wanted = new Set(hosts);
    for (const [host, watch] of this.#watch) {
      if (wanted.has(host)) continue;
      watch.unsubscribe();
      this.#watch.delete(host);
      this.#forget(host);
    }
    for (const host of hosts) {
      if (this.#watch.has(host)) continue;
      const watch: Watch = { unsubscribe: () => {}, up: false };
      this.#watch.set(host, watch);
      void this.read(host);
      if (!this.#links) continue;
      // The link may answer at once, before `watch` holds its unsubscribe.
      watch.unsubscribe = this.#links.subscribe(
        host,
        (link) => this.#onLink(host, watch, link),
        () => {},
      );
    }
  }

  /** Stops following every host. */
  dispose(): void {
    this.sync([]);
  }

  #onLink(host: string, watch: Watch, link: LinkView): void {
    if (this.#watch.get(host) !== watch) return;
    const up = linkIsUp(link);
    const was = watch.up;
    watch.up = up;
    if (up && !was) void this.scan(host);
  }

  #forget(host: string): void {
    this.#epoch.set(host, (this.#epoch.get(host) ?? 0) + 1);
    this.#activity.set(host, (this.#activity.get(host) ?? 0) + 1);
    this.#flights.delete(host);
    const next = new Map(this.#state);
    next.delete(host);
    this.#set(next);
  }

  #set(next: InventorySnapshot): void {
    this.#state = next;
    for (const listener of this.#listeners) listener();
  }

  #update(host: string, change: Partial<HostInventory>): void {
    const next = new Map(this.#state);
    next.set(host, { ...this.state(host), ...change });
    this.#set(next);
  }

  #bump(host: string): number {
    const count = (this.#activity.get(host) ?? 0) + 1;
    this.#activity.set(host, count);
    return count;
  }

  /** Reads what the backend kept, without asking the host. Rule 4 decides if it shows. */
  async read(host: string): Promise<void> {
    const epoch = this.#epoch.get(host) ?? 0;
    const activity = this.#activity.get(host) ?? 0;
    let view: SessionInventoryView;
    try {
      view = await this.#client.get(host);
    } catch {
      return;
    }
    if ((this.#epoch.get(host) ?? 0) !== epoch) return;
    if ((this.#activity.get(host) ?? 0) !== activity) return;
    this.#update(host, { view: { ...view, new: 0 } });
  }

  /**
   * Asks the host for its sessions. A scan already running is joined. With
   * `announce` the result is noted in the notices under `label`.
   */
  scan(host: string, announce?: { readonly label: string }): Promise<void> {
    const running = this.#flights.get(host);
    if (running) return running;
    const epoch = this.#epoch.get(host) ?? 0;
    this.#bump(host);
    this.#update(host, { scanning: true, error: undefined });
    const flight = this.#client.scan(host).then(
      (view) => this.#finish(host, epoch, { view }, announce),
      (error: unknown) => this.#fail(host, epoch, error),
    );
    this.#flights.set(host, flight);
    return flight;
  }

  #finish(
    host: string,
    epoch: number,
    answer: { view: SessionInventoryView },
    announce: { readonly label: string } | undefined,
  ): void {
    if ((this.#epoch.get(host) ?? 0) !== epoch) return;
    this.#flights.delete(host);
    this.#bump(host);
    this.#update(host, { scanning: false, view: answer.view, error: undefined });
    if (announce && !answer.view.failure) {
      this.#notify?.(scanSummary(announce.label, answer.view));
    }
  }

  #fail(host: string, epoch: number, error: unknown): void {
    if ((this.#epoch.get(host) ?? 0) !== epoch) return;
    this.#flights.delete(host);
    this.#bump(host);
    const code = error instanceof SessionCommandError ? error.code : undefined;
    // Busy: a scan runs elsewhere. Cancelled: the saved host changed under the
    // scan and the backend kept nothing. Either way the backend knows best.
    if (code === "busy" || code === "cancelled") {
      this.#update(host, { scanning: false, error: undefined });
      void this.read(host);
      return;
    }
    const message = error instanceof Error ? error.message : "";
    this.#update(host, {
      scanning: false,
      error: message === "" ? "The scan could not run" : message,
    });
  }
}
