// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Page } from "@playwright/test";
import { TEN_HOSTS } from "./fixtures/data.ts";

async function checkHeaderSearch(page: Page) {
  const search = page.getByRole("banner").getByRole("button", { name: "Search commands" });
  await expect(search).toBeVisible();
  const size = await search.boundingBox();
  expect(size?.width).toBeGreaterThanOrEqual(44);
  expect(size?.height).toBeGreaterThanOrEqual(44);
  await search.tap();
  const palette = page.getByRole("dialog", { name: "Command palette" });
  const input = palette.getByRole("combobox", { name: "Search commands" });
  await expect(input).toBeFocused();
  await input.press("Escape");
  await expect(palette).toHaveCount(0);
}

test.use({ viewport: { width: 390, height: 420 }, reducedMotion: "reduce", hasTouch: true });

test("uses the host list's scroll position and opens Add host from its compact heading", async ({
  page,
}) => {
  await page.addInitScript((seed) => {
    window.tauminusSeed = seed;
  }, TEN_HOSTS);
  await page.goto("/");
  const tabs = page.getByRole("navigation", { name: "Workspace views" });
  await tabs.getByRole("button", { name: "Hosts" }).click();
  const banner = page.getByRole("banner");
  const title = banner.getByRole("heading", { name: "Hosts" });
  await expect(title).toHaveCSS("font-size", "28px");
  await expect(banner.getByText("10 hosts, 1 connected")).toBeVisible();

  const main = page.getByRole("main", { name: "Hosts" });
  const footer = page.getByRole("contentinfo", { name: "Status bar" });
  await Promise.all(
    [banner, main, footer, tabs].map((landmark) => expect(landmark).toHaveCount(1)),
  );
  expect(
    await main.evaluate((el) => [
      el.previousElementSibling?.tagName,
      el.nextElementSibling?.tagName,
      el.nextElementSibling?.nextElementSibling?.tagName,
    ]),
  ).toEqual(["HEADER", "FOOTER", "NAV"]);
  await expect(main).toHaveClass("tm-phone-main");
  await expect(main).toHaveCSS("overflow-y", "auto");
  expect(
    await main.evaluate((el) => el.previousElementSibling?.matches("header.tm-phone-header")),
  ).toBe(true);
  const scroll = (top: number) =>
    main.evaluate((el, value) => {
      el.scrollTop = value;
      return new Promise<void>((done) =>
        requestAnimationFrame(() => requestAnimationFrame(() => done())),
      );
    }, top);
  await main.hover();
  await page.mouse.wheel(0, 80);
  await expect.poll(() => main.evaluate((el) => el.scrollTop)).toBeGreaterThan(40);
  await expect(title).toHaveCSS("font-size", "16px");
  await scroll(40);
  await expect(title).toHaveCSS("font-size", "28px");
  await scroll(41);
  await expect(title).toHaveCSS("font-size", "16px");
  await expect(title).toHaveCSS("transition-duration", "0s");
  await expect(banner).toHaveCSS("height", "52px");
  await scroll(40);
  await expect(title).toHaveCSS("font-size", "28px");
  await scroll(41);
  await expect(title).toHaveCSS("font-size", "16px");
  await tabs.getByRole("button", { name: "More" }).click();
  await expect(banner.getByRole("heading", { name: "More" })).toHaveCSS("font-size", "28px");
  await tabs.getByRole("button", { name: "Hosts" }).click();
  expect(await main.evaluate((el) => el.scrollTop)).toBe(0);
  await expect(title).toHaveCSS("font-size", "28px");
  await scroll(41);
  await expect(title).toHaveCSS("font-size", "16px");
  await banner.getByRole("button", { name: "Add host" }).click();
  await expect(page.getByRole("dialog", { name: "Add host" })).toBeVisible();
});

test("returns to More through Start's named back button", async ({ page }) => {
  await page.goto("/");
  await checkHeaderSearch(page);
  const tabs = page.getByRole("navigation", { name: "Workspace views" });
  await tabs.getByRole("button", { name: "More" }).click();
  await page.getByRole("main", { name: "More" }).getByRole("button", { name: "Start" }).click();
  const banner = page.getByRole("banner");
  await expect(banner.getByRole("heading", { name: "Start" })).toBeVisible();
  await checkHeaderSearch(page);
  await banner.getByRole("button", { name: "Back to More" }).click();
  await expect(banner.getByRole("heading", { name: "More" })).toBeVisible();
  await expect(page.getByRole("main", { name: "Start" })).toHaveCount(0);
  await expect(tabs.getByRole("button", { name: "More" })).toHaveAttribute("aria-current", "page");
});
