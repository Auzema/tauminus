// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Finding text in a terminal pane, against the fake shell. `integrate`
// makes its prompts carry OSC 133 marks, so its commands form blocks.

import { type Page, expect, test } from "@playwright/test";

import { frame } from "./pages/index.ts";
import { terminalFind } from "./pages/terminal-find.ts";

const screen = (page: Page) => frame(page).focusedScreen;

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await frame(page).ready();
});

test("finds in the terminal, steps through the matches, and gives the keys back on Escape", async ({
  page,
}) => {
  const find = terminalFind(page);
  await frame(page).run("echo needle one");
  await frame(page).run("echo needle two");
  await expect(screen(page)).toContainText("needle two");
  await find.open();
  await expect(find.field).toBeFocused();
  await find.field.fill("needle");
  // Each command line and each output line.
  await expect(find.count).toHaveText(/^\d of 4$/u);
  const first = await find.count.textContent();
  await page.keyboard.press("Enter");
  await expect(find.count).not.toHaveText(first ?? "");
  await find.button("Match case").click();
  // Keep the pointer off the toggle while waiting for the search. A visible
  // tooltip would take the first Escape.
  await find.field.hover();
  await expect(page.getByRole("tooltip")).toHaveCount(0);
  await expect(find.button("Match case")).toHaveAttribute("aria-pressed", "true");
  await expect(find.field).toBeFocused();
  await find.field.fill("NEEDLE");
  await expect(find.count).toHaveText("No results");
  await expect(find.said).toHaveText("No results");
  // The scrollback's Clear key is the field's here: the shell keeps its lines.
  await page.keyboard.press(process.platform === "darwin" ? "Meta+K" : "Control+Shift+K");
  await expect(screen(page)).toContainText("needle two");
  await page.keyboard.press("Escape");
  await expect(find.bar).toHaveCount(0);
  await expect(frame(page).terminalInput).toBeFocused();
});

test("Escape dismisses the Match case tooltip before closing Find", async ({ page }) => {
  const find = terminalFind(page);
  await find.open();
  await expect(find.field).toBeFocused();
  await find.button("Match case").hover();
  const tip = page.getByRole("tooltip");
  await expect(tip).toHaveText("Match case");
  await expect(tip).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(tip).toHaveCount(0);
  await expect(find.field).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(find.bar).toHaveCount(0);
  await expect(frame(page).terminalInput).toBeFocused();
});

test("searches only the last command's output and line when asked", async ({ page }) => {
  const find = terminalFind(page);
  await frame(page).run("integrate");
  await frame(page).run("echo hay");
  await frame(page).run("echo hay again");
  await expect(screen(page)).toContainText("hay again");
  await find.open();
  await find.field.fill("hay");
  await expect(find.count).toHaveText(/ of 4$/u);
  await find.button("In this command").click();
  await expect(find.button("In this command")).toHaveAttribute("aria-pressed", "true");
  await expect(find.count).toHaveText(/ of 2$/u);
});
