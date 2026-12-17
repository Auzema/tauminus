// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Broadcast input: what is typed in one selected pane goes to the others,
// Ctrl+C at once; and a snippet run on several saved hosts, one pane each.

import { type Page, expect, test } from "@playwright/test";
import { dialogs, frame, palette as palettePage } from "./pages/index.ts";

const panes = (page: Page) => frame(page).panes;
const screenOf = (page: Page, index: number) => panes(page).nth(index).locator(".xterm-rows");

async function palette(page: Page, command: string) {
  await palettePage(page).run(command);
}

async function connect(page: Page, name: string) {
  const app = frame(page);
  await app.addHost({ name, address: "prompt.test", user: name });
  await app.connectHost(name);
  await dialogs(page).trustOnce.click();
  const password = dialogs(page).passwordFor(name);
  await password.getByLabel("Password", { exact: true }).fill("secret");
  await password.getByLabel("Password", { exact: true }).press("Enter");
  await expect(app.focusedScreen).toContainText("Welcome to prompt.test");
}

async function openTerminal(page: Page) {
  await page.goto("/");
  await expect(screenOf(page, 0)).toContainText("$");
}

test("typing in one pane of a broadcast reaches the others, and Ctrl+C at once", async ({
  page,
}) => {
  await openTerminal(page);
  await palette(page, "Split pane right");
  await expect(panes(page)).toHaveCount(2);
  await expect(screenOf(page, 1)).toContainText("$");
  await palette(page, "Broadcast input to every pane in this tab");
  await expect(page.getByTestId("broadcast-badge")).toHaveCount(2);

  await page.keyboard.type("echo half");
  await page.keyboard.press("Control+C");
  await page.keyboard.type("echo both");
  await page.keyboard.press("Enter");
  // Rows join without breaks: the output, then the next prompt.
  await Promise.all(
    [0, 1].map((index) =>
      expect(screenOf(page, index)).toContainText("echo half^C$ echo bothboth$"),
    ),
  );

  await palette(page, "Stop broadcasting input");
  await expect(page.getByTestId("broadcast-badge")).toHaveCount(0);
  await page.keyboard.type("echo alone");
  await page.keyboard.press("Enter");
  await expect(screenOf(page, 1)).toContainText("alone");
  await expect(screenOf(page, 0)).not.toContainText("alone");
});

test("authentication input stays local when both broadcast panes ask for it", async ({ page }) => {
  await page.clock.install();
  await openTerminal(page);
  const app = frame(page);
  await app.sidebarAction("Vault");
  const vault = dialogs(page).vault;
  await vault.getByLabel("Master password").fill("broadcast test vault");
  await vault.getByLabel("Repeat it").fill("broadcast test vault");
  await vault.getByRole("button", { name: "Create vault" }).click();
  await vault.getByRole("button", { name: "Close" }).click();
  await palette(page, "Split pane right");
  await expect(screenOf(page, 1)).toContainText("$");
  await palette(page, "Broadcast input to every pane in this tab");
  await expect(page.getByTestId("broadcast-badge")).toHaveCount(2);

  await page.keyboard.type("sudo");
  await page.keyboard.press("Enter");
  await Promise.all(
    [0, 1].map((index) => expect(screenOf(page, index)).toContainText("password for me:")),
  );

  await expect(app.inputOf(app.panes.nth(1))).toBeFocused();
  await page.keyboard.type("hunter2");
  await page.keyboard.press("Enter");
  await expect(screenOf(page, 1)).toContainText("sudo: ok");
  await expect(page.getByRole("status").or(page.getByRole("alert")).first()).toContainText(
    /Broadcast (held a secret back|skipped .*waiting for authentication)/,
  );
  await expect(screenOf(page, 0)).not.toContainText("sudo: ok");

  await panes(page).nth(0).locator(".xterm-screen").click();
  await expect(app.inputOf(app.panes.nth(0))).toBeFocused();
  await page.keyboard.type("another-test-password");
  await page.keyboard.press("Enter");
  await expect(screenOf(page, 0)).toContainText("sudo: ok");

  // The password prompt keeps the next 500 ms of type-ahead local, even after sudo succeeds.
  await page.clock.runFor(500);
  await expect(screenOf(page, 1)).not.toContainText("another-test-password");
  await expect(app.inputOf(app.panes.nth(0))).toBeFocused();
  await page.keyboard.type("echo after");
  await expect(screenOf(page, 0)).toContainText("echo after");
  await page.keyboard.press("Enter");
  await Promise.all(
    [0, 1].map((index) => expect(screenOf(page, index)).toContainText("echo afterafter$")),
  );
  // Starting the following command flushes the previous line to history.
  await page.keyboard.type("echo done");
  await expect(screenOf(page, 0)).toContainText("echo done");
  await page.keyboard.press("Enter");
  const history = dialogs(page).named("Host tools");
  const commands = history.getByRole("list", { name: "Commands" });
  await expect(async () => {
    if (await history.count()) await history.getByRole("button", { name: "Close" }).click();
    await page.keyboard.press("Control+Shift+R");
    await expect(commands).toContainText("echo after", { timeout: 1000 });
  }).toPass();
  const query = history.getByLabel("Search commands and output");
  // Each search settles before the next one is typed.
  /* oxlint-disable no-await-in-loop */
  for (const password of ["hunter2", "another-test-password"]) {
    await query.fill(password);
    await expect(history.getByText("No commands match.")).toBeVisible();
    await query.fill("after");
    await expect(commands).toContainText("echo after");
  }
  /* oxlint-enable no-await-in-loop */
});

test("a snippet runs on several saved hosts, one pane each", async ({ page }) => {
  await openTerminal(page);
  const app = frame(page);
  await connect(page, "web1");
  await connect(page, "web2");
  await palette(page, "Snippets");
  const tools = dialogs(page).hostTools;
  const panel = tools.getByRole("tabpanel", { name: "Snippets" });
  await tools.getByRole("button", { name: "Target host", exact: true }).click();
  await page.getByRole("option", { name: /^web2/u }).click();
  await panel.getByRole("button", { name: "New snippet" }).click();
  const editor = panel.getByRole("form", { name: "New snippet" });
  await editor.getByLabel("Name", { exact: true }).fill("hello");
  await editor.getByLabel("Command").fill("echo hello from {{who:all}}");
  await editor.getByRole("button", { name: "Save" }).click();
  await panel.getByRole("button", { name: "Run on sessions" }).click();
  await panel.getByLabel("Include other hosts").check();
  await panel
    .getByRole("group", { name: /^web1 ·/ })
    .getByRole("checkbox")
    .check();
  await panel
    .getByRole("group", { name: /^web2 ·/ })
    .getByRole("checkbox")
    .check();
  const form = panel.getByRole("form", { name: "Run on sessions hello" });
  await form.getByLabel("who").fill("both");
  await form.getByRole("button", { name: "Run on sessions" }).click();
  const results = panel.getByRole("region", { name: "Snippet results" });
  await expect(results.getByRole("listitem").filter({ hasText: "sent" })).toHaveCount(2);
  await tools.getByRole("button", { name: "Close", exact: true }).click();
  const output = "echo hello from bothhello from both$";
  await expect(app.tab({ name: /^web2/ })).toHaveAttribute("aria-selected", "true");
  await expect(app.focusedScreen).toContainText(output);
  await palette(page, "go to web1");
  await expect(app.tab({ name: /^web1/ })).toHaveAttribute("aria-selected", "true");
  await expect(app.focusedScreen).toContainText(output);
  await expect(page.getByTestId("broadcast-badge")).toHaveCount(0);
});
