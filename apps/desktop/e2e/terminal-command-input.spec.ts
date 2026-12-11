// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The command input under a shell pane and its commands as blocks, against
// the fake shell, whose `integrate` makes its prompts carry OSC 133 marks.

import { type Page, expect, test } from "@playwright/test";

import { commandInput } from "./pages/command-input.ts";
import { frame } from "./pages/index.ts";

const screen = (page: Page) => frame(page).focusedScreen;

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await frame(page).ready();
});

test("a shell that marks no prompts keeps the plain terminal", async ({ page }) => {
  await frame(page).run("echo plain");
  await expect(screen(page)).toContainText("plain");
  await expect(commandInput(page).strip).toHaveCount(0);
});

test("runs commands from the input as blocks with their folder, time and copy actions", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  const input = commandInput(page);
  await frame(page).run("integrate");
  await input.ready();
  // The user typed in the terminal: it keeps the keys until they use the input.
  await expect(frame(page).terminalInput).toBeFocused();
  await input.field.click();
  await expect(input.field).toBeFocused();
  await page.keyboard.type("echo one");
  await expect(input.strip.locator(".sh-cmd")).toHaveText("echo");
  await page.keyboard.press("Enter");
  await expect(screen(page)).toContainText("one");
  // The next prompt brings the keys back to the input.
  await expect(input.field).toBeFocused();
  await expect(input.field).toHaveValue("");

  await input.hoverText("one");
  await expect(input.block).toBeVisible();
  await input.block.getByRole("button", { name: "Copy output" }).click();
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe("one");
  await input.block.getByRole("button", { name: "Copy command" }).click();
  await expect.poll(() => page.evaluate(() => navigator.clipboard.readText())).toBe("echo one");
});

test("Shift+Enter adds a line, Enter runs them all, and Up recalls a command", async ({ page }) => {
  const input = commandInput(page);
  await frame(page).run("integrate");
  await input.ready();
  await input.field.click();
  await page.keyboard.type("echo first");
  await page.keyboard.press("Shift+Enter");
  await page.keyboard.type("echo second");
  await expect(input.strip).toContainText("Enter runs all 2 lines.");
  await expect(screen(page)).not.toContainText("first");
  await page.keyboard.press("Enter");
  await expect(screen(page)).toContainText("second");
  await expect(input.field).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(input.field).toHaveValue("echo first\necho second");
});

test("a pasted command keeps its lines and does not run", async ({ page }) => {
  const input = commandInput(page);
  await frame(page).run("integrate");
  await input.ready();
  await input.field.click();
  await input.field.evaluate((field) => {
    const data = new DataTransfer();
    data.setData("text/plain", "echo pasted-a\r\necho pasted-b");
    field.dispatchEvent(
      new ClipboardEvent("paste", { clipboardData: data, bubbles: true, cancelable: true }),
    );
  });
  await expect(input.field).toHaveValue("echo pasted-a\necho pasted-b");
  await expect(screen(page)).not.toContainText("pasted-a");
});

test("steps aside for a program in front of the shell, and Escape hands keys to the terminal", async ({
  page,
}) => {
  const input = commandInput(page);
  await frame(page).run("integrate");
  await input.ready();
  await input.field.click();
  await page.keyboard.type("claude");
  await page.keyboard.press("Enter");
  await expect(screen(page)).toContainText("type /exit to leave");
  await expect(input.strip).toHaveAttribute("data-active", "false");
  await expect(frame(page).terminalInput).toBeFocused();
  await page.keyboard.type("/exit");
  await page.keyboard.press("Enter");
  await expect(input.strip).toHaveAttribute("data-active", "true");
  await expect(input.field).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(frame(page).terminalInput).toBeFocused();
  await page.keyboard.type("echo typed");
  await expect(input.strip).toHaveAttribute("data-active", "false");
  await page.keyboard.press("Enter");
  await expect(screen(page)).toContainText("typed");
  await expect(frame(page).terminalInput).toBeFocused();
});
