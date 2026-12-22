// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Highlight sets against the in-memory library in `src/ipc/fake-triggers.ts`.

import { type Locator, type Page, expect, test } from "@playwright/test";
import { dialogs, frame, palette as palettePage, settings as settingsPage } from "./pages/index.ts";

const screen = (page: Page) => frame(page).focusedScreen;
const dialog = (page: Page) => dialogs(page).named("Settings");

async function palette(page: Page, command: string) {
  await palettePage(page).run(command, { focused: true });
}

async function openHighlights(page: Page) {
  await palette(page, "Highlight sets and triggers");
  await settingsPage(page).unfold("Highlights");
}

/** Picks the option labelled `option` in the app-drawn dropdown named `name`. */
async function pick(scope: Locator, name: string, option: string) {
  await scope.getByRole("button", { name, exact: true }).click();
  await scope
    .page()
    .getByRole("listbox")
    .getByRole("option", { name: option, exact: true })
    .click();
}

async function run(page: Page, command: string) {
  await expect(frame(page).terminalInput).toBeFocused();
  await page.keyboard.type(command);
  await page.keyboard.press("Enter");
}

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await expect(screen(page)).toContainText("$");
});

/** Cells a decoration colours in the focused pane, by their text. */
const coloured = (page: Page) => screen(page).locator("span.xterm-decoration-top");

async function newSet(page: Page, name: string, pattern: string) {
  await openHighlights(page);
  await dialog(page).getByRole("button", { name: "New set" }).click();
  await dialog(page).getByLabel("Name", { exact: true }).fill(name);
  await dialog(page).getByLabel("Rule 1 pattern").fill(pattern);
  await pick(dialog(page), "Rule 1 background", "Yellow");
  await dialog(page).getByRole("button", { name: "Save" }).click();
  await expect(dialog(page).getByRole("list", { name: "Highlight sets" })).toContainText(name);
}

/** The theme's ANSI yellow, as the browser computes it, which "Yellow" names. */
async function themeYellow(page: Page): Promise<string> {
  return page.evaluate(() => {
    const probe = document.createElement("span");
    probe.style.color = getComputedStyle(document.documentElement).getPropertyValue(
      "--terminal-yellow",
    );
    document.body.append(probe);
    const rgb = getComputedStyle(probe).color;
    probe.remove();
    return rgb;
  });
}

test("a set applied to every session colours what it matches, in every pane", async ({ page }) => {
  await newSet(page, "Errors", "ERROR|FAIL\\w*");
  await dialog(page).getByLabel("Apply Errors to every session").check();
  await dialog(page).getByRole("button", { name: "Close" }).click();
  await run(page, "echo an ERROR, then FAILED");
  await expect(coloured(page)).toHaveCount(2 * "ERRORFAILED".length);
  await expect(coloured(page).first()).toHaveCSS("background-color", await themeYellow(page));

  // Not applied any more: the colour goes, without new output.
  await openHighlights(page);
  await dialog(page).getByLabel("Apply Errors to every session").uncheck();
  await dialog(page).getByRole("button", { name: "Close" }).click();
  await expect(coloured(page)).toHaveCount(0);
});

test("a pattern that cannot be one says why before it is saved", async ({ page }) => {
  await openHighlights(page);
  await dialog(page).getByRole("button", { name: "New set" }).click();
  await dialog(page).getByLabel("Name", { exact: true }).fill("Broken");
  await dialog(page).getByLabel("Rule 1 pattern").fill("(a)\\1");
  await expect(dialog(page).getByRole("alert")).toContainText("not valid");
  await dialog(page).getByRole("button", { name: "Save" }).click();
  await expect(dialog(page).getByRole("alert").first()).toBeVisible();
  await expect(dialog(page).getByRole("listitem").filter({ hasText: "Broken" })).toHaveCount(0);
});

async function checkRemoteOnly(page: Page) {
  // The local pane names no set.
  await frame(page).focusedPane.click();
  await run(page, "echo local ERROR");
  await expect(screen(page)).toContainText("local ERROR");

  await frame(page).connectHost("prompt");
  await dialogs(page).trustOnce.click();
  const password = dialogs(page).named("Password for alice@prompt.test");
  await password.getByLabel("Password", { exact: true }).fill("secret");
  await password.getByLabel("Password", { exact: true }).press("Enter");
  await expect(screen(page)).toContainText("Welcome to prompt.test");
  await run(page, "echo remote ERROR");
  await expect(coloured(page)).toHaveCount(2 * "ERROR".length);

  // Home's tab is in Home's strip.
  await frame(page).project("Home").click();
  await expect(screen(page)).toContainText("local ERROR");
  // Give a scan time to run, then check it found nothing to colour.
  await page.waitForTimeout(500);
  await expect(coloured(page)).toHaveCount(0);
}

test("a group's set colours its hosts' panes and no other", async ({ page }) => {
  await newSet(page, "Errors", "ERROR");
  await dialog(page).getByRole("button", { name: "Close" }).click();
  await frame(page).importSshConfig();
  await frame(page).hostAction("prompt", "Edit group");
  const group = dialogs(page).hostTools;
  await expect(group.getByRole("heading", { name: "Edit group SSH config" })).toBeVisible();
  await group.getByText("Highlight sets", { exact: true }).click();
  await pick(group, "Add a highlight set", "Errors");
  await expect(group.getByRole("list", { name: "Highlight sets" })).toContainText("Errors");
  await group.getByRole("button", { name: "Save" }).click();
  await frame(page).closeHostTools();

  await checkRemoteOnly(page);
});

test("assigning a set in Host scope colours only the assigned host's pane", async ({ page }) => {
  await frame(page).importSshConfig();
  await frame(page).focusedPane.click();
  await newSet(page, "Errors", "ERROR");
  await dialog(page).getByRole("button", { name: "Settings scope" }).click();
  await page.getByRole("option", { name: "Host: prompt", exact: true }).click();
  const assignments = dialog(page).getByRole("group", { name: "Sets for prompt" });
  await assignments.getByText("Highlight sets", { exact: true }).click();
  await pick(assignments, "Add a highlight set", "Errors");
  await expect(assignments.getByRole("list")).toContainText("Errors");
  await dialog(page).getByRole("button", { name: "Close" }).click();
  await checkRemoteOnly(page);
});

test("unsaved rules survive Settings navigation and Keep editing", async ({ page }) => {
  await frame(page).importSshConfig();
  await frame(page).focusedPane.click();
  await openHighlights(page);
  const settings = dialog(page);
  await settings.getByRole("button", { name: "New set" }).click();
  const name = settings.getByLabel("Name", { exact: true });
  const pattern = settings.getByLabel("Rule 1 pattern");
  await name.fill("Draft set");
  await pattern.fill("WARN|ERROR");
  await page.keyboard.press("Escape");
  await settings.getByRole("button", { name: "Keep editing" }).click();
  await expect(name).toHaveValue("Draft set");
  await settings.getByRole("button", { name: "Close", exact: true }).click();
  await settings.getByRole("button", { name: "Keep editing" }).click();
  await settings.getByRole("button", { name: "Appearance & preferences", exact: true }).click();
  await settings.getByRole("button", { name: "Notifications", exact: true }).click();
  await settings.getByRole("button", { name: "Settings scope" }).click();
  await page.getByRole("option", { name: "Host: prompt", exact: true }).click();
  await settings.getByRole("button", { name: "Settings scope" }).click();
  await page.getByRole("option", { name: /^App: /u }).click();
  await expect(name).toHaveValue("Draft set");
  await expect(pattern).toHaveValue("WARN|ERROR");
  await settings.getByRole("button", { name: "Save", exact: true }).click();
  await expect(settings.getByRole("list", { name: "Highlight sets" })).toContainText("Draft set");
  await settings.getByRole("button", { name: "Close", exact: true }).click();
  await expect(settings).toHaveCount(0);
});
