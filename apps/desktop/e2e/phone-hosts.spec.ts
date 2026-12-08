// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";

test.use({ viewport: { width: 390, height: 844 }, hasTouch: true });

function visibleAboveKeyboard(element: Element): boolean {
  const { top, bottom, left, width } = element.getBoundingClientRect();
  const viewport = window.visualViewport!;
  const x = left + width / 2;
  return (
    top >= viewport.offsetTop &&
    bottom <= viewport.offsetTop + viewport.height &&
    element.contains(document.elementFromPoint(x, top + 1)) &&
    element.contains(document.elementFromPoint(x, bottom - 1))
  );
}

for (const { width, height, visibleHeight } of [
  { width: 390, height: 844, visibleHeight: 470 },
  { width: 844, height: 390, visibleHeight: 244 },
]) {
  test(`keeps the focused Add host field and Connect action above the keyboard at ${width}x${height}`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height });
    await page.goto("/");
    await page
      .getByRole("navigation", { name: "Workspace views" })
      .getByRole("button", { name: "Hosts" })
      .tap();
    await page.getByRole("banner").getByRole("button", { name: "Add host" }).tap();
    const form = page.getByRole("dialog", { name: "Add host" });
    await form.getByRole("textbox", { name: "Quick connect" }).fill("alice@prompt.test");
    const field = form.getByRole("textbox", { name: "User name" });
    const connect = form.getByRole("button", { name: "Connect & check environment" });
    await field.tap();
    if (width > height) {
      // Start with the focused field near the footer, where the keyboard will cover it.
      await field.evaluate((el) => el.scrollIntoView({ block: "end", behavior: "instant" }));
      await expect
        .poll(() => field.evaluate((el) => el.getBoundingClientRect().bottom))
        .toBeGreaterThan(visibleHeight);
      await expect.poll(() => field.evaluate(visibleAboveKeyboard)).toBe(true);
    }
    await page.evaluate((heightAfterResize) => {
      const viewport = window.visualViewport!;
      Object.defineProperty(viewport, "height", { configurable: true, value: heightAfterResize });
      viewport.dispatchEvent(new Event("resize"));
    }, visibleHeight);

    await expect
      .poll(() => form.evaluate((el) => Math.round(el.getBoundingClientRect().bottom)))
      .toBe(visibleHeight);
    await expect(field).toBeFocused();
    await expect.poll(() => field.evaluate(visibleAboveKeyboard)).toBe(true);
    await expect.poll(() => connect.evaluate(visibleAboveKeyboard)).toBe(true);
    await connect.tap();
    await expect(form.getByTestId("host-key-fingerprint")).toBeVisible();
  });
}

test("opens project screens and both Add host entry points from the phone frame", async ({
  page,
}) => {
  await page.goto("/");
  const nav = page.getByRole("navigation", { name: "Workspace views" });
  const hosts = nav.getByRole("button", { name: "Hosts" });
  await hosts.click();
  const local = page.getByRole("region", { name: "This computer", exact: true });
  await expect(local.getByRole("button", { name: "Home", exact: true })).toBeVisible();
  const topAdd = page.getByRole("banner").getByRole("button", { name: "Add host" });
  const listAdd = page
    .getByRole("main", { name: "Hosts" })
    .getByRole("button", { name: "Add host", exact: true });
  for (const trigger of [topAdd, listAdd]) {
    // oxlint-disable-next-line no-await-in-loop -- each trigger opens the same form
    await trigger.click();
    const dialog = page.getByRole("dialog", { name: "Add host" });
    // oxlint-disable-next-line no-await-in-loop -- measure after the form opens
    await expect(dialog).toBeVisible();
    // oxlint-disable-next-line no-await-in-loop -- each opener must present the full-screen form
    await expect
      .poll(async () => {
        const box = await dialog.boundingBox();
        return box && [Math.round(box.width), Math.round(box.height)];
      })
      .toEqual([390, 844]);
    // oxlint-disable-next-line no-await-in-loop -- close before testing another entry point
    await dialog.getByRole("button", { name: "Back to Hosts" }).click();
  }
  const projectMenu = local.getByRole("button", { name: "More actions for Home" });
  await projectMenu.click();
  await page
    .getByRole("dialog", { name: "Actions for Home" })
    .getByRole("button", { name: "Files", exact: true })
    .click();
  await expect(page.getByRole("tabpanel", { name: "Files" })).toBeVisible();
  await page.getByRole("button", { name: "Back to Hosts" }).click();
  await projectMenu.click();
  await page
    .getByRole("dialog", { name: "Actions for Home" })
    .getByRole("button", { name: "Changes", exact: true })
    .click();
  await expect(page.getByRole("tabpanel", { name: "Changes" })).toBeVisible();
  await page.getByRole("button", { name: "Back to Hosts" }).click();
  await local.getByRole("button", { name: "Home", exact: true }).click();
  await expect(nav.getByRole("button", { name: "Terminal" })).toHaveAttribute(
    "aria-current",
    "page",
  );
});

test("leaving the phone frame closes the project Files page", async ({ page }) => {
  await page.goto("/");
  const views = page.getByRole("navigation", { name: "Workspace views" });
  const hosts = views.getByRole("button", { name: "Hosts", exact: true });
  await hosts.click();
  await page.getByRole("button", { name: "More actions for Home" }).click();
  await page
    .getByRole("dialog", { name: "Actions for Home" })
    .getByRole("button", { name: "Files", exact: true })
    .click();
  const files = page.getByRole("dialog", { name: "Files", exact: true });
  await expect(files).toBeVisible();
  await page.setViewportSize({ width: 1200, height: 844 });
  await expect(views).toHaveCount(0);
  await expect(files).toHaveCount(0);
  await page.setViewportSize({ width: 390, height: 844 });
  await hosts.click();
  await expect(page.getByRole("main", { name: "Hosts" })).toBeVisible();
  await expect(files).toHaveCount(0);
});

test("keeps the Add host draft when Back is followed by Keep editing", async ({ page }) => {
  await page.goto("/");
  await page
    .getByRole("navigation", { name: "Workspace views" })
    .getByRole("button", { name: "Hosts" })
    .click();
  await page.getByRole("banner").getByRole("button", { name: "Add host" }).click();
  const form = page.getByRole("dialog", { name: "Add host" });
  const host = form.getByRole("textbox", { name: "Host name or IP" });
  await form.getByRole("textbox", { name: "Quick connect" }).fill("alice@prompt.test");
  await form.getByRole("button", { name: "Connect & check environment" }).click();
  await expect(form.getByTestId("host-key-fingerprint")).toBeVisible();
  await form.getByRole("button", { name: "Back", exact: true }).click();
  await expect(host).toHaveValue("prompt.test");
  await form.getByRole("button", { name: "Back to Hosts" }).click();
  await expect(page.getByRole("heading", { name: "Discard unsaved input?" })).toBeVisible();
  await page.getByRole("button", { name: "Keep editing" }).click();
  await expect(host).toHaveValue("prompt.test");
  await form.getByRole("button", { name: "Back to Hosts" }).click();
  await page.getByRole("button", { name: "Discard", exact: true }).click();
  await expect(page.getByRole("main", { name: "Hosts" })).toBeVisible();
  await expect(form).toHaveCount(0);
});
