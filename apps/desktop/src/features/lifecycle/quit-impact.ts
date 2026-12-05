// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Pure Quit impact summary (spec 10-R13, 25.3).
//
// Computes what stops on This computer (local terminal and agent tabs, active
// port forwards, active transfers, plain SSH sessions per host) and what
// happens on remote hosts with tmux or Herdr (kept only when connected and
// confirmed by current per-runtime evidence; offline or rescanning hosts
// retain their last confirmed runtime and state last seen / unknown).

import type { HostInventory } from "@/features/hosts/inventory-store.ts";
import { paneIds } from "@/features/workspace/layout.ts";
import type { Tab } from "@/features/workspace/workspace.ts";
import type { HostView, LinkView, SessionSpec, TransferView } from "@/ipc/index.ts";

export type PersistentRuntime = "tmux" | "herdr";

export interface LastConfirmedRuntime {
  readonly runtime: PersistentRuntime;
  readonly observedMs: number;
}

export type QuitTransfersState =
  | { readonly kind: "loading" }
  | { readonly kind: "ready"; readonly transfers: readonly TransferView[] }
  | { readonly kind: "error"; readonly message: string };

export interface PlainSshHostImpact {
  readonly hostId: string;
  readonly hostName: string;
  readonly count: number;
}

export interface KeepingHostImpact {
  readonly hostId: string;
  readonly hostName: string;
  readonly runtime: PersistentRuntime;
}

export interface UnknownHostImpact {
  readonly hostId: string;
  readonly hostName: string;
  readonly runtime: PersistentRuntime;
  /** Formatted status line, e.g. `last seen 14:32, state unknown until reconnect`. */
  readonly text: string;
}

export interface QuitImpact {
  readonly localTabs: number;
  readonly activeForwards: number;
  readonly activeTransfers: number;
  readonly transfersStatus:
    | { readonly kind: "loading" }
    | { readonly kind: "ready" }
    | { readonly kind: "error"; readonly message: string };
  readonly plainSshByHost: readonly PlainSshHostImpact[];
  readonly keeping: readonly KeepingHostImpact[];
  readonly unknown: readonly UnknownHostImpact[];
}

export interface QuitImpactInput {
  readonly tabs: readonly Tab[];
  readonly specOf: (paneId: string) => SessionSpec | undefined;
  readonly hosts: readonly HostView[];
  readonly links: ReadonlyMap<string, LinkView>;
  readonly inventory: ReadonlyMap<string, HostInventory>;
  /** Last confirmed persistent runtime per host (for offline Herdr/tmux retention). */
  readonly lastConfirmed?: ReadonlyMap<string, LastConfirmedRuntime>;
  readonly activeForwards: number;
  readonly transfers: readonly TransferView[] | QuitTransfersState;
  /** Custom formatter for `last seen <time>` timestamps (defaults to local HH:MM). */
  readonly formatTime?: (ms: number) => string;
}

/** Formats a Unix millisecond timestamp as 24-hour `HH:MM` in local time. */
export function formatLastSeenTime(ms: number): string {
  const date = new Date(ms);
  const hours = String(date.getHours()).padStart(2, "0");
  const minutes = String(date.getMinutes()).padStart(2, "0");
  return `${hours}:${minutes}`;
}

/**
 * Formats the honest offline message for a host with a persistent runtime.
 * Never claims sessions kept running when the host cannot confirm them.
 */
export function formatOfflineHostText(
  lastSeenMs: number | null | undefined,
  formatTime: (ms: number) => string = formatLastSeenTime,
): string {
  const when = lastSeenMs != null ? formatTime(lastSeenMs) : "earlier";
  return `last seen ${when}, state unknown until reconnect`;
}

function activeTransferCount(transfers: readonly TransferView[]): number {
  let count = 0;
  for (const transfer of transfers) {
    if (
      transfer.status.kind === "transferring" ||
      transfer.status.kind === "queued" ||
      transfer.status.kind === "paused"
    ) {
      count += 1;
    }
  }
  return count;
}

function hasSettledCleanInventory(inventory: HostInventory | undefined): boolean {
  return Boolean(
    inventory &&
    !inventory.scanning &&
    !inventory.error &&
    inventory.view &&
    !inventory.view.failure,
  );
}

function inventoryHasRunning(
  view: NonNullable<HostInventory["view"]>,
  kind: PersistentRuntime,
): boolean {
  const hasSessions = view.sessions.length > 0;
  return view.runtimes.some(
    (r) => r.kind === kind && (r.state === "running" || (r.state !== "absent" && hasSessions)),
  );
}

/**
 * Whether `inventory.view` holds a **successful** scan observation made at or
 * after the connection's initial runtime snapshot (`link.observedMs`).
 * A failed first scan has `scannedMs === null` and is NEVER newer than a
 * positive connection snapshot.
 */
function inventoryIsNewerOrEqual(
  link: Extract<LinkView, { kind: "connected" }>,
  view: NonNullable<HostInventory["view"]>,
): boolean {
  if (view.scannedMs == null) return false;
  if (link.observedMs == null) return true;
  return view.scannedMs >= link.observedMs;
}

/**
 * Affirmative current runtime evidence for a connected host, evaluated per
 * runtime and ordered by observation time:
 * - **Herdr:** confirmed by the live connection's `HostSnapshot` (`link.runtimes`)
 *   or by a settled clean inventory scan reporting Herdr running.
 * - **tmux:** ordered by timestamp between a successful `inventory.view`
 *   (`scannedMs != null`) and `link.observedMs`.
 *   - A newer successful scan confirming no tmux server overrides an older
 *     connection snapshot, even if a later scan fails.
 *   - A failed first scan (`scannedMs == null`) never discards a positive tmux
 *     result from the current connection.
 */
function confirmedRunningRuntime(
  link: LinkView | undefined,
  inventory: HostInventory | undefined,
): PersistentRuntime | undefined {
  if (link?.kind !== "connected") return undefined;

  const linkRuntimes = link.runtimes ?? [];
  const settledClean = hasSettledCleanInventory(inventory);
  const cleanView = settledClean ? inventory?.view : undefined;

  // Herdr: verified from the live connection snapshot or settled clean inventory.
  if (linkRuntimes.includes("herdr") || (cleanView && inventoryHasRunning(cleanView, "herdr"))) {
    return "herdr";
  }

  // tmux: while a rescan is running, wait for it rather than claiming confirmed.
  if (inventory?.scanning) return undefined;

  // If a successful inventory scan exists at or after the connection snapshot,
  // it is the freshest authority for tmux.
  const view = inventory?.view;
  if (view && inventoryIsNewerOrEqual(link, view)) {
    if (!inventoryHasRunning(view, "tmux")) {
      // Confirmed stopped at or after connect; never revive the older connection snapshot.
      return undefined;
    }
    // If a later scan failed, do not claim confirmed running.
    if (inventory?.error || view.failure) {
      return undefined;
    }
    return "tmux";
  }

  // No successful inventory scan is newer than the connection snapshot (including
  // when the first scan failed with `scannedMs: null`): trust the current connection.
  if (linkRuntimes.includes("tmux")) return "tmux";
  return undefined;
}

/**
 * Whether a host has a persistent runtime that could hold sessions while
 * offline or rescanning (used only for the honest "state unknown" row).
 */
function knownPersistentRuntime(
  inventory: HostInventory | undefined,
  hasPersistentPane: boolean,
  lastConfirmed: LastConfirmedRuntime | undefined,
): PersistentRuntime | undefined {
  const runtimes = inventory?.view?.runtimes ?? [];
  const hasKnownSessions = (inventory?.view?.sessions.length ?? 0) > 0;
  const herdr = runtimes.find(
    (r) =>
      r.kind === "herdr" && (r.state === "running" || (r.state !== "absent" && hasKnownSessions)),
  );
  if (herdr) return "herdr";
  const tmux = runtimes.find(
    (r) =>
      r.kind === "tmux" && (r.state === "running" || (r.state !== "absent" && hasKnownSessions)),
  );
  if (tmux) return "tmux";
  if (lastConfirmed) return lastConfirmed.runtime;
  if (hasPersistentPane) return "tmux";
  return undefined;
}

/** Whether a clean, settled connected scan affirmatively ruled out any running persistent server. */
function confirmedNoRunningServer(
  link: LinkView | undefined,
  inventory: HostInventory | undefined,
): boolean {
  if (link?.kind !== "connected") return false;
  if ((link.runtimes ?? []).includes("herdr")) return false;
  if (inventory?.scanning) return false;
  const view = inventory?.view;
  if (!view || view.sessions.length > 0) return false;
  // Even if a later scan failed (attaching `view.failure`), a prior good scan
  // at or after `link.observedMs` that confirmed no server is still newer than
  // the initial connection snapshot.
  if (!inventoryIsNewerOrEqual(link, view)) return false;
  return !view.runtimes.some(
    (r) => (r.kind === "tmux" || r.kind === "herdr") && r.state === "running",
  );
}

/** Computes the Quit impact lists from current workspace, hosts, forwards, and transfers. */
export function computeQuitImpact(input: QuitImpactInput): QuitImpact {
  const hostById = new Map(input.hosts.map((h) => [h.id, h]));
  let localTabs = 0;
  const plainSshCounts = new Map<string, { hostName: string; count: number }>();
  const hostsWithPersistentPanes = new Set<string>();

  for (const tab of input.tabs) {
    if (tab.host === null && (tab.kind === "terminal" || tab.kind === "agent")) {
      localTabs += 1;
    }
    for (const paneId of paneIds(tab.root)) {
      const spec = input.specOf(paneId);
      if (!spec) continue;
      if (spec.kind === "host") {
        const saved = hostById.get(spec.hostId);
        const hostName = saved?.label ?? spec.label;
        const prev = plainSshCounts.get(spec.hostId);
        if (prev) {
          prev.count += 1;
        } else {
          plainSshCounts.set(spec.hostId, { hostName, count: 1 });
        }
      } else if (spec.kind === "ssh") {
        const host = spec.target.destination.host;
        const savedId = tab.host ?? `adhoc:${host}`;
        const hostName = (tab.host ? hostById.get(tab.host)?.label : undefined) ?? host;
        const prev = plainSshCounts.get(savedId);
        if (prev) {
          prev.count += 1;
        } else {
          plainSshCounts.set(savedId, { hostName, count: 1 });
        }
      } else if (spec.kind === "runtime" || spec.kind === "runtime-new") {
        hostsWithPersistentPanes.add(spec.hostId);
      }
    }
  }

  const plainSshByHost: PlainSshHostImpact[] = Array.from(plainSshCounts, ([hostId, entry]) => ({
    hostId,
    hostName: entry.hostName,
    count: entry.count,
  }));

  const keeping: KeepingHostImpact[] = [];
  const unknown: UnknownHostImpact[] = [];
  const formatTime = input.formatTime ?? formatLastSeenTime;

  for (const host of input.hosts) {
    if (host.protocol !== "ssh") continue;
    const inv = input.inventory.get(host.id);
    const link = input.links.get(host.id);
    const hasPersistentPane = hostsWithPersistentPanes.has(host.id);
    const lastConfirmed = input.lastConfirmed?.get(host.id);

    const confirmed = confirmedRunningRuntime(link, inv);
    if (confirmed) {
      keeping.push({ hostId: host.id, hostName: host.label, runtime: confirmed });
      continue;
    }

    // If a clean settled connected scan confirmed no tmux/Herdr server is running,
    // never claim a restored placeholder pane keeps a session alive.
    if (confirmedNoRunningServer(link, inv)) {
      continue;
    }

    const runtime = knownPersistentRuntime(inv, hasPersistentPane, lastConfirmed);
    if (!runtime) continue;

    const sinceMs = link?.kind === "unreachable" ? link.sinceMs : null;
    const lastSeenMs = sinceMs ?? inv?.view?.scannedMs ?? lastConfirmed?.observedMs ?? null;
    unknown.push({
      hostId: host.id,
      hostName: host.label,
      runtime,
      text: formatOfflineHostText(lastSeenMs, formatTime),
    });
  }

  const transfersState: QuitTransfersState =
    "kind" in input.transfers ? input.transfers : { kind: "ready", transfers: input.transfers };

  const activeTransfers =
    transfersState.kind === "ready" ? activeTransferCount(transfersState.transfers) : 0;
  const transfersStatus =
    transfersState.kind === "error"
      ? { kind: "error" as const, message: transfersState.message }
      : transfersState.kind === "loading"
        ? { kind: "loading" as const }
        : { kind: "ready" as const };

  return {
    localTabs,
    activeForwards: Math.max(0, input.activeForwards),
    activeTransfers,
    transfersStatus,
    plainSshByHost,
    keeping,
    unknown,
  };
}
