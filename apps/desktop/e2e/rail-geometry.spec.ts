// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Locator } from "@playwright/test";
import { TEN_HOSTS } from "./fixtures/index.ts";
import { frame } from "./pages/index.ts";

async function rect(el: Locator) {
  const box = await el.boundingBox();
  if (!box) throw new Error("Missing rail control");
  return box;
}

for (const theme of ["light", "dark"] as const) {
  test("the " + theme + " rail keeps the title bar and actions stationary", async ({ page }) => {
    await page.setViewportSize({ width: 1250, height: 880 });
    await page.addInitScript(
      ({ seed, name }) => {
        window.tauminusSeed = seed;
        localStorage.setItem("tauminus.theme", name);
      },
      { seed: TEN_HOSTS, name: theme },
    );
    await page.goto("/");
    const ui = frame(page);
    await ui.ready();
    await expect(page.locator("html")).toHaveClass(new RegExp(theme, "u"));
    const mark = page.locator('header img[src="/brand/tauminus-mark.svg"]');
    const toggle = ui.sidebarToggle;
    const initial = await rect(toggle);
    const identity = await rect(mark);
    expect(initial.x + initial.width / 2).toBe(30);
    async function stable() {
      expect(await rect(toggle)).toEqual(initial);
      expect(await rect(mark)).toEqual(identity);
    }
    const rows = await ui.hostTree.getByRole("treeitem").allTextContents();
    await toggle.click();
    await expect(ui.rail).toBeVisible();
    await stable();
    const local = ui.railHost("This computer");
    await expect(local).toHaveText("Local");
    await expect(local).toHaveAccessibleName(/^This computer, local/u);
    const agents = ui.rail.getByRole("button", { name: /^Agents/u });
    const targets = [local, agents];
    await Promise.all(
      targets.map(async (target) => {
        expect(await rect(target)).toMatchObject({ x: 6, width: 48, height: 44 });
        await expect(target).toHaveCSS("border-radius", "7px");
        const icon = await rect(target.locator(".tm-rail-ico"));
        expect(icon.x + icon.width / 2).toBe(30);
      }),
    );
    await toggle.press("Enter");
    await expect(ui.hostTree).toBeVisible();
    expect(await ui.hostTree.getByRole("treeitem").allTextContents()).toEqual(rows);
    await stable();
    await toggle.press("Space");
    await expect(ui.rail).toBeVisible();
    await page.reload();
    await ui.ready();
    await expect(ui.rail).toBeVisible();
    await stable();
    await page.setViewportSize({ width: 1250, height: 460 });
    const actions = ui.rail.locator(".tm-rail-bottom button");
    const before = await actions.evaluateAll((buttons) =>
      buttons.map((button) => button.getBoundingClientRect().toJSON()),
    );
    expect(before).toHaveLength(3);
    for (const button of before) expect(button.x + button.width / 2).toBe(30);
    const hosts = ui.rail.getByRole("list", { name: "Hosts with projects" });
    await local.click();
    const flyout = ui.flyout("This computer");
    await expect(flyout).toBeVisible();
    await hosts.hover();
    await page.mouse.wheel(0, 600);
    await expect(flyout).toHaveCount(0);
    expect(await hosts.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
    await local.press("End");
    const last = hosts.getByRole("button").last();
    await expect(last).toBeFocused();
    await expect(last).toBeInViewport({ ratio: 1 });
    expect(await hosts.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
    expect(
      await actions.evaluateAll((buttons) =>
        buttons.map((button) => button.getBoundingClientRect().toJSON()),
      ),
    ).toEqual(before);
    await expect(actions.last()).toBeInViewport({ ratio: 1 });
    await expect(agents).toBeInViewport({ ratio: 1 });
    await stable();
  });
}
