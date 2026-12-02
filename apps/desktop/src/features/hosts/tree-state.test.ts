// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { fakeLayout } from "@/ipc/fake-layout.ts";
import { MAX_FLIPPED } from "@/ipc/index.ts";

import { TreeState, hostKey, projectKey } from "./tree-state.ts";

describe("TreeState", () => {
  it("starts with hosts open and tab lists closed", () => {
    const tree = new TreeState();
    expect(tree.isOpen(hostKey(null))).toBe(true);
    expect(tree.isOpen(hostKey("web"))).toBe(true);
    expect(tree.isOpen(projectKey("api"))).toBe(false);
  });

  it("toggles one branch and leaves the others", () => {
    const tree = new TreeState();
    tree.toggle(hostKey("web"));
    tree.toggle(projectKey("api"));
    expect(tree.isOpen(hostKey("web"))).toBe(false);
    expect(tree.isOpen(hostKey("db"))).toBe(true);
    expect(tree.isOpen(projectKey("api"))).toBe(true);
    expect(tree.isOpen(projectKey("ui"))).toBe(false);
  });

  it("gives a new snapshot on a change and the same one otherwise", () => {
    const tree = new TreeState();
    const before = tree.getSnapshot();
    tree.setOpen(hostKey("web"), true);
    expect(tree.getSnapshot()).toBe(before);
    tree.setOpen(hostKey("web"), false);
    expect(tree.getSnapshot()).not.toBe(before);
    expect(tree.getSnapshot().isOpen(hostKey("web"))).toBe(false);
  });

  it("collapses and expands everything by its defaults, keeping no node", async () => {
    const layout = fakeLayout();
    const tree = new TreeState(layout);
    tree.toggle(projectKey("api"));
    tree.toggle(hostKey("db"));
    tree.collapseAll();
    await tree.settled();
    expect(await layout.openBranches()).toEqual({
      hostsOpen: false,
      projectsOpen: false,
      flipped: [],
    });
    expect(tree.isOpen(hostKey("web"))).toBe(false);
    expect(tree.isOpen(projectKey("api"))).toBe(false);
    tree.expandAll();
    await tree.settled();
    expect(await layout.openBranches()).toEqual({
      hostsOpen: true,
      projectsOpen: true,
      flipped: [],
    });
    expect(tree.isOpen(projectKey("anything"))).toBe(true);
  });

  it("reveals exactly the host and the project of a tab", () => {
    const tree = new TreeState();
    tree.collapseAll();
    const heard: string[] = [];
    tree.onReveal((tab) => heard.push(tab));
    tree.reveal("web", "api", "t2");
    expect(tree.isOpen(hostKey("web"))).toBe(true);
    expect(tree.isOpen(projectKey("api"))).toBe(true);
    expect(tree.isOpen(hostKey(null))).toBe(false);
    expect(tree.isOpen(hostKey("db"))).toBe(false);
    expect(tree.isOpen(projectKey("ui"))).toBe(false);
    expect(heard).toEqual(["t2"]);
  });

  it("saves every change in order and loads it back", async () => {
    const layout = fakeLayout();
    const tree = new TreeState(layout);
    tree.toggle(hostKey(null));
    tree.toggle(projectKey("api"));
    await tree.settled();
    expect(layout.saves).toBe(2);
    const again = new TreeState(layout);
    await again.load();
    expect(again.isOpen(hostKey(null))).toBe(false);
    expect(again.isOpen(projectKey("api"))).toBe(true);
    expect(again.isOpen(hostKey("web"))).toBe(true);
  });

  it("keeps at most the cap of flipped nodes, dropping the oldest", async () => {
    const layout = fakeLayout();
    const tree = new TreeState(layout);
    for (let i = 0; i <= MAX_FLIPPED; i++) tree.toggle(projectKey(`p${i}`));
    await tree.settled();
    const saved = await layout.openBranches();
    expect(saved.flipped).toHaveLength(MAX_FLIPPED);
    expect(tree.isOpen(projectKey("p0"))).toBe(false);
    expect(tree.isOpen(projectKey("p1"))).toBe(true);
    expect(tree.isOpen(projectKey(`p${MAX_FLIPPED}`))).toBe(true);
  });

  it("keeps a change made while the saved state loads", async () => {
    const layout = fakeLayout();
    await layout.saveOpenBranches({
      hostsOpen: true,
      projectsOpen: false,
      flipped: [{ kind: "project", id: "api" }],
    });
    const tree = new TreeState(layout);
    const loading = tree.load();
    tree.toggle(hostKey("web"));
    await loading;
    expect(tree.isOpen(hostKey("web"))).toBe(false);
    expect(tree.isOpen(projectKey("api"))).toBe(false);
  });

  it("says when the state cannot be read or saved and keeps working", async () => {
    const layout = fakeLayout();
    const errors: string[] = [];
    const tree = new TreeState(layout, (message) => errors.push(message));
    layout.fail(true);
    await tree.load();
    tree.toggle(hostKey("web"));
    await tree.settled();
    expect(tree.isOpen(hostKey("web"))).toBe(false);
    expect(errors).toEqual([
      "The open hosts and projects could not be read: state.db could not be opened",
      "The open hosts and projects could not be saved: state.db could not be opened",
    ]);
  });
});
