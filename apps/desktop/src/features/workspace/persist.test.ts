// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import type {
  LegacyImportView,
  PaneLaunchSpec,
  SessionSpec,
  WorkspacesClient,
} from "@/ipc/index.ts";

import { importLegacyWorkspaces, launchOf, legacyNotice, workspaceSpecOf } from "./persist.ts";
import { pane } from "./layout.ts";

const KEY = ["tauminus", "workspaces"].join(".");

function memory(entries: Record<string, string> = {}): Storage {
  const map = new Map(Object.entries(entries));
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (key) => map.get(key) ?? null,
    key: (index) => [...map.keys()][index] ?? null,
    removeItem: (key) => void map.delete(key),
    setItem: (key, value) => void map.set(key, value),
  };
}

const THREE = JSON.stringify([
  { id: "a", name: "Dev", tabs: [{ kind: "pane", spec: { kind: "local" } }] },
  { id: "b", name: "Ops", tabs: [{ kind: "pane", spec: { kind: "host", hostId: "web" } }] },
  {
    id: "c",
    name: "Typed",
    tabs: [
      {
        kind: "pane",
        spec: { kind: "ssh", destination: { user: "me", host: "db", port: 22 }, jumps: [] },
      },
    ],
  },
]);

describe("launchOf", () => {
  it("keeps a saved host by id with its transport", () => {
    expect(launchOf({ kind: "mosh", hostId: "web", label: "web" })).toEqual({
      kind: "host",
      hostId: "web",
      transport: "mosh",
    });
    expect(launchOf(undefined)).toEqual({ kind: "local" });
  });
});

describe("importLegacyWorkspaces", () => {
  it("imports three workspaces and removes the key", async () => {
    const storage = memory({ [KEY]: THREE });
    const notice = await importLegacyWorkspaces(storage, fakeWorkspace());
    expect(notice).toMatch(/Imported 3 saved workspaces: Dev, Ops, Typed/u);
    expect(storage.getItem(KEY)).toBeNull();
  });

  it("does nothing without the key", async () => {
    let asked = 0;
    const client: WorkspacesClient = {
      ...fakeWorkspace(),
      importLegacy: async (raw) => {
        asked += 1;
        return fakeWorkspace().importLegacy(raw);
      },
    };
    expect(await importLegacyWorkspaces(memory(), client)).toBeUndefined();
    expect(asked).toBe(0);
  });

  it("keeps the key when the backend says so, or fails", async () => {
    const kept: LegacyImportView = {
      deleteKey: false,
      imported: [],
      skipped: [],
      converted: [],
      kept: "the saved workspaces do not fit",
    };
    const storage = memory({ [KEY]: THREE });
    const notice = await importLegacyWorkspaces(storage, {
      ...fakeWorkspace(),
      importLegacy: async () => kept,
    });
    expect(notice).toMatch(/do not fit/u);
    expect(storage.getItem(KEY)).toBe(THREE);

    const failed = await importLegacyWorkspaces(storage, {
      ...fakeWorkspace(),
      importLegacy: () => Promise.reject(new Error("state.db unavailable")),
    });
    expect(failed).toMatch(/not imported: state.db unavailable/u);
    expect(storage.getItem(KEY)).toBe(THREE);
  });

  it("keeps a key whose text changed while the import ran", async () => {
    const storage = memory({ [KEY]: THREE });
    await importLegacyWorkspaces(storage, {
      ...fakeWorkspace(),
      importLegacy: async (raw) => {
        storage.setItem(KEY, "[]");
        return fakeWorkspace().importLegacy(raw);
      },
    });
    expect(storage.getItem(KEY)).toBe("[]");
  });

  it("names the typed-in connections the user must choose a host for", () => {
    expect(
      legacyNotice({
        deleteKey: true,
        imported: ["Typed"],
        skipped: [{ workspace: "Broken", why: "it has no tabs" }],
        converted: [{ workspace: "Typed", endpoint: "me@db:22" }],
        kept: null,
      }),
    ).toBe(
      "Imported 1 saved workspace: Typed; connections typed in by hand are not kept; " +
        "choose a saved host for me@db:22 (Typed); Broken was skipped: it has no tabs",
    );
  });
});

describe("an old tmux or Herdr session in a saved tab", () => {
  const launch: PaneLaunchSpec = {
    kind: "session",
    hostId: "web",
    instance: "tmux:4242:1700000000",
    runtimeId: "$3",
    witness: 1700000005,
    detached: true,
    conversation: { cli: "codex", id: "original-thread", hostId: "web" },
  };

  it("is saved back as it was read, with its splits, focus and pane name", () => {
    const tree = {
      kind: "split" as const,
      id: "s1",
      direction: "row" as const,
      sizes: [1, 2],
      children: [pane("p1"), pane("p2")],
    };
    const specs = new Map<string, SessionSpec>([
      ["p1", { kind: "local", project: "home" }],
      ["p2", { kind: "unavailable", label: "web", message: "m", saved: launch }],
    ]);
    const saved = workspaceSpecOf(
      {
        tabs: [
          { id: "t1", host: null, project: "home", kind: "terminal", root: tree, focused: "p2" },
        ],
        activeTabId: "t1",
      },
      (id) => specs.get(id),
      (id) => (id === "p2" ? "build" : undefined),
    );
    expect(saved.tabs[0]?.tree).toEqual({
      kind: "split",
      direction: "row",
      sizes: [1, 2],
      focusedChild: 1,
      children: [
        { kind: "pane", launch: { kind: "local" } },
        { kind: "pane", launch, name: "build" },
      ],
    });
  });
});
