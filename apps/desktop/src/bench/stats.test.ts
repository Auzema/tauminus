// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { FRAME_MS, FrameCounter, summarize, summarizeProbes, toHex } from "./stats.ts";

describe("FrameCounter", () => {
  it.each([0, 1])(
    "counts %i omitted callbacks when 59.94 Hz drifts across a rounded half-slot",
    (omitted) => {
      const counter = new FrameCounter();
      counter.tick(0);
      for (let i = 1; i <= 3600; i++) {
        if (omitted && i === 1800) continue;
        // The first 500 periods are 1001/60 ms. Subsequent periods are 1000/60 ms.
        counter.tick(Math.round((i * 1000 + Math.min(i, 500)) / 60));
      }
      counter.finish(60_008);
      expect(counter.frames).toBe(3600 - omitted);
      expect(counter.emptyRefreshSlots).toBe(omitted);
      expect(counter.maxGapMs).toBeLessThanOrEqual(omitted ? 34 : 17);
    },
  );
  it.each([
    [0, 0],
    [0.4, 0],
    [0.4, 1],
  ])(
    "counts millisecond-quantized 60 Hz callbacks at phase %s with %i missed refreshes",
    (phase, missed) => {
      const counter = new FrameCounter();
      // Both the origin and each delivered callback share the browser's precision.
      const clock = (i: number) => Math.round(phase + (i * 1000) / 60);
      counter.tick(clock(0));
      for (let i = 1; i <= 3600; i++) {
        if (missed && i === 1800) continue;
        counter.tick(clock(i));
      }
      counter.finish(clock(3600));
      expect(counter.frames).toBe(3600 - missed);
      expect(counter.emptyRefreshSlots).toBe(missed);
    },
  );
  it("retains empty refresh slots when 50 Hz is followed by 65 Hz", () => {
    const counter = new FrameCounter();
    counter.tick(0);
    for (let i = 1; i <= 1000; i++) counter.tick(i * 20);
    for (let i = 1; i <= 2600; i++) counter.tick(20_000 + (i * 40_000) / 2600);
    counter.finish(60_000);
    expect(counter.frames).toBe(3600);
    expect(counter.dropped).toBe(0);
    expect(counter.emptyRefreshSlots).toBe(200);
  });
  it("counts the frames a long gap stands for as dropped", () => {
    const counter = new FrameCounter();
    counter.tick(0);
    counter.tick(FRAME_MS);
    counter.tick(FRAME_MS * 4);
    expect(counter.frames).toBe(2);
    expect(counter.dropped).toBe(2);
    expect(counter.droppedShare).toBe(0.5);
    expect(counter.maxGapMs).toBeCloseTo(FRAME_MS * 3);
  });

  it("drops nothing on an even pace and reports zero before any frame", () => {
    const counter = new FrameCounter();
    expect(counter.droppedShare).toBe(0);
    for (let i = 0; i < 10; i += 1) counter.tick(i * FRAME_MS * 1.2);
    expect(counter.dropped).toBe(0);
  });

  it.each([
    [250, 180],
    [249.999, 179],
  ])("counts full 60 Hz deadlines through a %s ms terminal gap", (tailMs, expectedDrops) => {
    const counter = new FrameCounter();
    counter.tick(0);
    for (let i = 1; i <= 165; i++) counter.tick(i * 32);
    // Spread the remaining callbacks evenly before the terminal gap.
    const remaining = 60_000 - tailMs - 165 * 32;
    for (let i = 1; i <= 3435; i++) counter.tick(165 * 32 + (remaining * i) / 3435);
    counter.finish(60_000);
    expect(counter.frames).toBe(3600);
    expect(counter.dropped).toBe(expectedDrops);
    expect(counter.dropped / 3600 >= 0.05).toBe(tailMs === 250);
  });
});

it("summarizes readonly numeric samples and returns NaN for empty ranks", () => {
  const samples = Object.freeze([4, Number.NaN, 1, Number.POSITIVE_INFINITY, 2, 2]);
  expect(summarize(samples)).toEqual({ n: 4, p50: 2, p95: 4, p99: 4, max: 4 });
  expect(summarize([])).toEqual({ n: 0, p50: NaN, p95: NaN, p99: NaN, max: NaN });
});

describe("summarizeProbes", () => {
  it("takes nearest-rank percentiles and skips failed probes", () => {
    const samples = Array.from({ length: 100 }, (_, i) => ({ latencyMs: i + 1 }));
    expect(summarizeProbes([...samples, { latencyMs: Number.NaN }]).latencyMs).toEqual({
      n: 100,
      p50: 50,
      p95: 95,
      p99: 99,
      max: 100,
    });
    expect(summarizeProbes([]).latencyMs.n).toBe(0);
  });

  it("returns the actual ranked sample and the chronological last sample when latencies tie", () => {
    const samples = Array.from({ length: 100 }, (_, index) => ({
      index,
      latencyMs: index === 99 ? 1 : 10,
    }));
    const { latencyMs, p99Probe, lastProbe } = summarizeProbes(samples);
    expect(latencyMs.p99).toBe(10);
    expect(p99Probe).toBe(samples[97]);
    expect(lastProbe).toBe(samples[99]);
  });
});

describe("toHex", () => {
  it("encodes UTF-8 bytes", () => {
    expect(toHex('{"a":"é"}')).toBe("7b2261223a22c3a9227d");
  });
});
