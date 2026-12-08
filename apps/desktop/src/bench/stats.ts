// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** One display refresh at 60 Hz, in ms. */
export const FRAME_MS = 1000 / 60;

/**
 * Counts animation frames and the frames lost between them. A gap of g ms
 * between two callbacks stands for round(g / 16.7) frames, of which all but
 * one were dropped. O(1) per frame.
 */
export class FrameCounter {
  frames = 0;
  dropped = 0;
  maxGapMs = 0;
  emptyRefreshSlots = 0;
  #origin: number | undefined;
  #lastSlot = 0;
  #last: number | undefined;

  tick(at: number): void {
    this.#origin ??= at;
    // The origin and callback can each be rounded by half a millisecond.
    // Near a half-period boundary either neighboring refresh can therefore
    // match. Use the earliest still available, leaving the later one free.
    const elapsed = at - this.#origin;
    const earliest = Math.ceil(((elapsed - 1) * 60 - 500) / 1000);
    const latest = Math.floor(((elapsed + 1) * 60 + 500) / 1000);
    const slot = Math.max(this.#lastSlot + 1, earliest);
    if (slot <= latest) {
      this.emptyRefreshSlots += slot - this.#lastSlot - 1;
      this.#lastSlot = slot;
    }
    if (this.#last !== undefined) {
      const gap = at - this.#last;
      this.frames += 1;
      this.dropped += Math.max(0, Math.round(gap / FRAME_MS) - 1);
      this.maxGapMs = Math.max(this.maxGapMs, gap);
    }
    this.#last = at;
  }

  /** Count refresh deadlines missed before work stopped, without inventing a paint. */
  finish(at: number): void {
    if (this.#last === undefined || this.#origin === undefined) return;
    const gap = at - this.#last;
    const fullSlots = Math.floor(((at - this.#origin) * 60) / 1000);
    this.emptyRefreshSlots += Math.max(0, fullSlots - this.#lastSlot);
    this.dropped += Math.floor((gap * 60) / 1000);
    this.maxGapMs = Math.max(this.maxGapMs, gap);
  }

  /** Dropped frames as a share of the frames the display showed or should have. */
  get droppedShare(): number {
    const expected = this.frames + this.dropped;
    return expected === 0 ? 0 : this.dropped / expected;
  }
}

export interface Summary {
  n: number;
  p50: number;
  p95: number;
  p99: number;
  max: number;
}

/** Stable nearest-rank percentiles keep the original sample even when durations tie. */
export function summarizeProbes<T extends { latencyMs: number }>(samples: readonly T[]) {
  const sorted = samples
    .filter((sample) => Number.isFinite(sample.latencyMs))
    .toSorted((a, b) => a.latencyMs - b.latencyMs);
  const rank = (q: number) => sorted[Math.ceil(q * sorted.length) - 1];
  const p99Probe = rank(0.99);
  const latencyMs: Summary = {
    n: sorted.length,
    p50: rank(0.5)?.latencyMs ?? Number.NaN,
    p95: rank(0.95)?.latencyMs ?? Number.NaN,
    p99: p99Probe?.latencyMs ?? Number.NaN,
    max: sorted.at(-1)?.latencyMs ?? Number.NaN,
  };
  return { latencyMs, p99Probe, lastProbe: samples.at(-1) };
}

/** Nearest-rank latency percentiles of the finite samples. */
export function summarize(samples: readonly number[]): Summary {
  return summarizeProbes(samples.map((latencyMs) => ({ latencyMs }))).latencyMs;
}

/** Lowercase hex of UTF-8 text: survives any shell without quoting. */
export function toHex(text: string): string {
  return Array.from(new TextEncoder().encode(text), (b) => b.toString(16).padStart(2, "0")).join(
    "",
  );
}
