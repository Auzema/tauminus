// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// How a tab lays out the windows of a session attached through control mode
// (ADR 0044, tab layout of path A). The same rule as `window_layout` in
// `crates/tauminus-domain/src/tmux_session.rs`.

/** One window is one pane, two to four are panes of the tab, more show one at a time under a bar. */
export type WindowLayout = "single" | "panes" | "bar";

/** Most windows shown as panes of one tab. */
export const MAX_WINDOW_PANES = 4;

/** The layout for `windows` windows. O(1). */
export function windowLayout(windows: number): WindowLayout {
  if (windows <= 1) return "single";
  return windows <= MAX_WINDOW_PANES ? "panes" : "bar";
}

/**
 * The windows a tab shows, in order: all of them for one to four windows,
 * only `active` (or the first when it is gone) under a bar. `forceBar` keeps
 * the bar for a session whose windows do not all fit as panes. O(w).
 */
export function shownWindows(
  windows: readonly number[],
  active: number | undefined,
  forceBar = false,
): number[] {
  if (!forceBar && windowLayout(windows.length) !== "bar") return [...windows];
  const chosen = active !== undefined && windows.includes(active) ? active : windows[0];
  return chosen === undefined ? [] : [chosen];
}
