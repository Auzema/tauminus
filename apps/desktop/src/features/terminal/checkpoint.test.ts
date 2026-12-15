// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Unicode11Addon } from "@xterm/addon-unicode11";
import { Terminal } from "@xterm/headless";
import { expect, it } from "vitest";
import dense from "../../../../../ci/fixtures/terminal/dense-palette-checkpoint.json";
import inputModes from "../../../../../ci/fixtures/terminal/input-modes-checkpoint.json";
import checkpoint from "../../../../../ci/fixtures/terminal/combining-checkpoint.json";
import reverseWrap from "../../../../../ci/fixtures/terminal/reverse-wrap-checkpoints.json";
import editors from "../../../../../ci/fixtures/terminal/large-editor-checkpoints.json";
import sparse from "../../../../../ci/fixtures/terminal/sparse-resize-checkpoint.json";
import { sameScreen } from "./screen-compare.ts";

function terminal(): Terminal {
  const term = new Terminal({ cols: 80, rows: 24, allowProposedApi: true });
  term.loadAddon(new Unicode11Addon());
  term.unicode.activeVersion = "11";
  return term;
}

const write = (term: Terminal, data: string) => new Promise<void>((done) => term.write(data, done));

function viewport(term: Terminal) {
  const buffer = term.buffer.active;
  return {
    grid: [term.cols, term.rows],
    buffer: buffer.type,
    cursor: [buffer.cursorX, buffer.cursorY],
    modes: term.modes,
    rows: Array.from({ length: term.rows }, (_row, y) => {
      const line = buffer.getLine(buffer.baseY + y)!;
      return [
        line.isWrapped,
        Array.from({ length: term.cols }, (_, x) => {
          const cell = line.getCell(x)!;
          return [cell.getChars(), cell.getWidth(), cell.getFgColor(), cell.getBgColor()];
        }),
      ];
    }),
  };
}

it.each(reverseWrap.stages.map((_, index) => index))(
  "restores reverse-wrap checkpoint %i and follows the next write in xterm",
  async (index) => {
    const live = terminal();
    const returning = terminal();
    try {
      for (const term of [live, returning]) term.resize(reverseWrap.cols, reverseWrap.rows);
      const history = reverseWrap.stages.slice(0, index + 1).map((stage) => stage.output);
      await write(live, history.join(""));
      await write(returning, reverseWrap.stages[index]!.checkpoint);
      expect(viewport(returning)).toEqual(viewport(live));
      const next = reverseWrap.stages[index + 1]?.output ?? "\b+NEXT";
      await Promise.all([live, returning].map((term) => write(term, next)));
      expect(viewport(returning)).toEqual(viewport(live));
    } finally {
      live.dispose();
      returning.dispose();
    }
  },
);

function screen(term: Terminal) {
  const buffer = term.buffer.active;
  const line = buffer.getLine(0)!;
  const cells = Array.from({ length: term.cols }, (_, col) => {
    const cell = line.getCell(col)!;
    return [cell.getChars(), cell.getWidth()];
  });
  return [buffer.type, buffer.cursorX, buffer.cursorY, cells];
}

it("recovers sparse cells on both sides of a resize inside a cursor address", async () => {
  const live = terminal();
  const returning = terminal();
  try {
    await write(live, sparse.before + "\r".repeat(65_537) + sparse.beforeResize);
    live.resize(sparse.cols, sparse.rows);
    await write(live, sparse.afterResize);
    returning.resize(sparse.cols, sparse.rows);
    await write(returning, sparse.checkpoint);
    expect(sameScreen(live, returning)).toBe(true);
    expect(returning.modes).toEqual(live.modes);
    expect(returning.modes.bracketedPasteMode).toBe(true);
    expect(returning.buffer.active.cursorY).toBe(299);
    expect(returning.buffer.active.getLine(0)?.translateToString(true)).toBe("BEFORE");
    expect(returning.buffer.active.getLine(299)?.getCell(395)?.getChars()).toBe("A");
    expect(returning.buffer.active.getLine(299)?.getCell(394)?.getChars()).toBe("");
    await Promise.all([live, returning].map((view) => write(view, sparse.next)));
    expect(sameScreen(live, returning)).toBe(true);
    expect(returning.buffer.active.getLine(299)?.getCell(80)?.getChars()).toBe("l");
    expect(returning.buffer.active.cursorX).toBe(84);
  } finally {
    live.dispose();
    returning.dispose();
  }
});

it("returns to 250,000 alternating cells and wraps the next write on the original grid", async () => {
  const live = terminal();
  const returning = terminal();
  try {
    for (const term of [live, returning]) term.resize(dense.cols, dense.rows);
    await Promise.all([
      write(live, dense.pair.repeat(dense.pairs)),
      write(returning, dense.pair.repeat(dense.paintPairs) + dense.paintTail),
    ]);
    expect(sameScreen(live, returning)).toBe(true);
    const restored = returning.buffer.active;
    expect([restored.cursorX, restored.cursorY]).toEqual([2000, 124]);
    expect(restored.getLine(124)?.translateToString(true)).toBe("ab".repeat(1000));
    const cell = restored.getNullCell();
    for (let row = 0; row < dense.rows; row++) {
      const line = restored.getLine(row)!;
      expect(line.isWrapped).toBe(row > 0 && row <= 124);
      if (row >= 125) {
        for (let col = 0; col < dense.cols; col++) {
          line.getCell(col, cell);
          if (cell.getChars() !== "" || cell.getWidth() !== 1 || !cell.isAttributeDefault())
            throw new Error("Expected an untouched cell at " + col + "," + row);
        }
      }
    }
    await Promise.all([live, returning].map((term) => write(term, dense.following)));
    expect(sameScreen(live, returning)).toBe(true);
    expect([restored.cursorX, restored.cursorY]).toEqual([1, 125]);
    expect(restored.getLine(125)?.isWrapped).toBe(true);
    expect(restored.getLine(126)?.isWrapped).toBe(false);
    expect(restored.getLine(124)?.getCell(1999)?.getChars()).toBe("b\u0301");
    expect(restored.getLine(125)?.getCell(0)?.getChars()).toBe("Z");
  } finally {
    live.dispose();
    returning.dispose();
  }
}, 60_000);

it.each(editors)(
  "rejoins the editor at $cols ? $rows and returns to its shell",
  async (fixture) => {
    const live = terminal();
    const restored = terminal();
    const compare = () => {
      expect(sameScreen(live, restored)).toBe(true);
      expect(restored.modes).toEqual(live.modes);
      const a = live.buffer.active;
      const b = restored.buffer.active;
      const cellA = a.getNullCell();
      const cellB = b.getNullCell();
      for (let y = 0; y < fixture.rows; y++) {
        const rowA = a.getLine(a.baseY + y)!;
        const rowB = b.getLine(b.baseY + y)!;
        expect(rowB.isWrapped).toBe(rowA.isWrapped);
        for (let x = 0; x < fixture.cols; x++) {
          const expected = rowA.getCell(x, cellA)!.getChars();
          const actual = rowB.getCell(x, cellB)!.getChars();
          if (actual !== expected)
            throw new Error(
              "Expected " +
                JSON.stringify(expected) +
                " at " +
                x +
                "," +
                y +
                ", received " +
                JSON.stringify(actual),
            );
        }
      }
    };
    try {
      await write(live, fixture.before + "\r".repeat(65_537));
      for (const view of [live, restored]) view.resize(fixture.cols, fixture.rows);
      await Promise.all([write(live, fixture.editor), write(restored, fixture.checkpoint)]);
      compare();
      const editor = restored.buffer.active;
      expect([editor.type, editor.cursorX, editor.cursorY]).toEqual(["alternate", 2, 1]);
      expect(editor.getLine(0)!.translateToString(true)).toBe("EDITOR");
      const middle = editor.getLine(fixture.rows / 2 - 1)!;
      expect(middle.getCell(fixture.cols / 2 - 1)!.getChars()).toBe("\u754c\u0301");
      expect(middle.getCell(fixture.cols / 2)!.getWidth()).toBe(0);
      expect(
        editor
          .getLine(fixture.rows - 1)!
          .translateToString(true)
          .trimStart(),
      ).toBe("STATUS");
      expect(
        editor
          .getLine(fixture.rows - 1)!
          .getCell(fixture.cols - 7)!
          .getChars(),
      ).toBe("");
      expect(restored.modes).toMatchObject({
        sendFocusMode: true,
        bracketedPasteMode: true,
        applicationCursorKeysMode: true,
      });
      await Promise.all([live, restored].map((view) => write(view, fixture.next)));
      compare();
      expect(editor.getLine(1)!.getCell(2)!.getChars()).toBe("X");
      expect(editor.getLine(1)!.getCell(3)!.getChars()).toBe(" ");
      await Promise.all([live, restored].map((view) => write(view, fixture.leave)));
      compare();
      const shell = restored.buffer.active;
      expect([shell.type, shell.cursorX, shell.cursorY]).toEqual(["normal", 7, 0]);
      expect(shell.getLine(0)!.translateToString(true)).toBe("SHELL!!");
    } finally {
      live.dispose();
      restored.dispose();
    }
  },
  60_000,
);

it("restores the host checkpoint with the same combining cells and next write as live xterm", async () => {
  const live = terminal();
  const restored = terminal();
  try {
    await write(live, "e\u0301P\x1b[?1049h\x1b[H界\u0301");
    await write(restored, checkpoint);
    expect(screen(restored)).toEqual(screen(live));
    await Promise.all([live, restored].map((term) => write(term, "\u0300X\u0300Z")));
    expect(screen(restored)).toEqual(screen(live));
    await Promise.all([live, restored].map((term) => write(term, "\x1b[?1049l!")));
    expect(screen(restored)).toEqual(screen(live));
  } finally {
    live.dispose();
    restored.dispose();
  }
});

it("restores paste, focus and mouse modes before the next write in xterm", async () => {
  const live = terminal();
  const restored = terminal();
  try {
    await write(live, inputModes.output);
    await write(restored, inputModes.checkpoint);
    await Promise.all(
      [live, restored].map(async (term) => {
        expect(term.modes).toMatchObject({
          bracketedPasteMode: true,
          mouseTrackingMode: "vt200",
          sendFocusMode: true,
        });
        const replies: string[] = [];
        const subscription = term.onData((data) => replies.push(data));
        await write(term, "\x1b[?1006$p\x08!");
        subscription.dispose();
        expect(replies.join("")).toBe("\x1b[?1006;1$y");
        expect(term.buffer.active.getLine(0)?.translateToString(true)).toBe("read!");
      }),
    );
    expect(screen(restored)).toEqual(screen(live));
    await Promise.all(
      [live, restored].map(async (term) => {
        await write(term, "\x1b[?9;1016;1004;2004l");
        expect(term.modes).toMatchObject({
          bracketedPasteMode: false,
          mouseTrackingMode: "none",
          sendFocusMode: false,
        });
      }),
    );
  } finally {
    live.dispose();
    restored.dispose();
  }
});
