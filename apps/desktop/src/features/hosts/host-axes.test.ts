// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { LinkView } from "@/ipc/index.ts";

import { type HostSessions, connectionState, hostAxes } from "./host-axes.ts";
import { observedAt } from "./host-status.ts";
import {
  connectedLink,
  connectingLink,
  reconnectingLink,
  unconfirmedLink,
  unreachableLink,
} from "./test-support.ts";

const at = (hours: number, minutes: number) => new Date(2026, 11, 6, hours, minutes).getTime();
const nowMs = at(15, 0);

describe("hostAxes", () => {
  it("reads This computer as local and live", () => {
    expect(hostAxes({ protocol: null, link: undefined, nowMs })).toEqual({
      connection: "Local",
      freshness: "Live",
    });
  });

  it("keeps the read time after a disconnect, as Cached", () => {
    expect(hostAxes({ protocol: "ssh", link: connectedLink(at(14, 32)), nowMs })).toEqual({
      connection: "Connected",
      freshness: "Live, read at 14:32",
    });
    const cached = { kind: "cached", atMs: at(14, 32) } as const;
    const link = unreachableLink(at(14, 40), "Connection refused", cached);
    expect(hostAxes({ protocol: "ssh", link, nowMs })).toEqual({
      connection: "Unreachable since 14:40: Connection refused",
      freshness: "Cached at 14:32",
    });
  });

  it("changes connection alone while reconnecting with the same cached read", () => {
    const cached = { kind: "cached", atMs: at(14, 32) } as const;
    const axes = (attempt: number, retryAtMs: number | null) =>
      hostAxes({ protocol: "ssh", link: reconnectingLink(attempt, retryAtMs, cached), nowMs });
    const first = axes(1, null);
    const second = axes(2, at(14, 45));
    expect(first.connection).toBe("Reconnecting, attempt 1: The SSH link stopped answering");
    expect(second.connection).toBe(
      "Reconnecting, attempt 2, next try 14:45: The SSH link stopped answering",
    );
    expect(second.freshness).toBe(first.freshness);
  });

  it("keeps Connected when the sign-in cannot be confirmed and reports it on its own line", () => {
    const link = unconfirmedLink("the check timed out", at(9, 5));
    expect(hostAxes({ protocol: "ssh", link, nowMs })).toEqual({
      connection: "Connected",
      freshness: "Cached at 09:05",
      signIn: "Could not be confirmed: the check timed out",
    });
  });

  it("says nothing was read for a host never connected", () => {
    expect(hostAxes({ protocol: "ssh", link: connectingLink(), nowMs })).toEqual({
      connection: "Connecting",
      freshness: "Not read yet",
    });
    expect(hostAxes({ protocol: "ssh", link: undefined, nowMs }).freshness).toBe("Not read yet");
  });

  it("states that Telnet and Mosh hosts have no host link", () => {
    for (const protocol of ["telnet", "mosh"]) {
      expect(hostAxes({ protocol, link: undefined, nowMs })).toEqual({
        connection: "No open session. Connects when a terminal opens",
        freshness: "Not read yet",
      });
    }
  });

  it("reads a Telnet or Mosh host's connection from its open panes", () => {
    const axes = (protocol: string, live: number, opening: number, lost: boolean, failed = false) =>
      hostAxes({
        protocol,
        link: undefined,
        sessions: { live, opening, lost, failed, retryable: 0 },
        nowMs,
      });
    expect(axes("telnet", 1, 0, false)).toEqual({
      connection: "Connected with 1 session",
      freshness: "Live, from open terminals",
    });
    // A live pane outweighs one that lost its connection.
    expect(axes("telnet", 2, 0, true).connection).toBe("Connected with 2 sessions");
    expect(axes("telnet", 0, 1, false).connection).toBe("Connecting");
    expect(axes("telnet", 0, 0, true)).toEqual({
      connection: "Disconnected: the connection was lost",
      freshness: "Live, from open terminals",
    });
    expect(axes("telnet", 0, 0, false).connection).toBe(
      "No open session. Connects when a terminal opens",
    );
    expect(axes("telnet", 0, 0, false, true).connection).toBe(
      "Not connected: the last attempt failed",
    );
    expect(axes("mosh", 1, 0, false).connection).toBe(
      "Mosh client running with 1 session. Remote health unknown",
    );
    expect(axes("mosh", 0, 0, true).connection).toBe("Disconnected: the connection was lost");
    // SSH reads its link, never its panes.
    expect(
      hostAxes({
        protocol: "ssh",
        link: connectingLink(),
        sessions: { live: 1, opening: 0, lost: false, failed: false, retryable: 0 },
        nowMs,
      }).connection,
    ).toBe("Connecting");
  });

  it("dates a time from another day", () => {
    expect(observedAt(new Date(2026, 11, 5, 23, 59).getTime(), nowMs)).toBe("2026-12-05 23:59");
  });
});

const ssh = (link: LinkView | undefined) =>
  connectionState(hostAxes({ protocol: "ssh", link, nowMs }).connection);
const NO_SESSIONS: HostSessions = { live: 0, opening: 0, lost: false, failed: false, retryable: 0 };
const session = (sessions: Partial<HostSessions>, protocol = "telnet") =>
  connectionState(
    hostAxes({ protocol, link: undefined, sessions: { ...NO_SESSIONS, ...sessions }, nowMs })
      .connection,
  );

describe("connectionState", () => {
  it("names every SSH link state, so a host that is down never reads as idle", () => {
    expect(ssh(connectedLink())).toEqual({ word: "connected", tone: "on" });
    expect(ssh(connectingLink())).toEqual({ word: "connecting", tone: "busy" });
    expect(ssh(reconnectingLink(2, at(15, 5)))).toEqual({ word: "reconnecting", tone: "busy" });
    expect(ssh(unreachableLink(at(14, 0), "refused"))).toEqual({
      word: "unreachable",
      tone: "bad",
    });
    expect(ssh(undefined)).toEqual({ word: "status unknown", tone: "off" });
    const removed: LinkView = { kind: "removed" };
    expect(ssh(removed)).toEqual({ word: "removed", tone: "bad" });
  });

  it("names every terminal-only state and This computer", () => {
    expect(session({ live: 1 })).toEqual({ word: "connected", tone: "on" });
    expect(session({ live: 1 }, "mosh")).toEqual({ word: "running", tone: "on" });
    expect(session({ opening: 1 })).toEqual({ word: "connecting", tone: "busy" });
    expect(session({ lost: true })).toEqual({ word: "disconnected", tone: "bad" });
    expect(session({ failed: true })).toEqual({ word: "not connected", tone: "bad" });
    expect(session({})).toEqual({ word: "idle", tone: "off" });
    expect(
      connectionState(hostAxes({ protocol: null, link: undefined, nowMs }).connection),
    ).toEqual({ word: "local", tone: "on" });
    expect(connectionState("Saved host unavailable")).toEqual({ word: "unavailable", tone: "bad" });
    expect(connectionState("Disabled")).toEqual({ word: "disabled", tone: "off" });
    expect(connectionState("Needs attention: sign in")).toEqual({
      word: "needs attention",
      tone: "bad",
    });
  });
});
