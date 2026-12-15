// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { BlockTracker, type LineMarker, lastLine, placeOf, runTime } from "./command-blocks.ts";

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

  it("keeps a failed status", () => {
    const { state, tracker } = screen();
    state.typed = "make";
    tracker.handle("A", undefined);
    tracker.handle("B", undefined);
    tracker.handle("C", undefined);
    state.line = 2;
    tracker.handle("D;2", undefined);
    expect(tracker.blocks[0]).toMatchObject({ exit: 2 });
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

  it("forgets the blocks a cleared screen erased, and the command that cleared it", () => {
    const { state, tracker, markers } = screen();
    state.typed = "x";
    const run = (from: number, code: string) => {
      state.line = from;
      tracker.handle("A", undefined);
      tracker.handle("B", undefined);
      tracker.handle("C", undefined);
      state.line = from + 1;
      tracker.handle(code, undefined);
    };
    run(0, "D;0");
    run(1, "D;0");
    // `clear` starts on line 2; the screen shown starts on line 1.
    state.line = 2;
    tracker.handle("A", undefined);
    tracker.handle("B", undefined);
    state.typed = "clear";
    tracker.handle("C", undefined);
    expect(tracker.erased((_first, last) => last >= 1, 2)).toBe(true);
    expect(tracker.blocks.map((b) => b.command.line)).toEqual([0]);
    state.line = 3;
    expect(tracker.handle("D;0", undefined)).toBe(false);
    expect(tracker.blocks).toHaveLength(1);
    expect(markers.filter((m) => !m.isDisposed).map((m) => m.line)).toEqual([0, 0, 1]);
    expect(tracker.erased((_first, last) => last >= 5, 3)).toBe(false);
  });

  it("drops a running command whose output, not its command, is on the erased screen", () => {
    const { state, tracker } = screen();
    state.typed = "seq";
    tracker.handle("A", undefined);
    tracker.handle("B", undefined);
    tracker.handle("C", undefined);
    // Its command line went up into the history; its output reaches line 40.
    expect(tracker.erased(fromLine30, 40)).toBe(true);
    state.line = 41;
    expect(tracker.handle("D;0", undefined)).toBe(false);
    expect(tracker.blocks).toHaveLength(0);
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

  it("names the full output the backend numbered for the command", () => {
    const { state, tracker } = screen();
    for (const [typed, key] of [
      ["make", "1:1"],
      ["ls", undefined],
    ] as const) {
      tracker.handle("A", undefined);
      tracker.handle("B", undefined);
      state.typed = typed;
      state.line += 1;
      tracker.handle("C", undefined, key);
      state.line += 1;
      tracker.handle("D;0", undefined);
    }
    expect(tracker.blocks.map((block) => block.outputKey)).toEqual(["1:1", undefined]);
  });
});

describe("a block's header", () => {
  it("shows run times as the reference does", () => {
    expect(runTime(70)).toBe("0.07s");
    expect(runTime(1400)).toBe("1.4s");
    expect(runTime(125_000)).toBe("2m 05s");
  });

  it("carries a rounded-up run time into the next unit", () => {
    expect(runTime(994)).toBe("0.99s");
    expect(runTime(995)).toBe("1.0s");
    expect(runTime(59_949)).toBe("59.9s");
    expect(runTime(59_950)).toBe("1m 00s");
    expect(runTime(119_499)).toBe("1m 59s");
    expect(runTime(119_500)).toBe("2m 00s");
  });

  it("names a folder under home with ~", () => {
    expect(placeOf("/home/me/src", "/home/me")).toBe("~/src");
    expect(placeOf("/srv", "/home/me")).toBe("/srv");
    expect(placeOf(undefined)).toBe("");
    expect(placeOf("/C:/work/app")).toBe("C:\\work\\app");
  });
});

/** An erase of the screen that shows lines 30 on. */
function fromLine30(_first: number, last: number): boolean {
  return last >= 30;
}
