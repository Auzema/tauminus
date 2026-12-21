// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { frame, settings } from "./pages/index.ts";

test("Settings and keyboard zoom share one value without changing terminal text size", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  const prefs = settings(page);
  await prefs.open();
  const field = prefs.dialog.getByRole("spinbutton", { name: "Application zoom" });
  const increase = prefs.dialog.getByRole("button", { name: "Increase Application zoom" });
  const factor = () => page.evaluate(() => getComputedStyle(document.documentElement).zoom);
  await expect(field).toHaveValue("100");
  await increase.focus();
  await page.keyboard.press("Control+Shift+Equal");
  await expect(field).toHaveValue("110");
  await expect.poll(factor).toBe("1.1");
  await page.keyboard.press("Control+Minus");
  await expect(field).toHaveValue("100");
  await field.fill("120");
  await field.press("Enter");
  await expect.poll(factor).toBe("1.2");
  await page.reload();
  await expect.poll(factor).toBe("1.2");
  await expect(page.locator(".terminal-host .xterm-rows").first()).toHaveCSS("font-size", "13px");
  await page.keyboard.press("Control+0");
  await expect.poll(factor).toBe("1");
  await prefs.open();
  await expect(field).toHaveValue("100");
});
