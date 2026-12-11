// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Page } from "@playwright/test";
import { dialogs, frame, palette } from "./pages/index.ts";

async function open(page: Page) {
  await palette(page).run("Snippets");
  return page.getByRole("tabpanel", { name: "Snippets" });
}

async function create(page: Page, name: string, body: string, description = "") {
  const panel = await open(page);
  await panel.getByRole("button", { name: "New snippet" }).click();
  const form = panel.getByRole("form", { name: "New snippet" });
  await form.getByLabel("Name", { exact: true }).fill(name);
  await form.getByLabel("Description").fill(description);
  await form.getByLabel("Folder").fill("Operations");
  await form.getByLabel("Command").fill(body);
  await form.getByRole("button", { name: "Save" }).click();
  await expect(form).toHaveCount(0);
  return panel;
}

test.beforeEach(async ({ page }) => {
  await page.goto("/", { waitUntil: "domcontentloaded" });
  await expect(frame(page).focusedScreen).toContainText("$");
});

test("edits a searchable folder entry inline and requires both variables before running", async ({
  page,
}) => {
  const panel = await create(page, "Echo", "echo {{one}} {{two}}", "Sample command");
  await panel.getByRole("searchbox").fill("sample");
  await panel.getByRole("button", { name: "Edit Echo" }).click();
  await expect(page.getByRole("dialog")).toHaveCount(1);
  await panel.getByLabel("Description").fill("Pair of values");
  await panel.getByRole("button", { name: "Save" }).click();
  await expect(panel.getByText("No matching snippets.")).toBeVisible();
  await panel.getByRole("searchbox").fill("Pair");
  await panel.getByRole("button", { name: "Run on This computer" }).click();
  const run = panel.getByRole("button", { name: "Run", exact: true });
  await panel.getByLabel("one", { exact: true }).fill("first");
  await expect(run).toBeDisabled();
  await panel.getByLabel("two", { exact: true }).fill("second");
  await run.click();
  await expect(panel.getByRole("region", { name: "Snippet results" })).toContainText("sent");
  await page
    .getByRole("dialog", { name: "Host tools" })
    .getByRole("button", { name: "Close", exact: true })
    .click();
  await expect(frame(page).focusedScreen).toContainText("first second");
});

test("Paste leaves Enter to the user and stages a multiline edit without sending any line", async ({
  page,
}) => {
  const panel = await create(page, "Two lines", "echo untouched\necho second");
  await panel.getByRole("button", { name: "Paste", exact: true }).click();
  const paste = panel.getByRole("button", { name: "Paste on input line" });
  await expect(paste).toBeDisabled();
  await panel.getByLabel("Edit to one line before pasting").fill("echo staged");
  await paste.click();
  await expect(panel.getByRole("region", { name: "Snippet results" })).toContainText("sent");
  await page
    .getByRole("dialog", { name: "Host tools" })
    .getByRole("button", { name: "Close", exact: true })
    .click();
  await expect(frame(page).focusedScreen).toContainText("echo staged");
  await expect(frame(page).focusedScreen).not.toContainText("untouched");
});

test("a target without an open session offers to open one", async ({ page }) => {
  await frame(page).addHost({ name: "db", address: "prompt.test", user: "ops" });
  const panel = await open(page);
  const hostTools = page.getByRole("dialog", { name: "Host tools" });
  await hostTools.getByRole("button", { name: "Target host", exact: true }).click();
  await page.getByRole("option", { name: /^db/u }).click();
  await expect(panel.getByRole("button", { name: "Open terminal on db" })).toBeVisible();
});

test("the selected host runs its startup snippet when its first terminal opens", async ({
  page,
}) => {
  await frame(page).addHost({ name: "db", address: "prompt.test", user: "ops" });
  const panel = await create(page, "Startup", "echo started");
  const hostTools = page.getByRole("dialog", { name: "Host tools" });
  await hostTools.getByRole("button", { name: "Target host", exact: true }).click();
  await page.getByRole("option", { name: /^db/u }).click();
  await panel.getByRole("checkbox", { name: "On startup for db" }).check();
  await panel.getByRole("button", { name: "Open terminal on db" }).click();
  await dialogs(page).trustOnce.click();
  const password = dialogs(page).named("Password for ops@prompt.test");
  await password.getByLabel("Password", { exact: true }).fill("secret");
  await password.getByLabel("Password", { exact: true }).press("Enter");
  await expect(frame(page).focusedScreen).toContainText("started");
});

test("even a routine production snippet needs the typed target host name", async ({ page }) => {
  const app = frame(page);
  await app.addHost({ name: "prod-web", address: "prompt.test", user: "ops" });
  const edit = await app.editHost("prod-web");
  await edit.getByLabel(/^Tags/u).fill("prod");
  await edit.getByText("Prod guard", { exact: true }).click();
  await edit.getByRole("button", { name: "Check commands before they run", exact: true }).click();
  await page.locator('[role=option][data-value="off"]').click();
  await edit.getByRole("button", { name: "Save" }).click();
  await app.closeHostTools();
  await app.connectHost("prod-web");
  await dialogs(page).trustOnce.click();
  const password = dialogs(page).named("Password for ops@prompt.test");
  await password.getByLabel("Password", { exact: true }).fill("secret");
  await password.getByLabel("Password", { exact: true }).press("Enter");
  await expect(app.focusedScreen).toContainText("Welcome to prompt.test");
  await app.terminalInput.pressSequentially("echo prefix; ");
  const panel = await create(page, "Working directory", "pwd");
  await panel.getByRole("button", { name: "Run on prod-web" }).click();
  const results = panel.getByRole("region", { name: "Snippet results" });
  await expect(results).toContainText("skipped");
  await expect(results).toContainText("Clear the current input with Ctrl+C");
  await expect(dialogs(page).named("Confirm production command")).toHaveCount(0);
  await dialogs(page)
    .named("Host tools")
    .getByRole("button", { name: "Close", exact: true })
    .click();
  await app.terminalInput.press("Control+c");
  await open(page);
  await panel.getByRole("button", { name: "Run on prod-web" }).click();
  const guard = dialogs(page).named("Confirm production command");
  const approve = guard.getByRole("button", { name: "Run on prod-web" });
  await expect(approve).toBeDisabled();
  await guard.getByRole("textbox", { name: "Type the host name to confirm" }).fill("prod-web");
  await approve.click();
  await expect(panel.getByRole("region", { name: "Snippet results" })).toContainText("sent");
});

test("selecting three open sessions reports each one and never opens a tab", async ({ page }) => {
  const app = frame(page);
  await app.newTab();
  await app.newTab();
  await expect(app.tabs).toHaveCount(3);
  const panel = await create(page, "Host status", "pwd");
  await panel.getByRole("button", { name: "Run on sessions" }).click();
  const choices = panel.getByRole("checkbox", { name: /pane / });
  await expect(choices).toHaveCount(3);
  // Each change reads the updated selection from the preceding render.
  // oxlint-disable-next-line no-await-in-loop
  for (const choice of await choices.all()) await choice.check();
  await panel.getByRole("form").getByRole("button", { name: "Run on sessions" }).click();
  const results = panel.getByRole("region", { name: "Snippet results" });
  await expect(results.getByRole("listitem").filter({ hasText: "sent" })).toHaveCount(3);
  await expect(app.tabs).toHaveCount(3);
  await results.getByRole("button", { name: "Close results" }).click();
  await panel.getByRole("button", { name: "Delete Host status" }).click();
  await panel
    .getByRole("region", { name: "Delete snippet" })
    .getByRole("button", { name: "Delete snippet" })
    .click();
  await expect(panel.getByText("No snippets yet.")).toBeVisible();
});
