// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { IDecorationOptions } from "@xterm/xterm";
import { Terminal } from "@xterm/headless";
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  type FindCover,
  type FindTerminal,
  type MakeRunner,
  TerminalFind,
  TOO_SLOW,
  UNAVAILABLE,
  mergeRuns,
} from "./find-session.ts";
import { FinderCore, type ToFinder } from "./find-worker-core.ts";

const pause = (ms: number) => new Promise((resolve) => setTimeout(resolve, ms));

const COLOURS = { match: "#111111", active: "#222222", text: "#ffffff" };

interface Drawn extends IDecorationOptions {
  disposed: boolean;
}

/** How the in-thread worker misbehaves; changed as a test goes on. */
interface Behaviour {
  /** Begins a search and never ends it, as one stuck in a pattern. */
  silent?: boolean;
  /** Begins each search this late, as a worker still loading or reading. */
  startMs?: number;
  /** Never begins: as a worker whose script did not load, without the error. */
  neverStarts?: boolean;
  /** Fails as its script loads, as a worker that cannot be made. */
  broken?: boolean;
  /** Runs once a search has begun and before it ends, as the search's own work. */
  searching?: () => void;
}

/** The worker's code in this thread, answering after the current task as a worker would. */
function inThread(behaviour: Behaviour = {}) {
  const posted: ToFinder[] = [];
  let made = 0;
  let terminated = 0;
  /** While set, answers wait until `release`. */
  let holding = false;
  const held: (() => void)[] = [];
  let failCurrent: (() => void) | undefined;
  const make: MakeRunner = (reply, fail) => {
    failCurrent = fail;
    made += 1;
    const core = new FinderCore();
    let alive = true;
    if (behaviour.broken) {
      setTimeout(() => alive && fail(), 0);
    }
    return {
      post(message) {
        posted.push(message);
        if (behaviour.broken) return;
        const wait = message.type === "search" ? (behaviour.startMs ?? 0) : 0;
        setTimeout(() => {
          if (!alive) return;
          core.handle(message, (answer) => {
            if (behaviour.neverStarts) return;
            if (behaviour.silent && answer.type === "found") return;
            if (holding && answer.type === "found") held.push(() => alive && reply(answer));
            else reply(answer);
            if (answer.type === "started") behaviour.searching?.();
          });
        }, wait);
      },
      terminate() {
        alive = false;
        terminated += 1;
      },
    };
  };
  return {
    make,
    behaviour,
    posted,
    searches: () => posted.filter((message) => message.type === "search").length,
    waiting: () => held.length,
    syncs: () => posted.filter((message) => message.type === "sync"),
    made: () => made,
    fail: () => failCurrent?.(),
    terminated: () => terminated,
    hold: () => {
      holding = true;
    },
    release: () => {
      holding = false;
      for (const answer of held.splice(0)) answer();
    },
  };
}

const finds: { find: TerminalFind; term: Terminal }[] = [];
afterEach(() => {
  vi.restoreAllMocks();
  for (const { find, term } of finds.splice(0)) {
    find.dispose();
    term.dispose();
  }
});

function setup(
  options: {
    cols?: number;
    rows?: number;
    scrollback?: number;
    runner?: ReturnType<typeof inThread>;
    deadlineMs?: number;
    cover?: FindCover;
    /** The one block "In this command" can take, by its cells. */
    block?: { from: number; fromX: number; to: number; toX: number | undefined };
    /** Each row read costs this long on the page's clock, which then only reads move. */
    readMs?: number;
    /** False for a terminal that registers no markers, as on a screen without marker support. */
    markers?: boolean;
  } = {},
) {
  const term = new Terminal({
    cols: options.cols ?? 40,
    rows: options.rows ?? 10,
    scrollback: options.scrollback ?? 1000,
    allowProposedApi: true,
  });
  const decorations: Drawn[] = [];
  let clock = 0;
  if (options.readMs !== undefined) vi.spyOn(performance, "now").mockImplementation(() => clock);
  const readMs = options.readMs ?? 0;
  const view: FindTerminal = {
    get buffer() {
      if (readMs === 0) return term.buffer;
      const active = term.buffer.active;
      return {
        onBufferChange: (listener: () => void) => term.buffer.onBufferChange(listener),
        active: new Proxy(active, {
          get(target, key) {
            if (key !== "getLine") return Reflect.get(target, key);
            return (y: number) => {
              clock += readMs;
              return target.getLine(y);
            };
          },
        }),
      };
    },
    get cols() {
      return term.cols;
    },
    get rows() {
      return term.rows;
    },
    onWriteParsed: (listener) => term.onWriteParsed(listener),
    onScroll: (listener) => term.onScroll(listener),
    onResize: (listener) => term.onResize(listener),
    registerMarker: (offset) =>
      options.markers === false ? undefined : term.registerMarker(offset),
    registerDecoration: (decoration) => {
      const drawn: Drawn = {
        ...decoration,
        disposed: false,
      };
      decorations.push(drawn);
      return {
        dispose: () => {
          drawn.disposed = true;
        },
      };
    },
    scrollToLine: (line) => term.scrollToLine(line),
  };
  const runner = options.runner ?? inThread();
  let colours = COLOURS;
  const find = new TerminalFind(
    view,
    {
      pickBlock: () => (options.block ? 1 : undefined),
      blockRange: () => options.block,
      colours: () => colours,
    },
    {
      runner: runner.make,
      deadlineMs: options.deadlineMs ?? 1000,
      typingMs: 20,
      resizeMs: 60,
      startupMs: 300,
    },
  );
  if (options.cover) {
    const cover = options.cover;
    find.setCover(() => cover);
  }
  find.setAttached(true);
  finds.push({ find, term });
  const write = (text: string) => new Promise<void>((resolve) => term.write(text, resolve));
  const live = () => decorations.filter((drawn) => !drawn.disposed && !drawn.marker.isDisposed);
  return {
    term,
    find,
    runner,
    write,
    live,
    setColours: (next: typeof COLOURS) => {
      colours = next;
    },
  };
}

describe("a terminal's find", () => {
  it("waits for typing to pause before it searches", async () => {
    const { find, runner, write } = setup();
    await write("needle\r\n");
    find.open("x");
    await vi.waitFor(() => expect(find.state.spoken).toBe("No results"));
    const before = runner.searches();
    for (const term of ["ne", "nee", "need", "needl", "needle"]) find.setQuery({ term });
    await vi.waitFor(() => expect(find.state.spoken).toBe("1 of 1"));
    expect(runner.searches() - before).toBe(1);
  });

  it("stops a search past its deadline, says so, and does not run it again for output", async () => {
    const runner = inThread({ silent: true });
    const { find, write } = setup({ runner, deadlineMs: 50 });
    await write("line\r\n");
    find.open("line");
    await vi.waitFor(() => expect(find.state.slow).toBe(true));
    expect(find.state.spoken).toBe(TOO_SLOW);
    expect(runner.terminated()).toBe(1);
    const searches = runner.searches();
    await write("more line\r\n");
    await new Promise((resolve) => setTimeout(resolve, 250));
    expect(runner.searches()).toBe(searches);
    // A new query runs in a new worker, which reads everything.
    find.setQuery({ matchCase: true });
    expect(runner.made()).toBe(2);
    const last = runner.syncs().at(-1);
    expect(last?.type === "sync" && last.reset).toBe(true);
  });

  it("times a search from when it begins, not while its worker starts", async () => {
    const runner = inThread({ startMs: 200 });
    const { find, write } = setup({ runner, deadlineMs: 50 });
    await write("line\r\n");
    find.open("line");
    await vi.waitFor(() => expect(find.state.count).toBe(1));
    expect(find.state.slow).toBe(false);
  });

  it("reads only new rows as output comes", async () => {
    const { find, runner, write } = setup({ rows: 10 });
    await write(Array.from({ length: 200 }, (_, n) => `line ${n}`).join("\r\n"));
    find.open("line");
    await vi.waitFor(() => expect(find.state.count).toBe(200));
    await write("\r\nline 200\r\nline 201");
    await vi.waitFor(() => expect(find.state.count).toBe(202));
    const last = runner.syncs().at(-1);
    if (last?.type !== "sync") throw new Error("no sync");
    expect(last.reset).toBe(false);
    expect(last.lines.length).toBeLessThanOrEqual(12);
  });

  it("keeps its highlights on their text as the scrollback trims", async () => {
    // As the review's lab: a full scrollback, every third line a match.
    const { term, find, write, live } = setup({ cols: 40, rows: 10, scrollback: 30 });
    let n = 0;
    const line = () => {
      n += 1;
      return `${n % 3 === 0 ? `ERROR ${n}` : `info ${n} ok`}\r\n`;
    };
    for (let index = 0; index < 60; index += 1) {
      // oxlint-disable-next-line no-await-in-loop -- output lands in order
      await write(line());
    }
    find.open("error");
    /** Every decoration on a match; with `all`, every match on screen decorated. */
    const check = (all: boolean) => {
      const buffer = term.buffer.active;
      const decorated = live().map((drawn) => drawn.marker.line);
      for (const row of decorated) {
        expect(buffer.getLine(row)?.translateToString(true)).toMatch(/^ERROR/u);
      }
      const shown: number[] = [];
      for (let row = buffer.viewportY; row < buffer.viewportY + term.rows; row += 1) {
        if (buffer.getLine(row)?.translateToString(true).startsWith("ERROR")) shown.push(row);
      }
      // Before the search after new output, its newest matches may wait.
      const covered = all ? decorated.toSorted((a, b) => a - b) : shown;
      expect(covered).toEqual(shown);
    };
    await vi.waitFor(() => expect(live().length).toBeGreaterThan(0));
    check(true);
    for (let burst = 0; burst < 5; burst += 1) {
      for (let index = 0; index < 4; index += 1) {
        // oxlint-disable-next-line no-await-in-loop -- output lands in order
        await write(line());
      }
      // The scroll's redraw, before the next search.
      // oxlint-disable-next-line no-await-in-loop -- one burst at a time
      await new Promise((resolve) => setTimeout(resolve, 30));
      check(false);
      // oxlint-disable-next-line no-await-in-loop -- one burst at a time
      await new Promise((resolve) => setTimeout(resolve, 200));
      check(true);
    }
    // Read back in the scrollback as output goes on: the rows shown are old ones.
    term.scrollToLine(5);
    for (let burst = 0; burst < 3; burst += 1) {
      for (let index = 0; index < 4; index += 1) {
        // oxlint-disable-next-line no-await-in-loop -- output lands in order
        await write(line());
      }
      // oxlint-disable-next-line no-await-in-loop -- one burst at a time
      await new Promise((resolve) => setTimeout(resolve, 200));
      expect(term.buffer.active.viewportY).toBeLessThan(term.buffer.active.baseY);
      check(true);
    }
  });

  it("steps at once while a search for output runs", async () => {
    const runner = inThread();
    const { find, write } = setup({ runner, deadlineMs: 5000 });
    await write("hit a\r\nhit b\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(find.state.index).toBe(0));
    runner.hold();
    const searches = runner.searches();
    await write("more\r\n");
    await vi.waitFor(() => expect(runner.searches()).toBe(searches + 1));
    find.step(1);
    expect(find.state.index).toBe(1);
    runner.release();
  });

  it("keeps a step taken while a search for output runs", async () => {
    const runner = inThread();
    const { find, write } = setup({ runner, deadlineMs: 5000 });
    await write("hit a\r\nhit b\r\nhit c\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(find.state.index).toBe(0));
    runner.hold();
    const searches = runner.searches();
    await write("more hit\r\n");
    await vi.waitFor(() => expect(runner.searches()).toBe(searches + 1));
    find.step(1);
    expect(find.state.index).toBe(1);
    runner.release();
    // The search asked for before the step does not undo it; the one after counts the new match.
    await vi.waitFor(() => expect(find.state.count).toBe(4));
    expect(find.state.index).toBe(1);
    find.step(1);
    expect(find.state.index).toBe(2);
  });

  it("steps through a newer query's matches when Enter comes while its search waits", async () => {
    const runner = inThread();
    const { find, write } = setup({ runner, deadlineMs: 5000 });
    await write("hit a\r\nhit b\r\nzz 1\r\nzz 2\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(find.state.index).toBe(0));
    // A search for output, held; the new term's search waits behind it.
    runner.hold();
    const searches = runner.searches();
    await write("more\r\n");
    await vi.waitFor(() => expect(runner.searches()).toBe(searches + 1));
    find.setQuery({ term: "zz" });
    await pause(60);
    find.step(1);
    expect(find.state.index).toBe(0);
    runner.release();
    await vi.waitFor(() => expect(find.state.spoken).toBe("2 of 2"));
    expect(find.state.term).toBe("zz");
  });

  it("keeps a newer step when the worker refreshing the old term fails", async () => {
    const { find, write, runner, live } = setup();
    await write("old old old\r\nnew new");
    find.open("old");
    await vi.waitFor(() => expect(find.state.spoken).toBe("1 of 3"));
    runner.hold();
    await write("\r\nmore");
    await vi.waitFor(() => expect(runner.searches()).toBe(2));
    find.setQuery({ term: "new" });
    find.step(-1);
    runner.fail();
    runner.release();
    await vi.waitFor(() => expect(find.state.count).toBe(2));
    expect(find.state.spoken).toBe("2 of 2");
    expect(live().find((d) => d.backgroundColor === COLOURS.active)?.x).toBe(4);
    find.step(1);
    expect(find.state.spoken).toBe("1 of 2");
  });

  it("waits for the other screen's search before a step", async () => {
    const runner = inThread();
    const { find, write } = setup({ runner, deadlineMs: 5000 });
    await write("hit a\r\nhit b\r\nhit c");
    find.open("hit");
    await vi.waitFor(() => expect(find.state.index).toBe(0));
    // A full-screen program's screen: its search, for output, is held.
    runner.hold();
    const searches = runner.searches();
    await write("\u001b[?1049h\u001b[Hhit z");
    await vi.waitFor(() => expect(runner.searches()).toBeGreaterThan(searches));
    find.step(1);
    // Not a step through the other screen's matches.
    expect(find.state.index).toBe(0);
    runner.release();
    await vi.waitFor(() => expect(find.state.count).toBe(1));
    expect(find.state.index).toBe(0);
  });

  it("finishes a search on an alternate screen without marker support (#910)", async () => {
    const { term, find, write, runner } = setup({ markers: false });
    await write("\u001b[?1049h\u001b[Hhit hit");
    expect(term.buffer.active.type).toBe("alternate");
    runner.hold();
    find.open("hit");
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    find.step(1);
    vi.useFakeTimers();
    try {
      runner.release();
      expect(find.state.spoken).toBe("2 of 2");
      vi.advanceTimersByTime(1000);
      expect(runner.searches()).toBe(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not step through an older query's matches while its pane is hidden", async () => {
    const { term, find, write } = setup({ rows: 10 });
    await write(
      `${Array.from({ length: 40 }, (_, n) => (n % 10 === 5 ? "Hit" : `line ${n}`)).join("\r\n")}\r\n`,
    );
    term.scrollToLine(0);
    find.open("hit");
    await vi.waitFor(() => expect(find.state.count).toBe(4));
    expect(term.buffer.active.viewportY).toBe(0);
    find.setAttached(false);
    // A new query while out of sight: its search waits for the pane, and so does a step.
    find.setQuery({ matchCase: true });
    find.step(1);
    expect(find.state.index).toBe(0);
    expect(term.buffer.active.viewportY).toBe(0);
    find.setAttached(true);
    await vi.waitFor(() => expect(find.state.spoken).toBe("No results"));
  });

  it("searches a block from its command's cell to the cell where it ended", async () => {
    // The prompt before the command and the next prompt after it share its rows.
    const block = { from: 0, fromX: 6, to: 1, toX: 2 };
    const { find, write } = setup({ block });
    await write("hit $ echo hit\r\nok$ hit\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(find.state.count).toBe(3));
    find.setScoped(true);
    await vi.waitFor(() => expect(find.state.count).toBe(1));
    expect(find.state.scoped).toBe(true);
  });

  it("waits while its pane is hidden, and draws again when shown", async () => {
    const { find, runner, write, live } = setup();
    await write("hit\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(live()).toHaveLength(1));
    find.setAttached(false);
    const searches = runner.searches();
    await write("hit again\r\n");
    await new Promise((resolve) => setTimeout(resolve, 250));
    expect(runner.searches()).toBe(searches);
    find.setAttached(true);
    await vi.waitFor(() => expect(find.state.count).toBe(2));
    expect(live()).toHaveLength(2);
  });

  it("drops a search on its way when its pane hides, and finds again when shown", async () => {
    const runner = inThread();
    const { term, find, write } = setup({ runner, rows: 10, deadlineMs: 5000 });
    await write(
      `${Array.from({ length: 40 }, (_, n) => (n === 35 ? "hit" : `line ${n}`)).join("\r\n")}\r\n`,
    );
    term.scrollToLine(0);
    find.open("x");
    await vi.waitFor(() => expect(find.state.spoken).toBe("No results"));
    // The user's search, held, then the pane hides before its reply.
    runner.hold();
    const searches = runner.searches();
    find.setQuery({ term: "hit" });
    await vi.waitFor(() => expect(runner.searches()).toBe(searches + 1));
    find.setAttached(false);
    runner.release();
    await pause(50);
    expect(term.buffer.active.viewportY).toBe(0);
    expect(find.state.count).toBe(0);
    expect(find.state.spoken).toBe("No results");
    // Shown again: found, said and shown.
    find.setAttached(true);
    await vi.waitFor(() => expect(find.state.spoken).toBe("1 of 1"));
    expect(term.buffer.active.viewportY).toBeGreaterThan(0);
  });

  it("says the count when the user asks, not as output changes it", async () => {
    const { find, write } = setup();
    await write("hit a\r\nhit b\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(find.state.spoken).toBe("1 of 2"));
    find.step(1);
    expect(find.state.spoken).toBe("2 of 2");
    await write("hit c\r\n");
    await vi.waitFor(() => expect(find.state.count).toBe(3));
    expect(find.state.spoken).toBe("2 of 2");
  });

  it("steps after the search when Enter comes before typing pauses", async () => {
    const { find, write } = setup();
    await write("hit a\r\nhit b\r\n");
    find.open("x");
    await vi.waitFor(() => expect(find.state.spoken).toBe("No results"));
    find.setQuery({ term: "hit" });
    find.step(1);
    await vi.waitFor(() => expect(find.state.spoken).toBe("2 of 2"));
  });

  it("takes the focus once per request", () => {
    const { find } = setup();
    find.open();
    expect(find.takeFocus(find.state.focusRequest)).toBe(true);
    expect(find.takeFocus(find.state.focusRequest)).toBe(false);
    find.open();
    expect(find.takeFocus(find.state.focusRequest)).toBe(true);
  });

  it("scrolls a match out from under the bar", async () => {
    const { term, find, write } = setup({ cols: 40, rows: 10, cover: { rows: 2, fromCol: 20 } });
    await write(
      Array.from({ length: 40 }, (_, n) => `${"x".repeat(30)}${n === 20 ? "hit" : ""}`).join(
        "\r\n",
      ),
    );
    term.scrollToLine(20);
    find.open("hit");
    // On the top row, past column 20: under the bar, so it moves a third down.
    await vi.waitFor(() => expect(find.state.count).toBe(1));
    expect(term.buffer.active.viewportY).toBe(20 - 3);
  });

  it("moves the bar clear of a match under it that no scroll can reveal", async () => {
    const { term, find, write } = setup({ cols: 40, rows: 10, cover: { rows: 2, fromCol: 20 } });
    // No scrollback: the top row, past column 20, stays under the bar.
    await write(`${"x".repeat(30)}hit\r\n\r\n\r\nhit`);
    find.open("hit");
    await vi.waitFor(() => expect(find.state.count).toBe(2));
    expect(term.buffer.active.viewportY).toBe(0);
    expect(find.state.dodge).toBe(true);
    // A match the bar leaves clear: back where it was.
    find.step(1);
    expect(find.state.dodge).toBe(false);
    find.step(1);
    expect(find.state.dodge).toBe(true);
    find.close();
    expect(find.state.dodge).toBe(false);
  });

  it("exposes as much of a cell as possible when both sites clip it (#910)", async () => {
    const { find, write } = setup({
      cols: 40,
      rows: 2,
      cover: {
        rows: 1,
        fromCol: 0,
        toCol: 10,
        corner: [{ fromCol: 38.5, rows: 1.2, bottomRow: 0.8, bottomEnd: 2 }],
      },
    });
    await write(" ".repeat(39) + "Q\r\n" + " ".repeat(39) + "Q");
    find.open("Q");
    await vi.waitFor(() => expect(find.state.count).toBe(2));
    expect(find.state.dodgeControls).toBe(true);
    find.step(1);
    expect(find.state.dodgeControls).toBe(false);
    find.step(-1);
    expect(find.state.dodgeControls).toBe(true);
  });

  it("keeps the top when the bottom would hide more of a wrapped match", async () => {
    const { find, write } = setup({
      cols: 40,
      rows: 4,
      cover: { rows: 1, fromCol: 20, bottomRow: 2, bottomEnd: 4 },
    });
    await write("x".repeat(39) + "a".repeat(121));
    find.open("a".repeat(121));
    await vi.waitFor(() => expect(find.state.count).toBe(1));
    expect(find.state.dodge).toBe(false);
  });

  it("brings the bar back once output or a scroll takes the match from under it", async () => {
    const { term, find, write } = setup({ cols: 40, rows: 10, cover: { rows: 2, fromCol: 20 } });
    await write(`${"x".repeat(30)}hit\r\n`);
    find.open("hit");
    await vi.waitFor(() => expect(find.state.dodge).toBe(true));
    // Output scrolls the match into the scrollback.
    await write("line\r\n".repeat(30));
    await vi.waitFor(() => expect(find.state.dodge).toBe(false));
    // Shown again at the top, which no scroll clears, then the view scrolled away.
    find.step(1);
    expect(term.buffer.active.viewportY).toBe(0);
    expect(find.state.dodge).toBe(true);
    term.scrollToBottom();
    await vi.waitFor(() => expect(find.state.dodge).toBe(false));
  });

  it("finds no cells for a current match scrolled out of view", async () => {
    const { term, find, write } = setup({ cols: 40, rows: 10 });
    // A line of 51 rows, its match current, then the view far below it.
    await write(
      `hit${"x".repeat(2000)}\r\n${Array.from({ length: 100 }, (_, n) => `row ${n}`).join("\r\n")}`,
    );
    term.scrollToLine(0);
    find.open("hit");
    await vi.waitFor(() => expect(find.state.index).toBe(0));
    term.scrollToBottom();
    const getLine = vi.spyOn(term.buffer.active, "getLine");
    find.redraw();
    expect(getLine.mock.calls.filter(([row]) => row <= 50)).toEqual([]);
  });

  it("maps only visible cells of one long wrapped line when repainting a dense page", async () => {
    const { term, find, write, live } = setup({ cols: 100, rows: 52 });
    await write("a".repeat(12_000) + "\r\n");
    find.open("a");
    await vi.waitFor(() => expect(find.state.count).toBe(12_000));
    const buffer = term.buffer.active;
    const getLine = vi.spyOn(buffer, "getLine");
    find.redraw();
    expect(getLine.mock.calls.some(([row]) => row < buffer.viewportY)).toBe(false);
    expect(unlit(term, live)).toEqual({ want: 5100, unlit: [] });
    find.step(1);
    expect(live().find((d) => d.backgroundColor === COLOURS.active)?.x).toBe(1);
  });

  it("draws again in the theme's colours", async () => {
    const { find, write, live, setColours } = setup();
    await write("hit\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(live()).toHaveLength(1));
    setColours({ match: "#333333", active: "#444444", text: "#000000" });
    find.redraw();
    expect(live().map((drawn) => drawn.backgroundColor)).toEqual(["#444444"]);
  });

  it("reads everything again after a reset", async () => {
    const { find, runner, write } = setup();
    await write("hit\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(find.state.count).toBe(1));
    const before = runner.syncs().length;
    // As the controller does, from the reset's escape, before xterm.js resets.
    find.reset();
    await write("\u001bchit hit\r\n");
    await vi.waitFor(() => expect(find.state.count).toBe(2));
    const next = runner.syncs()[before];
    expect(next?.type === "sync" && next.reset).toBe(true);
  });

  it("reads everything again once after a resize, when the size settles", async () => {
    const { term, find, runner, write, live } = setup({ cols: 40, rows: 10 });
    await write(
      Array.from({ length: 100 }, (_, n) => `hit ${n} ${"x".repeat(n % 30)}`).join("\r\n"),
    );
    find.open("hit");
    await vi.waitFor(() => expect(find.state.count).toBe(100));
    expect(live().length).toBeGreaterThan(0);
    const reads = runner.syncs().filter((sync) => sync.reset).length;
    // Advance the drag in 20 ms steps even on a busy test host.
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      for (const cols of [38, 36, 34, 32, 30]) {
        term.resize(cols, 10);
        expect(live()).toHaveLength(0);
        const written = write("more\r\n");
        // oxlint-disable-next-line no-await-in-loop -- one parsed write per drag step
        await vi.advanceTimersByTimeAsync(20);
        // oxlint-disable-next-line no-await-in-loop -- the write must precede the next resize
        await written;
      }
      expect(runner.syncs().filter((sync) => sync.reset).length).toBe(reads);
      await vi.advanceTimersByTimeAsync(45);
      expect(runner.syncs().filter((sync) => sync.reset).length).toBe(reads + 1);
      expect(live().length).toBeGreaterThan(0);
      await vi.advanceTimersByTimeAsync(120);
      expect(runner.syncs().filter((sync) => sync.reset).length).toBe(reads + 1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("counts reading the rows in what a search costs, and waits for output after a dear one", async () => {
    // 300 rows at 2 ms each: a first read of 600 ms on the page's clock.
    const { find, runner, write } = setup({ rows: 10, readMs: 2 });
    await write(Array.from({ length: 300 }, (_, n) => `hit ${n}`).join("\r\n"));
    find.open("hit");
    await vi.waitFor(() => expect(find.state.count).toBe(300));
    const searches = runner.searches();
    await write("\r\nhit 300");
    // A search for output waits four times what the last one cost.
    await pause(400);
    expect(runner.searches()).toBe(searches);
  });

  it("does not count its worker's loading in what a search costs (#910)", async () => {
    // A worker that begins 300 ms late: output would wait 1.2 s if that counted.
    const runner = inThread({ startMs: 300 });
    const { find, write } = setup({ runner });
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
    try {
      const initial = write("hit\r\n");
      await vi.runAllTimersAsync();
      await initial;
      find.open("hit");
      await vi.advanceTimersByTimeAsync(300);
      expect(find.state.count).toBe(1);
      const searches = runner.searches();
      const more = write("hit\r\n");
      // The output refresh waits only its 100 ms floor.
      await vi.advanceTimersByTimeAsync(50);
      await more;
      expect(runner.searches()).toBe(searches);
      await vi.advanceTimersByTimeAsync(100);
      expect(runner.searches()).toBe(searches + 1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("counts the worker's own search in what a search costs", async () => {
    // A search of 300 ms in the worker, on a page clock only the search moves.
    let clock = 0;
    vi.spyOn(performance, "now").mockImplementation(() => clock);
    const runner = inThread({
      searching: () => {
        clock += 300;
      },
    });
    const { find, write } = setup({ runner });
    await write("hit\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(find.state.count).toBe(1));
    const searches = runner.searches();
    await write("hit\r\n");
    // A search for output waits four times what the last one cost.
    await pause(400);
    expect(runner.searches()).toBe(searches);
  });

  it("waits for the final grid through two resizes and a stale worker reply", async () => {
    const { term, find, runner, write, live } = setup();
    await write("hit " + "x".repeat(26) + "\r\nhit two\r\nhit three\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(find.state.count).toBe(3));
    find.step(1);
    runner.hold();
    term.resize(20, 10);
    find.step(1);
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    find.step(1);
    term.resize(15, 10);
    find.step(-1);
    runner.release();
    expect(find.state.index).toBe(1);
    expect(live()).toHaveLength(0);
    await vi.waitFor(() => expect(find.state.spoken).toBe("3 of 3"));
    const active = () =>
      live().find((item) => item.backgroundColor === COLOURS.active)?.marker.line;
    expect(active()).toBe(3);
    find.step(1);
    expect(active()).toBe(0);
  });

  it("keeps the current match when a narrower pane rewraps the lines", async () => {
    const { term, find, write } = setup({ cols: 40, rows: 10 });
    await write(
      Array.from({ length: 30 }, (_, n) => `hit ${n} ${"x".repeat(n % 3 === 0 ? 30 : 4)}`).join(
        "\r\n",
      ),
    );
    find.open("hit");
    await vi.waitFor(() => expect(find.state.count).toBe(30));
    // The current match by its text: "hit 7".
    while (find.state.index !== 7) find.step(1);
    const current = () => {
      const buffer = term.buffer.active;
      for (let row = 0; row < buffer.length; row += 1) {
        const text = buffer.getLine(row)?.translateToString(true) ?? "";
        if (text.startsWith(`hit ${find.state.index} `))
          return text.split(" ").slice(0, 2).join(" ");
      }
      return undefined;
    };
    expect(current()).toBe("hit 7");
    term.scrollToBottom();
    for (const cols of [30, 20, 50]) {
      term.resize(cols, 10);
      // oxlint-disable-next-line no-await-in-loop -- one size at a time
      await pause(150);
      expect(find.state.index).toBe(7);
    }
  });

  it.each(["", "!"])(
    "keeps the first hit when one write appends %j and trims its wrapped prefix (#910)",
    async (suffix) => {
      const { term, find, runner, write, live } = setup();
      const current = () => live().find((d) => d.backgroundColor === COLOURS.active)?.x;
      await write("x".repeat(40) + "hit hit");
      find.open("hit");
      await vi.waitFor(() => expect(current()).toBe(0));
      runner.hold();
      await write(suffix + "\r\n".repeat(1009));
      expect(term.buffer.active.getLine(0)?.translateToString(true)).toBe("hit hit" + suffix);
      term.scrollToTop();
      await vi.waitFor(() => expect(runner.waiting()).toBe(1));
      runner.release();
      const columns = [current()];
      find.step(1);
      columns.push(current());
      find.step(1);
      expect([...columns, current()]).toEqual([0, 4, 0]);
    },
  );

  it("keeps the first hit by its cell through a wide-character rewrite and trim (#910)", async () => {
    const { term, find, runner, write, live } = setup();
    const current = () => live().find((d) => d.backgroundColor === COLOURS.active)?.x;
    await write("x".repeat(42) + "hit hit");
    find.open("hit");
    await vi.waitFor(() => expect(current()).toBe(2));
    runner.hold();
    // The wide character takes the two cells before the first hit: the hits keep
    // their cells, 2 and 6, but sit at text offsets 1 and 5 of the row now.
    await write("\r漢" + "\r\n".repeat(1009));
    expect(term.buffer.active.getLine(0)?.translateToString(true)).toBe("漢hit hit");
    term.scrollToTop();
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    runner.release();
    const columns = [current()];
    find.step(1);
    columns.push(current());
    find.step(1);
    expect([...columns, current()]).toEqual([2, 6, 2]);
  });

  it("keeps the second hit when a trim overtakes an output refresh (#910)", async () => {
    const { term, find, runner, write, live } = setup({ cols: 10, rows: 3, scrollback: 3 });
    const current = () => live().find((d) => d.backgroundColor === COLOURS.active)?.x;
    await write("x".repeat(10) + "hit hit");
    find.open("hit");
    await vi.waitFor(() => expect(current()).toBe(0));
    find.step(1);
    expect(current()).toBe(4);
    runner.hold();
    await write("?");
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    await write("!" + "\r\n".repeat(5));
    expect(term.buffer.active.getLine(0)?.translateToString(true)).toBe("hit hit?!");
    term.scrollToTop();
    runner.release();
    runner.hold();
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    runner.release();
    const columns = [current()];
    find.step(1);
    columns.push(current());
    find.step(1);
    expect([...columns, current()]).toEqual([4, 0, 4]);
  });

  it("keeps the second hit through a trim, another write and a resize (#910)", async () => {
    const { term, find, runner, write, live } = setup({ cols: 10, rows: 3, scrollback: 3 });
    const current = () => live().find((d) => d.backgroundColor === COLOURS.active)?.x;
    await write("x".repeat(10) + "hit hit");
    find.open("hit");
    await vi.waitFor(() => expect(current()).toBe(0));
    find.step(1);
    expect(current()).toBe(4);
    runner.hold();
    await write("?");
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    await write("!" + "\r\n".repeat(5));
    expect(term.buffer.active.getLine(0)?.translateToString(true)).toBe("hit hit?!");
    // The trim marked the line anew at the surviving row: this write must not count it twice.
    await write("!");
    term.scrollToTop();
    term.resize(20, 3);
    const searches = runner.searches();
    runner.release();
    await vi.waitFor(() => expect(runner.searches()).toBeGreaterThan(searches));
    // The resize settles and its refresh replies; the surviving row is in view to be drawn.
    await pause(150);
    term.scrollToTop();
    await vi.waitFor(() => expect(current()).toBeDefined());
    const columns = [current()];
    find.step(1);
    columns.push(current());
    find.step(1);
    expect([...columns, current()]).toEqual([4, 0, 4]);
  });

  it("keeps the first hit's cell when a held refresh returns after a rewrite (#910)", async () => {
    const { term, find, runner, write, live } = setup();
    const current = () => live().find((d) => d.backgroundColor === COLOURS.active)?.x;
    await write("xxhit hit");
    find.open("hit");
    await vi.waitFor(() => expect(current()).toBe(2));
    runner.hold();
    await write("!");
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    // The held reply read "xxhit hit!": its first hit is at text offset 2, now 1.
    await write("\r漢");
    expect(term.buffer.active.getLine(0)?.translateToString(true)).toBe("漢hit hit!");
    runner.release();
    runner.hold();
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    runner.release();
    const columns = [current()];
    find.step(1);
    columns.push(current());
    find.step(1);
    expect([...columns, current()]).toEqual([2, 6, 2]);
  });

  it("keeps the first hit when a resize follows a reply for a rewritten row (#910)", async () => {
    const { term, find, runner, write, live } = setup();
    const current = () => live().find((d) => d.backgroundColor === COLOURS.active)?.x;
    await write("xxhit hit");
    find.open("hit");
    await vi.waitFor(() => expect(current()).toBe(2));
    runner.hold();
    await write("!");
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    // The cursor leaves the row, so the resize cannot keep its cells.
    await write("\r漢\r\n!");
    expect(term.buffer.active.getLine(0)?.translateToString(true)).toBe("漢hit hit!");
    const searches = runner.searches();
    runner.release();
    term.resize(20, 10);
    await vi.waitFor(() => expect(runner.searches()).toBeGreaterThan(searches));
    // The resize settles and its refresh replies.
    await pause(150);
    const columns = [current()];
    find.step(1);
    columns.push(current());
    find.step(1);
    expect([...columns, current()]).toEqual([2, 6, 2]);
  });

  it("keeps a match inside a combined cell through output (#910)", async () => {
    const { find, write } = setup();
    // NFC keeps the acute apart from q: two units, one cell.
    await write("q́z");
    find.open("");
    find.setQuery({ term: ".", regex: true });
    await vi.waitFor(() => expect(find.state.count).toBe(3));
    find.step(1);
    expect(find.state.spoken).toBe("2 of 3");
    await write("\r\n!");
    await vi.waitFor(() => expect(find.state.count).toBe(4));
    expect(find.state.index).toBe(1);
    find.step(1);
    expect(find.state.spoken).toBe("3 of 4");
  });

  it("tracks a surviving wrapped prefix through a trim and reflow before refresh (#910)", async () => {
    const { term, find, runner, write, live } = setup();
    const current = () => live().find((d) => d.backgroundColor === COLOURS.active)?.x;
    await write("x".repeat(80) + "hit hit");
    find.open("hit");
    await vi.waitFor(() => expect(current()).toBe(0));
    runner.hold();
    await write("!" + "\r\n".repeat(1008));
    term.scrollToTop();
    term.resize(50, 10);
    expect(term.buffer.active.getLine(0)?.translateToString(true)).toBe(
      "x".repeat(40) + "hit hit!",
    );
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    runner.release();
    expect([current(), find.state.index]).toEqual([40, 0]);
    find.step(1);
    expect([current(), find.state.spoken]).toEqual([44, "2 of 2"]);
    find.step(1);
    expect([current(), find.state.spoken]).toEqual([40, "1 of 2"]);
  });

  it("keeps the hit when an append wraps past the old line end before a resize trims it (#910)", async () => {
    const { term, find, runner, write, live } = setup();
    const active = () => live().find((d) => d.backgroundColor === COLOURS.active);
    await write("x".repeat(80) + "hit hit");
    find.open("hit");
    await vi.waitFor(() => expect(active()).toMatchObject({ x: 0, marker: { line: 2 } }));
    runner.hold();
    await write("!".repeat(35) + "\r\n".repeat(1006));
    expect(term.buffer.active.getLine(3)?.translateToString(true)).toBe("!!");
    term.scrollToTop();
    term.resize(20, 10);
    expect(term.buffer.active.getLine(1)?.translateToString(true)).toBe("hit hit" + "!".repeat(13));
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    runner.release();
    expect(active()).toMatchObject({ x: 0, marker: { line: 1 } });
    expect(find.state.index).toBe(0);
    find.step(1);
    expect([active()?.x, find.state.spoken]).toEqual([4, "2 of 2"]);
    find.step(1);
    expect([active()?.x, find.state.spoken]).toEqual([0, "1 of 2"]);
  });

  it("takes a step before the trim refresh is posted (#910)", async () => {
    const { term, find, runner, write, live } = setup({ cols: 10, rows: 3, scrollback: 3 });
    const current = () => live().find((d) => d.backgroundColor === COLOURS.active)?.x;
    await write("x".repeat(10) + "hit hit");
    find.open("hit");
    await vi.waitFor(() => expect(current()).toBe(0));
    runner.hold();
    await write("!" + "\r\n".repeat(5));
    term.scrollToTop();
    expect(runner.searches()).toBe(1);
    find.step(1);
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    runner.release();
    expect([current(), find.state.index, find.state.spoken]).toEqual([4, 1, "2 of 2"]);
    find.step(1);
    expect([current(), find.state.index, find.state.spoken]).toEqual([0, 0, "1 of 2"]);
  });

  it("accepts a usable reply while unrelated rows keep trimming (#910)", async () => {
    const { term, find, write, live, runner } = setup({ rows: 3, scrollback: 6 });
    await write("other\r\n".repeat(6) + "hit hit");
    runner.hold();
    find.open("hit");
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    await write("\r\n".repeat(3));
    expect(term.buffer.active.getLine(5)?.translateToString(true)).toBe("hit hit");
    find.step(1);
    runner.release();
    // The next reply may also arrive during a trim. This one must already serve the step.
    expect(find.state.spoken).toBe("2 of 2");
    expect(live().find((d) => d.backgroundColor === COLOURS.active)?.x).toBe(4);
  });

  it.each([
    { when: "initial", prefix: "hit hit\r\n", filler: 5, searches: 1 },
    { when: "settled", prefix: "hit hit\r\n", filler: 5, searches: 1 },
    { when: "initial", prefix: "x".repeat(39) + "hit\r\n", filler: 4, searches: 2 },
  ])("excludes trimmed hits on the next step (%j)", async ({ when, prefix, filler, searches }) => {
    const { find, write, live, runner } = setup({ rows: 3, scrollback: 6 });
    await write(prefix + "other\r\n".repeat(filler) + "hit hit");
    runner.hold();
    find.open("hit");
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    if (when === "settled") runner.release();
    await write("\r\n".repeat(3));
    find.step(1);
    if (when === "initial") runner.release();
    const check = (x: number, label: string) => {
      expect(live().find((d) => d.backgroundColor === COLOURS.active)).toMatchObject({
        x,
        marker: { line: 5 },
      });
      expect(find.state.count).toBe(2);
      expect(find.state.spoken).toBe(label);
    };
    // Only a split line needs the worker to search the surviving fragment.
    expect(runner.searches()).toBe(searches);
    await vi.waitFor(() => check(4, "2 of 2"));
    find.step(1);
    check(0, "1 of 2");
    find.step(-1);
    check(4, "2 of 2");
  });

  it.each([true, false])(
    "paces a second cut through the recount's first line (step: %s, #910)",
    async (step) => {
      const { find, write, runner, live } = setup({ rows: 3, scrollback: 6 });
      await write("x".repeat(80) + "it\r\n" + "other\r\n".repeat(3) + "hit hit");
      runner.hold();
      find.open("");
      find.setQuery({ term: "^it|hit", regex: true });
      await vi.waitFor(() => expect(runner.waiting()).toBe(1));
      await write("\r\n".repeat(3));
      if (step) find.step(-1);
      runner.release();
      runner.hold();
      await vi.waitFor(() => expect(runner.waiting()).toBe(1));
      await write("\r\n");
      const before = runner.searches();
      runner.release();
      expect(runner.searches()).toBe(before);
      expect(find.state.spoken).toBe("");
      await vi.waitFor(() => expect(find.state.spoken).toBe(step ? "1 of 3" : "2 of 3"));
      expect(live().find((d) => d.backgroundColor === COLOURS.active)).toMatchObject({
        x: 0,
        width: step ? 2 : 3,
        marker: { line: step ? 0 : 4 },
      });
      find.step(1);
      expect(find.state.spoken).toBe(step ? "2 of 3" : "3 of 3");
      find.step(1);
      expect(find.state.spoken).toBe(step ? "3 of 3" : "1 of 3");
    },
  );

  it.each(["", "x", "a"])(
    "recounts a trim above the held page once (next row removed: %j)",
    async (second) => {
      const { find, write, live, runner } = setup();
      await write(
        "a\r\n" +
          (second || "x") +
          "\r\n" +
          ("a".repeat(40) + "\r\n").repeat(300) +
          "x\r\n".repeat(698) +
          "a a",
      );
      runner.hold();
      find.open("a");
      await vi.waitFor(() => expect(runner.waiting()).toBe(1));
      await write("\r\n".repeat(10));
      if (!second) find.step(1);
      runner.release();
      expect(find.state.spoken).toBe("");
      runner.hold();
      await vi.waitFor(() => expect(runner.waiting()).toBe(1));
      if (second) await write("\r\n");
      runner.release();
      // The recount can distinguish a lost match from a lost filler row.
      expect(find.state.spoken).toBe("12001 of 12002");
      if (second) find.step(1);
      await vi.waitFor(() => expect(find.state.spoken).toBe("12002 of 12002"));
      expect(live().find((d) => d.backgroundColor === COLOURS.active)).toMatchObject({
        x: 2,
        marker: { line: second ? 998 : 999 },
      });
      expect(find.state.count).toBe(12_002);
      find.step(-1);
      expect(find.state.spoken).toBe("12001 of 12002");
    },
  );

  it("drops a superseded query's steps when its retried view returns (#910)", async () => {
    const { term, find, write, live, runner } = setup({ cols: 20, rows: 3, scrollback: 3 });
    await write("x".repeat(20) + "old old new new new");
    runner.hold();
    find.open("old");
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    await write("\r\n".repeat(5));
    term.scrollToTop();
    find.step(1);
    runner.release();
    runner.hold();
    await vi.waitFor(() => expect(runner.waiting()).toBe(1));
    expect(find.state.spoken).toBe("");
    find.setQuery({ term: "new" });
    find.step(-1);
    runner.release();
    await vi.waitFor(() => expect(find.state.spoken).toBe("3 of 3"));
    expect(live().find((d) => d.backgroundColor === COLOURS.active)?.x).toBe(16);
    find.step(1);
    expect(find.state.spoken).toBe("1 of 3");
    expect(live().find((d) => d.backgroundColor === COLOURS.active)?.x).toBe(8);
  });

  it("keeps the current match when the scrollback trims the first row of its line", async () => {
    const { term, find, write } = setup({ cols: 10, rows: 3, scrollback: 3 });
    // One line on three rows, a match on each.
    await write("hit1xxxxxxhit2xxxxxxhit3xxxxxx\r\n");
    find.open("hit");
    // From the view's top, row 1: hit2; then hit3.
    await vi.waitFor(() => expect(find.state.index).toBe(1));
    find.step(1);
    expect(find.state.index).toBe(2);
    await write("\r\n\r\n\r\n");
    await vi.waitFor(() => expect(find.state.count).toBe(2));
    expect(find.state.index).toBe(1);
    expect(term.buffer.active.getLine(1)?.translateToString(true)).toBe("hit3xxxxxx");
  });

  it("says find is unavailable when its worker fails, and tries again when the query changes", async () => {
    const runner = inThread({ broken: true });
    const { find, write } = setup({ runner });
    await write("hit\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(find.state.unavailable).toBe(true));
    expect(find.state.slow).toBe(false);
    expect(find.state.spoken).toBe(UNAVAILABLE);
    expect(runner.terminated()).toBe(1);
    const searches = runner.searches();
    await write("hit again\r\n");
    await pause(250);
    expect(runner.searches()).toBe(searches);
    runner.behaviour.broken = false;
    find.setQuery({ matchCase: true });
    await vi.waitFor(() => expect(find.state.count).toBe(2));
    expect(find.state.unavailable).toBe(false);
  });

  it("says find is unavailable, not too slow, when its worker never begins", async () => {
    const runner = inThread({ neverStarts: true });
    const { find, write } = setup({ runner, deadlineMs: 50 });
    await write("hit\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(find.state.unavailable).toBe(true));
    expect(find.state.slow).toBe(false);
  });

  it("drops a step that waited for a search stopped past its deadline", async () => {
    const runner = inThread({ silent: true });
    const { find, write } = setup({ runner, deadlineMs: 50 });
    await write("hit a\r\nhit b\r\n");
    find.open("x");
    await vi.waitFor(() => expect(find.state.slow).toBe(true));
    // Enter before the pause: the step waits for this search, which is stopped.
    find.setQuery({ term: "hit" });
    find.step(1);
    await vi.waitFor(() => expect(runner.terminated()).toBe(2));
    runner.behaviour.silent = false;
    // Find again, as with a selection: the first match from the view's top, no step.
    find.open("hit");
    await vi.waitFor(() => expect(find.state.count).toBe(2));
    expect(find.state.index).toBe(0);
  });

  it("lets its worker and its copy of the lines go when the bar closes", async () => {
    const { find, runner, write } = setup();
    await write("hit\r\n");
    find.open("hit");
    await vi.waitFor(() => expect(find.state.count).toBe(1));
    expect(runner.terminated()).toBe(0);
    find.close();
    expect(runner.terminated()).toBe(1);
    const syncs = runner.syncs().length;
    find.open();
    await vi.waitFor(() => expect(find.state.count).toBe(1));
    expect(runner.made()).toBe(2);
    expect(runner.syncs()[syncs]?.reset).toBe(true);
  });

  it("highlights every match on screen, however many", async () => {
    const { term, find, write, live } = setup({ cols: 40, rows: 10 });
    // Twenty matches a row, apart; then rows of matches side by side.
    await write(Array.from({ length: 5 }, () => "a ".repeat(20).trimEnd()).join("\r\n"));
    await write(`\r\n${Array.from({ length: 5 }, () => "a".repeat(40)).join("\r\n")}`);
    find.open("a");
    await vi.waitFor(() => expect(find.state.count).toBe(300));
    await vi.waitFor(() => expect(live().length).toBeGreaterThan(0));
    const buffer = term.buffer.active;
    const lit = new Set<string>();
    for (const drawn of live()) {
      for (let x = drawn.x ?? 0; x < (drawn.x ?? 0) + (drawn.width ?? 1); x += 1) {
        lit.add(`${drawn.marker.line}:${x}`);
      }
    }
    const want = new Set<string>();
    for (let row = buffer.viewportY; row < buffer.viewportY + term.rows; row += 1) {
      const text = buffer.getLine(row)?.translateToString(true) ?? "";
      for (let x = 0; x < text.length; x += 1) if (text[x] === "a") want.add(`${row}:${x}`);
    }
    expect(want.size).toBe(300);
    expect([...want].filter((cell) => !lit.has(cell))).toEqual([]);
    // Side by side, one decoration a row, but for the current match's own.
    expect(live().length).toBeLessThanOrEqual(5 * 20 + 5 + 2);
  });
});

/** The cells on screen that hold `a`, and those not lit. */
const unlit = (term: Terminal, live: () => Drawn[]) => {
  const lit = new Set<string>();
  for (const drawn of live()) {
    for (let x = drawn.x ?? 0; x < (drawn.x ?? 0) + (drawn.width ?? 1); x += 1) {
      lit.add(`${drawn.marker.line}:${x}`);
    }
  }
  const buffer = term.buffer.active;
  const want: string[] = [];
  for (let row = buffer.viewportY; row < buffer.viewportY + term.rows; row += 1) {
    const text = buffer.getLine(row)?.translateToString(true) ?? "";
    for (let x = 0; x < text.length; x += 1) if (text[x] === "a") want.push(`${row}:${x}`);
  }
  return { want: want.length, unlit: want.filter((cell) => !lit.has(cell)) };
};

describe("a terminal's find past the matches it holds", () => {
  it.each(
    [52, 102].flatMap((rows) =>
      [11_999, 12_003].flatMap((length) =>
        [true, false].map((newlineFirst) => ({ rows, length, newlineFirst })),
      ),
    ),
  )(
    "keeps the unchanged part of a wrapped line lit ($rows rows, $length cells, newline first $newlineFirst)",
    async ({ rows, length, newlineFirst }) => {
      const { term, find, write, live, runner } = setup({ cols: 100, rows, scrollback: 200 });
      const check = () => {
        const { want, unlit: missed } = unlit(term, live);
        expect(want).toBe((rows - 2) * 100 + (length % 100));
        expect(missed).toHaveLength(0);
        expect(live().reduce((sum, d) => sum + (d.width ?? 1), 0)).toBe(want);
      };
      vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "performance"] });
      try {
        const initial = write("a".repeat(length));
        await vi.runAllTimersAsync();
        await initial;
        find.open("a");
        await vi.runAllTimersAsync();
        expect(find.state.count).toBe(length);
        const first = find.state.index;
        runner.hold();
        // Let the scroll paint at 16 ms, before the 100 ms output refresh.
        const written = write(newlineFirst ? "\r\nb" : "b\r\n");
        await vi.advanceTimersByTimeAsync(35);
        await written;
        expect(runner.searches()).toBe(1);
        check();
        await vi.advanceTimersByTimeAsync(100);
        expect(runner.waiting()).toBe(1);
        // A paint after the search starts must not queue a third search
        // for a viewport already covered by the pending reply.
        find.redraw();
        check();
        await vi.advanceTimersByTimeAsync(100);
        runner.release();
        check();
        expect(runner.searches()).toBe(2);
        find.step(1);
        expect(find.state.index).toBe(first + 1);
      } finally {
        vi.useRealTimers();
      }
    },
  );

  it.each([
    { term: "a", regex: false, change: "\rbbbbb" },
    { term: "a$", regex: true, change: "b" },
    { term: "a", regex: false, change: "\rbbbbbb" },
  ])(
    "does not reuse stale highlights after a rewrite or extension (%j)",
    async ({ term, regex, change }) => {
      const { find, write, live } = setup();
      await write("aaaaa");
      find.open("a");
      find.setQuery({ term, regex });
      await vi.waitFor(() => expect(find.state.count).toBe(regex ? 1 : 5));
      await write(change + "\r\n");
      find.redraw();
      expect(live()).toHaveLength(0);
      await vi.waitFor(() => expect(find.state.count).toBe(0));
    },
  );

  it("discards an end anchor when an append wraps to the next row", async () => {
    const { find, write, live } = setup({ cols: 5 });
    await write("aaaaa");
    find.open();
    find.setQuery({ term: "a$", regex: true });
    await vi.waitFor(() => expect(live()).toHaveLength(1));
    await write("b\r\n");
    find.redraw();
    expect(live()).toHaveLength(0);
    await vi.waitFor(() => expect(find.state.count).toBe(0));
  });

  it.each([51, 52, 102])(
    "keeps overlapping hits lit while output scrolls a dense %i-row view",
    async (rows) => {
      const { term, find, write, live, runner } = setup({ cols: 100, rows, scrollback: 200 });
      await write(("a".repeat(100) + "\r\n").repeat(120));
      find.open("a");
      await vi.waitFor(() => expect(find.state.count).toBe(12_000));
      runner.hold();
      await write("b\r\n");
      await vi.waitFor(() => expect(runner.waiting()).toBe(1));
      const check = () => {
        const { want, unlit: missed } = unlit(term, live);
        expect(want).toBe((rows - 2) * 100);
        expect(missed).toHaveLength(0);
      };
      check();
      runner.release();
      check();
      vi.useFakeTimers();
      try {
        find.redraw();
        vi.advanceTimersByTime(5000);
        expect(runner.searches()).toBe(2);
        check();
      } finally {
        vi.useRealTimers();
      }
    },
  );

  it.each([51, 52, 102])(
    "lights all %i rows at the bottom, including hits beyond the page",
    async (rows) => {
      const { term, find, write, live, runner } = setup({ cols: 100, rows, scrollback: 200 });
      await write(("a".repeat(100) + "\r\n").repeat(120));
      find.open("a");
      const first = (121 - rows) * 100;
      await vi.waitFor(() => expect(find.state.index).toBe(first));
      const check = () => expect(unlit(term, live)).toEqual({ want: (rows - 1) * 100, unlit: [] });
      check();
      find.step(1);
      expect(find.state.index).toBe(first + 1);
      check();
      expect(runner.searches()).toBe(1);
      term.scrollToTop();
      await vi.waitFor(() => expect(unlit(term, live).unlit).toHaveLength(0));
      term.scrollToBottom();
      await vi.waitFor(check);
      expect(find.state.index).toBe(first + 1);
      expect(runner.searches()).toBeLessThanOrEqual(3);
    },
  );

  it("highlights every match in view and reaches each with a step, round both ends", async () => {
    const { term, find, write, live } = setup({ cols: 100, rows: 4, scrollback: 200 });
    // 120 rows of 100 matches each: 12 000, more than are held.
    await write(`${"a".repeat(100)}\r\n`.repeat(120));
    find.open("a");
    // The view is at the bottom, rows 117 to 120: its first match is current.
    await vi.waitFor(() => expect(find.state.spoken).toBe("11701 of 12000"));
    await vi.waitFor(() => expect(live().length).toBeGreaterThan(0));
    expect(unlit(term, live)).toEqual({ want: 300, unlit: [] });
    for (let step = 0; step < 299; step += 1) find.step(1);
    expect(find.state.index).toBe(11_999);
    // Past the last: the first, which is not held.
    find.step(1);
    await vi.waitFor(() => expect(find.state.spoken).toBe("1 of 12000"));
    expect(term.buffer.active.viewportY).toBe(0);
    expect(unlit(term, live)).toEqual({ want: 400, unlit: [] });
    find.step(-1);
    await vi.waitFor(() => expect(find.state.spoken).toBe("12000 of 12000"));
    // Read back past what is held now: the view finds again around itself.
    find.step(1);
    await vi.waitFor(() => expect(find.state.index).toBe(0));
    term.scrollToLine(110);
    await vi.waitFor(() => expect(unlit(term, live)).toEqual({ want: 400, unlit: [] }));
    expect(find.state.index).toBe(0);
  });

  it.each([1, -1] as const)(
    "keeps the page step %i and the next key when a wrapped prefix trims mid-search (#910)",
    async (direction) => {
      const { term, find, write, live, runner } = setup({ cols: 100, rows: 4, scrollback: 120 });
      await write("x".repeat(100) + "a".repeat(12_000) + "\r\n");
      if (direction < 0) term.scrollToTop();
      find.open("a");
      await vi.waitFor(() => expect(find.state.count).toBe(12_000));
      if (direction > 0) {
        for (let i = find.state.index; i < 11_999; i += 1) find.step(1);
      }
      const before = find.state.spoken;
      runner.hold();
      find.step(direction);
      await vi.waitFor(() => expect(runner.waiting()).toBe(1));
      await write("\r\n".repeat(3));
      expect(term.buffer.active.getLine(0)?.translateToString(true)).toBe("a".repeat(100));
      find.step(direction);
      runner.release();
      runner.hold();
      await vi.waitFor(() => expect(runner.waiting()).toBe(1));
      expect(find.state.spoken).toBe(before);
      runner.release();
      const check = (index: number) => {
        expect(find.state.index).toBe(index);
        expect(find.state.spoken).toBe(index + 1 + " of 12000");
        expect(live().find((d) => d.backgroundColor === COLOURS.active)).toMatchObject({
          x: index % 100,
          marker: { line: Math.floor(index / 100) },
        });
      };
      check(direction > 0 ? 1 : 11_998);
      find.step(direction > 0 ? -1 : 1);
      check(direction > 0 ? 0 : 11_999);
    },
  );

  it("takes every step pressed while the worker finds the matches past those held", async () => {
    const runner = inThread();
    const { find, write } = setup({ cols: 100, rows: 4, scrollback: 200, runner });
    await write(`${"a".repeat(100)}\r\n`.repeat(120));
    find.open("a");
    await vi.waitFor(() => expect(find.state.index).toBe(11_700));
    for (let step = 0; step < 299; step += 1) find.step(1);
    runner.hold();
    // Past the last, round to the first, which is not held; two more while it is found.
    find.step(1);
    find.step(1);
    find.step(1);
    runner.release();
    await vi.waitFor(() => expect(find.state.spoken).toBe("3 of 12000"));
  });
});

const run = (row: number, x: number, width: number, colour = "m") => ({
  run: { row, x, width },
  colour,
});

describe("runs merged for drawing", () => {
  it("joins runs that touch on a row in one colour, and only those", () => {
    expect(
      mergeRuns([run(0, 2, 1), run(0, 0, 2), run(0, 4, 1), run(1, 3, 1), run(0, 5, 2, "c")]),
    ).toEqual([run(0, 0, 3), run(0, 4, 1), run(0, 5, 2, "c"), run(1, 3, 1)]);
  });
});
