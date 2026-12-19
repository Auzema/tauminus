// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { FRAME_MS, FrameCounter, summarize } from "../apps/desktop/src/bench/stats.ts";

const STEPS = 30;
const DRAGS = 24;
const labels = {
  horizontal: "Resize panes side by side",
  vertical: "Resize panes top and bottom",
};

/** Absolute offsets from the original handle center, with a fresh clock per drag. */
export function plan(workload) {
  const match = /^(nested|four)-(horizontal|vertical)$/.exec(workload);
  assert(match, "unknown split workload");
  const [, layout, axis] = match;
  const drags = Array.from({ length: DRAGS }, (_, index) =>
    Array.from({ length: STEPS + 2 }, (_, tick) => {
      const step = Math.min(STEPS, tick);
      const offset = 4 * (index % 2 ? STEPS - step : step);
      return {
        event: tick === 0 ? "down" : tick <= STEPS ? "move" : "up",
        at: tick * FRAME_MS,
        x: axis === "horizontal" ? offset : 0,
        y: axis === "vertical" ? offset : 0,
      };
    }),
  );
  return { layout, handle: labels[axis], drags };
}

function checkPanes(panes, sessions) {
  assert.equal(panes.length, 4);
  assert.deepEqual(panes.map((pane) => pane.session), sessions, "session order changed");
  for (const { expected, grid, pty } of panes) {
    assert(Array.isArray(expected) && expected.length === 2);
    assert(expected.every((n) => Number.isSafeInteger(n) && n > 0));
    assert.deepEqual(grid, expected, "visible grid mismatch");
    assert.deepEqual(pty, expected, "PTY mismatch");
  }
}

/** Reduce a single native run. Original trace and mixed-load gates remain required. */
export function measure(workload, trace) {
  const path = plan(workload);
  assert.equal(trace.layout, path.layout);
  assert.equal(trace.handle, path.handle);
  assert.equal(trace.source, "presented-frames");
  assert(typeof trace.artifact === "string" && trace.artifact.trim());
  assert.equal(trace.mixedChecksPassed, true);
  assert.equal(trace.cancelReleasedCapture, true);
  assert.equal(trace.responsiveAfterCancel, true);
  assert(Array.isArray(trace.drags) && trace.drags.length === DRAGS);
  assert.equal(new Set(trace.sessions).size, 4);
  assert(trace.sessions.every((id) => typeof id === "string" && id.trim()));

  const latency = { divider: [], repaint: [], fit: [], gap: [] };
  let delivered = 0;
  let lost = 0;
  let slots = 0;
  for (const [i, events] of path.drags.entries()) {
    const { inputs, frames, fitAt, panes, captureReleased } = trace.drags[i];
    assert.equal(captureReleased, true);
    checkPanes(panes, trace.sessions);
    assert.equal(inputs.length, events.length);
    for (const [j, event] of events.entries()) {
      const { at, x, y, event: kind } = inputs[j];
      assert.equal(kind, event.event);
      assert.equal(x, event.x);
      assert.equal(y, event.y);
      assert(Number.isFinite(at) && Math.abs(at - event.at) < FRAME_MS / 2, "off-cadence input");
    }
    assert.equal(inputs[0].at, 0);
    const release = inputs.at(-1).at;
    assert(Number.isFinite(fitAt) && fitAt >= release, "invalid final fit");
    latency.fit.push(fitAt - release);

    const counter = new FrameCounter();
    counter.tick(0);
    let previous = 0;
    let received = 0;
    const shown = { divider: 0, repaint: 0 };
    const during = new Set();
    for (const frame of frames) {
      const { at, moves } = frame;
      assert(Number.isFinite(at) && at > previous && at <= fitAt, "invalid presentation time");
      assert(Array.isArray(moves));
      for (const count of moves) {
        assert(Number.isSafeInteger(count) && count > 0);
        received += count;
        delivered++;
      }
      assert(received <= STEPS && inputs[received].at <= at, "inconsistent move count");
      for (const key of ["divider", "repaint"]) {
        const step = frame[key];
        assert(Number.isInteger(step) && step >= shown[key] && step <= received, "invalid visible step");
        if (step > 0 && at < release) during.add(key);
        // Charge every coalesced input until the first visible result covering it.
        while (shown[key] < step) latency[key].push(at - inputs[++shown[key]].at);
      }
      counter.tick(at);
      latency.gap.push(at - previous);
      previous = at;
    }
    assert.equal(during.size, 2, "no response during drag");
    assert.equal(shown.divider, STEPS, "missing final divider");
    assert.equal(shown.repaint, STEPS, "missing final repaint");
    counter.finish(fitAt);
    if (previous < fitAt) latency.gap.push(fitAt - previous);
    const expected = Math.floor((fitAt * 60) / 1000);
    slots += expected;
    lost += Math.max(counter.dropped, counter.emptyRefreshSlots, expected - counter.frames);
  }
  const gap = summarize(latency.gap);
  return {
    workload,
    inputs: DRAGS * STEPS,
    delivered,
    coalesced: DRAGS * STEPS - delivered,
    values: {
      dividerP95: summarize(latency.divider).p95,
      repaintP95: summarize(latency.repaint).p95,
      fitP95: summarize(latency.fit).p95,
      gapP95: gap.p95,
      maxGap: gap.max,
      drop: (100 * lost) / slots,
    },
  };
}

if (import.meta.main) {
  const [workload, file] = process.argv.slice(2);
  const result = file ? measure(workload, JSON.parse(readFileSync(file, "utf8"))) : plan(workload);
  console.log(JSON.stringify(result));
  if (result.values?.drop >= 5) process.exitCode = 1;
}
