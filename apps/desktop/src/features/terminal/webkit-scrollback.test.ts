// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { SerializeAddon } from "@xterm/addon-serialize";
import { Terminal as HeadlessTerminal } from "@xterm/headless";
import { expect, test } from "vitest";
import { optimizeWebKitScrollback } from "./webkit-scrollback.ts";

function write(output: string) {
  return (terminal: HeadlessTerminal) =>
    new Promise<void>((resolve) => terminal.write(output, resolve));
}

test("a shared scrollback preserves wrapped cells, styles and scrollback across reflow", async () => {
  const pair = Array.from({ length: 2 }, () => {
    const terminal = new HeadlessTerminal({
      cols: 28,
      rows: 8,
      scrollback: 170,
      allowProposedApi: true,
    });
    const serialize = new SerializeAddon();
    terminal.loadAddon(serialize);
    return { terminal, serialize };
  });
  const [control, candidate] = pair;
  optimizeWebKitScrollback(candidate!.terminal);

  function snapshot({ terminal, serialize }: (typeof pair)[number]) {
    const buffer = terminal.buffer.active;
    return {
      length: buffer.length,
      viewport: buffer.viewportY,
      type: buffer.type,
      screen: serialize.serialize(),
    };
  }

  async function apply(action: (terminal: HeadlessTerminal) => void | Promise<void>) {
    await Promise.all(pair.map(({ terminal }) => Promise.resolve(action(terminal))));
    expect(snapshot(candidate!)).toEqual(snapshot(control!));
  }

  try {
    await apply(write("same completed line\r\n".repeat(240)));
    const core: unknown = Reflect.get(candidate!.terminal, "_core");
    if (typeof core !== "object" || core === null) throw new Error("Missing xterm core");
    const filter: unknown = Reflect.get(core, "_scrollEventFilter");
    if (typeof filter !== "function") throw new Error("Missing WebKit scroll event filter");
    const offerScroll = (): unknown =>
      Reflect.apply(filter, core, [candidate!.terminal.buffer.active.viewportY]);
    expect(offerScroll()).toBe(true);
    expect(offerScroll()).toBe(false);
    await apply((terminal) => terminal.scrollLines(-75));
    expect(offerScroll()).toBe(true);
    expect(offerScroll()).toBe(true);
    await apply(write("same completed line\r\n".repeat(50)));
    await apply(write("\u001b[31mred 界 e\u0301\u001b[0m\r\n".repeat(45)));
    await apply(write("wrap ".repeat(120) + "\r\n"));
    await apply((terminal) => terminal.resize(16, 13));
    await apply((terminal) => terminal.resize(43, 6));
    await apply(write("\u001b[?1049h" + "alternate\r\n".repeat(50)));
    await apply(write("\u001b[?1049l"));
    await apply(write("\u001b[3J" + "new history\r\n".repeat(48)));
  } finally {
    for (const { terminal } of pair) terminal.dispose();
  }
});

test("erasing one row preserves the wrap flags of matching history rows", async () => {
  const options = { cols: 8, rows: 3, scrollback: 30, allowProposedApi: true };
  const control = new HeadlessTerminal(options);
  const candidate = new HeadlessTerminal(options);
  optimizeWebKitScrollback(candidate);
  try {
    const terminals = [control, candidate];
    await Promise.all(terminals.map(write("a".repeat(80) + "\u001b[1;8H\u001b[1J")));
    const [expected, actual] = terminals.map((terminal) => {
      const buffer = terminal.buffer.active;
      return Array.from({ length: buffer.length }, (_, i) => buffer.getLine(i)?.isWrapped);
    });
    expect(control.buffer.active.getLine(1)?.isWrapped).toBe(false);
    expect(control.buffer.active.getLine(2)?.isWrapped).toBe(true);
    expect(actual).toEqual(expected);
  } finally {
    control.dispose();
    candidate.dispose();
  }
});

const historySnapshot = (terminal: HeadlessTerminal) =>
  Array.from({ length: terminal.buffer.active.length }, (_, i) => {
    const line = terminal.buffer.active.getLine(i)!;
    return [line.translateToString(true), line.isWrapped];
  });

/* oxlint-disable eslint/no-underscore-dangle -- inspect xterm row backing stores in the allocation regression. */
test("full repeated history retains independent wrap flags and reuses the live rows", async () => {
  const options = { cols: 13, rows: 4, scrollback: 10_000, allowProposedApi: true };
  const control = new HeadlessTerminal(options);
  const candidate = new HeadlessTerminal(options);
  optimizeWebKitScrollback(candidate);
  const terminals = [control, candidate];
  type PhysicalRow = {
    _data: Uint32Array;
    _combined: object;
    _extendedAttrs: object;
    isWrapped: boolean;
  };
  // The allocation assertion inspects the same pinned xterm 6 buffer as the production hook.
  // oxlint-disable-next-line typescript/no-unsafe-type-assertion
  const core = Reflect.get(candidate, "_core") as {
    _bufferService: { buffer: { lines: { get(index: number): PhysicalRow } } };
  };
  const row = (index: number) => core._bufferService.buffer.lines.get(index);
  const live = () =>
    Array.from({ length: options.rows }, (_, i) => row(candidate.buffer.active.baseY + i));
  const writeBoth = (data: string) => Promise.all(terminals.map(write(data)));
  const fullRow = "1234567890123";
  // Identical cells on either side of a soft wrap, then a hard line break.
  const pairOfRows = fullRow + fullRow + "\r\n";
  try {
    await writeBoth(pairOfRows.repeat(20));
    const liveBefore = new Set(live());
    await writeBoth(pairOfRows.repeat(5_040));
    expect(candidate.buffer.active.baseY).toBe(10_000);
    expect(candidate.buffer.active.length).toBe(control.buffer.active.length);
    expect(live().every((entry) => liveBefore.has(entry))).toBe(true);
    const headers = Array.from({ length: 10_000 }, (_, i) => row(i));
    expect(new Set(headers).size).toBe(10_000);
    expect(new Set(headers.map((header) => header.isWrapped))).toEqual(new Set([false, true]));
    expect(new Set(headers.map((header) => header._data)).size).toBe(1);
    expect(new Set(headers.map((header) => header._combined)).size).toBeLessThanOrEqual(2);
    expect(new Set(headers.map((header) => header._extendedAttrs)).size).toBeLessThanOrEqual(2);
    // Once the ring is full, rotate the existing row headers instead of
    // allocating new headers or copying a shared row just to overwrite it.
    const all = new Set([...headers, ...live()]);
    await writeBoth(pairOfRows.repeat(141) + fullRow + "\r\n");
    for (let i = 0; i < candidate.buffer.active.length; i++) {
      expect(all.has(row(i))).toBe(true);
      expect(candidate.buffer.active.getLine(i)?.translateToString(true)).toBe(
        control.buffer.active.getLine(i)?.translateToString(true),
      );
    }
    await writeBoth("wide 界 e\u0301");
    const active = candidate.buffer.active;
    const last = active.getLine(active.baseY + active.cursorY);
    expect(last?.getCell(5)?.getWidth()).toBe(2);
    expect(last?.getCell(8)?.getChars()).toBe("e\u0301");
    await writeBoth("\r\n" + "1234567890123456".repeat(5) + "\x1b[1;13H\x1b[1J");
    expect(active.getLine(active.baseY)?.translateToString(true)).toBe("");
    for (const terminal of terminals) terminal.resize(19, 7);
    for (const terminal of terminals) terminal.resize(8, 4);
    expect(candidate.buffer.active.length).toBe(control.buffer.active.length);
    expect(historySnapshot(candidate)).toEqual(historySnapshot(control));
  } finally {
    for (const terminal of terminals) terminal.dispose();
  }
});

/* oxlint-enable eslint/no-underscore-dangle */

test("a reset installs recycling on the replacement ring and trims the correct markers", async () => {
  const options = { cols: 8, rows: 3, scrollback: 12, allowProposedApi: true };
  const control = new HeadlessTerminal(options);
  const candidate = new HeadlessTerminal(options);
  optimizeWebKitScrollback(candidate);
  const terminals = [control, candidate];
  const writeBoth = (text: string) => Promise.all(terminals.map(write(text)));
  try {
    await writeBoth("a\r\n".repeat(25));
    for (const term of terminals) term.reset();
    await writeBoth("123456789\r\n".repeat(8));
    const marks = terminals.map((term) => term.registerMarker(0));
    await writeBoth("b\r\n".repeat(6));
    expect(marks[1]?.line).toBe(marks[0]?.line);
    expect(marks[1]?.isDisposed).toBe(false);
    expect(historySnapshot(candidate)).toEqual(historySnapshot(control));
    await writeBoth("c\r\n".repeat(20));
    expect(marks.map((mark) => mark?.isDisposed)).toEqual([true, true]);
    expect(historySnapshot(candidate)).toEqual(historySnapshot(control));
  } finally {
    for (const term of terminals) term.dispose();
  }
});

test("wrapping a wide character in a one-row pane preserves the cleared history cell", async () => {
  const options = { cols: 4, rows: 1, scrollback: 8, allowProposedApi: true };
  const control = new HeadlessTerminal(options);
  const candidate = new HeadlessTerminal(options);
  optimizeWebKitScrollback(candidate);
  try {
    await Promise.all([control, candidate].map(write("abcd\r\nabcd\x1b[4G\u754c")));
    expect(historySnapshot(control).slice(0, 2)).toEqual([
      ["abcd", false],
      ["abc", false],
    ]);
    expect(historySnapshot(candidate)).toEqual(historySnapshot(control));
  } finally {
    control.dispose();
    candidate.dispose();
  }
});
