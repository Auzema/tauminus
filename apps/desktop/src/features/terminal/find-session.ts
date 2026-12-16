// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * A pane's find: the query, its matches and the one that is current, and
 * the decorations that show them. Lives with the terminal, outside React;
 * the find bar reads `state` and calls the methods.
 *
 * The search runs in a worker over the index's copy of the lines, under a
 * deadline: a pattern that backtracks without end is stopped there and the
 * bar says it was too slow. The page reads only rows that changed, and
 * finds cells only for the matches it draws. Rows are absolute, buffer row
 * plus rows trimmed, so matches and decorations stay on their text as the
 * scrollback moves.
 *
 * Every match is counted, but at most `MAX_MATCHES` are held: those
 * around the current one after the user's search or step, those around
 * the view after output. A step past them, or a view scrolled past them,
 * finds again around the place it needs.
 *
 * Only matches on screen are decorated, as the highlighter does: every
 * marker costs each scrolled line a call. Matches side by side on a row
 * share one decoration, so a screen dense with them is drawn whole. While
 * the bar is open and its pane shown, output runs the search again at most
 * every 100 ms (longer when reading and searching take long), a resize
 * once the size settles, and the current match stays the one it was: a
 * marker on its line follows trims and the rows a resize rewraps.
 *
 * The worker is let go of when the bar closes; one that fails to load or
 * breaks makes the bar say find is unavailable.
 */

import type { IDecorationOptions, IDisposable, IMarker } from "@xterm/xterm";

import {
  type FindHit,
  type FoundPage,
  type FindQuery,
  type SearchKey,
  compileQuery,
  countLabel,
  firstEndingFrom,
} from "./find.ts";
import {
  type CellPlace,
  type CellRun,
  type IndexBuffer,
  type IndexTerminal,
  LineIndex,
  linePlaces,
  rowOffset,
  runsOf,
} from "./find-index.ts";
import type { FromFinder, ToFinder } from "./find-worker-core.ts";

/** The parts of an xterm.js `Terminal` a find uses. */
export interface FindTerminal extends IndexTerminal {
  readonly buffer: {
    readonly active: IndexBuffer & { readonly viewportY: number };
    onBufferChange(listener: () => void): IDisposable;
  };
  onWriteParsed(listener: () => void): IDisposable;
  onScroll(listener: () => void): IDisposable;
  onResize(listener: () => void): IDisposable;
  registerDecoration(options: IDecorationOptions): { dispose(): void } | undefined;
  scrollToLine(line: number): void;
}

/** What a find needs from its pane besides the terminal. */
interface FindPane {
  /** The command header covers the whole first row, even left of the bar. */
  hasStickyHeader?(): boolean;
  /** The block "In this command" takes now, by id: none on the alternate screen. */
  pickBlock(): number | undefined;
  /**
   * Block `id`'s buffer rows and the cells it starts and ends at, or
   * `undefined` once it has gone: from cell `fromX` of row `from` to cell
   * `toX` of row `to`, or the row's end without one.
   */
  blockRange(
    id: number,
  ): { from: number; fromX: number; to: number; toX: number | undefined } | undefined;
  /** The colours to draw with, `#rrggbb`; `undefined` draws nothing. */
  colours(): FindColours | undefined;
}

export interface FindColours {
  readonly match: string;
  readonly active: string;
  readonly text: string;
}

/** Where the search runs; the worker in the app, the same code in this thread in tests. */
interface FindRunner {
  post(message: ToFinder): void;
  terminate(): void;
}

/** Makes a runner that answers through `reply`, and calls `fail` when it cannot go on. */
export type MakeRunner = (reply: (message: FromFinder) => void, fail: () => void) => FindRunner;

/** Half-open bounds in screen cells. Keep fractions for partial overlaps. */
interface CellBounds {
  readonly fromRow?: number;
  readonly rows: number;
  readonly fromCol: number;
  readonly toCol?: number;
}

/** The same columns at the top and at the bottom of the pane. */
interface Sites extends CellBounds {
  readonly bottomRow?: number;
  readonly bottomEnd?: number;
}

export interface FindCover extends Sites {
  /** Pane buttons and badges move together, preserving their relative positions. */
  readonly corner?: readonly Sites[];
}

interface FindOptions {
  readonly runner?: MakeRunner;
  /** How long a search may take before it is stopped, in ms. */
  readonly deadlineMs?: number;
  /** How long typing must pause before the search, in ms. */
  readonly typingMs?: number;
  /** How long the size must stay the same before a resize reads everything again, in ms. */
  readonly resizeMs?: number;
  /** How long a worker may take to begin a search before it counts as failed to load, in ms. */
  readonly startupMs?: number;
}

interface FindState extends FindQuery {
  readonly open: boolean;
  /** Search only the command's block. */
  readonly scoped: boolean;
  /** A block can be taken for "In this command" now. */
  readonly canScope: boolean;
  readonly count: number;
  /** The current match among them all, -1 for none. */
  readonly index: number;
  /** Why the regular expression is not one. */
  readonly error: string | undefined;
  /** The search ran past its deadline and was stopped. */
  readonly slow: boolean;
  /** The worker failed to load, or broke: nothing can be found until the query changes. */
  readonly unavailable: boolean;
  /** What a screen reader says: changed by the user's own changes and steps, not by output. */
  readonly spoken: string;
  /** The bar moves to the bottom: the current match lies under it at the top, past any scroll. */
  readonly dodge: boolean;
  /** The pane buttons and badges can cover a different cell beside the bar. */
  readonly dodgeControls: boolean;
  /** Goes up each time the bar should take the focus and select its text. */
  readonly focusRequest: number;
}

/** The least time between two searches while output runs, in ms. */
const EVERY_MS = 100;
/** A search stopped past this, in ms: far past what a plain one takes on a full scrollback. */
const DEADLINE_MS = 1500;
/** A worker that has not begun the search by this, in ms, failed to load or read. */
const STARTUP_MS = 15_000;
/** Typing pauses this long before the search: an input method sends a backspace and a letter per mark. */
const TYPING_MS = 75;
/** A resize reads every row again: once, this long after a drag's last step. */
const RESIZE_MS = 250;
export const TOO_SLOW = "Pattern too slow";
export const UNAVAILABLE = "Find unavailable";
export const NOT_A_PATTERN = "Not a valid regular expression";

/**
 * `view` makes current the first match from the top of the view and shows
 * it; `keep` keeps the current one where it is; `next` and `previous` step
 * from it past the matches held, and show the one they reach.
 */
type Mode = "view" | "keep" | "next" | "previous";

type VisibleCells = { places: CellPlace[]; offset: number };

interface Drawn {
  readonly marker: IMarker;
  readonly decoration: { dispose(): void };
  readonly x: number;
  readonly width: number;
  readonly colour: string;
  readonly text: string;
}

interface Inflight {
  readonly id: number;
  /** The query's generation it searched for. */
  readonly gen: number;
  readonly mode: Mode;
  readonly announce: boolean;
  readonly epoch: number;
  readonly trimmed: number;
  /** This grid changed while the search was still running. */
  resized?: boolean;
  /** The absolute row the matches it holds are around; `undefined` around the current one. */
  readonly around: number | undefined;
  /** The steps taken among the matches held when it was asked for. */
  readonly steps: number;
  /** How long this side took to read the rows and post them: it counts in the search's cost. */
  readonly readMs: number;
  /**
   * When the worker began it, on this side's clock: a worker that never
   * begins failed to load. Its search costs from here, not from the post,
   * so the time a new worker takes to load is not paid again by output.
   */
  startedAt: number | undefined;
}

const CLOSED: FindState = {
  open: false,
  term: "",
  matchCase: false,
  regex: false,
  scoped: false,
  canScope: false,
  count: 0,
  index: -1,
  error: undefined,
  slow: false,
  unavailable: false,
  spoken: "",
  dodge: false,
  dodgeControls: false,
  focusRequest: 0,
};

/** The worker the app searches in: a pane's find's, and the output viewer's. */
export const workerRunner: MakeRunner = (reply, fail) => {
  const worker = new Worker(new URL("./find.worker.ts", import.meta.url), { type: "module" });
  worker.addEventListener("message", (event: MessageEvent<FromFinder>) => reply(event.data));
  // A script that does not load, an error thrown in it, or a reply that cannot be read.
  worker.addEventListener("error", fail);
  worker.addEventListener("messageerror", fail);
  return {
    post: (message) => worker.postMessage(message, []),
    terminate: () => worker.terminate(),
  };
};

export class TerminalFind {
  readonly #term: FindTerminal;
  readonly #pane: FindPane;
  readonly #makeRunner: MakeRunner;
  readonly #deadlineMs: number;
  readonly #typingMs: number;
  readonly #resizeMs: number;
  readonly #startupMs: number;
  #state: FindState = CLOSED;
  readonly #listeners = new Set<() => void>();
  readonly #index: LineIndex;
  #runner: FindRunner | undefined;
  /** The matches held, in order, and how many come before the first. */
  #hits: readonly FindHit[] = [];
  /** The screen the accepted hits describe, even while the next reply is pending. */
  #screen: ReadonlyMap<number, string> = new Map();
  /** The cells of those rows' units, for rows past ASCII; read with them. */
  #cells: ReadonlyMap<number, readonly number[]> = new Map();
  #visible: FoundPage["visible"];
  #before = 0;
  #hitsTrimmed = 0;
  /** The absolute rows whose every match is held, and the row they were held around. */
  #covers = { from: 0, to: Number.MAX_SAFE_INTEGER, around: undefined as number | undefined };
  #hitsEpoch = -1;
  /** The query's generation the matches held are for. */
  #hitsGen = -1;
  /** The current match, held or not. */
  #current: FindHit | undefined;
  /**
   * The current match: markers on its line's first row, which a rewrap
   * keeps, and on its own first row, which a trim of the rows above keeps;
   * and its offset in each.
   */
  #anchor:
    | {
        marker: IMarker;
        /** Offset from the line start, lost when xterm clips preceding rows. */
        start: number | undefined;
        row: IMarker | undefined;
        at: number;
        /**
         * Its first cell in its own row, as found: its column, and how many
         * units of that cell's text come before it, as in a combining mark.
         * Output can rewrite the cells before it, as a wide character over
         * two narrow ones, which moves its text offset there but not its cell.
         */
        cell: { col: number; unit: number } | undefined;
        /** Width of the row marker's grid, lost on the first reflow. */
        cols: number | undefined;
        tail: { after: IMarker; units: number } | undefined;
        /** Start of the still writable suffix, relative to the hit's row and text offset. */
        mutable: { rows: number; units: number } | undefined;
      }
    | undefined;
  /** The block "In this command" took. */
  #block: number | undefined;
  #drawn: Drawn[] = [];
  /** Goes up with each change of what is searched for: a reply for an older one is dropped. */
  #gen = 0;
  #nextId = 0;
  #inflight: Inflight | undefined;
  #queued: { mode: Mode; announce: boolean } | undefined;
  /** Goes up with each step among the matches held. */
  #steps = 0;
  /**
   * Steps asked for before the search they wait on came back, net: forward
   * above zero, back below; and their query's generation.
   */
  #pendingStep: { steps: number; gen: number } | undefined;
  /** A second cut interrupted a user recount. Speak the next settled result for this query. */
  #pendingRank: number | undefined;
  #deadline: ReturnType<typeof setTimeout> | undefined;
  #typingTimer: ReturnType<typeof setTimeout> | undefined;
  #searchTimer: ReturnType<typeof setTimeout> | undefined;
  #drawTimer: ReturnType<typeof setTimeout> | undefined;
  #resizeTimer: ReturnType<typeof setTimeout> | undefined;
  #lastSearch = 0;
  #searchCost = 0;
  #subscriptions: IDisposable[] = [];
  #attached = false;
  /** The user asked for a search while the pane was out of sight: it runs, said, when shown. */
  #resumeView = false;
  /** The focus request the bar last served: a bar shown again does not take the focus. */
  #focusServed = 0;
  #cover: (() => FindCover | undefined) | undefined;

  constructor(term: FindTerminal, pane: FindPane, options: FindOptions = {}) {
    this.#term = term;
    this.#index = new LineIndex(term);
    this.#pane = pane;
    this.#makeRunner = options.runner ?? workerRunner;
    this.#deadlineMs = options.deadlineMs ?? DEADLINE_MS;
    this.#typingMs = options.typingMs ?? TYPING_MS;
    this.#resizeMs = options.resizeMs ?? RESIZE_MS;
    this.#startupMs = options.startupMs ?? STARTUP_MS;
  }

  get state(): FindState {
    return this.#state;
  }

  readonly getState = (): FindState => this.#state;

  readonly subscribe = (listener: () => void): (() => void) => {
    this.#listeners.add(listener);
    return () => this.#listeners.delete(listener);
  };

  /** Opens the bar, or takes the focus back to it, with `term` when given. */
  open(term?: string): void {
    const wasOpen = this.#state.open;
    this.#set({
      open: true,
      ...(term === undefined ? {} : { term }),
      focusRequest: this.#state.focusRequest + 1,
    });
    if (!wasOpen) this.#listen();
    if (!wasOpen || term !== undefined) {
      this.#gen += 1;
      this.#search("view", true);
    } else {
      // Reopened as it was: the blocks may have changed since.
      this.#set({});
    }
  }

  /** Closes the bar: the matches stop showing; the query is kept for the next open. */
  close(): void {
    if (!this.#state.open) return;
    this.#gen += 1;
    this.#pendingStep = undefined;
    this.#set({
      open: false,
      count: 0,
      index: -1,
      scoped: false,
      slow: false,
      unavailable: false,
      spoken: "",
      dodge: false,
      dodgeControls: false,
    });
    this.#stopListening();
    clearTimeout(this.#typingTimer);
    this.#typingTimer = undefined;
    this.#queued = undefined;
    this.#resumeView = false;
    // The worker's copy of the lines, and the page's index of them, go: the next open reads again.
    this.#dropRunner();
    this.#index.release();
    this.#clear();
    this.#forget();
    this.#block = undefined;
  }

  /** Changes the query and finds again from the top of the view; typing waits for a pause. */
  setQuery(change: Partial<FindQuery>): void {
    if (!this.#state.open) return;
    const typed = change.term !== undefined && change.term !== this.#state.term;
    const toggled =
      (change.matchCase !== undefined && change.matchCase !== this.#state.matchCase) ||
      (change.regex !== undefined && change.regex !== this.#state.regex);
    this.#set(change);
    if (!typed && !toggled) return;
    this.#gen += 1;
    this.#pendingStep = undefined;
    clearTimeout(this.#typingTimer);
    this.#typingTimer = undefined;
    if (typed && !toggled) {
      this.#typingTimer = setTimeout(() => {
        this.#typingTimer = undefined;
        this.#search("view", true);
      }, this.#typingMs);
    } else {
      this.#search("view", true);
    }
  }

  /** "In this command": takes the block the pane offers, or the whole buffer again. */
  setScoped(scoped: boolean): void {
    if (!this.#state.open) return;
    this.#block = scoped ? this.#pane.pickBlock() : undefined;
    this.#set({ scoped: this.#block !== undefined });
    this.#gen += 1;
    this.#search("view", true);
  }

  /** Moves to the next (1) or previous (-1) match, round past the ends, and shows it. */
  step(direction: -1 | 1): void {
    if (!this.#state.open) return;
    // The matches held are for an older query, or the user's search or step is on its way:
    // the step waits for it. Typed, then Enter before the pause ended: the search runs now.
    const searching = this.#inflight;
    // A trim can take the start of the current line even if the index
    // marker survives. Keep the hit's own row marker until the next read.
    const lostIndex =
      (this.#current && this.#stale(this.#current)) || this.#cutLine(this.#hitsTrimmed);
    if (
      lostIndex ||
      this.#resizeTimer !== undefined ||
      (searching && (searching.resized || searching.epoch !== this.#hitsEpoch)) ||
      this.#typingTimer !== undefined ||
      this.#hitsGen !== this.#gen ||
      (searching?.announce === true && searching.gen === this.#gen) ||
      this.#queued?.announce === true
    ) {
      const waiting = this.#pendingStep?.gen === this.#gen ? this.#pendingStep.steps : 0;
      this.#pendingStep = { steps: waiting + direction, gen: this.#gen };
      if (this.#typingTimer !== undefined) {
        clearTimeout(this.#typingTimer);
        this.#typingTimer = undefined;
        this.#search("view", true);
      } else if (lostIndex && !searching && this.#resizeTimer === undefined) {
        clearTimeout(this.#searchTimer);
        this.#searchTimer = undefined;
        this.#search("keep", false);
      }
      return;
    }
    const removed = this.#discardTrimmed();
    if (removed) {
      this.#set({ count: this.#state.count - removed, index: this.#state.index - removed });
    }
    const count = this.#state.count;
    if (count === 0) return;
    const index =
      this.#state.index < 0
        ? direction > 0
          ? 0
          : count - 1
        : (this.#state.index + direction + count) % count;
    const hit = this.#hits[index - this.#before];
    if (!hit || this.#hitsEpoch !== this.#index.epoch || this.#stale(hit) || this.#unknownRank()) {
      // Past the matches held, or a trim beyond the page: let the worker count the step.
      this.#search(direction > 0 ? "next" : "previous", true);
      return;
    }
    this.#steps += 1;
    this.#pendingRank = undefined;
    this.#makeCurrent(index, hit);
    this.#set({ spoken: countLabel(index, count) });
    this.#reveal();
    this.#draw();
  }

  /**
   * The pane is shown (true) or out of sight: a hidden pane's find waits,
   * holding no decorations, and finds and draws again when shown. A reply
   * on its way when the pane hides is dropped, so it never scrolls a
   * terminal out of sight; the user's own search runs again, said, when
   * the pane shows.
   */
  setAttached(attached: boolean): void {
    if (attached === this.#attached) return;
    this.#attached = attached;
    if (!attached) {
      const searching = this.#inflight;
      this.#resumeView ||=
        this.#typingTimer !== undefined ||
        this.#pendingRank === this.#gen ||
        (searching?.announce === true && searching.gen === this.#gen) ||
        this.#queued?.announce === true;
      clearTimeout(this.#typingTimer);
      this.#typingTimer = undefined;
      this.#queued = undefined;
      this.#pendingStep = undefined;
      this.#gen += 1;
      // A hidden search can still be stuck in a regex. A returning pane
      // needs its own search immediately, without waiting for that deadline.
      if (searching) this.#dropRunner();
    }
    this.#stopListening();
    if (this.#state.open) this.#listen();
    this.#clear();
    if (attached && this.#state.open) {
      const view = this.#resumeView;
      this.#resumeView = false;
      this.#search(view ? "view" : "keep", view);
    }
  }

  /** Whether the bar should take the focus for `request`; true once per request. */
  takeFocus(request: number): boolean {
    if (!this.#state.open || this.#focusServed >= request) return false;
    this.#focusServed = request;
    return true;
  }

  /** What the bar covers, to scroll a match out from under it. */
  setCover(cover: (() => FindCover | undefined) | undefined): void {
    this.#cover = cover;
  }

  /** An overlay changed size without resizing xterm. Never scroll on a layout change. */
  reposition(): void {
    const hit = this.#current;
    const trimmed = this.#index.trimmed();
    if (
      !this.#attached ||
      !hit ||
      trimmed === undefined ||
      this.#hitsEpoch !== this.#index.epoch ||
      !this.#index.fits()
    )
      return;
    const top = this.#term.buffer.active.viewportY;
    if (hit.lastRow - trimmed < top || hit.row - trimmed >= top + this.#term.rows) return;
    this.#place(this.#runsFor(hit, trimmed, new Map()) ?? []);
  }

  /** Draws again with the colours the theme has now. */
  redraw(): void {
    this.#clear();
    this.#draw();
  }

  /** The buffer was reset (RIS), keeping the old markers: everything is read again. */
  reset(): void {
    this.#index.invalidate();
    this.#clear();
    this.#forget();
    this.#block = undefined;
    if (this.#state.open) this.#later();
  }

  dispose(): void {
    this.#attached = false;
    this.#stopListening();
    clearTimeout(this.#typingTimer);
    this.#dropRunner();
    this.#clear();
    this.#dropAnchor();
    this.#index.dispose();
    this.#listeners.clear();
  }

  /** Decorations held now; for tests. */
  get held(): number {
    return this.#drawn.length;
  }

  #stopListening(): void {
    for (const subscription of this.#subscriptions) subscription.dispose();
    this.#subscriptions = [];
    clearTimeout(this.#searchTimer);
    clearTimeout(this.#drawTimer);
    clearTimeout(this.#resizeTimer);
    this.#searchTimer = undefined;
    this.#drawTimer = undefined;
    this.#resizeTimer = undefined;
  }

  /** A covered pane can still receive output and resize. Keep just the
   * selected cell's coordinates until the pane can search and draw again. */
  #listen(): void {
    const term = this.#term;
    if (!this.#attached) {
      if (this.#anchor) {
        // xterm resizes both buffers, even while a full-screen program
        // has temporarily switched away from the one holding the match.
        const screen = term.buffer.active;
        this.#subscriptions = [
          term.onWriteParsed(() => {
            if (term.buffer.active.type === screen.type) this.#rebaseAnchor();
          }),
          term.onResize(() => this.#resizeAnchor(screen)),
        ];
      }
      return;
    }
    this.#subscriptions = [
      term.onWriteParsed(() => {
        this.#rebaseAnchor();
        this.#later();
      }),
      term.onResize(() => this.#resized()),
      term.buffer.onBufferChange(() => {
        // The other screen has its own rows, markers and no blocks.
        this.#clear();
        this.#dropAnchor();
        this.#block = undefined;
        this.#set({ scoped: false });
        this.#gen += 1;
        this.#search("view", false);
      }),
      term.onScroll(() => this.#drawSoon()),
    ];
  }

  /** Track each change of grid, even if a drag ends at the original width. */
  #resizeAnchor(buffer: IndexBuffer = this.#term.buffer.active): void {
    const anchor = this.#anchor;
    if (anchor && anchor.cols !== undefined && anchor.cols !== this.#term.cols) {
      const cursor = buffer.baseY + buffer.cursorY;
      if (
        !anchor.marker.isDisposed &&
        anchor.marker.line <= cursor &&
        cursor < (anchor.tail?.after.line ?? buffer.length)
      ) {
        // xterm clips the cursor line in place. Its row offsets survive,
        // but clipping a preceding row can shorten the wrapped prefix.
        if (anchor.row && this.#term.cols < anchor.cols) anchor.start = undefined;
        anchor.cols = this.#term.cols;
        // New markers can only be registered on the active buffer.
        // The write that restores this screen refreshes its tail.
        if (buffer.type === this.#term.buffer.active.type) this.#refreshTail();
      } else {
        // Reflow can move text between rows even on a drag back to the
        // original width. Only a fresh search restores row coordinates.
        anchor.cols = undefined;
      }
    }
    this.#index.invalidate();
  }

  /**
   * The size changed: every row is read again, once the size settles. The
   * decorations go now, as the rows they were on rewrap.
   */
  #resized(): void {
    this.#clear();
    this.#resizeAnchor();
    const search = this.#inflight;
    if (search) search.resized = true;
    if (search?.announce && search.gen === this.#gen) {
      this.#queued = { mode: search.mode, announce: true };
    }
    clearTimeout(this.#searchTimer);
    this.#searchTimer = undefined;
    clearTimeout(this.#resizeTimer);
    this.#resizeTimer = setTimeout(() => {
      this.#resizeTimer = undefined;
      if (this.#queued) this.#next();
      else this.#search("keep", false);
    }, this.#resizeMs);
  }

  /** A search after output, no sooner than the last one allows; after a resize, when it settles. */
  #later(): void {
    if (this.#searchTimer !== undefined || this.#resizeTimer !== undefined || !this.#state.open) {
      return;
    }
    const wait = Math.max(EVERY_MS, this.#searchCost * 4) - (performance.now() - this.#lastSearch);
    this.#searchTimer = setTimeout(
      () => {
        this.#searchTimer = undefined;
        this.#search("keep", false);
      },
      Math.max(0, wait),
    );
  }

  #drawSoon(): void {
    if (this.#drawTimer !== undefined) return;
    this.#drawTimer = setTimeout(() => {
      this.#drawTimer = undefined;
      this.#draw();
    }, 16);
  }

  /** Finds again, as `mode` says. `announce`: the user asked, so the result is said. */
  #search(mode: Mode, announce: boolean): void {
    if (!this.#state.open) return;
    if (!this.#attached) {
      this.#resumeView ||= announce;
      return;
    }
    if (this.#inflight || this.#resizeTimer !== undefined) {
      // One at a time: the newest waits, and one for the user wins over one for output.
      const queued = this.#queued;
      this.#queued = {
        mode: mode === "keep" && queued ? queued.mode : mode,
        announce: (queued?.announce ?? false) || announce,
      };
      return;
    }
    announce ||= this.#pendingRank === this.#gen;
    this.#pendingRank = undefined;
    const pattern = compileQuery(this.#state);
    if (!pattern || "error" in pattern) {
      this.#forget();
      this.#hitsGen = this.#gen;
      const error = pattern?.error;
      this.#set({
        count: 0,
        index: -1,
        error,
        slow: false,
        unavailable: false,
        ...(announce ? { spoken: error === undefined ? "" : NOT_A_PATTERN } : {}),
      });
      this.#clear();
      return;
    }
    // A pattern too slow, or a worker that failed, is not tried again for output: only
    // when the query changes.
    if (!announce && mode === "keep" && (this.#state.slow || this.#state.unavailable)) return;
    const fresh = this.#runner === undefined;
    const runner =
      this.#runner ??
      this.#makeRunner(
        (reply) => this.#reply(reply),
        () => this.#failed(runner),
      );
    this.#runner = runner;
    const reading = performance.now();
    runner.post(this.#index.refresh(fresh));
    if (this.#runner !== runner) return;
    const trimmed = this.#index.trimmed() ?? 0;
    const epoch = this.#index.epoch;
    let block = this.#block === undefined ? undefined : this.#pane.blockRange(this.#block);
    if (this.#block !== undefined && !block) {
      // The block went: trimmed, erased or reset.
      this.#block = undefined;
      block = undefined;
      this.#set({ scoped: false });
    }
    const buffer = this.#term.buffer.active;
    const top = buffer.viewportY + trimmed;
    // Output keeps the matches around the view, where it shows them; the user's own
    // search and steps hold those around the match they reach.
    // A user recount needs the prefix: another trim can take a match
    // outside the viewport's page while the worker is counting.
    const recount = announce || this.#pendingStep?.gen === this.#gen;
    const around = mode === "keep" ? (recount ? trimmed : top) : undefined;
    const id = ++this.#nextId;
    this.#inflight = {
      id,
      gen: this.#gen,
      mode,
      announce,
      epoch,
      trimmed,
      around,
      steps: this.#steps,
      readMs: performance.now() - reading,
      startedAt: undefined,
    };
    runner.post({
      type: "search",
      id,
      source: pattern.source,
      flags: pattern.flags,
      // A block's edges by cell, as text offsets: a prompt or the next command may share its rows.
      from: (block?.from ?? 0) + trimmed,
      fromAt: block ? rowOffset(buffer, block.from, block.fromX) : 0,
      to: (block?.to ?? buffer.length - 1) + trimmed,
      toAt: block?.toX === undefined ? undefined : rowOffset(buffer, block.to, block.toX),
      key: this.#keyFor(mode, top, trimmed),
      viewport: { top, bottom: top + this.#term.rows - 1 },
      around,
    });
    this.#deadline = setTimeout(
      () => this.#timeout(id),
      Math.max(this.#startupMs, this.#deadlineMs),
    );
  }

  /** Trimming unrelated rows leaves absolute coordinates usable during continuous output. */
  #stale(hit: FindHit | undefined): boolean {
    const trimmed = this.#index.trimmed();
    return trimmed === undefined || (hit !== undefined && hit.line < trimmed);
  }

  /** A soft wrap at the new top can expose a fresh match, even when
   * the old line had none. Only the worker knows the resulting order. */
  #cutLine(since: number): boolean {
    const trimmed = this.#index.trimmed();
    return (
      trimmed !== undefined &&
      trimmed > since &&
      this.#term.buffer.active.getLine(0)?.isWrapped === true
    );
  }

  /** A surviving hit can still have the wrong rank. Remove matches that
   * started above the new top before announcing or stepping on the page.
   * If the first held match went, all those before it went too. */
  #discardTrimmed(): number {
    const first = this.#hits[0];
    const trimmed = this.#index.trimmed();
    if (!first || trimmed === undefined || first.row >= trimmed) return 0;
    let gone = firstEndingFrom(this.#hits, trimmed);
    // At most one non-overlapping match can straddle the cut.
    if ((this.#hits[gone]?.row ?? Infinity) < trimmed) gone += 1;
    const removed = this.#before + gone;
    this.#hits = this.#hits.slice(gone);
    this.#before = 0;
    return removed;
  }

  /** Trims before the page or beyond its far end can take unseen matches. */
  #unknownRank(): boolean {
    const trimmed = this.#index.trimmed();
    return (
      trimmed !== undefined &&
      trimmed > this.#hitsTrimmed &&
      (this.#before > 0 || trimmed > this.#covers.to + 1)
    );
  }

  #reply(reply: FromFinder): void {
    const inflight = this.#inflight;
    if (!inflight || reply.id !== inflight.id) return;
    if (reply.type === "started") {
      inflight.startedAt = performance.now();
      clearTimeout(this.#deadline);
      this.#deadline = setTimeout(() => this.#timeout(reply.id), this.#deadlineMs);
      return;
    }
    clearTimeout(this.#deadline);
    this.#inflight = undefined;
    this.#lastSearch = performance.now();
    // Reading and searching, as the deadline times it: never the worker's loading.
    this.#searchCost =
      inflight.readMs + (this.#lastSearch - (inflight.startedAt ?? this.#lastSearch));
    if (inflight.gen === this.#gen && this.#state.open && !inflight.resized) {
      if (
        this.#stale(reply.currentHit) ||
        ((inflight.mode === "next" || inflight.mode === "previous") &&
          this.#cutLine(inflight.trimmed)) ||
        (inflight.mode === "keep" && inflight.steps !== this.#steps)
      ) {
        // Reissue the user's search before announcing or taking pending
        // steps. Only a newer user action can supersede it, not output.
        if (!this.#queued?.announce) {
          this.#queued = { mode: inflight.mode, announce: inflight.announce };
        }
      } else {
        this.#take(reply, inflight);
      }
    }
    this.#next();
  }

  /**
   * The search ran past its deadline: the worker goes, and a new one reads
   * everything again. One that never began it did not load.
   */
  #timeout(id: number): void {
    const inflight = this.#inflight;
    if (!inflight || inflight.id !== id) return;
    this.#stopped(inflight.startedAt === undefined ? "unavailable" : "slow", inflight);
  }

  /** The worker failed to load, threw, or sent what cannot be read. */
  #failed(runner: FindRunner): void {
    if (this.#runner !== runner) return;
    const inflight = this.#inflight;
    this.#stopped("unavailable", inflight);
  }

  #stopped(why: "slow" | "unavailable", inflight: Inflight | undefined): void {
    this.#dropRunner();
    if (this.#state.open && (inflight === undefined || inflight.gen === this.#gen)) {
      // A failed refresh of an older term must leave the next term's steps queued.
      this.#pendingStep = undefined;
      this.#forget();
      this.#hitsGen = this.#gen;
      this.#set({
        count: 0,
        index: -1,
        error: undefined,
        slow: why === "slow",
        unavailable: why === "unavailable",
        ...(inflight?.announce === true ? { spoken: why === "slow" ? TOO_SLOW : UNAVAILABLE } : {}),
      });
      this.#clear();
    }
    this.#next();
  }

  #next(): void {
    const queued = this.#queued;
    this.#queued = undefined;
    if (queued) this.#search(queued.mode, queued.announce);
  }

  /** The match `mode` makes current: from the top of the view, or from the current one. */
  #keyFor(mode: Mode, top: number, trimmed: number): SearchKey {
    const current = this.#hitsEpoch === this.#index.epoch ? this.#current : undefined;
    // Without a marker, the current match by its own row, which a trim keeps.
    const at = this.#anchorAt(trimmed) ?? (current && { row: current.row, at: current.at });
    if (mode === "view" || !at) {
      // Without a current match, a step goes to the first or the last of all.
      if (mode === "next") return { row: 0 };
      if (mode === "previous") return { line: Number.MAX_SAFE_INTEGER, start: 0, after: -1 };
      return { row: top };
    }
    const after = mode === "next" ? 1 : mode === "previous" ? -1 : 0;
    return "row" in at
      ? { row: at.row, at: at.at, after }
      : { line: at.line, start: at.start, after };
  }

  #take(reply: Extract<FromFinder, { type: "found" }>, inflight: Inflight): void {
    this.#hits = reply.hits;
    this.#screen = this.#index.screen;
    this.#cells = this.#index.cells;
    this.#visible = reply.visible;
    this.#before = reply.before;
    this.#hitsTrimmed = inflight.trimmed;
    this.#covers = { from: reply.coversFrom, to: reply.coversTo, around: inflight.around };
    this.#hitsEpoch = inflight.epoch;
    this.#hitsGen = inflight.gen;
    const removed = this.#discardTrimmed();
    const index = reply.current - removed;
    const count = reply.total - removed;
    // Retain a surviving selection, even if the viewport has since moved.
    // Recheck the new line before speaking or consuming any relative step.
    const recount =
      (inflight.announce || this.#pendingStep?.gen === this.#gen) &&
      (this.#cutLine(inflight.trimmed) || this.#unknownRank());
    this.#set({
      count,
      error: undefined,
      slow: false,
      unavailable: false,
      ...(inflight.announce && !recount ? { spoken: countLabel(index, count) } : {}),
    });
    if (index < 0 || !reply.currentHit) {
      this.#current = undefined;
      this.#dropAnchor();
      this.#set({ index: -1, dodge: false, dodgeControls: false });
    } else {
      this.#makeCurrent(index, reply.currentHit);
      if (inflight.mode !== "keep") this.#reveal();
    }
    this.#draw();
    if (recount) {
      if (this.#queued?.announce) return;
      if (inflight.mode === "keep") {
        // Repeated cuts must not drive an immediate search on every reply.
        // Preserve the key and announcement until the next paced refresh.
        if (inflight.announce) this.#pendingRank = this.#gen;
        this.#queued = undefined;
        this.#later();
      } else {
        this.#queued = { mode: "keep", announce: inflight.announce };
      }
      return;
    }
    const pending = this.#pendingStep;
    this.#pendingStep = undefined;
    if (pending?.gen === this.#gen) {
      // One at a time: a step past the matches held waits again, and the rest with it.
      for (let left = Math.abs(pending.steps); left > 0; left -= 1) {
        this.step(pending.steps > 0 ? 1 : -1);
      }
    }
  }

  #makeCurrent(index: number, hit: FindHit): void {
    this.#dropAnchor();
    this.#current = hit;
    const trimmed = this.#index.trimmed();
    if (trimmed !== undefined && this.#hitsEpoch === this.#index.epoch) {
      const buffer = this.#term.buffer.active;
      const cursor = buffer.baseY + buffer.cursorY;
      const marker = this.#term.registerMarker(hit.line - trimmed - cursor);
      const row =
        hit.row === hit.line ? undefined : this.#term.registerMarker(hit.row - trimmed - cursor);
      if (marker) {
        const line = this.#index.line(hit.line);
        const next = hit.line - trimmed + (line?.rows ?? 0);
        const after =
          line && next < buffer.length ? this.#term.registerMarker(next - cursor) : undefined;
        const tail = after && line ? { after, units: line.length - hit.start } : undefined;
        const from = Math.max(hit.row, this.#screen.keys().next().value ?? Infinity);
        const mutable =
          line && from < hit.line + line.rows
            ? {
                rows: from - hit.row,
                units: (line.breaks?.[from - hit.line - 1] ?? 0) - hit.start,
              }
            : undefined;
        this.#anchor = {
          marker,
          start: hit.start,
          row,
          at: hit.at,
          cell: this.#cellOf(hit, trimmed),
          cols: this.#term.cols,
          tail,
          mutable,
        };
        // Output may have arrived while the reply was on its way, and
        // rewritten the match's row: its offset follows its cell.
        if (this.#searchTimer !== undefined || this.#queued || this.#inflight) this.#refreshTail();
        this.#syncStart();
      } else row?.dispose();
    }
    this.#set({ index });
  }

  /**
   * The cell `hit` starts in, in the text its search read: output may have
   * rewritten a screen row since, so those rows' cells come from that
   * read. Other rows were immutable then and are read now. O(cols).
   */
  #cellOf(hit: FindHit, trimmed: number): { col: number; unit: number } | undefined {
    let columns = this.#cells.get(hit.row);
    // In an ASCII row, each unit has its own cell.
    if (!columns && this.#screen.has(hit.row)) return { col: hit.at, unit: 0 };
    const buffer = this.#term.buffer.active;
    columns ??= linePlaces(buffer, hit.row - trimmed, 1).map((place) => place.col);
    const col = columns[hit.at];
    if (col === undefined) return undefined;
    let first = hit.at;
    while (first > 0 && columns[first - 1] === col) first -= 1;
    return { col, unit: hit.at - first };
  }

  /** The text offset of `cell` in buffer row `row` now. O(cols). */
  #offsetOf(row: number, cell: { col: number; unit: number }): number {
    return rowOffset(this.#term.buffer.active, row, cell.col) + cell.unit;
  }

  /** Lets go of the matches and the current one. */
  #forget(): void {
    this.#hits = [];
    this.#screen = new Map();
    this.#cells = new Map();
    this.#visible = undefined;
    this.#before = 0;
    this.#covers = { from: 0, to: Number.MAX_SAFE_INTEGER, around: undefined };
    this.#current = undefined;
    this.#dropAnchor();
    this.#set({ dodge: false, dodgeControls: false });
  }

  /** A resize can trim the start of a line whose end just changed. Keep
   * the distance to its next hard break current on the old grid. Only
   * read writable rows and rows newly entering scrollback, never the
   * immutable prefix of a long wrapped line. */
  #refreshTail(): void {
    const anchor = this.#anchor;
    if (!anchor?.mutable || anchor.cols !== this.#term.cols) return;
    const row = anchor.row ?? anchor.marker;
    if (row.isDisposed) return;
    const buffer = this.#term.buffer.active;
    let next = row.line + anchor.mutable.rows;
    // On the match's own row, from its cell: a rewrite there can move its offset.
    let units =
      anchor.mutable.rows === 0 && anchor.cell
        ? -this.#offsetOf(row.line, anchor.cell)
        : anchor.mutable.units;
    do {
      units += buffer.getLine(next)?.translateToString(true).normalize("NFC").length ?? 0;
      next += 1;
      if (next === buffer.baseY) anchor.mutable = { rows: next - row.line, units };
    } while (buffer.getLine(next)?.isWrapped);
    if (next <= buffer.baseY) anchor.mutable = undefined;
    if (anchor.tail?.after.line === next) {
      anchor.tail.units = units;
    } else {
      anchor.tail?.after.dispose();
      const after =
        next < buffer.length
          ? this.#term.registerMarker(next - buffer.baseY - buffer.cursorY)
          : undefined;
      anchor.tail = after && { after, units };
    }
  }

  /** After each write, as a resize that moves the rows may come next. */
  #rebaseAnchor(): void {
    this.#refreshTail();
    this.#syncStart();
  }

  /**
   * Keeps the current match's offset from its line start in step with the
   * buffer while the grid holds, as a reflow needs it and loses the rows.
   * A write can trim the line's first rows, and it can rewrite rows that
   * were on screen at the last read, as a wide character over two cells.
   * Rows the read found immutable keep their old offsets; the rest, and
   * the match's own row up to its cell, are read again: at most a screen
   * of rows. A trim moves the line start to the top row, marked anew.
   */
  #syncStart(): void {
    const anchor = this.#anchor;
    const hit = this.#current;
    const own = anchor?.row ?? anchor?.marker;
    if (
      !anchor ||
      !own ||
      own.isDisposed ||
      anchor.start === undefined ||
      anchor.cols !== this.#term.cols ||
      !hit
    )
      return;
    const top = this.#index.screen.keys().next().value ?? Infinity;
    const cutLine = anchor.marker.isDisposed;
    // Neither trimmed nor open to writes since the read: the offset holds.
    if (!cutLine && hit.row < top) return;
    // Rows as the read found the line: the match's, and those a trim took,
    // counted from where the line starts now. A marker placed by an earlier
    // trim already starts after rows of the read's line.
    const rowInLine = hit.row - hit.line;
    const lineRow = cutLine ? 0 : anchor.marker.line;
    const gone = rowInLine - (own.line - lineRow);
    if (gone < 0 || (cutLine && gone < 1)) return;
    const breaks = this.#index.line(hit.line)?.breaks;
    const cut = gone === 0 ? 0 : breaks?.[gone - 1];
    const from = Math.min(rowInLine, Math.max(gone, top - hit.line));
    const before = from === 0 ? 0 : breaks?.[from - 1];
    if (cut === undefined || before === undefined) return;
    const buffer = this.#term.buffer.active;
    let start = before - cut;
    for (let row = from; row < rowInLine; row += 1) {
      const text = buffer.getLine(lineRow + row - gone)?.translateToString(true);
      start += text?.normalize("NFC").length ?? 0;
    }
    start += anchor.cell ? this.#offsetOf(own.line, anchor.cell) : hit.at;
    if (cutLine) {
      const marker = this.#term.registerMarker(-(buffer.baseY + buffer.cursorY));
      if (!marker) return;
      anchor.marker = marker;
    }
    anchor.start = start;
  }

  /**
   * Where the current match is now, in absolute rows: on the same grid, its
   * own row and its cell's offset there; after a reflow, its line and
   * offset there, or what the next hard break leaves of the line.
   */
  #anchorAt(
    trimmed: number,
  ): { line: number; start: number } | { row: number; at: number } | undefined {
    const anchor = this.#anchor;
    if (!anchor) return undefined;
    const origin = anchor.marker.isDisposed ? 0 : anchor.marker.line;
    // Without reflow the match's own row is exact, even when output
    // extended the line, trimmed its prefix or rewrote cells before the
    // match in the same write. Its cell gives its offset in that row now.
    const own = anchor.row ?? anchor.marker;
    if (!own.isDisposed && anchor.cols === this.#term.cols) {
      const at = anchor.cell ? this.#offsetOf(own.line, anchor.cell) : anchor.at;
      return { row: own.line + trimmed, at };
    }
    if (!anchor.marker.isDisposed && anchor.start !== undefined)
      return { line: origin + trimmed, start: anchor.start };
    const row =
      anchor.row && !anchor.row.isDisposed
        ? { row: anchor.row.line + trimmed, at: anchor.at }
        : undefined;
    // A drag can clip or trim the prefix and then move the hit off its
    // old row. The next hard break still bounds the surviving text.
    const tail = anchor.tail;
    if (tail && !tail.after.isDisposed) {
      const line = this.#index.line(origin + trimmed);
      if (line && origin + line.rows === tail.after.line && line.length >= tail.units) {
        return { line: origin + trimmed, start: line.length - tail.units };
      }
    }
    return row;
  }

  #dropAnchor(): void {
    this.#anchor?.marker.dispose();
    this.#anchor?.row?.dispose();
    this.#anchor?.tail?.after.dispose();
    this.#anchor = undefined;
  }

  /**
   * Scrolls the current match into view, a third down, unless it shows
   * already, clear of the bar. One the bar still covers, at the top with no
   * rows above to scroll in, has the bar move clear.
   */
  #reveal(): void {
    const hit = this.#current;
    const trimmed = this.#index.trimmed();
    if (!hit || trimmed === undefined || this.#hitsEpoch !== this.#index.epoch) return;
    const buffer = this.#term.buffer.active;
    const first = hit.row - trimmed;
    const last = hit.lastRow - trimmed;
    const top = buffer.viewportY;
    const bottom = top + this.#term.rows - 1;
    const underHeader = first === top && this.#pane.hasStickyHeader?.();
    const cover = this.#cover?.();
    // Use the controls' resting position. Their temporary location at the
    // bottom shouldn't push the next hit to the last row of the screen.
    const corner = cover?.corner ?? [];
    if (!underHeader && first >= top && last <= bottom) {
      if (!cover || (first - top >= cover.rows && corner.every((box) => first - top >= box.rows)))
        return;
      const runs = this.#runsFor(hit, trimmed, new Map()) ?? [];
      if (!coverage(runs, top, [cover, ...corner], false).area) return;
    }
    // A short split can have several rows of badges above the usual landing row.
    const inset = Math.min(
      this.#term.rows - 1,
      Math.max(1, Math.floor(this.#term.rows / 3), ...corner.map((box) => Math.ceil(box.rows))),
    );
    this.#term.scrollToLine(Math.max(0, first - inset));
  }

  /** Prefer the top. In a short pane a wrapped match can reach both sites. */
  #place(runs: readonly CellRun[]): void {
    const cover = runs.length ? this.#cover?.() : undefined;
    const top = this.#term.buffer.active.viewportY;
    const move = (sites: readonly Sites[]) => {
      const upper = coverage(runs, top, sites, false);
      if (!upper.area) return false;
      const lower = coverage(runs, top, sites, true);
      return upper.centers === lower.centers
        ? upper.area > lower.area
        : upper.centers > lower.centers;
    };
    const dodge = cover ? move([cover]) : false;
    const dodgeControls = move(cover?.corner ?? []);
    if (this.#state.dodge !== dodge || this.#state.dodgeControls !== dodgeControls)
      this.#set({ dodge, dodgeControls });
  }

  /** A hit's cells, by buffer row; `undefined` when its line changed since the search. */
  #runsFor(
    hit: Pick<FindHit, "line" | "start" | "end">,
    trimmed: number,
    cache: Map<number, VisibleCells | undefined>,
  ): CellRun[] | undefined {
    if (!cache.has(hit.line)) {
      const line = this.#index.line(hit.line);
      const row = hit.line - trimmed;
      const buffer = this.#term.buffer.active;
      let cells: VisibleCells | undefined;
      if (line && row >= 0) {
        const first = Math.max(0, buffer.viewportY - row);
        const after = Math.min(line.rows, buffer.viewportY + this.#term.rows - row);
        if (
          first < after &&
          this.#unchanged(hit.line, first, after, trimmed) &&
          // An exact-width line can grow without changing the last row's
          // text. A new soft wrap invalidates regex end anchors too.
          !(this.#state.regex && after === line.rows && buffer.getLine(row + after)?.isWrapped)
        ) {
          const offset = line.breaks?.[first - 1] ?? 0;
          const end = line.breaks?.[after - 1] ?? line.length;
          const places = linePlaces(buffer, row + first, after - first);
          if (places.length >= end - offset) cells = { places, offset };
        }
      }
      cache.set(hit.line, cells);
    }
    const cells = cache.get(hit.line);
    if (!cells) return undefined;
    const start = Math.max(0, hit.start - cells.offset);
    const end = Math.min(cells.places.length, hit.end - cells.offset);
    return runsOf(cells.places, start, end);
  }

  /** A literal remains true when output only extends its last row. A
   * pattern may depend on the following text, so wait for the worker. */
  #unchanged(line: number, first: number, after: number, trimmed: number): boolean {
    const buffer = this.#term.buffer.active;
    for (let row = line + first; row < line + after; row += 1) {
      const prior = this.#screen.get(row);
      if (prior === undefined) continue;
      const text = buffer
        .getLine(row - trimmed)
        ?.translateToString(true)
        .normalize("NFC");
      if (text === prior) continue;
      if (this.#state.regex || row !== line + after - 1 || !text?.startsWith(prior)) return false;
    }
    return true;
  }

  /**
   * Draws every match on screen, keeping decorations that stay the same.
   * Runs that touch on a row in one colour are one decoration, so there
   * are at most rows × cols / 2 of them. O(M log + D).
   */
  #draw(): void {
    const colours = this.#state.open && this.#attached ? this.#pane.colours() : undefined;
    const trimmed = this.#index.trimmed();
    if (!colours || this.#state.count === 0 || this.#hitsEpoch !== this.#index.epoch) {
      this.#clear();
      return;
    }
    if (trimmed === undefined || !this.#index.fits()) {
      // Cleared, reset or resized under the matches: they show again after the next search,
      // which after a resize waits for the size to settle.
      this.#clear();
      this.#later();
      return;
    }
    const buffer = this.#term.buffer.active;
    const top = buffer.viewportY;
    const bottom = top + this.#term.rows - 1;
    const cache = new Map<number, VisibleCells | undefined>();
    const runs: { run: CellRun; colour: string }[] = [];
    const add = (hit: Pick<FindHit, "line" | "start" | "end">, colour: string) => {
      for (const run of this.#runsFor(hit, trimmed, cache) ?? []) {
        if (run.row >= top && run.row <= bottom) runs.push({ run, colour });
      }
    };
    const current = this.#current;
    // Only walk cells from the visible portion of a wrapped line.
    const shown =
      current !== undefined && current.lastRow - trimmed >= top && current.row - trimmed <= bottom;
    if (current && shown) add(current, colours.active);
    this.#place(runs.map(({ run }) => run));
    const visible = this.#visible;
    const rows = this.#term.rows;
    const overlap = visible && Math.abs(visible.top - (top + trimmed)) < rows;
    if (overlap) {
      // Output can scroll the view before the next search. Keep the ranges
      // on overlapping rows, clipped to the new viewport by #runsFor.
      // A step can move the active colour within a coalesced range without a worker trip.
      for (const range of visible.ranges) {
        if (
          current?.line === range.line &&
          current.start >= range.start &&
          current.end <= range.end
        ) {
          if (current.start > range.start) add({ ...range, end: current.start }, colours.match);
          if (current.end < range.end) add({ ...range, start: current.end }, colours.match);
        } else {
          add(range, colours.match);
        }
      }
    }
    if (visible?.top !== top + trimmed) {
      for (
        let index = firstEndingFrom(this.#hits, top + trimmed);
        index < this.#hits.length;
        index += 1
      ) {
        const hit = this.#hits[index];
        if (!hit || hit.row - trimmed > bottom) break;
        // Matches crossing the previous viewport's edge are in its ranges.
        if (overlap && hit.row < visible.top + rows && hit.lastRow >= visible.top) continue;
        if (hit.line !== current?.line || hit.start !== current.start) add(hit, colours.match);
      }
      // A view scrolled past the matches held finds again around itself, once per place.
      const covers = this.#covers;
      if (
        (top + trimmed < covers.from || bottom + trimmed > covers.to) &&
        covers.around !== top + trimmed &&
        this.#inflight?.around !== top + trimmed
      ) {
        this.#later();
      }
    }
    const wanted = new Map<string, { run: CellRun; colour: string }>();
    for (const { run, colour } of mergeRuns(runs)) {
      wanted.set(`${run.row}:${run.x}:${run.width}:${colour}:${colours.text}`, { run, colour });
    }
    const kept: Drawn[] = [];
    for (const drawn of this.#drawn) {
      // Keyed by where its marker is now: a trim moves the marker with its text.
      const key = `${drawn.marker.line}:${drawn.x}:${drawn.width}:${drawn.colour}:${drawn.text}`;
      if (!drawn.marker.isDisposed && wanted.delete(key)) {
        kept.push(drawn);
      } else {
        drawn.decoration.dispose();
        drawn.marker.dispose();
      }
    }
    for (const { run, colour } of wanted.values()) {
      const marker = this.#term.registerMarker(run.row - (buffer.baseY + buffer.cursorY));
      if (!marker) continue;
      const decoration = this.#term.registerDecoration({
        marker,
        x: run.x,
        width: run.width,
        backgroundColor: colour,
        foregroundColor: colours.text,
        layer: "top",
      });
      if (decoration) {
        kept.push({ marker, decoration, x: run.x, width: run.width, colour, text: colours.text });
      } else {
        marker.dispose();
      }
    }
    this.#drawn = kept;
  }

  #clear(): void {
    for (const drawn of this.#drawn) {
      drawn.decoration.dispose();
      drawn.marker.dispose();
    }
    this.#drawn = [];
  }

  #dropRunner(): void {
    clearTimeout(this.#deadline);
    this.#runner?.terminate();
    this.#runner = undefined;
    this.#inflight = undefined;
  }

  #set(change: Partial<FindState>): void {
    const next = { ...this.#state, ...change };
    if (next.open && change.canScope === undefined) {
      next.canScope = next.scoped || this.#pane.pickBlock() !== undefined;
    }
    if (sameState(next, this.#state)) return;
    this.#state = next;
    for (const listener of this.#listeners) listener();
  }
}

/** Only the current hit's visible rows, at most one run per screen row. */
function coverage(runs: readonly CellRun[], top: number, sites: readonly Sites[], bottom: boolean) {
  let area = 0;
  let centers = 0;
  for (const cover of sites) {
    const start = bottom ? (cover.bottomRow ?? Infinity) : (cover.fromRow ?? 0);
    const end = bottom ? (cover.bottomEnd ?? Infinity) : cover.rows;
    for (const run of runs) {
      const row = run.row - top;
      if (row + 1 <= start || row >= end) continue;
      const left = Math.max(run.x, cover.fromCol);
      const right = Math.min(run.x + run.width, cover.toCol ?? Infinity);
      if (right <= left) continue;
      area += (right - left) * (Math.min(row + 1, end) - Math.max(row, start));
      // Count half-integer cell centers without walking every column.
      if (start <= row + 0.5 && row + 0.5 < end)
        centers += Math.ceil(right - 0.5) - Math.ceil(left - 0.5);
    }
  }
  return { area, centers };
}

/** Runs that touch or overlap on one row in one colour, as one run. O(R log R). */
export function mergeRuns(
  runs: readonly { run: CellRun; colour: string }[],
): { run: CellRun; colour: string }[] {
  const sorted = runs.toSorted(
    (a, b) => a.run.row - b.run.row || a.run.x - b.run.x || a.colour.localeCompare(b.colour),
  );
  const out: { run: { row: number; x: number; width: number }; colour: string }[] = [];
  for (const { run, colour } of sorted) {
    const last = out.at(-1);
    if (
      last &&
      last.run.row === run.row &&
      last.colour === colour &&
      run.x <= last.run.x + last.run.width
    ) {
      last.run.width = Math.max(last.run.width, run.x + run.width - last.run.x);
    } else {
      out.push({ run: { ...run }, colour });
    }
  }
  return out;
}

function sameState(a: FindState, b: FindState): boolean {
  return (
    a.open === b.open &&
    a.term === b.term &&
    a.matchCase === b.matchCase &&
    a.regex === b.regex &&
    a.scoped === b.scoped &&
    a.canScope === b.canScope &&
    a.count === b.count &&
    a.index === b.index &&
    a.error === b.error &&
    a.slow === b.slow &&
    a.unavailable === b.unavailable &&
    a.spoken === b.spoken &&
    a.dodge === b.dodge &&
    a.dodgeControls === b.dodgeControls &&
    a.focusRequest === b.focusRequest
  );
}
