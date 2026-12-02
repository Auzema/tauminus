// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { ProjectView } from "@/ipc/index.ts";

import {
  type HostNode,
  type Row,
  type TabRef,
  firstVisible,
  indexTree,
  keyAction,
  rowOffsets,
  treeRows,
} from "./host-tree.ts";
import { hostKey, projectKey } from "./tree-state.ts";

const LOCAL: HostNode = { id: null, label: "This computer", guarded: false, saved: undefined };
const WEB: HostNode = { id: "web", label: "web", guarded: true, saved: undefined };
const DB: HostNode = { id: "db", label: "db", guarded: false, saved: undefined };

function project(id: string, host: string | null, name = id): ProjectView {
  return {
    id,
    host,
    hostKnown: true,
    path: `/srv/${id}`,
    name,
    origin: { kind: "manual" },
    order: 0,
    home: id === "home",
  };
}

const PROJECTS = [project("home", null, "Home"), project("api", "web"), project("ui", "web")];
const TABS: TabRef[] = [
  { id: "t1", host: null, project: "home" },
  { id: "t2", host: "web", project: "api" },
  { id: "t3", host: "web", project: "api" },
];

const opened =
  (...keys: string[]) =>
  (key: string) =>
    key.startsWith("h:") || keys.includes(key);

const summary = (rows: readonly Row[]) => rows.map((r) => `${r.level}:${r.key}`);

describe("treeRows", () => {
  it("lists This computer first, projects under their host and tabs only under an open project", () => {
    const rows = treeRows([LOCAL, WEB, DB], indexTree(PROJECTS, TABS), opened("p:api"));
    expect(summary(rows)).toEqual([
      "1:h:",
      "2:p:home",
      "1:h:web",
      "2:p:api",
      "3:t:t2",
      "3:t:t3",
      "2:p:ui",
      "1:h:db",
      "2:a:db",
    ]);
  });

  it("hides a closed host's projects and tabs", () => {
    const rows = treeRows(
      [LOCAL, WEB],
      indexTree(PROJECTS, TABS),
      (key) => key === hostKey(null) || key === projectKey("api"),
    );
    expect(summary(rows)).toEqual(["1:h:", "2:p:home", "1:h:web"]);
  });

  it("shows Add project for a host with no project and New terminal for an open empty project", () => {
    const rows = treeRows([LOCAL, DB], indexTree(PROJECTS, []), opened("p:home"));
    expect(rows.map((r) => r.kind)).toEqual([
      "host",
      "project",
      "newTerminal",
      "host",
      "addProject",
    ]);
  });

  it("gives each row its place among its siblings and its parent", () => {
    const rows = treeRows([LOCAL, WEB], indexTree(PROJECTS, TABS), opened("p:api"));
    const api = rows.findIndex((r) => r.key === "p:api");
    expect(rows[api]).toMatchObject({ pos: 1, size: 2, parent: 2 });
    expect(rows[api + 2]).toMatchObject({ pos: 2, size: 2, parent: api });
    expect(rows[0]).toMatchObject({ pos: 1, size: 2, parent: -1 });
  });

  it("marks a project with a tmux tab", () => {
    const rows = treeRows([WEB], indexTree(PROJECTS, TABS), opened(), new Set(["t3"]));
    expect(rows.filter((r) => r.kind === "project").map((r) => [r.key, r.tmux])).toEqual([
      ["p:api", true],
      ["p:ui", false],
    ]);
  });

  it("puts a tab of a saved host's project under that host only", () => {
    // Same project id on two hosts: the tab follows its own host.
    const projects = [project("x", "web"), project("x", "db")];
    const tabs: TabRef[] = [{ id: "only", host: "db", project: "x" }];
    const rows = treeRows([WEB, DB], indexTree(projects, tabs), () => true);
    expect(summary(rows)).toEqual(["1:h:web", "2:p:x", "3:n:x", "1:h:db", "2:p:x", "3:t:only"]);
  });
});

describe("keyAction", () => {
  const rows = treeRows([LOCAL, WEB], indexTree(PROJECTS, TABS), opened("p:api"));
  const at = (key: string) => rows.findIndex((r) => r.key === key);

  it("moves with Up, Down, Home and End and stops at the ends", () => {
    expect(keyAction(rows, 0, "ArrowDown")).toEqual({ kind: "focus", index: 1 });
    expect(keyAction(rows, 0, "ArrowUp")).toEqual({ kind: "focus", index: 0 });
    expect(keyAction(rows, 3, "Home")).toEqual({ kind: "focus", index: 0 });
    expect(keyAction(rows, 0, "End")).toEqual({ kind: "focus", index: rows.length - 1 });
    expect(keyAction(rows, rows.length - 1, "ArrowDown")).toEqual({
      kind: "focus",
      index: rows.length - 1,
    });
  });

  it("opens a closed branch with Right, then moves into it", () => {
    expect(keyAction(rows, at("p:ui"), "ArrowRight")).toEqual({
      kind: "toggle",
      index: at("p:ui"),
    });
    expect(keyAction(rows, at("p:api"), "ArrowRight")).toEqual({
      kind: "focus",
      index: at("t:t2"),
    });
    expect(keyAction(rows, at("t:t2"), "ArrowRight")).toBeUndefined();
  });

  it("closes an open branch with Left, else moves to the parent", () => {
    expect(keyAction(rows, at("p:api"), "ArrowLeft")).toEqual({
      kind: "toggle",
      index: at("p:api"),
    });
    expect(keyAction(rows, at("t:t3"), "ArrowLeft")).toEqual({ kind: "focus", index: at("p:api") });
    expect(keyAction(rows, at("p:ui"), "ArrowLeft")).toEqual({ kind: "focus", index: at("h:web") });
    expect(keyAction(rows, at("h:web"), "ArrowLeft")).toEqual({
      kind: "toggle",
      index: at("h:web"),
    });
  });

  it("acts on Enter and Space and ignores other keys", () => {
    expect(keyAction(rows, 2, "Enter")).toEqual({ kind: "activate", index: 2 });
    expect(keyAction(rows, 2, " ")).toEqual({ kind: "activate", index: 2 });
    expect(keyAction(rows, 2, "a")).toBeUndefined();
    expect(keyAction(rows, -1, "ArrowDown")).toBeUndefined();
  });
});

describe("virtual rows", () => {
  it("finds the first row in view by its offset", () => {
    const rows = treeRows([LOCAL, WEB], indexTree(PROJECTS, TABS), opened("p:api"));
    const offsets = rowOffsets(rows);
    // host 32, project 30, tab 28.
    expect(offsets.slice(0, 4)).toEqual([0, 32, 62, 94]);
    expect(firstVisible(offsets, 0)).toBe(0);
    expect(firstVisible(offsets, 31)).toBe(0);
    expect(firstVisible(offsets, 32)).toBe(1);
    expect(firstVisible(offsets, 93)).toBe(2);
    expect(firstVisible(offsets, 1e9)).toBe(rows.length - 1);
  });

  it("agrees with a linear scan on every offset", () => {
    const rows = treeRows(
      Array.from({ length: 50 }, (_, i) => ({ ...DB, id: `h${i}` })),
      indexTree([], []),
      () => true,
    );
    const offsets = rowOffsets(rows);
    for (let top = 0; top < (offsets.at(-1) ?? 0); top += 7) {
      const linear = rows.findIndex((_, i) => (offsets[i + 1] ?? 0) > top);
      expect(firstVisible(offsets, top)).toBe(linear);
    }
  });
});
