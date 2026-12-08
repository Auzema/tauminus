// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Page } from "@playwright/test";
import { frame, palette } from "./pages/index.ts";

const phone = { width: 390, height: 844 };
const desktop = { width: 1200, height: 760 };

async function enter(page: Page, command: string) {
  const ui = frame(page);
  await ui.focusedPane.click();
  await expect(ui.inputOf(ui.focusedPane)).toBeFocused();
  await page.keyboard.type(command);
  await page.keyboard.press("Enter");
}

async function rename(page: Page, title: string) {
  await frame(page).tab({ selected: true }).dblclick();
  const name = page.getByRole("textbox", { name: "Tab name" });
  await name.fill(title);
  await name.press("Enter");
}

test("the phone tab sheet selects a pane, keeps hidden output, and a 50 px drag changes tab", async ({
  page,
}) => {
  await page.goto("/");
  const ui = frame(page);
  await expect(ui.focusedScreen).toContainText("$");
  await rename(page, "Build");
  await enter(page, "echo first-pane-output");
  await page.keyboard.press("Control+Shift+D");
  await expect(ui.panes).toHaveCount(2);
  await enter(page, "later hidden-pane-output");
  await ui.newTab();
  await rename(page, "Notes");
  await page.setViewportSize(phone);
  await expect(ui.tabList).toHaveCount(0);
  const header = page.getByRole("banner");
  const count = header.getByRole("button", { name: "Show 2 tabs" });
  await count.click();
  const sheet = page.getByRole("dialog", { name: "Tabs in Home" });
  await expect(sheet.getByRole("button", { name: "Notes" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await expect(sheet.getByRole("button", { name: /^Pane [12], .+/u })).toHaveCount(2);
  await expect(sheet).not.toContainText(" \u00b7 ");
  await sheet.getByRole("button", { name: /^Pane 1/u }).click();
  await expect(sheet).toHaveCount(0);
  await expect(ui.focusedScreen).toContainText("first-pane-output");
  await expect(ui.panes.and(page.locator("[inert]"))).toHaveCount(1);
  await header.getByRole("button", { name: /Build/u }).click();
  await expect(sheet.getByRole("button", { name: /^Pane 1/u })).toHaveAttribute(
    "aria-current",
    "true",
  );
  await sheet.getByRole("button", { name: /^Pane 2/u }).click();
  await expect(ui.focusedScreen.getByText("hidden-pane-output", { exact: true })).toBeVisible();
  const box = await header.getByRole("button", { name: /Build/u }).boundingBox();
  if (!box) throw new Error("No terminal header");
  const x = box.x + box.width / 2;
  const y = box.y + box.height / 2;
  await page.mouse.move(x, y);
  await page.mouse.down();
  await page.mouse.move(x - 50, y, { steps: 5 });
  await page.mouse.up();
  await expect(header.getByRole("button", { name: /Notes/u })).toBeVisible();
  await expect(sheet).toHaveCount(0);
  await count.click();
  await sheet.getByRole("button", { name: /^Pane 1/u }).click();
  await page.setViewportSize(desktop);
  await expect(ui.panes.and(page.locator("[inert]"))).toHaveCount(0);
  await expect(page.getByRole("separator", { name: "Resize panes side by side" })).toBeVisible();
});

test("the phone pane sheet identifies and focuses the hidden pane asking for input", async ({
  page,
}) => {
  await page.clock.install();
  await page.goto("/");
  const ui = frame(page);
  await expect(ui.focusedScreen).toContainText("$");
  await page.keyboard.press("Control+Shift+D");
  await expect(ui.panes).toHaveCount(2);
  await expect(ui.focusedScreen).toContainText("$");
  await enter(page, "integrate");
  const original = await ui.focusedPane.getAttribute("data-pane-id");
  expect(original).toBeTruthy();
  await palette(page).runFromHeader("Split pane down");
  await expect(ui.panes).toHaveCount(3);
  await expect(ui.focusedScreen).toContainText("$");
  const other = await ui.focusedPane.getAttribute("data-pane-id");
  expect(other).toBeTruthy();
  await page.setViewportSize(phone);
  const count = page.getByRole("banner").getByRole("button", { name: "Show 1 tab" });
  await expect(count).toBeVisible();
  await page.clock.pauseAt(new Date(await page.evaluate(() => Date.now() + 1000)));
  const sheet = page.getByRole("dialog", { name: "Tabs in Home" });
  await enter(page, "later other-pane-output");
  await count.click();
  await sheet.getByRole("button", { name: /^Pane 2/u }).click();
  await expect(ui.focusedPane).toHaveAttribute("data-pane-id", original!);
  await enter(page, "later pane-ready");
  await count.click();
  await sheet.getByRole("button", { name: /^Pane 1/u }).click();
  await expect(sheet).toHaveCount(0);
  await count.click();
  await expect(sheet.getByRole("button", { name: /Asks for input/u })).toHaveCount(0);

  // The hidden shell returns to its marked prompt while the sheet is open.
  await page.clock.runFor(1200);
  await page.clock.resume();
  await expect(page.locator('[data-hidden-mark="waiting"]')).toHaveText("1 hidden pane needs you");
  const waiting = sheet.getByRole("button", { name: /^Pane 2, .*Asks for input/u });
  await expect(waiting).toBeVisible();
  const unread = sheet.getByRole("button", { name: /^Pane 3, .*New output/u });
  await expect(unread).toBeVisible();
  await expect(sheet.getByRole("button", { name: /Asks for input/u })).toHaveCount(1);
  await waiting.click();
  await expect(sheet).toHaveCount(0);
  await expect(ui.focusedPane).toHaveAttribute("data-pane-id", original!);
  await expect(ui.focusedScreen.getByText("pane-ready", { exact: true })).toBeVisible();
  await expect(ui.inputOf(ui.focusedPane)).toBeFocused();
  await count.click();
  await expect(sheet.getByRole("button", { name: /^Pane 2/u })).toHaveAttribute(
    "aria-current",
    "true",
  );
  await expect(sheet.getByRole("button", { name: /Asks for input/u })).toHaveCount(0);
  await expect(unread).toBeVisible();
  await unread.click();
  await expect(ui.focusedPane).toHaveAttribute("data-pane-id", other!);
  await expect(ui.focusedScreen.getByText("other-pane-output", { exact: true })).toBeVisible();
  await expect(ui.panes).toHaveCount(3);
});

test("an empty project keeps its path, branch and launcher target on the phone", async ({
  page,
}) => {
  await page.addInitScript(() => {
    window.tauminusSeed = {
      groups: [],
      hosts: [],
      projects: [],
      folders: [{ host: null, path: "/work/demo" }],
    };
  });
  await page.goto("/");
  const ui = frame(page);
  await ui.ready();
  await ui
    .host("This computer")
    .getByRole("button", { name: "Add project on This computer" })
    .click();
  const add = page.getByRole("dialog", { name: "Add project" });
  await add.getByRole("textbox", { name: "Folder" }).fill("/work/demo");
  await add.getByRole("textbox", { name: "Name" }).fill("Phone demo");
  await add.getByRole("button", { name: "Add project", exact: true }).click();
  await expect(ui.project("Phone demo")).toHaveAttribute("aria-selected", "true");
  await page.setViewportSize(phone);
  const empty = page.getByRole("region", { name: "No open tabs in Phone demo" });
  await expect(empty).toContainText("/work/demo on This computer");
  const header = page.getByRole("banner");
  await expect(header).toContainText("Phone demo on This computer");
  await expect(header.getByText("main", { exact: true })).toBeVisible();
  await empty.getByRole("button", { name: "New tab" }).click();
  const launcher = page.getByRole("main", { name: "New tab" });
  await expect(launcher.getByRole("strong").filter({ hasText: /^This computer$/u })).toBeVisible();
  await expect(launcher.getByText("/work/demo", { exact: true })).toBeVisible();
  await expect(launcher).not.toContainText(" \u00b7 ");
  await launcher
    .getByRole("button", { name: /default/i })
    .first()
    .click();
  await expect(header.getByRole("button", { name: "Show 1 tab" })).toBeVisible();
  await expect(ui.focusedScreen).toContainText("$");
});

test("the phone launcher exposes the desktop groups, returns to Terminal and opens the selected shell", async ({
  page,
}) => {
  await page.setViewportSize(phone);
  await page.goto("/");
  const ui = frame(page);
  await expect(ui.focusedScreen).toContainText("$");
  const header = page.getByRole("banner");
  await header.getByRole("button", { name: "New tab" }).click();
  const launcher = page.getByRole("main", { name: "New tab" });
  await expect(header).toHaveCount(1);
  await expect(page.getByRole("main")).toHaveCount(1);
  await header.getByRole("button", { name: "Search commands" }).click();
  await expect(palette(page).input).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(launcher.getByRole("heading")).toHaveText([
    "Terminal",
    "Coding agents",
    "Preview & settings",
  ]);
  await header.getByRole("button", { name: "Back to Terminal" }).click();
  await expect(header.getByRole("button", { name: "New tab" })).toBeFocused();
  await expect(ui.focusedScreen).toContainText("$");
  await header.getByRole("button", { name: "New tab" }).click();
  await launcher
    .getByRole("button", { name: /default/i })
    .first()
    .click();
  await expect(header.getByRole("button", { name: "Show 2 tabs" })).toBeVisible();
  await expect(ui.focusedScreen).toContainText("$");
});

test("opens and revisits Web preview in the phone Terminal without replacing its shell", async ({
  page,
}) => {
  await page.setViewportSize(phone);
  await page.goto("/");
  const ui = frame(page);
  await expect(ui.focusedScreen).toContainText("$");
  const pane = await ui.focusedPaneId();
  const header = page.getByRole("banner");
  await header.getByRole("button", { name: "New tab" }).click();
  await page
    .getByRole("main", { name: "New tab" })
    .getByRole("button", { name: /^Web preview/u })
    .click();
  const terminal = page.getByRole("main", { name: "Terminal" });
  const preview = terminal.getByRole("region", { name: "Web preview for Home" });
  await expect(preview).toBeVisible();
  await expect(ui.focusedScreen).toHaveCount(0);
  await header.getByRole("button", { name: "Show 2 tabs" }).click();
  const sheet = page.getByRole("dialog", { name: "Tabs in Home" });
  await expect(sheet.getByRole("button", { name: "Web preview", exact: true })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await sheet.getByRole("button", { name: "Terminal", exact: true }).click();
  await expect(ui.focusedScreen).toContainText("$");
  expect(await ui.focusedPaneId()).toBe(pane);
  await header.getByRole("button", { name: "Show 2 tabs" }).click();
  await sheet.getByRole("button", { name: "Web preview", exact: true }).click();
  await expect(preview).toBeVisible();
});

test("the same PTY reports its phone grid and its original desktop grid on return", async ({
  page,
}) => {
  await page.setViewportSize(desktop);
  await page.goto("/");
  const ui = frame(page);
  await expect(ui.focusedScreen).toContainText("$");
  const pane = await ui.focusedPaneId();
  const grid = async () => {
    const lines = ui.focusedScreen.locator(":scope > div").filter({ hasText: /^\s*\d+x\d+\s*$/u });
    const before = await lines.count();
    await enter(page, "size");
    await expect(lines).toHaveCount(before + 1);
    return (await lines.last().innerText()).trim();
  };
  const original = await grid();
  await page.setViewportSize(phone);
  await expect(page.getByRole("navigation", { name: "Workspace views" })).toBeVisible();
  const narrow = await grid();
  expect(Number(narrow.split("x")[0])).toBeLessThan(Number(original.split("x")[0]));
  await page.setViewportSize(desktop);
  await expect(ui.tabList).toBeVisible();
  expect(await grid()).toBe(original);
  expect(await ui.focusedPaneId()).toBe(pane);
});

test("a disconnected phone terminal explains the input lock and accepts no terminal bytes", async ({
  page,
}) => {
  await page.goto("/");
  const ui = frame(page);
  await expect(ui.focusedScreen).toContainText("$");
  await ui.addHost({ name: "router", address: "router.test" });
  const host = await ui.editHost("router");
  await host.getByLabel("Protocol").selectOption("telnet");
  await host.getByRole("button", { name: "Save" }).click();
  await ui.closeHostTools();
  await ui.connectHost("router");
  await expect(ui.focusedScreen).toContainText("Connected to router over Telnet");
  await page.setViewportSize(phone);
  await enter(page, "drop");
  await expect(ui.focusedScreen).toContainText("[connection lost]");
  await expect(
    page.getByRole("textbox", { name: "Input locked: router is not connected" }),
  ).toBeDisabled();
  await ui.inputOf(ui.focusedPane).focus();
  await page.keyboard.type("unsent-phone-input");
  await page.keyboard.press("Enter");
  await expect(ui.focusedScreen).not.toContainText("unsent-phone-input");
});

test("the phone keeps the tmux window bar above the focused pane", async ({ page }) => {
  await page.goto("/");
  const ui = frame(page);
  await expect(ui.focusedScreen).toContainText("$");
  await ui.addHost({ name: "work box", address: "reconnect.test" });
  await ui.connectHost("work box");
  await expect(ui.focusedScreen).toContainText("Welcome to reconnect.test");
  await palette(page).runFromHeader("Attach tmux session ops");
  const bar = page.getByRole("tablist", { name: "tmux windows in work box" });
  await expect(bar).toBeVisible();
  await page.setViewportSize(phone);
  await expect(bar).toBeVisible();
  await expect(bar.getByRole("tab")).toHaveCount(6);
  const top = await bar.boundingBox();
  const pane = await ui.focusedPane.boundingBox();
  if (!top || !pane) throw new Error("Missing tmux window bar or pane");
  expect(top.y + top.height).toBeLessThanOrEqual(pane.y + 1);
  expect(top.x).toBeGreaterThanOrEqual(0);
  expect(top.x + top.width).toBeLessThanOrEqual(phone.width);
});
