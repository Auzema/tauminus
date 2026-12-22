// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ForegroundView } from "@/ipc/sessions.ts";
import { FOREGROUND_SCENARIOS, type ForegroundScenario, READ_MS } from "./foreground-traces.ts";
import { FIRST_LOOK_MS, ForegroundWatch, RUNNING_LOOK_MS } from "./foreground.ts";

describe("ForegroundWatch", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("reads only after Enter, then while something runs, and drops the mark when it exits", async () => {
    let state: ForegroundView = { running: false, agent: null };
    const read = vi.fn<() => Promise<ForegroundView>>(() => Promise.resolve(state));
    const changed = vi.fn<() => void>();
    const watch = new ForegroundWatch(read, changed);
    // An idle shell is never read.
    await vi.advanceTimersByTimeAsync(RUNNING_LOOK_MS * 3);
    expect(read).not.toHaveBeenCalled();

    state = { running: true, agent: null };
    watch.poke();
    await vi.advanceTimersByTimeAsync(FIRST_LOOK_MS);
    expect(read).toHaveBeenCalledTimes(1);
    expect(watch.agent).toBeUndefined();
    expect(changed).not.toHaveBeenCalled();

    state = { running: true, agent: "claude-code" };
    await vi.advanceTimersByTimeAsync(RUNNING_LOOK_MS);
    expect(watch.agent).toBe("Claude Code");
    expect(changed).toHaveBeenCalledTimes(1);

    await vi.advanceTimersByTimeAsync(RUNNING_LOOK_MS);
    expect(read).toHaveBeenCalledTimes(3);
    expect(changed).toHaveBeenCalledTimes(1);

    state = { running: false, agent: null };
    await vi.advanceTimersByTimeAsync(RUNNING_LOOK_MS);
    expect(watch.agent).toBeUndefined();
    expect(changed).toHaveBeenCalledTimes(2);
    // Nothing runs: the watch stops reading.
    await vi.advanceTimersByTimeAsync(RUNNING_LOOK_MS * 3);
    expect(read).toHaveBeenCalledTimes(4);
  });

  it("treats a failed read as nothing running, and stops after reset or dispose", async () => {
    const read = vi.fn<() => Promise<ForegroundView>>().mockRejectedValue(new Error("ended"));
    const watch = new ForegroundWatch(read, () => {});
    watch.poke();
    await vi.advanceTimersByTimeAsync(FIRST_LOOK_MS);
    expect(watch.agent).toBeUndefined();

    read.mockResolvedValue({ running: true, agent: "codex" });
    watch.poke();
    await vi.advanceTimersByTimeAsync(FIRST_LOOK_MS);
    expect(watch.agent).toBe("Codex");
    watch.reset();
    expect(watch.agent).toBeUndefined();
    watch.poke();
    watch.dispose();
    await vi.advanceTimersByTimeAsync(RUNNING_LOOK_MS * 2);
    expect(read).toHaveBeenCalledTimes(2);
  });
});

/** The legacy watch's names back to catalog ids, to compare with the traces. */
const CATALOG_IDS: Record<string, string> = { "Claude Code": "claude-code", Codex: "codex" };

type Transition = readonly [at: number, agent: string | null];

/**
 * Drives a `ForegroundWatch` through a scenario the way `TerminalController`
 * does today: Enter pokes it, an ended or lost session resets it, and a read
 * asks whichever session the pane holds when the read starts. Returns every
 * change of the mark, by time.
 */
async function runLegacy(scenario: ForegroundScenario): Promise<Transition[]> {
  const start = Date.now();
  const now = () => Date.now() - start;
  let session: number | undefined;
  const transitions: Transition[] = [];
  const readOf = (id: number, at: number): ForegroundView | "fail" =>
    scenario.world.find((s) => s.session === id && s.from <= at && (s.to ?? Infinity) > at)
      ?.read ?? { running: false, agent: null };
  const delayAt = (at: number) =>
    scenario.slowReads?.find((w) => w.from <= at && w.to > at)?.ms ?? READ_MS;
  const read = (): Promise<ForegroundView> => {
    // The controller resolves idle when the pane holds no session.
    if (session === undefined) return Promise.resolve({ running: false, agent: null });
    const at = now();
    const found = readOf(session, at);
    return new Promise((resolve, reject) => {
      setTimeout(() => {
        if (found === "fail") reject(new Error("probe failed"));
        else resolve(found);
      }, delayAt(at));
    });
  };
  const watch = new ForegroundWatch(read, () => {
    const agent = watch.agent === undefined ? null : (CATALOG_IDS[watch.agent] ?? watch.agent);
    transitions.push([now(), agent]);
  });
  for (const event of scenario.events) {
    setTimeout(() => {
      switch (event.kind) {
        case "attach":
          session = event.session;
          break;
        case "submit":
          watch.poke();
          break;
        case "exit":
        case "lost":
          session = undefined;
          watch.reset();
          break;
        case "replace":
          session = undefined;
          watch.reset();
          session = event.session;
          break;
      }
    }, event.at);
  }
  const end = Math.max(...scenario.expected.map((c) => c.at)) + 1;
  await vi.advanceTimersByTimeAsync(end);
  watch.dispose();
  return transitions;
}

/** The mark a timeline shows at `at`. */
function shownAt(timeline: readonly Transition[], at: number): string | null {
  let shown: string | null = null;
  for (const [t, agent] of timeline) if (t <= at) shown = agent;
  return shown;
}

/**
 * What the legacy watch shows for each scenario, recorded on main bb01295
 * for #1044 and again for #1087 after the late-read scenarios moved: every change of its mark, and the checkpoints of the observer
 * trace it misses. The misses are the failures #1046 and #1047 fix: an idle
 * first read stops detection (slow start, run replacement), one failed read
 * drops the mark and stops reading (read failure), a read that resolves
 * after a reset or a rebind restores a mark (late read, out-of-order read),
 * and nothing reads on attach or after a reconnect.
 */
const LEGACY_BASELINE: Record<string, { timeline: Transition[]; misses: number[] }> = {
  "slow start": { timeline: [], misses: [4000, 9000] },
  "read failure": {
    timeline: [
      [910, "claude-code"],
      [4210, null],
    ],
    misses: [4300, 9000],
  },
  "late read after reset": {
    timeline: [
      [1900, "codex"],
      [4900, null],
    ],
    misses: [2050],
  },
  attach: { timeline: [], misses: [3000, 9000] },
  "run replacement": {
    timeline: [
      [910, "claude-code"],
      [6930, null],
    ],
    misses: [12100],
  },
  reconnect: {
    timeline: [
      [910, "claude-code"],
      [2000, null],
    ],
    misses: [3000, 7100],
  },
  "out-of-order read": {
    timeline: [
      [2500, "claude-code"],
      [2810, "codex"],
    ],
    misses: [2600],
  },
};

describe("ForegroundWatch characterization against the observer traces (#1044)", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: 0 });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("has a recorded baseline for every scenario", () => {
    expect(Object.keys(LEGACY_BASELINE).toSorted()).toEqual(
      FOREGROUND_SCENARIOS.map((s) => s.name).toSorted(),
    );
  });

  it.each(FOREGROUND_SCENARIOS.map((s) => [s.name, s] as const))(
    "%s: shows the recorded marks and misses the recorded checkpoints",
    async (name, scenario) => {
      const baseline = LEGACY_BASELINE[name];
      const timeline = await runLegacy(scenario);
      expect(timeline).toEqual(baseline?.timeline);
      // The legacy watch has no stale mark, so only the agent is compared.
      const misses = scenario.expected
        .filter((c) => shownAt(timeline, c.at) !== c.agent)
        .map((c) => c.at);
      expect(misses).toEqual(baseline?.misses);
    },
  );
});
