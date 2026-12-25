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

it("counts no tab whose session may still run, since quitting stops nothing there", () => {
  const input = {
    tabs: [agentTab("a", null), agentTab("remote", "gpu")],
    specOf: (paneId: string) => agent(paneId.startsWith("remote") ? "gpu" : null),
    hosts: [host],
    activeForwards: 0,
    transfers: [],
  };
  const unknown = computeQuitImpact({
    ...input,
    unknownOf: () => true,
    retained: [{ tab: agentTab("b", null), terminal: { spec: agent(null), mayStillRun: true } }],
  });
  expect([unknown.localTabs, unknown.kept, unknown.plainSshByHost]).toEqual([0, [], []]);
  const split: Tab = {
    ...agentTab("a", null),
    root: {
      kind: "split",
      id: "s",
      direction: "row",
      children: [
        { kind: "pane", id: "a-pane" },
        { kind: "pane", id: "b-pane" },
      ],
      sizes: [0.5, 0.5],
    },
  };
  const beside = { ...input, tabs: [split], unknownOf: (paneId: string) => paneId === "a-pane" };
  expect(computeQuitImpact(beside).localTabs).toBe(1);
});

it("counts a terminal on a host once, though its tab stands among the local ones", () => {
  const tab: Tab = { ...agentTab("remote", null), kind: "terminal" };
  const ofSpec = (spec: SessionSpec) => {
    const input = { tabs: [tab], specOf: () => spec, hosts: [host] };
    const result = computeQuitImpact({ ...input, activeForwards: 0, transfers: [] });
    return [result.localTabs, result.plainSshByHost.length];
  };
  expect(ofSpec({ kind: "host", hostId: "gpu", label: "gpu", target: null })).toEqual([0, 1]);
  // These have no line of their own, so the tab still has to say it.
  expect(ofSpec({ kind: "telnet", hostId: "gpu", label: "gpu" })).toEqual([1, 0]);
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

describe("terminals a host keeps", () => {
  it.each([null, "gpu"])(
    "are kept and not counted among the SSH sessions that end (tab of %s)",
    (tabHost) => {
      const there = { paneId: "remote1-pane", title: "db", fullAccess: false };
      const result = computeQuitImpact({
        tabs: [agentTab("remote1", tabHost), agentTab("remote2", "gpu")],
        specOf: () => agent("gpu"),
        keptOf: (paneId) => (paneId === there.paneId ? there : undefined),
        retained: [
          { tab: agentTab("remote3", "gpu"), terminal: { spec: agent("gpu"), outlivesApp: true } },
        ],
        hosts: [host],
        activeForwards: 0,
        transfers: [],
      });
      expect(result.kept).toEqual([
        there,
        { paneId: "remote3-pane", title: "Terminal", fullAccess: false },
      ]);
      expect(result.plainSshByHost).toEqual([{ hostId: "gpu", hostName: "gpu", count: 1 }]);
      expect(result.localTabs).toBe(0);
    },
  );
});

it("says that a kept agent of a workspace that is not shown has full access", () => {
  const asked = { paneId: "p7", title: "Codex", fullAccess: true };
  const terminal = { spec: agent(null), outlivesApp: true };
  const result = computeQuitImpact({
    tabs: [],
    specOf: () => undefined,
    keptOf: (paneId, _tab, detached) =>
      paneId === "p7" && detached === terminal ? asked : undefined,
    retained: [{ paneId: "p7", tab: agentTab("local1", null), terminal }],
    hosts: [],
    activeForwards: 0,
    transfers: [],
  });
  expect(result.kept).toEqual([asked]);
});

const doc = (projectId: string, dirty: boolean, saving = false) => ({
  projectId,
  projectName: `Project ${projectId}`,
  host: projectId === "remote" ? "gpu" : "This computer",
  path: `src/${projectId}.ts`,
  dirty,
  saving,
});
const impactOf = (documents?: Iterable<ReturnType<typeof doc>>) =>
  computeQuitImpact({
    tabs: [],
    specOf: () => undefined,
    hosts: [],
    activeForwards: 0,
    transfers: [],
    ...(documents ? { documents } : {}),
  });

describe("open files with unsaved text (ADR 0041)", () => {
  it("lists every dirty document, in any project, and only those", () => {
    // One saving: its text is not confirmed saved yet, so it still counts.
    const docs = [doc("a", true), doc("clean", false), doc("remote", true, true)];
    expect(impactOf(docs).unsavedFiles).toEqual([
      { projectId: "a", projectName: "Project a", host: "This computer", path: "src/a.ts" },
      { projectId: "remote", projectName: "Project remote", host: "gpu", path: "src/remote.ts" },
    ]);
  });

  it("lists a document undone to its saved text while a save still writes", () => {
    expect(impactOf([doc("a", false, true), doc("clean", false)]).unsavedFiles).toEqual([
      { projectId: "a", projectName: "Project a", host: "This computer", path: "src/a.ts" },
    ]);
  });

  it("lists none without an editor or with all text saved", () => {
    expect(impactOf().unsavedFiles).toEqual([]);
    expect(impactOf([doc("a", false)]).unsavedFiles).toEqual([]);
  });
});
