// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { MakeRunner } from "@/features/terminal/find-session.ts";
import {
  FinderCore,
  type FromFinder,
  type ToFinder,
} from "@/features/terminal/find-worker-core.ts";

import { type FoundTerminal, OutputFind } from "./output-find.ts";

/** A terminal of one-row lines, as many columns as its longest. */
function terminal(rows: string[]): FoundTerminal & { selected: number[] | undefined } {
  const cols = Math.max(...rows.map((row) => row.length), 1);
  const line = (text: string) => ({
    isWrapped: false,
    length: cols,
    translateToString: (trimRight?: boolean) => (trimRight ? text.trimEnd() : text.padEnd(cols)),
    getCell: (x: number) => ({ getChars: () => text[x] ?? "", getWidth: () => 1 }),
  });
  const term = {
    cols,
    rows: rows.length,
    selected: undefined as number[] | undefined,
    buffer: {
      active: {
        type: "normal" as const,
        length: rows.length,
        baseY: 0,
        cursorY: 0,
        viewportY: 0,
        getLine: (y: number) => (rows[y] === undefined ? undefined : line(rows[y])),
      },
    },
    select(column: number, row: number, length: number) {
      term.selected = [column, row, length];
    },
    scrollToLine() {},
  };
  return term;
}

/** The worker's code in this thread; answers wait until `release` when held. */
function inThread(held = false) {
  const core = new FinderCore();
  const posted: ToFinder[] = [];
  const waiting: (() => void)[] = [];
  const make: MakeRunner = (reply: (message: FromFinder) => void) => ({
    post: (message) => {
      posted.push(message);
      const answer = () => core.handle(message, reply);
      if (held && message.type === "search") waiting.push(answer);
      else answer();
    },
    terminate: () => {},
  });
  const release = () => {
    for (const answer of waiting.splice(0)) answer();
  };
  return { make, posted, release };
}

describe("find in a kept output's part", () => {
  it("steps through matches and says when it came round", async () => {
    const runner = inThread();
    const find = new OutputFind({ runner: runner.make });
    const term = terminal(["needle one", "two needle"]);
    const first = await find.find(term, "NEEDLE", undefined, false);
    expect(first).toMatchObject({ hit: { line: 0, start: 0 }, wrapped: false });
    const second = await find.find(term, "needle", { line: 0, start: 0 }, false);
    expect(second).toMatchObject({ hit: { line: 1, start: 4 }, wrapped: false });
    const round = await find.find(term, "needle", { line: 1, start: 4 }, false);
    expect(round).toMatchObject({ hit: { line: 0, start: 0 }, wrapped: true });
    const back = await find.find(term, "needle", { line: 0, start: 0 }, true);
    expect(back).toMatchObject({ hit: { line: 1, start: 4 }, wrapped: true });
    expect(await find.find(term, "absent", undefined, false)).toBeUndefined();
    // The part was read and sent to the worker once.
    expect(runner.posted.filter((message) => message.type === "sync")).toHaveLength(1);
  });

  it("drops an answer for a part drawn over before it came", async () => {
    const runner = inThread(true);
    const find = new OutputFind({ runner: runner.make });
    const term = terminal(["needle"]);
    const pending = find.find(term, "needle", undefined, false);
    // Another part is drawn while the worker searches the old one.
    find.drawn();
    runner.release();
    expect(await pending).toBe("stale");
    // The next search reads the new part again.
    const next = find.find(term, "needle", undefined, false);
    runner.release();
    expect(await next).toMatchObject({ hit: { line: 0 } });
    expect(runner.posted.filter((message) => message.type === "sync")).toHaveLength(2);
  });

  it("says when the worker takes too long, and starts another", async () => {
    const runner = inThread(true);
    const find = new OutputFind({ runner: runner.make, deadlineMs: 10 });
    const term = terminal(["needle"]);
    expect(await find.find(term, "needle", undefined, false)).toBe("failed");
    const next = find.find(term, "needle", undefined, false);
    runner.release();
    expect(await next).toMatchObject({ hit: { line: 0 } });
  });
});
