// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * How a saved host's status reads in the view (spec 2.4, 4.3, 4.6).
 *
 * Connection and freshness are separate axes: each comes from its own field
 * of the stream and changes without the other.
 */

import type {
  ConnectionView,
  ErrorClassView,
  ErrorCode,
  FreshnessView,
  LinkView,
} from "@/ipc/index.ts";

export type HostStatusView = Extract<LinkView, { kind: "status" }>;

/** The connection axis of a stream value; `undefined` before the first value and after removal. */
export function connectionOf(link: LinkView | undefined): ConnectionView | undefined {
  return link?.kind === "status" ? link.connection : undefined;
}

/** What the user can do about a failure. */
type FixAction =
  | "reconnect"
  | "editJumpHosts"
  | "reviewSignIn"
  | "reviewHostKey"
  | "reviewPermission"
  | "showRequirements";

interface ClassCopy {
  readonly message: string;
  readonly action: FixAction;
  readonly label: string;
}

/** Each of the seven classes has its own message and action (spec 4.3-R1). */
export const ERROR_CLASSES: Readonly<Record<ErrorClassView, ClassCopy>> = {
  networkOrDns: {
    message: "The host name did not resolve or the network did not reach the host.",
    action: "reconnect",
    label: "Reconnect",
  },
  timeout: {
    message: "The connection timed out.",
    action: "reconnect",
    label: "Reconnect",
  },
  proxyOrJump: {
    message: "The proxy or jump host did not pass the connection on.",
    action: "editJumpHosts",
    label: "Check jump hosts",
  },
  authentication: {
    message: "Sign-in failed or needs you.",
    action: "reviewSignIn",
    label: "Sign in",
  },
  hostKey: {
    message: "The host key does not match the one on record.",
    action: "reviewHostKey",
    label: "Review host key",
  },
  missingPermission: {
    message: "This device is not allowed to open the connection.",
    action: "reviewPermission",
    label: "Review access",
  },
  unsupportedPlatform: {
    message: "The host's platform is not supported.",
    action: "showRequirements",
    label: "Show requirements",
  },
};

type ConnectionName =
  | "Connecting"
  | "Connected"
  | "Reconnecting"
  | "Needs attention"
  | "Unreachable"
  | "Disabled";

const CONNECTION_NAMES: Readonly<Record<ConnectionView["kind"], ConnectionName>> = {
  connecting: "Connecting",
  connected: "Connected",
  reconnecting: "Reconnecting",
  needsAttention: "Needs attention",
  unreachable: "Unreachable",
  disabled: "Disabled",
};

export function connectionName(connection: ConnectionView): ConnectionName {
  return CONNECTION_NAMES[connection.kind];
}

const pad = (value: number) => String(value).padStart(2, "0");

/** `HH:MM` for a time today, `YYYY-MM-DD HH:MM` for an older one. */
export function observedAt(ms: number, nowMs: number): string {
  const date = new Date(ms);
  const now = new Date(nowMs);
  const clock = `${pad(date.getHours())}:${pad(date.getMinutes())}`;
  const sameDay =
    date.getFullYear() === now.getFullYear() &&
    date.getMonth() === now.getMonth() &&
    date.getDate() === now.getDate();
  return sameDay
    ? clock
    : `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${clock}`;
}

/** A time in the status text, read against the current day like Host tools. */
function shownTime(ms: number | null): string | undefined {
  return ms === null ? undefined : observedAt(ms, Date.now());
}

/** Attempt, next try and reason (spec 2.4-R1). */
export function connectionDetail(connection: ConnectionView): string {
  switch (connection.kind) {
    case "connecting":
      return connection.syncing ? "Connecting, reading host state" : "Connecting";
    case "connected":
      return "Connected";
    case "reconnecting": {
      const next = shownTime(connection.retryAtMs);
      return `Reconnecting, attempt ${connection.attempt}${next ? `, next try ${next}` : ""}: ${ERROR_CLASSES[connection.class].message}`;
    }
    case "needsAttention":
      return `Needs attention: ${ERROR_CLASSES[connection.class].message}`;
    case "unreachable": {
      const since = shownTime(connection.sinceMs);
      return `Unreachable${since ? ` since ${since}` : ""}: ${ERROR_CLASSES[connection.class].message}`;
    }
    default:
      return connectionName(connection);
  }
}

/** When the host was last confirmed; `nowMs` tells today's times from older ones. */
export function freshnessText(freshness: FreshnessView, nowMs = Date.now()): string {
  if (freshness.kind === "neverRead") return "Not read yet";
  const at = freshness.atMs === null ? undefined : observedAt(freshness.atMs, nowMs);
  if (freshness.kind === "live") return at === undefined ? "Live" : `Live, read at ${at}`;
  return at === undefined ? "Cached" : `Cached at ${at}`;
}

/** Why a connected host's saved sign-in is not confirmed; `undefined` when it is. */
export function unconfirmedText(status: HostStatusView): string | undefined {
  return status.unconfirmed === null ? undefined : `Could not be confirmed: ${status.unconfirmed}`;
}

/** The tooltip and Host tools text: one line per axis (spec 2.4-R1, 4.6-R12). */
export function statusLines(status: HostStatusView): string[] {
  const lines = [connectionDetail(status.connection)];
  const reason =
    "reason" in status.connection && status.connection.reason
      ? status.connection.reason
      : undefined;
  if (reason) lines.push(reason);
  const unconfirmed = unconfirmedText(status);
  if (unconfirmed) lines.push(`Sign-in: ${unconfirmed}`);
  lines.push(freshnessText(status.freshness));
  return lines;
}

/** A class-specific fix the row offers besides Reconnect. */
export interface RowFix {
  action: FixAction;
  label: string;
}

/** What the host row shows (spec 2.4-R1 to 2.4-R3). */
type RowStatus =
  | {
      kind: "dot";
      name: ConnectionName;
      tone: "live" | "pending";
      /** Why the saved sign-in is not confirmed. */
      unconfirmed?: string;
      fix?: RowFix;
    }
  | { kind: "reconnect"; name: "Unreachable"; fix?: RowFix }
  | { kind: "attention"; action: FixAction; label: string }
  | { kind: "disabled" };

/**
 * The fix of a failure's class when it is more than Reconnect: a refused
 * jump host keeps retrying, yet its settings are where it is fixed (4.3-R1).
 */
export function rowFix(connection: ConnectionView): RowFix | undefined {
  if (!("class" in connection)) return undefined;
  const copy = ERROR_CLASSES[connection.class];
  return copy.action === "reconnect" ? undefined : { action: copy.action, label: copy.label };
}

export function rowStatus(status: HostStatusView): RowStatus {
  const connection = status.connection;
  const fix = rowFix(connection);
  switch (connection.kind) {
    case "unreachable":
      return { kind: "reconnect", name: "Unreachable", ...(fix ? { fix } : {}) };
    case "needsAttention": {
      const copy = ERROR_CLASSES[connection.class];
      return { kind: "attention", action: copy.action, label: "Needs attention" };
    }
    case "disabled":
      return { kind: "disabled" };
    case "connected": {
      const unconfirmed = unconfirmedText(status);
      return {
        kind: "dot",
        name: "Connected",
        tone: "live",
        ...(unconfirmed === undefined ? {} : { unconfirmed }),
      };
    }
    default:
      return {
        kind: "dot",
        name: connectionName(connection),
        tone: "pending",
        ...(fix ? { fix } : {}),
      };
  }
}

/** The status bar's connection counts with the names for its tooltip. */
interface ConnectionIssues {
  offline: string[];
  reconnecting: string[];
}

export function isLostConnection(connection: ConnectionView): boolean {
  return (
    connection.kind === "unreachable" ||
    connection.kind === "needsAttention" ||
    connection.kind === "reconnecting"
  );
}

export function connectionIssues(
  hosts: Iterable<{ name: string; status: LinkView | undefined }>,
): ConnectionIssues {
  const issues: ConnectionIssues = { offline: [], reconnecting: [] };
  for (const { name, status } of hosts) {
    const connection = connectionOf(status);
    if (!connection || !isLostConnection(connection)) continue;
    if (connection.kind === "reconnecting") issues.reconnecting.push(name);
    else issues.offline.push(name);
  }
  return issues;
}

export function offlineText(count: number): string {
  return `${count} ${count === 1 ? "host" : "hosts"} offline`;
}

export function reconnectingText(count: number): string {
  return `${count} reconnecting`;
}

/** Why a saved host is not connected, from its link; `undefined` when connected. */
export function linkReason(connection: ConnectionView): string | undefined {
  switch (connection.kind) {
    case "connected":
      return undefined;
    case "connecting":
    case "reconnecting":
      return "disconnected, reconnecting";
    case "disabled":
      return "the host is disabled";
    default:
      return connectionDetail(connection);
  }
}

/**
 * The class of a pane's connect failure (spec 4.3); `undefined` for codes
 * that are not a connection failure, such as a cancelled prompt.
 */
export function errorClassOf(code: ErrorCode | undefined): ErrorClassView | undefined {
  switch (code) {
    case "connect_failed":
      return "networkOrDns";
    case "host_key_changed":
    case "host_key_revoked":
      return "hostKey";
    case "auth_failed":
    case "secret_unavailable":
    case "vault_locked":
    case "wrong_password":
      return "authentication";
    case "not_allowed":
      return "missingPermission";
    // Only a platform the host cannot run on; an action this host cannot
    // take is not one.
    case "unsupported_platform":
      return "unsupportedPlatform";
    default:
      return undefined;
  }
}
