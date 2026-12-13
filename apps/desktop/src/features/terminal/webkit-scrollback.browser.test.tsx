// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { expect, test } from "vitest";
import { optimizeWebKitScrollback } from "./webkit-scrollback.ts";

const frame = () => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));

async function wheelDuringWrite(optimized: boolean, existingLines: number) {
  const host = document.createElement("div");
  document.body.append(host);
  const terminal = new Terminal({ cols: 12, rows: 4, scrollback: 60, allowProposedApi: true });
  try {
    terminal.open(host);
    if (optimized) optimizeWebKitScrollback(terminal);
    // Let xterm measure the cells and synchronize the initial scrollbar extent.
    if (existingLines > 0) {
      await new Promise<void>((resolve) =>
        terminal.write("old\r\n".repeat(existingLines), resolve),
      );
    }
    await frame();
    await frame();
    const screen = host.querySelector(".xterm-screen");
    if (!screen) throw new Error("The terminal screen did not open");
    await new Promise<void>((resolve) => {
      terminal.write("new\r\n".repeat(20), () => {
        const wheel = new WheelEvent("wheel", {
          bubbles: true,
          cancelable: true,
          deltaMode: WheelEvent.DOM_DELTA_PIXEL,
          deltaY: -120,
        });
        // xterm reads Chromium's legacy wheel delta first. A physical upward
        // notch has a positive legacy delta and a negative pixel delta.
        Object.defineProperty(wheel, "wheelDeltaY", { value: 120 });
        screen.dispatchEvent(wheel);
        resolve();
      });
    });
    await frame();
    await frame();
    const { baseY, viewportY } = terminal.buffer.active;
    return { baseY, viewportY };
  } finally {
    terminal.dispose();
    host.remove();
  }
}

test.each([0, 10])(
  "a wheel tick before paint scrolls like stock xterm with %i prior lines",
  async (lines) => {
    const stock = await wheelDuringWrite(false, lines);
    expect(stock.viewportY).toBeLessThan(stock.baseY);
    expect(await wheelDuringWrite(true, lines)).toEqual(stock);
  },
);

test("a relative scroll during the write callback uses the new history extent", async () => {
  const host = document.createElement("div");
  document.body.append(host);
  const terminal = new Terminal({ cols: 12, rows: 4, scrollback: 30, allowProposedApi: true });
  try {
    terminal.open(host);
    optimizeWebKitScrollback(terminal);
    await new Promise<void>((resolve) => {
      terminal.write("line\r\n".repeat(12), () => {
        terminal.scrollLines(-1);
        resolve();
      });
    });
    const buffer = terminal.buffer.active;
    expect(buffer.baseY).toBeGreaterThan(1);
    expect(buffer.viewportY).toBe(buffer.baseY - 1);
  } finally {
    terminal.dispose();
    host.remove();
  }
});
