// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { BUILTIN_DEFINITIONS, fakeSettings } from "@/ipc/fake-settings.ts";

import { CATALOG, GROUPS } from "./catalog.ts";
import {
  effectiveCloseBehavior,
  effectiveMinimizeBehavior,
  readAgentsRegion,
  readCloseBehavior,
  readLaunchMode,
  readHistoryKeep,
  readMinimizeBehavior,
  readRailLabels,
  readTransferConcurrency,
} from "./readers.ts";
import { searchEntries } from "./search.ts";

describe("readers", () => {
  it("each setting reads its default, then the stored value", async () => {
    const client = fakeSettings();
    const before = await client.list();
    expect(readLaunchMode(before)).toBe("restore");
    expect(readRailLabels(before)).toBe(true);
    expect(readAgentsRegion(before)).toBe(true);
    expect(readCloseBehavior(before)).toBe("quit");
    expect(readMinimizeBehavior(before)).toBe("taskbar");
    await client.set("workspace.onLaunch", "terminal");
    await client.set("workspace.railLabels", false);
    await client.set("workspace.agentsRegion", false);
    await client.set("workspace.closeButton", "tray");
    await client.set("workspace.minimizeButton", "tray");
    const after = await client.list();
    expect(readLaunchMode(after)).toBe("terminal");
    expect(readRailLabels(after)).toBe(false);
    expect(readAgentsRegion(after)).toBe(false);
    expect(readCloseBehavior(after)).toBe("tray");
    expect(readMinimizeBehavior(after)).toBe("tray");
  });

  it("falls back to the defaults when the store holds none of them", () => {
    expect(readLaunchMode([])).toBe("restore");
    expect(readRailLabels([])).toBe(true);
    expect(readAgentsRegion([])).toBe(true);
    expect(readCloseBehavior([])).toBe("quit");
    expect(readMinimizeBehavior([])).toBe("taskbar");
  });

  it("Close and Minimize act as they do today until the tray exists", async () => {
    const client = fakeSettings();
    await client.set("workspace.closeButton", "tray");
    await client.set("workspace.minimizeButton", "tray");
    const views = await client.list();
    expect(effectiveCloseBehavior(views)).toBe("quit");
    expect(effectiveMinimizeBehavior(views)).toBe("taskbar");
  });
});

describe("transfer queue readers", () => {
  it("read the defaults, then the stored values", async () => {
    const client = fakeSettings();
    const before = await client.list();
    expect(readTransferConcurrency(before)).toBe(3);
    expect(readHistoryKeep(before)).toBe(200);
    await client.set("files.concurrent", 8);
    await client.set("files.historyKeep", 0);
    const after = await client.list();
    expect(readTransferConcurrency(after)).toBe(8);
    expect(readHistoryKeep(after)).toBe(0);
  });

  it("fall back when the store holds none, and the store refuses a value out of range", async () => {
    expect(readTransferConcurrency([])).toBe(3);
    expect(readHistoryKeep([])).toBe(200);
    const client = fakeSettings();
    await expect(client.set("files.concurrent", 0)).rejects.toThrow(/does not accept/);
    await expect(client.set("files.concurrent", 9)).rejects.toThrow(/does not accept/);
    await expect(client.set("files.historyKeep", 201)).rejects.toThrow(/does not accept/);
  });

  it("both settings are catalogued under Files & transfers", () => {
    const ids = CATALOG.filter((e) => e.group === "files").map((e) => e.id);
    expect(ids).toEqual(["files.concurrent", "files.historyKeep"]);
  });
});

describe("catalog", () => {
  it("has twelve groups and an entry for a setting the store defines", () => {
    expect(GROUPS).toHaveLength(12);
    const ids = new Set(BUILTIN_DEFINITIONS.map((d) => d.id));
    for (const entry of CATALOG) expect(ids.has(entry.id)).toBe(true);
    expect(new Set(CATALOG.map((e) => e.id)).size).toBe(CATALOG.length);
    expect(CATALOG.some((e) => e.id.includes("language"))).toBe(false);
  });

  it("offers an unavailable choice only with a reason", () => {
    for (const entry of CATALOG) {
      for (const reason of Object.values(entry.unavailableOptions ?? {})) {
        expect(reason.length).toBeGreaterThan(10);
      }
    }
  });

  it("copy has no middle dot connector and no em dash", () => {
    const text = JSON.stringify([CATALOG, GROUPS]);
    expect(text).not.toContain(" · ");
    expect(text).not.toContain("—");
  });
});

describe("searchEntries", () => {
  it("needs every word, ignores case, and returns nothing for an empty query", () => {
    expect(searchEntries(CATALOG, "")).toEqual([]);
    expect(searchEntries(CATALOG, "   ")).toEqual([]);
    expect(searchEntries(CATALOG, "INTERFACE font").map((e) => e.id)).toEqual([
      "appearance.uiFont",
      "appearance.uiSize",
    ]);
    expect(searchEntries(CATALOG, "typeface").map((e) => e.id)).toEqual(["appearance.uiFont"]);
    expect(searchEntries(CATALOG, "interface zzz")).toEqual([]);
    expect(searchEntries(CATALOG, "appearance")).toHaveLength(5);
  });
});
