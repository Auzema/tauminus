// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { LOG_BYTES, LogTail, tailBytes, utf8Bytes } from "./logTail.ts";

const encoder = new TextEncoder();

describe("LogTail", () => {
  it("counts UTF-8 bytes the way an encoder does", () => {
    for (const text of ["", "abc", "é", "€€", "\u{1f600}x", "a\u{10ffff}"]) {
      expect(utf8Bytes(text)).toBe(encoder.encode(text).length);
    }
  });

  it("keeps 500 lines of 1000 three-byte characters under the byte bound and marks the cut", () => {
    const tail = new LogTail();
    const line = "€".repeat(1000);
    for (let i = 0; i < 500; i++) tail.push(line);
    // 500 lines would be 1.5 MB: the bound is bytes, not lines.
    expect(tail.bytes).toBeLessThanOrEqual(LOG_BYTES);
    expect(encoder.encode(tail.text()).length).toBeLessThanOrEqual(LOG_BYTES);
    expect(tail.cut).toBe(true);
    expect(tail.size).toBeLessThan(500);
    // Whole lines only: no line was cut mid code point.
    for (const kept of tail.text().split("\n")) expect(kept).toBe(line);
  });

  it("does not mark a log that fits", () => {
    const tail = new LogTail();
    for (let i = 0; i < 100; i++) tail.push("line " + String(i));
    expect(tail.cut).toBe(false);
    expect(tail.size).toBe(100);
    expect(tail.text().startsWith("line 0\n")).toBe(true);
  });

  it("keeps the newest lines when it drops the oldest, streamed one at a time", () => {
    const tail = new LogTail(100);
    for (let i = 0; i < 1000; i++) tail.push(String(i).padStart(9, "0"));
    expect(tail.bytes).toBeLessThanOrEqual(100);
    const kept = tail.text().split("\n");
    expect(kept.at(-1)).toBe("000000999");
    expect(kept).toHaveLength(10);
    expect(encoder.encode(tail.text()).length).toBe(tail.bytes);
    expect(tail.cut).toBe(true);
  });

  it("cuts a single line longer than the bound on a code point, never in the middle of one", () => {
    const tail = new LogTail(10);
    // Each emoji is 4 bytes: 10 bytes hold two.
    tail.push("\u{1f600}".repeat(5));
    expect(tail.text()).toBe("\u{1f600}\u{1f600}");
    expect(tail.cut).toBe(true);
    expect(tailBytes("a€b", 3)).toBe("b");
    expect(tailBytes("a€b", 4)).toBe("€b");
    expect(tailBytes("a€b", 5)).toBe("a€b");
    expect(tailBytes("\u{1f600}", 3)).toBe("");
  });

  it("holds a bounded array while lines stream", () => {
    const tail = new LogTail(1000);
    for (let i = 0; i < 20_000; i++) tail.push("x".repeat(99));
    expect(tail.bytes).toBeLessThanOrEqual(1000);
    expect(tail.size).toBeLessThanOrEqual(10);
  });

  it("releases evicted lines at once: the retained text stays within the bound, not the total", () => {
    const tail = new LogTail();
    // 400 distinct lines of 1000 four-byte characters are about 1.6 MB.
    for (let i = 0; i < 400; i++) {
      tail.push(String.fromCodePoint(0x1f600 + (i % 50)).repeat(1000) + String(i));
    }
    const oneLine = 4000 + 3;
    expect(tail.bytes).toBeLessThanOrEqual(LOG_BYTES);
    // What the object still references, evicted slots included, is the kept text and nothing more.
    expect(tail.retainedBytes()).toBeLessThanOrEqual(LOG_BYTES + oneLine);
    expect(tail.retainedBytes()).toBeLessThanOrEqual(tail.bytes + oneLine);
    expect(tail.cut).toBe(true);
    // The rendered tail is unchanged by the release.
    const shown = tail.text().split("\n");
    expect(shown.at(-1)).toBe(String.fromCodePoint(0x1f600 + (399 % 50)).repeat(1000) + "399");
  });

  it("keeps the retained text bounded while lines stream, between compactions too", () => {
    const tail = new LogTail(1000);
    for (let i = 0; i < 5000; i++) {
      tail.push(String(i).padStart(99, "x"));
      expect(tail.retainedBytes()).toBeLessThanOrEqual(1000 + 100);
    }
  });

  it("clears to an empty, unmarked log", () => {
    const tail = new LogTail(10);
    tail.push("0123456789abc");
    tail.clear();
    expect(tail.text()).toBe("");
    expect(tail.cut).toBe(false);
    expect(tail.bytes).toBe(0);
  });
});
