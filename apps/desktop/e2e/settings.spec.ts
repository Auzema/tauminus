// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { dialogs, frame, settings } from "./pages/index.ts";

test("opens from Ctrl+comma, the app menu and the palette, one dialog each time", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  const dialog = settings(page).dialog;

  await settings(page).openWithShortcut();
  await expect(dialog).toBeVisible();
  // A second press while it is open does not stack another dialog.
  await settings(page).openWithShortcut();
  await expect(dialogs(page).named()).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  await settings(page).openFromAppMenu();
  await expect(dialog).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  await settings(page).openFromPalette();
  await expect(dialog).toBeVisible();
  await expect(dialogs(page).named()).toHaveCount(1);
});

test("a theme chosen in Settings applies, survives a reload and reaches the store", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).openWithShortcut();
  await settings(page).choose("Theme", "Dark");
  await expect(page.locator("html")).toHaveClass(/dark/);
  await settings(page).choose("Density", "Compact");
  await expect(page.locator("html")).toHaveAttribute("data-density", "compact");
  await page.reload();
  await expect(frame(page).tabs.first()).toBeVisible();
  await expect(page.locator("html")).toHaveClass(/dark/);
  await expect(page.locator("html")).toHaveAttribute("data-density", "compact");
  // The page keeps no `tauminus.theme` key; the store holds the value.
  expect(await page.evaluate(() => window.localStorage.getItem("tauminus.theme"))).toBeNull();
  await settings(page).openWithShortcut();
  await settings(page).choose("Theme", "System");
  await expect(page.locator("html")).not.toHaveClass(/dark/);
});

test("the interface font chosen in Settings reaches the page and its buttons", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).openWithShortcut();
  await settings(page).choose("Interface font", /Segoe UI/);
  const families = await page.evaluate(() => [
    getComputedStyle(document.body).fontFamily,
    getComputedStyle(document.querySelectorAll("button")[0] ?? document.body).fontFamily,
  ]);
  for (const family of families) expect(family).toContain("Segoe UI");
});

test("the sidebar footer opens Settings", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).footerButton.click();
  await expect(settings(page).dialog).toBeVisible();
  await expect(dialogs(page).named()).toHaveCount(1);
  await expect(settings(page).search).toBeFocused();
});
