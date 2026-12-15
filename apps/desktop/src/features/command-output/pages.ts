// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * A kept output split into parts the viewer draws one at a time, so no
 * part of a long output is pushed out of the viewer's scrollback: the
 * first lines stay as reachable, and as findable, as the last.
 */

import type { OutputRecord } from "./records.ts";

/** Rows in one part, past which it ends at the next line end. */
export const PART_ROWS = 10_000;
/**
 * A part ends here even inside a line, between characters: with a repeat
 * and the screen's rows, well inside the viewer's scrollback of 50,000.
 */
export const PART_MAX_ROWS = 40_000;
/** Output bytes in one part, past which it ends at the next line end. */
export const PART_BYTES = 1024 * 1024;
/** A part ends here even inside a line, between characters. */
export const PART_MAX_BYTES = 2 * PART_BYTES;
/**
 * Most rows the viewer's screen has. A repeat (`CSI n b`) of more than a
 * screenful is dropped, so one repeat draws at most this many rows.
 */
export const MAX_SCREEN_ROWS = 200;

const BELL = 0x07;
const TAB = 0x09;
const NEWLINE = 0x0a;
const VERTICAL_TAB = 0x0b;
const FORM_FEED = 0x0c;
const RETURN = 0x0d;
const CANCEL = 0x18;
const SUBSTITUTE = 0x1a;
const ESC = 0x1b;
/** The lead byte of U+0080 to U+00BF: with 0x80 to 0x9F after it, a C1 control. */
const C1_LEAD = 0xc2;
/** Columns between the terminal's tab stops until a program sets its own. */
const TAB_COLUMNS = 8;
/**
 * CSI finals that can move the cursor right, or to anywhere on its row:
 * forward (CUF), to a column (CHA, HPA), forward by (HPR), to a row and
 * column (CUP, HVP), to the next tab stop (CHT), and restore (SCORC).
 */
const MOVES_ALONG = new Set([0x43, 0x47, 0x60, 0x61, 0x48, 0x66, 0x49, 0x75]);
/** Larger parameters change nothing the count needs. */
const MAX_PARAM = 1_000_000_000;

export interface Part {
  /** The width output is drawn at in the part; unset before the first size. */
  cols: number | undefined;
  /** In order, as the file has them. */
  records: OutputRecord[];
  bytes: number;
  /**
   * Rows the part's output takes at its width, never fewer than the
   * terminal draws: a character past ASCII as two columns, a repeat as the
   * cells it draws, a move along the row or a tab past the stops a program
   * set as reaching the last column, and each line feed, index and scroll
   * as a row.
   */
  rows: number;
  /** The column the next character goes in. */
  column: number;
}

/** Where the count stands in the output's control sequences, as xterm.js reads them. */
interface Scan {
  mode:
    | "ground"
    | "c1"
    | "escape"
    | "intermediate"
    | "csi"
    | "string"
    | "stringEscape"
    | "stringC1";
  /** The CSI parameter being read, and the first one once it is read. */
  param: number;
  first: number | undefined;
  /** The columns of the last character drawn, which a repeat draws again. */
  last: number;
  /** A program set or cleared tab stops: a tab may go to the last column. */
  tabsSet: boolean;
}

/** Splits records into parts as they are read. O(bytes) in all. */
export class Parts {
  /** The part output goes to now: always the last of `parts`. */
  #last: Part = { cols: undefined, records: [], bytes: 0, rows: 0, column: 0 };
  readonly parts: Part[] = [this.#last];
  #cols: number | undefined;
  /** The last part is full: output from now on starts the next. */
  #full = false;
  /** Sizes for the next part, which starts with them. */
  #deferred: OutputRecord[] = [];
  readonly #scan: Scan = { mode: "ground", param: 0, first: undefined, last: 1, tabsSet: false };

  add(record: OutputRecord): void {
    if (record.kind === "begin" || record.kind === "resize") {
      const changed = this.#cols !== undefined && record.cols !== this.#cols;
      this.#cols = record.cols;
      // Lines drawn reflow at a new width, past the rows they were counted
      // at: a part keeps one width, and the next starts at the new one.
      if (record.kind === "resize" && changed && this.#last.bytes > 0) this.#full = true;
      if (this.#full) this.#deferred.push(record);
      else this.#last.records.push(record);
      return;
    }
    if (record.kind !== "bytes") {
      this.#last.records.push(record);
      return;
    }
    let bytes = record.bytes;
    while (bytes.length > 0) {
      if (this.#full) {
        // The viewer draws the next part on from the state this one ends
        // in: the cursor stays in its column, past the last at a new width.
        this.#last = {
          cols: this.#cols,
          records: this.#deferred,
          bytes: 0,
          rows: 0,
          column: Math.min(this.#last.column, Math.max(1, this.#cols ?? 80)),
        };
        this.parts.push(this.#last);
        this.#deferred = [];
        this.#full = false;
      }
      const part = this.#last;
      const cut = cutAt(part, bytes, Math.max(1, this.#cols ?? 80), this.#scan);
      const piece = cut < 0 ? bytes : bytes.subarray(0, cut);
      if (piece.length > 0) {
        part.records.push({ kind: "bytes", bytes: piece });
        part.bytes += piece.length;
      }
      if (cut < 0) break;
      this.#full = true;
      bytes = bytes.subarray(cut);
    }
  }
}

/**
 * Counts `bytes` into `part`'s rows at `width` columns, and says where the
 * part is full within them, or -1 when all of them fit. A part ends after
 * a line feed, or between characters outside any sequence, so each part
 * draws on its own.
 */
function cutAt(part: Part, bytes: Uint8Array, width: number, scan: Scan): number {
  for (let at = 0; at < bytes.length; at++) {
    const byte = bytes[at] ?? 0;
    // Before a sequence only past a margin: a repeat there draws the
    // character before it, which the next part would not have.
    const margin = byte === ESC ? 1 : 0;
    if (
      scan.mode === "ground" &&
      (byte & 0xc0) !== 0x80 &&
      (part.rows >= PART_MAX_ROWS + margin * MAX_SCREEN_ROWS ||
        part.bytes + at >= PART_MAX_BYTES + margin * PART_MAX_BYTES)
    )
      return at;
    if (
      step(part, scan, byte, width) &&
      (part.rows >= PART_ROWS || part.bytes + at + 1 >= PART_BYTES)
    )
      return at + 1;
  }
  return -1;
}

/** Counts one byte; whether it was a line feed outside any sequence. */
function step(part: Part, scan: Scan, byte: number, width: number): boolean {
  switch (scan.mode) {
    case "ground":
      return ground(part, scan, byte, width);
    case "c1":
      scan.mode = "ground";
      if (byte >= 0x80 && byte <= 0x9f) {
        c1(part, scan, byte, width);
        return false;
      }
      // U+00A0 to U+00BF, or a lone lead byte xterm.js draws as one.
      draw(part, scan, 2, width);
      return (byte & 0xc0) === 0x80 ? false : ground(part, scan, byte, width);
    case "string":
      if (byte === BELL || byte === CANCEL || byte === SUBSTITUTE) scan.mode = "ground";
      else if (byte === ESC) scan.mode = "stringEscape";
      else if (byte === C1_LEAD) scan.mode = "stringC1";
      return false;
    case "stringC1":
      scan.mode = byte === 0x9c ? "ground" : "string";
      return false;
    case "stringEscape":
      if (byte === 0x5c) {
        scan.mode = "ground";
        return false;
      }
      // The ESC ended the string and starts what follows.
      scan.mode = "escape";
      return step(part, scan, byte, width);
    default:
      if (byte < 0x20) control(part, scan, byte, width);
      else if (scan.mode === "escape") escape(part, scan, byte, width);
      else if (scan.mode === "intermediate") {
        if (byte >= 0x30) scan.mode = "ground";
      } else csi(part, scan, byte, width);
      return false;
  }
}

/** A byte outside any sequence. */
function ground(part: Part, scan: Scan, byte: number, width: number): boolean {
  if (byte === NEWLINE || byte === VERTICAL_TAB || byte === FORM_FEED) {
    lineFeed(part, width);
    return byte === NEWLINE;
  }
  if (byte === RETURN) part.column = 0;
  else if (byte === ESC) scan.mode = "escape";
  else if (byte === C1_LEAD) scan.mode = "c1";
  else if (byte === TAB) tab(part, scan, width);
  else if (byte >= 0x20 && byte < 0x7f) draw(part, scan, 1, width);
  // The lead byte of a character that may be wide.
  else if (byte >= 0xc0) draw(part, scan, 2, width);
  return false;
}

/** A C0 control inside a sequence: run, as xterm.js runs it. */
function control(part: Part, scan: Scan, byte: number, width: number): void {
  if (byte === CANCEL || byte === SUBSTITUTE) scan.mode = "ground";
  else if (byte === ESC) scan.mode = "escape";
  else if (byte === NEWLINE || byte === VERTICAL_TAB || byte === FORM_FEED) lineFeed(part, width);
  else if (byte === RETURN) part.column = 0;
  else if (byte === TAB) tab(part, scan, width);
}

/**
 * A line feed or index: a row down, in the same column, as the viewer's
 * terminal does. Past the last column, where the next character would
 * wrap, the cursor comes back to the last one, so it does not.
 */
function lineFeed(part: Part, width: number): void {
  part.rows += 1;
  part.column = Math.min(part.column, width - 1);
}

/**
 * A tab: to the next stop, never past the last column. With the
 * terminal's own stops, every eighth column; once a program set or
 * cleared any, taken as the last column, the farthest a stop can be.
 */
function tab(part: Part, scan: Scan, width: number): void {
  const last = width - 1;
  part.column = scan.tabsSet
    ? Math.max(part.column, last)
    : Math.max(
        part.column,
        Math.min(last, (Math.floor(part.column / TAB_COLUMNS) + 1) * TAB_COLUMNS),
      );
}

function escape(part: Part, scan: Scan, byte: number, width: number): void {
  if (byte === 0x5b) startCsi(scan);
  else if (byte === 0x5d || byte === 0x50 || byte === 0x58 || byte === 0x5e || byte === 0x5f)
    scan.mode = "string";
  else if (byte < 0x30) scan.mode = "intermediate";
  else {
    scan.mode = "ground";
    // Index and next line scroll at the bottom.
    if (byte === 0x44 || byte === 0x45) lineFeed(part, width);
    if (byte === 0x45) part.column = 0;
    // A saved cursor can be restored anywhere along its row.
    if (byte === 0x38) part.column = width;
    // HTS sets a tab stop.
    if (byte === 0x48) scan.tabsSet = true;
  }
}

/** A C1 control, from `C2 xx`. */
function c1(part: Part, scan: Scan, code: number, width: number): void {
  if (code === 0x9b) startCsi(scan);
  else if (code === 0x9d || code === 0x90 || code === 0x98 || code === 0x9e || code === 0x9f)
    scan.mode = "string";
  else if (code === 0x84 || code === 0x85) {
    lineFeed(part, width);
    if (code === 0x85) part.column = 0;
  } else if (code === 0x88) scan.tabsSet = true;
}

function startCsi(scan: Scan): void {
  scan.mode = "csi";
  scan.param = 0;
  scan.first = undefined;
}

function csi(part: Part, scan: Scan, byte: number, width: number): void {
  if (byte >= 0x30 && byte <= 0x39) {
    scan.param = Math.min(MAX_PARAM, scan.param * 10 + byte - 0x30);
    return;
  }
  if (byte === 0x3b || byte === 0x3a) {
    scan.first ??= scan.param;
    scan.param = 0;
    return;
  }
  if (byte < 0x40) return;
  scan.mode = "ground";
  if (byte > 0x7e) return;
  const first = scan.first ?? scan.param;
  const count = first > 0 ? first : 1;
  // A repeat draws the last character again; a scroll may push rows up.
  if (byte === 0x62) repeat(part, scan, Math.min(count, width * MAX_SCREEN_ROWS), width);
  else if (byte === 0x53) part.rows += Math.min(count, MAX_SCREEN_ROWS);
  // A move along the row, or to a place, can leave the cursor at the
  // last column: taken as there, the next character wraps.
  else if (MOVES_ALONG.has(byte)) part.column = width;
  // TBC clears tab stops; CTC and DECST8C set or clear them.
  else if (byte === 0x67 || byte === 0x57) scan.tabsSet = true;
}

/** One character of `columns`, wrapping at `width` as the terminal does. */
function draw(part: Part, scan: Scan, columns: number, width: number): void {
  scan.last = columns;
  if (part.column + columns > width) {
    part.rows += 1;
    part.column = 0;
  }
  part.column += columns;
}

/** The last character, `count` more times. O(1). */
function repeat(part: Part, scan: Scan, count: number, width: number): void {
  const columns = scan.last;
  const perRow = Math.max(1, Math.floor(width / columns));
  const room = Math.max(0, Math.floor((width - part.column) / columns));
  if (count <= room) {
    part.column += count * columns;
    return;
  }
  const rest = count - room;
  const rows = Math.ceil(rest / perRow);
  part.rows += rows;
  part.column = (rest - (rows - 1) * perRow) * columns;
}

/** Sequences and control characters but line ends: the terminal draws none of them. */
const SEQUENCES =
  // oxlint-disable-next-line no-control-regex -- matching controls is the point
  /\u001b(?:\[[0-?]*[ -/]*[@-~]|\][^\u0007\u001b]*(?:\u0007|\u001b\\)?|[ -/]*[0-~])|[\u0000-\u0008\u000b-\u001f\u007f]/gu;

/** A part's text as Find reads it, lower-cased: its sequences left out. O(bytes). */
export function partText(part: Part): string {
  const decoder = new TextDecoder();
  let text = "";
  for (const record of part.records) {
    if (record.kind === "bytes") text += decoder.decode(record.bytes, { stream: true });
  }
  text += decoder.decode();
  return text.replace(SEQUENCES, "").toLowerCase();
}
