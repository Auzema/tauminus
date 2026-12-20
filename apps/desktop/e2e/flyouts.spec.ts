// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { TEN_HOSTS } from "./fixtures/index.ts";
import { frame } from "./pages/index.ts";

for (const colorScheme of ["dark", "light"] as const) {
  test(`rail flyouts share keyboard behavior and remember grouping in ${colorScheme}`, async ({
    page,
  }) => {
    await page.emulateMedia({ colorScheme });
    await page.setViewportSize({ width: 1200, height: 420 });
    await page.addInitScript(
      ({ name, seed }) => {
        localStorage.setItem("tauminus.theme", name);
        const states = ["needsInput", "working", "idle", "idle", "unknown"] as const;
        window.tauminusSeed = {
          ...seed,
          agentSessions: states.flatMap((activity, index) =>
            Array.from({ length: 6 }, (_, i) => ({
              key: {
                hostId: i % 2 ? "dev-box" : null,
                instance: "flyout",
                runtimeId: "session-with-a-very-long-runtime-name-" + index + "-" + i,
              },
              cli: "codex",
              projectId: i % 2 ? "project-4" : "project-3",
              activity,
              result: index === 2 ? ("completed" as const) : null,
            })),
          ),
        };
      },
      { name: colorScheme, seed: TEN_HOSTS },
    );
    await page.goto("/");
    const f = frame(page);
    await f.ready();
    await expect(page.locator("html")).toHaveClass(new RegExp(colorScheme, "u"));
    await page.keyboard.press("Control+Shift+H");
    const host = f.rail
      .getByRole("list", { name: "Hosts with projects" })
      .getByRole("button")
      .first();
    await host.click();
    const out = process.env.TAUMINUS_SCREENS;
    const dialog = page.getByRole("dialog");
    await expect(dialog).toHaveCSS("border-radius", "9px");
    await expect(dialog).toHaveCSS("border-top-width", "0px");
    if (out)
      await page.screenshot({
        animations: "disabled",
        path: out + "/host-" + colorScheme + ".png",
      });
    await page.emulateMedia({ forcedColors: "active" });
    await expect(dialog).toHaveCSS("border-top-width", "1px");
    await page.emulateMedia({ forcedColors: "none" });
    await page.keyboard.press("Escape");
    await expect(host).toBeFocused();
    const remote = f.railHost("dev-box");
    await remote.press("Enter");
    await expect(dialog).toHaveAccessibleName("dev-box projects and tabs");
    await expect(dialog.getByText("status unknown")).toBeVisible();
    await expect(dialog.getByText("Synapse", { exact: true })).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(remote).toBeFocused();
    const agents = f.rail.getByRole("button", { name: /^Agents/ });
    await agents.click();
    await expect(dialog).toHaveCSS("border-radius", "9px");
    const rows = dialog.locator("[data-flyout-row]");
    await expect(rows).toHaveCount(30);
    const headings = dialog.getByRole("heading", { level: 3 });
    await expect(headings).toHaveCount(5);
    const colors = await headings.evaluateAll((items) =>
      items.map((item) => getComputedStyle(item).color),
    );
    expect(new Set(colors).size).toBe(5);
    await expect(agents).toHaveAccessibleName(/6/);
    await expect(dialog.getByText("Synapse on dev-box", { exact: true }).first()).toBeVisible();
    await expect(
      dialog.getByText("Synapse on This computer", { exact: true }).first(),
    ).toBeVisible();
    if (out)
      await page.screenshot({
        animations: "disabled",
        path: out + "/flyout-" + colorScheme + ".png",
      });
    await page.keyboard.press("End");
    await expect(rows.last()).toBeFocused();
    const body = dialog.locator(".tm-flyout-body");
    await expect.poll(() => body.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
    const byHost = page.getByRole("button", { name: "Group agents by host" });
    const byStatus = page.getByRole("button", { name: "Group agents by status" });
    await byHost.click();
    await expect(body).toHaveJSProperty("scrollTop", 0);
    await byStatus.press("Enter");
    await expect(byHost).toBeFocused();
    await byHost.press("Space");
    await page.keyboard.press("Escape");
    await expect(agents).toBeFocused();
    await agents.press("Enter");
    await expect(byStatus).toBeVisible();
    await dialog
      .getByRole("button", { name: /^Actions for/ })
      .first()
      .click();
    await expect(page.getByRole("menu")).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(dialog).toBeVisible();
    await dialog.getByRole("button", { name: "Pin sidebar open" }).click();
    await expect(f.rail).toHaveCount(0);
    await expect(byStatus).toBeVisible();
    await page.keyboard.press("Control+Shift+H");
    await agents.click();
    await expect(byStatus).toBeVisible();
  });
}
