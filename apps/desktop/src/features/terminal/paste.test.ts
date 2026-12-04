// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { defusePaste, isMultiLinePaste, parseOsc52, pasteLineCount } from "./paste.ts";

describe("defusePaste", () => {
  const start = "\u001b[200~";
  const end = "\u001b[201~";

  it("removes every escape from inside a bracketed paste", () => {
    expect(defusePaste(`${start}echo a${end}rm -rf /\r${end}`)).toBe(
      `${start}echo a[201~rm -rf /\r${end}`,
    );
    // Removing a marker once would let these close up into a new one.
    for (const nested of ["\u001b[20\u001b[201~1~", "\u001b[20\u001b[200~1~"]) {
      const defused = defusePaste(`${start}echo a${nested} rm -rf ~\r${end}`);
      expect(defused.slice(start.length, -end.length)).not.toContain("\u001b");
    }
    expect(defusePaste(`${start}a\u009bb${end}`)).toBe(`${start}ab${end}`);
  });

  it("leaves ordinary pastes and other input alone", () => {
    expect(defusePaste(`${start}ls${end}`)).toBe(`${start}ls${end}`);
    expect(defusePaste("plain\r")).toBe("plain\r");
    expect(defusePaste("\u001b[A")).toBe("\u001b[A");
  });
});

describe("isMultiLinePaste", () => {
  const start = "\u001b[200~";
  const end = "\u001b[201~";

  it("detects multi-line pastes whether bracketed or raw", () => {
    expect(pasteLineCount("a\nb\nc")).toBe(3);
    expect(pasteLineCount("a\nb\nc\n")).toBe(3);
    expect(isMultiLinePaste("echo 1\necho 2\necho 3")).toBe(true);
    expect(isMultiLinePaste(`${start}echo 1\necho 2\necho 3${end}`)).toBe(true);
    expect(isMultiLinePaste("echo 1\r\necho 2")).toBe(true);
    expect(isMultiLinePaste("\u001b[31mhello\nrm -rf /")).toBe(true);
    expect(isMultiLinePaste("\u001b[31mhello\rworld")).toBe(true);
    expect(pasteLineCount("\n\necho pasted\n")).toBe(3);
    expect(isMultiLinePaste("\n\necho pasted\n")).toBe(true);
    expect(isMultiLinePaste("\necho pasted")).toBe(true);
  });

  it("ignores single keys, single-line pastes, escape sequences and IME input", () => {
    expect(isMultiLinePaste("\r")).toBe(false);
    expect(isMultiLinePaste("\n")).toBe(false);
    expect(isMultiLinePaste("\u001b\r")).toBe(false);
    expect(isMultiLinePaste("\u001b[A")).toBe(false);
    expect(isMultiLinePaste("echo hello")).toBe(false);
    expect(isMultiLinePaste("echo hello\r")).toBe(false);
    expect(isMultiLinePaste(`${start}echo hello${end}`)).toBe(false);
    expect(isMultiLinePaste(`${start}echo hello\n${end}`)).toBe(false);
    expect(isMultiLinePaste("tiếng việt")).toBe(false);
  });
});

describe("parseOsc52", () => {
  it("parses valid OSC 52 sequences and rejects malformed ones", () => {
    expect(parseOsc52("c;aGVsbG8=")).toEqual({ selection: "c", payload: "aGVsbG8=" });
    expect(parseOsc52("c;?")).toEqual({ selection: "c", payload: "?" });
    expect(parseOsc52(";aGVsbG8=")).toEqual({ selection: "", payload: "aGVsbG8=" });
    expect(parseOsc52("no-delimiter")).toBeUndefined();
    expect(parseOsc52("c\u0007;aGVsbG8=")).toBeUndefined();
  });
});
