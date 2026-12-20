// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Page } from "@playwright/test";
import { frame } from "./pages/index.ts";

// Sample from before activation through dismissal, including the first paint.
async function watchLayout(page: Page) {
  const ui = frame(page);
  const watch = await page.evaluateHandle(
    ({ sidebar, toggle, pane }) => {
      const main = pane.closest("main");
      if (!main) throw new Error("No workspace");
      const snapshot = () =>
        JSON.stringify([
          sidebar.isConnected,
          sidebar.getBoundingClientRect(),
          toggle.getAttribute("aria-label"),
          main.getBoundingClientRect(),
          pane.getBoundingClientRect(),
          document.querySelector('[aria-label="Sidebar"]') !== null,
        ]);
      const before = snapshot();
      let changed: string | undefined;
      let id = 0;
      function sample() {
        const now = snapshot();
        if (now !== before) changed ??= now;
        id = requestAnimationFrame(sample);
      }
      sample();
      return () => {
        cancelAnimationFrame(id);
        return { before, after: changed ?? snapshot() };
      };
    },
    {
      sidebar: await ((await ui.rail.isVisible()) ? ui.rail : ui.sidebar).elementHandle(),
      toggle: await ui.sidebarToggle.elementHandle(),
      pane: await ui.focusedPane.elementHandle(),
    },
  );
  return async () => {
    await expect(ui.addHostDialog).toHaveCount(0);
    const { before, after } = await watch.evaluate((stop) => stop());
    expect(after).toBe(before);
  };
}

for (const theme of ["light", "dark"] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });
    test.beforeEach(async ({ page }) => {
      await page.goto("/");
      await frame(page).ready();
      await page.evaluate((name) => {
        document.documentElement.classList.remove("light", "dark");
        document.documentElement.classList.add(name);
      }, theme);
    });

    test("rail keeps the workspace still through validation, retry and save", async ({ page }) => {
      const ui = frame(page);
      await ui.sidebarToggle.click();
      await expect(ui.rail).toBeVisible();
      const check = await watchLayout(page);
      const launch = ui.rail.getByRole("button", { name: "Add host", exact: true });
      await launch.click();
      const dialog = ui.addHostDialog;
      const field = (name: string) => dialog.getByRole("textbox", { name, exact: true });
      await expect(field("Quick connect")).toBeFocused();
      await field("Port").fill("0");
      await page.keyboard.press("Tab");
      await expect(field("Port")).toHaveAttribute("aria-invalid", "true");
      await field("Port").fill("22");
      await field("Quick connect").fill("alice@offline.test");
      await dialog.getByRole("button", { name: "Connect & check environment" }).click();
      await dialog.getByRole("button", { name: "Connect again" }).click();
      await expect(dialog.getByRole("alert")).toContainText("Host unreachable");
      await expect(field("User name")).toHaveValue("alice");
      await expect(field("Host name or IP")).toHaveValue("offline.test");
      await dialog.getByRole("button", { name: "Save host", exact: true }).click();
      await check();
      await expect(ui.sidebarToggle).toHaveAccessibleName("Expand sidebar");
      await ui.sidebarToggle.click();
      await expect(ui.host("offline")).toBeVisible();
    });

    test("a successful connection opens its remote terminal without expanding the rail", async ({
      page,
    }) => {
      const ui = frame(page);
      await ui.sidebarToggle.click();
      await expect(ui.rail).toBeVisible();
      const launch = ui.rail.getByRole("button", { name: "Add host", exact: true });
      await launch.press("Enter");
      const dialog = ui.addHostDialog;
      const quick = dialog.getByRole("textbox", { name: "Quick connect" });
      await quick.fill("alice@prompt.test:22");
      await quick.press("Enter");
      await dialog.getByRole("button", { name: "Trust and continue" }).click();
      const password = page
        .getByRole("dialog", { name: "Password for alice@prompt.test" })
        .getByLabel("Password", { exact: true });
      await password.fill("secret");
      await password.press("Enter");
      await dialog.getByRole("radio", { name: /Continue without persistence/u }).click();
      await dialog.getByRole("button", { name: "Continue", exact: true }).click();
      await dialog.getByRole("button", { name: "Open prompt" }).click();
      await expect(dialog).toHaveCount(0);
      await expect(ui.railHost("prompt")).toHaveAttribute("aria-current", "true");
      await expect(ui.sidebarToggle).toHaveAccessibleName("Expand sidebar");
      // The terminal's connection has its own host key and password prompts.
      const verify = page.getByRole("dialog", { name: "New host: prompt.test" });
      await expect(verify.getByTestId("host-key-fingerprint")).toHaveText(/^SHA256:/u);
      await verify.getByRole("button", { name: "Trust once" }).click();
      await password.fill("secret");
      await password.press("Enter");
      await expect(ui.focusedScreen).toContainText("Welcome to prompt.test");
      await expect(ui.focusedPane.locator("textarea").first()).toBeFocused();
      await expect(ui.sidebarToggle).toHaveAccessibleName("Expand sidebar");
    });

    test("restores the Add host launcher after a phone round trip", async ({ page }) => {
      const ui = frame(page);
      await page.setViewportSize({ width: 1080, height: 720 });
      await ui.sidebarToggle.click();
      const launch = ui.rail.getByRole("button", { name: "Add host", exact: true });
      await launch.press("Enter");
      await expect(ui.addHostDialog).toBeVisible();
      await page.setViewportSize({ width: 640, height: 400 });
      await expect(ui.rail).toHaveCount(0);
      await page.setViewportSize({ width: 1080, height: 720 });
      await expect(launch).toBeVisible();
      await page.keyboard.press("Escape");
      await expect(launch).toBeFocused();
    });

    test("keyboard launch, discard and Cancel preserve the rail and custom tree width", async ({
      page,
    }) => {
      const ui = frame(page);
      await ui.sidebarEdge.press("ArrowRight");
      const width = await ui.sidebarEdge.getAttribute("aria-valuenow");
      await ui.sidebarToggle.click();
      await page.setViewportSize({ width: 780, height: 740 });
      const launch = ui.rail.getByRole("button", { name: "Add host", exact: true });
      await expect(launch).toBeVisible();
      const check = await watchLayout(page);
      await launch.press("Enter");
      const dialog = ui.addHostDialog;
      await dialog.getByRole("textbox", { name: "Quick connect" }).fill("alice@draft.test");
      await dialog.getByRole("tab", { name: "File or cloud" }).click();
      await page.keyboard.press("Escape");
      await page.getByRole("button", { name: "Discard", exact: true }).click();
      await expect(launch).toBeFocused();
      await launch.press("Space");
      await dialog.getByRole("button", { name: "Cancel", exact: true }).click();
      await expect(launch).toBeFocused();
      await check();
      await page.setViewportSize({ width: 1200, height: 760 });
      await ui.sidebarToggle.click();
      await expect(ui.sidebarEdge).toHaveAttribute("aria-valuenow", String(width));
      const expanded = await watchLayout(page);
      await ui.addHostButton.click();
      await expect(dialog).toBeVisible();
      await page.keyboard.press("Escape");
      await expanded();
    });
  });
}
