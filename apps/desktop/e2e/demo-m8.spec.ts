// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { frame } from "./pages/index.ts";

test("follow a batch from the status bar and check a service without restarting its tunnel", async ({
  page,
}) => {
  await page.goto("/", { waitUntil: "domcontentloaded" });
  const ui = frame(page);
  await ui.addHost({ name: "demo-host", address: "demo.internal" });
  await ui.hostAction("demo-host", "Files");
  const tools = page.getByRole("dialog", { name: "Host tools" });
  const source = tools.getByRole("region", { name: "Source", exact: true });
  const destination = tools.getByRole("region", { name: "Destination", exact: true });
  await destination.getByRole("button", { name: "Connect to browse" }).click();
  await expect(destination.getByText("app.log", { exact: true })).toBeVisible();
  const host = await destination.getByRole("combobox").inputValue();
  expect(host).toBeTruthy();
  await page.clock.install();
  await page.clock.pauseAt(new Date(await page.evaluate(() => Date.now() + 1000)));

  const queue = tools.getByRole("button", { name: /^Transfers / });
  const copy = tools.getByRole("button", { name: "Copy selected to Destination" });
  await source.getByRole("row").filter({ hasText: "notes.txt" }).click();
  await copy.click();
  await expect(queue).toHaveAttribute("aria-expanded", "false");
  await source.getByRole("row").filter({ hasText: "photos" }).click();
  await copy.click();
  await expect(queue).toHaveAttribute("aria-expanded", "false");
  await tools.getByRole("button", { name: "Close", exact: true }).click();
  const work = ui.statusBar.getByRole("button", { name: /^\d+ transfers?$/ });
  await work.click();
  await expect(queue).toHaveAttribute("aria-expanded", "true");
  const list = tools.getByRole("list", { name: "Transfers" });
  await expect(list.getByText("notes.txt", { exact: true })).toBeVisible();
  await expect(list.getByText("cat.jpg", { exact: true })).toBeVisible();
  await page.clock.runFor(2500);
  await expect(work).toHaveCount(0);
  await expect(destination.getByRole("row").filter({ hasText: "notes.txt" })).toBeVisible();

  await tools.getByRole("button", { name: "Tunnels", exact: true }).click();
  await tools.getByLabel("Target host").selectOption({ label: "demo-host" });
  await tools.getByRole("button", { name: "New", exact: true }).click();
  const form = tools.getByRole("form", { name: "New tunnel" });
  await form.getByLabel(/^Name/).fill("down");
  await form.getByLabel(/^Listen port/).fill("4310");
  await form.getByLabel(/^Target/).fill("localhost:3000");
  await form.getByRole("button", { name: "Save", exact: true }).click();
  const card = tools.getByRole("listitem", { name: "down", exact: true });
  await card.getByRole("button", { name: "Start", exact: true }).click();
  await expect(card.getByText("Running", { exact: true })).toBeVisible();
  await expect(card.getByText("No reply from the service")).toBeVisible();

  await page.evaluate((id) => {
    const start: unknown = Reflect.get(window, "tauminusTestStartService");
    if (typeof start !== "function") throw new Error("missing service fixture");
    start(id);
  }, host);
  await page.clock.runFor(2500);
  await card.getByText("More", { exact: true }).click();
  await card.getByRole("button", { name: "Check service" }).click();
  await expect(card.getByText("Service answering")).toBeVisible();
  await expect(card.getByText("No reply from the service")).toHaveCount(0);
  await expect(card.getByText("Running", { exact: true })).toBeVisible();
});
