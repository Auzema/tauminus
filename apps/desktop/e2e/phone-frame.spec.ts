// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Locator } from "@playwright/test";

test("keeps the terminal command line across a frame switch and tab navigation", async ({
  page,
}) => {
  await page.goto("/");
  const rows = page.locator("[data-work-area] .xterm-rows");
  await expect(rows).toContainText("$");
  await page.locator("[data-work-area] .xterm-screen").click();
  await page.keyboard.type("echo resize-");
  await expect(rows).toContainText("echo resize-");
  await page.setViewportSize({ width: 390, height: 844 });
  const nav = page.getByRole("navigation", { name: "Workspace views" });
  const buttons = nav.getByRole("button");
  await expect(buttons).toHaveText(["Terminal", "Agents", "Hosts", "More"]);
  const sizes = await buttons.evaluateAll((tabs) =>
    tabs.map((tab) => {
      const { width, height } = tab.getBoundingClientRect();
      return [width, height];
    }),
  );
  for (const [width, height] of sizes) {
    expect(width).toBe(97.5);
    expect(height).toBeGreaterThanOrEqual(48);
  }
  const visit = async (name: string) => {
    const button = nav.getByRole("button", { name, exact: true });
    await button.click();
    await expect(page.getByRole("banner")).toHaveCount(1);
    await expect(page.getByRole("main")).toHaveCount(1);
    await expect(page.getByRole("main", { name, exact: true })).toBeVisible();
    await expect(button).toHaveAttribute("aria-current", "page");
    await expect(nav.locator("[aria-current=page]")).toHaveCount(1);
    expect(await button.evaluate((el) => getComputedStyle(el).fontWeight)).toBe("700");
  };
  await visit("Agents");
  await visit("Hosts");
  await visit("More");
  await visit("Terminal");
  await expect(rows).toContainText("echo resize-");
  await page.setViewportSize({ width: 760, height: 844 });
  await expect(nav).toHaveCount(0);
  await page.locator("[data-work-area] .xterm-screen").click();
  await page.keyboard.type("kept");
  await page.keyboard.press("Enter");
  await expect(rows).toContainText("resize-kept");
});

test("keeps phone controls inside the viewport safe area", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  const device = await page.context().newCDPSession(page);
  await device.send("Emulation.setSafeAreaInsetsOverride", {
    insets: { top: 24, right: 9, bottom: 34, left: 7 },
  });
  await page.goto("/");
  const nav = page.getByRole("navigation", { name: "Workspace views" });
  const buttons = nav.getByRole("button");
  await expect(buttons).toHaveCount(4);
  expect(await buttons.first().evaluate((el) => el.getBoundingClientRect().left)).toBe(7);
  expect(await buttons.last().evaluate((el) => el.getBoundingClientRect().right)).toBe(390 - 9);
  expect(await buttons.first().evaluate((el) => el.getBoundingClientRect().bottom)).toBe(844 - 34);
  const search = page.getByRole("button", { name: "Search commands", exact: true });
  expect(await search.evaluate((el) => el.getBoundingClientRect().top)).toBeGreaterThanOrEqual(24);
});

test("reads desktop panel widths only after leaving the phone frame", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 });
  await page.addInitScript(() => {
    // oxlint-disable-next-line typescript/unbound-method -- preserve the native receiver with call below
    const get = Storage.prototype.getItem;
    Storage.prototype.getItem = function (key) {
      if (key === "e2e.tauminus.sidebar" || key === "e2e.tauminus.inspector")
        document.documentElement.setAttribute(
          "data-panel-reads",
          (document.documentElement.getAttribute("data-panel-reads") ?? "") + key + " ",
        );
      return get.call(this, key);
    };
  });
  await page.goto("/");
  await expect(page.getByRole("navigation", { name: "Workspace views" })).toBeVisible();
  await expect(page.locator("html")).not.toHaveAttribute("data-panel-reads");
  await page.setViewportSize({ width: 1200, height: 844 });
  await expect(page.locator("html")).toHaveAttribute("data-panel-reads", /e2e\.tauminus\.sidebar/u);
  await expect(page.locator("html")).toHaveAttribute(
    "data-panel-reads",
    /e2e\.tauminus\.inspector/u,
  );
});

test("returns to the host search draft after crossing the frame boundary", async ({ page }) => {
  await page.goto("/");
  const search = page.getByRole("searchbox", { name: "Search hosts" });
  await search.fill("dev draft");
  await page.setViewportSize({ width: 390, height: 844 });
  await page
    .getByRole("navigation", { name: "Workspace views" })
    .getByRole("button", { name: "Hosts" })
    .click();
  await expect(search).toHaveValue("dev draft");
  await search.fill("phone draft");
  await page.setViewportSize({ width: 1200, height: 844 });
  await expect(search).toHaveValue("phone draft");
});

async function checkButtons(scope: Locator) {
  const buttons = scope.getByRole("button").filter({ visible: true });
  await expect(buttons.first()).toBeVisible();
  const small = await buttons.evaluateAll((elements) =>
    elements.flatMap((element) => {
      const { width, height } = element.getBoundingClientRect();
      if (width >= 44 && height >= 44) return [];
      const name = element.getAttribute("aria-label") || element.textContent?.trim();
      return [{ name, width, height }];
    }),
  );
  expect(small).toEqual([]);
}

test.describe("phone touch targets", () => {
  test.use({ hasTouch: true, viewport: { width: 390, height: 844 } });

  test("gives buttons on the four screens and the tab sheet a 44 px target", async ({ page }) => {
    await page.goto("/");
    const nav = page.getByRole("navigation", { name: "Workspace views" });
    async function checkScreen(screen: string) {
      await nav.getByRole("button", { name: screen }).tap();
      await expect(page.getByRole("main", { name: screen, exact: true })).toBeVisible();
      await checkButtons(page.locator(".tm-phone-frame"));
    }

    await checkScreen("Agents");
    await checkScreen("Hosts");
    await page.getByRole("button", { name: "Show tabs in Home" }).tap();
    await expect(page.getByRole("button", { name: "Hide tabs in Home" })).toBeVisible();
    await checkButtons(page.getByRole("main", { name: "Hosts", exact: true }));
    await checkScreen("More");
    await checkScreen("Terminal");
    await page
      .getByRole("banner")
      .getByRole("button", { name: /Show \d+ tabs?/u })
      .tap();
    await checkButtons(page.getByRole("dialog", { name: /Tabs in/u }));
  });
});

test.describe("landscape with a touch pointer", () => {
  test.use({ hasTouch: true, viewport: { width: 844, height: 499 } });
  test("hides the icons at 499 px and returns to desktop at 500 px", async ({ page }) => {
    await page.goto("/");
    const nav = page.getByRole("navigation", { name: "Workspace views" });
    await expect(nav).toBeVisible();
    await expect(nav.getByRole("button")).toHaveCount(4);
    await expect(nav.locator("svg:visible")).toHaveCount(0);
    await page.setViewportSize({ width: 844, height: 500 });
    await expect(nav).toHaveCount(0);
  });
});
