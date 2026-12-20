// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { bootScenario } from "./fixtures/index.ts";

for (const hasTouch of [false, true]) {
  test.describe(hasTouch ? "touch" : "pointer", () => {
    test.use({ hasTouch });
    for (const theme of ["light", "dark"] as const) {
      test("Pane layout stays on one line in " + theme, async ({ page }) => {
        await page.addInitScript((mode) => localStorage.setItem("tauminus.theme", mode), theme);
        if (!hasTouch) await page.setViewportSize({ width: 780, height: 420 });
        await bootScenario(page, "ten-hosts");
        await page.evaluate(() => document.fonts.ready);
        const button = page.getByRole("button", { name: "Pane layout", exact: true });
        const menu = page.getByRole("menu", { name: "Pane layout" });
        const check = async (count: number) => {
          await expect(page.locator("section[data-pane-id]")).toHaveCount(count);
          if (hasTouch) await button.tap();
          else await button.press("Enter");
          await expect(menu).toBeVisible();
          const sizes = await menu.locator(".tm-menu-item").evaluateAll((rows) =>
            rows.map((row) => {
              const label = row.querySelector("span[id]")!;
              const note = row.querySelector("small");
              return {
                height: row.clientHeight,
                overflow:
                  row.scrollWidth > row.clientWidth ||
                  (!!note &&
                    (note.scrollWidth > note.clientWidth ||
                      note.getBoundingClientRect().left - label.getBoundingClientRect().right < 6)),
                hint: note?.textContent ?? "",
              };
            }),
          );
          expect(sizes).toHaveLength(8);
          expect(new Set(sizes.map((s) => s.height)).size, JSON.stringify(sizes)).toBe(1);
          expect(
            sizes.every((s) => !s.overflow),
            JSON.stringify(sizes),
          ).toBe(true);
          expect(sizes.map((s) => s.hint)).toEqual(
            [0, 2, 2, 3, 3, 0, 0, 2].map((n) => (hasTouch && count < n ? n + "+ panes" : "")),
          );
          const grid = menu.getByRole("menuitemradio", { name: "Grid" });
          if (count < 3) {
            await expect(grid).toHaveAccessibleDescription("Needs 3 or more panes");
            if (!hasTouch && count === 1) {
              await menu.getByRole("menuitemradio", { name: "Stacked" }).hover();
              await expect(page.getByRole("tooltip")).toContainText("Needs 2 or more panes");
              await page.mouse.move(0, 0);
            }
            await page.keyboard.press("Home");
            await page.keyboard.press("ArrowDown");
            await page.keyboard.press("ArrowDown");
            await page.keyboard.press("ArrowDown");
            await expect(grid).toBeFocused();
            await expect(page.getByRole("tooltip")).toContainText("Needs 3 or more panes");
            await page.keyboard.press("ArrowDown");
            await expect(menu.getByRole("menuitemradio", { name: "Main and Side" })).toBeFocused();
            await expect(page.getByRole("tooltip")).toContainText("Needs 3 or more panes");
            const action = menu.getByRole("menuitem", {
              name: count === 1 ? "Split Right" : "Split Down",
            });
            await expect
              .poll(() =>
                action.evaluate((el) => {
                  const r = el.getBoundingClientRect();
                  return el.contains(
                    document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2),
                  );
                }),
              )
              .toBe(true);
            await action.click();
          } else await page.keyboard.press("Escape");
        };
        await check(1);
        await check(2);
        await check(3);
      });
    }
  });
}

test.describe("touch menu help", () => {
  test.use({ hasTouch: true });
  test("tap explains a disabled action without running it and one Escape closes the menu", async ({
    page,
  }) => {
    await bootScenario(page, "ten-hosts");
    const launcher = page.getByRole("button", { name: "Pane layout", exact: true });
    await launcher.tap();
    const menu = page.getByRole("menu", { name: "Pane layout" });
    const grid = menu.getByRole("menuitemradio", { name: "Grid" });
    const bounds = await grid.boundingBox();
    if (!bounds) throw new Error("No Grid action");
    await page.touchscreen.tap(bounds.x + bounds.width / 2, bounds.y + bounds.height / 2);
    await expect(page.getByRole("tooltip")).toContainText("Needs 3 or more panes");
    await expect(menu).toBeVisible();
    await expect(page.locator("section[data-pane-id]")).toHaveCount(1);
    await page.keyboard.press("Escape");
    await expect(menu).toHaveCount(0);
    await expect(page.getByRole("tooltip")).toHaveCount(0);
  });
});
