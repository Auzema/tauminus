// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { QuitTransfersState } from "@/features/lifecycle/quit-impact.ts";
import type { LiveSessionView, SessionSpec, TransferView } from "@/ipc/index.ts";

import {
  type HostImpactInput,
  type ImpactPane,
  type ImpactTab,
  computeHostImpact,
} from "./host-impact.ts";

const plain = (hostId: string, label = "db"): SessionSpec => ({
  kind: "host",
  hostId,
  label,
  target: {
    destination: { user: "ops", host: "db.lan", port: 22 },
    route: { kind: "direct" },
  },
});

const pane = (spec: SessionSpec | undefined, over: Partial<ImpactPane> = {}): ImpactPane => ({
  spec,
  live: true,
  ...over,
});
const tab = (name: string, ...panes: ImpactPane[]): ImpactTab => ({
  id: name,
  name,
  panes,
});

/** The status a state's name stands for. */
function statusOf(kind: string): TransferView["status"] {
  switch (kind) {
    case "queued":
    case "paused":
    case "completed":
    case "cancelled":
      return { kind };
    case "failed":
      return { kind, reason: "" };
    default:
      return { kind: "transferring" };
  }
}

const hostOf = (spec: SessionSpec | undefined) =>
  spec && "hostId" in spec && typeof spec.hostId === "string" ? spec.hostId : undefined;

const transfer = (name: string, hosts: string[], kind = "transferring"): TransferView => ({
  id: 1,
  session: 1,
  direction: "download",
  name,
  source: `/srv/${name}`,
  destination: `/home/me/${name}`,
  hosts,
  done: null,
  total: null,
  resumedFrom: null,
  status: statusOf(kind),
  note: null,
  stopping: false,
  resume: null,
  speed: null,
  secondsLeft: null,
  leftover: null,
  publicationPending: false,
  cleaning: false,
  revision: 0,
});

const ready = (...transfers: TransferView[]): QuitTransfersState => ({
  kind: "ready",
  transfers,
});

function impact(over: Partial<HostImpactInput> = {}) {
  return computeHostImpact({
    host: "db",
    tabs: [],
    hostOf,
    tunnels: [],
    transfers: ready(),
    keptSessions: { kind: "ready", sessions: [] },
    shown: new Set(),
    ...over,
  });
}

const live = (id: string, over: Partial<LiveSessionView> = {}): LiveSessionView => ({
  id,
  kind: "ssh",
  hostId: "db",
  outlives: true,
  runsAgent: false,
  agent: null,
  end: null,
  seen: false,
  ...over,
});

describe("computeHostImpact", () => {
  it("counts the terminals the host keeps without a tab, and no other session", () => {
    const agent = {
      key: { hostId: "db", instance: "i", runtimeId: "r" },
      cli: "claude-code",
      project: null,
      conversation: null,
    };
    const result = impact({
      tabs: [tab("deploy", pane(plain("db"), { kept: true }))],
      shown: new Set(["shown"]),
      keptSessions: {
        kind: "ready",
        sessions: [
          live("shown"),
          live("hidden"),
          live("agent", { runsAgent: true, agent }),
          live("web", { hostId: "web" }),
          live("plain", { outlives: false }),
          live("ended", { end: { exitCode: 0, lost: false } }),
        ],
      },
    });
    expect(result.sessions).toEqual(["db", "Kept terminal", "Claude Code"]);
    expect(result.kept).toBe(3);
  });

  it("is open for a kept terminal without a tab alone", () => {
    const result = impact({ keptSessions: { kind: "ready", sessions: [live("hidden")] } });
    expect(result).toMatchObject({ tabs: [], kept: 1, open: true });
  });

  it("says when the kept terminals are not read yet or could not be read", () => {
    expect(impact({ keptSessions: { kind: "loading" } })).toMatchObject({
      keptStatus: "loading",
      keptError: undefined,
    });
    expect(impact({ keptSessions: { kind: "error", message: "no answer" } })).toMatchObject({
      keptStatus: "error",
      keptError: "no answer",
    });
  });

  it("is empty for a host with nothing open", () => {
    const result = impact();
    expect(result).toMatchObject({
      tabs: [],
      sessions: [],
      tunnels: [],
      transfers: [],
      open: false,
    });
  });

  it("counts the live sessions that are kept on the host", () => {
    const panes = [
      pane(plain("db"), { kept: true }),
      pane(plain("db")),
      pane(plain("db"), { kept: true, live: false }),
      pane(plain("web"), { kept: true }),
    ];
    expect(impact({ tabs: [tab("deploy", ...panes)] })).toMatchObject({
      sessions: ["db", "db"],
      kept: 1,
    });
  });

  it("lists each tab by name, and each live session of the host by its label", () => {
    const result = impact({
      tabs: [
        tab("deploy", pane(plain("db", "db"))),
        tab("logs", pane(plain("db", "ops")), pane({ kind: "telnet", hostId: "db", label: "sw" })),
      ],
    });
    expect(result.tabs).toEqual(["deploy", "logs"]);
    expect(result.sessions).toEqual(["db", "ops", "sw"]);
    expect(result.open).toBe(true);
  });

  it("does not count a pane that is not live or belongs to another host", () => {
    const result = impact({
      tabs: [
        tab(
          "mixed",
          pane(plain("db"), { live: false }),
          pane(plain("web")),
          pane({ kind: "local", project: "home" }),
          pane(undefined),
        ),
      ],
    });
    expect(result.sessions).toEqual([]);
    // The tab still closes, so the host still has something open.
    expect(result.tabs).toEqual(["mixed"]);
    expect(result.open).toBe(true);
  });

  it("falls back to the tab name for a session without a label", () => {
    const result = impact({
      tabs: [tab("build", pane(plain("db", "")))],
    });
    expect(result.sessions).toEqual(["build"]);
  });

  it("lists the host's transfers that wait, run or are paused, and no other", () => {
    const result = impact({
      transfers: ready(
        transfer("queued.bin", ["db"], "queued"),
        transfer("running.bin", ["db"]),
        transfer("paused.bin", ["web", "db"], "paused"),
        transfer("done.bin", ["db"], "completed"),
        transfer("failed.bin", ["db"], "failed"),
        transfer("cancelled.bin", ["db"], "cancelled"),
        transfer("other.bin", ["web"]),
        transfer("local.bin", []),
      ),
    });
    expect(result.transfers).toEqual(["queued.bin", "running.bin", "paused.bin"]);
    expect(result.transfersStatus).toBe("ready");
    expect(result.open).toBe(true);
  });

  it("says when the transfers are not read yet or could not be read", () => {
    const loading = impact({ transfers: { kind: "loading" } });
    expect(loading.transfersStatus).toBe("loading");
    expect(loading.transfers).toEqual([]);
    expect(loading.transfersError).toBeUndefined();
    const failed = impact({ transfers: { kind: "error", message: "no session" } });
    expect(failed.transfersStatus).toBe("error");
    expect(failed.transfersError).toBe("no session");
  });

  it("is open for a tunnel alone", () => {
    const result = impact({ tunnels: ["localhost:5432 → db:5432 (from the server)"] });
    expect(result.tunnels).toHaveLength(1);
    expect(result.open).toBe(true);
  });
});
