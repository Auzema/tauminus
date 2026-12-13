// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { WebglAddon } from "@xterm/addon-webgl";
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

async function simulateFrames(
  deliver: (frameAt: (display: number, wall?: number) => void) => void,
  end: number,
  start = 0,
  terminal?: Terminal,
) {
  let clock = start;
  const pending = new Map<number, FrameRequestCallback>();
  let next = 0;
  const timer = vi.spyOn(performance, "now").mockImplementation(() => clock);
  const frames = vi.spyOn(window, "requestAnimationFrame").mockImplementation((callback) => {
    pending.set(++next, callback);
    return next;
  });
  const cancel = vi.spyOn(window, "cancelAnimationFrame").mockImplementation((id) => {
    pending.delete(id);
  });
  const frameAt = (display: number, wall = display) => {
    clock = wall;
    const callbacks = [...pending.values()];
    pending.clear();
    for (const callback of callbacks) callback(display);
  };
  try {
    let finish!: () => void;
    const work = new Promise<void>((resolve) => {
      finish = resolve;
    });
    const result = frameWindow(() => work, terminal);
    frameAt(0, start);
    await Promise.resolve();
    deliver(frameAt);
    clock = end;
    finish();
    await Promise.resolve();
    // Allow older implementations to receive two idle callbacks after the work settled.
    frameAt(end - start + 1000 / 60, end + 1000 / 60);
    await Promise.resolve();
    frameAt(end - start + 2000 / 60, end + 2000 / 60);
    return await result;
  } finally {
    timer.mockRestore();
    frames.mockRestore();
    cancel.mockRestore();
  }
}

test("reports unmatched refresh deadlines even when later callbacks make up the average", async () => {
  const measured = await simulateFrames((frameAt) => {
    for (let i = 1; i <= 1000; i++) frameAt(i * 20);
    for (let i = 1; i <= 2600; i++) frameAt(20_000 + (i * 40_000) / 2600);
  }, 60_000);
  expect(measured).toMatchObject({ frames: 3600, durationMs: 60_000, emptyRefreshSlots: 200 });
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

test("keeps post-work callbacks out of a near-threshold failing window", async () => {
  const duration = (379 * 1000) / 60;
  const measured = await simulateFrames(
    (frameAt) => {
      for (let slot = 1; slot <= 379; slot++) {
        if (slot % 10 === 0 && slot <= 190) continue;
        const display = (slot * 1000) / 60;
        frameAt(display, display + 20);
      }
    },
    duration + 20,
    20,
  );
  expect(measured).toMatchObject({ frames: 360, emptyRefreshSlots: 19 });
  expect(measured.durationMs).toBeCloseTo(duration);
  expect((1000 * measured.frames) / measured.durationMs).toBeLessThan(57);
  expect(measured.droppedShare).toBeGreaterThan(0.05);
});

test("a stale first display timestamp cannot penalize work that starts later", async () => {
  const measured = await simulateFrames(
    (frameAt) => {
      for (let slot = 1; slot <= 360; slot++) {
        if (slot % 10 === 0 && slot <= 170) continue;
        frameAt(40 + (slot * 1000) / 60);
      }
    },
    6040,
    40,
  );
  expect(measured).toMatchObject({ frames: 343, durationMs: 6000, emptyRefreshSlots: 17 });
  expect((1000 * measured.frames) / measured.durationMs).toBeGreaterThan(57);
  expect(measured.droppedShare).toBeLessThan(0.05);
});

test("counts the unrendered end of a stalled workload even with queued display timestamps", async () => {
  const measured = await simulateFrames(
    (frameAt) => {
      for (let slot = 1; slot < 119; slot++) {
        if (slot <= 100 && slot % 10 === 0) continue;
        const display = (slot * 1000) / 60;
        frameAt(display, display + 2000);
      }
    },
    4150,
    2000,
  );
  expect(measured).toMatchObject({ frames: 108, durationMs: 2150, emptyRefreshSlots: 21 });
  expect(measured.droppedShare).toBeGreaterThan(0.05);
});

test("a healthy 64 Hz terminal meets the 60 Hz budget without artificial skipped refreshes", async () => {
  const host = document.createElement("div");
  document.body.append(host);
  const terminal = new Terminal({ cols: 32, rows: 12 });
  terminal.open(host);
  try {
    await new Promise<void>((resolve) => {
      const ready = terminal.onRender(() => {
        ready.dispose();
        resolve();
      });
      terminal.refresh(0, 0);
    });
    const measured = await simulateFrames(
      (frameAt) => {
        for (let i = 1; i <= 640; i++) frameAt((i * 1000) / 64);
      },
      10_000,
      0,
      terminal,
    );
    expect(measured.source).toBe("xterm");
    expect((1000 * measured.frames) / measured.durationMs).toBeGreaterThanOrEqual(57);
    expect(measured.droppedShare).toBeLessThanOrEqual(0.05);
    expect(measured.emptyRefreshSlots / 600).toBeLessThanOrEqual(0.05);
  } finally {
    terminal.dispose();
    host.remove();
  }
});

test("skips xterm callbacks during WebGL context loss and counts redraws after restoration", async () => {
  const host = document.createElement("div");
  document.body.append(host);
  const terminal = new Terminal({ cols: 32, rows: 12, allowProposedApi: true });
  try {
    terminal.open(host);
    terminal.loadAddon(new WebglAddon());
    const canvas = host.querySelector<HTMLCanvasElement>(".xterm-screen > canvas:last-of-type");
    const gl = canvas?.getContext("webgl2");
    const loss = gl?.getExtension("WEBGL_lose_context");
    if (!canvas || !gl || !loss) throw new Error("A live xterm WebGL2 canvas is required");
    const contextEvent = (name: "webglcontextlost" | "webglcontextrestored") =>
      new Promise<void>((resolve) =>
        canvas.addEventListener(name, () => resolve(), { once: true }),
      );
    const rowCallbacks = (count: number) =>
      new Promise<void>((resolve) => {
        const listener = terminal.onRender(({ start }) => {
          if (start === 0 && --count === 0) {
            listener.dispose();
            resolve();
          }
        });
      });

    const frozen = await frameWindow(async () => {
      const lost = contextEvent("webglcontextlost");
      loss.loseContext();
      await lost;
      await rowCallbacks(8);
      expect(gl.isContextLost()).toBe(true);
    }, terminal);
    expect(frozen.frames).toBe(0);
    expect(frozen.emptyRefreshSlots).toBeGreaterThan(0);
    expect(frozen.droppedShare).toBe(1);

    const recovered = await frameWindow(async () => {
      await rowCallbacks(8);
      const restored = contextEvent("webglcontextrestored");
      loss.restoreContext();
      await restored;
      expect(gl.isContextLost()).toBe(false);
      await rowCallbacks(4);
    }, terminal);
    expect(recovered.frames).toBeGreaterThan(0);
    expect(recovered.frames).toBeLessThanOrEqual(5);
    expect(recovered.emptyRefreshSlots).toBeGreaterThan(0);
  } finally {
    terminal.dispose();
    host.remove();
  }
});

test("a stalled terminal fails the frame budget while the webview still receives frames", async () => {
  const host = document.createElement("div");
  document.body.append(host);
  const terminal = new Terminal({ cols: 32, rows: 12 });
  terminal.open(host);
  try {
    const result = await frameWindow(async () => {
      await new Promise<void>((resolve) => {
        const listener = terminal.onRender(() => {
          listener.dispose();
          resolve();
        });
      });
      // Balanced synchronized-output mode holds redraws on the real renderer.
      await new Promise<void>((resolve) => terminal.write("\x1b[?2026h", resolve));
      for (let i = 0; i < 12; i++) {
        // oxlint-disable-next-line no-await-in-loop -- keep the webview refreshing during the stall
        await new Promise(requestAnimationFrame);
      }
    }, terminal);
    expect(result).toMatchObject({ source: "xterm", frames: 1 });
    expect(result.emptyRefreshSlots).toBeGreaterThan(0);
    expect(result.droppedShare).toBeGreaterThan(0.05);
  } finally {
    await new Promise<void>((resolve) => terminal.write("\x1b[?2026l", resolve));
    terminal.dispose();
    host.remove();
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
  const redraws = vi.spyOn(terminal, "refresh");
  const pacedRedraws = { keys: false, span: false };
  const timers: Window = window;
  const setTimer = timers.setTimeout.bind(timers);
  const timer = vi.spyOn(timers, "setTimeout").mockImplementation((handler, ms, ...args) => {
    if (
      diagnostic !== "enabled" ||
      inserts < 101 ||
      !ms ||
      ms < 37 ||
      ms > 49 ||
      typeof handler !== "function"
    )
      return setTimer(handler, ms, ...args);
    const pass = inserts < 200 ? "keys" : "span";
    const before = redraws.mock.calls.length;
    return setTimer(() => {
      if (redraws.mock.calls.length > before) pacedRedraws[pass] = true;
      handler(...args);
    }, ms);
  });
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
    expect(result.typing?.source).toBe("xterm");
    expect(result.cat?.source).toBe(receive ? "xterm" : undefined);
    return { result, inserts, pacedRedraws };
  } finally {
    timer.mockRestore();
    redraws.mockRestore();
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
  const { result, inserts, pacedRedraws } = await runEditorCase(true, "enabled");
  expect(inserts).toBe(200);
  // Both diagnostic passes drive the terminal even while waiting between inputs.
  expect(pacedRedraws).toEqual({ keys: true, span: true });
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
