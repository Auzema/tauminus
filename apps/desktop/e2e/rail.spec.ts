// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The sidebar's two forms: the tree and the icon rail. The shortcut and
// the edge switch between them, the choice and the width survive a
// restart, and phone navigation preserves the desktop rail choice.

import { type Page, expect, test } from "@playwright/test";
import { bootScenario } from "./fixtures/index.ts";
import { frame } from "./pages/index.ts";

const PHONE = { width: 390, height: 844 };

async function width(page: Page): Promise<number> {
  const box = await frame(page).sidebar.boundingBox();
  return Math.round(box?.width ?? 0);
}

function edgePosition(page: Page) {
  return frame(page).sidebarEdge.evaluate((el) => {
    const rect = el.getBoundingClientRect();
    return Math.round(rect.left + rect.width / 2);
  });
}

/** Drags the sidebar's edge to `x` px from the window's left, in steps. */
async function dragEdge(page: Page, ...xs: number[]): Promise<void> {
  const box = await frame(page).sidebarEdge.boundingBox();
  if (!box) throw new Error("no sidebar edge");
  const y = box.y + box.height / 2;
  await page.mouse.move(box.x + box.width / 2, y);
  await page.mouse.down();
  for (const x of xs) {
    // oxlint-disable-next-line no-await-in-loop -- the pointer moves one step at a time
    await page.mouse.move(x, y, { steps: 4 });
  }
  await page.mouse.up();
}

test.beforeEach(async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 800 });
  await page.goto("/");
  await frame(page).ready();
});

test("switches between the tree and the rail with Ctrl+Shift+H, and keeps the choice", async ({
  page,
}) => {
  const f = frame(page);
  await expect(f.sidebar).toBeVisible();
  await expect(f.rail).toHaveCount(0);
  // The key is pressed in the terminal, and the shell gets none of it.
  await expect(f.terminalInput.first()).toBeFocused();
  await page.evaluate(() => {
    window.tauminusSentToHost = [];
  });
  await page.keyboard.press("Control+Shift+H");
  await expect(f.rail).toBeVisible();
  await expect(f.sidebar).toHaveCount(0);
  expect(await page.evaluate(() => window.tauminusSentToHost ?? [])).toEqual([]);
  const rail = await f.rail.boundingBox();
  expect(Math.round(rail?.width ?? 0)).toBe(60);
  await expect(f.sidebarToggle).toHaveAccessibleName("Expand sidebar");

  // A restart opens the form this device left.
  await page.reload();
  await f.ready();
  await expect(f.rail).toBeVisible();
  await expect(f.sidebar).toHaveCount(0);
  await page.keyboard.press("Control+Shift+H");
  await expect(f.sidebar).toBeVisible();
  await expect(f.rail).toHaveCount(0);
});

test("resizes the tree from its edge, switches to the rail and back, and keeps the width", async ({
  page,
}) => {
  const f = frame(page);
  expect(await width(page)).toBe(232);
  await dragEdge(page, 320);
  expect(await width(page)).toBe(320);
  await expect(f.sidebarEdge).toHaveAttribute("aria-valuenow", "320");

  await page.reload();
  await f.ready();
  expect(await width(page)).toBe(320);

  // Below 120 px the tree turns into the rail; between 120 and 200 it stays the rail.
  await dragEdge(page, 160, 100, 180);
  await expect(f.rail).toBeVisible();
  await expect(f.sidebar).toHaveCount(0);
  await expect(f.sidebarEdge).toHaveAttribute("aria-valuetext", "Icon rail");

  // The previous pull must settle before we grab the handle again.
  await expect.poll(() => edgePosition(page)).toBe(60);

  // Above 200 px the tree comes back, as wide as the drag.
  await dragEdge(page, 150, 260);
  await expect(f.sidebar).toBeVisible();
  expect(await width(page)).toBe(260);
});

test("the sidebar follows the pointer between stops and settles without changing the saved width", async ({
  page,
}) => {
  const f = frame(page);
  await page.keyboard.press("Control+Shift+H");
  await expect(f.rail).toBeVisible();
  const edge = f.sidebarEdge;
  const pull = async (x: number) => {
    await page.mouse.move(x, 300);
    await expect(edge).toHaveAttribute("aria-valuenow", String(x));
    expect(await edgePosition(page)).toBe(x);
  };
  await page.mouse.move(60, 300);
  await page.mouse.down();
  await pull(92);
  await pull(150);
  await pull(200);
  await expect(f.rail).toBeVisible();
  await page.mouse.up();
  await expect(edge).toHaveAttribute("aria-valuetext", "Icon rail");
  expect(await edgePosition(page)).toBe(60);
  expect(await f.rail.evaluate((rail) => rail.parentElement?.getAnimations().length)).toBe(0);
  await page.keyboard.press("Control+Shift+H");
  await expect.poll(() => width(page)).toBe(232);

  await page.mouse.move(232, 300);
  await page.mouse.down();
  await pull(143);
  await expect(f.sidebar).toBeVisible();
  await pull(119);
  await expect(f.rail).toBeVisible();
  await pull(178);
  await pull(201);
  await expect(f.sidebar).toBeVisible();
  await pull(155);
  await page.mouse.up();
  await expect(edge).toHaveAttribute("aria-valuenow", "184");
  expect(await edgePosition(page)).toBe(184);
  await f.sidebarToggle.click();
  await expect(f.rail).toBeVisible();
  expect(await edgePosition(page)).toBe(60);
  await f.sidebarToggle.click();
  await expect(f.sidebar).toBeVisible();
  expect(await edgePosition(page)).toBe(184);
  await page.reload();
  await f.ready();
  expect(await width(page)).toBe(184);
});

test("reduced motion returns the pulled rail immediately", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  const f = frame(page);
  await page.keyboard.press("Control+Shift+H");
  await expect(f.rail).toBeVisible();
  await page.mouse.move(60, 300);
  await page.mouse.down();
  await page.mouse.move(167, 300);
  await expect.poll(() => edgePosition(page)).toBe(167);
  await page.mouse.up();
  await expect(f.sidebarEdge).toHaveAttribute("aria-valuetext", "Icon rail");
  expect(await edgePosition(page)).toBe(60);
});

test("opens a host's flyout from the rail and shows the tab picked there", async ({ page }) => {
  const f = frame(page);
  await page.keyboard.press("Control+Shift+T");
  await expect(f.tabs).toHaveCount(2);
  await expect(f.tabs.nth(1)).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("Control+Shift+H");
  const local = f.railHost("This computer");
  await expect(local).toHaveAttribute("aria-current", "true");
  await local.click();
  const flyout = f.flyout("This computer");
  await expect(flyout).toBeVisible();
  await expect(local).toHaveAttribute("aria-expanded", "true");
  const rows = flyout.locator("[data-flyout-row]");
  await expect(rows).toHaveCount(3);
  // Focus starts on the shown tab's row.
  await expect(rows.nth(2)).toBeFocused();

  // Escape closes it and gives the button focus back.
  await page.keyboard.press("Escape");
  await expect(flyout).toHaveCount(0);
  await expect(local).toBeFocused();

  await local.click();
  await rows.nth(1).click();
  await expect(flyout).toHaveCount(0);
  await expect(f.tabs.nth(0)).toHaveAttribute("aria-selected", "true");
  await expect(f.terminalInput.first()).toBeFocused();
});

test("narrow navigation aligns with the dock and dismisses from its opener, Escape or scrim", async ({
  page,
}) => {
  const f = frame(page);
  await page.setViewportSize({ width: 850, height: 700 });
  await expect(f.sidebar).toBeVisible();
  const dockTop = await f.sidebar.evaluate((el) => el.getBoundingClientRect().top);
  // The e2e build opts into phone layout below 760px. Resize the desktop frame itself.
  await f.root.evaluate((el) => (el.style.width = "680px"));
  await expect(f.sidebarToggle).toHaveAccessibleName("Show hosts");
  await f.sidebarToggle.click();
  await expect(f.sidebarSheet).toBeVisible();
  await expect(f.sidebarSheet).toHaveCSS("border-right-width", "0px");
  await expect(f.sidebarSheet.getByRole("button", { name: "Close", exact: true })).toHaveCount(0);
  await expect.poll(() => f.sidebar.evaluate((el) => el.getBoundingClientRect().top)).toBe(dockTop);
  await f.sidebarToggle.click();
  await expect(f.sidebarSheet).toHaveCount(0);
  await expect(f.terminalInput.first()).toBeFocused();
  await f.sidebarToggle.click();
  await page.keyboard.press("Escape");
  await expect(f.sidebarSheet).toHaveCount(0);
  await expect(f.terminalInput.first()).toBeFocused();
  await f.sidebarToggle.click();
  await page.mouse.click(620, 320);
  await expect(f.sidebarSheet).toHaveCount(0);
  await expect(f.terminalInput.first()).toBeFocused();
  await f.root.evaluate((el) => el.style.removeProperty("width"));
  await expect(f.sidebar).toBeVisible();
});

test("restores the desktop rail after visiting Hosts on a phone", async ({ page }) => {
  const f = frame(page);
  await page.keyboard.press("Control+Shift+H");
  await expect(f.rail).toBeVisible();
  await page.setViewportSize(PHONE);
  const views = page.getByRole("navigation", { name: "Workspace views" });
  const terminal = views.getByRole("button", { name: "Terminal", exact: true });
  await expect(terminal).toHaveAttribute("aria-current", "page");
  await expect(f.rail).toHaveCount(0);
  await expect(f.sidebar).toHaveCount(0);
  await expect(f.sidebarEdge).toHaveCount(0);

  await views.getByRole("button", { name: "Hosts", exact: true }).click();
  const hosts = page.getByRole("main", { name: "Hosts" });
  await expect(hosts).toBeVisible();
  await expect(hosts.getByRole("searchbox", { name: "Search hosts" })).toBeVisible();
  await expect(f.sidebarSheet).toHaveCount(0);
  await terminal.click();
  await expect(hosts).toHaveCount(0);

  await page.setViewportSize({ width: 1280, height: 800 });
  await expect(f.rail).toBeVisible();
  await expect(f.sidebar).toHaveCount(0);
});

test("reorder is off inside the rail flyout", async ({ page }) => {
  await bootScenario(page, "ten-hosts");
  const f = frame(page);
  await f.ready();

  // Collapse to rail and open dev-box flyout.
  await page.keyboard.press(process.platform === "darwin" ? "Meta+Shift+H" : "Control+Shift+H");
  await expect(f.rail).toBeVisible();
  await f.railHost("dev-box").click();
  const fly = f.flyout("dev-box");
  await expect(fly).toBeVisible();

  const rows = () =>
    fly.locator("[data-flyout-row]").evaluateAll((els) => els.map((el) => el.textContent?.trim()));
  expect(await rows()).toEqual(["Synapse", "cloudops-copilot"]);

  // Alt+Down does not reorder projects inside the flyout.
  await page.keyboard.press("Alt+ArrowDown");
  expect(await rows()).toEqual(["Synapse", "cloudops-copilot"]);

  // Dragging one flyout row over the other does not show a drop line or reorder.
  const firstBox = await fly.locator("[data-flyout-row]").first().boundingBox();
  const secondBox = await fly.locator("[data-flyout-row]").nth(1).boundingBox();
  if (!firstBox || !secondBox) throw new Error("missing flyout rows");
  await page.mouse.move(firstBox.x + 20, firstBox.y + firstBox.height / 2);
  await page.mouse.down();
  await page.mouse.move(secondBox.x + 20, secondBox.y + secondBox.height * 0.8, { steps: 4 });
  await expect(fly.locator("[data-drop]")).toHaveCount(0);
  await page.mouse.up();
  expect(await rows()).toEqual(["Synapse", "cloudops-copilot"]);
});
