// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Page } from "@playwright/test";
import { frame } from "./pages/index.ts";

const pane = (page: Page, name: string) => page.getByRole("region", { name, exact: true });
const row = (page: Page, name: string, file: string) =>
  pane(page, name).getByRole("row").filter({ hasText: file });
test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await frame(page).addHost({ name: "db", address: "db.internal" });
  await frame(page).hostAction("db", "Files");
  const dest = pane(page, "Destination");
  await expect(dest.getByText("connecting", { exact: true })).toBeVisible();
  await expect(dest.getByText("No listing is cached for this host.")).toBeVisible();
  await dest.getByRole("button", { name: "Connect to browse" }).click();
  await expect(row(page, "Destination", "app.log")).toBeVisible();
});
test("keeps the selected host and tool width through every section and terminal tab", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const tools = page.getByRole("dialog", { name: "Host tools" });
  const target = tools.getByRole("button", { name: "Target host", exact: true });
  const host = await target.getAttribute("data-value");
  expect(host).toBeTruthy();
  const nav = tools.getByRole("navigation", { name: "Host tools sections" });
  // Each click changes the active page before we can check its host identity.
  /* oxlint-disable no-await-in-loop */
  for (const name of ["Hosts", "Keys & vaults", "Tunnels", "Terminal tools"]) {
    await nav.getByRole("button", { name, exact: true }).click();
    await expect(target).toHaveAttribute("data-value", host!);
    await expect(tools).toHaveCSS("width", "980px");
  }
  for (const name of ["Session logs", "History", "Snippets"]) {
    await tools.getByRole("tab", { name, exact: true }).click();
    await expect(target).toHaveAttribute("data-value", host!);
  }
  /* oxlint-enable no-await-in-loop */
  await nav.getByRole("button", { name: "SFTP", exact: true }).click();
  await expect(
    tools.getByRole("button", { name: "Destination host", exact: true }),
  ).toHaveAttribute("data-value", host!);
});

test("keeps file dates and both metadata sort controls visible in a narrow pane", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const grid = pane(page, "Destination").getByRole("grid");
  const date = grid.getByRole("row").filter({ hasText: "app.log" }).locator(".c-modified");
  await expect(date).toBeVisible();
  await expect(date).not.toHaveText("");
  expect(await date.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  const checkSort = async (name: string) => {
    const header = grid.getByRole("columnheader", { name, exact: true });
    const button = header.getByRole("button", { name, exact: true });
    await button.focus();
    await page.keyboard.press("Enter");
    await expect(header).toHaveAttribute("aria-sort", "ascending");
    await page.keyboard.press("Enter");
    await expect(header).toHaveAttribute("aria-sort", "descending");
  };
  await checkSort("Modified");
  await checkSort("Permissions");
});

test("sorts with folders first and supports extended keyboard selection", async ({ page }) => {
  const dest = pane(page, "Destination");
  const rows = dest.locator("tr[data-row]");
  await row(page, "Source", "notes.txt").click();
  await page.getByRole("button", { name: "Copy selected to Destination" }).click();
  await expect(row(page, "Destination", "notes.txt")).toBeVisible();
  const names = rows.locator("td:first-child");
  await dest.getByRole("button", { name: "Size", exact: true }).click();
  await expect(names).toHaveText([/deploy/, "notes.txt", "app.log"]);
  await dest.getByRole("button", { name: "Size", exact: true }).click();
  await expect(names).toHaveText([/deploy/, "app.log", "notes.txt"]);
  await rows.first().click();
  await rows.nth(1).click({ modifiers: ["Shift"] });
  await expect(dest.locator("tr[aria-selected=true]")).toHaveCount(2);
  await rows.nth(1).click({ modifiers: ["Control"] });
  await expect(dest.locator("tr[aria-selected=true]")).toHaveCount(1);
  await rows.nth(1).press("Space");
  await expect(dest.locator("tr[aria-selected=true]")).toHaveCount(2);
});
test("copies a folder and files in one group", async ({ page }) => {
  const from = pane(page, "Source");
  const to = pane(page, "Destination");
  await row(page, "Destination", "app.log").click();
  await page.getByRole("button", { name: "Copy selected to Source" }).click();
  await expect(row(page, "Source", "app.log")).toBeVisible();
  await row(page, "Destination", "deploy").dblclick();
  await expect(to.getByLabel("Destination path")).toHaveValue("/home/ops/deploy");
  await row(page, "Source", "notes.txt").click();
  await row(page, "Source", "app.log").click({ modifiers: ["Control"] });
  await row(page, "Source", "photos").click({ modifiers: ["Control"] });
  await page.getByRole("button", { name: "Copy selected to Destination" }).click();
  const queue = page.getByRole("button", { name: /^Transfers / });
  await expect(queue).toHaveAttribute("aria-expanded", "false");
  await queue.click();
  await expect(page.getByRole("list", { name: "Transfers" })).toContainText("cat.jpg");
  await expect(page.getByRole("list", { name: "Transfers" })).toContainText("notes.txt");
  await expect(page.getByRole("button", { name: "Cancel group" })).toBeVisible();
  await expect(page.getByText(/4 items .*\/home\/ops\/deploy/)).toBeVisible();
  await expect(row(page, "Destination", "app.log")).toBeVisible();
  await expect(row(page, "Destination", "notes.txt")).toBeVisible();
  await expect(row(page, "Destination", "photos")).toBeVisible();
  await row(page, "Destination", "photos").dblclick();
  await expect(row(page, "Destination", "cat.jpg")).toBeVisible();
  await expect(from.getByLabel("Source path")).toHaveValue("/home/me");
});

test("asks only about conflicting files and keeps both under an unused name", async ({ page }) => {
  const send = page.getByRole("button", { name: "Copy selected to Destination" });
  const dialog = page.getByRole("dialog", { name: "Resolve name conflicts" });
  await row(page, "Source", "notes.txt").click();
  await send.click();
  await expect(row(page, "Destination", "notes.txt")).toBeVisible();
  await row(page, "Source", "photos").click({ modifiers: ["Control"] });
  await send.click();
  await expect(dialog).toContainText("/home/ops");
  await expect(dialog.getByRole("listitem")).toHaveCount(1);
  await expect(dialog.getByRole("listitem")).toContainText("notes.txt");
  await expect(dialog.getByRole("button", { name: "Continue" })).toBeDisabled();
  await dialog.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(page.getByText("Transfer cancelled. No files were copied.")).toBeVisible();
  await expect(row(page, "Destination", "photos")).toHaveCount(0);
  await row(page, "Source", "notes.txt").click();
  const keepBoth = async (n: number) => {
    await send.click();
    await dialog.getByRole("button", { name: "Keep both all" }).click();
    await dialog.getByRole("button", { name: "Continue" }).click();
    await expect(row(page, "Destination", `notes (${n}).txt`)).toBeVisible();
  };
  await keepBoth(1);
  await keepBoth(2);
  await expect(row(page, "Destination", "notes.txt")).toBeVisible();
});
test("an OS drop goes to the folder under the pointer", async ({ page }) => {
  await row(page, "Destination", "deploy").dblclick();
  const bounds = await pane(page, "Destination").boundingBox();
  expect(bounds).not.toBeNull();
  await page.evaluate(({ x, y }) => window.tauminusTestDrop?.(["/home/me/notes.txt"], x, y), {
    x: bounds!.x + 15,
    y: bounds!.y + 15,
  });
  await expect(row(page, "Destination", "notes.txt")).toBeVisible();
  await expect(pane(page, "Destination").getByLabel("Destination path")).toHaveValue(
    "/home/ops/deploy",
  );
});
test("changes explicit permissions and confirms deletion scope", async ({ page }) => {
  const dest = pane(page, "Destination");
  await row(page, "Destination", "app.log").click();
  await dest.getByRole("button", { name: "Row actions", exact: true }).click();
  await dest.getByRole("button", { name: "Permissions", exact: true }).last().click();
  await dest.getByLabel("Octal permissions").fill("600");
  await dest.getByRole("button", { name: "Apply" }).click();
  await expect(row(page, "Destination", "app.log")).toContainText("rw-------");
  await dest.getByRole("button", { name: "Permissions", exact: true }).last().click();
  await expect(dest.getByLabel("Octal permissions")).toHaveValue(/^0?600$/);
  await dest.getByRole("button", { name: "Apply" }).click();
  await expect(dest.getByLabel("Octal permissions")).toHaveCount(0);
  await dest.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect(row(page, "Destination", "app.log")).toContainText("rw-------");
  await dest.getByRole("button", { name: "Delete", exact: true }).click();
  await expect(dest.getByText(/Delete the file .*app.log/)).toBeVisible();
  await dest.getByRole("button", { name: "Confirm delete" }).click();
  await expect(row(page, "Destination", "app.log")).toHaveCount(0);
});
