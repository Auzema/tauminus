// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * The Hosts page status of one host on two separate axes (spec 2.4-R1).
 *
 * Connection reads the link's connection axis alone; Telnet and Mosh hosts
 * keep no link, so theirs reads the panes open on them. Freshness says
 * whether the host is confirmed now or when it last was. A connected host
 * whose saved sign-in could not be confirmed is reported on its own line.
 */

import type { LinkView } from "@/ipc/index.ts";

import { freshnessText, observedAt, unconfirmedText } from "./host-status.ts";

interface HostAxes {
  readonly connection: string;
  readonly freshness: string;
  /** Why the saved sign-in of a connected host is not confirmed. */
  readonly signIn?: string;
}

interface HostAxesInput {
  /** `null` for This computer. */
  readonly protocol: string | null;
  readonly link: LinkView | undefined;
  /** What the host's open panes observe; read for Telnet and Mosh, which keep no link. */
  readonly sessions?: HostSessions | undefined;
  /** The current time, to tell today's times from older ones. */
  readonly nowMs: number;
}

export function sshConnectionText(link: LinkView | undefined, nowMs: number): string {
  if (link?.kind === "removed") return "Saved host removed";
  if (link === undefined) return "Status unknown";
  const { connection } = link;
  switch (connection.kind) {
    case "connecting":
      return connection.syncing ? "Connecting, reading host state" : "Connecting";
    case "connected":
      // SSH is up even when the sign-in could not be confirmed.
      return "Connected";
    case "reconnecting":
      return `Reconnecting, attempt ${connection.attempt}${
        connection.retryAtMs === null ? "" : `, next try ${observedAt(connection.retryAtMs, nowMs)}`
      }: ${connection.reason}`;
    case "needsAttention":
      return `Needs attention: ${connection.reason}`;
    case "unreachable":
      return `Unreachable${
        connection.sinceMs === null ? "" : ` since ${observedAt(connection.sinceMs, nowMs)}`
      }: ${connection.reason}`;
    default:
      return "Disabled";
  }
}

/** What the open panes of one saved host observe of its connection. */
export interface HostSessions {
  /** Panes whose session runs. */
  readonly live: number;
  /** Panes whose session is opening. */
  readonly opening: number;
  /** Whether a pane shows a session that lost its connection. */
  readonly lost: boolean;
  /** Whether a pane shows an attempt that failed to connect. */
  readonly failed: boolean;
  /** Panes in the failed state, which the pane's own retry opens again. */
  readonly retryable: number;
}

const sessionCount = (n: number) => `${n} session${n === 1 ? "" : "s"}`;

/**
 * Connection for a host reached only by its terminals, Telnet or Mosh, from
 * the panes open on it. A running Mosh client keeps its session through a
 * network loss, so its pane says nothing of the remote end.
 */
function sessionConnection(protocol: string, sessions: HostSessions | undefined): string {
  const { live = 0, opening = 0, lost = false, failed = false } = sessions ?? {};
  if (live > 0) {
    return protocol === "mosh"
      ? `Mosh client running with ${sessionCount(live)}. Remote health unknown`
      : `Connected with ${sessionCount(live)}`;
  }
  if (opening > 0) return "Connecting";
  if (lost) return "Disconnected: the connection was lost";
  if (failed) return "Not connected: the last attempt failed";
  return "No open session. Connects when a terminal opens";
}

export function hostAxes({ protocol, link, sessions, nowMs }: HostAxesInput): HostAxes {
  if (protocol === null) return { connection: "Local", freshness: "Live" };
  if (protocol !== "ssh") {
    const seen =
      !!sessions && (sessions.live > 0 || sessions.opening > 0 || sessions.lost || sessions.failed);
    return {
      connection: sessionConnection(protocol, sessions),
      freshness: seen ? "Live, from open terminals" : "Not read yet",
    };
  }
  const connection = sshConnectionText(link, nowMs);
  if (link?.kind !== "status") return { connection, freshness: "Not read yet" };
  const signIn = unconfirmedText(link);
  return {
    connection,
    freshness: freshnessText(link.freshness, nowMs),
    ...(signIn === undefined ? {} : { signIn }),
  };
}

/**
 * The short word and dot colour of a connection sentence, for the top bar.
 * Every sentence hostAxes writes has its own row; the table test keeps them
 * in step.
 */
const STATES: readonly (readonly [prefix: string, word: string, tone: string])[] = [
  ["Connected", "connected", "on"],
  ["Mosh client running", "running", "on"],
  ["Local", "local", "on"],
  ["Connecting", "connecting", "busy"],
  ["Reconnecting", "reconnecting", "busy"],
  ["Needs attention", "needs attention", "bad"],
  ["Unreachable", "unreachable", "bad"],
  ["Disconnected", "disconnected", "bad"],
  ["Not connected", "not connected", "bad"],
  ["Saved host removed", "removed", "bad"],
  ["Saved host unavailable", "unavailable", "bad"],
  ["Disabled", "disabled", "off"],
  ["Status unknown", "status unknown", "off"],
  ["No open session", "idle", "off"],
];

export function connectionState(connection: string): { word: string; tone: string } {
  const row = STATES.find(([prefix]) => connection.startsWith(prefix));
  return row ? { word: row[1], tone: row[2] } : { word: "status unknown", tone: "off" };
}
