// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// A command's full output, against the fake shell, which numbers its marked
// commands as the backend does, and the in-memory store in
// `src/ipc/fake-command-outputs.ts`, which needs the shared fake vault open
// to read.

import { type Page, expect, test } from "@playwright/test";

import { commandBlocks } from "./pages/command-blocks.ts";
import { dialogs, frame, settings } from "./pages/index.ts";
import { OutputViewerPage, outputViewer } from "./pages/output-viewer.ts";

const screen = (page: Page) => frame(page).focusedScreen;
const vault = (page: Page) => dialogs(page).vault;
const history = (page: Page) => dialogs(page).named("Host tools");

async function createVault(page: Page) {
  await frame(page).sidebarAction("Vault");
  await vault(page).getByLabel("Master password").fill("correct horse");
  await vault(page).getByLabel("Repeat it").fill("correct horse");
  await vault(page).getByRole("button", { name: "Create vault" }).click();
  await vault(page).getByRole("button", { name: "Close" }).click();
}

/** Runs `command` at a marked prompt; it is recorded when the next prompt comes. */
async function run(page: Page, command: string, shows: string) {
  await frame(page).run(command);
  await expect(screen(page)).toContainText(shows);
}

/**
 * Opens the history once a row for `command` shows: one offering its full
 * output, unless `withOutput` is false.
 */
async function openHistoryWith(page: Page, command: string, withOutput = true) {
  const dialog = history(page);
  await expect(async () => {
    if ((await dialog.count()) > 0) await dialog.getByRole("button", { name: "Close" }).click();
    await page.keyboard.press("Control+Shift+R");
    const row = dialog.getByRole("listitem").filter({ hasText: command });
    await expect(withOutput ? OutputViewerPage.inRow(row) : row).toBeVisible({ timeout: 1000 });
  }).toPass();
  return dialog.getByRole("listitem").filter({ hasText: command });
}

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await frame(page).ready();
  await createVault(page);
  await run(page, "integrate", "$");
});

test("a block opens its command's whole output, which finds and copies", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const blocks = commandBlocks(page);
  const viewer = outputViewer(page);
  await run(page, "echo needle in the output", "needle in the output");
  await run(page, "echo next", "next");

  await blocks.hoverText("needle in the output");
  await expect(blocks.openOutput).toBeVisible();
  await blocks.openOutput.click();
  await expect(viewer.dialog).toBeVisible();
  await expect(viewer.screen).toContainText("needle in the output");
  await viewer.find.fill("needle");
  await viewer.find.press("Enter");
  await expect(viewer.dialog.getByText("No match")).toHaveCount(0);
  await viewer.copy.click();
  await expect
    .poll(() => page.evaluate(() => navigator.clipboard.readText()))
    .toMatch(/^needle in the output\s*$/u);
  await viewer.close();
  await expect(viewer.dialog).toHaveCount(0);
  await expect(frame(page).terminalInput).toBeFocused();
});

test("the history opens a kept output, and Settings deletes all of it", async ({ page }) => {
  const viewer = outputViewer(page);
  await run(page, "echo kept for later", "kept for later");
  await run(page, "echo next", "next");

  let row = await openHistoryWith(page, "echo kept for later");
  await OutputViewerPage.inRow(row).click();
  await expect(viewer.screen).toContainText("kept for later");
  await viewer.close();
  await history(page).getByRole("button", { name: "Close" }).click();

  const form = settings(page);
  await form.openWithShortcut();
  await form.group("History & recordings");
  await expect(OutputViewerPage.usage(form.dialog)).toBeVisible();
  await OutputViewerPage.deleteAll(form.dialog);
  await expect(form.dialog.getByText(/^Deleted \d+ full outputs?\.$/u)).toBeVisible();
  await expect(form.dialog.getByText("0 commands · 0 B")).toBeVisible();
  await page.keyboard.press("Escape");

  // The entry no longer names an output: it offers none.
  row = await openHistoryWith(page, "echo kept for later", false);
  await expect(OutputViewerPage.inRow(row)).toHaveCount(0);
});

test("with keeping off, a new session's commands keep no full output", async ({ page }) => {
  const blocks = commandBlocks(page);
  const form = settings(page);
  await form.openWithShortcut();
  await form.group("History & recordings");
  const toggle = form.dialog.getByRole("switch", { name: "Keep full command output" });
  await toggle.click();
  await expect(toggle).not.toBeChecked();
  await page.keyboard.press("Escape");

  await frame(page).newTab();
  await frame(page).ready();
  await run(page, "integrate", "$");
  await run(page, "echo not kept", "not kept");
  await run(page, "echo next", "next");
  await blocks.hoverText("not kept");
  await expect(blocks.block).toBeVisible();
  await expect(blocks.openOutput).toHaveCount(0);
});
