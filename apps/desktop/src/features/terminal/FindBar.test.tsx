// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { userEvent } from "vitest/browser";

import type {
  GridSize,
  SessionClient,
  SessionEvents,
  SessionSpec,
  TerminalSession,
} from "@/ipc/index.ts";
// The app's styles, so the pane has the size it has in the app.
import "@/app/styles.css";

import { TerminalController } from "./controller.ts";
import type { FromFinder } from "./find-worker-core.ts";
import type { RendererPreference } from "./renderer.ts";
import { TerminalView } from "./TerminalView.tsx";
import { FIRST_REPLY, FIRST_REPLY_MS } from "./test-support.ts";

/** One session the test answers for the shell. */
class FakeSessions implements SessionClient {
  events: SessionEvents | undefined;
  session = {
    id: "1",
    write: vi.fn<TerminalSession["write"]>(async () => {}),
    writeBytes: vi.fn<TerminalSession["writeBytes"]>(async () => {}),
    resize: vi.fn<TerminalSession["resize"]>(async () => {}),
    acknowledge: vi.fn<TerminalSession["acknowledge"]>(async () => {}),
    close: vi.fn<TerminalSession["close"]>(async () => {}),
  } satisfies TerminalSession;

  open(_spec: SessionSpec, _size: GridSize, events: SessionEvents): Promise<TerminalSession> {
    this.events = events;
    return Promise.resolve(this.session);
  }
}

const SSH: SessionSpec = {
  kind: "host",
  hostId: "db.example",
  label: "db.example",
  target: {
    destination: { user: "ops", host: "db.example", port: 22 },
    route: { kind: "direct" },
  },
};
const PROMPT = "\u001b]133;A\u0007$ \u001b]133;B\u0007";
const recording = {
  id: "r1",
  title: "db.example",
  host: null,
  project: null,
  session: null,
  startedMs: null,
  durationMs: null,
  bytes: null,
  truncated: false,
  complete: false,
};

/** A finished command: its line, its output, its end. */
function command(line: string, output: string): string {
  return `${PROMPT}${line}\r\n\u001b]133;C\u0007${output}\u001b]133;D;0\u0007`;
}

const controllers: TerminalController[] = [];
afterEach(() => {
  vi.unstubAllGlobals();
  for (const controller of controllers.splice(0)) controller.dispose();
});

async function pane(
  size = "h-[400px] w-[700px]",
  split = false,
  spec: SessionSpec = SSH,
  renderer: RendererPreference = "auto",
) {
  const sessions = new FakeSessions();
  const copied: string[] = [];
  const controller = new TerminalController(sessions, {
    spec,
    renderer,
    writeBlockText: async (text) => {
      copied.push(text);
    },
  });
  controllers.push(controller);
  const terminal = <TerminalView controller={controller} className={size} />;
  const screen = await render(
    split ? (
      <section data-pane-id="p1" className="relative">
        <span
          data-testid="broadcast-badge"
          data-block-obstacle
          hidden
          className="absolute top-2 right-3 z-10 px-2 py-0.5 text-[11px] font-semibold"
        >
          Broadcast
        </span>
        <div data-pane-controls className="absolute right-0 top-0">
          <button type="button">Close</button>
        </div>
        {terminal}
      </section>
    ) : (
      terminal
    ),
  );
  await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
  const show = async (text: string) => {
    sessions.events?.onOutput(new TextEncoder().encode(text));
    await new Promise<void>((done) => controller.terminal.write("", done));
  };
  const bar = () => screen.container.querySelector<HTMLElement>(".tm-find");
  const field = () => bar()?.querySelector<HTMLInputElement>('input[aria-label="Find"]') ?? null;
  const count = () => bar()?.querySelector(".tm-find-count")?.textContent ?? "";
  const button = (name: string) =>
    bar()?.querySelector<HTMLButtonElement>(`button[aria-label="${name}"]`) ?? null;
  return { controller, screen, show, bar, field, count, button, sessions, copied };
}

/** Waits for the pane's grid to keep its size: a reflow after would move what a test wrote. */
async function settled(controller: TerminalController): Promise<void> {
  await document.fonts.ready;
  await vi.waitFor(async () => {
    const size = `${controller.terminal.cols}x${controller.terminal.rows}`;
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(`${controller.terminal.cols}x${controller.terminal.rows}`).toBe(size);
  });
}

/** The buffer row the terminal's selection starts on, or none. */
function selectedRow(controller: TerminalController): number | undefined {
  return controller.terminal.getSelectionPosition()?.start.y;
}

/**
 * A search that ran into the 1.5 s deadline (`DEADLINE_MS`), and then the next one, on the new
 * worker that replaces the stopped one.
 */
const AFTER_DEADLINE = { timeout: 1500 + FIRST_REPLY_MS };

/**
 * Register before Find so a real worker reply can be delivered after the next user action.
 * A search's `started` is held with its answer: the 1.5 s search deadline runs from it, and in
 * a busy browser a user action can take longer than that, which stops the search as too slow.
 * A trigger whose search needs a new worker passes `FIRST_REPLY_MS`.
 */
function delayResult(timeout = 1000) {
  let holding = false;
  let release: (() => void) | undefined;
  class DelayedWorker extends Worker {
    constructor(url: string | URL, options?: WorkerOptions) {
      super(url, options);
      const held: FromFinder[] = [];
      this.addEventListener("message", (event: MessageEvent<FromFinder>) => {
        // A release can itself trigger the next search. Only hold real replies.
        if (!event.isTrusted || !holding) return;
        event.stopImmediatePropagation();
        held.push(event.data);
        if (event.data.type !== "found") return;
        holding = false;
        const replies = held.splice(0);
        release = () => {
          for (const data of replies) this.dispatchEvent(new MessageEvent("message", { data }));
        };
      });
    }
  }
  vi.stubGlobal("Worker", DelayedWorker);
  return async (trigger: () => void | Promise<void>, wait = timeout) => {
    release = undefined;
    holding = true;
    await trigger();
    await vi.waitFor(() => expect(release).toBeDefined(), { timeout: wait });
    return release!;
  };
}

/** Check the active decoration against the cell xterm actually rendered. */
function trackActiveCell(terminal: TerminalController["terminal"]) {
  const drawn = vi.spyOn(terminal, "registerDecoration");
  const active = getComputedStyle(terminal.element!)
    .getPropertyValue("--terminal-find-active")
    .trim();
  const current = () =>
    drawn.mock.calls.find(([d]) => !d.marker.isDisposed && d.backgroundColor === active)?.[0];
  const checkCell = (x: number, row: number, width = 3) => {
    const hit = current();
    expect(hit).toMatchObject({ x, width, marker: { line: row } });
    const index = drawn.mock.calls.findIndex(([d]) => d === hit);
    const cell = drawn.mock.results[index]?.value?.element?.getBoundingClientRect();
    if (!cell) throw new Error("The active cell has not rendered");
    const grid = terminal.element!.querySelector(".xterm-screen")!.getBoundingClientRect();
    const top = terminal.buffer.active.viewportY;
    expect(cell.top).toBeCloseTo(grid.top + ((row - top) * grid.height) / terminal.rows, 0);
    expect(Math.round(((cell.left - grid.left) * terminal.cols) / grid.width)).toBe(x);
  };
  return { current, checkCell, drawn };
}

/** Read each painted hit together with the two counts the bar presents. */
function trackHits({ controller, count, bar }: Awaited<ReturnType<typeof pane>>) {
  const { current, checkCell, drawn } = trackActiveCell(controller.terminal);
  const read = (row: number, wait?: typeof FIRST_REPLY) =>
    vi.waitFor(() => {
      const x = current()?.x;
      if (x === undefined) throw new Error("Waiting for the active decoration");
      checkCell(x, row);
      return [x, count(), bar()?.querySelector("output")?.textContent];
    }, wait);
  const stepTwice = async (row: number, wait?: typeof FIRST_REPLY) => {
    const results = [await read(row, wait)];
    await userEvent.keyboard("{F3}");
    results.push(await read(row));
    await userEvent.keyboard("{Enter}");
    results.push(await read(row));
    return results;
  };
  return { current, drawn, read, stepTwice };
}

/** Rendered column, visible count and announcement for either hit in "hit hit". */
function expectedHit(at: number, prefix = 0) {
  const label = at === 0 ? "1 of 2" : "2 of 2";
  return [prefix + at, label, label];
}

/** A marked command with a wrapping prompt and output that shares the next prompt's row. */
async function promptBlock(prefix: string, rows: number, scrollback: number, typed = "echo hit") {
  const { controller, show, copied } = await pane();
  await settled(controller);
  const { terminal, find } = controller;
  terminal.options.scrollback = scrollback;
  terminal.resize(40, rows);
  const prompt = PROMPT.replace("$ ", prefix + "$ ");
  const output = "x".repeat(22) + "needle";
  await show(
    prompt + typed + "\r\n\u001b]133;C\u0007" + output + "\u001b]133;D;0\u0007" + PROMPT + "\r\n",
  );
  const id = controller.copyTarget!.id;
  find.open("");
  find.setScoped(true);
  const check = async () => {
    await controller.copyBlock(id, "command");
    await controller.copyBlock(id, "output");
    expect(copied.splice(0)).toEqual([typed, output]);
    expect(find.state.scoped).toBe(true);
    find.setQuery({ term: "pp", regex: true });
    await vi.waitFor(() => expect(find.state.spoken).toBe("No results"), FIRST_REPLY);
    find.setQuery({ term: "^" + typed + "$" });
    await vi.waitFor(() => expect(find.state.spoken).toBe("1 of 1"));
    find.setQuery({ term: "(?<=\\$ )" + typed });
    await vi.waitFor(() => expect(find.state.spoken).toBe("No results"));
    find.setQuery({ term: "needle" });
    await vi.waitFor(() => expect(find.state.spoken).toBe("1 of 1"));
    expect(find.state.scoped).toBe(true);
  };
  const expired = async () => {
    await vi.waitFor(() => expect(find.state.scoped).toBe(false));
    expect(controller.copyTarget).toBeUndefined();
    expect(await controller.copyBlock(id, "command")).toBe("blank");
    expect(await controller.copyBlock(id, "output")).toBe("blank");
    expect(copied).toEqual([]);
  };
  return { terminal, find, show, check, expired };
}

describe("Find with real worker replies and xterm cells (#910)", () => {
  it("finds a literal and a regex across the old 1 Mi unit cut in one wrapped line", async () => {
    const { controller, show, count, field } = await pane();
    await settled(controller);
    const { terminal, find } = controller;
    terminal.resize(128, 12);
    await new Promise<void>((done) => terminal.write("x".repeat(1_048_573) + "needle", done));
    const buffer = terminal.buffer.active;
    expect(buffer.getLine(8191)?.translateToString(true).slice(-3)).toBe("nee");
    expect(buffer.getLine(8192)?.isWrapped).toBe(true);
    expect(buffer.getLine(8192)?.translateToString(true)).toBe("dle");
    find.open("needle");
    await vi.waitFor(() => expect(count()).toBe("1 of 1"), FIRST_REPLY);
    expect(find.held).toBe(2);
    find.setQuery({ term: "^dle", regex: true });
    await vi.waitFor(() => expect(count()).toBe("No results"));
    find.setQuery({ term: "(?<=x)nee(?:dle)$" });
    await vi.waitFor(() => expect(count()).toBe("1 of 1"));
    expect(field()?.value).toBe("(?<=x)nee(?:dle)$");
    expect(find.held).toBe(2);
    await show("\r\nneedle");
    find.setQuery({ term: "nee(?=dle)dle" });
    await vi.waitFor(() => expect(count()).toBe("1 of 2"));
    await userEvent.keyboard("{F3}");
    expect(count()).toBe("2 of 2");
  });

  it.each([1, 2])(
    "queues navigation during resize through worker reply (steps: %i)",
    async (steps) => {
      const holdResult = delayResult();
      const { controller, show, field, count } = await pane();
      await settled(controller);
      const { terminal, find } = controller;
      terminal.resize(40, 10);
      await show("hit " + "x".repeat(26) + "\r\nhit two\r\nhit three\r\n");
      find.open("hit");
      await vi.waitFor(() => expect(count()).toBe("1 of 3"), FIRST_REPLY);
      await userEvent.keyboard("{Enter}");
      expect(count()).toBe("2 of 3");
      const release = await holdResult(() => {
        terminal.resize(20, 10);
        expect(terminal.buffer.active.getLine(2)?.translateToString(true)).toBe("hit two");
        field()!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
      });
      if (steps === 2) await userEvent.keyboard("{F3}");
      expect(find.state.index).toBe(1);
      release();
      expect(find.state.index).toBe(steps === 1 ? 2 : 0);
      await vi.waitFor(() => expect(count()).toBe(steps === 1 ? "3 of 3" : "1 of 3"));
      await userEvent.keyboard("{Shift>}{F3}{/Shift}");
      expect(count()).toBe(steps === 1 ? "2 of 3" : "3 of 3");
    },
  );

  const drag = {
    start: 4,
    beforeWrite: false,
    finalCols: 40,
    gap: 45,
    queue: false,
    suffix: "!",
    cols: 40,
    rows: 10,
    scrollback: 1000,
  };
  it.each([
    drag,
    { ...drag, start: 0 },
    { ...drag, queue: true },
    { ...drag, suffix: "" },
    { ...drag, cols: 20, rows: 3, scrollback: 3, finalCols: 20 },
    { ...drag, finalCols: 39 },
    { ...drag, gap: 350 },
    { ...drag, beforeWrite: true, finalCols: 20 },
    { ...drag, beforeWrite: true, finalCols: 20, queue: true },
    { ...drag, beforeWrite: true, finalCols: 20, start: 0 },
    { ...drag, beforeWrite: true },
  ])(
    "keeps the same hit when a drag changes its wrapped prefix %j",
    async ({ start, beforeWrite, finalCols, gap, queue, suffix, cols, rows, scrollback }) => {
      const view = await pane();
      const { controller, field } = view;
      await settled(controller);
      const { terminal, find } = controller;
      terminal.options.scrollback = scrollback;
      terminal.resize(cols, rows);
      const write = (text: string) => new Promise<void>((done) => terminal.write(text, done));
      await write("x".repeat(cols) + "hit hit");
      const { current, read, stepTwice } = trackHits(view);
      find.open("hit");
      expect(await read(1, FIRST_REPLY)).toEqual(expectedHit(0));
      if (start === 4) await userEvent.keyboard("{F3}");
      expect(await read(1)).toEqual(expectedHit(start));

      // The cursor line loses its right edge on shrink. In scrollback it
      // rewraps instead, trimming a row that widening cannot bring back.
      const narrow = cols / 2;
      if (beforeWrite) terminal.resize(narrow, rows);
      await write(suffix + "\r\n".repeat(scrollback + rows - 2));
      terminal.scrollToTop();
      if (!beforeWrite) terminal.resize(narrow, rows);
      await new Promise((resolve) => setTimeout(resolve, gap));
      await vi.waitFor(() => expect(current() !== undefined).toBe(gap === 350));
      if (finalCols !== narrow) {
        terminal.resize(finalCols, rows);
        terminal.scrollToTop();
      }
      if (queue) await userEvent.keyboard("{F3}");
      const row = finalCols === narrow ? 1 : 0;
      const prefix = row === 0 ? narrow : 0;
      expect(terminal.buffer.active.getLine(row)?.translateToString(true)).toBe(
        "x".repeat(prefix) + "hit hit" + suffix,
      );
      expect(document.activeElement).toBe(field());
      const first = queue ? 4 - start : start;
      expect(await stepTwice(row)).toEqual([
        expectedHit(first, prefix),
        expectedHit(4 - first, prefix),
        expectedHit(first, prefix),
      ]);
    },
  );

  const trimCase = { suffix: "!", start: 0, keys: "", split: 0, resize: 0, trimOnResize: false };
  const small = { ...trimCase, cols: 10, rows: 3, scrollback: 3 };
  const large = { ...trimCase, cols: 40, rows: 10, scrollback: 1000 };
  const reflow = { ...large, hold: "none", resize: 20, trimOnResize: true };
  it.each([
    { ...large, hold: "none", suffix: "" },
    { ...large, hold: "none" },
    // Change width after the write, before the output refresh can record the new suffix.
    { ...large, hold: "none", resize: 39, suffix: "" },
    { ...large, hold: "none", resize: 39 },
    { ...large, hold: "none", resize: 20, start: 4 },
    { ...large, hold: "none", resize: 39, keys: "{F3}" },
    { ...small, hold: "none", resize: 11, keys: "{F3}" },
    // One fewer line break leaves the origin intact until reflow trims it.
    { ...reflow, suffix: "" },
    reflow,
    { ...reflow, start: 4 },
    { ...reflow, keys: "{F3}" },
    { ...reflow, start: 4, keys: "{F3}" },
    { ...small, hold: "none", cols: 20, resize: 10, trimOnResize: true },
    { ...large, hold: "output" },
    { ...large, hold: "output", start: 4 },
    { ...small, hold: "output", start: 4 },
    { ...small, hold: "output", keys: "{F3}" },
    { ...large, hold: "output", keys: "{F3}" },
    { ...small, hold: "output", keys: "{Enter}" },
    { ...small, hold: "output", start: 4, keys: "{Enter}" },
    { ...small, hold: "initial", keys: "{F3}" },
    { ...small, hold: "case", keys: "{F3}" },
    { ...large, hold: "case", keys: "{F3}" },
    // Split the same write one row either side of the point where the index marker survives.
    { ...small, hold: "output", split: 2, keys: "{F3}" },
    { ...small, hold: "output", split: 3, keys: "{F3}" },
    { ...small, hold: "output", split: 3, start: 4 },
    { ...small, hold: "output", split: 3, keys: "{Shift>}{F3}{/Shift}" },
    { ...large, hold: "output", split: 9, keys: "{F3}" },
    { ...large, hold: "output", split: 10, keys: "{F3}" },
  ])(
    "keeps the active cell through a trim %j",
    async ({ cols, rows, scrollback, suffix, hold, start, keys, split, resize, trimOnResize }) => {
      const holdResult = delayResult(5000);
      const { controller, count, field, bar, button } = await pane();
      await settled(controller);
      const { terminal, find } = controller;
      terminal.options.scrollback = scrollback;
      terminal.resize(cols, rows);
      const write = (text: string) => new Promise<void>((done) => terminal.write(text, done));
      await write("x".repeat(cols) + "hit hit");
      const { current, checkCell } = trackActiveCell(terminal);
      const open = async () => {
        find.open("hit");
        await vi.waitFor(() => expect(count()).toBe("1 of 2"), FIRST_REPLY);
        if (start === 4) await userEvent.keyboard("{F3}");
        expect(current()).toMatchObject({ x: start, width: 3, marker: { line: 1 } });
      };
      let older: (() => void) | undefined;
      if (hold === "initial") {
        await write("?");
        older = await holdResult(() => find.open("hit"), FIRST_REPLY_MS);
      } else {
        await open();
        if (hold === "case") {
          const refresh = await holdResult(() => write("?"));
          refresh();
          older = await holdResult(() => userEvent.click(button("Match case")!));
        } else if (hold === "output") {
          older = await holdResult(() => write("?" + (split ? suffix + "\r\n".repeat(split) : "")));
        }
      }
      const row = trimOnResize ? 1 : 0;
      const trim = async () => {
        await write((split ? "" : suffix) + "\r\n".repeat(scrollback + rows - 1 - split - row));
        expect(terminal.buffer.active.getLine(0)?.translateToString(true)).toBe(
          trimOnResize ? "x".repeat(cols) : "hit hit" + (older ? "?" : "") + suffix,
        );
        terminal.scrollToTop();
        if (resize) terminal.resize(resize, rows);
        if (keys) await userEvent.keyboard(keys);
      };
      const before = find.state.spoken;
      if (older) await trim();
      const release = await holdResult(older ?? trim);
      expect(terminal.buffer.active.getLine(row)?.translateToString(true)).toBe(
        "hit hit" + (older ? "?" : "") + suffix,
      );
      terminal.scrollToTop();
      const whileWaiting = find.state.spoken;
      release();
      expect(document.activeElement).toBe(field());
      const check = (x: number) =>
        vi.waitFor(() => {
          const label = x === 0 ? "1 of 2" : "2 of 2";
          checkCell(x, row);
          expect(count()).toBe(label);
          expect(bar()?.querySelector("output")?.textContent).toBe(label);
        });
      const first = keys ? 4 - start : start;
      await check(first);
      await userEvent.keyboard("{F3}");
      await check(4 - first);
      await userEvent.keyboard("{Enter}");
      await check(first);
      expect(whileWaiting).toBe(before);
    },
  );

  it.each([
    { rows: 3, scrollback: 6, first: "other", toggle: false },
    { rows: 3, scrollback: 6, first: "hit", toggle: false },
    { rows: 3, scrollback: 6, first: "hit", toggle: true },
    { rows: 10, scrollback: 1000, first: "hit", toggle: false },
  ])(
    "announces the surviving matches when F3 precedes the reply after trimming %j",
    async ({ rows, scrollback, first, toggle }) => {
      const holdResult = delayResult(5000);
      const { controller, count, bar, button } = await pane();
      await settled(controller);
      const { terminal, find } = controller;
      terminal.options.scrollback = scrollback;
      terminal.resize(40, rows);
      const write = (text: string) => new Promise<void>((done) => terminal.write(text, done));
      await write(first + "\r\n" + "other\r\n".repeat(scrollback - 1) + "hit hit");
      expect(terminal.buffer.active.getLine(scrollback)?.translateToString(true)).toBe("hit hit");
      const { checkCell } = trackActiveCell(terminal);
      if (toggle) find.open("hit");
      await vi.waitFor(() => expect(count()).toBe(toggle ? "2 of 3" : ""), FIRST_REPLY);
      const release = toggle
        ? await holdResult(() => userEvent.click(button("Match case")!))
        : await holdResult(() => find.open("hit"), FIRST_REPLY_MS);
      await write("\r\n".repeat(rows));
      const row = scrollback - 1;
      expect(terminal.buffer.active.getLine(row)?.translateToString(true)).toBe("hit hit");
      await userEvent.keyboard("{F3}");
      release();
      expect(find.state.spoken).toBe("2 of 2");
      const check = (x: number) =>
        vi.waitFor(() => {
          const label = x === 4 ? "2 of 2" : "1 of 2";
          checkCell(x, row);
          expect(count()).toBe(label);
          expect(bar()?.querySelector("output")?.textContent).toBe(label);
        });
      await check(4);
      await userEvent.keyboard("{F3}");
      await check(0);
      await userEvent.keyboard("{Enter}");
      await check(4);
    },
  );

  it.each([
    { term: "hit|it", prefix: "h", rest: "it", word: "hit", held: true },
    { term: "hit|it", prefix: "h", rest: "it", word: "hit", held: false },
    { term: "aa", prefix: "a", rest: "aa", word: "aa", held: true },
    { term: "aa", prefix: "a", rest: "aa", word: "aa", held: false },
    // Nothing used to match on the cut line. Even the first held match survives.
    { term: "^it|hit", prefix: "x", rest: "it", word: "hit", held: true },
    { term: "^it|hit", prefix: "x", rest: "it", word: "hit", held: false },
  ])(
    "steps back to a match exposed by a cut through a wrapped line %j",
    async ({ term, prefix, rest, word, held }) => {
      const holdResult = delayResult(5000);
      const { controller, count, bar } = await pane();
      await settled(controller);
      const { terminal, find } = controller;
      terminal.options.scrollback = 6;
      terminal.resize(40, 3);
      const write = (text: string) => new Promise<void>((done) => terminal.write(text, done));
      await write(
        "x".repeat(39) + prefix + rest + "\r\n" + "other\r\n".repeat(4) + word + " " + word,
      );
      const { checkCell } = trackActiveCell(terminal);
      find.open("");
      const search = () => find.setQuery({ term, regex: term !== "aa" });
      const release = held ? await holdResult(search, FIRST_REPLY_MS) : search();
      const initial = term === "^it|hit" ? "1 of 2" : "2 of 3";
      await vi.waitFor(() => expect(count()).toBe(held ? "No results" : initial), FIRST_REPLY);
      const spoken = new Set<string>();
      const stop = find.subscribe(() => spoken.add(find.state.spoken));
      await write("\r\n".repeat(3));
      expect(terminal.buffer.active.getLine(0)?.translateToString(true)).toBe(rest);
      await userEvent.keyboard("{Shift>}{F3}{/Shift}");
      release?.();
      const check = (rank: number, row: number, x: number, width: number) =>
        vi.waitFor(() => {
          checkCell(x, row, width);
          expect(count()).toBe(rank + " of 3");
          expect(bar()?.querySelector("output")?.textContent).toBe(rank + " of 3");
        });
      await check(1, 0, 0, rest.length);
      stop();
      expect(spoken.has("2 of 2")).toBe(false);
      await userEvent.keyboard("{F3}");
      await check(2, 5, 0, word.length);
      await userEvent.keyboard("{Enter}");
      await check(3, 5, word.length + 1, word.length);
    },
  );

  it.each(["x", "a"])(
    "speaks the settled rank when a second %s trims during recount",
    async (second) => {
      const holdResult = delayResult(5000);
      const { controller, count, bar } = await pane();
      await settled(controller);
      const { terminal, find } = controller;
      terminal.options.scrollback = 1000;
      terminal.resize(40, 10);
      const write = (text: string) => new Promise<void>((done) => terminal.write(text, done));
      await write(
        "a\r\n" +
          second +
          "\r\n" +
          ("a".repeat(40) + "\r\n").repeat(300) +
          "x\r\n".repeat(698) +
          "a a",
      );
      terminal.scrollToTop();
      const { checkCell } = trackActiveCell(terminal);
      find.open("a");
      const initial = second === "a" ? "1 of 12004" : "1 of 12003";
      await vi.waitFor(() => expect(count()).toBe(initial), FIRST_REPLY);
      const reverse = await holdResult(() => userEvent.keyboard("{Shift>}{F3}{/Shift}"));
      await write("\r\n".repeat(10));
      const recount = await holdResult(reverse);
      expect(terminal.buffer.active.getLine(0)?.translateToString(true)).toBe(second);
      expect(find.state.spoken).toBe(initial);
      await write("\r\n");
      recount();
      const check = (rank: number, row: number, x: number) =>
        vi.waitFor(
          () => {
            checkCell(x, row, 1);
            expect(count()).toBe(rank + " of 12002");
            expect(bar()?.querySelector("output")?.textContent).toBe(rank + " of 12002");
          },
          { timeout: 5000 },
        );
      await check(12002, 998, 2);
      await userEvent.keyboard("{F3}");
      await check(1, 0, 0);
      await userEvent.keyboard("{Shift>}{F3}{/Shift}");
      await check(12002, 998, 2);
    },
  );

  it.each([
    { keys: "{Shift>}{F3}{/Shift}", index: 2, alternate: false },
    { keys: "{Enter}{F3}", index: 2, alternate: false },
    { keys: "{Shift>}{Enter}{F3}{/Shift}", index: 1, alternate: false },
    { keys: "{Enter}{F3}", index: 2, alternate: true },
  ])(
    "takes $keys before the trim refresh on three hits (alternate $alternate)",
    async ({ keys, index, alternate }) => {
      const holdResult = delayResult(5000);
      const { controller, count, bar, show } = await pane();
      await settled(controller);
      const { terminal, find } = controller;
      if (alternate) await show("\u001b[?1049h\u001b[H");
      terminal.options.scrollback = 3;
      terminal.resize(40, 3);
      const write = (text: string) => new Promise<void>((done) => terminal.write(text, done));
      await write("x".repeat(40) + "hit hit hit");
      const drawn = vi.spyOn(terminal, "registerDecoration");
      const active = getComputedStyle(terminal.element!)
        .getPropertyValue("--terminal-find-active")
        .trim();
      const check = (i: number, row: number, wait?: typeof FIRST_REPLY) =>
        vi.waitFor(() => {
          const label = i + 1 + " of 3";
          expect(count()).toBe(label);
          expect(bar()?.querySelector("output")?.textContent).toBe(label);
          const hit = drawn.mock.calls.find(
            ([d]) => !d.marker.isDisposed && d.backgroundColor === active,
          )?.[0];
          expect(hit).toMatchObject({ x: i * 4, width: 3, marker: { line: row } });
        }, wait);
      find.open("hit");
      await check(0, 1, FIRST_REPLY);
      const older = await holdResult(() => write("?"));
      expect(terminal.buffer.active.type).toBe(alternate ? "alternate" : "normal");
      await write("!" + "\r\n".repeat(terminal.rows - 1 + (alternate ? 0 : 3)));
      terminal.scrollToTop();
      expect(terminal.buffer.active.getLine(0)?.translateToString(true)).toBe("hit hit hit?!");
      await userEvent.keyboard(keys);
      const release = await holdResult(older);
      release();
      await check(index, 0);
      await userEvent.keyboard("{Shift>}{Enter}{/Shift}");
      await check(index - 1, 0);
    },
  );

  it("keeps the surviving half of a wrapped line searchable after a one-row trim", async () => {
    const { controller, show, count } = await pane();
    await settled(controller);
    const term = controller.terminal;
    term.options.scrollback = 6;
    const buffer = term.buffer.active;
    const tail = Array.from({ length: term.rows + 4 }, (_, i) => "row " + i);
    await show(["x".repeat(term.cols) + "needle", ...tail].join("\r\n"));
    expect(buffer.baseY).toBe(6);
    expect(buffer.getLine(1)?.isWrapped).toBe(true);
    controller.find.open("needle");
    await vi.waitFor(() => expect(count()).toBe("1 of 1"), FIRST_REPLY);
    await show("\r\nlast needle");
    await vi.waitFor(() => expect(count()).toBe("1 of 2"));
    expect(buffer.getLine(0)?.translateToString(true)).toBe("needle");
    controller.closeFind();
    controller.terminal.scrollToTop();
    controller.find.open("needle");
    await vi.waitFor(() => expect(count()).toBe("1 of 2"), FIRST_REPLY);
    // The bar can still show the count from before the close until React renders again;
    // the decoration is what shows the new worker's reply came.
    await vi.waitFor(() => expect(controller.find.held).toBe(1), FIRST_REPLY);
  });

  it("reaches and highlights hits beyond the worker page and wraps both ways", async () => {
    const { controller, show, count, field } = await pane("h-[180px] w-[1160px]");
    await settled(controller);
    const term = controller.terminal;
    expect(term.cols).toBeGreaterThanOrEqual(100);
    await show(("a".repeat(100) + "\r\n").repeat(120));
    const buffer = term.buffer.active;
    // The pane can deliver a large write to xterm in several frames.
    await vi.waitFor(() => expect(buffer.getLine(119)?.translateToString(true)).toHaveLength(100));
    expect(buffer.viewportY).toBe(121 - term.rows);
    controller.find.open("a");
    const first = buffer.viewportY * 100 + 1;
    expect(first).toBeGreaterThan(10_000);
    await vi.waitFor(() => expect(count()).toBe(first + " of 12000"), FIRST_REPLY);
    // Each solid row merges, except the active cell on the first visible row.
    expect(controller.find.held).toBe(term.rows);
    await userEvent.keyboard("{F3}");
    expect(count()).toBe(first + 1 + " of 12000");
    term.scrollToTop();
    await vi.waitFor(() => expect(controller.find.held).toBe(term.rows));
    controller.closeFind();
    await vi.waitFor(() => expect(field()).toBeNull());
    controller.find.open("a");
    await vi.waitFor(() => expect(count()).toBe("1 of 12000"), FIRST_REPLY);
    await userEvent.keyboard("{Shift>}{F3}{/Shift}");
    await vi.waitFor(() => expect(count()).toBe("12000 of 12000"));
    expect(buffer.viewportY).toBeGreaterThan(100);
    expect(buffer.getLine(119)?.translateToString(true)).toHaveLength(100);
    expect(controller.find.held).toBeGreaterThan(1);
    await userEvent.keyboard("{F3}");
    await vi.waitFor(() => expect(count()).toBe("1 of 12000"));
    expect(buffer.viewportY).toBe(0);
  });

  // The dense views check which cells Find lights, not how they are drawn.
  // Without a GPU, as on CI runners, WebGL draws through a software
  // rasterizer: each full frame of a 102-row view of lit cells holds the
  // page's thread for about half a second, and the find worker cannot start
  // until it is free. Two come before the first answer: the output's, and
  // the one WebGL redraws when the terminal loses the focus to the bar. That
  // is past the 1 s these waits allow. The DOM renderer, which Linux and
  // Windows' software driver use, draws them in milliseconds.
  const DENSE = "dom";

  it.each([52, 102])(
    "paints every dense row in a %i-row view, including after F3",
    async (rows) => {
      const { controller, show, count } = await pane(undefined, false, SSH, DENSE);
      await settled(controller);
      const term = controller.terminal;
      term.resize(100, rows);
      await show(("a".repeat(100) + "\r\n").repeat(120));
      const buffer = term.buffer.active;
      await vi.waitFor(() =>
        expect(buffer.getLine(119)?.translateToString(true)).toHaveLength(100),
      );
      const drawn = vi.spyOn(term, "registerDecoration");
      controller.find.open("a");
      const first = (121 - rows) * 100 + 1;
      await vi.waitFor(() => expect(count()).toBe(first + " of 12000"), FIRST_REPLY);
      const widths = () => {
        const lit = Array<number>(rows - 1).fill(0);
        for (const [d] of drawn.mock.calls) {
          if (d.marker.isDisposed) continue;
          const row = d.marker.line - buffer.viewportY;
          lit[row] = (lit[row] ?? 0) + (d.width ?? 1);
        }
        return lit;
      };
      expect(widths()).toEqual(Array<number>(rows - 1).fill(100));
      await userEvent.keyboard("{F3}");
      expect(count()).toBe(first + 1 + " of 12000");
      expect(widths()).toEqual(Array<number>(rows - 1).fill(100));
    },
  );

  it.each([52, 102])(
    "retains the verified prefix of a %i-row wrapped view through the worker reply",
    async (rows) => {
      // The output debounce includes four times the cost of the first worker search.
      const holdResult = delayResult(5000);
      const { controller } = await pane(undefined, false, SSH, DENSE);
      await settled(controller);
      const { terminal, find } = controller;
      terminal.options.scrollback = 200;
      terminal.resize(100, rows);
      const write = (text: string) => new Promise<void>((done) => terminal.write(text, done));
      await write("a".repeat(11_999));
      const drawn = vi.spyOn(terminal, "registerDecoration");
      find.open("a");
      await vi.waitFor(() => expect(find.state.count).toBe(11_999), FIRST_REPLY);
      const buffer = terminal.buffer.active;
      const widths = () => {
        const lit = Array<number>(rows).fill(0);
        for (const [d] of drawn.mock.calls) {
          if (d.marker.isDisposed) continue;
          const row = d.marker.line - buffer.viewportY;
          lit[row] = (lit[row] ?? 0) + (d.width ?? 1);
        }
        return lit;
      };
      const expected = [...Array<number>(rows - 2).fill(100), 99, 0];
      const release = await holdResult(async () => {
        await write("b\r\n");
        // Paint immediately, even if the worker would normally win the race.
        find.redraw();
        expect(widths()).toEqual(expected);
      });
      expect(widths()).toEqual(expected);
      release();
      expect(widths()).toEqual(expected);
      await userEvent.keyboard("{F3}");
      expect(find.state.index).toBe((120 - rows) * 100 + 1);
    },
  );

  it("keeps Enter for the new term when a started regex refresh times out", async () => {
    let started = 0;
    class ObservedWorker extends Worker {
      constructor(url: string | URL, options?: WorkerOptions) {
        super(url, options);
        this.addEventListener("message", (event: MessageEvent<FromFinder>) => {
          if (event.data.type === "started") started++;
        });
      }
    }
    vi.stubGlobal("Worker", ObservedWorker);
    const { controller, show, count } = await pane();
    await settled(controller);
    await show("old old old\r\nnew new");
    controller.openFind();
    controller.find.setQuery({ term: "old|^(a+)+$", regex: true });
    await vi.waitFor(() => expect(count()).toBe("1 of 3"), FIRST_REPLY);
    const before = started;
    await show("\r\n" + "a".repeat(40) + "!");
    await vi.waitFor(() => expect(started).toBeGreaterThan(before));
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      controller.find.setQuery({ term: "new" });
      vi.advanceTimersByTime(100);
    } finally {
      vi.useRealTimers();
    }
    await userEvent.keyboard("{Enter}");
    await vi.waitFor(() => expect(controller.find.state.count).toBe(2), AFTER_DEADLINE);
    expect(count()).toBe("2 of 2");
    await userEvent.keyboard("{Enter}");
    expect(count()).toBe("1 of 2");
  });

  it.each(["Previous match", "Next match"])(
    "ignores clicks on disabled %s during a new search",
    async (name) => {
      const holdResult = delayResult();
      const { controller, show, count, button } = await pane();
      await show("new new");
      controller.find.open("missing");
      // The count says "No results" before any reply; what is said waits for it.
      await vi.waitFor(() => expect(controller.find.state.spoken).toBe("No results"), FIRST_REPLY);
      const release = await holdResult(() => controller.find.setQuery({ term: "new" }));
      expect(button(name)?.getAttribute("aria-disabled")).toBe("true");
      button(name)!.click();
      release();
      await vi.waitFor(() => expect(controller.find.state.count).toBe(2));
      expect(count()).toBe("1 of 2");
      await userEvent.keyboard("{Enter}");
      expect(count()).toBe("2 of 2");
    },
  );

  it("steps the new term when Enter follows its debounce behind an output refresh", async () => {
    const holdResult = delayResult();
    const { controller, show, field, count } = await pane();
    await show("old old old\r\nnew new");
    controller.find.open("old");
    await vi.waitFor(() => expect(count()).toBe("1 of 3"), FIRST_REPLY);
    const release = await holdResult(() => show("\r\nmore"));
    expect(controller.find.state.count).toBe(3);
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
    try {
      controller.find.setQuery({ term: "new" });
      vi.advanceTimersByTime(100);
      field()!.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
      expect(controller.find.state.index).toBe(0);
    } finally {
      vi.useRealTimers();
      release();
    }
    await vi.waitFor(() => expect(count()).toBe("2 of 2"));
    await userEvent.keyboard("{Enter}");
    expect(count()).toBe("1 of 2");
  });

  it.each([
    { cols: 40, held: false, drag: false },
    { cols: 39, held: false, drag: false },
    { cols: 39, held: true, drag: false },
    { cols: 20, held: false, drag: true },
    { cols: 20, held: true, drag: true },
    { cols: 40, held: false, drag: false, alternate: true },
    { cols: 39, held: false, drag: false, alternate: true },
    { cols: 39, held: true, drag: false, alternate: true },
  ])(
    "keeps the selected hit across a hidden split resize %j",
    async ({ cols, held, drag: widen, alternate }) => {
      const holdResult = delayResult();
      const view = await pane(undefined, true);
      const { controller, show, field } = view;
      await settled(controller);
      const { terminal, find } = controller;
      terminal.options.scrollback = 1000;
      terminal.resize(40, 10);
      await show("x".repeat(40) + "hit hit");
      const { drawn, read, stepTwice } = trackHits(view);
      find.open("hit");
      expect(await read(1, FIRST_REPLY)).toEqual(expectedHit(0));
      await userEvent.keyboard("{F3}");
      expect(await read(1)).toEqual(expectedHit(4));

      // Hold an output refresh without moving the cursor or changing the hits.
      const release = held ? await holdResult(() => show("\u001b[0m")) : undefined;
      controller.setUnseen(true);
      const post = vi.spyOn(Worker.prototype, "postMessage");
      const draws = drawn.mock.calls.length;
      try {
        if (widen) {
          await show("!" + "\r\n".repeat(1008));
          terminal.scrollToTop();
        }
        if (alternate) await show("\u001b[?1049h");
        expect(terminal.buffer.active.type).toBe(alternate ? "alternate" : "normal");
        vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
        terminal.resize(cols, 10);
        release?.();
        expect(terminal.buffer.normal.getLine(0)?.translateToString(true)).toBe("x".repeat(cols));
        expect(terminal.buffer.normal.getLine(1)?.translateToString(true)).toBe(
          widen ? "hit hit!" : "hit hit",
        );
        if (widen) {
          vi.advanceTimersByTime(45);
          terminal.resize(40, 10);
          terminal.scrollToTop();
        }
        vi.advanceTimersByTime(500);
        if (alternate) {
          vi.useRealTimers();
          await show("\u001b[?1049l");
          vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
          vi.advanceTimersByTime(500);
        }
        expect(terminal.buffer.active.type).toBe("normal");
        expect(post).not.toHaveBeenCalled();
        expect(drawn).toHaveBeenCalledTimes(draws);
        expect(find.held).toBe(0);
      } finally {
        vi.useRealTimers();
        post.mockRestore();
      }
      const row = widen ? 0 : 1;
      const prefix = widen ? 20 : 0;
      expect(terminal.buffer.active.getLine(row)?.translateToString(true)).toBe(
        widen ? "x".repeat(20) + "hit hit!" : "hit hit",
      );
      controller.setUnseen(false);
      expect(document.activeElement).toBe(field());
      // A search held over the hide took its worker with it: the return starts a new one.
      expect(await stepTwice(row, held ? FIRST_REPLY : undefined)).toEqual([
        expectedHit(4, prefix),
        expectedHit(0, prefix),
        expectedHit(4, prefix),
      ]);
    },
  );

  it("ignores a late worker result while hidden and searches the updated buffer on return", async () => {
    const holdResult = delayResult();
    const { controller, show, count } = await pane();
    await show("needle" + "\r\nrow".repeat(80));
    const buffer = controller.terminal.buffer.active;
    const top = buffer.viewportY;
    expect(top).toBeGreaterThan(0);
    const release = await holdResult(() => controller.find.open("needle"), FIRST_REPLY_MS);
    expect(controller.find.state.count).toBe(0);
    expect(buffer.viewportY).toBe(top);
    controller.setUnseen(true);
    release();
    expect(controller.find.state.count).toBe(0);
    expect(controller.find.held).toBe(0);
    expect(buffer.viewportY).toBe(top);
    await show("\r\nneedle");
    // Hidden with its search unanswered, the pane dropped the worker: the return starts a new one.
    controller.setUnseen(false);
    await vi.waitFor(() => expect(count()).toBe("2 of 2"), FIRST_REPLY);
    await userEvent.keyboard("{F3}");
    await vi.waitFor(() => expect(count()).toBe("1 of 2"));
    expect(buffer.viewportY).toBe(0);
  });

  it("searches immediately on return while the hidden pane's old result is held", async () => {
    const holdResult = delayResult();
    const { controller, show, count } = await pane();
    await settled(controller);
    await show("needle" + "\r\nrow".repeat(80));
    const release = await holdResult(() => controller.find.open("needle"), FIRST_REPLY_MS);
    controller.setUnseen(true);
    await show("\r\nneedle");
    const post = vi.spyOn(Worker.prototype, "postMessage");
    try {
      controller.setUnseen(false);
      expect(post.mock.calls.some(([message]) => message.type === "search")).toBe(true);
      // Hidden with its search unanswered, the pane dropped the worker: this is a new one.
      await vi.waitFor(() => expect(count()).toBe("2 of 2"), FIRST_REPLY);
    } finally {
      post.mockRestore();
      release();
    }
    expect(controller.find.state.count).toBe(2);
    expect(controller.terminal.buffer.active.viewportY).toBeGreaterThan(0);
    await userEvent.keyboard("{F3}");
    await vi.waitFor(() => expect(count()).toBe("1 of 2"));
    expect(controller.terminal.buffer.active.viewportY).toBe(0);
  });

  it("measures the top inset during several steps before the bar repaints", async () => {
    const { controller, show, bar, count } = await pane();
    await settled(controller);
    const col = controller.terminal.cols - 4;
    await show("\u001b[1;" + col + "Hhit\u001b[7;" + col + "Hhit\u001b[9;" + col + "Hhit");
    controller.find.open("hit");
    await vi.waitFor(() => expect(count()).toBe("1 of 3"), FIRST_REPLY);
    expect(bar()?.dataset["dodge"]).toBe("true");
    controller.find.step(1);
    controller.find.step(1);
    await vi.waitFor(() => expect(count()).toBe("3 of 3"));
    expect(bar()?.dataset["dodge"]).toBe("false");
  });

  it("tracks wrapped controls on resize and stays above the exit strip", async () => {
    const { controller, screen, show, bar, count, sessions } = await pane();
    await settled(controller);
    await show("\u001b[1;40Hhit\u001b[2;20Hhit\u001b[3;1H");
    controller.find.open("hit");
    await vi.waitFor(() => expect(count()).toBe("1 of 2"), FIRST_REPLY);
    expect(bar()?.dataset["dodge"]).toBe("true");
    const view = screen.container.querySelector<HTMLElement>(".tm-terminal-view")!;
    const host = screen.container.querySelector(".terminal-host")!;
    const width = controller.cellSize().width;
    view.style.width = 47 * width + 30 + "px";
    await vi.waitFor(() => expect(controller.terminal.cols).toBeLessThan(55));
    await vi.waitFor(() => expect(controller.find.held).toBe(2));
    // Column 20 only lies under the bar at the new width.
    await userEvent.keyboard("{Enter}");
    await vi.waitFor(() => expect(count()).toBe("2 of 2"));
    expect(bar()?.dataset["dodge"]).toBe("true");
    sessions.events!.onExit(0);
    await vi.waitFor(() => expect(view.textContent).toContain("Connection closed"));
    await vi.waitFor(() =>
      expect(bar()!.getBoundingClientRect().bottom).toBeLessThanOrEqual(
        host.getBoundingClientRect().bottom,
      ),
    );
  });

  it("keeps copy feedback visible above the bottom edge when Find moves", async () => {
    const { controller, show, bar, count, screen } = await pane();
    await settled(controller);
    await show(
      command("echo " + "x".repeat(controller.terminal.cols - 13) + "hit", "result\r\n") + PROMPT,
    );
    controller.find.open("hit");
    await vi.waitFor(() => expect(count()).toBe("1 of 1"), FIRST_REPLY);
    expect(bar()?.dataset["dodge"]).toBe("true");
    await controller.copyBlock(controller.copyTarget!.id, "output");
    await vi.waitFor(() => {
      const feedback = screen.container.querySelector(".tm-block-feedback")!;
      expect(feedback.textContent).toBe("Copied output");
      expect(bar()!.getBoundingClientRect().bottom).toBeLessThanOrEqual(
        feedback.getBoundingClientRect().top,
      );
    });
  });

  it("leaves both copy buttons clickable beside Find on a 320px pane", async () => {
    const { controller, screen, show, bar, copied } = await pane();
    const view = screen.container.querySelector<HTMLElement>(".tm-terminal-view")!;
    view.style.width = "320px";
    await settled(controller);
    await show(command("echo item", "item\r\n") + PROMPT);
    expect(controller.jumpToCommand(-1)).toBe(true);
    controller.openFind();
    await vi.waitFor(() => expect(bar()).not.toBeNull());
    const toolbar = screen.getByRole("toolbar", { name: /^Command/u });
    await expect.element(toolbar).toHaveAttribute("aria-orientation", "vertical");
    const copy = async (name: string) => {
      const button = toolbar.getByRole("button", { name });
      const box = button.element().getBoundingClientRect();
      expect(
        document
          .elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
          ?.closest("button"),
      ).toBe(button.element());
      await button.click();
    };
    await copy("Copy command");
    await vi.waitFor(() => expect(copied).toEqual(["echo item"]));
    await copy("Copy output");
    await vi.waitFor(() => expect(copied).toEqual(["echo item", "item"]));
  });

  it.each([4, 5])("keeps row %i clear as badges change in a short pane", async (row) => {
    const { controller, screen, show, bar, count, sessions } = await pane(
      "h-[120px] w-[260px]",
      true,
    );
    const view = screen.container.querySelector<HTMLElement>(".tm-terminal-view")!;
    const section = view.closest<HTMLElement>("[data-pane-id]")!;
    section.style.width = "260px";
    view.style.width = "260px";
    view.style.height = "120px";
    // Font metrics vary between platforms. Put row five at y=78..92,
    // across both default bar positions with REC and Broadcast active.
    controller.terminal.options.fontSize = 10;
    controller.terminal.options.letterSpacing = 0;
    controller.terminal.options.lineHeight = 1;
    await settled(controller);
    const initial = controller.cellSize();
    controller.terminal.options.lineHeight = 14.25 / initial.height;
    controller.terminal.options.letterSpacing = 7 - initial.width;
    await settled(controller);
    expect(controller.cellSize().height).toBe(14);
    await show("\u001b[" + (row + 1) + ";13Hhit");
    controller.find.open("hit");
    await vi.waitFor(() => expect(count()).toBe("1 of 1"), FIRST_REPLY);
    const grid = view.querySelector(".xterm-screen")!.getBoundingClientRect();
    const cell = controller.cellSize();
    const top = grid.top + row * cell.height;
    const clear = () =>
      vi.waitFor(() => {
        const box = bar()!.getBoundingClientRect();
        const left = grid.left + 12 * cell.width;
        expect(
          box.bottom <= top ||
            box.top >= top + cell.height ||
            box.right <= left ||
            box.left >= left + 3 * cell.width,
        ).toBe(true);
      });
    await clear();
    section.dataset["broadcast"] = "true";
    const broadcast = section.querySelector<HTMLElement>('[data-testid="broadcast-badge"]')!;
    broadcast.hidden = false;
    await userEvent.keyboard("{F3}");
    await clear();
    controller.setRecording(recording);
    await vi.waitFor(() => expect(view.querySelector("[data-recording]")).not.toBeNull());
    await new Promise<void>((done) =>
      requestAnimationFrame(() => requestAnimationFrame(() => done())),
    );
    await clear();
    const rec = view.querySelector("[data-recording]")!;
    const checkBounds = () => {
      const box = bar()!.getBoundingClientRect();
      expect(box.bottom).toBeLessThanOrEqual(
        view.querySelector(".terminal-host")!.getBoundingClientRect().bottom,
      );
      expect(box.left).toBeGreaterThanOrEqual(grid.left);
      for (const badge of [broadcast, rec, section.querySelector("[data-pane-controls]")!]) {
        const bounds = badge.getBoundingClientRect();
        expect(box.top >= bounds.bottom || box.right <= bounds.left).toBe(true);
      }
    };
    checkBounds();
    await userEvent.keyboard("{F3}");
    await clear();
    const controls = bar()!.querySelectorAll("button");
    expect(controls).toHaveLength(6);
    for (const control of controls) {
      // oxlint-disable-next-line no-await-in-loop -- Tab scrolls each successive control into view
      await userEvent.keyboard("{Tab}");
      expect(document.activeElement).toBe(control);
      const box = control.getBoundingClientRect();
      expect(
        document
          .elementFromPoint(box.left + box.width / 2, box.top + box.height / 2)
          ?.closest("button"),
      ).toBe(control);
    }
    sessions.events!.onExit(0);
    await vi.waitFor(() => expect(view.textContent).toContain("Connection closed"));
    await vi.waitFor(checkBounds);
    await userEvent.keyboard("{Escape}");
    await vi.waitFor(() => expect(bar()).toBeNull());
  });

  it("leaves the docked retry action reachable in a narrow split", async () => {
    const { controller, screen, show, sessions, bar, count, field } = await pane(
      "h-[560px] w-[260px]",
      true,
      { kind: "telnet", hostId: "db", label: "db" },
    );
    const section = screen.container.querySelector<HTMLElement>("[data-pane-id]")!;
    section.style.width = "260px";
    section.dataset["broadcast"] = "true";
    const broadcast = section.querySelector<HTMLElement>('[data-testid="broadcast-badge"]')!;
    broadcast.hidden = false;
    controller.setRecording(recording);
    await settled(controller);
    await show("\u001b[5;13Hhit");
    controller.find.open("hit");
    await vi.waitFor(() => expect(count()).toBe("1 of 1"), FIRST_REPLY);
    expect(bar()!.getBoundingClientRect().top).toBeGreaterThanOrEqual(
      section.querySelector("[data-recording]")!.getBoundingClientRect().bottom,
    );
    sessions.events!.onExit(null, true);
    const retry = screen.getByRole("button", { name: "Try again" });
    await expect.element(retry).toBeVisible();
    await vi.waitFor(() => {
      const box = bar()!.getBoundingClientRect();
      expect(box.bottom).toBeLessThanOrEqual(
        section.querySelector(".terminal-host")!.getBoundingClientRect().bottom,
      );
      expect(section.querySelector("[data-recording]")).toBeNull();
      expect(box.top).toBeGreaterThanOrEqual(broadcast.getBoundingClientRect().bottom);
    });
    await retry.click();
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    await show("\r\nhit");
    await vi.waitFor(() => expect(count()).toBe("1 of 2"));
    field()!.focus();
    await userEvent.keyboard("{F3}");
    await vi.waitFor(() => expect(count()).toBe("2 of 2"));
  });

  it("reserves space for the largest count while stepping from nine to ten", async () => {
    const { controller, show, bar, count, button } = await pane();
    await settled(controller);
    await show(("a".repeat(30) + "\r\n").repeat(400));
    await vi.waitFor(() =>
      expect(controller.terminal.buffer.active.getLine(399)?.translateToString(true)).toHaveLength(
        30,
      ),
    );
    controller.terminal.scrollToTop();
    controller.find.open("a");
    await vi.waitFor(() => expect(count()).toBe("1 of 12000"), FIRST_REPLY);
    for (let i = 1; i < 9; i++) controller.find.step(1);
    await vi.waitFor(() => expect(count()).toBe("9 of 12000"));
    const geometry = () =>
      [bar()!, button("Next match")!, button("Previous match")!].map((element) => {
        const { x, y, width } = element.getBoundingClientRect();
        return { x, y, width };
      });
    const before = geometry();
    await userEvent.click(button("Next match")!);
    expect(count()).toBe("10 of 12000");
    expect(geometry()).toEqual(before);
    await userEvent.click(button("Previous match")!);
    expect(count()).toBe("9 of 12000");
    expect(geometry()).toEqual(before);
  });
});

describe("the find bar", () => {
  it("opens with the field focused, counts as you type, and steps round both ways", async () => {
    const { controller, show, bar, field, count } = await pane();
    await show("one hit\r\ntwo\r\nhit three hit\r\n");
    expect(bar()).toBeNull();
    controller.openFind();
    await vi.waitFor(() => expect(document.activeElement).toBe(field()));
    await userEvent.keyboard("hit");
    await vi.waitFor(() => expect(count()).toBe("1 of 3"), FIRST_REPLY);
    await userEvent.keyboard("{Enter}");
    expect(count()).toBe("2 of 3");
    await userEvent.keyboard("{Enter}{Enter}");
    // Past the last, back to the first.
    expect(count()).toBe("1 of 3");
    await userEvent.keyboard("{Shift>}{Enter}{/Shift}");
    expect(count()).toBe("3 of 3");
    await userEvent.keyboard("{F3}");
    expect(count()).toBe("1 of 3");
    // The terminal's own selection is not used to show the match.
    expect(selectedRow(controller)).toBeUndefined();
    expect(controller.find.held).toBe(3);
  });

  it("closes on Escape, clears what it drew, gives the focus back, and keeps the term", async () => {
    const { controller, show, bar, field } = await pane();
    await show("needle\r\n");
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("needle");
    await vi.waitFor(() => expect(controller.find.held).toBe(1), FIRST_REPLY);
    await userEvent.keyboard("{Escape}");
    await vi.waitFor(() => expect(bar()).toBeNull());
    expect(controller.find.held).toBe(0);
    expect(document.activeElement?.closest(".xterm")).not.toBeNull();
    controller.openFind();
    await vi.waitFor(() => expect(field()?.value).toBe("needle"));
    // Selected, so typing replaces it.
    expect(field()?.selectionStart).toBe(0);
    expect(field()?.selectionEnd).toBe(6);
  });

  it.each([200, 201, 256])("finds every character in a %i-character selection", async (size) => {
    const { controller, show, field, count } = await pane();
    await settled(controller);
    const { terminal, find } = controller;
    terminal.resize(280, 10);
    const selected = "x".repeat(size - 1) + "!";
    await show("old\r\n" + selected + "\r\n" + selected + "\r\n" + selected.slice(0, -1));
    find.open("old");
    await vi.waitFor(() => expect(count()).toBe("1 of 1"), FIRST_REPLY);
    controller.closeFind();
    terminal.select(0, 1, size);
    expect(terminal.getSelection()).toBe(selected);
    controller.openFind();
    await vi.waitFor(() => expect(field()?.value).toBe(selected));
    await vi.waitFor(() => expect(count()).toBe("1 of 2"), FIRST_REPLY);
    await userEvent.keyboard("{F3}");
    expect(count()).toBe("2 of 2");
    controller.closeFind();
    terminal.selectLines(0, 1);
    controller.openFind();
    await vi.waitFor(() => expect(count()).toBe("1 of 2"), FIRST_REPLY);
    expect(field()?.value).toBe(selected);
  });

  it("takes a one-line selection as the term, but skips a multiline selection", async () => {
    const { controller, show, field } = await pane();
    await show("alpha beta\r\ngamma\r\n");
    controller.terminal.select(6, 0, 4);
    controller.openFind();
    await vi.waitFor(() => expect(field()?.value).toBe("beta"));
    controller.closeFind();
    controller.terminal.selectLines(0, 1);
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    expect(field()?.value).toBe("beta");
  });

  it("matches case and regular expressions when asked, and says when a pattern is not one", async () => {
    const { controller, show, field, count, button } = await pane();
    await show("Error error ERROR id=42\r\n");
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("error");
    await vi.waitFor(() => expect(count()).toBe("1 of 3"), FIRST_REPLY);
    button("Match case")?.click();
    await vi.waitFor(() => expect(count()).toBe("1 of 1"));
    expect(button("Match case")?.getAttribute("aria-pressed")).toBe("true");
    // The button keeps the focus in the field.
    expect(document.activeElement).toBe(field());
    await userEvent.clear(field()!);
    await userEvent.keyboard("id=\\d+");
    await vi.waitFor(() => expect(count()).toBe("No results"));
    button("Regular expression")?.click();
    await vi.waitFor(() => expect(count()).toBe("1 of 1"));
    await userEvent.keyboard("(");
    await vi.waitFor(() => expect(count()).toBe("Not a valid regular expression"));
    expect(field()?.getAttribute("aria-invalid")).toBe("true");
    expect(controller.find.held).toBe(0);
  });

  it("searches only the chosen command's block when asked, else the whole terminal", async () => {
    const { controller, show, field, count, button } = await pane();
    await show(command("echo first", "hit one\r\nhit two\r\n"));
    await show(command("echo second", "hit three\r\n"));
    await show(PROMPT);
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("hit");
    await vi.waitFor(() => expect(count()).toBe("1 of 3"), FIRST_REPLY);
    // The first command, chosen by a jump back.
    controller.jumpToCommand(-1);
    controller.jumpToCommand(-1);
    await vi.waitFor(() =>
      expect(button("In this command")?.getAttribute("aria-disabled")).toBe("false"),
    );
    button("In this command")?.click();
    await vi.waitFor(() => expect(count()).toBe("1 of 2"));
    expect(button("In this command")?.getAttribute("aria-pressed")).toBe("true");
    button("In this command")?.click();
    await vi.waitFor(() => expect(count()).toBe("1 of 3"));
  });

  it("searches a command by cell, not the next prompt that shares its last row", async () => {
    const { controller, show, field, count, button } = await pane();
    // `printf ok` ends without a newline: the next prompt and command go on its output's row.
    await show(`${PROMPT}printf ok\r\n\u001b]133;C\u0007ok\u001b]133;D;0\u0007`);
    await show(command("echo later", "later\r\n"));
    await show(PROMPT);
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("later");
    await vi.waitFor(() => expect(count()).toBe("1 of 2"), FIRST_REPLY);
    controller.jumpToCommand(-1);
    controller.jumpToCommand(-1);
    await vi.waitFor(() =>
      expect(button("In this command")?.getAttribute("aria-disabled")).toBe("false"),
    );
    button("In this command")?.click();
    await vi.waitFor(() => expect(controller.find.state.scoped).toBe(true));
    await vi.waitFor(() => expect(count()).toBe("No results"));
    // The second command starts after the first one's output on that row.
    controller.find.setQuery({ term: "ok" });
    await vi.waitFor(() => expect(count()).toBe("1 of 2"));
    controller.jumpToCommand(1);
    controller.find.setScoped(true);
    await vi.waitFor(() => expect(count()).toBe("No results"));
  });

  it("searches a command typed after a prompt that wraps, but not the prompt", async () => {
    const { controller, show, field, count, button } = await pane();
    await settled(controller);
    const long = `\u001b]133;A\u0007${"p".repeat(controller.terminal.cols + 3)}$ \u001b]133;B\u0007`;
    await show(`${long}echo hit\r\n\u001b]133;C\u0007hit\r\n\u001b]133;D;0\u0007`);
    await show(PROMPT);
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("hit");
    await vi.waitFor(() =>
      expect(button("In this command")?.getAttribute("aria-disabled")).toBe("false"),
    );
    button("In this command")?.click();
    await vi.waitFor(() => expect(controller.find.state.scoped).toBe(true));
    // The first reply since Find opened.
    await vi.waitFor(() => expect(count()).toBe("1 of 2"), FIRST_REPLY);
    controller.find.setQuery({ term: "p" });
    await vi.waitFor(() => expect(count()).toBe("No results"));
  });

  it.each([
    { term: "pp", expected: "No results" },
    { term: "needle", expected: "1 of 1" },
  ])(
    "keeps the scoped boundaries for $term when rewrapping a shared row",
    async ({ term, expected }) => {
      const holdResult = delayResult();
      const { controller, show, count } = await pane();
      await settled(controller);
      const terminal = controller.terminal;
      terminal.resize(40, 12);
      const prompt = PROMPT.replace("$ ", "p".repeat(29) + "$ ");
      await show(
        prompt +
          "echo hit\r\n\u001b]133;C\u0007" +
          "x".repeat(22) +
          "needle\u001b]133;D;0\u0007" +
          PROMPT +
          "\r\n",
      );
      controller.find.open(term);
      controller.find.setScoped(true);
      await vi.waitFor(() => expect(controller.find.state.spoken).toBe(expected), FIRST_REPLY);
      const resized = async (cols: number) => {
        const release = await holdResult(() => terminal.resize(cols, 12));
        release();
        expect(controller.find.state.scoped).toBe(true);
        expect(controller.find.state.count).toBe(term === "pp" ? 0 : 1);
      };
      await resized(20);
      await vi.waitFor(() => expect(controller.find.held).toBe(term === "pp" ? 0 : 1));
      expect(count()).toBe(expected);
      await resized(40);
      await vi.waitFor(() => expect(count()).toBe(expected));
    },
  );

  it.each([
    { cols: 28, beforeBreak: true },
    { cols: 29, beforeBreak: true },
    { cols: 28, beforeBreak: false },
  ])(
    "keeps the last output cell after OSC 133 D at $cols columns (resize before CRLF $beforeBreak, #910)",
    async ({ cols, beforeBreak }) => {
      const { controller, show, copied, count, bar } = await pane();
      await settled(controller);
      const { terminal, find } = controller;
      terminal.resize(40, 12);
      const output = "x".repeat(22) + "needle";
      const prompt = PROMPT.replace("$ ", "p".repeat(29) + "$ ");
      await show(prompt + "echo hit\r\n\u001b]133;C\u0007" + output + "\u001b]133;D;0\u0007");
      if (!beforeBreak) await show("\r\n");
      terminal.resize(cols, 12);
      await show((beforeBreak ? "\r\n" : "") + PROMPT);

      const { checkCell } = trackActiveCell(terminal);
      const spoken = () => bar()?.querySelector("output")?.textContent;
      const hit = (
        x: number,
        row: number,
        width: number,
        label: string,
        wait?: typeof FIRST_REPLY,
      ) =>
        vi.waitFor(() => {
          checkCell(x, row, width);
          expect([count(), spoken()]).toEqual([label, label]);
        }, wait);
      const check = async (row: number) => {
        expect(terminal.buffer.active.getLine(row)?.translateToString(true)).toBe(output);
        find.open("");
        find.setQuery({ term: "needle$", regex: true });
        await hit(22, row, 6, "1 of 1", FIRST_REPLY);
        find.close();

        const id = controller.copyTarget!.id;
        await controller.copyBlock(id, "command");
        await controller.copyBlock(id, "output");
        find.open("");
        find.setScoped(true);
        find.setQuery({ term: "needle$" });
        await vi.waitFor(() => expect(spoken()).toMatch(/^(?:1 of 1|No results)$/u), FIRST_REPLY);
        expect([copied.splice(0), find.state.scoped, count(), spoken()]).toEqual([
          ["echo hit", output],
          true,
          "1 of 1",
          "1 of 1",
        ]);
        await hit(22, row, 6, "1 of 1");
        find.setQuery({ term: "hit|needle$" });
        await hit(36 % terminal.cols, row - 1, 3, "1 of 2");
        await userEvent.keyboard("{F3}");
        await hit(22, row, 6, "2 of 2");
        await userEvent.keyboard("{Enter}");
        await hit(36 % terminal.cols, row - 1, 3, "1 of 2");
        find.close();
      };
      await check(2);
      terminal.resize(40, 12);
      await check(1);
    },
  );

  it.each([
    // Split at OSC 133 B, or one letter later, before clipping the cursor's row.
    { prefix: 38, cols: 39, printed: 0, row: 0, x: 38 },
    { prefix: 38, cols: 20, printed: 0, row: 0, x: 19 },
    { prefix: 38, cols: 40, printed: 0, row: 1, x: 0 },
    { prefix: 38, cols: 39, printed: 1, row: 1, x: 0 },
    { prefix: 38, cols: 20, printed: 1, row: 1, x: 0 },
    { prefix: 37, cols: 39, printed: 0, row: 0, x: 38 },
    { prefix: 39, cols: 20, printed: 0, row: 1, x: 1 },
    { prefix: 38, cols: 39, printed: 0, typed: "界echo hit", row: 1, x: 0 },
    { prefix: 38, cols: 20, printed: 0, typed: "界echo hit", row: 1, x: 0 },
    { prefix: 38, cols: 20, printed: 0, typed: "x", row: 0, x: 19 },
    { prefix: 39, cols: 39, beforeEnter: true, row: 1, x: 1 },
    { prefix: 39, cols: 20, beforeEnter: true, row: 1, x: 1 },
    { prefix: 39, cols: 39, beforeEnter: false, row: 1, x: 2 },
    { prefix: 39, cols: 20, beforeEnter: false, row: 2, x: 1 },
    { prefix: 38, cols: 39, beforeEnter: true, row: 1, x: 0 },
    { prefix: 38, cols: 20, beforeEnter: true, row: 1, x: 0 },
    { prefix: 38, cols: 39, beforeEnter: false, row: 1, x: 1 },
    { prefix: 38, cols: 20, beforeEnter: false, row: 2, x: 0 },
    { prefix: 37, cols: 39, beforeEnter: true, typed: "界echo hit", row: 1, x: 0 },
    { prefix: 37, cols: 20, beforeEnter: true, typed: "界echo hit", row: 1, x: 0 },
    { prefix: 37, cols: 39, beforeEnter: false, typed: "界echo hit", row: 1, x: 0 },
    { prefix: 37, cols: 20, beforeEnter: false, typed: "界echo hit", row: 2, x: 0 },
  ])(
    "keeps scoped Find and Copy at the command cell through Enter %j",
    async ({ prefix, cols, printed, beforeEnter = true, typed = "echo hit", row, x }) => {
      const { controller, show, copied, count, bar } = await pane();
      await settled(controller);
      const { terminal, find } = controller;
      terminal.options.scrollback = 6;
      terminal.resize(40, 12);
      const wide = typed.startsWith("界");
      const cells = typed.length + Number(wide);
      await show(PROMPT.replace("$ ", "p".repeat(prefix) + "$ ") + typed.slice(0, printed));
      if (!beforeEnter) await show("\r\n");
      terminal.resize(cols, 12);
      if (printed !== undefined) await show(typed.slice(printed));
      if (beforeEnter) await show("\r\n");
      await show("\u001b]133;C\u0007hit\r\n\u001b]133;D;0\u0007" + PROMPT);

      const { checkCell } = trackActiveCell(terminal);
      const spoken = () => bar()?.querySelector("output")?.textContent;
      const check = async (line: number, column: number) => {
        const buffer = terminal.buffer.active;
        const wraps = column + cells > terminal.cols;
        const first = buffer.getLine(line)?.translateToString(true, column);
        const rest = wraps ? buffer.getLine(line + 1)?.translateToString(true) : "";
        expect([first, rest].join("")).toBe(typed);
        const checkCommand = () => {
          checkCell(column, line, Math.min(cells, terminal.cols - column));
          expect([count(), spoken()]).toEqual(["1 of 1", "1 of 1"]);
        };
        if (printed !== undefined) {
          find.open(typed);
          await vi.waitFor(checkCommand, FIRST_REPLY);
          find.close();
        }
        const target = controller.copyTarget;
        if (target) {
          await controller.copyBlock(target.id, "command");
          await controller.copyBlock(target.id, "output");
        }
        find.open("");
        find.setScoped(true);
        find.setQuery({ term: "^" + typed + "$", regex: true });
        await vi.waitFor(() => expect(spoken()).toMatch(/^(?:1 of 1|No results)$/u), FIRST_REPLY);
        expect([copied.splice(0), find.state.scoped, count(), spoken()]).toEqual([
          [typed, "hit"],
          true,
          "1 of 1",
          "1 of 1",
        ]);
        await vi.waitFor(checkCommand);
        find.setQuery({ term: typed === "x" ? "x|hit" : "hit" });
        const hit = (col: number, at: number, label: string, width = 3) =>
          vi.waitFor(() => {
            checkCell(col, at, width);
            expect([count(), spoken()]).toEqual([label, label]);
          });
        const hitRow = wraps ? line + 1 : line;
        const hitWidth = typed === "x" ? 1 : 3;
        const hitColumn = (column + cells - hitWidth) % terminal.cols;
        await hit(hitColumn, hitRow, "1 of 2", hitWidth);
        await userEvent.keyboard("{F3}");
        await hit(0, hitRow + 1, "2 of 2");
        await userEvent.keyboard("{Enter}");
        await hit(hitColumn, hitRow, "1 of 2", hitWidth);
        find.close();
      };
      await check(row, x);
      // The completed line now reflows from the prefix that survived clipping.
      terminal.resize(40, 12);
      // The wide glyph left the clipped cursor cell unused.
      if (printed === 0 && wide) return check(0, cols - 1);
      const offset = beforeEnter ? row * cols + x : prefix + 2;
      if (wide && offset === 39) return check(1, 0);
      await check(Math.floor(offset / 40), offset % 40);
    },
  );

  it.each([
    { prefix: 38, typed: "echo hit" },
    { prefix: 37, typed: "界echo hit" },
  ])(
    "keeps the first wrapped cell of $typed after only the prompt trims",
    async ({ prefix, typed }) => {
      const { terminal, find, show, check, expired } = await promptBlock(
        "p".repeat(prefix),
        8,
        4,
        typed,
      );
      await show("z\r\n".repeat(8));
      await check();
      await show("z\r\n");
      const buffer = terminal.buffer.active;
      expect(buffer.getLine(0)?.translateToString(true)).toBe(typed);
      await check();
      find.setQuery({ term: "^z$" });
      await vi.waitFor(() => expect(find.state.spoken).toBe("No results"));
      terminal.resize(20, 12);
      await check();
      await show("z\r\n".repeat(terminal.rows + 4 - buffer.baseY - buffer.cursorY));
      expect(buffer.getLine(0)?.translateToString(true)).toBe("x".repeat(20));
      await expired();
    },
  );

  it.each([6, 7, 8])(
    "keeps the second h when reflow trims a prompt with %i trailing rows",
    async (lines) => {
      const { terminal, find, show } = await promptBlock("p".repeat(39), 8, 4);
      const drawn = vi.spyOn(terminal, "registerDecoration");
      const active = getComputedStyle(terminal.element!)
        .getPropertyValue("--terminal-find-active")
        .trim();
      const column = () =>
        drawn.mock.calls.find(([d]) => !d.marker.isDisposed && d.backgroundColor === active)?.[0].x;
      find.setQuery({ term: "h" });
      await vi.waitFor(() => expect(find.state.spoken).toBe("1 of 2"), FIRST_REPLY);
      await userEvent.keyboard("{F3}");
      expect(column()).toBe(6);
      await show("z\r\n".repeat(lines));
      terminal.scrollToTop();
      terminal.resize(20, 8);
      await vi.waitFor(() => expect(column()).toBe(6));
      expect(find.state.index).toBe(1);
      await userEvent.keyboard("{F3}");
      expect(column()).toBe(3);
      expect(find.state.index).toBe(0);
    },
  );

  it.each([
    { length: 38, lines: 8, wide: false, row: 0, first: "echo hit" },
    { length: 38, lines: 8, wide: true, row: 0, first: " echo hit" },
    { length: 39, lines: 6, wide: false, row: 2, first: "p".repeat(20) },
    { length: 39, lines: 7, wide: false, row: 1, first: "p".repeat(19) + "$" },
    { length: 39, lines: 8, wide: false, row: 0, first: " echo hit" },
    { length: 69, lines: 8, wide: false, row: 0, first: "p".repeat(9) + "$ echo hit" },
    { length: 69, lines: 9, wide: false, row: -1, first: "x".repeat(20) },
    // Losing the start of the command must expire the block even if its tail survives.
    { length: 35, lines: 8, wide: false, row: -1, first: "o hit" },
    { length: 39, lines: 7, wide: true, row: 1, first: "界" + "p".repeat(18) },
    { length: 39, lines: 8, wide: true, row: 0, first: "$ echo hit" },
  ])(
    "tracks Find and Copy when the resize itself trims the prompt ($length cells, $lines lines, wide $wide)",
    async ({ length, lines, row, wide, first }) => {
      // A wide glyph straddling the new edge leaves one unused cell in a trimmed row.
      const prefix = wide ? "p".repeat(19) + "界" + "p".repeat(length - 21) : "p".repeat(length);
      const { terminal, show, check, expired } = await promptBlock(prefix, 8, 4);
      await show("z\r\n".repeat(lines));
      await check();
      // Keep eight rows throughout. Growing first would give reflow room to avoid the trim.
      terminal.resize(20, 8);
      const buffer = terminal.buffer.active;
      const text = Array.from({ length: buffer.length }, (_, i) =>
        buffer.getLine(i)?.translateToString(true),
      );
      expect(text.findIndex((line) => line?.includes("echo hit"))).toBe(row);
      expect(text[0]).toBe(first);
      const verify = row < 0 ? expired : check;
      await verify();
      terminal.resize(40, 8);
      await verify();
    },
  );

  it.each([
    { length: 29, shrinkFirst: true, trim: 1 },
    { length: 29, shrinkFirst: false, trim: 1 },
    { length: 38, shrinkFirst: true, trim: 1 },
    { length: 39, shrinkFirst: true, trim: 1 },
    { length: 39, shrinkFirst: false, trim: 1 },
    { length: 69, shrinkFirst: false, trim: 0 },
    { length: 69, shrinkFirst: false, trim: 1 },
  ])(
    "keeps Find and Copy on the command after trimming a prompt ($length, shrink first $shrinkFirst, trim $trim)",
    async ({ length, shrinkFirst, trim }) => {
      const rows = length === 69 ? 8 : 12;
      const scrollback = length === 69 ? 4 : 6;
      const { terminal, show, check, expired } = await promptBlock(
        "p".repeat(length),
        rows,
        scrollback,
      );
      if (shrinkFirst) terminal.resize(20, rows);
      await check();
      const buffer = terminal.buffer.active;
      const fill = () => terminal.rows + scrollback - 1 - buffer.baseY - buffer.cursorY;
      const lines = (length === 69 ? 8 : fill()) + trim;
      await show("z\r\n".repeat(lines));
      expect(buffer.baseY).toBe(scrollback);
      if (length === 29 && !shrinkFirst) {
        // At 40 columns the first row still contains the command.
        terminal.resize(20, rows + 4);
        terminal.resize(40, rows + 4);
        await expired();
        return;
      }
      expect(buffer.getLine(0)?.isWrapped).toBe(trim === 1);
      if (!shrinkFirst) {
        terminal.resize(40, rows + 4);
        terminal.resize(20, rows + 4);
      }
      await check();
      terminal.resize(40, terminal.rows);
      await check();
      // Only trimming the command itself should take the block away.
      const commandRow = Math.floor((length + 2 - trim * (shrinkFirst ? 20 : 40)) / 40);
      expect(buffer.getLine(commandRow)?.translateToString(true)).toContain("echo hit");
      await show("z\r\n".repeat(fill() + commandRow + 1));
      await expired();
    },
  );

  it("offers no command to search in without the shell's marks", async () => {
    const { controller, show, field, button } = await pane();
    await show("hit\r\n");
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    expect(button("In this command")?.getAttribute("aria-disabled")).toBe("true");
    button("In this command")?.click();
    expect(controller.find.state.scoped).toBe(false);
  });

  it("searches the whole terminal again once the block it searched is gone", async () => {
    const { controller, show, field, count, button } = await pane();
    await show(command("echo one", "hit\r\n"));
    await show("hit outside\r\n");
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("hit");
    button("In this command")?.click();
    await vi.waitFor(() => expect(count()).toBe("1 of 1"), FIRST_REPLY);
    // Clearing the screen takes the blocks on it.
    await show("\u001b[H\u001b[2Jhit\r\n");
    await vi.waitFor(() => expect(controller.find.state.scoped).toBe(false));
    expect(count()).toBe("1 of 1");
    expect(button("In this command")?.getAttribute("aria-pressed")).toBe("false");
  });

  it("decorates only the matches on screen, and follows a scroll", async () => {
    const { controller, show, field, count } = await pane();
    await show(Array.from({ length: 300 }, (_, line) => `hit ${line}`).join("\r\n"));
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("hit");
    const rows = controller.terminal.rows;
    const buffer = controller.terminal.buffer.active;
    // The current match is the first one in view: line 300 − rows.
    await vi.waitFor(() => expect(count()).toBe(`${301 - rows} of 300`), FIRST_REPLY);
    expect(buffer.viewportY).toBe(300 - rows);
    expect(controller.find.held).toBe(rows);
    controller.terminal.scrollToTop();
    await vi.waitFor(() => expect(buffer.viewportY).toBe(0));
    await vi.waitFor(() => expect(controller.find.held).toBe(rows));
    // A step goes on from the current match, and scrolls it a third down the view.
    await userEvent.keyboard("{Shift>}{Enter}{/Shift}");
    expect(count()).toBe(`${300 - rows} of 300`);
    expect(buffer.viewportY).toBe(299 - rows - Math.floor(rows / 3));
    expect(controller.find.held).toBe(rows);
  });

  it("finds new output while open and keeps the current match", async () => {
    const { controller, show, field, count } = await pane();
    await show("hit a\r\nhit b\r\n");
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("hit{Enter}");
    await vi.waitFor(() => expect(count()).toBe("2 of 2"), FIRST_REPLY);
    await show("hit c\r\n");
    await vi.waitFor(() => expect(count()).toBe("2 of 3"));
  });

  it("searches a full-screen program's screen, without commands to search in", async () => {
    const { controller, show, field, count, button } = await pane();
    await show(command("vim", "hit below\r\n"));
    await show("\u001b[?1049h\u001b[Hhit on the other screen");
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("hit");
    await vi.waitFor(() => expect(count()).toBe("1 of 1"), FIRST_REPLY);
    expect(button("In this command")?.getAttribute("aria-disabled")).toBe("true");
    await show("\u001b[?1049l");
    await vi.waitFor(() => expect(count()).toBe("1 of 1"));
    expect(controller.find.state.scoped).toBe(false);
  });
});

describe("the find bar's keys and focus", () => {
  it("closes on Escape and steps on F3 from its buttons, where Enter presses the button", async () => {
    const { controller, show, bar, field, count, button } = await pane();
    await show("hit a\r\nhit b\r\nhit c\r\n");
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("hit");
    await vi.waitFor(() => expect(count()).toBe("1 of 3"), FIRST_REPLY);
    button("Match case")?.focus();
    await userEvent.keyboard("{F3}");
    expect(count()).toBe("2 of 3");
    // Enter presses the button, which finds again from the view: not a step to 3.
    await userEvent.keyboard("{Enter}");
    expect(button("Match case")?.getAttribute("aria-pressed")).toBe("true");
    await vi.waitFor(() => expect(count()).toBe("1 of 3"));
    await userEvent.keyboard("{Escape}");
    await vi.waitFor(() => expect(bar()).toBeNull());
    expect(document.activeElement?.closest(".xterm")).not.toBeNull();
  });

  it("leaves Enter and Escape to an input method while it composes", async () => {
    const { controller, show, bar, field, count } = await pane();
    await show("hit a\r\nhit b\r\n");
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("hit");
    await vi.waitFor(() => expect(count()).toBe("1 of 2"), FIRST_REPLY);
    const press = (key: string, init: KeyboardEventInit = {}) =>
      field()?.dispatchEvent(
        new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true, ...init }),
      );
    for (const init of [{ isComposing: true }, { keyCode: 229 }]) {
      press("Enter", init);
      press("Escape", init);
    }
    expect(controller.find.state).toMatchObject({ open: true, index: 0 });
    // Once the composition ends, the same keys are the bar's.
    press("Enter");
    expect(controller.find.state.index).toBe(1);
    press("Escape");
    expect(controller.find.state.open).toBe(false);
    await vi.waitFor(() => expect(bar()).toBeNull());
  });

  it("does not take the focus when shown again with its tab, and draws its matches again", async () => {
    const { controller, show, field, screen } = await pane();
    await show("hit\r\n");
    controller.openFind();
    await vi.waitFor(() => expect(document.activeElement).toBe(field()));
    await userEvent.keyboard("hit");
    await vi.waitFor(() => expect(controller.find.held).toBe(1), FIRST_REPLY);
    controller.focus();
    // The tab goes out of view and back: the pane unmounts, the controller detaches.
    await screen.rerender(<div />);
    expect(screen.container.querySelector(".tm-find")).toBeNull();
    await screen.rerender(<TerminalView controller={controller} className="h-[400px] w-[700px]" />);
    await vi.waitFor(() => expect(screen.container.querySelector(".tm-find")).not.toBeNull());
    await vi.waitFor(() => expect(controller.find.held).toBe(1));
    expect(document.activeElement?.closest(".tm-find")).toBeNull();
  });

  it("stops a pattern that backtracks without end, and the page goes on meanwhile", async () => {
    const { controller, show, field, count } = await pane();
    const words = "error while loading shared libraries libssl so cannot open shared object file";
    await show(`${words.repeat(3)}:\r\n`);
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    controller.find.setQuery({ regex: true });
    controller.find.setQuery({ term: String.raw`(\w+\s?)+$` });
    // The page's timers still run on time while the worker is stuck.
    const started = performance.now();
    await new Promise((resolve) => setTimeout(resolve, 300));
    expect(performance.now() - started).toBeLessThan(600);
    await vi.waitFor(() => expect(count()).toBe("Pattern too slow"), AFTER_DEADLINE);
    expect(field()?.getAttribute("aria-describedby")).toBe(
      field()?.parentElement?.querySelector(".tm-find-count")?.id,
    );
    // A pattern that is fine runs in a new worker.
    controller.find.setQuery({ term: "libssl" });
    await vi.waitFor(() => expect(count()).toBe("1 of 3"), FIRST_REPLY);
  });

  it("names the problem with a pattern from the field, and dims what cannot be used", async () => {
    const { controller, field, count, button } = await pane();
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    button("Regular expression")?.click();
    await userEvent.keyboard("(");
    await vi.waitFor(() => expect(count()).toBe("Not a valid regular expression"));
    const described = field()?.getAttribute("aria-describedby");
    expect(described && document.getElementById(described)?.textContent).toBe(count());
    expect(getComputedStyle(button("Next match")!).opacity).toBe("0.5");
  });

  it("finds a selection as it reads in regular-expression mode", async () => {
    const { controller, show, field, count, button } = await pane();
    await show("cost $5.00 (net)\r\n");
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    button("Regular expression")?.click();
    controller.closeFind();
    controller.terminal.select(5, 0, 11);
    controller.openFind();
    await vi.waitFor(() => expect(count()).toBe("1 of 1"), FIRST_REPLY);
    expect(field()?.value).toBe(String.raw`\$5\.00 \(net\)`);
  });

  it("reveals a match left of Find under a sticky command header on open and F3", async () => {
    const { controller, screen, show, bar, count } = await pane("h-[400px] w-[1160px]");
    await settled(controller);
    const { terminal, find } = controller;
    const buffer = terminal.buffer.active;
    const row = terminal.rows + 1;
    await show(
      command(
        "tail log",
        "before\r\n".repeat(terminal.rows) + "needle\r\n" + "after\r\n".repeat(terminal.rows),
      ),
    );
    const header = () => screen.container.querySelector(".tm-block-sticky");
    const grid = screen.container.querySelector(".xterm-screen")!;
    const cover = async () => {
      terminal.scrollToLine(row);
      await vi.waitFor(() => expect(header()).not.toBeNull());
      expect(buffer.viewportY).toBe(row);
      expect(buffer.getLine(row)?.translateToString(true)).toBe("needle");
    };
    const clear = async (wait?: typeof FIRST_REPLY) => {
      await vi.waitFor(() => {
        expect(count()).toBe("1 of 1");
        expect(find.held).toBe(1);
        const cell = controller.cellSize();
        const { left, top } = grid.getBoundingClientRect();
        expect(left + cell.width * 6).toBeLessThan(bar()!.getBoundingClientRect().left);
        expect(top + (row - buffer.viewportY) * cell.height).toBeGreaterThanOrEqual(
          header()!.getBoundingClientRect().bottom,
        );
        expect(row - buffer.viewportY).toBeLessThan(terminal.rows);
      }, wait);
    };
    await cover();
    find.open("needle");
    await clear(FIRST_REPLY);
    await cover();
    await userEvent.keyboard("{F3}");
    await clear();
  });

  it("moves to the bottom off a match on the first row that no scroll can reveal", async () => {
    const { controller, screen, show, bar, field, count } = await pane();
    await settled(controller);
    // The only match, at the top right of a terminal without scrollback.
    await show(`\u001b[1;${controller.terminal.cols - 3}Hhit\u001b[3;1H`);
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("hit");
    await vi.waitFor(() => expect(count()).toBe("1 of 1"), FIRST_REPLY);
    expect(bar()?.getAttribute("data-dodge")).toBe("true");
    const area = screen.container.querySelector(".tm-terminal-view")!.getBoundingClientRect();
    expect(bar()!.getBoundingClientRect().top).toBeGreaterThan(area.top + area.height / 2);
    // A term with no match there: back at the top.
    await userEvent.keyboard("{Backspace}{Backspace}{Backspace}none");
    await vi.waitFor(() => expect(count()).toBe("No results"));
    expect(bar()?.getAttribute("data-dodge")).toBe("false");
  });

  it("stays inside a narrow split pane", async () => {
    const sessions = new FakeSessions();
    const controller = new TerminalController(sessions, { spec: SSH });
    controllers.push(controller);
    const screen = await render(
      <section data-pane-id="p1" className="relative">
        <div data-pane-controls>
          <button type="button">Close pane</button>
        </div>
        <TerminalView controller={controller} className="h-[300px] w-[240px]" />
      </section>,
    );
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    controller.openFind();
    const found = await vi.waitFor(() => {
      const element = screen.container.querySelector<HTMLElement>(".tm-find");
      expect(element).not.toBeNull();
      return element!;
    });
    const area = screen.container.querySelector(".tm-terminal-view")!.getBoundingClientRect();
    for (const element of [found, ...found.children]) {
      const box = element.getBoundingClientRect();
      if (box.width === 0) continue;
      expect(box.left).toBeGreaterThanOrEqual(area.left);
      expect(box.right).toBeLessThanOrEqual(area.right);
    }
  });

  it("sits below a broadcasting pane's badge", async () => {
    const sessions = new FakeSessions();
    const controller = new TerminalController(sessions, { spec: SSH });
    controllers.push(controller);
    const screen = await render(
      <section data-pane-id="p1" data-broadcast="true" className="relative">
        <span data-testid="broadcast-badge" className="absolute top-2 right-3 z-10">
          Broadcast
        </span>
        <TerminalView controller={controller} className="h-[400px] w-[700px]" />
      </section>,
    );
    await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
    controller.openFind();
    const found = await vi.waitFor(() => {
      const element = screen.container.querySelector<HTMLElement>(".tm-find");
      expect(element).not.toBeNull();
      return element!;
    });
    const badge = screen.container.querySelector('[data-testid="broadcast-badge"]')!;
    expect(found.getBoundingClientRect().top).toBeGreaterThanOrEqual(
      badge.getBoundingClientRect().bottom,
    );
  });

  it("draws its matches again in the new theme's colours", async () => {
    const { controller, show, field } = await pane();
    await show("hit\r\n");
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("hit");
    await vi.waitFor(() => expect(controller.find.held).toBe(1), FIRST_REPLY);
    const drawn = vi.spyOn(controller.terminal, "registerDecoration");
    const root = document.documentElement;
    root.style.setProperty("--terminal-find-active", "#123456");
    try {
      controller.refreshTheme();
      expect(drawn.mock.calls.map(([options]) => options.backgroundColor)).toEqual(["#123456"]);
    } finally {
      root.style.removeProperty("--terminal-find-active");
    }
  });

  it("keeps what was typed when finding again from the bar, and takes a selection from the terminal", async () => {
    const { controller, show, field } = await pane();
    await show("hit other\r\n");
    controller.terminal.select(0, 0, 3);
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    expect(controller.find.state.term).toBe("hit");
    await vi.waitFor(() => expect(document.activeElement).toBe(field()));
    await userEvent.keyboard("{Control>}a{/Control}zzz");
    expect(controller.find.state.term).toBe("zzz");
    // Find again, from the bar: what was typed stays.
    controller.openFind();
    expect(controller.find.state.term).toBe("zzz");
    // From the terminal, its selection is the term again.
    controller.terminal.focus();
    controller.openFind();
    expect(controller.find.state.term).toBe("hit");
  });

  it("sits below the REC badge, and below both badges on a broadcasting pane", async () => {
    for (const broadcasting of [false, true]) {
      const sessions = new FakeSessions();
      const controller = new TerminalController(sessions, { spec: SSH });
      controllers.push(controller);
      // oxlint-disable-next-line no-await-in-loop -- one pane at a time
      const screen = await render(
        <section data-pane-id="p1" data-broadcast={broadcasting} className="relative">
          <div data-pane-controls className="absolute right-0 top-0">
            <button type="button">Close</button>
          </div>
          <TerminalView controller={controller} className="h-[400px] w-[700px]" />
        </section>,
      );
      // oxlint-disable-next-line no-await-in-loop -- one pane at a time
      await vi.waitFor(() => expect(controller.status.kind).toBe("running"));
      controller.setRecording(recording);
      controller.openFind();
      // oxlint-disable-next-line no-await-in-loop -- one pane at a time
      const [found, rec] = await vi.waitFor(() => {
        const bar = screen.container.querySelector<HTMLElement>(".tm-find");
        const badge = screen.container.querySelector<HTMLElement>(
          '[data-testid="recording-status"]',
        );
        expect(bar).not.toBeNull();
        expect(badge).not.toBeNull();
        return [bar!, badge!];
      });
      expect(found.getBoundingClientRect().top).toBeGreaterThanOrEqual(
        rec.getBoundingClientRect().bottom,
      );
      const view = found.parentElement!;
      view.style.width = "260px";
      view.style.height = "120px";
      controller.find.setQuery({ term: "query" });
      // oxlint-disable-next-line no-await-in-loop -- one pane at a time
      await vi.waitFor(() => expect(controller.find.state.spoken).toBe("No results"), FIRST_REPLY);
      // oxlint-disable-next-line no-await-in-loop -- one pane at a time
      await vi.waitFor(() => {
        const box = found.getBoundingClientRect();
        expect(box.top).toBeGreaterThanOrEqual(rec.getBoundingClientRect().bottom);
        expect(box.bottom).toBeLessThanOrEqual(view.getBoundingClientRect().bottom);
      });
      // oxlint-disable-next-line no-await-in-loop -- one pane at a time
      await screen.unmount();
    }
  });

  it("stops finding while its pane is out of sight, and finds again when it shows", async () => {
    const { controller, show, field, count } = await pane();
    await show("hit\r\n");
    controller.openFind();
    await vi.waitFor(() => expect(field()).not.toBeNull());
    await userEvent.keyboard("hit");
    await vi.waitFor(() => expect(count()).toBe("1 of 1"), FIRST_REPLY);
    controller.setUnseen(true);
    expect(controller.find.held).toBe(0);
    await show("hit again\r\n");
    await new Promise((resolve) => setTimeout(resolve, 300));
    expect(controller.find.state.count).toBe(1);
    controller.setUnseen(false);
    await vi.waitFor(() => expect(controller.find.state.count).toBe(2));
    expect(controller.find.held).toBe(2);
  });
});
