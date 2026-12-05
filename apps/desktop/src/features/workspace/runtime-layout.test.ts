// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { shownWindows, windowLayout } from "./runtime-layout.ts";

describe("windowLayout", () => {
  it("is the rule of the backend for 0 to 10 windows", () => {
    // The table of `window_layout` in tmux_session.rs: 0 or 1 single, 2 to 4 panes, else bar.
    const table = [
      "single",
      "single",
      "panes",
      "panes",
      "panes",
      "bar",
      "bar",
      "bar",
      "bar",
      "bar",
      "bar",
    ];
    for (let n = 0; n <= 10; n += 1) {
      expect(windowLayout(n), `${n} windows`).toBe(table[n]);
      expect(windowLayout(n)).toBe(n <= 1 ? "single" : n <= 4 ? "panes" : "bar");
    }
  });
});

describe("shownWindows", () => {
  it("shows every window up to four, in order", () => {
    for (let n = 0; n <= 4; n += 1) {
      const windows = Array.from({ length: n }, (_, i) => i * 3);
      expect(shownWindows(windows, windows[n - 1])).toEqual(windows);
    }
  });

  it("shows only the active window under a bar, or the first when it is gone", () => {
    const windows = [0, 1, 2, 3, 4, 5];
    expect(shownWindows(windows, 3)).toEqual([3]);
    expect(shownWindows(windows, undefined)).toEqual([0]);
    expect(shownWindows(windows, 99)).toEqual([0]);
    expect(shownWindows([], 1)).toEqual([]);
  });

  it("never shows a window that is not there, over every window list and choice", () => {
    for (let n = 0; n <= 8; n += 1) {
      const windows = Array.from({ length: n }, (_, i) => i + 10);
      for (const active of [undefined, 9, ...windows, 99]) {
        const shown = shownWindows(windows, active);
        expect(shown.every((w) => windows.includes(w))).toBe(true);
        expect(shown.length).toBe(n === 0 ? 0 : n <= 4 ? n : 1);
      }
    }
  });
});
