// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Unicode11Addon } from "@xterm/addon-unicode11";
import { Terminal } from "@xterm/xterm";
import { describe, expect, it } from "vitest";

import { sameScreen } from "./screen-testing.ts";

const COLS = 20;
const ROWS = 4;

/**
 * A whole redraw: the fixed reset ending in a clear, the modes, the rows, the
 * cursor and the title.
 */
function paint(body: string, modes = ""): string {
  return `\u0018\u001b[!p\u001b[?1004l\u001b[H\u001b[2J${modes}${body}\u001b]2;top\u001b\\\u001b[?9001l`;
}

/** Three rows, the cursor placed last, away from where the text ends. */
const ROWS_DRAWN = "$ top\r\n\u001b[1mload 3\u001b[0m\r\n\u001b[32mok\u001b[0m\u001b[2;1H";

/** A terminal of `cols` that got `writes`. */
async function shown(cols: number, ...writes: string[]): Promise<Terminal> {
  const term = new Terminal({ cols, rows: ROWS, scrollback: 100, allowProposedApi: true });
  term.loadAddon(new Unicode11Addon());
  term.unicode.activeVersion = "11";
  for (const data of ["\u001bc\u001b[3J", ...writes]) {
    // oxlint-disable-next-line no-await-in-loop -- each write is parsed in order
    await new Promise<void>((resolve) => term.write(data, resolve));
  }
  return term;
}

async function compare(authority: string, ...writes: string[]): Promise<boolean> {
  const painted = await shown(COLS, authority);
  const term = await shown(COLS, ...writes);
  try {
    return sameScreen(painted, term);
  } finally {
    painted.dispose();
    term.dispose();
  }
}

describe("sameScreen", () => {
  it.each([
    ["abc☰x", "abc☰x", "x", 4],
    ["abc☰\r\u001b[@", " abc☰", "☰", 4],
    ["a\u0301漢x", "a\u0301漢x", "x", 3],
    ["ab\u17d8yx", "ab\u17d8yx", "x", 4],
  ] as const)("lays out the five-column agent fixture %j", async (input, row, last, column) => {
    const term = await shown(5, input);
    try {
      const buffer = term.buffer.active;
      expect(buffer.getLine(0)?.translateToString(true)).toBe(row);
      expect(buffer.getLine(0)?.getCell(column)?.getChars()).toBe(last);
      expect(buffer.getLine(1)?.translateToString(true)).toBe("");
    } finally {
      term.dispose();
    }
  });

  it("matches a live screen that got the whole redraw", async () => {
    expect(await compare(paint(ROWS_DRAWN), `\u001b[?1004h${paint(ROWS_DRAWN)}`)).toBe(true);
    // Output above the screen, in the scrollback, is not compared.
    expect(await compare(paint(ROWS_DRAWN), "old\r\n".repeat(10), paint(ROWS_DRAWN))).toBe(true);
  });

  it("tells a partial redraw from the whole one, wherever it was cut", async () => {
    const whole = paint(ROWS_DRAWN);
    // Every cut before the cursor reached its place: a row or an attribute
    // short, or the cursor elsewhere.
    const end = whole.indexOf("\u001b[2;1H") + "\u001b[2;1H".length;
    for (let cut = 0; cut < end; cut += 1) {
      // oxlint-disable-next-line no-await-in-loop -- each cut is its own screen
      expect(await compare(whole, whole.slice(0, cut)), `cut at ${cut}`).toBe(false);
    }
  });

  it("matches an empty screen only to an empty one with the cursor home", async () => {
    const empty = paint("");
    expect(await compare(empty, empty)).toBe(true);
    expect(await compare(empty)).toBe(true);
    expect(await compare(empty, "\u001b[2;1H")).toBe(false);
    expect(await compare(empty, " x")).toBe(false);
    expect(await compare(paint("$ "), "")).toBe(false);
  });

  it("compares colours, attributes, the active screen, the modes and the cursor's visibility", async () => {
    const plain = paint("$ ls");
    expect(await compare(plain, "\u001b[1m$ ls")).toBe(false);
    expect(await compare(plain, "\u001b[31m$ ls")).toBe(false);
    expect(await compare(plain, "\u001b[7m$ ls")).toBe(false);
    expect(await compare(plain, "\u001b[?1049h$ ls")).toBe(false);
    expect(await compare(plain, "\u001b[?2004h$ ls")).toBe(false);
    expect(await compare(plain, "\u001b[?1h$ ls")).toBe(false);
    expect(await compare(plain, "\u001b[?1000h$ ls")).toBe(false);
    expect(await compare(plain, "\u001b[?25l$ ls")).toBe(false);
    expect(await compare(paint("$ ls", "\u001b[?2004h"), "\u001b[?2004h$ ls")).toBe(true);
    expect(await compare(paint("$ ls", "\u001b[?1049h"), "\u001b[?1049h$ ls")).toBe(true);
    // Focus reporting is the client's own.
    expect(await compare(plain, "\u001b[?1004h$ ls")).toBe(true);
  });

  it("compares wide characters by their cells", async () => {
    expect(await compare(paint("日本"), "日本")).toBe(true);
    expect(await compare(paint("日本"), "日 ")).toBe(false);
  });

  it("never matches a screen of another size", async () => {
    const painted = await shown(COLS + 1, paint(""));
    const term = await shown(COLS);
    expect(sameScreen(painted, term)).toBe(false);
    painted.dispose();
    term.dispose();
  });
});
