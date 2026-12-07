// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { QuitTransfersState } from "@/features/lifecycle/quit-impact.ts";
import type { SessionSpec, TransferView } from "@/ipc/index.ts";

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
const tmux = (hostId: string, id = "$0", label = "work"): SessionSpec => ({
  kind: "runtime",
  hostId,
  label,
  key: { instance: "tmux:1:1", runtimeId: id },
  witness: 1,
});
const herdr = (hostId: string): SessionSpec => ({
  kind: "runtime",
  hostId,
  label: "agents",
  key: { instance: "herdr:core", runtimeId: "t1" },
  witness: 1,
});

const pane = (spec: SessionSpec | undefined, over: Partial<ImpactPane> = {}): ImpactPane => ({
  spec,
  live: true,
  detached: false,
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
    ...over,
  });
}

describe("computeHostImpact", () => {
  it("is empty for a host with nothing open", () => {
    const result = impact();
    expect(result).toMatchObject({
      tabs: [],
      sessions: [],
      tunnels: [],
      transfers: [],
      kept: [],
      ending: 0,
      open: false,
    });
  });

  it("lists each tab by name, and each live session of the host by its label", () => {
    const result = impact({
      tabs: [
        tab("deploy", pane(plain("db", "db"))),
        tab("logs", pane(tmux("db", "$1", "ops")), pane(tmux("db", "$1", "ops"))),
        tab("more", pane(tmux("db", "$2", "ops"))),
      ],
    });
    expect(result.tabs).toEqual(["deploy", "logs", "more"]);
    // Two windows of one session are one session; another session is another.
    expect(result.sessions).toEqual(["db", "$1", "$2"]);
    expect(result.open).toBe(true);
  });

  it("names each attached Herdr session even when the host label is shared", () => {
    const spec = herdr("db");
    if (spec.kind !== "runtime") throw new Error("expected a runtime");
    const result = impact({
      tabs: [
        tab(
          "shared",
          ...["build", "deploy"].map((session) =>
            pane({ ...spec, session, key: { ...spec.key, runtimeId: session + "-id" } }),
          ),
        ),
      ],
    });
    expect(result.sessions).toEqual(["build", "deploy"]);
  });

  it("keeps a detach's runtimes apart from the sessions that end with their tab", () => {
    const result = impact({
      tabs: [
        tab("a", pane(tmux("db"))),
        tab("b", pane(herdr("db"))),
        tab("c", pane(tmux("db", "$2"))),
        tab("d", pane(plain("db")), pane({ kind: "telnet", hostId: "db", label: "db" })),
      ],
    });
    expect(result.kept).toEqual(["tmux", "Herdr"]);
    expect(result.ending).toBe(2);
  });

  it("does not count a pane that is not live, is detached, or belongs to another host", () => {
    const result = impact({
      tabs: [
        tab(
          "mixed",
          pane(plain("db"), { live: false }),
          pane(tmux("db"), { detached: true }),
          pane(plain("web")),
          pane({ kind: "local", project: "home" }),
          pane(undefined),
        ),
      ],
    });
    expect(result.sessions).toEqual([]);
    expect(result.kept).toEqual([]);
    expect(result.ending).toBe(0);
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
