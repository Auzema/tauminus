// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Finding text in a terminal's lines: the query, the pattern made of it,
 * and the search of logical lines (wrapped rows joined) that the find
 * worker runs. Pure, with no DOM and no xterm.js, so the worker can load
 * it. Rows are absolute: a buffer row plus the rows trimmed off the top of
 * the scrollback since the index began, so they stay put as the scrollback
 * moves.
 */

export interface FindQuery {
  readonly term: string;
  readonly matchCase: boolean;
  readonly regex: boolean;
}

/** One logical line: its first row, where each next row starts in its text, and the text. */
export interface IndexedLine {
  /** Absolute row of the line's first row. */
  readonly start: number;
  /** UTF-16 offsets in `text` where its second, third, … rows begin. */
  readonly breaks: readonly number[];
  readonly text: string;
}

/** One match: the line it is in, its UTF-16 range there, and the rows it starts and ends on. */
export interface FindHit {
  /** Absolute row of the line's first row. */
  readonly line: number;
  readonly start: number;
  readonly end: number;
  /** Absolute rows of the match's first and last characters. */
  readonly row: number;
  readonly lastRow: number;
  /** Its start's UTF-16 offset in its first row's text: a trim of the rows above keeps it. */
  readonly at: number;
}

/** Matches held at most: those around the view, or around the current one. */
export const MAX_MATCHES = 10_000;

/** A compiled query, in the form a worker message can carry. */
interface FindPattern {
  readonly source: string;
  readonly flags: string;
}

/**
 * Characters a pattern gives a meaning to outside a class; escaped, the
 * term matches as typed. Only these: the unicode syntax refuses any other
 * escaped punctuation, such as `\-`.
 */
const SYNTAX = /[\\^$.*+?()[\]{}|/]/gu;

/** `text` escaped, so as a regular expression it matches itself. */
export function escapeTerm(text: string): string {
  return text.replace(SYNTAX, "\\$&");
}

/**
 * The pattern for `query`: `undefined` for an empty term, a message for a
 * regular expression the browser does not take. The term is NFC, as the
 * lines are. Unicode-aware where the pattern allows, so a character outside
 * the BMP is one character; a pattern only the older syntax takes, such as
 * `\-` or a bare `{`, is taken in it, and still never splits a character's
 * cells, since cells are found per UTF-16 unit. Case-insensitive unless
 * asked otherwise.
 */
export function compileQuery(query: FindQuery): FindPattern | { error: string } | undefined {
  if (query.term === "") return undefined;
  const term = query.term.normalize("NFC");
  const source = query.regex ? term : escapeTerm(term);
  const base = query.matchCase ? "g" : "gi";
  let unicodeError: unknown;
  for (const flags of [`${base}u`, base]) {
    try {
      // The worker builds its own from the same source and flags.
      return { source, flags: new RegExp(source, flags).flags };
    } catch (error) {
      unicodeError ??= error;
    }
  }
  return { error: unicodeError instanceof Error ? unicodeError.message : String(unicodeError) };
}

/** The absolute row of UTF-16 offset `at` in `line`. O(log rows). */
function rowAt(line: IndexedLine, at: number): number {
  let low = 0;
  let high = line.breaks.length;
  while (low < high) {
    const middle = (low + high) >> 1;
    if ((line.breaks[middle] ?? 0) <= at) low = middle + 1;
    else high = middle;
  }
  return line.start + low;
}

/**
 * What a search looks in: from row `from`, at UTF-16 offset `fromAt` in
 * that row's text, to row `to`, up to offset `toAt` in its text, or its
 * end without one. Rows are absolute; a logical line that crosses an end
 * is searched only on the side inside.
 */
interface SearchRange {
  readonly from: number;
  readonly fromAt: number;
  readonly to: number;
  readonly toAt: number | undefined;
  readonly viewport?: { readonly top: number; readonly bottom: number };
}

/**
 * The match a search makes current, round past the ends: the first that
 * starts on absolute row `row` or below; or the first at (0) or after (1)
 * a place, or the last before it (-1). The place is an offset in the line
 * starting on row `line`, which a rewrap keeps, or one in row `row`'s
 * text, which a trim of the line's first rows keeps.
 */
export type SearchKey =
  | { readonly row: number }
  | { readonly line: number; readonly start: number; readonly after: -1 | 0 | 1 }
  | { readonly row: number; readonly at: number; readonly after: -1 | 0 | 1 };

/** What a search found: every match counted, the ones around a place held. */
export interface FoundPage {
  /** The matches held, in order: at most the most asked for. */
  readonly hits: FindHit[];
  /** How many matches come before the first held. */
  readonly before: number;
  readonly total: number;
  /** The current match's place among them all, and the match; -1 without matches. */
  readonly current: number;
  readonly currentHit: FindHit | undefined;
  /** Absolute rows whose every match is held. */
  readonly coversFrom: number;
  readonly coversTo: number;
  /** Paint only. Adjacent matches share a range, even across a page boundary. */
  readonly visible?: {
    readonly top: number;
    readonly ranges: readonly Pick<FindHit, "line" | "start" | "end">[];
  };
}

/** Where row `row` of `line` (0 its first) starts and ends in its text. */
function rowBounds(line: IndexedLine, row: number): { start: number; end: number } {
  return {
    start: row === 0 ? 0 : (line.breaks[row - 1] ?? line.text.length),
    end: line.breaks[row] ?? line.text.length,
  };
}

/**
 * Calls `visit` with each match of `pattern` in `lines` inside `range`, in
 * order, until it returns false. Empty matches are skipped. O(text
 * searched) plus what the pattern costs, which for a pattern that
 * backtracks may be far more: the worker runs it, under a deadline.
 */
function eachMatch(
  lines: readonly IndexedLine[],
  first: number,
  pattern: RegExp,
  range: SearchRange,
  visit: (line: IndexedLine, start: number, end: number) => boolean,
): void {
  // From the line that holds row `from`, which may start above it.
  let index = Math.max(first, lineAtOrAfter(lines, first, range.from + 1) - 1);
  const holding = lines[index];
  if (holding && holding.start + holding.breaks.length < range.from) index += 1;
  for (; index < lines.length; index += 1) {
    const line = lines[index];
    if (!line || line.start > range.to) break;
    // The part of the line inside the range.
    let low = 0;
    if (range.from >= line.start) {
      const row = rowBounds(line, range.from - line.start);
      low = Math.min(row.start + range.fromAt, row.end);
    }
    let high = line.text.length;
    if (range.to <= line.start + line.breaks.length) {
      const row = rowBounds(line, range.to - line.start);
      high = range.toAt === undefined ? row.end : Math.min(row.start + range.toAt, row.end);
    }
    if (high <= low) continue;
    // Anchors and lookaround see only the command, even on a shared row.
    const text = line.text.slice(low, high);
    pattern.lastIndex = 0;
    for (let found = pattern.exec(text); found; found = pattern.exec(text)) {
      const start = found.index;
      const end = start + found[0].length;
      if (end === start) {
        // An empty match moves on by one character, never into a surrogate pair.
        pattern.lastIndex = start + ((text.codePointAt(start) ?? 0) > 0xffff ? 2 : 1);
        continue;
      }
      if (!visit(line, low + start, low + end)) return;
    }
  }
}

function hitOf(line: IndexedLine, start: number, end: number): FindHit {
  const row = rowAt(line, start);
  return {
    line: line.start,
    start,
    end,
    row,
    lastRow: rowAt(line, end - 1),
    at: start - rowBounds(line, row - line.start).start,
  };
}

/**
 * Where a key's place lies, as a line's first row and an offset in its
 * text: its row's line, or the row itself when no line holds it. O(log n).
 */
function placeOf(
  lines: readonly IndexedLine[],
  first: number,
  row: number,
  at: number,
): { line: number; start: number } {
  const holding = lines[Math.max(first, lineAtOrAfter(lines, first, row + 1) - 1)];
  if (!holding || holding.start > row || holding.start + holding.breaks.length < row) {
    // Lines start either side of the row: before it for those above, after for those below.
    return { line: row, start: 0 };
  }
  return { line: holding.start, start: rowBounds(holding, row - holding.start).start + at };
}

/**
 * The matches held around a centre: up to `max / 2` of those before it,
 * the latest, then those from it on until `max` are held. Fed in order.
 */
class Held {
  readonly #max: number;
  readonly #half: number;
  /** The ones before the centre, a ring from `#head`. */
  readonly #ring: FindHit[] = [];
  #head = 0;
  readonly #after: FindHit[] = [];
  #room = -1;
  #dropped = 0;
  /** The last row any match let go of ends on. */
  #droppedRow = -1;
  #unheldRow: number | undefined;

  constructor(max: number) {
    this.#max = max;
    this.#half = Math.floor(max / 2);
  }

  /**
   * Takes the next match, which starts on `row` and ends on `lastRow`;
   * `centred` once the centre is reached. False once no more are held.
   */
  add(make: () => FindHit, row: number, lastRow: number, centred: boolean): boolean {
    if (this.#room < 0 && centred) this.#room = this.#max - this.#ring.length;
    if (this.#room < 0) {
      if (this.#half === 0) {
        this.#dropped += 1;
        this.#droppedRow = Math.max(this.#droppedRow, lastRow);
      } else if (this.#ring.length < this.#half) {
        this.#ring.push(make());
      } else {
        this.#droppedRow = Math.max(this.#droppedRow, this.#ring[this.#head]?.lastRow ?? lastRow);
        this.#ring[this.#head] = make();
        this.#head = (this.#head + 1) % this.#half;
        this.#dropped += 1;
      }
      return true;
    }
    if (this.#after.length < this.#room) {
      this.#after.push(make());
      return true;
    }
    this.#unheldRow ??= row;
    return false;
  }

  page(): Pick<FoundPage, "hits" | "before" | "coversFrom" | "coversTo"> {
    const ring = this.#ring;
    return {
      hits: [...ring.slice(this.#head), ...ring.slice(0, this.#head), ...this.#after],
      before: this.#dropped,
      // A row a match let go of reaches is not covered.
      coversFrom: this.#dropped > 0 ? this.#droppedRow + 1 : 0,
      coversTo: this.#unheldRow === undefined ? Number.MAX_SAFE_INTEGER : this.#unheldRow - 1,
    };
  }
}

/**
 * Every match of `pattern` in `lines` inside `range`: counted, the one
 * `key` names made current, and at most `max` held, around absolute row
 * `around`, or around the current one without it. O(text searched) plus
 * what the pattern costs; twice that when the current one comes round
 * past an end, beyond the matches held.
 */
export function searchLines(
  lines: readonly IndexedLine[],
  first: number,
  pattern: RegExp,
  range: SearchRange,
  key: SearchKey,
  around: number | undefined,
  max: number = MAX_MATCHES,
): FoundPage {
  const byRow = !("after" in key);
  const backward = !byRow && key.after === -1;
  const place = !("after" in key)
    ? undefined
    : "line" in key
      ? { line: key.line, start: key.start }
      : placeOf(lines, first, key.row, key.at);
  // Reached: on the key's row or below; at or after its place, or for the last before it, past it.
  const least = byRow ? 0 : Math.max(0, key.after);
  let total = 0;
  let current = -1;
  let currentHit: FindHit | undefined;
  let firstHit: FindHit | undefined;
  /** The last match seen, and the last before the key's place. */
  let last: { line: IndexedLine; start: number; end: number } | undefined;
  let prior: typeof last;
  let held = new Held(max);
  // A single viewport can exceed the 10,000 navigable hits. Coalesce its
  // adjacent matches during the same scan, bounded by visible text, and
  // send them only if the page falls short. No second search on scroll.
  const view = range.viewport;
  const ranges: { line: number; start: number; end: number }[] = [];
  eachMatch(lines, first, pattern, range, (line, start, end) => {
    const index = total;
    total += 1;
    const row = rowAt(line, start);
    const make = () => hitOf(line, start, end);
    const from = place ? line.start - place.line || start - place.start : 0;
    const reached = place ? from >= least : "row" in key && row >= key.row;
    if (index === 0) firstHit = make();
    last = { line, start, end };
    if (backward && from < 0) {
      current = index;
      prior = last;
    } else if (!backward && current < 0 && reached) {
      current = index;
      currentHit = make();
    }
    const lastRow = rowAt(line, end - 1);
    if (view && row <= view.bottom && lastRow >= view.top) {
      const priorRange = ranges.at(-1);
      if (priorRange?.line === line.start && priorRange.end === start) priorRange.end = end;
      else ranges.push({ line: line.start, start, end });
    }
    held.add(make, row, lastRow, around === undefined ? reached : row >= around);
    return true;
  });
  let page = held.page();
  if (total === 0 || !last) return { ...page, total: 0, current: -1, currentHit: undefined };
  if (current < 0) {
    // Round past an end: the last of all before the start, else the first.
    current = backward ? total - 1 : 0;
    currentHit = backward ? hitOf(last.line, last.start, last.end) : firstHit;
  } else if (prior) {
    currentHit = hitOf(prior.line, prior.start, prior.end);
  }
  if (
    around === undefined &&
    (current < page.before || current >= page.before + page.hits.length)
  ) {
    // It came round past an end, beyond the matches held: those around it, from a second look.
    held = new Held(max);
    let index = 0;
    eachMatch(lines, first, pattern, range, (line, start, end) => {
      const at = index;
      index += 1;
      return held.add(
        () => hitOf(line, start, end),
        rowAt(line, start),
        rowAt(line, end - 1),
        at >= current,
      );
    });
    page = held.page();
  }
  if (view && (view.top < page.coversFrom || view.bottom > page.coversTo)) {
    return { ...page, total, current, currentHit, visible: { top: view.top, ranges } };
  }
  return { ...page, total, current, currentHit };
}

/** The index of the first line from `first` on that starts at or after `row`. O(log n). */
export function lineAtOrAfter(lines: readonly IndexedLine[], first: number, row: number): number {
  let low = first;
  let high = lines.length;
  while (low < high) {
    const middle = (low + high) >> 1;
    if ((lines[middle]?.start ?? 0) < row) low = middle + 1;
    else high = middle;
  }
  return low;
}

/** The first hit whose last row is `row` or below. Hits end in order: they never overlap. O(log n). */
export function firstEndingFrom(hits: readonly FindHit[], row: number): number {
  let low = 0;
  let high = hits.length;
  while (low < high) {
    const middle = (low + high) >> 1;
    if ((hits[middle]?.lastRow ?? 0) < row) low = middle + 1;
    else high = middle;
  }
  return low;
}

/** The count as the find bar shows it. */
export function countLabel(index: number, count: number): string {
  if (count === 0) return "No results";
  return index < 0 ? `${count} found` : `${index + 1} of ${count}`;
}
