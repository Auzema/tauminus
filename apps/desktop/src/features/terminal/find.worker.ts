// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Runs a terminal's find off the page: a regular expression that
// backtracks for minutes stalls this worker, which the page stops, and
// never the window.

import { FinderCore, type ToFinder } from "./find-worker-core.ts";

const core = new FinderCore();

addEventListener("message", (message: MessageEvent<ToFinder>) => {
  core.handle(message.data, (reply) => postMessage(reply));
});
