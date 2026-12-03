// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";

import { bootScenario } from "./fixtures/index.ts";
import { frame, palette } from "./pages/index.ts";

test("the launcher stays beneath New tab and returns focus on dismissal", async ({ page }) => {
  await bootScenario(page, "ten-hosts");
  const opener = frame(page).newTabButton;
  await opener.click();
  const launcher = page.getByRole("menu", { name: "New tab" });
  await expect(launcher).toBeVisible();
  const button = await opener.boundingBox();
  const menu = await launcher.boundingBox();
  expect(button).not.toBeNull();
  expect(menu).not.toBeNull();
  expect(menu!.y).toBeGreaterThanOrEqual(button!.y + button!.height);
  expect(menu!.x + menu!.width).toBeGreaterThanOrEqual(button!.x);

  await page.keyboard.press("Escape");
  await expect(launcher).toBeHidden();
  await expect(opener).toBeFocused();

  await opener.click();
  await frame(page).statusBar.click();
  await expect(launcher).toBeHidden();
  await expect(opener).toBeFocused();
});

test("disabled actions explain why and take arrow-key focus", async ({ page }) => {
  await bootScenario(page, "ten-hosts");
  await frame(page).newTabButton.click();
  const launcher = page.getByRole("menu", { name: "New tab" });
  const terminal = launcher.getByRole("group", { name: "Terminal" });
  const first = terminal.getByRole("menuitem").first();
  const agents = launcher.getByRole("group", { name: "Coding agents" });
  const preview = launcher.getByRole("menuitem", { name: "Web preview" });
  const settings = launcher.getByRole("menuitem", { name: "Host settings" });

  await expect(first).toContainText("default");
  await expect(first).toBeFocused();
  await expect(launcher.getByRole("menuitem", { name: /Open (file|diff)/u })).toHaveCount(0);
  await page.keyboard.press("End");
  await expect(settings).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(preview).toBeFocused();
  await expect(preview).toHaveAttribute("aria-disabled", "true");
  await expect(preview).toHaveAccessibleDescription(/M8-11/u);
  await page.keyboard.press("ArrowUp");
  const agent = agents.getByRole("menuitem").last();
  await expect(agent).toBeFocused();
  await expect(agent).toHaveAccessibleDescription(/M5-07/u);
  await page.keyboard.press("Enter");
  await expect(launcher).toBeVisible();
  await page.keyboard.press("ArrowDown");
  await expect(preview).toBeFocused();
  await page.keyboard.press("Home");
  await expect(first).toBeFocused();
});

test("the disconnected host explains why its terminal is unavailable and opens its settings", async ({
  page,
}) => {
  await bootScenario(page, "ten-hosts");
  const ui = frame(page);
  const host = ui.host("staging");
  if ((await host.getAttribute("aria-expanded")) === "false") {
    await host.press("ArrowRight");
  }
  await ui.project("api").click();
  await ui.newTabButton.click();
  const launcher = page.getByRole("menu", { name: "New tab" });
  await expect(launcher).toContainText("staging");
  await expect(launcher).toContainText("/srv/api");
  const shell = launcher.getByRole("menuitem", { name: "Login shell" });
  await expect(shell).toHaveAttribute("aria-disabled", "true");
  await expect(shell).toHaveAccessibleDescription("staging is disconnected default");
  await launcher.getByRole("menuitem", { name: "Host settings" }).click();
  const settings = page.getByRole("dialog", { name: "Settings" });
  await expect(settings).toContainText("Host scope for staging");
  await expect(settings.getByRole("button", { name: "Terminal", exact: true })).toHaveAttribute(
    "aria-current",
    "page",
  );
});

test("chooses a shell for a local project while the next terminal uses the default", async ({
  page,
}) => {
  await bootScenario(page, "ten-hosts");
  const ui = frame(page);
  await ui.project("tauminus").click();
  await ui.newTabButton.click();
  const launcher = page.getByRole("menu", { name: "New tab" });
  await expect(launcher).toContainText("This computer");
  await expect(launcher).toContainText("C:\\work\\tauminus");
  await launcher.getByRole("menuitem", { name: "sh", exact: true }).click();
  await expect(ui.tabs).toHaveCount(1);
  await page.keyboard.type("pwd");
  await page.keyboard.press("Enter");
  await expect(ui.focusedScreen).toContainText("C:\\work\\tauminus");
  await page.keyboard.type('echo "$0"');
  await page.keyboard.press("Enter");
  await expect(ui.focusedScreen).toContainText(/echo "\$0"\s*sh/u);

  await page.keyboard.press("Control+Shift+T");
  await expect(ui.tabs).toHaveCount(2);
  await page.keyboard.type('echo "$0"');
  await page.keyboard.press("Enter");
  await expect(ui.focusedScreen).toContainText(/echo "\$0"\s*bash/u);
});

test("the palette command opens the launcher and This computer's Terminal settings", async ({
  page,
}) => {
  await page.goto("/");
  const ui = frame(page);
  await ui.ready();
  const search = palette(page);
  await search.open();
  await search.input.fill("New tab");
  await expect(search.options.first()).toHaveAccessibleName("New tab");
  await expect(search.options.first().locator("kbd")).toHaveCount(0);
  await search.input.press("Enter");
  await expect(ui.tabs).toHaveCount(1);
  const menu = page.getByRole("menu", { name: "New tab" });
  await expect(menu).toBeVisible();
  await menu.getByRole("menuitem", { name: "Host settings" }).click();
  const settings = page.getByRole("dialog", { name: "Settings" });
  await expect(settings).toContainText("Host scope for This computer");
  await expect(settings.getByRole("button", { name: "Terminal", exact: true })).toHaveAttribute(
    "aria-current",
    "page",
  );
});

test("a project row opens the launcher for that project", async ({ page }) => {
  await bootScenario(page, "ten-hosts");
  const ui = frame(page);
  const project = ui.project("tauminus");
  await project.press("Shift+F10");
  const rowMenu = page.getByRole("menu", { name: "Actions for tauminus" });
  await rowMenu.getByRole("menuitem", { name: "New tab…" }).click();

  const launcher = page.getByRole("menu", { name: "New tab" });
  await expect(rowMenu).toBeHidden();
  await expect(launcher).toContainText("C:\\work\\tauminus");
  await launcher.getByRole("menuitem", { name: "sh", exact: true }).click();
  await page.keyboard.type("pwd");
  await page.keyboard.press("Enter");
  await expect(ui.focusedScreen).toContainText("C:\\work\\tauminus");
});
