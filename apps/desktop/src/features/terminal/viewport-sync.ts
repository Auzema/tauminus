// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable eslint/no-underscore-dangle -- xterm.js names its internal properties this way. */

type Viewport = {
  _latestYDisp: number | undefined;
  _register(disposable: unknown): unknown;
  _renderService: { onDimensionsChange(listener: () => void): unknown };
  queueSync(): void;
};

function isViewport(value: unknown): value is Viewport {
  if (typeof value !== "object" || value === null) return false;
  const service: unknown = Reflect.get(value, "_renderService");
  return (
    typeof Reflect.get(value, "queueSync") === "function" &&
    typeof Reflect.get(value, "_register") === "function" &&
    typeof service === "object" &&
    service !== null &&
    typeof Reflect.get(service, "onDimensionsChange") === "function"
  );
}

/**
 * Tells the scrollbar of a terminal just opened how many rows there are.
 * xterm.js 6.0.0 does that only when rows are added, so a terminal filled
 * before it was opened does not scroll by the wheel. The same when the size
 * of a cell changes.
 */
export function syncViewport(terminal: object): void {
  const core: unknown = Reflect.get(terminal, "_core");
  if (typeof core !== "object" || core === null) return;
  const viewport: unknown = Reflect.get(core, "_viewport");
  if (!isViewport(viewport)) return;
  const sync = () => {
    // It moves only to a position other than the last one it noted.
    viewport._latestYDisp = undefined;
    viewport.queueSync();
  };
  viewport._register(viewport._renderService.onDimensionsChange(sync));
  sync();
}
