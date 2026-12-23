// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The read side of the observed-run store (ADR 0051, #1047), as the display
// selector of #1048 consumes it. #1047 owns the store that follows
// `ObservationMirror` (subscribe before snapshot, watermark, revisions, gap
// resnapshot); the views read only what it publishes through this port.

import type { ObservedAgentView } from "./bindings.ts";

export type { ObservedAgentView };

/**
 * The observed runs the views show: every row the store holds now.
 *
 * - `getRows()` returns the current rows, at most one per observation id,
 *   already ordered and coalesced by the store. It returns the same array
 *   until the rows change, and a new array after any change, so React's
 *   `useSyncExternalStore` can read it directly. Rows are never mutated.
 * - `subscribe(listener)` calls `listener` with no arguments after each
 *   change of `getRows()`, and returns the function that stops it. A
 *   listener added during a call is not called for that change.
 *
 * Nothing here controls a run: an observed row supports focus and the
 * explanation of its source only.
 */
export interface ObservedAgentSource {
  getRows(): readonly ObservedAgentView[];
  subscribe(listener: () => void): () => void;
}

const NONE: readonly ObservedAgentView[] = Object.freeze([]);

/** No observed runs, ever: the app's source until the #1047 store lands. */
export const NO_OBSERVED_AGENTS: ObservedAgentSource = {
  getRows: () => NONE,
  subscribe: () => () => {},
};
