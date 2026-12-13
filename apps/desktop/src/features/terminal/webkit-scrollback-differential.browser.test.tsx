// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { SerializeAddon } from "@xterm/addon-serialize";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { expect, test } from "vitest";
import { optimizeWebKitScrollback } from "./webkit-scrollback.ts";

async function compare(run: (stock: Terminal, optimized: Terminal) => Promise<void>) {
  const host = document.createElement("div");
  document.body.append(host);
  const options = { cols: 8, rows: 3, scrollback: 256, allowProposedApi: true };
  const stock = new Terminal(options);
  const optimized = new Terminal(options);
  try {
    for (const terminal of [stock, optimized]) {
      const pane = document.createElement("div");
      host.append(pane);
      terminal.open(pane);
    }
    optimizeWebKitScrollback(optimized);
    await run(stock, optimized);
  } finally {
    stock.dispose();
    optimized.dispose();
    host.remove();
  }
}

function write(terminal: Terminal, text: string) {
  return new Promise<void>((resolve) => terminal.write(text, resolve));
}

function wrapFlags(terminal: Terminal) {
  const buffer = terminal.buffer.active;
  return Array.from({ length: buffer.length }, (_, index) => buffer.getLine(index)?.isWrapped);
}

test("the bundled terminal preserves identical wrapped rows through erase and reflow", async () => {
  await compare(async (stock, optimized) => {
    const stockText = new SerializeAddon();
    const optimizedText = new SerializeAddon();
    stock.loadAddon(stockText);
    optimized.loadAddon(optimizedText);
    const compareHistory = () => {
      expect(optimizedText.serialize()).toBe(stockText.serialize());
      expect(wrapFlags(optimized)).toEqual(wrapFlags(stock));
    };
    let stockScrolls = 0;
    let optimizedScrolls = 0;
    stock.onScroll(() => stockScrolls++);
    optimized.onScroll(() => optimizedScrolls++);
    const terminals = [stock, optimized];
    await Promise.all(terminals.map((term) => write(term, "a".repeat(8 * 384))));
    expect(stock.buffer.active.length).toBe(259);
    // Once the ring fills, the hook in xterm's browser bundle suppresses repeated positions.
    expect(optimizedScrolls).toBeLessThan(stockScrolls);
    expect(stock.buffer.active.getLine(1)?.isWrapped).toBe(true);
    compareHistory();

    await Promise.all(terminals.map((term) => write(term, "\x1b[1;8H\x1b[1J")));
    expect(stock.buffer.active.getLine(1)?.isWrapped).toBe(false);
    expect(stock.buffer.active.getLine(2)?.isWrapped).toBe(true);
    compareHistory();

    for (const term of terminals) term.resize(5, 5);
    compareHistory();
  });
});

function refresh(terminal: Terminal) {
  return new Promise<void>((resolve) => {
    const rendered = terminal.onRender(() => {
      rendered.dispose();
      resolve();
    });
    terminal.refresh(0, terminal.rows - 1);
  });
}

function renderedRows(terminal: Terminal) {
  const rows = terminal.element!.querySelectorAll(".xterm-rows > div");
  return Array.from(rows, (row) =>
    Array.from(row.querySelectorAll("span"), (span) => {
      const style = getComputedStyle(span);
      return {
        text: span.textContent,
        classes: span.className,
        color: style.color,
        background: style.backgroundColor,
      };
    }),
  );
}

test("cached DOM rows match stock after selection, palette and contrast changes", async () => {
  await compare(async (stock, optimized) => {
    const terminals = [stock, optimized];
    for (const term of terminals) {
      term.options.theme = {
        background: "#000000",
        red: "#441100",
        selectionForeground: "#00ffff",
      };
      term.options.minimumContrastRatio = 4.5;
    }
    await Promise.all(terminals.map((term) => write(term, "\x1b[31mansi\x1b[0m\r\n")));
    const compareRows = async () => {
      await Promise.all(terminals.map(refresh));
      const expected = renderedRows(stock);
      expect(renderedRows(optimized)).toEqual(expected);
      return expected;
    };
    const initial = await compareRows();
    expect(
      initial[0]
        ?.map((span) => span.text)
        .join("")
        .trimEnd(),
    ).toBe("ansi");
    const firstSpan = () => optimized.element!.querySelector(".xterm-rows > div > span");
    const cached = firstSpan();
    expect(cached).not.toBeNull();
    await compareRows();
    expect(firstSpan()).toBe(cached);

    for (const term of terminals) term.select(0, 0, 2);
    expect(stock.getSelection()).toBe("an");
    expect(await compareRows()).not.toEqual(initial);
    for (const term of terminals) term.clearSelection();
    expect(await compareRows()).toEqual(initial);

    for (const term of terminals) term.options.theme = { ...term.options.theme, red: "#004400" };
    const themed = await compareRows();
    expect(themed[0]?.[0]?.color).not.toBe(initial[0]?.[0]?.color);
    for (const term of terminals) term.options.minimumContrastRatio = 1;
    const contrast = await compareRows();
    expect(contrast[0]?.[0]?.color).not.toBe(themed[0]?.[0]?.color);
  });
});
