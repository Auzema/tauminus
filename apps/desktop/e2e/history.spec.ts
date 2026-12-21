// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The history against the in-memory one in `src/ipc/fake-history.ts`, which
// follows the shared fake vault.

import { type Page, expect, test } from "@playwright/test";
import { dialogs, frame, palette, settings } from "./pages/index.ts";

const vault = (page: Page) => dialogs(page).vault;
const history = (page: Page) => dialogs(page).named("Host tools");
const screen = (page: Page) => frame(page).focusedScreen;

async function run(page: Page, command: string) {
  // Focus comes back to the terminal a frame after a dialog closes.
  await expect(frame(page).terminalInput).toBeFocused();
  await expect(screen(page)).toContainText(/\$\s*$/u);
  await page.keyboard.type(command);
  // Enter after the echo, as a person types: the recorder takes keys the
  // screen does not show for a password typed with echo off.
  await expect(screen(page)).toContainText(command);
  await page.keyboard.press("Enter");
}

/**
 * Opens the history once it lists `command`: a command is recorded when
 * the next one starts, over IPC, so a dialog opened at once may search
 * before it lands.
 */
async function openHistoryWith(page: Page, command: string) {
  const dialog = history(page);
  await expect(async () => {
    if ((await dialog.count()) > 0) await dialog.getByRole("button", { name: "Close" }).click();
    await page.keyboard.press("Control+Shift+R");
    await expect(dialog.getByRole("list", { name: "Commands" })).toContainText(command, {
      timeout: 1000,
    });
  }).toPass();
  return dialog;
}

async function createVault(page: Page) {
  await frame(page).sidebarAction("Vault");
  await vault(page).getByLabel("Master password").fill("correct horse");
  await vault(page).getByLabel("Repeat it").fill("correct horse");
  await vault(page).getByRole("button", { name: "Create vault" }).click();
  await vault(page).getByRole("button", { name: "Close" }).click();
}

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await expect(screen(page)).toContainText("$");
});

test("finds commands by their output, filters by exit, and inserts one", async ({ page }) => {
  await createVault(page);
  await run(page, "echo needle in a haystack");
  await run(page, "fail disk full");
  await run(page, "echo done");
  const dialog = await openHistoryWith(page, "fail disk full");
  await dialog.getByLabel("Project filter").fill("other-project");
  await expect(dialog.getByText("No commands match.")).toBeVisible();
  await dialog.getByLabel("Project filter").fill("home");
  await expect(dialog.getByRole("list", { name: "Commands" })).toContainText("fail disk full");
  const session = await dialog
    .locator("datalist option")
    .filter({ hasText: "Current session" })
    .getAttribute("value");
  expect(session).toBeTruthy();
  await dialog.getByLabel("Session filter").fill("unknown-session");
  await expect(dialog.getByText("No commands match.")).toBeVisible();
  await dialog.getByLabel("Session filter").fill(session!);
  await dialog.getByLabel("Search commands and output").fill("haystack");
  const results = dialog.getByRole("list", { name: "Commands" });
  await expect(results.getByRole("listitem")).toHaveCount(1);
  await expect(results).toContainText("echo needle in a haystack");
  await results.getByRole("button", { name: "Show output" }).click();
  await expect(results.locator("pre")).toHaveText("needle in a haystack");

  await dialog.getByLabel("Search commands and output").fill("");
  await dialog.getByRole("button", { name: "Exit status", exact: true }).click();
  await page.getByRole("listbox").locator('[role=option][data-value="failure"]').click();
  await expect(results.getByRole("listitem")).toHaveCount(1);
  await expect(results).toContainText("fail disk full");
  await expect(results).toContainText("exit 2");

  await results.getByRole("button", { name: "Put on input line" }).click();
  await expect(dialog).toHaveCount(0);
  // Inserted, not run: it sits on the prompt line.
  await expect(screen(page)).toContainText("$ fail disk full");
});

test("a locked vault records but asks to unlock to search", async ({ page }) => {
  await frame(page).sidebarAction("Vault");
  await vault(page).getByLabel("Master password").fill("correct horse");
  await vault(page).getByLabel("Repeat it").fill("correct horse");
  await vault(page).getByRole("button", { name: "Create vault" }).click();
  await vault(page).getByRole("button", { name: "Lock", exact: true }).click();
  await vault(page).getByRole("button", { name: "Close" }).click();
  await run(page, "echo while locked");
  await run(page, "echo after");
  await page.keyboard.press("Control+Shift+R");
  const dialog = history(page);
  await dialog.getByRole("button", { name: "Unlock the vault" }).click();
  await vault(page).getByLabel("Master password").fill("correct horse");
  await vault(page).getByRole("button", { name: "Unlock", exact: true }).click();
  await expect(dialog.getByRole("list", { name: "Commands" })).toContainText("echo while locked");
});

test("a password typed with echo off is not recorded", async ({ page }) => {
  await createVault(page);
  await run(page, "echo visible");
  // The fake shell echoes everything, so act out echo off: the keys reach
  // the recorder but the screen shows a password prompt line only.
  await page.keyboard.type("echo Password: ");
  await expect(screen(page)).toContainText("echo Password:");
  await page.keyboard.press("Enter");
  await run(page, "echo last");
  const results = (await openHistoryWith(page, "echo visible")).getByRole("list", {
    name: "Commands",
  });
  await expect(results).not.toContainText("Password");
});

for (const ending of ["close", "exit"] as const) {
  test(`keeps project and session when a pending command flushes on ${ending}`, async ({
    page,
  }) => {
    await createVault(page);
    await page.keyboard.press("Control+Shift+T");
    await expect(frame(page).tabs).toHaveCount(2);
    await page.keyboard.press("Control+Shift+R");
    const panel = history(page);
    const sessionOption = panel.locator("datalist option").filter({ hasText: "Current session" });
    const session = await sessionOption.getAttribute("value");
    expect(session).toBeTruthy();
    await panel.getByRole("button", { name: "Close", exact: true }).click();
    const command = ending === "exit" ? "exit 17" : "ask waiting";
    await run(page, command);
    if (ending === "close") {
      await page.keyboard.press("Control+Shift+W");
      await frame(page).closeTabDialog.getByRole("button", { name: "End process" }).click();
      await expect(frame(page).tabs).toHaveCount(1);
    } else {
      await page.keyboard.press("Control+Tab");
    }
    await openHistoryWith(page, command);
    await panel.getByLabel("Project filter").fill("home");
    await panel.getByLabel("Session filter").fill(session!);
    await expect(panel.getByRole("list", { name: "Commands" })).toContainText(command);
  });
}

test("deletion names every scope and removes only the confirmed tab", async ({ page }) => {
  await createVault(page);
  await run(page, "echo keep-other-tab");
  await run(page, "echo next");
  await page.keyboard.press("Control+Shift+T");
  await expect(frame(page).tabs).toHaveCount(2);
  await run(page, "echo remove-this-tab");
  await run(page, "echo next");
  const recorded = await openHistoryWith(page, "remove-this-tab");
  await recorded.getByRole("button", { name: "Close", exact: true }).click();
  const form = settings(page);
  await form.open();
  await form.group("History & recordings");
  const section = form.dialog.getByRole("region", { name: "History storage" });
  const confirmScope = async (label: string, target = label) => {
    await section.getByRole("button", { name: "Delete scope" }).click();
    await page.getByRole("option", { name: label }).click();
    await section.getByRole("button", { name: "Delete history and recordings" }).click();
    const button = section.getByRole("button", { name: `Delete for ${target}`, exact: false });
    await expect(button).toBeVisible();
    return button;
  };
  await confirmScope("Everything on this computer");
  await section.getByRole("button", { name: "Cancel" }).click();
  await confirmScope("Local shell");
  await section.getByRole("button", { name: "Cancel" }).click();
  await (await confirmScope("Current tab", "This tab")).click();
  await expect(section.getByRole("status")).toContainText("Deleted 1 command");
  await page.keyboard.press("Escape");
  const dialog = await openHistoryWith(page, "keep-other-tab");
  await expect(dialog.getByRole("list", { name: "Commands" })).not.toContainText("remove-this-tab");
});

test("confirmed tab deletion removes its recording and preserves a recording in another tab", async ({
  page,
}) => {
  await createVault(page);
  const recordFromTab = async (marker: string) => {
    const tab = frame(page).tabs.and(page.locator('[aria-selected="true"]'));
    const toggle = async (action: string) => {
      await tab.click({ button: "right" });
      await page
        .getByRole("menu", { name: /^Actions for / })
        .getByRole("menuitem", { name: "Session", exact: true })
        .click();
      await page
        .getByRole("menu", { name: "Session", exact: true })
        .getByRole("menuitem", { name: action })
        .click();
    };
    await toggle("Start recording");
    await expect(tab).toHaveAccessibleDescription(/Recording/);
    await frame(page).focusedPane.click();
    await run(page, marker);
    await toggle("Stop recording");
    await expect(tab).not.toHaveAccessibleDescription(/Recording/);
  };
  await recordFromTab("echo save-sibling-recording");
  await page.keyboard.press("Control+Shift+T");
  await expect(frame(page).tabs).toHaveCount(2);
  await recordFromTab("echo delete-tab-recording");
  const form = settings(page);
  await form.open();
  await form.group("History & recordings");
  const panel = form.dialog.getByRole("region", { name: "History storage" });
  await panel.getByRole("button", { name: "Delete history and recordings" }).click();
  await panel.getByRole("button", { name: /Delete for This tab/ }).click();
  await expect(panel.getByRole("status")).toContainText("1 recording.");
  await page.keyboard.press("Escape");
  await palette(page).run("Recordings: play back recorded sessions");
  const logs = page.getByRole("tabpanel", { name: "Session logs" });
  await expect(logs.getByRole("button", { name: /^Export / })).toHaveCount(1);
  await logs.getByRole("button", { name: /^Play / }).click();
  await logs.getByLabel("Search log").fill("save-sibling-recording");
  await expect(logs.getByRole("list", { name: "Search results" })).toContainText(
    "save-sibling-recording",
  );
});

test("switching command history off preserves earlier entries", async ({ page }) => {
  await createVault(page);
  await run(page, "echo before-disabled");
  await run(page, "echo pending-when-disabled");
  // Opening from the terminal lets Escape restore focus there instead of the sidebar button.
  const form = settings(page);
  await form.openFromPalette();
  await form.group("History & recordings");
  const toggle = form.dialog.getByRole("switch", { name: "Record session history" });
  await toggle.click();
  await expect(toggle).not.toBeChecked();
  await page.keyboard.press("Escape");
  await run(page, "echo while-disabled");
  await form.openFromPalette();
  await form.group("History & recordings");
  await toggle.click();
  await expect(toggle).toBeChecked();
  await page.keyboard.press("Escape");
  await run(page, "echo first-after-enable");
  await run(page, "echo next-after-enable");
  const dialog = await openHistoryWith(page, "before-disabled");
  await dialog.getByLabel("Search commands and output").fill("while-disabled");
  await expect(dialog.getByText("No commands match.")).toBeVisible();
  await dialog.getByLabel("Search commands and output").fill("pending-when-disabled");
  await expect(dialog.getByText("No commands match.")).toBeVisible();
  await dialog.getByLabel("Search commands and output").fill("first-after-enable");
  await expect(dialog.getByRole("list", { name: "Commands" })).toContainText("first-after-enable");
});

test("This tab deletes exited-session history and preserves a sibling tab", async ({ page }) => {
  await createVault(page);
  await run(page, "echo sibling-survives");
  await run(page, "echo next");
  await page.keyboard.press("Control+Shift+T");
  await expect(frame(page).tabs).toHaveCount(2);
  await run(page, "exit 17");
  const form = settings(page);
  await form.open();
  await form.group("History & recordings");
  const section = form.dialog.getByRole("region", { name: "History storage" });
  await section
    .getByRole("button", { name: "Delete history and recordings" })
    .click({ timeout: 5000 });
  await section.getByRole("button", { name: /Delete for This tab/ }).click();
  await expect(section.getByRole("status")).toContainText("Deleted 1 command");
  await page.keyboard.press("Escape");
  await page.keyboard.press("Control+Tab");
  const dialog = await openHistoryWith(page, "sibling-survives");
  await dialog.getByLabel("Search commands and output").fill("exit 17");
  await expect(dialog.getByText("No commands match.")).toBeVisible();
});
