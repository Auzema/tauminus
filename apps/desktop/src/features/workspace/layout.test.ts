// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import {
  type Direction,
  type LayoutNode,
  type Side,
  assertValid,
  balanced,
  closePane,
  dropPane,
  MIN_PANE_HEIGHT,
  MIN_PANE_WIDTH,
  minSpan,
  neighbor,
  pane,
  paneIds,
  paneReceivingSpace,
  paneRects,
  resizeSplit,
  splitPane,
  swapPanes,
  flipSplit,
  arrange,
  layoutChoiceOf,
  layoutReason,
  nextLayout,
  MAIN_SHARE,
} from "./layout.ts";

/** Builds a layout with ids p1, p2, ... and s1, s2, ... from a list of splits. */
function build(steps: [target: string, direction: Direction][]): LayoutNode {
  let root = pane("p1");
  steps.forEach(([target, direction], index) => {
    root = splitPane(root, target, direction, `p${index + 2}`, `s${index + 1}`);
    assertValid(root);
  });
  return root;
}

describe("splitPane", () => {
  it("turns a single pane into a split of two halves", () => {
    const root = splitPane(pane("a"), "a", "row", "b", "s");
    expect(root).toEqual({
      kind: "split",
      id: "s",
      direction: "row",
      children: [pane("a"), pane("b")],
      sizes: [50, 50],
    });
  });

  it("adds a sibling when the parent already splits that way", () => {
    const root = build([
      ["p1", "row"],
      ["p2", "row"],
    ]);
    expect(paneIds(root)).toEqual(["p1", "p2", "p3"]);
    expect(root.kind === "split" && root.sizes).toEqual([50, 25, 25]);
  });

  it("nests a split when the direction differs", () => {
    const root = build([
      ["p1", "row"],
      ["p2", "column"],
    ]);
    expect(paneIds(root)).toEqual(["p1", "p2", "p3"]);
    expect(root.kind === "split" && root.children[1]?.kind).toBe("split");
  });

  it("leaves the tree unchanged for an unknown pane", () => {
    const root = build([["p1", "row"]]);
    expect(splitPane(root, "nope", "row", "x", "y")).toBe(root);
  });
});

describe("closePane", () => {
  it("returns null when the last pane closes", () => {
    expect(closePane(pane("a"), "a")).toBeNull();
  });

  it("gives the space to the previous sibling", () => {
    const root = build([
      ["p1", "row"],
      ["p2", "row"],
    ]); // sizes 50, 25, 25
    const closed = closePane(root, "p3");
    expect(closed?.kind === "split" && closed.sizes).toEqual([50, 50]);
  });

  it("gives the first pane's space to the next sibling", () => {
    const root = build([
      ["p1", "row"],
      ["p2", "row"],
    ]);
    const closed = closePane(root, "p1");
    expect(paneIds(closed!)).toEqual(["p2", "p3"]);
    expect(closed?.kind === "split" && closed.sizes).toEqual([75, 25]);
  });

  it("collapses a split left with one child", () => {
    const root = build([["p1", "row"]]);
    expect(closePane(root, "p2")).toEqual(pane("p1"));
  });

  it("flattens a nested split that now repeats its parent's direction", () => {
    // row[p1, column[p2, row[p3, p4]]]; closing p2 leaves row[p1, row[p3, p4]].
    const root = build([
      ["p1", "row"],
      ["p2", "column"],
      ["p3", "row"],
    ]);
    const closed = closePane(root, "p2")!;
    assertValid(closed);
    expect(paneIds(closed)).toEqual(["p1", "p3", "p4"]);
    expect(closed.kind === "split" && closed.sizes).toEqual([50, 25, 25]);
  });

  it("leaves the tree unchanged for an unknown pane", () => {
    const root = build([["p1", "row"]]);
    expect(closePane(root, "nope")).toBe(root);
  });
});

describe("dropPane", () => {
  it("keeps the shares of the others in proportion, where closePane gives the space to one", () => {
    const root = build([
      ["p1", "row"],
      ["p2", "row"],
    ]); // sizes 50, 25, 25
    const dropped = dropPane(root, "p1");
    expect(paneIds(dropped!)).toEqual(["p2", "p3"]);
    expect(dropped?.kind === "split" && dropped.sizes).toEqual([50, 50]);
    const uneven = resizeSplit(root, "s1", [10, 20, 70]);
    const kept = dropPane(uneven, "p1");
    const sizes = kept?.kind === "split" ? kept.sizes : [];
    // 20:70 as before, summing to 100.
    expect(sizes.reduce((a, b) => a + b, 0)).toBeCloseTo(100, 6);
    expect((sizes[0] ?? 0) / (sizes[1] ?? 1)).toBeCloseTo(20 / 70, 6);
    expect(closePane(uneven, "p1")?.kind === "split" && closePane(uneven, "p1")).not.toEqual(kept);
  });

  it("collapses a split left with one child, and returns null for the last pane", () => {
    const root = build([["p1", "row"]]);
    expect(dropPane(root, "p2")).toEqual(pane("p1"));
    expect(dropPane(pane("a"), "a")).toBeNull();
  });

  it("changes nothing when the pane is not there", () => {
    const root = build([["p1", "row"]]);
    expect(dropPane(root, "zzz")).toBe(root);
  });

  it("drops a pane of a nested split and leaves the rest of the tree as it was", () => {
    const root = build([
      ["p1", "row"],
      ["p2", "column"],
    ]);
    const dropped = dropPane(root, "p3");
    expect(paneIds(dropped!)).toEqual(["p1", "p2"]);
    assertValid(dropped!);
  });
});

describe("paneReceivingSpace", () => {
  // row[p1, column[p2, p3]]
  const root = build([
    ["p1", "row"],
    ["p2", "column"],
  ]);

  it("is the previous sibling's adjacent pane", () => {
    expect(paneReceivingSpace(root, "p3")).toBe("p2");
  });

  it("is the next sibling's first pane when the target was first", () => {
    expect(paneReceivingSpace(root, "p2")).toBe("p3");
    expect(paneReceivingSpace(root, "p1")).toBe("p2");
  });

  it("is undefined for the root pane or an unknown pane", () => {
    expect(paneReceivingSpace(pane("solo"), "solo")).toBeUndefined();
    expect(paneReceivingSpace(root, "nope")).toBeUndefined();
  });

  it("matches the pane that actually grows", () => {
    for (const target of paneIds(root)) {
      const receiver = paneReceivingSpace(root, target)!;
      const before = paneRects(root).get(receiver)!;
      const after = paneRects(closePane(root, target)!).get(receiver)!;
      expect(after.width * after.height).toBeGreaterThan(before.width * before.height);
    }
  });
});

describe("resizeSplit", () => {
  it("normalizes sizes to sum to 100", () => {
    const root = build([["p1", "row"]]);
    const resized = resizeSplit(root, "s1", [1, 3]);
    expect(resized.kind === "split" && resized.sizes).toEqual([25, 75]);
  });

  it("ignores wrong lengths and non-positive or non-finite sizes", () => {
    const root = build([["p1", "row"]]);
    expect(resizeSplit(root, "s1", [100])).toBe(root);
    expect(resizeSplit(root, "s1", [0, 100])).toBe(root);
    expect(resizeSplit(root, "s1", [Number.NaN, 1])).toBe(root);
    expect(resizeSplit(root, "s1", [Number.POSITIVE_INFINITY, 50])).toBe(root);
  });

  it("stays finite for sizes near the largest double", () => {
    const root = build([["p1", "row"]]);
    const resized = resizeSplit(root, "s1", [1e308, 1e308]);
    expect(resized.kind === "split" && resized.sizes).toEqual([50, 50]);
  });

  it("only rebuilds the path to the resized split", () => {
    const root = build([
      ["p1", "row"],
      ["p2", "column"],
    ]);
    const resized = resizeSplit(root, "s2", [30, 70]);
    expect(resized.kind === "split" && resized.children[0]).toBe(
      root.kind === "split" ? root.children[0] : undefined,
    );
  });
});

describe("paneRects and neighbor", () => {
  // ┌────┬────┐
  // │ p1 │ p2 │
  // │    ├────┤
  // │    │ p3 │
  // └────┴────┘
  const root = build([
    ["p1", "row"],
    ["p2", "column"],
  ]);

  it("tiles the unit square", () => {
    const rects = paneRects(root);
    const area = [...rects.values()].reduce((sum, r) => sum + r.width * r.height, 0);
    expect(area).toBeCloseTo(1);
    expect(rects.get("p3")).toEqual({ x: 0.5, y: 0.5, width: 0.5, height: 0.5 });
  });

  it.each<[string, Side, string | undefined]>([
    ["p1", "right", "p2"],
    ["p2", "left", "p1"],
    ["p3", "left", "p1"],
    ["p2", "down", "p3"],
    ["p3", "up", "p2"],
    ["p1", "left", undefined],
    ["p2", "up", undefined],
  ])("from %s going %s reaches %s", (from, side, expected) => {
    expect(neighbor(root, from, side)).toBe(expected);
  });

  it("prefers the candidate with the most overlap", () => {
    // p1 left; right column split 30/70: going right from p1 picks p3 (70%).
    const resized = resizeSplit(root, "s2", [30, 70]);
    expect(neighbor(resized, "p1", "right")).toBe("p3");
  });
});

/** Mulberry32: a tiny seeded PRNG, so failures reproduce. */
function prng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

describe("minSpan", () => {
  it("is 260 px wide and 120 px high for one pane", () => {
    expect(MIN_PANE_WIDTH).toBe(260);
    expect(MIN_PANE_HEIGHT).toBe(120);
    expect(minSpan(pane("a"), "row")).toBe(260);
    expect(minSpan(pane("a"), "column")).toBe(120);
  });

  it("adds panes side by side and their lines, and takes the widest stack", () => {
    // p1 | (p2 over p3) | p4
    const root = build([
      ["p1", "row"],
      ["p2", "column"],
      ["p2", "row"],
    ]);
    // p1 | (p2 | p4) over p3: p1, then a column whose top row holds two panes.
    expect(paneIds(root)).toEqual(["p1", "p2", "p4", "p3"]);
    expect(minSpan(root, "row")).toBe(260 + 4 + (260 + 4 + 260));
    expect(minSpan(root, "column")).toBe(120 + 4 + 120);
  });

  it("needs as much along a split as its children and lines need", () => {
    const root = build([
      ["p1", "column"],
      ["p2", "column"],
    ]);
    expect(minSpan(root, "column")).toBe(3 * 120 + 2 * 4);
    expect(minSpan(root, "row")).toBe(260);
  });
});

describe("random operation sequences", () => {
  it("keep every invariant and the pane set across 2000 sequences", () => {
    const violations: string[] = [];
    for (let seed = 1; seed <= 2000; seed += 1) {
      const random = prng(seed);
      let root: LayoutNode | null = pane("p0");
      const expected = new Set(["p0"]);
      let next = 1;
      for (let step = 0; step < 40 && root; step += 1) {
        const ids = paneIds(root);
        const target = ids[Math.floor(random() * ids.length)] ?? "p0";
        const roll = random();
        if (roll < 0.5 && ids.length < 16) {
          const id = `p${next}`;
          root = splitPane(root, target, random() < 0.5 ? "row" : "column", id, `s${next}`);
          next += 1;
          expected.add(id);
        } else if (roll < 0.85) {
          root = closePane(root, target);
          expected.delete(target);
        } else {
          // Resize a split at any depth.
          const splits: { id: string; count: number }[] = [];
          const collect = (node: LayoutNode) => {
            if (node.kind === "split") {
              splits.push({ id: node.id, count: node.children.length });
              node.children.forEach(collect);
            }
          };
          collect(root);
          const chosen = splits[Math.floor(random() * splits.length)];
          if (chosen) {
            root = resizeSplit(
              root,
              chosen.id,
              Array.from({ length: chosen.count }, () => 0.5 + random() * 9),
            );
          }
        }
        if (root) assertValid(root);
        const actual = root ? paneIds(root) : [];
        expect(new Set(actual)).toEqual(expected);
        expect(actual).toHaveLength(expected.size);
        const area = root
          ? [...paneRects(root).values()].reduce((sum, r) => sum + r.width * r.height, 0)
          : 1;
        expect(area).toBeCloseTo(1, 9);
        if (root) violations.push(...neighborViolations(root));
        if (root) violations.push(...spanViolations(root));
      }
    }
    expect(violations).toEqual([]);
    // A shared CI runner under load needs more than the default 5 s.
  }, 30_000);
});

/**
 * minSpan against the panes a straight line crosses: along each direction it
 * needs at least the minimum of every pane one line crosses, plus the lines
 * between them, and the same tree with other sizes needs the same.
 */
function spanViolations(root: LayoutNode): string[] {
  const found: string[] = [];
  const rects = [...paneRects(root).values()];
  const along: [Direction, number][] = [
    ["row", MIN_PANE_WIDTH],
    ["column", MIN_PANE_HEIGHT],
  ];
  for (const [direction, min] of along) {
    // A line along `direction` through the middle of each pane.
    let crossed = 0;
    for (const at of rects) {
      const middle = direction === "row" ? at.y + at.height / 2 : at.x + at.width / 2;
      const count = rects.filter((r) =>
        direction === "row"
          ? r.y < middle && middle < r.y + r.height
          : r.x < middle && middle < r.x + r.width,
      ).length;
      crossed = Math.max(crossed, count);
    }
    const span = minSpan(root, direction);
    if (span < min * crossed + (crossed - 1)) {
      found.push(`${direction}: ${String(span)} < ${String(crossed)} panes`);
    }
    if (minSpan(balanced(root), direction) !== span) found.push(`${direction}: balanced differs`);
  }
  return found;
}

const SIDES = ["left", "right", "up", "down"] as const;

function onBorder(r: { x: number; y: number; width: number; height: number }, side: Side): boolean {
  const eps = 1e-9;
  const border: Record<Side, boolean> = {
    left: r.x < eps,
    right: r.x + r.width > 1 - eps,
    up: r.y < eps,
    down: r.y + r.height > 1 - eps,
  };
  return border[side];
}

/**
 * Every neighbour lies on the requested side with no gap, and one is found
 * exactly when the pane's edge is not on the window border. Returns the
 * violations so the property test asserts once instead of millions of times.
 */
function neighborViolations(root: LayoutNode): string[] {
  const rects = paneRects(root);
  const found: string[] = [];
  for (const [id, r] of rects) {
    for (const side of SIDES) {
      const next = neighbor(root, id, side);
      if ((next === undefined) !== onBorder(r, side)) {
        found.push(`${id} ${side}: neighbour ${String(next)} but border ${onBorder(r, side)}`);
        continue;
      }
      const n = next ? rects.get(next) : undefined;
      if (!n) continue;
      const gaps: Record<Side, number> = {
        left: r.x - (n.x + n.width),
        right: n.x - (r.x + r.width),
        up: r.y - (n.y + n.height),
        down: n.y - (r.y + r.height),
      };
      if (Math.abs(gaps[side]) >= 1e-9) found.push(`${id} ${side}: gap ${gaps[side]} to ${next}`);
    }
  }
  return found;
}

describe("balanced", () => {
  it("gives every child of every split the same share", () => {
    let root = pane("a");
    root = splitPane(root, "a", "row", "b", "s1");
    root = splitPane(root, "b", "row", "c", "s2");
    root = splitPane(root, "a", "column", "d", "s3");
    const even = balanced(root);
    assertValid(even);
    const rects = paneRects(even);
    expect(rects.get("b")?.width).toBeCloseTo(rects.get("c")?.width ?? 0);
    expect(rects.get("a")?.height).toBeCloseTo(0.5);
    expect(rects.get("b")?.width).toBeCloseTo(1 / 3);
    expect(paneIds(even)).toEqual(paneIds(root));
  });
});

describe("swapPanes", () => {
  it("puts two panes in each other's place and keeps the shape and sizes", () => {
    const root = resizeSplit(
      build([
        ["p1", "row"],
        ["p2", "column"],
      ]),
      "s1",
      [30, 70],
    );
    const swapped = swapPanes(root, "p1", "p3");
    assertValid(swapped);
    expect(paneIds(swapped)).toEqual(["p3", "p2", "p1"]);
    expect(swapped.kind === "split" && swapped.sizes).toEqual(root.kind === "split" && root.sizes);
    expect(swapPanes(swapped, "p1", "p3")).toEqual(root);
  });

  it("leaves the tree alone for a missing pane or the same pane twice", () => {
    const root = build([["p1", "row"]]);
    expect(swapPanes(root, "p1", "nope")).toBe(root);
    expect(swapPanes(root, "p1", "p1")).toBe(root);
  });
});

describe("flipSplit", () => {
  it("turns side by side panes into stacked ones and back, as Change split layout does", () => {
    const root = build([["p1", "row"]]);
    const stacked = flipSplit(root, "p2");
    assertValid(stacked);
    expect(stacked.kind === "split" && stacked.direction).toBe("column");
    expect(paneIds(stacked)).toEqual(["p1", "p2"]);
    expect(flipSplit(stacked, "p1")).toEqual(root);
  });

  it("turns only the split that holds the pane, joining its parent when they now agree", () => {
    // p1 | (p2 over p3): turning p3's split makes p1 | p2 | p3.
    const root = build([
      ["p1", "row"],
      ["p2", "column"],
    ]);
    const flat = flipSplit(root, "p3");
    assertValid(flat);
    expect(flat.kind === "split" && flat.direction).toBe("row");
    expect(flat.kind === "split" && flat.children.map((c) => c.kind)).toEqual([
      "pane",
      "pane",
      "pane",
    ]);
    expect(paneIds(flat)).toEqual(["p1", "p2", "p3"]);
  });

  it("leaves a single pane and a missing pane alone", () => {
    const one = pane("p1");
    expect(flipSplit(one, "p1")).toBe(one);
    const root = build([["p1", "row"]]);
    expect(flipSplit(root, "nope")).toBe(root);
  });
});

/** A fresh id maker: g0, g1, ... */
function idMaker() {
  let next = 0;
  return () => `g${String(next++)}`;
}

describe("pane layouts", () => {
  const four = build([
    ["p1", "row"],
    ["p2", "column"],
    ["p3", "row"],
  ]);
  const shape = (node: LayoutNode): unknown =>
    node.kind === "pane" ? node.id : { [node.direction]: node.children.map(shape) };

  it("arranges every pane, in reading order, as each choice of the menu", () => {
    expect(shape(arrange(four, "cols", idMaker()))).toEqual({ row: ["p1", "p2", "p3", "p4"] });
    expect(shape(arrange(four, "rows", idMaker()))).toEqual({ column: ["p1", "p2", "p3", "p4"] });
    expect(shape(arrange(four, "grid", idMaker()))).toEqual({
      column: [{ row: ["p1", "p2"] }, { row: ["p3", "p4"] }],
    });
    const main = arrange(four, "main", idMaker());
    expect(shape(main)).toEqual({ row: ["p1", { column: ["p2", "p3", "p4"] }] });
    expect(main.kind === "split" && main.sizes).toEqual([MAIN_SHARE, 100 - MAIN_SHARE]);
    for (const choice of ["cols", "rows", "grid", "main"] as const) {
      assertValid(arrange(four, choice, idMaker()));
    }
  });

  it("fills a grid's last row with what is left, and keeps a tree the choice does not fit", () => {
    const three = build([
      ["p1", "row"],
      ["p2", "row"],
    ]);
    expect(shape(arrange(three, "grid", idMaker()))).toEqual({
      column: [{ row: ["p1", "p2"] }, "p3"],
    });
    const two = build([["p1", "row"]]);
    expect(arrange(two, "grid", idMaker())).toBe(two);
    expect(layoutReason("grid", 2)).toBe("Needs 3 or more panes");
    expect(layoutReason("main", 3)).toBeUndefined();
    expect(layoutReason("cols", 1)).toBe("Needs 2 or more panes");
    expect(layoutReason("single", 1)).toBeUndefined();
  });

  it("names the choice a tree shows, and Single while maximised", () => {
    expect(layoutChoiceOf(pane("p1"))).toBe("single");
    expect(layoutChoiceOf(four, true)).toBe("single");
    for (const choice of ["cols", "rows", "grid", "main"] as const) {
      expect(layoutChoiceOf(resizeSplit(arrange(four, choice, idMaker()), "g0", [30, 70]))).toBe(
        choice,
      );
    }
    // p1 | (p2 over (p3 | p4)) is no choice of the menu.
    expect(layoutChoiceOf(four)).toBeUndefined();
  });

  it("steps through the layouts that fit, then around", () => {
    const two = build([["p1", "row"]]);
    expect(nextLayout(two)).toBe("rows");
    expect(nextLayout(arrange(two, "rows", idMaker()))).toBe("cols");
    expect(nextLayout(arrange(four, "grid", idMaker()))).toBe("main");
    expect(nextLayout(arrange(four, "main", idMaker()))).toBe("cols");
    expect(nextLayout(four)).toBe("cols");
    expect(nextLayout(pane("p1"))).toBeUndefined();
  });
});
