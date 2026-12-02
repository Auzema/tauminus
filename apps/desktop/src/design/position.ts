// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Placement for popups. Every function is O(1): it reads sizes already
// measured and does arithmetic, with no loop over content.

/** Distance a popup keeps from every window edge. */
export const EDGE = 8;

export interface Size {
  w: number;
  h: number;
}

export interface Box {
  left: number;
  top: number;
  right: number;
  bottom: number;
}

export function clamp(value: number, min: number, max: number): number {
  return Math.max(min, Math.min(value, max));
}

/** One axis: start at `at`, keep `size` inside [edge, view - edge]. A popup larger than the window starts at the edge. */
export function clampAxis(at: number, size: number, view: number, edge = EDGE): number {
  return Math.max(edge, Math.min(at, view - size - edge));
}

/** A popup whose top-left corner is requested at (x, y), moved to stay `edge` px inside the window. */
export function clampToWindow(
  x: number,
  y: number,
  size: Size,
  view: Size,
  edge = EDGE,
): { left: number; top: number } {
  return { left: clampAxis(x, size.w, view.w, edge), top: clampAxis(y, size.h, view.h, edge) };
}

/**
 * A popup under an anchor, flipped above it when it does not fit below and
 * fits above, then clamped. `up` tells the caller which side won.
 */
export function placeBeside(
  anchor: Box,
  size: Size,
  view: Size,
  gap = 4,
  edge = EDGE,
): { left: number; top: number; up: boolean } {
  const fitsBelow = anchor.bottom + gap + size.h + edge <= view.h;
  const fitsAbove = anchor.top - gap - size.h >= edge;
  const up = !fitsBelow && fitsAbove;
  const top = up ? anchor.top - gap - size.h : anchor.bottom + gap;
  return {
    left: clampAxis(anchor.left, size.w, view.w, edge),
    top: clampAxis(top, size.h, view.h, edge),
    up,
  };
}

/**
 * A popup of natural height `size.h` under an anchor or above it, on whichever
 * side has room for all of it, else on the roomier side with its height cut
 * to that room (`maxHeight`, for an overflow-y: auto box). The result is
 * always inside [edge, view - edge]. O(1).
 */
export function placeConstrained(
  anchor: Box,
  size: Size,
  view: Size,
  gap = 4,
  edge = EDGE,
): { left: number; top: number; up: boolean; maxHeight: number } {
  const below = Math.max(0, view.h - edge - (anchor.bottom + gap));
  const above = Math.max(0, anchor.top - gap - edge);
  const up = size.h > below && above > below;
  const room = up ? above : below;
  const maxHeight = Math.min(size.h, Math.max(room, 0), Math.max(0, view.h - 2 * edge));
  const top = up ? anchor.top - gap - maxHeight : anchor.bottom + gap;
  return {
    left: clampAxis(anchor.left, size.w, view.w, edge),
    top: clampAxis(top, maxHeight, view.h, edge),
    up,
    maxHeight,
  };
}
