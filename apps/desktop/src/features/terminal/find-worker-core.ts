// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * The find worker's state and its messages: a copy of the terminal's
 * logical lines, kept in step by `sync`, and the searches run over it. In
 * the worker a pattern that backtracks for minutes stalls only the worker,
 * which the page stops at its deadline.
 */

import {
  type FoundPage,
  type IndexedLine,
  MAX_MATCHES,
  type SearchKey,
  lineAtOrAfter,
  searchLines,
} from "./find.ts";

export type ToFinder =
  | {
      readonly type: "sync";
      /** Drop every line first: the index was read again from the start. */
      readonly reset: boolean;
      /** Drop the lines that start before this row: the scrollback trimmed them. */
      readonly dropBefore: number;
      /** Replace rows from here on, including the tail of a line that crosses this row. */
      readonly dropFrom: number;
      /** Lines to add at the end, in order. */
      readonly lines: readonly IndexedLine[];
    }
  | {
      readonly type: "search";
      readonly id: number;
      readonly source: string;
      readonly flags: string;
      /** Absolute rows, and offsets in their text: only what lies between is searched. */
      readonly from: number;
      readonly fromAt: number;
      readonly to: number;
      readonly toAt: number | undefined;
      /** Also paint this visible range when navigation's page cannot cover it. */
      readonly viewport?: { readonly top: number; readonly bottom: number };
      /** The match made current. */
      readonly key: SearchKey;
      /** The absolute row the matches held are around; without it, around the current one. */
      readonly around: number | undefined;
    };

export type FinderSync = Extract<ToFinder, { type: "sync" }>;

export type FromFinder =
  /** The search begins: its deadline starts now, not while the worker loaded or read lines. */
  | { readonly type: "started"; readonly id: number }
  | ({ readonly type: "found"; readonly id: number } & FoundPage);

/** Dropped lines are let go of once there are this many and they are half the list. */
const COMPACT_AT = 4096;

/** `line` from its row `row` on, as a line of its own. O(text). */
function rowsFrom(line: IndexedLine, row: number): IndexedLine {
  const cut = line.breaks[row - 1] ?? 0;
  return {
    start: line.start + row,
    breaks: line.breaks.slice(row).map((at) => at - cut),
    text: line.text.slice(cut),
  };
}

export class FinderCore {
  #lines: IndexedLine[] = [];
  /** Lines before this index are dropped. */
  #first = 0;

  /** Lines held, for tests. */
  get size(): number {
    return this.#lines.length - this.#first;
  }

  /** Takes a message, posting what it answers. */
  handle(message: ToFinder, post: (reply: FromFinder) => void): void {
    if (message.type === "sync") {
      this.#sync(message);
      return;
    }
    post({ type: "started", id: message.id });
    const pattern = new RegExp(message.source, message.flags);
    const page = searchLines(
      this.#lines,
      this.#first,
      pattern,
      message,
      message.key,
      message.around,
      MAX_MATCHES,
    );
    post({ type: "found", id: message.id, ...page });
  }

  /** O(lines added + log lines), and O(lines) now and then to let dropped ones go. */
  #sync(message: FinderSync): void {
    if (message.reset) {
      this.#lines = [];
      this.#first = 0;
    }
    const lines = this.#lines;
    while (this.#first < lines.length) {
      const line = lines[this.#first];
      if (!line || line.start >= message.dropBefore) break;
      // A line the trim took the first rows of: its rows left are a line from the top row.
      const gone = message.dropBefore - line.start;
      if (gone <= line.breaks.length) {
        lines[this.#first] = rowsFrom(line, gone);
        break;
      }
      this.#first += 1;
    }
    lines.length = Math.max(this.#first, lineAtOrAfter(lines, this.#first, message.dropFrom));
    // A replacement beginning inside a wrapped line retains its prefix.
    // Join here so anchors, lookaround and matches see the whole line,
    // without sending scrollback text from the page again on each write.
    const prior = lines.length > this.#first ? lines.at(-1) : undefined;
    const rows = message.dropFrom - (prior?.start ?? 0);
    const offset = prior?.breaks[rows - 1];
    for (const line of message.lines) {
      if (prior && offset !== undefined && line.start === message.dropFrom) {
        const breaks = prior.breaks.slice(0, rows);
        for (const end of line.breaks) breaks.push(offset + end);
        lines[lines.length - 1] = {
          start: prior.start,
          breaks,
          text: prior.text.slice(0, offset) + line.text,
        };
      } else {
        lines.push(line);
      }
    }
    if (this.#first >= COMPACT_AT && this.#first * 2 >= lines.length) {
      this.#lines = lines.slice(this.#first);
      this.#first = 0;
    }
  }
}
