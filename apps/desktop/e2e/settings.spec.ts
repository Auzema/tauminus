// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";

test("opens from Ctrl+comma, the app menu and the palette, one dialog each time", async ({
  page,
}) => {
  await page.goto("/");
  await expect(page.getByRole("tab").first()).toBeVisible();
  const dialog = page.getByRole("dialog", { name: "Settings" });

  await page.keyboard.press("Control+,");
  await expect(dialog).toBeVisible();
  // A second press while it is open does not stack another dialog.
  await page.keyboard.press("Control+,");
  await expect(page.getByRole("dialog")).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  await page.getByRole("button", { name: "tauminus" }).click();
  await page.getByRole("menuitem", { name: "Settings" }).click();
  await expect(dialog).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  await page.keyboard.press("Control+Shift+P");
  const input = page.getByPlaceholder("Type a command");
  await input.fill("Settings");
  await input.press("Enter");
  await expect(dialog).toBeVisible();
  await expect(page.getByRole("dialog")).toHaveCount(1);
});

test("a theme chosen in Settings applies, survives a reload and reaches the store", async ({
  page,
}) => {
  await page.goto("/");
  await expect(page.getByRole("tab").first()).toBeVisible();
  await page.keyboard.press("Control+,");
  await page.getByRole("button", { name: "Theme" }).click();
  await page.getByRole("option", { name: "Dark" }).click();
  await expect(page.locator("html")).toHaveClass(/dark/);
  await page.getByRole("button", { name: "Density" }).click();
  await page.getByRole("option", { name: "Compact" }).click();
  await expect(page.locator("html")).toHaveAttribute("data-density", "compact");
  await page.reload();
  await expect(page.getByRole("tab").first()).toBeVisible();
  await expect(page.locator("html")).toHaveClass(/dark/);
  await expect(page.locator("html")).toHaveAttribute("data-density", "compact");
  // The page keeps no `tauminus.theme` key; the store holds the value.
  expect(await page.evaluate(() => window.localStorage.getItem("tauminus.theme"))).toBeNull();
  await page.keyboard.press("Control+,");
  await page.getByRole("button", { name: "Theme" }).click();
  await page.getByRole("option", { name: "System" }).click();
  await expect(page.locator("html")).not.toHaveClass(/dark/);
});

test("the interface font chosen in Settings reaches the page and its buttons", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByRole("tab").first()).toBeVisible();
  await page.keyboard.press("Control+,");
  await page.getByRole("button", { name: "Interface font" }).click();
  await page.getByRole("option", { name: /Segoe UI/ }).click();
  const families = await page.evaluate(() => [
    getComputedStyle(document.body).fontFamily,
    getComputedStyle(document.querySelectorAll("button")[0] ?? document.body).fontFamily,
  ]);
  for (const family of families) expect(family).toContain("Segoe UI");
});

test("the sidebar footer opens Settings", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByRole("tab").first()).toBeVisible();
  await page
    .getByRole("complementary", { name: "Hosts" })
    .locator("xpath=..")
    .getByRole("button", { name: "Settings" })
    .click();
  await expect(page.getByRole("dialog", { name: "Settings" })).toBeVisible();
  await expect(page.getByRole("dialog")).toHaveCount(1);
  await expect(page.getByRole("searchbox", { name: "Search all settings" })).toBeFocused();
});
