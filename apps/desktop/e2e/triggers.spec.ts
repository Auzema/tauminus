// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Triggers against the in-memory library in `src/ipc/fake-triggers.ts`,
// on the fake shell in `src/ipc/fake.ts`.

import { type Page, expect, test } from "@playwright/test";
import { dialogs, frame, palette as palettePage, settings as settingsPage } from "./pages/index.ts";

const screen = (page: Page) => frame(page).focusedScreen;
const sets = (page: Page) => dialogs(page).named("Settings");
const sidebar = (page: Page) => frame(page).sidebar;

async function palette(page: Page, command: string) {
  await palettePage(page).run(command, { focused: true });
}

async function openHighlights(page: Page) {
  await palette(page, "Highlight sets and triggers");
  await settingsPage(page).unfold("Highlights");
}

async function run(page: Page, command: string) {
  await expect(frame(page).terminalInput).toBeFocused();
  await page.keyboard.type(command);
  await page.keyboard.press("Enter");
}

/** A set for every session with one rule doing `action`. */
async function rule(
  page: Page,
  pattern: string,
  action: string,
  fill?: (dialog: ReturnType<typeof sets>) => Promise<void>,
  enableSend = true,
) {
  await openHighlights(page);
  await sets(page).getByRole("button", { name: "New set" }).click();
  await sets(page).getByLabel("Name", { exact: true }).fill("Watch");
  await sets(page).getByLabel("Rule 1 pattern").fill(pattern);
  await sets(page).getByRole("button", { name: "Rule 1 action" }).click();
  await page.getByRole("option", { name: action, exact: true }).click();
  if (action === "Send text") {
    const enabled = sets(page).getByLabel("Enable Rule 1");
    await expect(enabled).not.toBeChecked();
    if (enableSend) await enabled.check();
  }
  await fill?.(sets(page));
  await sets(page).getByRole("button", { name: "Save" }).click();
  await sets(page).getByLabel("Apply Watch to every session").check();
  await sets(page).getByRole("button", { name: "Close" }).click();
}

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await expect(screen(page)).toContainText("$");
});

test("a notify rule tells the user what matched, and where", async ({ page }) => {
  await rule(page, "^deploy done", "Notify me", async (dialog) => {
    await dialog.getByLabel("Rule 1 name").fill("Deploys");
  });
  const notice = sidebar(page).getByRole("status");
  const start = new Date("2026-01-01T12:00:00Z");
  await page.clock.setFixedTime(start);
  await run(page, "echo deploy done first");
  await expect(notice).toContainText("Deploys on Terminal: “deploy done first”");
  await page.clock.setFixedTime(new Date(start.getTime() + 4999));
  await run(page, "echo deploy done second");
  await expect(screen(page)).toContainText("deploy done second");
  // Let the terminal's rule scan finish with the app clock still inside the interval.
  await page.waitForTimeout(800);
  await expect(notice).toContainText("deploy done first");
  await page.clock.setFixedTime(new Date(start.getTime() + 5000));
  await run(page, "echo deploy done third");
  await expect(notice).toContainText("deploy done third");
});

test("a capture rule keeps the line, with the secret hidden", async ({ page }) => {
  await rule(page, "^login ok", "Keep the line");
  await run(page, "echo login ok token=abc123");
  await expect(screen(page)).toContainText("login ok token=abc123");
  await frame(page).tabs.first().click({ button: "right" });
  await page.getByRole("menuitem", { name: "Session", exact: true }).click();
  await page.getByRole("menuitem", { name: "Captured Lines" }).click();
  const panel = page.getByRole("region", { name: "Captured lines" });
  await expect(panel.getByRole("button", { name: "Close" })).toBeFocused();
  const captured = panel.getByRole("list", { name: "Captured lines" });
  await expect(captured).toContainText("login ok token=");
  await expect(captured).not.toContainText("abc123");
  await panel.getByRole("button", { name: "Clear" }).click();
  await expect(captured.getByRole("listitem")).toHaveCount(0);
});

test("saving a send rule leaves it inactive until explicitly enabled", async ({ page }) => {
  await rule(
    page,
    String.raw`Continue\? \[y/N\]`,
    "Send text",
    async (dialog) => {
      await dialog.getByLabel("Rule 1 text to send").fill("yes");
    },
    false,
  );
  await run(page, "ask Continue? [y/N]");
  await expect(screen(page)).toContainText("Continue? [y/N]");
  await page.waitForTimeout(800);
  await page.keyboard.type("manual");
  await page.keyboard.press("Enter");
  await expect(screen(page)).toContainText("answer: manual");
  await expect(screen(page)).not.toContainText("answer: yes");
});

test("a send rule answers a question waiting on the screen, once", async ({ page }) => {
  await rule(page, String.raw`Continue\? \[y/N\]`, "Send text", async (dialog) => {
    await dialog.getByLabel("Rule 1 text to send").fill("yes");
  });
  await run(page, "ask Continue? [y/N]");
  await expect(screen(page)).toContainText("answer: yes");
  // The question, now a finished line, does not answer again.
  await page.waitForTimeout(800);
  await expect(screen(page).getByText("answer: yes")).toHaveCount(1);
});

test("a send rule waits while the user types", async ({ page }) => {
  await rule(page, String.raw`Continue\? \[y/N\]`, "Send text", async (dialog) => {
    await dialog.getByLabel("Rule 1 text to send").fill("yes");
  });
  await run(page, "ask Continue? [y/N]");
  // Typed before the rule's quiet time ran out: the rule keeps off the line.
  await page.keyboard.type("n");
  await page.waitForTimeout(800);
  await page.keyboard.press("Enter");
  await expect(screen(page)).toContainText("answer: n");
  await expect(screen(page)).not.toContainText("answer: yes");
  await expect(screen(page)).not.toContainText("answer: nyes");
});

test("a send rule types nothing at a password prompt", async ({ page }) => {
  await rule(page, String.raw`^\$ sudo$`, "Send text", async (dialog) => {
    await dialog.getByLabel("Rule 1 text to send").fill("hunter2");
  });
  await run(page, "sudo");
  await expect(screen(page)).toContainText("[sudo] password for me:");
  // A typed password would end the prompt and bring the next one.
  await page.waitForTimeout(800);
  await expect(screen(page)).not.toContainText("$ echo");
  const rows = await screen(page).innerText();
  expect(rows.trimEnd().endsWith("[sudo] password for me:")).toBe(true);
});

test("closing captured lines restores the previous inspector and its draft", async ({ page }) => {
  await page.addInitScript(() => {
    window.tauminusSeed = {
      groups: [],
      hosts: [],
      projects: [],
      folders: [{ host: null, path: "/demo" }],
    };
  });
  await page.reload();
  await page.getByRole("button", { name: "Add project on This computer" }).click();
  const project = dialogs(page).named("Add project");
  await project.getByRole("textbox", { name: "Folder" }).fill("/demo");
  await project.getByRole("textbox", { name: "Name" }).fill("Draft");
  await project.getByRole("button", { name: "Add project", exact: true }).click();
  const inspector = page.getByRole("region", { name: "Project Inspector" });
  await inspector.getByRole("tab", { name: "Changes" }).click();
  const message = inspector.getByRole("textbox", { name: /Commit message/ });
  await message.fill("Keep this commit draft");
  await palettePage(page).runFromHeader("Captured lines");
  const close = page
    .getByRole("region", { name: "Captured lines" })
    .getByRole("button", { name: "Close" });
  await expect(close).toBeFocused();
  await close.press("Enter");
  await expect(inspector.getByRole("tab", { name: "Changes" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(message).toHaveValue("Keep this commit draft");
});

test("closing captured lines on a phone dismisses the sheet and focuses the terminal", async ({
  page,
}) => {
  await page.setViewportSize({ width: 480, height: 760 });
  await palettePage(page).runFromHeader("Captured lines");
  const sheet = frame(page).inspectorSheet;
  const close = sheet
    .getByRole("region", { name: "Captured lines" })
    .getByRole("button", { name: "Close" });
  await expect(close).toBeFocused();
  await close.press("Enter");
  await expect(sheet).toHaveCount(0);
  await expect(frame(page).terminalInput).toBeFocused();
});
