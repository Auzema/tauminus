// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { clampAxis, clampToWindow, EDGE, placeBeside, placeConstrained } from "./position.ts";

const view = { w: 1000, h: 700 };
const size = { w: 200, h: 120 };

describe("clampToWindow", () => {
  it("leaves a popup that fits where it was asked", () => {
    expect(clampToWindow(300, 200, size, view)).toEqual({ left: 300, top: 200 });
  });

  it("keeps 8 px from every edge", () => {
    expect(EDGE).toBe(8);
    expect(clampToWindow(-50, -50, size, view)).toEqual({ left: 8, top: 8 });
    expect(clampToWindow(5000, 5000, size, view)).toEqual({
      left: 1000 - 200 - 8,
      top: 700 - 120 - 8,
    });
  });

  it("starts a popup larger than the window at the edge", () => {
    expect(clampAxis(100, 2000, 1000)).toBe(8);
  });
});

const anchor = (top: number) => ({ left: 100, right: 220, top, bottom: top + 30 });

describe("placeBeside", () => {
  it("opens below when it fits", () => {
    expect(placeBeside(anchor(100), size, view)).toEqual({ left: 100, top: 134, up: false });
  });

  it("flips above when there is no room below and room above", () => {
    const at = placeBeside(anchor(600), size, view);
    expect(at.up).toBe(true);
    expect(at.top).toBe(600 - 4 - 120);
  });

  it("stays below and clamps when neither side has room", () => {
    const tall = { w: 200, h: 650 };
    const at = placeBeside(anchor(300), tall, view);
    expect(at.up).toBe(false);
    expect(at.top).toBe(700 - 650 - 8);
  });

  it("clamps horizontally", () => {
    expect(placeBeside({ left: 950, right: 990, top: 10, bottom: 40 }, size, view).left).toBe(792);
  });
});

const box = (top: number) => ({ left: 20, right: 200, top, bottom: top + 32 });

describe("placeConstrained", () => {
  const short = { w: 480, h: 420 };
  it("keeps a popup that fits below at its natural height", () => {
    expect(placeConstrained(box(40), { w: 160, h: 120 }, short)).toEqual({
      left: 20,
      top: 76,
      up: false,
      maxHeight: 120,
    });
  });

  it("cuts a popup taller than the room to the roomier side, inside the 8 px edge", () => {
    const below = placeConstrained(box(40), { w: 160, h: 800 }, short);
    expect(below.up).toBe(false);
    expect(below.top).toBe(76);
    expect(below.top + below.maxHeight).toBe(420 - 8);
    const above = placeConstrained(box(330), { w: 160, h: 800 }, short);
    expect(above.up).toBe(true);
    expect(above.top).toBe(8);
    expect(above.top + above.maxHeight).toBe(330 - 4);
  });

  it("flips above when only the room above holds all of it", () => {
    const at = placeConstrained(box(300), { w: 160, h: 200 }, short);
    expect(at.up).toBe(true);
    expect(at.maxHeight).toBe(200);
    expect(at.top).toBe(300 - 4 - 200);
  });

  it("never exceeds the window minus both edges", () => {
    const at = placeConstrained(box(200), { w: 160, h: 9999 }, short);
    expect(at.maxHeight).toBeLessThanOrEqual(420 - 16);
    expect(at.top).toBeGreaterThanOrEqual(8);
  });
});
