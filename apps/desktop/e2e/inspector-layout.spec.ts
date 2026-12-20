// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";

test.use({ viewport: { width: 1280, height: 800 }, hasTouch: true });

for (const width of [200, 248, 360]) {
  test(`filters files and reaches the touch actions in a ${width} px dock`, async ({ page }) => {
    await page.addInitScript((dockWidth) => {
      sessionStorage.setItem("e2e.tauminus.inspector", JSON.stringify({ width: dockWidth }));
    }, width);
    await page.goto("/");
    await expect(page.getByRole("separator", { name: "Resize Inspector" })).toHaveAttribute(
      "aria-valuenow",
      String(width),
    );
    const panel = page.getByRole("region", { name: "Project Inspector" });
    await Promise.all(
      ["Files", "Ports"].map((name) =>
        expect(panel.getByRole("tab", { name, exact: true })).toHaveCSS("border-radius", "7px"),
      ),
    );
    // The default Home project has no repository.
    await expect(panel.getByRole("tab", { name: "Changes" })).toHaveCount(0);
    await panel.getByRole("button", { name: "Filter files" }).tap();
    const filter = panel.getByRole("textbox", { name: /Filter files/ });
    expect((await filter.boundingBox())?.width).toBeGreaterThanOrEqual(80);
    await filter.tap();
    await expect(filter).toBeFocused();
    await filter.fill("notes.txt");
    await expect(filter).toHaveValue("notes.txt");

    const actions = panel.getByRole("toolbar", { name: "File tree actions" });
    expect(await actions.evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(
      true,
    );
    await actions.getByRole("button", { name: "Refresh" }).tap();
    await expect(panel.getByText(/Listed just now/)).toBeVisible();
    await actions.getByRole("button", { name: "Collapse all folders" }).tap();
    await actions.getByRole("button", { name: "Project folder actions" }).tap();
    await page.getByRole("menuitem", { name: "Show hidden files" }).tap();
    await actions.getByRole("button", { name: "Project folder actions" }).tap();
    await expect(page.getByRole("menuitem", { name: "Hide hidden files" })).toBeVisible();
    await expect(page.getByRole("menu", { name: "Project folder actions" })).toBeVisible();
    const locate = page.getByRole("menuitem", { name: "Locate opened file" });
    await expect(locate).toBeDisabled();
    await expect(locate).toHaveAccessibleDescription("No file is open");
    const bounds = await locate.boundingBox();
    if (!bounds) throw new Error("No Locate opened file action");
    await page.touchscreen.tap(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
    const tip = page.getByRole("tooltip");
    await expect(tip).toBeVisible();
    await expect(tip).toHaveText(/No file is open/);
    await expect(locate).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(tip).toHaveCount(0);
    await expect(locate).toHaveCount(0);
  });
}

test("returns focus to the keyboard opener after dismissing the Files inspector sheet", async ({
  page,
}) => {
  await page.setViewportSize({ width: 900, height: 800 });
  await page.goto("/");
  const opener = page.getByRole("button", { name: "Show Inspector" });
  await opener.press("Enter");
  const sheet = page.getByRole("dialog", { name: "Inspector" });
  const filterButton = sheet.getByRole("button", { name: "Filter files" });
  await filterButton.click();
  await sheet.getByRole("textbox", { name: /Filter files/ }).press("Escape");
  await expect(filterButton).toBeFocused();
  await expect(page.getByRole("tooltip")).toHaveText("Filter files");
  await filterButton.press("Escape");
  await expect(page.getByRole("tooltip")).toHaveCount(0);
  await expect(sheet).toBeVisible();
  await filterButton.press("Escape");
  await expect(sheet).toHaveCount(0);
  // A pending terminal focus request can still run after the sheet unmounts.
  await page.evaluate(
    () =>
      new Promise<void>((done) => requestAnimationFrame(() => requestAnimationFrame(() => done()))),
  );
  await expect(opener).toBeFocused();
});
