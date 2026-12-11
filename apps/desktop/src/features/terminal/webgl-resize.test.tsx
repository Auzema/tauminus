// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { WebglAddon } from "@xterm/addon-webgl";
import { Terminal } from "@xterm/xterm";
import { afterEach, beforeEach, expect, it } from "vitest";

let host: HTMLDivElement;
let terminal: Terminal;
let canvas: HTMLCanvasElement;
let gl: WebGL2RenderingContext;

beforeEach(() => {
  host = document.body.appendChild(document.createElement("div"));
  terminal = new Terminal({ cols: 40, rows: 8 });
  terminal.open(host);
  // Keep composited pixels readable for these tests.
  terminal.loadAddon(new WebglAddon(true));
  canvas = host.querySelector<HTMLCanvasElement>(".xterm-screen > canvas:last-of-type")!;
  gl = canvas.getContext("webgl2")!;
});

afterEach(() => {
  terminal.dispose();
  host.remove();
});

function readBackground(column: number) {
  const pixel = new Uint8Array(4);
  const x = Math.floor(((column + 0.5) * gl.drawingBufferWidth) / terminal.cols);
  gl.readPixels(x, gl.drawingBufferHeight - 3, 1, 1, gl.RGBA, gl.UNSIGNED_BYTE, pixel);
  return [...pixel];
}

function hasGreenGlyph(column: number) {
  const width = Math.floor(gl.drawingBufferWidth / terminal.cols);
  const height = Math.floor(gl.drawingBufferHeight / terminal.rows);
  const pixels = new Uint8Array(width * height * 4);
  gl.readPixels(
    column * width,
    gl.drawingBufferHeight - height,
    width,
    height,
    gl.RGBA,
    gl.UNSIGNED_BYTE,
    pixels,
  );
  return pixels.some((value, index) => index % 4 === 1 && value > 128);
}

const red = [255, 0, 0, 255];

it("keeps the last WebGL frame visible until the resized grid is painted", async () => {
  terminal.write("\x1b[?25l\x1b[48;2;255;0;0m    \x1b[0;38;2;0;255;0mX\x1b[0m");
  await expect.poll(() => readBackground(0)).toEqual(red);
  expect(hasGreenGlyph(4)).toBe(true);

  const originalWidth = canvas.width;
  const originalHeight = canvas.height;
  terminal.resize(48, 7);
  terminal.resize(54, 6);
  expect(readBackground(0)).toEqual(red);
  await expect.poll(() => canvas.width).toBeGreaterThan(originalWidth);
  expect(canvas.height).toBeLessThan(originalHeight);
  expect(readBackground(0)).toEqual(red);
  expect(hasGreenGlyph(4)).toBe(true);

  // Exercise the new right edge, beyond the original 40 columns.
  terminal.write("\x1b[1;54H\x1b[48;2;255;0;0m \x1b[0m");
  await expect.poll(() => readBackground(53)).toEqual(red);
});

it("clears erased backgrounds when only the device-pixel width changes", async () => {
  terminal.write("\x1b[?25l\x1b[48;2;255;0;0m ");
  await expect.poll(() => readBackground(0)).toEqual(red);

  // Hold the erase and the ResizeObserver notification for the same paint.
  await new Promise<void>((resolve) => terminal.write("\x1b[?2026h\x1b[0m\x1b[2J", resolve));
  const newWidth = canvas.width + 1;
  canvas.style.width = String(newWidth / devicePixelRatio) + "px";
  await new Promise<void>((resolve) =>
    requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
  );
  terminal.write("\x1b[?2026l");

  await expect.poll(() => canvas.width).toBe(newWidth);
  expect(readBackground(0)).toEqual([0, 0, 0, 255]);
});
