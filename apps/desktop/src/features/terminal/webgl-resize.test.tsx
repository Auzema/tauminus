// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { WebglAddon } from "@xterm/addon-webgl";
import { Terminal } from "@xterm/xterm";
import { expect, it } from "vitest";

it("keeps the last WebGL frame visible until the resized grid is painted", async () => {
  const host = document.body.appendChild(document.createElement("div"));
  const terminal = new Terminal({ cols: 40, rows: 8 });
  try {
    terminal.open(host);
    // Keep composited pixels readable for this test.
    terminal.loadAddon(new WebglAddon(true));
    const canvas = host.querySelector<HTMLCanvasElement>(".xterm-screen > canvas:last-of-type")!;
    const gl = canvas.getContext("webgl2")!;
    const pixel = new Uint8Array(4);
    const cellIsRed = (column: number) => {
      const x = Math.floor(((column + 0.5) * gl.drawingBufferWidth) / terminal.cols);
      gl.readPixels(x, gl.drawingBufferHeight - 3, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
      return pixel[0]! > 200 && pixel[1]! < 30 && pixel[2]! < 30 && pixel[3] === 255;
    };

    terminal.write("\x1b[48;2;255;0;0m    \x1b[0m");
    await expect.poll(() => cellIsRed(0)).toBe(true);
    const originalWidth = canvas.width;
    const originalHeight = canvas.height;
    terminal.resize(48, 7);
    terminal.resize(54, 6);
    expect(cellIsRed(0)).toBe(true);
    await expect.poll(() => canvas.width).toBeGreaterThan(originalWidth);
    expect(canvas.height).toBeLessThan(originalHeight);
    expect(cellIsRed(0)).toBe(true);

    // Exercise the new right edge, beyond the original 40 columns.
    terminal.write("\x1b[1;54H\x1b[48;2;255;0;0m \x1b[0m");
    await expect.poll(() => cellIsRed(53)).toBe(true);
  } finally {
    terminal.dispose();
    host.remove();
  }
});
