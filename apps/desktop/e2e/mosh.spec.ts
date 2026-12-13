// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// A saved Mosh host: chosen in the editor, explained, and opened against
// the in-memory backend; files still go over SSH.

import { type Page, expect, test } from "@playwright/test";
import { frame } from "./pages/index.ts";

const screen = (page: Page) => frame(page).focusedScreen;

test("a Mosh host opens over Mosh and keeps its files", async ({ page }) => {
  await page.goto("/");
  await expect(screen(page)).toContainText("$");
  await frame(page).addHost({ name: "laptop-db", address: "db.internal" });
  const editor = await frame(page).editHost("laptop-db");
  await editor.getByRole("button", { name: "Protocol", exact: true }).click();
  await page.locator('[role=option][data-value="mosh"]').click();
  // The short note keeps its requirements, UDP ports among them, in its tip.
  const note = editor.getByText("Terminal over Mosh, sign-in over SSH.");
  await expect(note).toHaveAttribute("data-tip", /UDP 60000 to 61000/u);
  await editor.getByRole("button", { name: "Save" }).click();
  await frame(page).closeHostTools();

  const menu = await frame(page).openHostMenu("laptop-db");
  await expect(menu.getByRole("menuitem", { name: "Files", exact: true })).toHaveCount(1);
  await page.keyboard.press("Escape");
  await frame(page).connectHost("laptop-db");
  await expect(screen(page)).toContainText("Connected to laptop-db over Mosh");
  await page.keyboard.type("echo over mosh");
  await page.keyboard.press("Enter");
  await expect(screen(page)).toContainText("over mosh$");

  await expect(
    (await frame(page).editHost("laptop-db")).getByRole("button", {
      name: "Protocol",
      exact: true,
    }),
  ).toHaveAttribute("data-value", "mosh");
});
