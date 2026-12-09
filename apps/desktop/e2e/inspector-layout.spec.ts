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
    const filter = panel.getByRole("textbox", { name: /Filter files/ });
    expect((await filter.boundingBox())?.width).toBeGreaterThanOrEqual(80);
    await filter.tap();
    await expect(filter).toBeFocused();
    await filter.fill("notes.txt");
    await expect(filter).toHaveValue("notes.txt");

    const actions = panel.getByRole("group", { name: "File tree actions" });
    await actions.getByRole("button", { name: "Refresh" }).tap();
    await expect(panel.getByText(/Listed just now/)).toBeVisible();
    await actions.getByRole("button", { name: "Collapse all folders" }).tap();
    await actions.getByRole("button", { name: "Show hidden files" }).tap();
    await expect(actions.getByRole("button", { name: "Hide hidden files" })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    await actions.getByRole("button", { name: "Project folder actions" }).tap();
    await expect(page.getByRole("menu", { name: "Project folder actions" })).toBeVisible();
  });
}
