// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Unicode11Addon } from "@xterm/addon-unicode11";
import { Terminal } from "@xterm/headless";
import { afterEach, describe, expect, it } from "vitest";

import {
  type FindHit,
  MAX_MATCHES,
  compileQuery,
  countLabel,
  escapeTerm,
  firstEndingFrom,
  searchLines,
} from "./find.ts";
import { LineIndex, linePlaces, runsOf } from "./find-index.ts";
import { type FromFinder, FinderCore, type ToFinder } from "./find-worker-core.ts";

const terminals: Terminal[] = [];
afterEach(() => {
  for (const made of terminals.splice(0)) made.dispose();
});

function terminal(cols: number, rows: number, scrollback = 100): Terminal {
  const term = new Terminal({ cols, rows, allowProposedApi: true, scrollback });
  term.loadAddon(new Unicode11Addon());
  term.unicode.activeVersion = "11";
  terminals.push(term);
  return term;
}

const write = (term: Terminal, text: string) =>
  new Promise<void>((resolve) => term.write(text, resolve));

function pattern(term: string, options: { matchCase?: boolean; regex?: boolean } = {}) {
  const compiled = compileQuery({
    term,
    matchCase: options.matchCase ?? false,
    regex: options.regex ?? false,
  });
  if (!compiled || "error" in compiled) throw new Error(`no pattern for ${term}`);
  return compiled;
}

/** A search's range over every line. */
type Search = Extract<ToFinder, { type: "search" }>;

/** A search of every line, from the first match, holding those around it. */
const EVERYWHERE = {
  from: 0,
  fromAt: 0,
  to: Number.MAX_SAFE_INTEGER,
  toAt: undefined,
  key: { row: 0 },
  around: undefined,
} satisfies Partial<Search>;

/** What the worker finds for a search: it begins, then answers. */
function answer(core: FinderCore, message: Extract<ToFinder, { type: "search" }>) {
  const replies: FromFinder[] = [];
  core.handle(message, (reply) => replies.push(reply));
  expect(replies.map((reply) => reply.type)).toEqual(["started", "found"]);
  const found = replies[1];
  if (found?.type !== "found") throw new Error("no answer");
  return found;
}

/** An index of `term` and the worker's copy of it, as the find keeps them. */
function indexed(term: Terminal) {
  const index = new LineIndex(term);
  const core = new FinderCore();
  core.handle(index.refresh(), () => {});
  const search = (query: string, options = {}, range: Partial<Search> = {}) =>
    answer(core, { type: "search", id: 1, ...pattern(query, options), ...EVERYWHERE, ...range });
  /** A hit's cells, as the page finds them for drawing. */
  const runs = (hit: FindHit) => {
    const line = index.line(hit.line);
    if (!line) throw new Error(`no line at ${hit.line}`);
    const trimmed = index.trimmed() ?? 0;
    const places = linePlaces(term.buffer.active, hit.line - trimmed, line.rows);
    expect(places).toHaveLength(line.length);
    return runsOf(places, hit.start, hit.end);
  };
  return { index, core, search, runs };
}

async function find(text: string, query: string, options = {}, cols = 20, rows = 6) {
  const term = terminal(cols, rows);
  await write(term, text);
  const { search, runs } = indexed(term);
  const found = search(query, options);
  return { ...found, runs: found.hits.map(runs) };
}

describe("compileQuery", () => {
  it("is nothing for an empty term", () => {
    expect(compileQuery({ term: "", matchCase: false, regex: true })).toBeUndefined();
  });

  it("takes a plain term as typed, its pattern characters and dashes included", () => {
    const literal = pattern("a.b*(c)[d]{1}|e/f\\g^$+?-h");
    const regex = new RegExp(literal.source, literal.flags);
    expect(literal.flags).toContain("u");
    expect(regex.test("x a.b*(c)[d]{1}|e/f\\g^$+?-h y")).toBe(true);
    regex.lastIndex = 0;
    expect(regex.test("aXbbc")).toBe(false);
  });

  it("says why a regular expression is not one, without throwing", () => {
    const compiled = compileQuery({ term: "(open", matchCase: false, regex: true });
    expect(compiled).toEqual({ error: expect.any(String) });
  });

  it("takes what only the older syntax allows, such as \\- and a bare {", () => {
    expect(pattern(String.raw`a\-b`, { regex: true }).flags).toBe("gi");
    expect(pattern("a{", { regex: true }).flags).toBe("gi");
    expect(pattern(String.raw`\d+`, { regex: true }).flags).toBe("giu");
  });

  it("ignores case unless asked", () => {
    expect(pattern("error").flags).toBe("giu");
    expect(pattern("error", { matchCase: true }).flags).toBe("gu");
  });

  it("escapes a term so it matches itself", () => {
    const source = escapeTerm("a.b(c)");
    expect(new RegExp(source, "u").test("a.b(c)")).toBe(true);
    expect(new RegExp(source, "u").test("aXb(c)")).toBe(false);
  });
});

describe("searching a terminal's lines", () => {
  it("finds each match in order, with the cells it covers", async () => {
    const found = await find("one two one\r\nthree one", "one");
    expect(found.runs).toEqual([
      [{ row: 0, x: 0, width: 3 }],
      [{ row: 0, x: 8, width: 3 }],
      [{ row: 1, x: 6, width: 3 }],
    ]);
    expect(found.total).toBe(3);
  });

  it("finds a match across a wrapped row as one, in a run per row", async () => {
    const found = await find(`${"x".repeat(8)}needle`, "needle", {}, 10);
    expect(found.hits.map((hit) => [hit.row, hit.lastRow])).toEqual([[0, 1]]);
    expect(found.runs).toEqual([
      [
        { row: 0, x: 8, width: 2 },
        { row: 1, x: 0, width: 4 },
      ],
    ]);
  });

  it("gives a wide character both its cells and counts one outside the BMP once", async () => {
    const found = await find("a漢字b 😀ok", "字b 😀o");
    // 漢 takes cells 1-2, 字 3-4, b 5, space 6, 😀 7-8, o 9.
    expect(found.runs).toEqual([[{ row: 0, x: 3, width: 7 }]]);
  });

  it("reads a wide character that wrapped without the gap it left", async () => {
    const found = await find(`${"x".repeat(9)}漢b`, "x漢b", {}, 10);
    expect(found.runs).toEqual([
      [
        { row: 0, x: 8, width: 1 },
        { row: 1, x: 0, width: 3 },
      ],
    ]);
  });

  it("finds composed and decomposed letters alike", async () => {
    const decomposed = await find("café au lait", "café");
    expect(decomposed.runs).toEqual([[{ row: 0, x: 0, width: 4 }]]);
    const composed = await find("café au lait", "café");
    expect(composed.runs).toEqual([[{ row: 0, x: 0, width: 4 }]]);
  });

  it("reads gaps in a row as spaces, and the cells after them where they are", async () => {
    const found = await find("ab\u001b[10Gcd", "cd");
    expect(found.runs).toEqual([[{ row: 0, x: 9, width: 2 }]]);
  });

  it("matches a regular expression, and skips what matches nothing", async () => {
    const found = await find("id=12 id=345 x", String.raw`\d*`, { regex: true });
    expect(found.runs).toEqual([[{ row: 0, x: 3, width: 2 }], [{ row: 0, x: 9, width: 3 }]]);
    const anchored = await find("ab\r\nab", "^a", { regex: true });
    expect(anchored.hits).toHaveLength(2);
  });

  it("moves past an empty match without splitting a character outside the BMP", async () => {
    const found = await find("😀a😀", "a?", { regex: true });
    expect(found.runs).toEqual([[{ row: 0, x: 2, width: 1 }]]);
  });

  it("looks only at the lines starting on the rows asked", async () => {
    const term = terminal(20, 6);
    await write(term, "hit 0\r\nhit 1\r\nhit 2\r\nhit 3");
    const found = indexed(term).search("hit", {}, { from: 1, to: 2 });
    expect(found.hits.map((hit) => hit.row)).toEqual([1, 2]);
  });

  it("searches from a cell inside a wrapped line to a cell inside a row", async () => {
    const term = terminal(10, 6);
    // A prompt that wraps, its command on the second row, then a row the next prompt shares.
    await write(term, `${"p".repeat(13)}$ hit x\r\nhit$ hit\r\n`);
    const { search } = indexed(term);
    const range = { from: 1, fromAt: 5, to: 2, toAt: 3 };
    expect(search("hit", {}, range).hits.map((hit) => [hit.row, hit.start, hit.end])).toEqual([
      [1, 15, 18],
      [2, 0, 3],
    ]);
    expect(search("p", {}, range).hits).toEqual([]);
    expect(search("hit\\$", { regex: true }, range).hits).toEqual([]);
    // Without an end offset, the last row is searched to its end.
    expect(search("hit", {}, { ...range, toAt: undefined }).hits).toHaveLength(3);
  });

  it("anchors regexes inside the command and hides the previous output from lookbehind", async () => {
    const term = terminal(10, 6);
    await write(term, "ok$ echo later$ next");
    const { search } = indexed(term);
    const range = { from: 0, fromAt: 4, to: 1, toAt: 4 };
    expect(search("^echo later$", { regex: true }, range).hits).toMatchObject([
      { start: 4, end: 14, row: 0, lastRow: 1 },
    ]);
    expect(search("(?<=ok\\$ )echo", { regex: true }, range).hits).toEqual([]);
    expect(search("later(?=\\$)", { regex: true }, range).hits).toEqual([]);
  });

  it("counts every match, and holds the most it may around the row asked", async () => {
    const term = terminal(100, 4, 200);
    // 120 rows of 100 matches each: 12 000 in all.
    await write(term, `${"a".repeat(100)}\r\n`.repeat(120));
    const { search } = indexed(term);
    const top = search("a");
    expect([top.total, top.current, top.before, top.hits.length]).toEqual([
      12_000,
      0,
      0,
      MAX_MATCHES,
    ]);
    expect([top.coversFrom, top.coversTo]).toEqual([0, 99]);
    // Around row 110, as for a view at the bottom: half the most before it, all after.
    const bottom = search("a", {}, { key: { row: 110 }, around: 110 });
    expect([bottom.total, bottom.current, bottom.before]).toEqual([12_000, 11_000, 6000]);
    expect(bottom.hits).toHaveLength(6000);
    expect(bottom.hits.at(-1)).toMatchObject({ row: 119, start: 99 });
    expect(bottom.currentHit).toMatchObject({ row: 110, start: 0 });
    expect([bottom.coversFrom, bottom.coversTo]).toEqual([60, Number.MAX_SAFE_INTEGER]);
    const dense = search("a", {}, { key: { row: 19 }, viewport: { top: 19, bottom: 120 } });
    expect(dense.hits).toHaveLength(MAX_MATCHES);
    expect(dense.visible?.ranges).toHaveLength(101);
    expect(dense.visible?.ranges.at(-1)).toEqual({ line: 119, start: 0, end: 100 });
  });

  it("counts no row as held that a match let go of reaches", () => {
    // Before row 4, room for one: the match on rows 1 and 2 is let go of, and row 3's held.
    const held = [
      { start: 0, breaks: [], text: "ba" },
      { start: 1, breaks: [3], text: "xxba" },
      { start: 3, breaks: [], text: "ba" },
      { start: 4, breaks: [], text: "ba" },
    ];
    const found = searchLines(held, 0, /ba/gu, EVERYWHERE, { row: 4 }, 4, 2);
    expect(found.hits.map((hit) => hit.row)).toEqual([3, 4]);
    expect([found.before, found.coversFrom]).toEqual([2, 3]);
  });

  it("steps from a place past the matches held, round past both ends, holding those around", async () => {
    const term = terminal(100, 4, 200);
    await write(term, `${"a".repeat(100)}\r\n`.repeat(120));
    const { search } = indexed(term);
    const step = (line: number, start: number, after: -1 | 1) => {
      const found = search("a", {}, { key: { line, start, after } });
      expect(found.hits[found.current - found.before]).toEqual(found.currentHit);
      return [found.current, found.currentHit?.row, found.currentHit?.start];
    };
    expect(step(50, 10, 1)).toEqual([5011, 50, 11]);
    expect(step(50, 10, -1)).toEqual([5009, 50, 9]);
    // Past the last, the first; before the first, the last.
    expect(step(119, 99, 1)).toEqual([0, 0, 0]);
    expect(step(0, 0, -1)).toEqual([11_999, 119, 99]);
    // By a row and an offset in its text, as after a trim took the line's first rows.
    const byRow = search("a", {}, { key: { row: 50, at: 10, after: 1 } });
    expect([byRow.current, byRow.currentHit?.at]).toEqual([5011, 11]);
  });
});

/** Every line by its first row and length, as the worker holds it. */
function lines(core: FinderCore): string[] {
  const found = answer(core, {
    type: "search",
    id: 1,
    source: "[^]+",
    flags: "gu",
    ...EVERYWHERE,
  });
  return found.hits.map((hit) => `${hit.line}:${hit.end}`);
}

/**
 * Writes `steps` one by one, keeping an index up as the find does, and
 * says where it differs from one read from scratch, or read more than the
 * rows from the last screen's top again.
 */
async function follows(term: Terminal, steps: readonly string[]): Promise<string[]> {
  const problems: string[] = [];
  const { index, core } = indexed(term);
  for (const [at, step] of steps.entries()) {
    // oxlint-disable-next-line no-await-in-loop -- output lands in order
    await write(term, step);
    const sync = index.refresh();
    core.handle(sync, () => {});
    const fresh = indexed(term);
    const shift = (index.trimmed() ?? 0) - (fresh.index.trimmed() ?? 0);
    const kept = lines(core).join(" ");
    const read = lines(fresh.core)
      .map((entry) => {
        const [line, end] = entry.split(":");
        return `${Number(line) + shift}:${end}`;
      })
      .join(" ");
    if (kept !== read) problems.push(`step ${at}: kept ${kept}, read ${read}`);
    const most = term.rows + step.split("\n").length + 1;
    if (!sync.reset && sync.lines.length > most) {
      problems.push(`step ${at}: read ${sync.lines.length} lines again`);
    }
  }
  return problems;
}

describe("the index", () => {
  it("refreshes only the mutable rows of a wrapped line spanning scrollback", async () => {
    const term = terminal(128, 12, 10_000);
    await write(term, "x".repeat(1_048_573) + "needle");
    const { index, core, search } = indexed(term);
    const hit = { row: 8191, lastRow: 8192, at: 125, start: 1_048_573, end: 1_048_579 };
    expect(search("needle").currentHit).toMatchObject(hit);
    expect(search("(?<=x)nee(?:dle)$", { regex: true }).currentHit).toMatchObject(hit);
    const firstMutable = term.buffer.active.baseY;
    await write(term, "more");
    const sync = index.refresh();
    expect(sync.lines.reduce((total, line) => total + line.text.length, 0)).toBeLessThanOrEqual(
      term.rows * term.cols,
    );
    core.handle(sync, () => {});
    expect(search("needle").currentHit).toMatchObject(hit);
    const boundary = firstMutable * term.cols;
    expect(search("x{4}needlemore$", { regex: true }).currentHit?.start).toBe(1_048_569);
    expect(
      search("x{128}", { regex: true }, { key: { row: firstMutable } }).currentHit?.start,
    ).toBe(boundary);
    expect(lines(core)).toEqual(lines(indexed(term).core));
  });

  it("joins the refreshed tail after a trim splits the same wrapped line", async () => {
    const term = terminal(10, 3, 3);
    await write(term, "x".repeat(27) + "needle" + "y".repeat(25));
    const { index, core, search } = indexed(term);
    await write(term, "\r\nnext");
    const sync = index.refresh();
    expect(sync.dropBefore).toBe(1);
    expect(sync.dropFrom).toBe(3);
    core.handle(sync, () => {});
    expect(search("(?<=x)needle(?=y)", { regex: true }).currentHit).toMatchObject({
      line: 1,
      row: 2,
      lastRow: 3,
      start: 17,
      end: 23,
    });
    expect(search("nee$|^dle", { regex: true }).total).toBe(0);
    expect(index.line(1)).toEqual(indexed(term).index.line(0));
  });

  it("reads only the rows from the last screen's top again as output comes", async () => {
    const term = terminal(20, 5, 1000);
    const problems = await follows(term, [
      "one\r\ntwo\r\n",
      Array.from({ length: 30 }, (_, n) => `line ${n}`).join("\r\n"),
      "\r\nmore\r\n",
    ]);
    expect(problems).toEqual([]);
  });

  it("follows the scrollback as it trims, a wrapped line across the screen's top included", async () => {
    const term = terminal(10, 4, 6);
    const problems = await follows(term, [
      Array.from({ length: 12 }, (_, n) => `row ${n}`).join("\r\n"),
      `\r\n${"w".repeat(25)}`,
      "\r\nmore\r\nand more\r\n",
      Array.from({ length: 9 }, (_, n) => `late ${n}`).join("\r\n"),
    ]);
    expect(problems).toEqual([]);
  });

  it("keeps what is left of a wrapped line when the trim takes its first row", async () => {
    // A full scrollback: 4 rows on screen, 6 above, a two-row line at the very top.
    const term = terminal(10, 4, 6);
    const rows = ["x".repeat(10) + "needle", ...Array.from({ length: 8 }, (_, n) => `row ${n}`)];
    await write(term, rows.join("\r\n"));
    const { index, core } = indexed(term);
    // One more row trims the line's first row; its second, with the needle, stays.
    await write(term, "\r\nlast");
    core.handle(index.refresh(), () => {});
    const found = answer(core, {
      type: "search",
      id: 1,
      ...pattern("needle"),
      ...EVERYWHERE,
    });
    expect(found.hits.map((hit) => [hit.row, hit.start, hit.end])).toEqual([[1, 0, 6]]);
    const fresh = indexed(term);
    expect(lines(core)).toEqual(
      lines(fresh.core).map((entry) => {
        const [line, end] = entry.split(":");
        return `${Number(line) + (index.trimmed() ?? 0)}:${end}`;
      }),
    );
    expect(index.line(1)).toEqual({ rows: 1, length: 6 });
    // A three-row line, trimmed a row at a time, stays as a fresh read takes it.
    const again = terminal(10, 4, 6);
    await write(
      again,
      ["y".repeat(25), ...Array.from({ length: 7 }, (_, n) => `row ${n}`)].join("\r\n"),
    );
    expect(await follows(again, ["\r\none", "\r\ntwo", "\r\nthree"])).toEqual([]);
  });

  it("follows lines rewritten on the screen", async () => {
    const term = terminal(20, 5, 100);
    const problems = await follows(term, [
      "alpha\r\nbeta\r\ngamma",
      "\u001b[2A\rBETA!\u001b[2B",
      "\u001b[H\u001b[2Jfresh",
    ]);
    expect(problems).toEqual([]);
  });

  it("reads everything again after the scrollback is cleared, by escape or by clear()", async () => {
    for (const clear of [
      (term: Terminal) => write(term, "\u001b[3J"),
      // Keeps the markers where they were, in a shorter buffer.
      async (term: Terminal) => term.clear(),
    ]) {
      for (const written of [20, 6]) {
        const term = terminal(20, 4, 100);
        const { index, core } = indexed(term);
        // oxlint-disable-next-line no-await-in-loop -- one terminal at a time
        await write(term, Array.from({ length: written }, (_, n) => `row ${n}`).join("\r\n"));
        core.handle(index.refresh(), () => {});
        // oxlint-disable-next-line no-await-in-loop -- one terminal at a time
        await clear(term);
        const sync = index.refresh();
        expect(sync.reset).toBe(true);
        core.handle(sync, () => {});
        expect(lines(core)).toEqual(lines(indexed(term).core));
      }
    }
  });

  it("reads everything again once invalidated, as after a reset", async () => {
    const term = terminal(20, 4, 100);
    const { index } = indexed(term);
    index.invalidate();
    const sync = index.refresh();
    expect(sync.reset).toBe(true);
  });

  it("reads everything again after a resize", async () => {
    const term = terminal(20, 4, 100);
    await write(term, "x".repeat(30));
    const { index } = indexed(term);
    term.resize(15, 4);
    const sync = index.refresh();
    expect(sync.reset).toBe(true);
  });

  it("lets the worker drop trimmed lines and keep the rest", () => {
    const core = new FinderCore();
    const many = Array.from({ length: 10_000 }, (_, n) => ({ start: n, breaks: [], text: "x" }));
    core.handle({ type: "sync", reset: true, dropBefore: 0, dropFrom: 0, lines: many }, () => {});
    core.handle(
      { type: "sync", reset: false, dropBefore: 9000, dropFrom: 9990, lines: [] },
      () => {},
    );
    expect(core.size).toBe(990);
    expect(lines(core).at(0)).toBe("9000:1");
  });
});

const hit = (line: number, start: number, row = line, lastRow = row): FindHit => ({
  line,
  start,
  end: start + 1,
  row,
  lastRow,
  at: start,
});

describe("hits in order", () => {
  const hits = [hit(1, 0), hit(3, 0), hit(3, 5), hit(5, 0, 5, 7), hit(9, 2)];

  it("finds the first ending on a row or below", () => {
    expect(firstEndingFrom(hits, 6)).toBe(3);
    expect(firstEndingFrom(hits, 8)).toBe(4);
  });
});

describe("countLabel", () => {
  it("says where the bar is and how many there are", () => {
    expect(countLabel(-1, 0)).toBe("No results");
    expect(countLabel(-1, 12)).toBe("12 found");
    expect(countLabel(2, 12)).toBe("3 of 12");
  });
});
