// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { matchCommand } from "./command-match.ts";

describe("matchCommand", () => {
  it("shows everything for an empty search", () => {
    expect(matchCommand("Snippets", "")).toBe(1);
    expect(matchCommand("Snippets", "   ")).toBe(1);
  });

  it("hides a command that lacks a word", () => {
    expect(matchCommand("Snippets", "snippets vault")).toBe(0);
    expect(matchCommand("Open the vault", "zzz")).toBe(0);
  });

  it("ranks an exact label above a prefix, a prefix above a hit inside the label", () => {
    const exact = matchCommand("Snippets", "snippets");
    const prefix = matchCommand("Snippets and more", "snippets");
    const inside = matchCommand("Sync hosts and snippets with other devices", "snippets");
    expect(exact).toBeGreaterThan(prefix);
    expect(prefix).toBeGreaterThan(inside);
    expect(inside).toBeGreaterThan(0);
  });

  it("finds a command by keyword, below one that names it in its label", () => {
    const byKeyword = matchCommand("Show or hide saved hosts", "sidebar", ["sidebar", "panel"]);
    expect(byKeyword).toBeGreaterThan(0);
    expect(matchCommand("Sidebar", "sidebar", ["panel"])).toBeGreaterThan(byKeyword);
  });

  it("matches words in any order and ignores case", () => {
    expect(matchCommand("Run snippet: Demo / greet", "GREET demo")).toBeGreaterThan(0);
    expect(matchCommand("Run snippet: Demo / greet", "Run snippet: Demo / greet")).toBe(1);
  });
});
