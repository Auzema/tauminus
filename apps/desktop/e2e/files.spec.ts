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
for (const side of ["Source", "Destination"]) {
  test(`keeps deep ${side} breadcrumbs on one row without losing the path`, async ({ page }) => {
    await page.setViewportSize({ width: 1080, height: 720 });
    const panel = pane(page, side);
    const trail = panel.getByRole("navigation", { name: side + " breadcrumbs" });
    const input = panel.getByLabel(side + " path", { exact: true });
    const base = await input.inputValue();
    const folder = async (name: string) => {
      await panel.getByRole("button", { name: "New folder", exact: true }).click();
      const field = panel.getByRole("textbox", { name: "New folder name" });
      await field.fill(name);
      await field.press("Enter");
      await row(page, side, name).dblclick();
      await expect(trail.getByRole("button", { name, exact: true })).toHaveAttribute(
        "aria-current",
        "location",
      );
    };
    const first = "parent-" + "a".repeat(45);
    const second = "nested-" + "b".repeat(45);
    const leaf = "current folder ".repeat(8) + "end";
    await folder(first);
    await folder(second);
    await folder(leaf);
    const current = trail.getByRole("button", { name: leaf });
    // Scrolled to its end, the trail can still clip a fraction of a pixel.
    await expect(current).toBeInViewport({ ratio: 0.99 });
    const size = await trail.evaluate((el) => [
      el.clientHeight,
      el.scrollHeight,
      el.scrollWidth - el.clientWidth,
    ]);
    // One row that scrolls sideways, open at its end, faded where cut off.
    expect(size[0]).toBe(28);
    expect(size[1]).toBe(28);
    expect(size[2]).toBeGreaterThan(0);
    await expect(trail).toHaveAttribute("data-clipped", "");
    await panel.getByRole("button", { name: "Type a path" }).click();
    await expect(input).toBeFocused();
    await expect(input).toHaveValue([base, first, second, leaf].join("/"));
    await input.press("Shift+Tab");
    await expect(current).toBeFocused();
    await current.press("Shift+Tab");
    await page.keyboard.press("Shift+Tab");
    const ancestor = trail.getByRole("button", { name: first });
    await expect(ancestor).toBeFocused();
    await expect(ancestor).toBeInViewport({ ratio: 1 });
    await expect(ancestor).toHaveCSS("outline-offset", "-1px");
    await ancestor.press("Enter");
    await expect(input).toHaveValue(base + "/" + first);
    await expect(ancestor).toBeFocused();
    await expect(ancestor).toHaveAttribute("aria-current", "location");
  });
}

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
    if (name === "Keys & vaults") {
      // Keys belong to this computer, so the page names it in place of the picker.
      await expect(tools.getByText("This computer", { exact: true })).toBeVisible();
      await expect(target).toBeHidden();
    } else await expect(target).toHaveAttribute("data-value", host!);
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

test("long tool panels scroll independently of their navigation", async ({ page }) => {
  const tools = page.getByRole("dialog", { name: "Host tools" });
  const nav = tools.getByRole("navigation", { name: "Host tools sections" });
  // Exercise the same overflow regardless of the local vault and history size.
  async function checkPanel(section: string, selector: string) {
    await nav.getByRole("button", { name: section, exact: true }).click();
    const tabs = tools.locator(".tm-ht-tabs");
    const panel = tools.locator(selector);
    const before = await tabs.boundingBox();
    await panel.evaluate((el) => {
      const spacer = document.createElement("div");
      spacer.style.minHeight = "1200px";
      el.append(spacer);
    });
    await panel.hover();
    await page.mouse.wheel(0, 400);
    await expect.poll(() => panel.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
    expect(await tabs.boundingBox()).toEqual(before);
  }
  await checkPanel("Keys & vaults", ".tm-vault");
  await checkPanel("Terminal tools", '[role="tabpanel"]');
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
  await expect(dialog).toHaveCount(0);
  await expect(page.getByText("Transfer cancelled. No files were copied.")).toHaveCount(0);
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

for (const theme of ["light", "dark"] as const) {
  test.describe("SFTP header in " + theme, () => {
    test.use({ colorScheme: theme });
    test("selected rows scroll underneath opaque independently sortable headers", async ({
      page,
    }) => {
      expect(await page.evaluate(() => matchMedia("(prefers-color-scheme: dark)").matches)).toBe(
        theme === "dark",
      );
      await page.evaluate(() => document.fonts.ready);
      // Keep the fixture's short listings scrollable without changing the table.
      await page.addStyleTag({ content: ".sftp-scroll { max-height: 50px; }" });
      const check = async (name: string, other: string) => {
        const here = pane(page, name);
        const scroll = here.locator(".sftp-scroll");
        const peer = pane(page, other).locator(".sftp-scroll");
        const offset = await peer.evaluate((el) => el.scrollTop);
        const head = here.locator("thead");
        const sort = head.getByRole("button").first();
        await sort.click();
        await expect(head.locator("th").first()).toHaveAttribute(
          "aria-sort",
          /ascending|descending/u,
        );
        const first = here.locator(".sftp-row").first();
        await first.click();
        await expect(first).toHaveAttribute("aria-selected", "true");
        await page.mouse.move(0, 0);
        await scroll.evaluate((el) => {
          el.scrollTop = 0;
        });
        const box = await head.boundingBox();
        if (!box) throw new Error("Missing header");
        const capture = () =>
          page.screenshot({
            animations: "disabled",
            clip: { x: box.x + 1, y: box.y + 1, width: box.width - 2, height: box.height - 2 },
          });
        const before = await capture();
        await scroll.evaluate((el) => {
          el.scrollTop = 22;
        });
        await expect.poll(() => scroll.evaluate((el) => el.scrollTop)).toBe(22);
        expect(await head.boundingBox()).toEqual(box);
        expect(await peer.evaluate((el) => el.scrollTop)).toBe(offset);
        expect((await capture()).equals(before)).toBe(true);
      };
      await check("Source", "Destination");
      await check("Destination", "Source");
    });
  });
}
