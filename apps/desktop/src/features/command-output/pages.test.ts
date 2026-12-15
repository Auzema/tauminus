// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Terminal } from "@xterm/headless";
import { describe, expect, it } from "vitest";

import {
  MAX_SCREEN_ROWS,
  PART_BYTES,
  PART_MAX_BYTES,
  PART_MAX_ROWS,
  PART_ROWS,
  Parts,
  partText,
} from "./pages.ts";
import type { OutputRecord } from "./records.ts";

const bytes = (text: string): OutputRecord => ({
  kind: "bytes",
  bytes: new TextEncoder().encode(text),
});

/** The output of each part, as text. */
function texts(parts: Parts): string[] {
  return parts.parts.map((part) => {
    const decoder = new TextDecoder();
    return part.records
      .map((record) => (record.kind === "bytes" ? decoder.decode(record.bytes) : ""))
      .join("");
  });
}

describe("parts of a kept output", () => {
  it("end at a line end once they hold their lines, and keep every byte in order", () => {
    const parts = new Parts();
    parts.add({ kind: "begin", cols: 100, rows: 10 });
    const lines = Array.from({ length: 2 * PART_ROWS + 5 }, (_, n) => `line ${n}\r\n`);
    // Records that do not end at a line end, as the file splits them.
    const all = lines.join("");
    for (let at = 0; at < all.length; at += 7777) parts.add(bytes(all.slice(at, at + 7777)));
    parts.add({ kind: "end", exit: 0, cut: false });
    expect(parts.parts.map((part) => part.rows)).toEqual([PART_ROWS, PART_ROWS, 5]);
    expect(texts(parts).join("")).toBe(all);
    expect(texts(parts)[1]?.startsWith(`line ${PART_ROWS}\r\n`)).toBe(true);
    // Each part after the first starts at the width the output had.
    expect(parts.parts.map((part) => part.cols)).toEqual([undefined, 100, 100]);
    expect(parts.parts.at(-1)?.records.at(-1)?.kind).toBe("end");
  });

  it("end by size at a line end, and inside a line only past twice that", () => {
    const parts = new Parts();
    // One byte, then two-byte characters: the size falls inside one.
    const long = `y${"é".repeat(PART_MAX_BYTES / 2 + 1)}`;
    parts.add(bytes(`${"x".repeat(PART_BYTES)}\n${long}`));
    const [first, second, third] = parts.parts;
    expect(first?.bytes).toBe(PART_BYTES + 1);
    // Never inside a character: each part reads whole.
    expect(second?.bytes).toBe(PART_MAX_BYTES + 1);
    expect(third?.bytes).toBe(2);
    expect(texts(parts)).toEqual([`${"x".repeat(PART_BYTES)}\n`, long.slice(0, -1), "é"]);
  });

  it("start no empty part after one that ended with its record", () => {
    const parts = new Parts();
    parts.add(bytes("a\n".repeat(PART_ROWS)));
    parts.add({ kind: "end", exit: null, cut: false });
    expect(parts.parts).toHaveLength(1);
  });

  // A line feed or index after the last column brings the cursor back to
  // it: the next character does not wrap, and the one after it does.
  it.each([
    ["a line feed", "\n"],
    ["a line feed inside a sequence", "\u001b[\n0m"],
    ["an index", "\u001bD"],
    ["a C1 index", "\u0084"],
  ])("count the rows the terminal draws for %s after a full row", async (_, feed) => {
    const text = `${`abcd${feed}xy${feed}`.repeat(50)}y`;
    const parts = new Parts();
    parts.add({ kind: "begin", cols: 4, rows: 10 });
    parts.add(bytes(text));
    const term = new Terminal({ cols: 4, rows: 10, scrollback: 1000, allowProposedApi: true });
    await new Promise<void>((done) => term.write(text, done));
    const { baseY, cursorY } = term.buffer.active;
    term.dispose();
    expect(parts.parts[0]?.rows).toBe(baseY + cursorY);
  });

  it("end by the rows a long line wraps to at a narrow width", () => {
    const parts = new Parts();
    parts.add({ kind: "begin", cols: 32, rows: 10 });
    // 60,000 rows at 32 columns, in one line.
    const all = `FIRST-LINE\r\n${"x".repeat(1_920_000)}\r\nLAST-LINE\r\n`;
    parts.add(bytes(all));
    expect(parts.parts.length).toBeGreaterThan(1);
    for (const part of parts.parts) {
      expect(part.rows).toBeLessThanOrEqual(PART_MAX_ROWS + MAX_SCREEN_ROWS);
    }
    expect(texts(parts).join("")).toBe(all);
    expect(texts(parts)[0]?.startsWith("FIRST-LINE\r\n")).toBe(true);
  });

  it("count the cells a repeat draws, and end between characters", () => {
    const parts = new Parts();
    parts.add({ kind: "begin", cols: 32, rows: 4 });
    // Each group draws 128 cells: 60,000 rows at 32 columns.
    const all = `FIRST\r\n${"x\u001b[127b".repeat(15_000)}\r\nLAST\r\n`;
    parts.add(bytes(all));
    expect(parts.parts.length).toBeGreaterThan(1);
    for (const part of parts.parts) {
      expect(part.rows).toBeLessThanOrEqual(PART_MAX_ROWS + MAX_SCREEN_ROWS);
    }
    expect(parts.parts.reduce((sum, part) => sum + part.rows, 0)).toBeGreaterThan(59_000);
    expect(texts(parts).join("")).toBe(all);
    // Not between a character and the repeat that draws it again.
    expect(texts(parts)[1]?.startsWith("x\u001b[127b")).toBe(true);
  });

  it("take a move along the row for the last column, where the next character wraps", () => {
    const parts = new Parts();
    parts.add({ kind: "begin", cols: 32, rows: 4 });
    // To column 32, then two characters: the second wraps, each time.
    const all = `FIRST\r\n${"\u001b[32Gxx".repeat(60_000)}\r\nLAST\r\n`;
    parts.add(bytes(all));
    expect(parts.parts.length).toBeGreaterThan(1);
    expect(parts.parts.reduce((sum, part) => sum + part.rows, 0)).toBeGreaterThan(59_000);
    for (const part of parts.parts) {
      expect(part.rows).toBeLessThanOrEqual(PART_MAX_ROWS + MAX_SCREEN_ROWS);
    }
    expect(texts(parts).join("")).toBe(all);
  });

  it("take a restored cursor for the last column, where the next character wraps", () => {
    const parts = new Parts();
    parts.add({ kind: "begin", cols: 32, rows: 4 });
    // Saved at column 32; each restore and two characters: the second wraps.
    const all = `FIRST\r\n\u001b[32G\u001b7\r${"\u001b8xx".repeat(60_000)}\r\nLAST\r\n`;
    parts.add(bytes(all));
    expect(parts.parts.length).toBeGreaterThan(1);
    expect(parts.parts.reduce((sum, part) => sum + part.rows, 0)).toBeGreaterThan(59_000);
    for (const part of parts.parts) {
      expect(part.rows).toBeLessThanOrEqual(PART_MAX_ROWS + MAX_SCREEN_ROWS);
    }
    expect(texts(parts).join("")).toBe(all);
  });

  it("take a tab to the last column once a program changed the tab stops", () => {
    const parts = new Parts();
    parts.add({ kind: "begin", cols: 32, rows: 4 });
    // All stops cleared: each tab goes to column 32, and the second x wraps.
    const all = `FIRST\r\n${"\u001b[3g\r\txx".repeat(60_000)}\r\nLAST\r\n`;
    parts.add(bytes(all));
    expect(parts.parts.length).toBeGreaterThan(1);
    expect(parts.parts.reduce((sum, part) => sum + part.rows, 0)).toBeGreaterThan(59_000);
    for (const part of parts.parts) {
      expect(part.rows).toBeLessThanOrEqual(PART_MAX_ROWS + MAX_SCREEN_ROWS);
    }
    expect(texts(parts).join("")).toBe(all);
  });

  it("move a tab to the terminal's own stops while no program set any", () => {
    const parts = new Parts();
    parts.add({ kind: "begin", cols: 32, rows: 4 });
    parts.add(bytes("a\tb\t\t\t\tc"));
    // Columns 1, 8 and 9; then 16, 24, and 31 (the last) twice; and c in it.
    expect(parts.parts[0]).toMatchObject({ rows: 0, column: 32 });
  });

  it("count wide characters and escapes high, never low", () => {
    const parts = new Parts();
    parts.add({ kind: "begin", cols: 10, rows: 10 });
    // Ten wide characters take two rows of ten columns; each escape may scroll one.
    parts.add(bytes(`${"界".repeat(10)}\u001bD\u001bD`));
    expect(parts.parts[0]?.rows).toBeGreaterThanOrEqual(1 + 2);
  });

  it("start a new part at a new width, which it is drawn at", () => {
    const parts = new Parts();
    parts.add({ kind: "begin", cols: 100, rows: 10 });
    parts.add(bytes("wide\r\n"));
    parts.add({ kind: "resize", cols: 40, rows: 10 });
    parts.add(bytes("narrow\r\n"));
    // The same width again changes nothing.
    parts.add({ kind: "resize", cols: 40, rows: 12 });
    parts.add(bytes("same\r\n"));
    expect(parts.parts.map((part) => part.cols)).toEqual([undefined, 40]);
    expect(parts.parts[1]?.records[0]).toEqual({ kind: "resize", cols: 40, rows: 10 });
    expect(texts(parts)).toEqual(["wide\r\n", "narrow\r\nsame\r\n"]);
  });

  it("read for Find without their sequences, lower-cased", () => {
    const parts = new Parts();
    parts.add(bytes("\u001b[1;31mNeedle\u001b[0m in \u001b]0;title\u0007a\r\nHay\u001b(B"));
    expect(partText(parts.parts[0]!)).toBe("needle in a\nhay");
  });
});
