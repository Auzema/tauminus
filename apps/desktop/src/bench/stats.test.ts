// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { FRAME_MS, FrameCounter, summarize, summarizeProbes, toHex } from "./stats.ts";

describe("FrameCounter", () => {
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
