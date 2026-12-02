// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Status dots: a hidden tab marks output that arrived while it was hidden,
// and showing it clears the mark.

import { expect, test } from "@playwright/test";
import { frame, palette as palettePage } from "./pages/index.ts";

test("a hidden tab shows a dot for new output until it is shown", async ({ page }) => {
  await page.goto("/");
  const first = frame(page).tabs.first();
  await expect(frame(page).screens.first()).toContainText("$");
  await page.keyboard.type("later built");
  await page.keyboard.press("Enter");
  await frame(page).newTabButton.click();
  await expect(frame(page).tabs).toHaveCount(2);

  await expect(first.getByTestId("activity-dot")).toHaveAttribute("title", "New output");
  await expect(frame(page).tabs.nth(1).getByTestId("activity-dot")).toHaveCount(0);

  await first.click();
  await expect(first.getByTestId("activity-dot")).toHaveCount(0);
});

test("a pane split after the tab opened marks it too", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).screens.first()).toContainText("$");
  await page.keyboard.press("Control+Shift+P");
  await palettePage(page).input.fill("Split pane right");
  await palettePage(page).input.press("Enter");
  await expect(frame(page).panes).toHaveCount(2);
  await expect(frame(page).screens.nth(1)).toContainText("$");
  await page.keyboard.type("later done");
  await page.keyboard.press("Enter");
  await frame(page).newTabButton.click();
  await expect(frame(page).tabs.first().getByTestId("activity-dot")).toHaveAttribute(
    "title",
    "New output",
  );
});
