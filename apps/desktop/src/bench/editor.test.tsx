// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import "@/features/inspector/inspector.css";
import { expect, test, vi } from "vitest";
import { page } from "vitest/browser";
import { disposeShells, fixture } from "@/features/editor/test-support.tsx";
import { editorBenchmark, frameWindow, painted } from "./editor.tsx";

test("includes later callbacks in the frame that first shows the text", async () => {
  const glyph = document.createElement("span");
  document.body.append(glyph);
  try {
    requestAnimationFrame(() => {
      glyph.textContent = "x";
    });
    const visible = painted(() => glyph.textContent === "x");
    let finished = Infinity;
    requestAnimationFrame(() => {
      const until = performance.now() + 80;
      while (performance.now() < until) {
        /* Slow sibling render. */
      }
      finished = performance.now();
    });
    expect(await visible).toBeGreaterThanOrEqual(finished);
  } finally {
    glyph.remove();
  }
});

test("reports unmatched refresh deadlines even when later callbacks make up the average", async () => {
  let next: FrameRequestCallback | undefined;
  const frames = vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => {
    next = callback;
    return 1;
  });
  const cancel = vi.spyOn(window, "cancelAnimationFrame").mockImplementation(() => {});
  const start = performance.now();
  function deliver(offset: number) {
    const callback = next;
    next = undefined;
    if (!callback) throw new Error("No frame requested");
    callback(start + offset);
  }
  try {
    let finish: (() => void) | undefined;
    const work = new Promise<void>((resolve) => {
      finish = resolve;
    });
    const result = frameWindow(() => work);
    deliver(0);
    await Promise.resolve();
    for (let i = 1; i <= 1000; i++) deliver(i * 20);
    for (let i = 1; i < 2600; i++) deliver(20_000 + (i * 40_000) / 2600);
    finish?.();
    await Promise.resolve();
    deliver(60_000);
    expect(await result).toMatchObject({ frames: 3600, droppedShare: 0, emptyRefreshSlots: 200 });
  } finally {
    frames.mockRestore();
    cancel.mockRestore();
  }
});

test("counts a blocked final frame after ordinary display frames", async () => {
  let workMs = 0;
  const measured = await frameWindow(async () => {
    const started = performance.now();
    await new Promise((resolve) => setTimeout(resolve, 200));
    const end = performance.now() + 120;
    while (performance.now() < end) {
      /* Busy work occupies the webview thread. */
    }
    workMs = performance.now() - started;
  });
  expect(measured.durationMs).toBeGreaterThanOrEqual(workMs);
  expect(measured.droppedShare).toBeGreaterThan(0.05);
});

test("idle callbacks cannot rescue either editor frame budget when display timestamps lag", async () => {
  let deliveredAt = 2000;
  let next: FrameRequestCallback | undefined;
  const clock = vi.spyOn(performance, "now").mockImplementation(() => deliveredAt);
  const frames = vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => {
    next = callback;
    return 1;
  });
  const cancel = vi.spyOn(window, "cancelAnimationFrame").mockImplementation(() => {});
  function deliver(slot: number) {
    const displayAt = (slot * 1000) / 60;
    // Delivery stays two seconds behind the display clock and varies within a refresh.
    deliveredAt = Math.max(deliveredAt, displayAt + 2000 + (slot % 2) * 8);
    const callback = next;
    next = undefined;
    callback?.(displayAt);
  }
  try {
    let finish: (() => void) | undefined;
    const work = new Promise<void>((resolve) => {
      finish = resolve;
    });
    const result = frameWindow(() => work);
    deliver(0);
    await Promise.resolve();
    // Miss ten of the first 120 refreshes. Work ends with refresh 119 still queued.
    for (let slot = 1; slot < 119; slot++) {
      if (slot > 100 || slot % 10 !== 0) deliver(slot);
    }
    deliveredAt = 4000;
    finish?.();
    await Promise.resolve();
    for (let slot = 119; slot <= 240; slot++) {
      deliver(slot);
      // oxlint-disable-next-line no-await-in-loop -- flush the completion observer between refreshes
      await Promise.resolve();
    }
    const measured = await result;
    const fps = (measured.frames * 1000) / measured.durationMs;
    const refreshes = Math.floor((measured.durationMs * 60) / 1000);
    expect(fps).toBe(55);
    expect(measured).toMatchObject({ frames: 110, durationMs: 2000, emptyRefreshSlots: 10 });
    expect(measured.droppedShare).toBeCloseTo(10 / 120);
    expect(measured.emptyRefreshSlots / refreshes).toBeGreaterThan(0.05);
  } finally {
    cancel.mockRestore();
    frames.mockRestore();
    clock.mockRestore();
  }
});

async function runEditorCase(receive: boolean, diagnostic: "disabled" | "enabled" | "interrupted") {
  const f = await fixture();
  await page.viewport(1120, 720);
  const slot = document.createElement("div");
  const neighbour = document.createElement("div");
  for (const [i, host] of [slot, neighbour].entries()) {
    Object.assign(host.style, {
      position: "fixed",
      top: "0",
      left: i * 300 + "px",
      width: "300px",
      height: "300px",
    });
    document.body.append(host);
  }
  const terminal = new Terminal({ cols: 32, rows: 12 });
  terminal.open(neighbour);
  const nativeInsert = document.execCommand.bind(document);
  let inserts = 0;
  let insertsAtFlood = 0;
  const insert = vi.spyOn(document, "execCommand").mockImplementation((command, showUI, value) => {
    if (command === "insertText") {
      inserts++;
      if (diagnostic === "interrupted" && inserts === 101) return false;
    }
    return nativeInsert(command, showUI, value);
  });
  try {
    const result = await editorBenchmark(
      f.shell,
      slot,
      { terminal },
      () => {
        insertsAtFlood = inserts;
        if (!receive) return Promise.reject(new Error("Terminal transfer interrupted"));
        return new Promise<void>((resolve) => {
          const listener = terminal.onRender(() => {
            if (!terminal.buffer.active.getLine(0)?.translateToString(true).includes("received"))
              return;
            listener.dispose();
            resolve();
          });
          terminal.write("received");
        });
      },
      diagnostic !== "disabled",
    );
    expect(insertsAtFlood).toBe(100);
    expect(result.errors).toEqual(receive ? [] : ["Error: Terminal transfer interrupted"]);
    expect(result.keys?.n).toBe(100);
    expect(
      [result.openMs, result.unifiedMs, result.splitMs, result.keys?.p95].every(
        (n) => n !== undefined && n > 0,
      ),
    ).toBe(true);
    expect(result.cat !== undefined).toBe(receive);
    expect((result.cat?.frames ?? 0) > 0).toBe(receive);
    expect(result.typing?.frames).toBeGreaterThan(0);
    return { result, inserts };
  } finally {
    insert.mockRestore();
    terminal.dispose();
    slot.remove();
    neighbour.remove();
    disposeShells();
  }
}

test("retains the gated measurements when a terminal flood fails and diagnostics are off", async () => {
  const { result, inserts } = await runEditorCase(false, "disabled");
  expect(inserts).toBe(100);
  expect(result).not.toHaveProperty("frameControl");
}, 45_000);

test("reports a diagnostic failure separately from the completed budgets", async () => {
  const { result, inserts } = await runEditorCase(true, "interrupted");
  expect(inserts).toBe(101);
  expect(result.frameControl).toEqual({ error: "Error: Diagnostic text input failed" });
}, 45_000);

test("publishes the paired key and visible span observations from a separate 100-input pass", async () => {
  const { result, inserts } = await runEditorCase(true, "enabled");
  expect(inserts).toBe(200);
  const control = result.frameControl;
  if (!control || "error" in control) throw new Error("Missing diagnostic observations");
  expect(control.inputs).toBe(100);
  expect(control.matchedMessages).toBeGreaterThan(0);
  expect(control.matchedMessages).toBeLessThanOrEqual(100);
  for (const n of [control.readyByReturn, control.readyByMicrotask, control.readyByFirstFrame]) {
    expect(n).toBeGreaterThanOrEqual(0);
    expect(n).toBeLessThanOrEqual(100);
  }
  expect(control.atP95.microtaskMs).toBeGreaterThanOrEqual(control.atP95.dispatchMs);
  expect(control.atP95.firstFrameMs).toBeGreaterThanOrEqual(control.atP95.microtaskMs);
  expect(control.atP95.totalMs).toBeGreaterThanOrEqual(control.atP95.firstFrameMs);
  expect(control.messageP95Ms).toBeGreaterThan(0);
  expect(control.spanP95Ms).toBeGreaterThan(0);
  expect(JSON.stringify(control).length).toBeLessThan(512);
}, 45_000);
