// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import assert from "node:assert/strict";
import { test } from "node:test";
import { plan, measure } from "./bench_resize.mjs";

const workload = "nested-horizontal";

function fixture() {
  const path = plan(workload);
  const sessions = ["one", "two", "three", "four"];
  return {
    ...path,
    source: "presented-frames",
    artifact: "synthetic",
    sessions,
    mixedChecksPassed: true,
    cancelReleasedCapture: true,
    responsiveAfterCancel: true,
    drags: path.drags.map((inputs) => ({
      inputs,
      captureReleased: true,
      panes: sessions.map((session) => ({
        session, expected: [80, 24], grid: [80, 24], pty: [80, 24],
      })),
      fitAt: inputs.at(-1).at + 6,
      frames: inputs.slice(1).map(({ at, event }, index) => ({
        at: at + 2,
        moves: event === "move" ? [1] : [],
        divider: Math.min(30, index + 1),
        repaint: Math.min(30, index),
      })),
    })),
  };
}

test("the same route returns to the original handle for either layout and axis", () => {
  for (const layout of ["nested", "four"]) {
    for (const axis of ["horizontal", "vertical"]) {
      const { drags } = plan(layout + "-" + axis);
      assert.equal(drags.length, 24);
      assert.equal(drags[0].length, 32);
      assert.deepEqual(drags[0][30], {
        event: "move", at: 30 * (1000 / 60),
        x: axis === "horizontal" ? 120 : 0,
        y: axis === "vertical" ? 120 : 0,
      });
      assert.deepEqual(drags[1].at(-1), { event: "up", at: 31 * (1000 / 60), x: 0, y: 0 });
    }
  }
});

test("separate divider, terminal and release latency and count all injected moves", () => {
  const { inputs, delivered, coalesced, values } = measure(workload, fixture());
  assert.deepEqual([inputs, delivered, coalesced], [720, 720, 0]);
  assert.equal(values.dividerP95, 2);
  assert(Math.abs(values.repaintP95 - (2 + 1000 / 60)) < 1e-9);
  assert.equal(values.fitP95, 6);
  assert.equal(values.drop, 0);
});

test("coalescing never discards latency samples or hides dropped frames", () => {
  const trace = fixture();
  for (const { frames } of trace.drags) {
    frames.splice(0, 4);
    frames[0].moves = [5];
  }
  const { coalesced, values } = measure(workload, trace);
  assert.equal(coalesced, 96);
  assert(values.drop > 5);
  assert(values.maxGap > 80);
  assert(values.dividerP95 > 40);
});

test("reject incomplete, mismatched or unpainted runs", () => {
  for (const corrupt of [
    (t) => { t.source = "requestAnimationFrame"; },
    (t) => { t.mixedChecksPassed = false; },
    (t) => { t.cancelReleasedCapture = false; },
    (t) => { t.responsiveAfterCancel = false; },
    (t) => t.drags.pop(),
    (t) => { t.drags[0].panes[1].pty[0]++; },
    (t) => { t.drags[0].panes[1].grid[0]++; },
    (t) => { t.drags[0].panes[1].session = "other"; },
    (t) => { t.drags[0].inputs[1].at += 10; },
    (t) => { t.drags[0].inputs[1].y++; },
    (t) => { t.drags[0].frames[1].at = 1; },
    (t) => { t.drags[0].frames[1].moves = [2]; },
    (t) => { for (const frame of t.drags[0].frames.slice(0, -1)) frame.repaint = 0; },
    (t) => { t.drags[0].frames.pop(); },
    (t) => { t.drags[0].fitAt = NaN; },
  ]) {
    const trace = fixture();
    corrupt(trace);
    assert.throws(() => measure(workload, trace));
  }
});
