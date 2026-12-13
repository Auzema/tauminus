// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Terminal } from "@xterm/xterm";
import { expect, test } from "vitest";
import { optimizeWebKitScrollback } from "./webkit-scrollback.ts";

async function refresh(terminal: Terminal) {
  const rendered = new Promise<void>((resolve) => {
    const subscription = terminal.onRender(() => {
      subscription.dispose();
      resolve();
    });
  });
  terminal.refresh(0, terminal.rows - 1);
  await rendered;
}

test("an inactive cursor retains its DOM until its displayed cells or cursor state change", async () => {
  const terminal = new Terminal({ cols: 42, rows: 18, scrollback: 10_000 });
  const host = document.createElement("div");
  document.body.append(host);
  try {
    terminal.open(host);
    optimizeWebKitScrollback(terminal);
    terminal.focus();
    terminal.blur();
    const write = async (data: string) => {
      await new Promise<void>((resolve) => terminal.write(data, resolve));
      await refresh(terminal);
    };
    await write("y\r\n".repeat(120) + "\x1b[?25h");
    const cursor = () => host.querySelector(".xterm-rows .xterm-cursor");
    const original = cursor();
    expect(original).not.toBeNull();
    await write("y\r\n".repeat(42));
    expect(cursor()).toBe(original);
    await write("\x1b[?25l");
    expect(cursor()).toBeNull();
    await write("\x1b[?25h\x1b[3C");
    expect(cursor()).not.toBeNull();
    expect(cursor()).not.toBe(original);
    terminal.options.cursorInactiveStyle = "underline";
    await refresh(terminal);
    expect(cursor()?.classList.contains("xterm-cursor-underline")).toBe(true);
    terminal.options.cursorStyle = "bar";
    terminal.focus();
    await refresh(terminal);
    expect(cursor()?.classList.contains("xterm-cursor-bar")).toBe(true);
  } finally {
    terminal.dispose();
    host.remove();
  }
});
