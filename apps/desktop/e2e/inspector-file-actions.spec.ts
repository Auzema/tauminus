// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Page } from "@playwright/test";

const inspector = (page: Page) => page.getByRole("region", { name: "Project Inspector" });
const row = (page: Page, path: string) => inspector(page).locator(`[data-file-path="${path}"]`);

async function create(page: Page, kind: "New file" | "New folder", value: string, parent?: string) {
  if (parent)
    await row(page, parent)
      .getByRole("button", { name: "Actions for " + parent })
      .click();
  else await inspector(page).getByRole("button", { name: "Project folder actions" }).click();
  await page.getByRole("menuitem", { name: kind, exact: true }).click();
  const input = inspector(page).getByRole("textbox", { name: kind, exact: true });
  await input.fill(value);
  await input.press("Enter");
  await expect(input).toHaveCount(0);
}

for (const theme of ["light", "dark"]) {
  test(`project actions keep compact reasons accessible in ${theme}`, async ({ page }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.goto("/");
    const trigger = inspector(page).getByRole("button", { name: "Project folder actions" });
    await expect(trigger).toBeVisible();
    await page.evaluate((name) => {
      document.documentElement.classList.remove("light", "dark");
      document.documentElement.classList.add(name);
    }, theme);
    await trigger.click();
    const menu = page.getByRole("menu", { name: "Project folder actions" });
    const locate = menu.getByRole("menuitem", { name: "Locate opened file" });
    await expect(locate).toHaveAccessibleDescription("No file is open");
    await locate.hover();
    const tip = page.getByRole("tooltip");
    await expect(tip).toHaveText(/No file is open/);
    expect(await menu.boundingBox()).toMatchObject({ width: 212, height: 242 });
    await page.keyboard.press("Escape");
    await expect(tip).toBeHidden();
    await expect(menu).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(trigger).toBeFocused();
  });
}

test("creates files in an empty project and renames through the keyboard", async ({ page }) => {
  await page.goto("/");
  await create(page, "New file", "notes.txt");
  const original = row(page, "notes.txt");
  await original.focus();
  await page.keyboard.press("F2");
  const name = inspector(page).getByRole("textbox", { name: "Rename", exact: true });
  await expect(name).toBeFocused();
  await name.fill("discarded.txt");
  await name.press("Escape");
  await expect(original).toBeVisible();
  await original.focus();
  await page.keyboard.press("F2");
  await name.fill("summary.txt");
  await name.press("Enter");
  await expect(row(page, "summary.txt")).toBeVisible();
  await expect(original).toHaveCount(0);
});

test("dragging onto a name conflict confirms host and paths and keeps both files", async ({
  page,
}) => {
  await page.goto("/");
  await create(page, "New folder", "archive");
  await create(page, "New file", "report.txt");
  await row(page, "archive").press("ArrowRight");
  await expect(row(page, "archive")).toHaveAttribute("aria-expanded", "true");
  await create(page, "New file", "report.txt", "archive");
  const source = row(page, "report.txt");
  const existing = row(page, "archive/report.txt");
  await expect(existing).toBeVisible();
  await source.dragTo(row(page, "archive"));
  const confirm = inspector(page).getByRole("region", { name: "Confirm file transfer" });
  await expect(confirm).toContainText("This computer");
  await expect(confirm).toContainText("/home/me/report.txt");
  await expect(confirm).toContainText("/home/me/archive/report.txt");
  await expect(source).toBeVisible();
  await confirm.getByRole("button", { name: "Keep both" }).click();
  await expect(confirm).toContainText("To /home/me/archive/report (1).txt");
  await expect(source).toBeVisible();
  await expect(row(page, "archive/report (1).txt")).toHaveCount(0);
  await confirm.getByRole("button", { name: "Confirm", exact: true }).click();
  await expect(row(page, "archive/report (1).txt")).toBeVisible();
  await expect(existing).toBeVisible();
  await expect(source).toHaveCount(0);
});
