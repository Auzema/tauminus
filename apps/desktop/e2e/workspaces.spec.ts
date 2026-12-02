// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Workspaces: the open tabs and their splits, saved under a name and
// opened again, also after a reload.

import { type Page, expect, test } from "@playwright/test";
import { dialogs, frame, palette as palettePage } from "./pages/index.ts";

async function palette(page: Page, command: string) {
  await palettePage(page).run(command);
}

test("saves the open tabs and opens them again after a reload", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).screens.first()).toContainText("$");
  await palette(page, "Split pane right");
  await palette(page, "New tab");
  await expect(frame(page).tabs).toHaveCount(2);

  await palette(page, "Workspaces: save or open a set of tabs");
  const dialog = dialogs(page).named("Workspaces");
  await dialog.getByLabel("Workspace name").fill("dev");
  await dialog.getByRole("button", { name: "Save tabs" }).click();
  await expect(dialog.getByRole("listitem").filter({ hasText: "dev" })).toContainText(
    "2 tabs, 3 panes",
  );
  await dialog.getByRole("button", { name: "Close" }).click();

  await page.reload();
  await expect(frame(page).tabs).toHaveCount(1);
  await palette(page, "Open workspace: dev");
  await expect(frame(page).tabs).toHaveCount(3);
  await frame(page).tabs.nth(1).click();
  await expect(frame(page).panes).toHaveCount(2);
});
