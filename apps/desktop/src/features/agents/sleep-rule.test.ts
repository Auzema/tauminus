// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { type SleepCandidate, sleepRefusal } from "./sleep-rule.ts";

const AFTER = 15 * 60_000;

/** A hidden, finished, resumable agent of this device, quiet for longer than the interval. */
const asleep: SleepCandidate = {
  plainAgent: true,
  running: true,
  resumable: true,
  visible: false,
  controlledElsewhere: false,
  asking: false,
  row: { activity: "idle", result: "completed", stale: false },
  quietMs: AFTER,
};

describe("sleepRefusal (spec 10-R10)", () => {
  it("sleeps a hidden finished agent after the interval, and a cancelled one", () => {
    expect(sleepRefusal(asleep, AFTER)).toBeUndefined();
    const cancelled: SleepCandidate = {
      ...asleep,
      row: { activity: "idle", result: "cancelled", stale: false },
    };
    expect(sleepRefusal(cancelled, AFTER)).toBeUndefined();
  });

  it.each<[string, Partial<SleepCandidate>, ReturnType<typeof sleepRefusal>]>([
    ["a shell or runtime pane", { plainAgent: false }, "notPlainAgent"],
    ["an agent whose process ended", { running: false }, "notRunning"],
    ["an agent without a resumable conversation", { resumable: false }, "notResumable"],
    ["an agent on screen", { visible: true }, "visible"],
    [
      "an agent controlled from another device",
      { controlledElsewhere: true },
      "controlledElsewhere",
    ],
    ["a pane asking a question", { asking: true }, "needsInput"],
    [
      "an agent in Needs input",
      { row: { activity: "needsInput", result: "completed", stale: false } },
      "needsInput",
    ],
    [
      "a working agent",
      { row: { activity: "working", result: null, stale: false } },
      "notFinished",
    ],
    [
      "a starting agent",
      { row: { activity: "starting", result: null, stale: false } },
      "notFinished",
    ],
    [
      "an agent being cancelled",
      { row: { activity: "idle", result: "completed", stale: false, cancelling: true } },
      "notFinished",
    ],
    [
      "an idle agent whose last turn failed",
      { row: { activity: "idle", result: "failed", stale: false } },
      "notFinished",
    ],
    [
      "an idle agent with no result",
      { row: { activity: "idle", result: null, stale: false } },
      "notFinished",
    ],
    [
      "an unknown status",
      { row: { activity: "unknown", result: null, stale: false } },
      "notFinished",
    ],
    [
      "a status that may be stale",
      { row: { activity: "idle", result: "completed", stale: true } },
      "notFinished",
    ],
    ["an agent without a row", { row: undefined }, "notFinished"],
    ["an agent quiet for less than the interval", { quietMs: AFTER - 1 }, "recent"],
  ])("keeps %s awake", (_, change, refusal) => {
    expect(sleepRefusal({ ...asleep, ...change }, AFTER)).toBe(refusal);
  });

  it("checks being on screen before the agent's status", () => {
    const shown: SleepCandidate = {
      ...asleep,
      visible: true,
      row: { activity: "needsInput", result: null, stale: false },
    };
    expect(sleepRefusal(shown, AFTER)).toBe("visible");
  });
});
