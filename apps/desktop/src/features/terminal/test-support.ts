// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Waits for tests that search with Find's real worker.

/**
 * How long a test waits for a reply that needs a new Find worker: the first
 * search after Find opens, a reopen (close drops the worker), a return to a
 * pane hidden while a search ran (hiding drops it too), and the next search
 * after one stopped at its deadline. The worker loads its module from the dev
 * server, and with several test files sharing the browser a start has taken
 * 2 s; find-session allows a start 15 s (`STARTUP_MS`). Replies from a
 * running worker keep `vi.waitFor`'s 1 s default.
 */
export const FIRST_REPLY_MS = 5000;

/** `FIRST_REPLY_MS` as `vi.waitFor` options. */
export const FIRST_REPLY = { timeout: FIRST_REPLY_MS };
