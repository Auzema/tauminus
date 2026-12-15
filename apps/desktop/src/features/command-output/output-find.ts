// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Find in the part of a kept output the viewer shows, in the pane's find
 * worker (`features/terminal/find-worker-core.ts`): a part no longer
 * changes once drawn, so its logical lines are read and sent to the worker
 * once, at its first search, and each search after asks only for the next
 * match. A search answered after another part was drawn is dropped. A match
 * is selected and scrolled to on the page.
 */

import {
  type FindHit,
  type FoundPage,
  type IndexedLine,
  compileQuery,
} from "@/features/terminal/find.ts";
import { type IndexBuffer, linePlaces, runsOf } from "@/features/terminal/find-index.ts";
import { type MakeRunner, workerRunner } from "@/features/terminal/find-session.ts";
import type { FromFinder } from "@/features/terminal/find-worker-core.ts";

/** Anything past printable ASCII, which is NFC already. */
const NOT_ASCII = /[^ -~]/u;

/** A match's place: the line it is in, by its first buffer row, and its offset there. */
export interface FoundAt {
  readonly line: number;
  readonly start: number;
}

/** The parts of an xterm.js `Terminal` the find uses. */
export interface FoundTerminal {
  readonly cols: number;
  readonly rows: number;
  readonly buffer: { readonly active: IndexBuffer & { readonly viewportY: number } };
  select(column: number, row: number, length: number): void;
  scrollToLine(line: number): void;
}

/** One row's text as the pane's index reads it: NFC, its empty end left out. */
function rowText(buffer: IndexBuffer, row: number): string {
  const text = buffer.getLine(row)?.translateToString(true) ?? "";
  return NOT_ASCII.test(text) ? text.normalize("NFC") : text;
}

/** The buffer's logical lines from row `top` down, wrapped rows joined. O(rows × cols). */
function readLines(buffer: IndexBuffer, top: number): IndexedLine[] {
  const lines: IndexedLine[] = [];
  let at = Math.max(0, top);
  while (at < buffer.length) {
    const start = at;
    const breaks: number[] = [];
    let text = rowText(buffer, at);
    at += 1;
    while (at < buffer.length && buffer.getLine(at)?.isWrapped) {
      breaks.push(text.length);
      text += rowText(buffer, at);
      at += 1;
    }
    lines.push({ start, breaks, text });
  }
  return lines;
}

/** A match, and whether the search came round past the part's end to reach it. */
export type Found = { readonly hit: FindHit; readonly wrapped: boolean } | undefined;

/** How long a search may take before the worker is let go of, in ms. */
const DEADLINE_MS = 5000;

interface Waiting {
  readonly part: number;
  readonly resolve: (answer: FoundPage | "stale" | "failed") => void;
  readonly timer: ReturnType<typeof setTimeout>;
}

/** The viewer's find: one worker, holding the lines of the part shown. */
export class OutputFind {
  readonly #makeRunner: MakeRunner;
  readonly #deadlineMs: number;
  #runner: ReturnType<MakeRunner> | undefined;
  /** Goes up each time the viewer draws another part. */
  #part = 0;
  /** The part whose lines the worker holds. */
  #synced = -1;
  #nextId = 0;
  readonly #waiting = new Map<number, Waiting>();

  constructor(options: { readonly runner?: MakeRunner; readonly deadlineMs?: number } = {}) {
    this.#makeRunner = options.runner ?? workerRunner;
    this.#deadlineMs = options.deadlineMs ?? DEADLINE_MS;
  }

  /**
   * The viewer draws another part: the lines the worker holds, and any
   * search on its way, are the old part's.
   */
  drawn(): void {
    this.#part += 1;
    this.#settle("stale");
  }

  /**
   * The next match of `text`, ignoring case, after `from` (or before it,
   * `back`), or the first (last) without one, in the part `term` shows,
   * read from buffer row `top`: the rows above it are only the parts
   * before's. `"stale"` when another part was drawn before the answer came,
   * and `"failed"` when the worker could not answer. Reads the part once.
   */
  async find(
    term: FoundTerminal,
    text: string,
    from: FoundAt | undefined,
    back: boolean,
    top = 0,
  ): Promise<Found | "stale" | "failed"> {
    const pattern = compileQuery({ term: text, matchCase: false, regex: false });
    if (!pattern || "error" in pattern) return undefined;
    const runner = this.#runnerNow();
    const part = this.#part;
    const buffer = term.buffer.active;
    if (this.#synced !== part) {
      runner.post({
        type: "sync",
        reset: true,
        dropBefore: 0,
        dropFrom: 0,
        lines: readLines(buffer, top),
      });
      this.#synced = part;
    }
    const place = from ?? { line: back ? Number.MAX_SAFE_INTEGER : -1, start: 0 };
    const id = ++this.#nextId;
    const answer = new Promise<FoundPage | "stale" | "failed">((resolve) => {
      const timer = setTimeout(() => this.#fail(), this.#deadlineMs);
      this.#waiting.set(id, { part, resolve, timer });
    });
    runner.post({
      type: "search",
      id,
      source: pattern.source,
      flags: pattern.flags,
      from: Math.max(0, top),
      fromAt: 0,
      to: Math.max(0, buffer.length - 1),
      toAt: undefined,
      key: { line: place.line, start: place.start, after: back ? -1 : 1 },
      around: undefined,
    });
    const page = await answer;
    if (page === "stale" || page === "failed") return page;
    const hit = page.currentHit;
    if (!hit) return undefined;
    const order = hit.line - place.line || hit.start - place.start;
    return { hit, wrapped: back ? order >= 0 : order <= 0 };
  }

  dispose(): void {
    this.#part += 1;
    this.#settle("stale");
    this.#runner?.terminate();
    this.#runner = undefined;
  }

  #runnerNow(): ReturnType<MakeRunner> {
    if (this.#runner) return this.#runner;
    const runner = this.#makeRunner(
      (reply) => this.#reply(reply),
      () => {
        if (this.#runner === runner) this.#fail();
      },
    );
    this.#runner = runner;
    this.#synced = -1;
    return runner;
  }

  #reply(reply: FromFinder): void {
    if (reply.type !== "found") return;
    const waiting = this.#waiting.get(reply.id);
    if (!waiting) return;
    this.#waiting.delete(reply.id);
    clearTimeout(waiting.timer);
    waiting.resolve(waiting.part === this.#part ? reply : "stale");
  }

  /** The worker broke, or took too long: it goes, and the next search starts another. */
  #fail(): void {
    this.#runner?.terminate();
    this.#runner = undefined;
    this.#synced = -1;
    this.#settle("failed");
  }

  #settle(answer: "stale" | "failed"): void {
    for (const waiting of this.#waiting.values()) {
      clearTimeout(waiting.timer);
      waiting.resolve(answer);
    }
    this.#waiting.clear();
  }
}

/** Selects `hit` and scrolls it into view when it is out of it. */
export function selectHit(term: FoundTerminal, hit: FindHit): void {
  const buffer = term.buffer.active;
  const places = linePlaces(buffer, hit.line, hit.lastRow - hit.line + 1);
  const runs = runsOf(places, hit.start, hit.end);
  const first = runs[0];
  const last = runs.at(-1);
  if (!first || !last) return;
  const length = (last.row - first.row) * term.cols + last.x + last.width - first.x;
  term.select(first.x, first.row, length);
  const top = buffer.viewportY;
  if (first.row < top || last.row >= top + term.rows) {
    term.scrollToLine(Math.max(0, first.row - Math.floor(term.rows / 2)));
  }
}
