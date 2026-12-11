// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { BlockTracker, type LineMarker, lastLine } from "./command-blocks.ts";

/** A screen whose cursor the test moves; markers stay on their line. */
function screen() {
  const state = { line: 0, x: 0, time: 0, typed: "" };
  const markers: LineMarker[] = [];
  const tracker = new BlockTracker(
    {
      mark: () => {
        const marker = { line: state.line, isDisposed: false, dispose: () => {} };
        marker.dispose = () => {
          marker.isDisposed = true;
        };
        markers.push(marker);
        return marker;
      },
      cursorX: () => state.x,
      now: () => state.time,
      commandText: () => state.typed,
    },
    2,
  );
  return { state, tracker, markers };
}

describe("BlockTracker", () => {
  it("makes a block from a marked prompt, its output and its end", () => {
    const { state, tracker } = screen();
    tracker.handle("A", "/home/me");
    state.x = 4;
    tracker.handle("B", "/home/me");
    state.typed = "ls";
    state.line = 1;
    state.x = 0;
    state.time = 100;
    tracker.handle("C", undefined);
    expect(tracker.running).toBe(true);
    state.line = 3;
    state.time = 170;
    expect(tracker.handle("D;0", undefined)).toBe(true);
    const [block] = tracker.blocks;
    expect(block).toMatchObject({ commandX: 4, folder: "/home/me", ms: 70, exit: 0 });
    expect(block?.command.line).toBe(0);
    expect(lastLine(block!)).toBe(2);
    expect(tracker.at(1)).toBe(block);
    expect(tracker.at(3)).toBeUndefined();
    expect(tracker.running).toBe(false);
  });

  it("makes none for an empty Enter, a B without its A, or a lone D", () => {
    const { state, tracker, markers } = screen();
    tracker.handle("A", undefined);
    tracker.handle("B", undefined);
    state.typed = "  ";
    expect(tracker.handle("D;0", undefined)).toBe(false);
    tracker.handle("B", undefined);
    expect(tracker.handle("D", undefined)).toBe(false);
    expect(tracker.blocks).toEqual([]);
    expect(markers.every((m) => m.isDisposed)).toBe(true);
  });

  it("keeps the command the input sent, and a failed status", () => {
    const { state, tracker } = screen();
    tracker.handle("A", undefined);
    tracker.handle("B", undefined);
    tracker.submitted("make \\\n  all");
    tracker.handle("C", undefined);
    state.line = 2;
    tracker.handle("D;2", undefined);
    expect(tracker.blocks[0]).toMatchObject({ sent: "make \\\n  all", exit: 2 });
  });

  it("keeps the newest blocks and forgets those the scrollback dropped", () => {
    const { state, tracker } = screen();
    state.typed = "x";
    for (let i = 0; i < 3; i += 1) {
      state.line = i * 2;
      tracker.handle("A", undefined);
      tracker.handle("B", undefined);
      tracker.handle("C", undefined);
      state.line += 1;
      tracker.handle("D;0", undefined);
    }
    expect(tracker.blocks.map((b) => b.id)).toEqual([2, 3]);
    tracker.blocks[0]?.command.dispose();
    expect(tracker.blocks.map((b) => b.id)).toEqual([3]);
  });

  it("ends a command at the next prompt for a shell that sends no D", () => {
    const { state, tracker } = screen();
    state.typed = "ls";
    tracker.handle("A", undefined);
    tracker.handle("B", undefined);
    state.line = 1;
    tracker.handle("C", undefined);
    state.line = 3;
    expect(tracker.handle("A", undefined)).toBe(true);
    expect(tracker.blocks[0]).toMatchObject({ exit: undefined });
    expect(lastLine(tracker.blocks[0]!)).toBe(2);
    // An empty Enter (B, then A without C) makes none.
    tracker.handle("B", undefined);
    expect(tracker.handle("A", undefined)).toBe(false);
    expect(tracker.blocks).toHaveLength(1);
  });

  it("treats a secondary prompt as the same command", () => {
    const { tracker } = screen();
    tracker.handle("A;k=s", undefined);
    tracker.handle("B", undefined);
    expect(tracker.running).toBe(false);
    expect(tracker.blocks).toEqual([]);
  });
});
