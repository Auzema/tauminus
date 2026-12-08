// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import "@/features/inspector/inspector.css";
import { expect, test } from "vitest";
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

test.each([true, false])(
  "retains the editor and both diffs when the flood succeeds: %s",
  async (receive) => {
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
    try {
      const result = await editorBenchmark(f.shell, slot, { terminal }, () => {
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
      });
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
    } finally {
      terminal.dispose();
      slot.remove();
      neighbour.remove();
      disposeShells();
    }
  },
  45_000,
);
