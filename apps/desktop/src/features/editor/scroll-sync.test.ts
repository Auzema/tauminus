// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { type Anchor, lineForTop, normalize, topForLine } from "./scroll-sync.ts";

// A 40-line source whose preview has a heading at line 1 (top 24), a
// paragraph at line 3 (top 80), a table at line 6 with rows at 8 and 9, and
// a code block at line 12 (top 400); the content is 900 px high.
const MEASURED: Anchor[] = [
  { line: 1, top: 24 },
  { line: 3, top: 80 },
  { line: 6, top: 140 },
  { line: 8, top: 200 },
  { line: 9, top: 240 },
  { line: 12, top: 400 },
];

describe("normalize", () => {
  it("starts at line 1, top 0 and ends after the last line at the content's height", () => {
    const anchors = normalize(MEASURED, 40, 900);
    expect(anchors[0]).toEqual({ line: 1, top: 0 });
    expect(anchors.at(-1)).toEqual({ line: 41, top: 900 });
    // The heading on line 1 adds nothing to the start.
    expect(anchors.map((a) => a.line)).toEqual([1, 3, 6, 8, 9, 12, 41]);
  });

  it("orders by line and drops a block drawn above the one before it", () => {
    const anchors = normalize(
      [
        { line: 9, top: 240 },
        { line: 3, top: 80 },
        { line: 6, top: 60 },
      ],
      20,
      300,
    );
    expect(anchors).toEqual([
      { line: 1, top: 0 },
      { line: 3, top: 80 },
      { line: 9, top: 240 },
      { line: 21, top: 300 },
    ]);
  });

  it("ignores blocks past the last line, as a stale render may have", () => {
    expect(normalize([{ line: 50, top: 10 }], 10, 200)).toEqual([
      { line: 1, top: 0 },
      { line: 11, top: 200 },
    ]);
  });
});

describe("topForLine", () => {
  const anchors = normalize(MEASURED, 40, 900);

  it("lands on a block where its line starts", () => {
    expect(topForLine(anchors, 3)).toBe(80);
    expect(topForLine(anchors, 8)).toBe(200);
    expect(topForLine(anchors, 12)).toBe(400);
  });

  it("interpolates between two blocks, fraction of a line included", () => {
    // Line 4.5 is half way from line 3 (80) to line 6 (140).
    expect(topForLine(anchors, 4.5)).toBe(110);
    expect(topForLine(anchors, 8.5)).toBe(220);
  });

  it("runs from the last block to the end of the content after it", () => {
    // Lines 12 to 41 cover 400 to 900.
    expect(topForLine(anchors, 26.5)).toBeCloseTo(650);
    expect(topForLine(anchors, 41)).toBe(900);
    expect(topForLine(anchors, 99)).toBe(900);
  });

  it("is 0 before anything is measured", () => {
    expect(topForLine([], 12)).toBe(0);
  });
});

describe("lineForTop", () => {
  const anchors = normalize(MEASURED, 40, 900);

  it("inverts topForLine", () => {
    for (const line of [1, 2.25, 3, 4.5, 7, 8.5, 9, 11.75, 12, 30, 41]) {
      expect(lineForTop(anchors, topForLine(anchors, line))).toBeCloseTo(line);
    }
  });

  it("takes the first line drawn at a top several blocks share", () => {
    const shared = normalize(
      [
        { line: 5, top: 100 },
        { line: 6, top: 100 },
        { line: 10, top: 200 },
      ],
      20,
      400,
    );
    expect(lineForTop(shared, 100)).toBe(5);
    expect(lineForTop(shared, 150)).toBe(7.5);
  });

  it("is line 1 before anything is measured", () => {
    expect(lineForTop([], 500)).toBe(1);
  });
});
