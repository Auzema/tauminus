// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable no-await-in-loop -- each step of these tests settles before the next */

import { describe, expect, it } from "vitest";

import { BUILTIN_DEFINITIONS, fakeSettings } from "@/ipc/fake-settings.ts";
import type { SettingValue, SettingView } from "@/ipc/index.ts";

import {
  DEFAULT_TERMINAL_CONFIG,
  type TerminalConfig,
  SESSION_READS,
  TERMINAL_READS,
  fontStack,
  planConfig,
  readTerminalConfig,
  takeConfig,
  startOptions,
} from "./config.ts";

/** The config the store gives after `changes`, each written through the store's own checks. */
async function read(changes: Record<string, SettingValue>): Promise<TerminalConfig> {
  const client = fakeSettings();
  for (const [id, value] of Object.entries(changes)) await client.set(id, value);
  return readTerminalConfig(await client.list());
}

/** The store's view of setting `id` holding `value`, whatever the setting accepts. */
function viewOf(id: string, value: SettingValue): SettingView {
  const def = BUILTIN_DEFINITIONS.find((d) => d.id === id);
  if (!def) throw new Error(id);
  const spec =
    typeof value === "boolean"
      ? { bool: value }
      : typeof value === "number"
        ? { int: value }
        : { text: value };
  return {
    id: def.id,
    group: def.group,
    kind: def.kind,
    apply: def.apply,
    host: def.host,
    device: def.device,
    default: { int: 0 },
    value: spec,
    source: "app",
  };
}

/** Each Terminal setting, a value other than its default, and the field it must change. */
const READERS: readonly (readonly [string, SettingValue, Partial<TerminalConfig>])[] = [
  ["terminal.font", "Iosevka Term", { font: "Iosevka Term" }],
  ["terminal.size", 18, { size: 18 }],
  ["terminal.weight", 300, { weight: 300 }],
  ["terminal.boldWeight", 900, { boldWeight: 900 }],
  ["terminal.lineHeight", 165, { lineHeight: 1.65 }],
  ["terminal.spacing", 3, { spacing: 3 }],
  ["terminal.scrollSpeed", 75, { scrollSpeed: 0.75 }],
  ["terminal.ligatures", true, { ligatures: true }],
  ["terminal.scheme", "contrast", { scheme: "contrast" }],
  ["terminal.cursor", "bar", { cursor: "bar" }],
  ["terminal.cursorBlink", false, { cursorBlink: false }],
  ["terminal.scrollback", 2_000, { scrollback: 2_000 }],
  ["terminal.copyOnSelect", true, { copyOnSelect: true }],
  ["terminal.paste", "always", { paste: "always" }],
  ["terminal.clipboard", "write", { clipboard: "write" }],
  ["terminal.bell", "off", { bell: "off" }],
  ["terminal.historySuggestions", false, { historySuggestions: false }],
  ["terminal.shellIntegration", false, { shellIntegration: false }],
];

describe("readTerminalConfig", () => {
  it("reads the shipped values from a store that holds nothing", async () => {
    expect(await read({})).toEqual(DEFAULT_TERMINAL_CONFIG);
    expect(readTerminalConfig([])).toEqual(DEFAULT_TERMINAL_CONFIG);
  });

  it("has a registered reader for every definition of the group, and no other", () => {
    const defined = BUILTIN_DEFINITIONS.filter((d) => d.group === "terminal").map((d) => d.id);
    expect([...TERMINAL_READS, ...SESSION_READS].toSorted()).toEqual(defined.toSorted());
    expect(READERS.map(([id]) => id).toSorted()).toEqual([...TERMINAL_READS].toSorted());
  });

  it.each(READERS)("%s reaches the config", async (id, value, field) => {
    expect(await read({ [id]: value })).toEqual({ ...DEFAULT_TERMINAL_CONFIG, ...field });
  });

  it("reads a value outside its range as the nearest edge and a wrong type as the default", () => {
    const table: readonly (readonly [string, SettingValue, Partial<TerminalConfig>])[] = [
      ["terminal.size", 9, { size: 10 }],
      ["terminal.size", 21, { size: 20 }],
      ["terminal.size", 12.5, {}],
      ["terminal.size", "13", {}],
      ["terminal.scrollback", 999, { scrollback: 1_000 }],
      ["terminal.scrollback", 100_001, { scrollback: 100_000 }],
      ["terminal.scrollback", true, {}],
      ["terminal.bell", "loud", {}],
      ["terminal.cursor", 3, {}],
      ["terminal.lineHeight", "3.0", {}],
      ["terminal.weight", 301, {}],
      ["terminal.boldWeight", 1000, {}],
      ["terminal.spacing", -1, {}],
      ["terminal.lineHeight", 136, {}],
      ["terminal.scrollSpeed", 301, {}],
      ["terminal.font", "Foo, serif", {}],
      ["terminal.ligatures", "yes", {}],
    ];
    for (const [id, value, field] of table) {
      const got = readTerminalConfig([viewOf(id, value)]);
      expect(got).toEqual({ ...DEFAULT_TERMINAL_CONFIG, ...field });
    }
  });
});

describe("planConfig", () => {
  const base = DEFAULT_TERMINAL_CONFIG;

  it("sets nothing and fits nothing when nothing a terminal shows changed", () => {
    expect(planConfig(base, base)).toEqual({ options: {}, refit: false, domRenderer: false });
    const quiet = { ...base, copyOnSelect: true, bell: "off" as const, paste: "always" as const };
    expect(planConfig(base, quiet)).toEqual({ options: {}, refit: false, domRenderer: false });
  });

  it("applies identical accepted typography to new and live xterms", () => {
    const next = {
      ...base,
      weight: 300,
      boldWeight: 800,
      spacing: 2,
      lineHeight: 1.75,
      scrollSpeed: 0.75,
    };
    const plan = planConfig(base, next);
    expect(plan.options).toEqual({
      fontWeight: 300,
      fontWeightBold: 800,
      letterSpacing: 2,
      lineHeight: 1.75,
      scrollSensitivity: 0.75,
    });
    expect(startOptions(next)).toMatchObject(plan.options);
    expect(plan.refit).toBe(true);
    expect(planConfig(base, { ...base, scrollSpeed: 2 }).refit).toBe(false);
  });

  it("asks for one fit however many options change the cell size", () => {
    const next = { ...base, font: "Fira Code", size: 16, lineHeight: 1.4 };
    const plan = planConfig(base, next);
    expect(plan.refit).toBe(true);
    expect(Object.keys(plan.options).toSorted()).toEqual(["fontFamily", "fontSize", "lineHeight"]);
    expect(plan.options.fontSize).toBe(16);
    expect(plan.options.lineHeight).toBe(1.4);
    expect(plan.options.fontFamily).toBe(fontStack("Fira Code"));
  });

  it("applies the cursor and the colour scheme without a fit", () => {
    const plan = planConfig(base, {
      ...base,
      cursor: "bar",
      cursorBlink: false,
      scheme: "contrast",
    });
    expect(plan).toEqual({
      options: { cursorStyle: "bar", cursorBlink: false, minimumContrastRatio: 7 },
      refit: false,
      domRenderer: false,
    });
  });

  it("asks for the DOM renderer when ligatures turn on, and only then", () => {
    expect(planConfig(base, { ...base, ligatures: true }).domRenderer).toBe(true);
    const on = { ...base, ligatures: true };
    expect(planConfig(on, on).domRenderer).toBe(false);
    expect(planConfig(on, base).domRenderer).toBe(false);
  });
});

describe("takeConfig", () => {
  const base = DEFAULT_TERMINAL_CONFIG;
  const next = { ...base, size: 16, scrollback: 2_000, shellIntegration: false };

  it("keeps the scrollback and the shell integration of a session that started", () => {
    expect(takeConfig(base, next, true)).toEqual({
      ...next,
      scrollback: 10_000,
      shellIntegration: true,
    });
  });

  it("takes every value for a pane whose session has not started", () => {
    expect(takeConfig(base, next, false)).toEqual(next);
  });

  it("never lets a started pane's history change, whatever the order of changes", () => {
    // Every sequence of three changes of the scrollback leaves a started pane at its first value.
    const values = [1_000, 2_000, 100_000];
    for (const order of permutations(values)) {
      let held = { ...base, scrollback: 5_000 };
      for (const scrollback of order) held = takeConfig(held, { ...held, scrollback }, true);
      expect(held.scrollback).toBe(5_000);
    }
  });
});

describe("startOptions", () => {
  it("carries the config to xterm.js at start", () => {
    expect(startOptions(DEFAULT_TERMINAL_CONFIG)).toEqual({
      cursorBlink: true,
      cursorStyle: "block",
      fontFamily: fontStack("JetBrains Mono"),
      fontSize: 13,
      lineHeight: 1,
      fontWeight: 400,
      fontWeightBold: 700,
      letterSpacing: 0,
      scrollSensitivity: 1,
      scrollback: 10_000,
      minimumContrastRatio: 1,
    });
  });

  it("keeps the shipped fallbacks behind a chosen family", () => {
    expect(fontStack("Fira Code").startsWith('"Fira Code", "JetBrains Mono Variable"')).toBe(true);
    expect(fontStack("JetBrains Mono").startsWith('"JetBrains Mono Variable"')).toBe(true);
  });
});

function permutations<T>(items: readonly T[]): T[][] {
  if (items.length <= 1) return [[...items]];
  return items.flatMap((item, i) =>
    permutations([...items.slice(0, i), ...items.slice(i + 1)]).map((rest) => [item].concat(rest)),
  );
}
