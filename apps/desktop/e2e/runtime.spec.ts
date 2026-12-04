// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Persistent tmux sessions as tabs, against the fake in `src/ipc/fake-runtime.ts`.
// The fake host holds `build` (two windows of one pane each: control mode),
// `logs` (a split window: tmux's own client) and `ops` (six windows: a window
// bar), and answers an attach only for the key and witness it holds.

import { type Page, expect, test } from "@playwright/test";
import { dialogs, frame, palette as palettePage } from "./pages/index.ts";

declare global {
  interface Window {
    tauminusFakeRuntime?: { restartAll(): void; commands(): string[] };
  }
}

const tabs = (page: Page) => frame(page).tabs;
const panes = (page: Page) => page.locator("section[data-pane-id]");

/** A saved host with a terminal open on it, which brings its link up and scans it. */
async function connected(page: Page): Promise<void> {
  await frame(page).addHostButton.click();
  const editor = dialogs(page).named("New host");
  await editor.getByLabel("Name").fill("work box");
  await editor.getByLabel("Address").fill("reconnect.test");
  await editor.getByRole("button", { name: "Save" }).click();
  await expect(editor).toHaveCount(0);
  await frame(page).connectHost("work box");
  await expect(frame(page).focusedScreen).toContainText("Welcome to reconnect.test");
}

/** Attaches a session the scan found, from the palette; waits for the scan to list it. */
async function attach(page: Page, name: string): Promise<void> {
  const search = palettePage(page);
  await expect(async () => {
    await page.keyboard.press("Control+Shift+P");
    await search.input.fill(`Attach tmux session ${name}`);
    await expect(search.options.first()).toContainText(`Attach tmux session ${name}`, {
      timeout: 500,
    });
  }).toPass({ timeout: 10_000 });
  await search.input.press("Enter");
}

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).focusedScreen).toContainText("$");
  await connected(page);
});

test("a session of two windows is one tab with a pane for each window", async ({ page }) => {
  const before = await tabs(page).count();
  await attach(page, "build");
  await expect(tabs(page)).toHaveCount(before + 1);
  await expect(panes(page)).toHaveCount(2);
  await expect(page.getByText("window 0: editor")).toBeVisible();
  await expect(page.getByText("window 1: shell")).toBeVisible();
  // The tab carries the runtime mark, and no window bar shows for so few windows.
  await expect(page.getByRole("img", { name: "tmux session on work box" })).toBeVisible();
  await expect(page.getByTestId("window-bar")).toHaveCount(0);
});

test("a session of six windows shows the window bar, and switching keeps each window's output", async ({
  page,
}) => {
  await attach(page, "ops");
  await expect(panes(page)).toHaveCount(1);
  const bar = page.getByRole("tablist", { name: "tmux windows in work box" });
  await expect(bar).toBeVisible();
  await expect(bar).toContainText("6 windows");
  await expect(bar.getByRole("tab", { selected: true })).toContainText("editor");
  await expect(page.getByText("window 0: editor")).toBeVisible();
  await frame(page).terminalInput.focus();
  await page.keyboard.type("echo kept-in-editor\r");
  await expect(frame(page).focusedScreen).toContainText("kept-in-editor");
  await bar.getByRole("tab", { name: /3 build/u }).click();
  await expect(bar.getByRole("tab", { selected: true })).toContainText("build");
  await expect(page.getByText("window 3: build")).toBeVisible();
  await expect(panes(page)).toHaveCount(1);
  await bar.getByRole("tab", { name: /0 editor/u }).click();
  await expect(frame(page).focusedScreen).toContainText("kept-in-editor");
});

test("a session with a split window uses tmux's own client and shows no window bar", async ({
  page,
}) => {
  await attach(page, "logs");
  await expect(panes(page)).toHaveCount(1);
  await expect(frame(page).focusedScreen).toContainText("[logs]");
  await expect(page.getByTestId("window-bar")).toHaveCount(0);
});

test("attaching a key that is open selects its tab and opens no second client", async ({
  page,
}) => {
  await attach(page, "build");
  await expect(panes(page)).toHaveCount(2);
  const count = await tabs(page).count();
  await tabs(page).first().click();
  await attach(page, "build");
  await expect(tabs(page)).toHaveCount(count);
  await expect(panes(page)).toHaveCount(2);
  const commands = await page.evaluate(() => window.tauminusFakeRuntime?.commands() ?? []);
  expect(commands.filter((c) => c === "attach $0")).toHaveLength(1);
});

test("a server that restarted keeps the tab with the cause and offers a new session", async ({
  page,
}) => {
  await attach(page, "logs");
  await expect(frame(page).focusedScreen).toContainText("[logs]");
  // Close the tab (it detaches), and the server restarts while the app is away.
  await page.keyboard.press("Control+Shift+P");
  await palettePage(page).input.fill("Detach from tmux");
  await palettePage(page).input.press("Enter");
  await page.evaluate(() => window.tauminusFakeRuntime?.restartAll());
  const before = await tabs(page).count();
  await attach(page, "logs");
  await expect(page.getByRole("heading", { name: /This session is gone from/u })).toBeVisible();
  await expect(tabs(page)).toHaveCount(before + 1);
  await page.getByRole("button", { name: "New session" }).click();
  await expect(tabs(page)).toHaveCount(before + 2);
  const commands = await page.evaluate(() => window.tauminusFakeRuntime?.commands() ?? []);
  expect(commands.filter((c) => c.startsWith("create"))).toHaveLength(1);
});

test("a plain terminal shows no runtime mark and records that it ends with its connection", async ({
  page,
}) => {
  const plain = tabs(page).filter({ hasText: "work box" }).first();
  await expect(plain).toHaveAttribute("data-lifecycle", "connection");
  await expect(plain).toHaveAttribute("data-lifecycle-label", "Ends with its connection");
  await expect(page.getByRole("img", { name: /tmux session on/u })).toHaveCount(0);
});
