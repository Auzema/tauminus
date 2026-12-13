// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** Wheel distance of one font step: one notch of a mouse wheel. */
const NOTCH = 100;
/** Pixels of one wheel line, for wheels that report lines. */
const LINE = 33;
/** A pause this long, in ms, starts a new gesture. */
const GESTURE_GAP = 400;

/**
 * Ctrl+wheel (Cmd+wheel on macOS) over a terminal changes its font size, as
 * in other terminals: up is bigger, one step a notch. Trackpads send small
 * deltas, which add up to a notch. The wheel then neither scrolls the
 * terminal nor zooms the page.
 */
export function terminalWheelZoom(step: (direction: -1 | 1) => void): (event: WheelEvent) => void {
  let pending = 0;
  let last = Number.NEGATIVE_INFINITY;
  return (event) => {
    if (!event.ctrlKey && !event.metaKey) return;
    if (!(event.target instanceof Element) || !event.target.closest(".xterm")) return;
    event.preventDefault();
    event.stopPropagation();
    const delta =
      event.deltaMode === WheelEvent.DOM_DELTA_LINE ? event.deltaY * LINE : event.deltaY;
    if (event.timeStamp - last > GESTURE_GAP || Math.sign(delta) !== Math.sign(pending))
      pending = 0;
    last = event.timeStamp;
    pending += delta;
    while (Math.abs(pending) >= NOTCH) {
      step(pending < 0 ? 1 : -1);
      pending -= Math.sign(pending) * NOTCH;
    }
  };
}
