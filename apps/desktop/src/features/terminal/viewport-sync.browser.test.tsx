// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { expect, test } from "vitest";
import { syncViewport } from "./viewport-sync.ts";
import { optimizeWebKitScrollback } from "./webkit-scrollback.ts";

const frame = () => new Promise<void>((resolve) => requestAnimationFrame(() => resolve()));

const settled = async () => {
  await frame();
  await frame();
  await frame();
};

/** The first row shown after one notch up, in a terminal of 21 rows, 4 shown. */
async function wheel(options: { webkit: boolean; filledFirst: boolean; fontSize?: number }) {
  const host = document.createElement("div");
  document.body.append(host);
  const terminal = new Terminal({ cols: 12, rows: 4, scrollback: 60, allowProposedApi: true });
  const fill = () =>
    new Promise<void>((resolve) => {
      terminal.write("row\r\n".repeat(20), resolve);
    });
  try {
    if (options.filledFirst) await fill();
    terminal.open(host);
    syncViewport(terminal);
    if (options.webkit) optimizeWebKitScrollback(terminal);
    if (!options.filledFirst) await fill();
    await settled();
    if (options.fontSize) {
      // The scrollbar has a position of its own before the size changes.
      terminal.scrollToBottom();
      terminal.options.fontSize = options.fontSize;
      await settled();
    }
    const event = new WheelEvent("wheel", {
      bubbles: true,
      cancelable: true,
      deltaMode: WheelEvent.DOM_DELTA_PIXEL,
      deltaY: -120,
    });
    Object.defineProperty(event, "wheelDeltaY", { value: 120 });
    host.querySelector(".xterm-screen")!.dispatchEvent(event);
    await settled();
    expect(terminal.buffer.active.baseY).toBe(17);
    return terminal.buffer.active.viewportY;
  } finally {
    terminal.dispose();
    host.remove();
  }
}

test.each([false, true])(
  "the wheel scrolls a terminal filled before it was opened (WebKit scrollback: %s)",
  async (webkit) => {
    const usual = await wheel({ webkit, filledFirst: false });
    expect(usual).toBeLessThan(17);
    expect(await wheel({ webkit, filledFirst: true })).toBe(usual);
  },
);

test("the wheel starts from the rows shown after the font size changed", async () => {
  const row = await wheel({ webkit: false, filledFirst: false, fontSize: 24 });
  // One notch is 50 pixels, less than three rows of this size.
  expect(row).toBeGreaterThanOrEqual(14);
  expect(row).toBeLessThan(17);
});
