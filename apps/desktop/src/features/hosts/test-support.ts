// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Host link statuses for tests, as the backend's status tracker sends them.

import type { ConnectionView, FreshnessView, LinkView } from "@/ipc/index.ts";

function status(
  connection: ConnectionView,
  freshness: FreshnessView,
  unconfirmed: string | null = null,
): LinkView {
  return { kind: "status", connection, freshness, unconfirmed };
}

/** Connected, with the host's sign-in checked at `atMs`. */
export function connectedLink(atMs: number | null = 0): LinkView {
  return status({ kind: "connected" }, { kind: "live", atMs });
}

/** Connected, but the saved sign-in could not be confirmed. */
export function unconfirmedLink(reason: string, atMs?: number): LinkView {
  return status(
    { kind: "connected" },
    atMs === undefined ? { kind: "neverRead" } : { kind: "cached", atMs },
    reason,
  );
}

/** Connecting for the first time. */
export function connectingLink(): LinkView {
  return status({ kind: "connecting", syncing: false }, { kind: "neverRead" });
}

/** Lost, and trying again at `retryAtMs` when it is known. */
export function reconnectingLink(
  attempt: number,
  retryAtMs: number | null,
  freshness: FreshnessView = { kind: "neverRead" },
): LinkView {
  return status(
    {
      kind: "reconnecting",
      attempt,
      retryAtMs,
      reason: "The SSH link stopped answering",
      class: "timeout",
    },
    freshness,
  );
}

/** Unreachable since `sinceMs`. */
export function unreachableLink(
  sinceMs: number,
  reason: string,
  freshness: FreshnessView = { kind: "neverRead" },
): LinkView {
  return status({ kind: "unreachable", sinceMs, reason, class: "networkOrDns" }, freshness);
}
