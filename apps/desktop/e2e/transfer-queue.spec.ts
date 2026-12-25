// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { frame } from "./pages/index.ts";

test("the status bar reopens running SFTP work and reveals the completed destination", async ({
  page,
}) => {
  await page.clock.install();
  await page.goto("/");
  const ui = frame(page);
  await ui.addHost({ name: "db", address: "db.internal" });
  // Dismiss the saved-host notice before the frozen transfer clock can keep it over Resume.
  const saved = page.getByRole("region", { name: "Notifications" }).getByRole("status");
  await expect(saved).toContainText("Saved db");
  await saved.getByRole("button", { name: "Dismiss" }).click();
  await ui.hostAction("db", "Files");
  const tools = page.getByRole("dialog", { name: "Host tools" });
  const source = tools.getByRole("region", { name: "Source", exact: true });
  const dest = tools.getByRole("region", { name: "Destination", exact: true });
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await expect(dest.getByText("app.log", { exact: true })).toBeVisible();
  const hostPicker = dest.getByRole("button", { name: "Destination host", exact: true });
  const destinationHost = await hostPicker.getAttribute("data-value");
  expect(destinationHost).toBeTruthy();
  await page.clock.pauseAt(new Date(await page.evaluate(() => Date.now() + 1000)));
  const summary = tools.getByRole("button", { name: /^Transfers / });
  const copy = tools.getByRole("button", { name: "Copy selected to Destination" });
  await expect(summary).toHaveText(/No running transfers/u);
  await source.getByRole("row").filter({ hasText: "notes.txt" }).click();
  await copy.click();
  await expect(summary).toHaveAttribute("aria-expanded", "false");
  await expect(summary).toContainText("1 transfer, 0%");
  await summary.click();
  await source.getByRole("row").filter({ hasText: "photos" }).click();
  await copy.click();
  await expect(summary).toHaveAttribute("aria-expanded", "true");
  const list = tools.getByRole("list", { name: "Transfers" });
  await expect(list.getByText("cat.jpg", { exact: true })).toBeVisible();
  await summary.focus();
  await page.keyboard.press("Space");
  await expect(summary).toHaveAttribute("aria-expanded", "false");
  await page.keyboard.press("Enter");
  await expect(summary).toHaveAttribute("aria-expanded", "true");
  await page.keyboard.press("Tab");
  await expect(tools.getByRole("button", { name: "Cancel all" })).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(list.getByRole("button", { name: "Pause notes.txt" })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(list.getByRole("button", { name: "Resume notes.txt" })).toBeVisible();
  await summary.click();
  await tools.getByRole("button", { name: "Close", exact: true }).click();
  const work = ui.statusBar.getByRole("button", { name: /^\d+ transfers?$/ });
  await expect(tools).toBeHidden();
  await expect(work).toHaveAccessibleName("3 transfers");
  await page.clock.runFor(2500);
  await expect(work).toHaveAccessibleName("1 transfer");
  await expect(tools).toBeHidden();
  await work.click();
  await expect(summary).toHaveAttribute("aria-expanded", "true");
  await expect(list.getByRole("button", { name: "Reveal cat.jpg in destination" })).toBeVisible();
  await summary.click();
  const nav = tools.getByRole("navigation", { name: "Host tools sections" });
  await nav.getByRole("button", { name: "Hosts", exact: true }).click();
  await nav.getByRole("button", { name: "SFTP", exact: true }).click();
  await expect(summary).toHaveAttribute("aria-expanded", "false");
  await summary.click();
  const resume = list.getByRole("button", { name: "Resume notes.txt" });
  await expect(resume).toBeVisible();
  const clear = tools.getByRole("button", { name: "Clear history" });
  await summary.hover();
  const left = await summary.boundingBox();
  const right = await clear.boundingBox();
  expect(left!.x + left!.width).toBe(right!.x);
  expect(left!.y).toBe(right!.y);
  expect(left!.height).toBe(right!.height);
  await expect(summary).toHaveCSS("border-top-right-radius", "0px");
  await expect(clear).toHaveCSS("border-top-left-radius", "0px");
  await clear.click();
  await expect(list.getByText("cat.jpg", { exact: true })).toHaveCount(0);
  await expect(resume).toBeVisible();
  await resume.click();
  await page.clock.runFor(2500);
  await expect(summary).toContainText("No running transfers");
  await expect(work).toHaveCount(0);
  await list.getByRole("button", { name: "Reveal notes.txt in destination" }).click();
  await expect(hostPicker).toHaveAttribute("data-value", destinationHost!);
  const connect = dest.getByRole("button", { name: "Connect to browse" });
  if (await connect.isVisible()) await connect.click();
  await expect(dest.getByRole("row").filter({ hasText: "notes.txt" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await clear.click();
  await expect(tools.getByText("No transfers in history yet.")).toBeVisible();
  await expect(dest.getByRole("row").filter({ hasText: "notes.txt" })).toBeVisible();
});
