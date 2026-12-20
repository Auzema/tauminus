// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Locator } from "@playwright/test";
import { frame } from "./pages/index.ts";

async function box(element: Locator) {
  const bounds = await element.boundingBox();
  if (!bounds) throw new Error("Expected visible element");
  return bounds;
}

for (const theme of ["light", "dark"] as const) {
  for (const viewport of [
    { width: 1440, height: 900 },
    { width: 1080, height: 720 },
  ]) {
    test(theme + " first launch notices at " + viewport.width, async ({ page }) => {
      await page.setViewportSize(viewport);
      await page.addInitScript((name) => {
        localStorage.setItem("tauminus.theme", name);
        localStorage.setItem("tauminus.workspaces", JSON.stringify([{ name: "Development" }]));
      }, theme);
      await page.goto("/");
      const ui = frame(page);
      await ui.ready();
      await expect(page.locator("html")).toHaveClass(new RegExp(theme, "u"));
      const hint = page.getByRole("region", { name: "Getting started" });
      const work = page.locator("[data-work-area]").first();
      const info = page
        .getByText("Imported 1 saved workspace: Development", { exact: true })
        .locator("..");
      await expect(info).toBeVisible();
      await page.evaluate(async () => {
        await document.fonts.ready;
      });
      const out = process.env.TAUMINUS_SCREENS;
      if (out)
        await page.screenshot({ path: out + "/launch-" + theme + "-" + viewport.width + ".png" });
      const h = await box(hint);
      const n = await box(info);
      const tree = await box(ui.hostTree);
      const area = await box(work);
      const tabs = await box(page.getByTestId("tab-strip"));
      expect(h.y).toBe(80);
      if (viewport.width === 1440) expect(h.height).toBe(36);
      expect(h.x - area.x).toBe(8);
      expect(area.width - h.width).toBe(16);
      expect(n.x).toBe(8);
      expect(area.x - n.width).toBe(16);
      await expect(hint).toHaveCSS("border-radius", "7px");
      await expect(info).toHaveCSS("border-radius", "7px");
      expect(n.y).toBe(h.y);
      expect(area.y - h.y - h.height).toBe(8);
      expect(tree.y - n.y - n.height).toBe(8);

      const actions = hint.locator(".tm-notice-actions");
      const label = hint.getByText("Local shell ready. Optional:");
      async function checkLayout(stacked: boolean) {
        const row = await box(actions);
        const text = await box(label);
        expect(row.y > text.y + text.height).toBe(stacked);
        expect(
          await hint.evaluate((el) =>
            [el, ...el.querySelectorAll("button, .tm-btn-text")].every(
              (item) => item.scrollWidth <= item.clientWidth,
            ),
          ),
        ).toBe(true);
        const bounds = await box(hint);
        expect((await box(work)).y - bounds.y - bounds.height).toBe(8);
      }
      await checkLayout(viewport.width === 1080);
      await expect(hint.getByRole("button").first()).toHaveCSS("border-radius", "6px");
      await expect(hint.getByRole("button").first()).toHaveCSS(
        "border-top-color",
        "rgba(0, 0, 0, 0)",
      );
      if (viewport.width === 1080) {
        await ui.sidebarEdge.press("Home");
        await page.getByRole("separator", { name: "Resize Inspector" }).press("Home");
        await checkLayout(false);
        await ui.sidebarEdge.press("End");
        await checkLayout(true);
      }
      if (viewport.width === 1440) {
        await page.emulateMedia({ forcedColors: "active" });
        await hint.getByRole("button").first().focus();
        await page.keyboard.press("Tab");
        const focused = hint.getByRole("button").nth(1);
        await expect(focused).toBeFocused();
        await expect(focused).not.toHaveCSS("outline-style", "none");
        await page.emulateMedia({ forcedColors: "none" });
      }
      const dismissHint = hint.getByRole("button", { name: "Dismiss hint" });
      const dismissInfo = info.getByRole("button", { name: "Dismiss" });
      if (theme === "light") {
        await dismissInfo.click();
        await expect(info).toHaveCount(0);
        expect((await box(ui.hostTree)).y).toBe(72);
        await dismissHint.press("Enter");
      } else {
        await dismissHint.click();
        await expect(info).toBeVisible();
        await expect(ui.terminalInput.first()).toBeFocused();
        await dismissInfo.press("Enter");
      }
      await expect(info).toHaveCount(0);
      await expect(hint).toHaveCount(0);
      if (theme === "light") await expect(ui.terminalInput.first()).toBeFocused();
      expect((await box(work)).y - tabs.y - tabs.height).toBe(4);
      expect((await box(ui.hostTree)).y).toBe(72);
    });
  }
}
