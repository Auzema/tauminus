// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { TEN_HOSTS } from "./fixtures/index.ts";
import { frame } from "./pages/index.ts";

test.use({ viewport: { width: 1440, height: 900 } });

for (const theme of ["light", "dark"]) {
  test(`remote launcher explains unavailable agents without stretching rows in ${theme}`, async ({
    page,
  }) => {
    await page.addInitScript((mode) => localStorage.setItem("tauminus.theme", mode), theme);
    await page.addInitScript((seed) => {
      seed.hosts.find((host) => host.id === "dev-box")!.address = "reconnect.test";
      window.tauminusSeed = seed;
    }, TEN_HOSTS);
    const ui = frame(page);
    await page.goto("/");
    await ui.ready();
    await ui.connectHost("dev-box");
    await expect(ui.focusedScreen).toContainText("Welcome");
    await ui.project("Synapse").last().click();
    const menu = ui.launcher;
    await ui.newTabButton.first().click();
    await menu.getByRole("menuitem", { name: "Login shell" }).click();
    await expect(ui.tabs).toHaveCount(1);
    await ui.newTabButton.click();
    await expect(menu).toHaveAccessibleName("New tab on dev-box");
    await expect(menu).toContainText("Synapse");
    await expect(menu.getByRole("menuitem")).toHaveCount(9);
    await page.evaluate(() => document.fonts.ready);
    await expect.poll(() => menu.boundingBox()).toMatchObject({ width: 212, height: 338, y: 74 });
    expect(await ui.newTabButton.boundingBox()).toMatchObject({ width: 36, height: 32 });
    await page.keyboard.press("Home");
    const tip = page.getByRole("tooltip");
    const nextAgent = async (name: string) => {
      await page.keyboard.press("ArrowDown");
      const row = menu.getByRole("menuitem", { name, exact: true });
      await expect(row).toBeFocused();
      await expect(row).toBeDisabled();
      await expect(row).toHaveAccessibleDescription("Agent inventory has not been checked");
      await expect(tip).toContainText(name);
      await expect(tip).toContainText("Agent inventory has not been checked");
    };
    await nextAgent("Claude Code");
    await nextAgent("Codex");
    await nextAgent("OpenCode");
    await nextAgent("Gemini CLI");
    await page.keyboard.press("ArrowDown");
    const settings = menu.getByRole("menuitem", { name: "Agent CLI settings…" });
    await expect(settings).toBeFocused();
    await expect(settings).toBeEnabled();
    await page.keyboard.press("Escape");
    await expect(tip).toBeHidden();
    await expect(menu).toBeHidden();
    await expect(ui.newTabButton).toBeFocused();
  });
}
