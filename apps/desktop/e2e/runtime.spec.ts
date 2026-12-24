// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// What a plain terminal's tab says about closing it and about its session.

import { type Locator, type Page, expect, test } from "@playwright/test";
import { frame } from "./pages/index.ts";

const tabs = (page: Page) => frame(page).tabs;

/** A saved host with a terminal open on it, which brings its link up. */
async function connected(page: Page): Promise<void> {
  await frame(page).addHost({ name: "work box", address: "reconnect.test" });
  await frame(page).connectHost("work box");
  await expect(frame(page).focusedScreen).toContainText("Welcome to reconnect.test");
}

/** The active tab's wrapper in the strip, which holds its tab button and actions. */
function activeTabWrap(page: Page): Locator {
  return frame(page).tabList.locator('[data-tab-wrap][data-selected="true"]');
}

/** Clicks the active tab's close button and waits for the close confirmation dialog. */
async function openCloseDialog(page: Page): Promise<Locator> {
  await activeTabWrap(page)
    .getByRole("button", { name: /^Close /u })
    .click();
  const dialog = frame(page).closeTabDialog;
  await expect(dialog).toBeVisible();
  return dialog;
}

/** Moves through an open menu with the keyboard until `name` is focused, then activates it. */
async function chooseMenuItemByKeyboard(page: Page, menu: Locator, name: string): Promise<void> {
  const target = menu.getByRole("menuitem", { name, exact: true });
  const count = await menu.getByRole("menuitem").count();
  const step = async (remaining: number): Promise<void> => {
    if (await target.evaluate((el) => el === document.activeElement)) {
      await page.keyboard.press("Enter");
      return;
    }
    if (remaining <= 1) throw new Error(`menu item ${name} was not reached by keyboard`);
    await page.keyboard.press("ArrowDown");
    await step(remaining - 1);
  };
  await step(count);
}

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).focusedScreen).toContainText("$");
  await connected(page);
});

test("a plain terminal records that it ends with its connection", async ({ page }) => {
  const plain = tabs(page).filter({ hasText: "work box" }).first();
  await expect(plain).toHaveAttribute("data-lifecycle", "connection");
  await expect(plain).toHaveAttribute("data-lifecycle-label", "Ends with its connection");
});

test("the close dialog focuses Cancel, and closing ends the session", async ({ page }) => {
  const closes = async (text: string, confirm: string) => {
    const dialog = await openCloseDialog(page);
    await expect(dialog.locator(".tm-dialog-foot").getByRole("button")).toHaveText([
      "Cancel",
      confirm,
    ]);
    await expect(dialog.getByRole("button", { name: "Cancel", exact: true })).toBeFocused();
    await expect(dialog.getByRole("button", { name: confirm })).toHaveClass(/tm-btn-danger/u);
    await expect(dialog.getByText(text, { exact: true })).toBeVisible();
    // Nothing is kept on the host, so nothing offers it.
    await expect(dialog).not.toContainText(/detach|reattach|keep/iu);
    return dialog;
  };
  const ssh = await closes(
    "This is a plain SSH session. Closing ends the connection; the remote process is unverified.",
    "End session",
  );
  await ssh.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(ssh).toHaveCount(0);
  const before = await tabs(page).count();
  await (await openCloseDialog(page)).getByRole("button", { name: "End session" }).click();
  await expect(tabs(page)).toHaveCount(before - 1);

  await frame(page).project("Home").click();
  await expect(tabs(page)).toHaveCount(1);
  const local = await closes(
    "This is a local shell. Closing the tab ends its process.",
    "End process",
  );
  await local.getByRole("button", { name: "Cancel", exact: true }).click();
  await expect(local).toHaveCount(0);
  await expect(tabs(page)).toHaveCount(1);
});

/** Opens Session Info from an open tab or row menu, by keyboard. */
async function sessionInfo(page: Page): Promise<void> {
  const menu = page.getByRole("menu", { name: /^Actions for /u });
  await expect(menu).toBeVisible();
  await chooseMenuItemByKeyboard(page, menu, "Session");
  await chooseMenuItemByKeyboard(
    page,
    page.getByRole("menu", { name: "Session", exact: true }),
    "Session Info",
  );
}

test("session info from the tab menu shows what an SSH and a local session survive", async ({
  page,
}) => {
  const tabButton = activeTabWrap(page).getByRole("tab");
  await tabButton.focus();
  await tabButton.press("Shift+F10");
  await sessionInfo(page);
  const info = page.getByRole("dialog");
  const close = info.locator(".tm-dialog-foot").getByRole("button", { name: "Close", exact: true });
  await expect(close).toHaveClass(/tm-btn-secondary/u);
  await expect(close).toBeFocused();
  await expect(info).toContainText(/ends with its connection/iu);
  await expect(info).not.toContainText(/keeps running/iu);
  await page.keyboard.press("Escape");
  await expect(info).toHaveCount(0);

  await frame(page).project("Home").click();
  await expect(tabs(page)).toHaveCount(1);
  await expect(frame(page).inputOf(frame(page).focusedPane)).toBeFocused();
  await tabButton.focus();
  await tabButton.press("Shift+F10");
  await sessionInfo(page);
  const localInfo = page.getByRole("dialog", { name: "Terminal", exact: true });
  await expect(localInfo).toContainText(/ends with its process/iu);
  await page.keyboard.press("Escape");
  await expect(localInfo).toHaveCount(0);
});

test("session info is reachable by keyboard from a tree row and closes on Escape", async ({
  page,
}) => {
  await frame(page).project("Home").getByRole("button", { name: "Show tabs in Home" }).click();
  const localRow = frame(page).hostTree.getByRole("treeitem", { name: "Terminal", exact: true });
  await localRow.focus();
  await localRow.press("Shift+F10");
  await sessionInfo(page);
  const localInfo = page.getByRole("dialog", { name: "Terminal", exact: true });
  await expect(localInfo).toContainText(/This computer/u);
  await page.keyboard.press("Escape");
  await expect(localInfo).toHaveCount(0);
  await expect(frame(page).inputOf(frame(page).focusedPane)).toBeFocused();
});
