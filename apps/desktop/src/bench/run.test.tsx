// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Terminal } from "@xterm/xterm";
import { expect, it } from "vitest";
import { probe, scenario } from "./run.ts";

it.each([
  ["x", true],
  ["!", false],
] as const)("times only the echoed probe character (%s)", async (reply, matches) => {
  const host = document.createElement("div");
  document.body.append(host);
  const term = new Terminal({ cols: 40, rows: 8, allowProposedApi: true });
  try {
    term.open(host);
    await new Promise<void>((resolve) => term.write("ready> ", resolve));
    term.onData((data) => {
      if (data === "x") term.write(reply);
    });
    const latency = await probe(term);
    expect(term.buffer.active.getLine(0)?.translateToString(true)).toBe("ready> " + reply);
    expect(latency < 1990).toBe(matches);
  } finally {
    term.dispose();
    host.remove();
  }
});

const stall = () => {
  const until = performance.now() + 180;
  while (performance.now() < until) {
    /* block the frame as a synchronous render would */
  }
};

it.each(["start", "end"])(
  "counts a stalled frame at the %s of a measured scenario",
  async (boundary) => {
    let polls = 0;
    let completedAt = 0;
    const result = await scenario(
      "frame boundary fixture",
      undefined,
      undefined,
      () => {
        if (boundary === "start") stall();
      },
      () => {
        polls += 1;
        if (polls < 4) return false;
        if (boundary === "end") stall();
        completedAt = performance.timeOrigin + performance.now();
        return true;
      },
      2000,
    );
    expect(result.completed).toBe(true);
    expect(result.endedAt).toBeGreaterThanOrEqual(completedAt);
    expect(result.maxGapMs).toBeGreaterThan(140);
    expect(result.droppedShare).toBeGreaterThan(0.05);
  },
);
