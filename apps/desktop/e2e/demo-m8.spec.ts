// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { frame } from "./pages/index.ts";

test("follow a batch from the status bar, preview the recovered service and leave its tunnel running", async ({
  page,
}) => {
  await page.addInitScript(() => {
    window.tauminusSeed = {
      groups: [],
      hosts: [{ id: "demo-host", label: "demo-host", address: "demo.internal" }],
      projects: [{ host: "demo-host", name: "Demo site", path: "/srv/site" }],
    };
  });
  await page.goto("/", { waitUntil: "domcontentloaded" });
  const ui = frame(page);
  await ui.ready();
  await ui.hostAction("demo-host", "Files");
  const tools = page.getByRole("dialog", { name: "Host tools" });
  const source = tools.getByRole("region", { name: "Source", exact: true });
  const destination = tools.getByRole("region", { name: "Destination", exact: true });
  await destination.getByRole("button", { name: "Connect to browse" }).click();
  // Give the existing 5 MB log the same name as the incoming 1.2 kB notes.
  await destination.getByRole("gridcell", { name: "app.log", exact: true }).click();
  await destination.getByRole("button", { name: "Row actions", exact: true }).click();
  await destination.getByRole("button", { name: "Rename", exact: true }).click();
  await destination.getByRole("textbox", { name: "New name" }).fill("notes.txt");
  await destination.getByRole("button", { name: "Apply", exact: true }).click();
  const destinationRow = (name: string) =>
    destination.getByRole("row").filter({ has: page.getByRole("gridcell", { name, exact: true }) });
  const existingNotes = destinationRow("notes.txt");
  await expect(existingNotes.getByRole("gridcell", { name: "5.0 MB", exact: true })).toBeVisible();
  const host = await destination
    .getByRole("button", { name: "Destination host", exact: true })
    .getAttribute("data-value");
  expect(host).toBeTruthy();
  await page.clock.install();
  await page.clock.pauseAt(new Date(await page.evaluate(() => Date.now() + 1000)));

  const queue = tools.getByRole("button", { name: /^Transfers / });
  const copy = tools.getByRole("button", { name: "Copy selected to Destination" });
  await source.getByRole("row").filter({ hasText: "notes.txt" }).click();
  await copy.click();
  const conflict = page.getByRole("dialog", { name: "Resolve name conflicts" });
  await conflict.getByRole("radio", { name: "Keep both", exact: true }).check();
  await conflict.getByRole("button", { name: "Continue", exact: true }).click();
  await expect(queue).toHaveAttribute("aria-expanded", "false");
  await source.getByRole("row").filter({ hasText: "photos" }).click();
  await copy.click();
  await expect(queue).toHaveAttribute("aria-expanded", "false");
  await tools.getByRole("button", { name: "Close", exact: true }).click();
  const work = ui.statusBar.getByRole("button", { name: /^\d+ transfers?$/ });
  await work.click();
  await expect(queue).toHaveAttribute("aria-expanded", "true");
  const list = tools.getByRole("list", { name: "Transfers" });
  await expect(list.getByText("notes (1).txt", { exact: true })).toBeVisible();
  await expect(list.getByText("cat.jpg", { exact: true })).toBeVisible();
  await page.clock.runFor(2500);
  await expect(work).toHaveCount(0);
  // Opening Transfers from the status bar starts a new browser on This computer.
  await destination.getByRole("button", { name: "Destination host", exact: true }).click();
  await page.locator(`[role="option"][data-value="${host}"]`).click();
  await destination.getByRole("button", { name: "Connect to browse" }).click();
  await expect(destination.getByRole("textbox", { name: "Destination path" })).toHaveValue(
    "/home/ops",
  );
  const copiedNotes = destinationRow("notes (1).txt");
  await expect(copiedNotes.getByRole("gridcell", { name: "1.2 kB", exact: true })).toBeVisible();
  await expect(existingNotes.getByRole("gridcell", { name: "5.0 MB", exact: true })).toBeVisible();

  await tools.getByRole("button", { name: "Tunnels", exact: true }).click();
  await tools.getByRole("button", { name: "Target host", exact: true }).click();
  await page.getByRole("option", { name: /^demo-host/u }).click();
  await tools.getByRole("button", { name: "New", exact: true }).click();
  const form = tools.getByRole("form", { name: "New tunnel" });
  await form.getByLabel(/^Name/).fill("down");
  await form.getByRole("button", { name: "Project", exact: true }).click();
  await page.getByRole("option", { name: "Demo site", exact: true }).click();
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
  await card.getByRole("button", { name: "More actions for down" }).click();
  await card.getByRole("button", { name: "Check service" }).click();
  await expect(card.getByText("Service answering")).toBeVisible();
  await expect(card.getByText("No reply from the service")).toHaveCount(0);
  await expect(card.getByText("Running", { exact: true })).toBeVisible();

  await page.clock.resume();
  await card.getByRole("button", { name: "Open preview" }).click();
  const preview = page.getByRole("region", { name: "Web preview for Demo site" });
  const address = preview.getByRole("textbox", { name: "Preview address" });
  await expect(address).toHaveValue(/^http:\/\/127\.0\.0\.1:\d+\/$/u);
  await address.fill("/index.html");
  await address.press("Enter");
  await expect(address).toHaveValue(/^http:\/\/127\.0\.0\.1:\d+\/index\.html$/u);
  await expect(preview.getByLabel("Isolated preview view")).toBeInViewport();
  await page.getByRole("button", { name: "Close Web preview", exact: true }).click();
  await expect(preview).toHaveCount(0);
  await ui.statusBar.getByRole("button", { name: "1 tunnel" }).click();
  await expect(card.getByText("Running", { exact: true })).toBeVisible();
  await expect(card.getByText("0 tabs", { exact: true })).toBeVisible();
});
