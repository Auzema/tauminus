// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { ForegroundView } from "@/ipc/sessions.ts";
import { FOREGROUND_SCENARIOS, type ForegroundScenario, READ_MS } from "./foreground-traces.ts";

/** Probes after a submit or an attach, and the confirming read's delay (#1042). */
const PROBES = [150, 550, 1300, 2000];
const CONFIRM_AFTER = 350;

interface Mark {
  agent: string;
  stale: boolean;
}

/**
 * A small observer on the epic's schedule, to check that the traces catch
 * what they claim to. An attach or a submit starts a burst of probes and
 * cancels the previous burst's probes that have not run yet. A first agent
 * sample is confirmed by a second read; an idle read ends the mark; a
 * failed read keeps it, stale. A reset or a replacement starts a new
 * generation, and the correct observer drops any read issued under an older
 * one. `applyStale` turns that check off.
 */
async function runPlanned(
  scenario: ForegroundScenario,
  applyStale: boolean,
): Promise<(at: number) => Mark | null> {
  const start = Date.now();
  const now = () => Date.now() - start;
  let session: number | undefined;
  let generation = 0;
  let mark: Mark | null = null;
  let pending: string | null = null;
  const history: [number, Mark | null][] = [];
  const record = () => history.push([now(), mark && { ...mark }]);
  const readOf = (id: number, at: number): ForegroundView | "fail" =>
    scenario.world.find((s) => s.session === id && s.from <= at && (s.to ?? Infinity) > at)
      ?.read ?? { running: false, agent: null };
  const delayAt = (at: number) =>
    scenario.slowReads?.find((w) => w.from <= at && w.to > at)?.ms ?? READ_MS;

  const probe = (issued: number, confirms: string | null) => {
    if (session === undefined) return;
    const at = now();
    const found = readOf(session, at);
    setTimeout(() => {
      if (!applyStale && issued !== generation) return;
      if (found === "fail") {
        if (mark) mark.stale = true;
      } else if (found.agent === null) {
        mark = null;
        pending = null;
      } else if (mark?.agent === found.agent) {
        mark.stale = false;
      } else if (confirms === found.agent || pending === found.agent) {
        mark = { agent: found.agent, stale: false };
        pending = null;
      } else {
        pending = found.agent;
        const agent = found.agent;
        setTimeout(() => probe(issued, agent), CONFIRM_AFTER - READ_MS);
      }
      record();
    }, delayAt(at));
  };
  let burst: ReturnType<typeof setTimeout>[] = [];
  const schedule = () => {
    // A new burst replaces the previous one's probes that have not run yet
    // (#1042 coalesces these signals); a pending confirming read stays.
    for (const timer of burst) clearTimeout(timer);
    const issued = generation;
    burst = PROBES.map((offset) => setTimeout(() => probe(issued, null), offset));
  };
  const reset = () => {
    generation++;
    mark = null;
    pending = null;
    record();
  };
  for (const event of scenario.events) {
    setTimeout(() => {
      switch (event.kind) {
        case "attach":
          session = event.session;
          schedule();
          break;
        case "submit":
          schedule();
          break;
        case "exit":
        case "lost":
          session = undefined;
          reset();
          break;
        case "replace":
          reset();
          session = event.session;
          break;
      }
    }, event.at);
  }
  const end = Math.max(...scenario.expected.map((c) => c.at)) + 1;
  await vi.advanceTimersByTimeAsync(end);
  return (at) => {
    let shown: Mark | null = null;
    for (const [t, m] of history) if (t <= at) shown = m;
    return shown;
  };
}

/** The checkpoints a run misses, by time. */
function misses(scenario: ForegroundScenario, shown: (at: number) => Mark | null): number[] {
  return scenario.expected
    .filter((c) => {
      const mark = shown(c.at);
      if ((mark?.agent ?? null) !== c.agent) return true;
      return c.stale !== undefined && mark?.stale !== c.stale;
    })
    .map((c) => c.at);
}

const scenario = (name: string): ForegroundScenario => {
  const found = FOREGROUND_SCENARIOS.find((s) => s.name === name);
  if (!found) throw new Error(`no scenario ${name}`);
  return found;
};

describe("the traces under the epic's planned schedule (#1087)", () => {
  beforeEach(() => {
    vi.useFakeTimers({ now: 0 });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it.each(["read failure", "late read after reset", "out-of-order read"])(
    "%s: an observer that drops stale reads meets every checkpoint",
    async (name) => {
      const s = scenario(name);
      expect(misses(s, await runPlanned(s, false))).toEqual([]);
    },
  );

  it.each([
    // The stale mark stays: nothing reads again after the exit.
    ["late read after reset", [2050, 6000]],
    // The new shell's idle read at 2500 ms clears it again before 2600.
    ["out-of-order read", [2300]],
  ] as const)(
    "%s: an observer that applies the slow confirming read misses %j",
    async (name, missed) => {
      const s = scenario(name);
      expect(misses(s, await runPlanned(s, true))).toEqual(missed);
    },
  );

  it("read failure: an observer that never marks a failed read stale misses 4300", async () => {
    const s = scenario("read failure");
    const shown = await runPlanned(s, false);
    const neverStale = (at: number) => {
      const mark = shown(at);
      return mark && { ...mark, stale: false };
    };
    expect(misses(s, neverStale)).toEqual([4300]);
  });
});
