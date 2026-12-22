// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { Tab } from "@/features/workspace/workspace.ts";
import type { HostView, SessionSpec } from "@/ipc/index.ts";

import { computeQuitImpact } from "./quit-impact.ts";

const host: HostView = {
  id: "gpu",
  label: "gpu",
  address: "gpu.example",
  notes: "",
  favourite: false,
  group: null,
  tags: [],
  settings: {},
  target: null,
  sshPort: 22,
  problem: null,
  forwardsAgent: false,
  forwards: [],
  startup: [],
  protocol: "ssh",
};

const agentTab = (id: string, hostId: string | null): Tab => ({
  id,
  host: hostId,
  project: "home",
  kind: "agent",
  root: { kind: "pane", id: `${id}-pane` },
  focused: `${id}-pane`,
});
const agent = (hostId: string | null): SessionSpec => ({
  kind: "plain-agent",
  label: "Codex",
  hostId,
  hostLabel: hostId ?? "This computer",
});

const quit = (tabs: Tab[], retained: { tab: Tab; terminal: { spec: SessionSpec } }[] = []) =>
  computeQuitImpact({
    tabs,
    specOf: (paneId) => agent(paneId.startsWith("remote") ? "gpu" : null),
    retained,
    hosts: [host],
    activeForwards: 0,
    transfers: [],
  });

describe("plain agents", () => {
  it("lists a saved-host agent as a plain SSH session on its host", () => {
    const result = quit([agentTab("remote1", "gpu"), agentTab("remote2", "gpu")]);
    expect(result.plainSshByHost).toEqual([{ hostId: "gpu", hostName: "gpu", count: 2 }]);
    expect(result.localTabs).toBe(0);
  });

  it("counts a local agent kept from another workspace as a local tab", () => {
    const result = quit(
      [],
      [
        { tab: agentTab("local1", null), terminal: { spec: agent(null) } },
        { tab: agentTab("remote1", "gpu"), terminal: { spec: agent("gpu") } },
      ],
    );
    expect(result.localTabs).toBe(1);
    expect(result.plainSshByHost).toEqual([{ hostId: "gpu", hostName: "gpu", count: 1 }]);
  });
});
