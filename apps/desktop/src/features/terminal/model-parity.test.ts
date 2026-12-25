// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

import { Unicode11Addon } from "@xterm/addon-unicode11";
import { Terminal } from "@xterm/headless";
import { describe, expect, it } from "vitest";

type Size = [cols: number, rows: number];

interface Screen {
  /** Column and row on the screen; the column is `cols` while a glyph waits to wrap. */
  cursor: [col: number, row: number];
  /** How many of `rows` are above the screen. */
  history: number;
  /** Text without its blank end, `\` after a row the next one continues, and no empty rows at the end. */
  rows: string[];
}

interface Case extends Screen {
  size: Size;
  /** Output, or a new size. */
  ops: (string | Size)[];
}

interface Vectors {
  about: string;
  scrollback: number;
  groups: Record<string, Case[]>;
}

function isVectors(value: unknown): value is Vectors {
  return (
    typeof value === "object" &&
    value !== null &&
    "scrollback" in value &&
    typeof value.scrollback === "number" &&
    "groups" in value &&
    typeof value.groups === "object" &&
    value.groups !== null
  );
}

// The backend answers cursor queries from its own screen model while the user
// looks at xterm.js. `crates/tauminus-app/tests/xterm_parity.rs` holds the
// model to these cases; this file holds the cases to xterm.js. When an xterm.js
// upgrade changes some, rewrite them and follow in the model:
//
//   WRITE_MODEL_VECTORS=1 pnpm exec vitest run --project unit model-parity
const PATH = join(import.meta.dirname, "../../../../../vendor/avt/tests/xterm/vectors.json");
const parsed: unknown = JSON.parse(readFileSync(PATH, "utf8"));
if (!isVectors(parsed)) throw new Error("vectors.json has another shape");
const vectors = parsed;

async function screen(size: Size, ops: Case["ops"]): Promise<Screen> {
  const terminal = new Terminal({
    cols: size[0],
    rows: size[1],
    scrollback: vectors.scrollback,
    allowProposedApi: true,
    logLevel: "off",
  });
  terminal.loadAddon(new Unicode11Addon());
  terminal.unicode.activeVersion = "11";
  try {
    for (const op of ops) {
      if (typeof op === "string") {
        // oxlint-disable-next-line no-await-in-loop -- each write is parsed in order
        await new Promise<void>((resolve) => terminal.write(op, resolve));
      } else {
        terminal.resize(...op);
      }
    }
    const buffer = terminal.buffer.active;
    // The alternate buffer can keep rows above the screen that nothing shows.
    const first = buffer.type === "alternate" ? buffer.baseY : 0;
    const rows: string[] = [];
    for (let y = first; y < buffer.length; y++) {
      const line = buffer.getLine(y);
      let text = "";
      // Cell by cell: `translateToString` leaves out a combining mark that
      // stands alone at the end. A narrower alternate screen keeps the cells
      // it no longer shows.
      for (let x = 0; x < terminal.cols; x++) {
        const cell = line?.getCell(x);
        text += cell?.getChars() || (cell?.getWidth() === 0 ? "" : " ");
      }
      const continues = y + 1 < buffer.length && buffer.getLine(y + 1)?.isWrapped;
      rows.push(text.trimEnd() + (continues ? "\\" : ""));
    }
    while (rows.at(-1) === "") rows.pop();
    return { cursor: [buffer.cursorX, buffer.cursorY], history: buffer.baseY - first, rows };
  } finally {
    terminal.dispose();
  }
}

const groups = Object.entries(vectors.groups);

if (process.env["WRITE_MODEL_VECTORS"]) {
  for (const [, cases] of groups) {
    // oxlint-disable-next-line no-await-in-loop -- one terminal at a time
    for (const item of cases) Object.assign(item, await screen(item.size, item.ops));
  }
  const lines = groups.map(([name, cases]) => {
    const items = cases.map((item) => `      ${JSON.stringify(item)}`);
    return `    ${JSON.stringify(name)}: [\n${items.join(",\n")}\n    ]`;
  });
  const head = `  "about": ${JSON.stringify(vectors.about)},\n  "scrollback": ${vectors.scrollback},\n`;
  writeFileSync(PATH, `{\n${head}  "groups": {\n${lines.join(",\n")}\n  }\n}\n`);
}

describe("the screen model's vectors", () => {
  it.each(groups)("%s: xterm.js still gives these screens", async (_name, cases) => {
    for (const item of cases) {
      const { size, ops } = item;
      // oxlint-disable-next-line no-await-in-loop -- one terminal at a time
      expect({ size, ops, ...(await screen(size, ops)) }).toEqual(item);
    }
  });
});
