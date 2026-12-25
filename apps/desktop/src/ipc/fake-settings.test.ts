// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable no-await-in-loop -- each step of these tests settles before the next */

import { describe, expect, it } from "vitest";

import { BUILTIN_DEFINITIONS, type FakeDefinition, fakeSettings } from "./fake-settings.ts";
import { fromSpec } from "./settings.ts";

const DEFS: FakeDefinition[] = [
  {
    id: "term.font",
    group: "term",
    kind: { type: "int", min: 8, max: 40 },
    default: 13,
    apply: "newSessions",
    host: true,
    device: false,
  },
  {
    id: "term.bell",
    group: "term",
    kind: { type: "bool" },
    default: false,
    apply: "now",
    host: true,
    device: false,
  },
  {
    id: "files.depth",
    group: "files",
    kind: { type: "int", min: 1, max: 8 },
    default: 3,
    apply: "apply",
    host: false,
    device: false,
  },
];

const value = (list: Awaited<ReturnType<ReturnType<typeof fakeSettings>["list"]>>, id: string) => {
  const view = list.find((v) => v.id === id);
  return view ? [fromSpec(view.value), view.source] : undefined;
};

describe("fake settings client", () => {
  it("a host inherits the app value until overridden, and clearing brings it back", async () => {
    const s = fakeSettings(undefined, DEFS);
    await s.set("term.font", 16);
    expect(value(await s.list("a"), "term.font")).toEqual([16, "app"]);
    await s.override("a", "term.font", 20);
    expect(value(await s.list("a"), "term.font")).toEqual([20, "host"]);
    expect(value(await s.list("b"), "term.font")).toEqual([16, "app"]);
    await s.clearOverride("a", "term.font");
    expect(value(await s.list("a"), "term.font")).toEqual([16, "app"]);
  });

  it("a write in host scope never changes the app value", async () => {
    const s = fakeSettings(undefined, DEFS);
    await s.set("term.bell", true);
    await s.override("a", "term.bell", false);
    expect(value(await s.list(), "term.bell")).toEqual([true, "app"]);
  });

  it("refuses host scope for a setting without the host flag", async () => {
    const s = fakeSettings(undefined, DEFS);
    await expect(s.override("a", "files.depth", 2)).rejects.toThrow(/not overridable/u);
    await expect(s.clearOverride("a", "files.depth")).rejects.toThrow(/not overridable/u);
  });

  it("rejects a value of the wrong type or range, and an unknown id", async () => {
    const s = fakeSettings(undefined, DEFS);
    await expect(s.set("term.font", 99)).rejects.toThrow(/does not accept/u);
    await expect(s.set("term.font", "big")).rejects.toThrow(/does not accept/u);
    await expect(s.set("nope", 1)).rejects.toThrow(/no setting/u);
  });

  it("resets one group in one scope and leaves the rest", async () => {
    const s = fakeSettings(undefined, DEFS);
    await s.set("term.font", 16);
    await s.set("files.depth", 5);
    await s.override("a", "term.font", 20);
    await s.override("b", "term.font", 22);
    await s.resetGroup("term", "a");
    expect(value(await s.list("a"), "term.font")).toEqual([16, "app"]);
    expect(value(await s.list("b"), "term.font")).toEqual([22, "host"]);
    await s.resetGroup("term");
    expect(value(await s.list(), "term.font")).toEqual([13, "default"]);
    expect(value(await s.list("b"), "term.font")).toEqual([22, "host"]);
    expect(value(await s.list(), "files.depth")).toEqual([5, "app"]);
    await expect(s.resetGroup("nope")).rejects.toThrow(/no group/u);
  });

  it("sets on a compare that matches and refuses one that does not", async () => {
    const client = fakeSettings(undefined, DEFS);
    // Nothing saved: the value `list` shows is the default.
    expect(value(await client.setIf("term.font", 13, 16), "term.font")).toEqual([16, "app"]);
    // Another writer lands between the read and the conditional write.
    await client.set("term.font", 20);
    await expect(client.setIf("term.font", 16, 18)).rejects.toMatchObject({ code: "stale" });
    await expect(client.setIf("term.font", 16, undefined)).rejects.toMatchObject({
      code: "stale",
    });
    expect(value(await client.list(), "term.font")).toEqual([20, "app"]);
    // `undefined` removes the App value.
    const list = await client.setIf("term.font", 20, undefined);
    expect(value(list, "term.font")).toEqual([13, "default"]);
    await expect(client.setIf("term.font", 13, 99)).rejects.toThrow(/does not accept/);
  });

  it("reads older typography choices and persists validated steps", async () => {
    let raw = JSON.stringify({
      app: { "appearance.uiSize": "small", "terminal.lineHeight": "1.75" },
    });
    const storage: Storage = {
      length: 1,
      key: () => null,
      getItem: () => raw,
      setItem: (_k: string, v: string) => {
        raw = v;
      },
      removeItem: () => {},
      clear: () => {},
    };
    const s = fakeSettings(storage);
    const before = await s.list();
    expect(value(before, "appearance.uiSize")).toEqual([12, "app"]);
    expect(value(before, "terminal.lineHeight")).toEqual([175, "app"]);
    for (const [id, n] of [
      ["appearance.zoom", 150],
      ["terminal.lineHeight", 135],
      ["terminal.weight", 500],
      ["terminal.boldWeight", 800],
      ["terminal.scrollSpeed", 175],
    ] as const) {
      await expect(s.set(id, n + 1)).rejects.toThrow("does not accept this value");
      await expect(s.override("a", id, n)).rejects.toThrow("not overridable per host");
      await s.set(id, n);
      expect(value(await fakeSettings(storage).list(), id)).toEqual([
        n,
        id === "appearance.zoom" ? "device" : "app",
      ]);
    }
  });

  it("keeps its state in storage so a reload finds it", async () => {
    const data = new Map<string, string>();
    const storage: Storage = {
      length: 0,
      key: () => null,
      getItem: (k: string) => data.get(k) ?? null,
      setItem: (k: string, v: string) => void data.set(k, v),
      removeItem: (k: string) => void data.delete(k),
      clear: () => data.clear(),
    };
    await fakeSettings(storage, DEFS).set("term.font", 18);
    expect(value(await fakeSettings(storage, DEFS).list(), "term.font")).toEqual([18, "app"]);
  });
});

describe("fakeSettings overrides", () => {
  it("lists the overrides that read back, one entry per host that has any", async () => {
    const client = fakeSettings(undefined, DEFS);
    expect(await client.overrides()).toEqual([]);
    await client.override("a", "term.bell", true);
    await client.override("a", "term.font", 20);
    await client.override("b", "term.bell", true);
    await client.clearOverride("b", "term.bell");
    const held = await client.overrides();
    expect(held).toEqual([
      {
        host: "a",
        values: [
          { id: "term.bell", value: true },
          { id: "term.font", value: 20 },
        ],
      },
    ]);
  });

  it("leaves out a stored override that no longer fits, as the backend does", async () => {
    const data = new Map<string, string>([
      [
        "e2e.tauminus.settings",
        JSON.stringify({
          app: {},
          hosts: { a: { "term.font": 999, "term.bell": true } },
          imported: {},
        }),
      ],
    ]);
    const storage: Storage = {
      length: 0,
      key: () => null,
      getItem: (k: string) => data.get(k) ?? null,
      setItem: () => {},
      removeItem: () => {},
      clear: () => {},
    };
    const client = fakeSettings(storage, DEFS);
    expect(await client.overrides()).toEqual([
      { host: "a", values: [{ id: "term.bell", value: true }] },
    ]);
    expect(value(await client.list("a"), "term.font")).toEqual([13, "default"]);
  });
});

const inGroup = (group: string) => BUILTIN_DEFINITIONS.filter((d) => d.group === group);

describe("the fake registry for the Terminal and Connections groups", () => {
  it("has the settings, ranges and apply modes of the backend registry", () => {
    const table: readonly (readonly [string, string, boolean, boolean])[] = [
      ["terminal.scrollback", "apply", true, false],
      ["terminal.keptHistoryMiB", "apply", true, false],
      ["terminal.clipboard", "now", true, false],
      ["terminal.bell", "now", true, false],
      ["terminal.historySuggestions", "now", true, false],
      ["terminal.shellIntegration", "newSessions", true, false],
      ["terminal.size", "now", false, false],
      ["terminal.font", "now", false, true],
      ["connections.autoReconnect", "reconnect", true, false],
      ["connections.timeout", "reconnect", true, false],
      ["connections.keepalive", "reconnect", true, false],
      ["connections.jump", "reconnect", true, false],
      ["connections.identity", "reconnect", true, false],
      ["connections.tag", "now", true, false],
      ["connections.tagColor", "now", true, false],
    ];
    for (const [id, apply, host, device] of table) {
      const def = BUILTIN_DEFINITIONS.find((d) => d.id === id);
      expect([id, def?.apply, def?.host, def?.device]).toEqual([id, apply, host, device]);
    }
    expect([inGroup("terminal").length, inGroup("connections").length]).toEqual([19, 7]);
  });

  it("takes each whole-number limit on both edges and refuses one past either", async () => {
    const client = fakeSettings();
    const limits: readonly (readonly [string, number, number])[] = [
      ["terminal.size", 10, 20],
      ["terminal.scrollback", 1_000, 100_000],
      ["terminal.keptHistoryMiB", 1, 8],
      ["connections.timeout", 5, 120],
      ["connections.keepalive", 0, 300],
    ];
    for (const [id, min, max] of limits) {
      await expect(client.set(id, min)).resolves.toBeDefined();
      await expect(client.set(id, max)).resolves.toBeDefined();
      await expect(client.set(id, min - 1)).rejects.toThrow(/does not accept this value/u);
      await expect(client.set(id, max + 1)).rejects.toThrow(/does not accept this value/u);
    }
  });

  it("refuses a host override of a setting that has no host flag", async () => {
    const client = fakeSettings();
    await expect(client.override("a", "terminal.size", 12)).rejects.toThrow(/not overridable/u);
    await expect(client.override("a", "terminal.font", "Consolas")).rejects.toThrow(
      /not overridable/u,
    );
    await expect(client.override("a", "terminal.scrollback", 2_000)).resolves.toBeDefined();
  });
});
