// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * The page's side of a terminal's find index: reads the buffer's logical
 * lines as text for the find worker, and keeps that copy in step as output
 * comes. Scrollback rows never change, so after the first read only the
 * rows from the last screen's top down are read again; trimming at the top
 * is followed with a marker on the last scrollback row, which only a trim
 * moves. A line the trim took the first rows of goes on as the line its
 * rows left make, as a fresh read takes them. A resize, a cleared scrollback, a reset or the other screen reads
 * everything again.
 *
 * Cells are found only for the lines a match is drawn on, by walking them
 * the way xterm.js turns a row into text.
 */

import type { IMarker } from "@xterm/xterm";

import type { IndexedLine } from "./find.ts";
import type { FinderSync } from "./find-worker-core.ts";

interface IndexRow {
  readonly isWrapped: boolean;
  /** Cells in the row. */
  readonly length: number;
  translateToString(trimRight?: boolean, startColumn?: number, endColumn?: number): string;
  getCell(x: number): { getChars(): string; getWidth(): number } | undefined;
}

export interface IndexBuffer {
  readonly type: "normal" | "alternate";
  readonly length: number;
  readonly baseY: number;
  readonly cursorY: number;
  getLine(y: number): IndexRow | undefined;
}

export interface IndexTerminal {
  readonly buffer: { readonly active: IndexBuffer };
  readonly cols: number;
  readonly rows: number;
  registerMarker(cursorYOffset: number): IMarker | undefined;
}

/** A cell one UTF-16 unit of a line's text is in, by buffer row. */
export interface CellPlace {
  readonly row: number;
  readonly col: number;
  readonly width: number;
}

/** Cells a match covers on one row, by buffer row. */
export interface CellRun {
  readonly row: number;
  readonly x: number;
  readonly width: number;
}

/** Dropped lines are let go of once there are this many and they are half the list. */
const COMPACT_AT = 4096;
/** Anything past printable ASCII, which is NFC already. */
const NOT_ASCII = /[^ -~]/u;

/** One row's text as the index reads it: NFC, so the term finds composed and decomposed text alike. */
function rowText(row: IndexRow | undefined): string {
  const text = row?.translateToString(true) ?? "";
  return NOT_ASCII.test(text) ? text.normalize("NFC") : text;
}

export class LineIndex {
  readonly #term: IndexTerminal;
  #valid = false;
  /** Goes up each time the index is read again from the start: rows from before mean nothing then. */
  #epoch = 0;
  #type: IndexBuffer["type"] = "normal";
  #cols = 0;
  #rows = 0;
  /** Rows trimmed off the top since the index began: absolute row = buffer row + this. */
  #trimmed = 0;
  #sentinel: IMarker | undefined;
  #sentinelRow = 0;
  /** The absolute row from which rows could still change at the last read: the screen's top then. */
  #mutableFrom = 0;
  // Only the rows still open to writes need their text checked before painting.
  #screen = new Map<number, string>();
  // The cell of each unit of those rows past ASCII, whose units and cells differ.
  #cells = new Map<number, readonly number[]>();
  // Keep the worker's row offsets for wrapped lines so a redraw can skip offscreen text.
  #starts: number[] = [];
  #breaks: (number[] | undefined)[] = [];
  #lengths: number[] = [];
  #first = 0;

  constructor(term: IndexTerminal) {
    this.#term = term;
  }

  get epoch(): number {
    return this.#epoch;
  }

  /** Mutable rows at the last read, by absolute row. A new read takes a new snapshot. */
  get screen(): ReadonlyMap<number, string> {
    return this.#screen;
  }

  /**
   * For the rows `screen` holds that are past ASCII, the column of each
   * UTF-16 unit of their text as read; in an ASCII row, unit and column
   * are one. Output can rewrite a row after the read, so a match found in
   * that text keeps its cell through it.
   */
  get cells(): ReadonlyMap<number, readonly number[]> {
    return this.#cells;
  }

  /** Lines held, for tests. */
  get size(): number {
    return this.#starts.length - this.#first;
  }

  /** The next read starts over, as after a reset, whose buffer keeps the old markers. */
  invalidate(): void {
    this.#valid = false;
    this.#sentinel?.dispose();
    this.#sentinel = undefined;
  }

  /** Lets go of what the index holds, as when the find closes; the next read starts over. */
  release(): void {
    this.invalidate();
    this.#screen.clear();
    this.#cells.clear();
    this.#starts = [];
    this.#breaks = [];
    this.#lengths = [];
    this.#first = 0;
  }

  dispose(): void {
    this.release();
  }

  /** Whether the index was read at the terminal's size and screen now: rows mean what they meant. */
  fits(): boolean {
    const term = this.#term;
    return (
      this.#valid &&
      term.cols === this.#cols &&
      term.rows === this.#rows &&
      term.buffer.active.type === this.#type
    );
  }

  /**
   * Rows trimmed since the index began, as the marker says now, or
   * `undefined` once the index cannot tell and must be read again. O(1).
   */
  trimmed(): number | undefined {
    const sentinel = this.#sentinel;
    if (!this.#valid || sentinel?.isDisposed) return undefined;
    // A screen without marker support uses buffer rows for this snapshot.
    // It starts over at the next read, even if no trim was observed.
    if (!sentinel) return 0;
    const buffer = this.#term.buffer.active;
    const shift = this.#sentinelRow - sentinel.line;
    // Only a trim moves the marker, and only up; and the screen's top, in
    // absolute rows, only goes down the buffer. Clearing the terminal keeps
    // the markers where they were in a shorter buffer: it breaks both.
    if (
      shift < 0 ||
      buffer.type !== this.#type ||
      sentinel.line >= buffer.length ||
      buffer.baseY + this.#trimmed + shift < this.#mutableFrom
    ) {
      this.invalidate();
      return undefined;
    }
    this.#trimmed += shift;
    this.#sentinelRow = sentinel.line;
    return this.#trimmed;
  }

  /**
   * Brings the index up to the buffer, and says what the worker's copy
   * must do to follow. O(rows read again × cols): after the first read,
   * the rows from the last screen's top down.
   */
  refresh(reset = false): FinderSync {
    const term = this.#term;
    const buffer = term.buffer.active;
    const trimmed = this.trimmed();
    if (
      reset ||
      !this.#sentinel ||
      trimmed === undefined ||
      buffer.type !== this.#type ||
      term.cols !== this.#cols ||
      term.rows !== this.#rows
    ) {
      return this.#rebuild();
    }
    // Lines the trim took whole; one it took the first rows of goes on from the top row, as
    // a fresh read would take it.
    while (this.#first < this.#starts.length && (this.#starts[this.#first] ?? 0) < trimmed) {
      const start = this.#starts[this.#first] ?? 0;
      const breaks = this.#breaks[this.#first];
      const gone = trimmed - start;
      const cut = breaks?.[gone - 1];
      if (breaks && cut !== undefined) {
        this.#starts[this.#first] = trimmed;
        this.#breaks[this.#first] =
          gone === breaks.length ? undefined : breaks.slice(gone).map((at) => at - cut);
        this.#lengths[this.#first] = (this.#lengths[this.#first] ?? 0) - cut;
        break;
      }
      this.#first += 1;
    }
    // A wrapped line can span the whole scrollback. Keep its immutable
    // prefix on both sides and replace only the rows from the screen on.
    // If a redraw removed the wrap itself, read both pieces afresh.
    let from = Math.max(this.#mutableFrom, trimmed);
    const holding = this.#lineBefore(from);
    if (holding >= 0 && !buffer.getLine(from - trimmed)?.isWrapped) {
      const start = this.#starts[holding] ?? 0;
      if (start + (this.#breaks[holding]?.length ?? 0) >= from) from = start;
    }
    this.#truncate(from);
    const lines = this.#read(buffer, from - trimmed, trimmed);
    this.#settle();
    return { type: "sync", reset: false, dropBefore: trimmed, dropFrom: from, lines };
  }

  /** The line that starts on absolute row `start`: its rows and text length. O(log n). */
  line(start: number): { rows: number; length: number; breaks?: readonly number[] } | undefined {
    let low = this.#first;
    let high = this.#starts.length;
    while (low < high) {
      const middle = (low + high) >> 1;
      if ((this.#starts[middle] ?? 0) < start) low = middle + 1;
      else high = middle;
    }
    if (this.#starts[low] !== start) return undefined;
    const breaks = this.#breaks[low];
    const length = this.#lengths[low] ?? 0;
    return breaks ? { rows: breaks.length + 1, length, breaks } : { rows: 1, length };
  }

  #rebuild(): FinderSync {
    const term = this.#term;
    this.invalidate();
    this.#epoch += 1;
    this.#valid = true;
    this.#type = term.buffer.active.type;
    this.#cols = term.cols;
    this.#rows = term.rows;
    this.#trimmed = 0;
    this.#starts = [];
    this.#breaks = [];
    this.#lengths = [];
    this.#first = 0;
    const lines = this.#read(term.buffer.active, 0, 0);
    this.#settle();
    return { type: "sync", reset: true, dropBefore: 0, dropFrom: 0, lines };
  }

  /** After a read: rows from the screen's top may change, and the marker goes on the row above it. */
  #settle(): void {
    const term = this.#term;
    const buffer = term.buffer.active;
    this.#mutableFrom = buffer.baseY + this.#trimmed;
    this.#sentinel?.dispose();
    // The last scrollback row: lines inserted on the screen never move it.
    // Without scrollback, the top row, which an insert there would move
    // down, and the index then reads everything again.
    const row = Math.max(0, buffer.baseY - 1);
    this.#sentinel = term.registerMarker(row - (buffer.baseY + buffer.cursorY));
    this.#sentinelRow = row;
    if (this.#first >= COMPACT_AT && this.#first * 2 >= this.#starts.length) {
      this.#starts = this.#starts.slice(this.#first);
      this.#breaks = this.#breaks.slice(this.#first);
      this.#lengths = this.#lengths.slice(this.#first);
      this.#first = 0;
    }
  }

  /** Reads the lines from buffer row `row` to the end. O(rows × cols). */
  #read(buffer: IndexBuffer, row: number, trimmed: number): IndexedLine[] {
    const lines: IndexedLine[] = [];
    this.#screen = new Map();
    this.#cells = new Map();
    const read = (at: number) => {
      const text = rowText(buffer.getLine(at));
      if (at >= buffer.baseY) {
        this.#screen.set(at + trimmed, text);
        // O(cols), only for a screen row past ASCII.
        if (NOT_ASCII.test(text)) {
          this.#cells.set(
            at + trimmed,
            linePlaces(buffer, at, 1).map((place) => place.col),
          );
        }
      }
      return text;
    };
    let at = Math.max(0, row);
    while (at < buffer.length) {
      const first = at;
      const breaks: number[] = [];
      let text = read(at);
      at += 1;
      while (at < buffer.length && buffer.getLine(at)?.isWrapped) {
        breaks.push(text.length);
        text += read(at);
        at += 1;
      }
      lines.push({ start: first + trimmed, breaks, text });
      const prior = this.#starts.length - 1;
      const kept = first === row && prior >= this.#first ? this.#breaks[prior] : undefined;
      const rows = first + trimmed - (this.#starts[prior] ?? 0);
      const offset = kept?.[rows - 1];
      if (kept && offset !== undefined) {
        kept.length = rows;
        for (const end of breaks) kept.push(offset + end);
        this.#lengths[prior] = offset + text.length;
      } else {
        this.#starts.push(first + trimmed);
        // Future refreshes can edit our offsets without mutating the sync message.
        this.#breaks.push(breaks.length ? breaks.slice() : undefined);
        this.#lengths.push(text.length);
      }
    }
    return lines;
  }

  /** The last line starting before absolute row `row`, or -1. O(log n). */
  #lineBefore(row: number): number {
    let low = this.#first;
    let high = this.#starts.length;
    while (low < high) {
      const middle = (low + high) >> 1;
      if ((this.#starts[middle] ?? 0) < row) low = middle + 1;
      else high = middle;
    }
    return low - 1 >= this.#first ? low - 1 : -1;
  }

  /** Drops the lines starting at absolute row `row` or after. */
  #truncate(row: number): void {
    const keep = this.#lineBefore(row) + 1;
    const at = Math.max(this.#first, keep);
    this.#starts.length = at;
    this.#breaks.length = at;
    this.#lengths.length = at;
  }
}

/**
 * The cell of each UTF-16 unit of the logical line on buffer rows `row` to
 * `row + rows - 1`, in the text the index read: xterm.js's own walk, an
 * empty cell as a space and the empty cells ending a row left out, each
 * cell NFC. O(rows × cols).
 */
export function linePlaces(buffer: IndexBuffer, row: number, rows: number): CellPlace[] {
  const places: CellPlace[] = [];
  for (let at = row; at < row + rows; at += 1) {
    const line = buffer.getLine(at);
    if (!line) break;
    let end = 0;
    for (let col = line.length - 1; col >= 0; col -= 1) {
      const cell = line.getCell(col);
      if (cell && cell.getChars() !== "") {
        end = col + Math.max(1, cell.getWidth());
        break;
      }
    }
    for (let col = 0; col < end;) {
      const cell = line.getCell(col);
      const width = cell?.getWidth() ?? 1;
      const raw = cell?.getChars() || " ";
      const chars = NOT_ASCII.test(raw) ? raw.normalize("NFC") : raw;
      for (let unit = 0; unit < chars.length; unit += 1) {
        places.push({ row: at, col, width: Math.max(1, width) });
      }
      col += width || 1;
    }
  }
  return places;
}

/**
 * The UTF-16 offset of cell `col` in row `row`'s text as the index reads
 * it; past the text's end for a cell after it. O(cols).
 */
export function rowOffset(buffer: IndexBuffer, row: number, col: number): number {
  if (col <= 0) return 0;
  const text = buffer.getLine(row)?.translateToString(false, 0, col) ?? "";
  return (NOT_ASCII.test(text) ? text.normalize("NFC") : text).length;
}

/** The runs of cells units `start` to `end` of a line cover, one per row. O(end − start). */
export function runsOf(places: readonly CellPlace[], start: number, end: number): CellRun[] {
  const out: { row: number; x: number; width: number }[] = [];
  for (let unit = start; unit < end; unit += 1) {
    const place = places[unit];
    if (!place) continue;
    const last = out.at(-1);
    const right = place.col + place.width;
    if (last && last.row === place.row && place.col <= last.x + last.width) {
      last.width = Math.max(last.width, right - last.x);
    } else {
      out.push({ row: place.row, x: place.col, width: place.width });
    }
  }
  return out;
}
