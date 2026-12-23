// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type Locator, expect, test } from "@playwright/test";

import { TEN_HOSTS } from "./fixtures/index.ts";
import { frame } from "./pages/index.ts";

test.use({ viewport: { width: 1080, height: 720 } });

async function settle(dialog: Locator) {
  await dialog.evaluate(async (el) => {
    await document.fonts.ready;
    await Promise.all(el.getAnimations().map((animation) => animation.finished));
  });
}

async function geometry(dialog: Locator) {
  return dialog.evaluate((panel) => {
    const body = panel.querySelector(".tm-dialog-body");
    if (!body) throw new Error("Missing dialog body");
    // oxlint-disable-next-line unicorn/consistent-function-scoping -- Playwright serializes this callback.
    const rect = (el: Element) => {
      const { x, y, width, height } = el.getBoundingClientRect();
      return { x, y, width, height };
    };
    return {
      panel: rect(panel),
      overflow: body.scrollHeight - body.clientHeight,
      controls: Array.from(
        panel.querySelectorAll(
          ".tm-dialog-main :is(input, .tm-connection-dialog button, .tm-select, .tm-dialog-foot, .tm-dialog-foot button)",
        ),
        rect,
      ),
    };
  });
}

for (const theme of ["light", "dark"] as const) {
  test.describe(theme, () => {
    test.use({ colorScheme: theme });
    test.beforeEach(async ({ page }) => {
      await page.addInitScript((seed) => {
        window.tauminusSeed = seed;
      }, TEN_HOSTS);
      await page.goto("/");
      await frame(page).ready();
      await page.evaluate((name) => {
        document.documentElement.classList.remove("light", "dark");
        document.documentElement.classList.add(name);
      }, theme);
    });

    test("Quick connect keeps validation next to the footer at desktop size", async ({ page }) => {
      await page.setViewportSize({ width: 1440, height: 900 });
      const sidebar = frame(page);
      await sidebar.addHostButton.click();
      const dialog = sidebar.addHostDialog;
      const quick = dialog.getByRole("textbox", { name: "Quick connect" });
      await quick.fill("alice@build.test:70000");
      await quick.press("Tab");
      const error = dialog.getByRole("alert").filter({ hasText: /port/i });
      await expect(error).toBeVisible();
      await settle(dialog);
      const tabs = dialog.getByRole("tab", { name: "Create connection" });
      expect(await tabs.boundingBox()).toMatchObject({ x: 460, y: 193, width: 258, height: 32 });
      await expect(dialog.getByRole("heading", { name: "Add host" })).toHaveCSS(
        "font-size",
        "15px",
      );
      const advanced = await dialog.getByRole("button", { name: "Advanced" }).boundingBox();
      expect(advanced).toMatchObject({ x: 452, height: 30 });
      expect(advanced?.width).toBeCloseTo(94.72, 0);
      expect(advanced?.y).toBeCloseTo(624.81, 0);
      const save = dialog.getByRole("button", { name: "Save host" });
      expect((await save.boundingBox())?.width).toBeCloseTo(87.72, 0);
      const alert = await error.boundingBox();
      expect(alert).toMatchObject({ x: 460, width: 512, height: 18 });
      expect(Math.abs(alert!.y - 701)).toBeLessThanOrEqual(1);
    });

    test("Add host keeps tabs fixed and fills the import overview", async ({ page }) => {
      const sidebar = frame(page);
      await sidebar.addHostButton.click();
      const dialog = sidebar.addHostDialog;
      const tabs = dialog.getByRole("tablist");
      const body = dialog.locator(".tm-dialog-body");
      await settle(dialog);
      const initial = await tabs.boundingBox();
      await dialog.getByRole("button", { name: "Advanced" }).click();
      await body.evaluate((el) => {
        el.scrollTop = el.scrollHeight;
      });
      expect(await body.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
      expect(await tabs.boundingBox()).toEqual(initial);
      await dialog.getByRole("tab", { name: "File or cloud" }).click();
      expect(await tabs.boundingBox()).toEqual(initial);
      expect(await body.evaluate((el) => el.scrollTop)).toBe(0);
      const sources = await dialog.locator(".tm-ah-section").first().boundingBox();
      const csv = await dialog.locator(".tm-ah-source").last().boundingBox();
      expect(sources!.y + sources!.height - csv!.y - csv!.height).toBeCloseTo(14, 0);
      const card = await dialog.locator(".tm-ah-section").last().boundingBox();
      const done = await dialog.getByRole("button", { name: "Done" }).boundingBox();
      expect(done!.y - card!.y - card!.height).toBeCloseTo(24, 0);
      await page.keyboard.press("ArrowLeft");
      await expect(dialog.getByRole("tab", { name: "Create connection" })).toBeFocused();
      expect(await tabs.boundingBox()).toEqual(initial);
      expect(await body.evaluate((el) => el.scrollTop)).toBe(0);
    });

    test("compact Add host keeps all modes accessible above the scrolled form", async ({
      page,
    }) => {
      await page.setViewportSize({ width: 320, height: 568 });
      await page
        .getByRole("navigation", { name: "Workspace views" })
        .getByRole("button", { name: "Hosts", exact: true })
        .click();
      await page
        .getByRole("main", { name: "Hosts" })
        .getByRole("button", { name: "Add host", exact: true })
        .click();
      const dialog = frame(page).addHostDialog;
      await settle(dialog);
      const tabs = dialog.getByRole("tablist");
      const before = await tabs.boundingBox();
      const modes = tabs.getByRole("tab");
      await expect(modes).toHaveCount(3);
      await modes.first().focus();
      await expect(modes.first()).toBeInViewport({ ratio: 1 });
      await page.keyboard.press("ArrowRight");
      await expect(modes.nth(1)).toBeFocused();
      await expect(modes.nth(1)).toBeInViewport({ ratio: 1 });
      await page.keyboard.press("ArrowRight");
      await expect(modes.last()).toBeFocused();
      await expect(modes.last()).toBeInViewport({ ratio: 1 });
      await page.keyboard.press("Home");
      await expect(modes.first()).toBeFocused();
      await dialog.getByRole("button", { name: "Advanced" }).click();
      const body = dialog.locator(".tm-dialog-body");
      await body.evaluate((el) => {
        el.scrollTop = el.scrollHeight;
      });
      expect(await body.evaluate((el) => el.scrollTop)).toBeGreaterThan(0);
      expect(await tabs.boundingBox()).toEqual(before);
      await expect(tabs).toBeInViewport({ ratio: 1 });
      await tabs.getByRole("tab", { name: "File or cloud" }).click();
      await expect(tabs).toBeInViewport({ ratio: 1 });
      expect(await body.evaluate((el) => el.scrollTop)).toBe(0);
    });

    test("CSV mapping keeps the preview actions in view", async ({ page }) => {
      await page.setViewportSize({ width: 1440, height: 900 });
      const sidebar = frame(page);
      await sidebar.addHostButton.click();
      const dialog = sidebar.addHostDialog;
      await dialog.getByRole("tab", { name: "File or cloud" }).click();
      const list = dialog.getByRole("button", { name: "List hosts" });
      await settle(dialog);
      expect((await list.boundingBox())?.width).toBeCloseTo(107.58, 0);
      await dialog.getByText("CSV", { exact: true }).first().click();
      const preview = dialog.getByRole("region", { name: "CSV import preview" });
      const apply = preview.getByRole("button", { name: "Import selected hosts" });
      await expect(apply).toBeInViewport({ ratio: 1 });
      await settle(dialog);
      const tab = dialog.getByRole("tab", { name: "File or cloud" });
      expect(await tab.boundingBox()).toMatchObject({ y: 193, height: 32 });
      const action = await apply.boundingBox();
      const refresh = preview.getByRole("button", { name: "Refresh preview" });
      const box = await refresh.boundingBox();
      expect(box?.width).toBeCloseTo(112, 0);
      expect(box?.y).toBeCloseTo(367.7, 0);
      expect(action?.width).toBeCloseTo(143.66, 0);
      expect(action?.height).toBe(30);
      expect(action?.y).toBeCloseTo(653, 0);
      const cloud = dialog.getByText("From a cloud account", { exact: false }).first();
      await expect(cloud).not.toBeInViewport();
    });

    test("Add project keeps space for folder feedback at desktop size", async ({ page }) => {
      await page.setViewportSize({ width: 1440, height: 900 });
      const sidebar = frame(page);
      await sidebar.host("dev-box").getByRole("button", { name: "Add project on dev-box" }).click();
      const dialog = page.getByRole("dialog", { name: "Add project" });
      const folder = dialog.getByRole("textbox", { name: "Folder" });
      await expect(folder).toBeFocused();
      await settle(dialog);
      const name = dialog.getByRole("textbox", { name: "Name", exact: true });
      const list = dialog.getByRole("listbox");
      await expect(list).toBeVisible();
      const surface = await dialog.evaluate((node) => getComputedStyle(node).backgroundColor);
      await expect(list).toHaveCSS("background-color", surface);
      expect(
        await list.evaluate((node) => getComputedStyle(node.parentElement!).backgroundColor),
      ).not.toBe(surface);
      const before = await name.boundingBox();
      expect(before?.y).toBeCloseTo(646.36, 0);
      await folder.fill("relative");
      await expect(folder).toHaveAttribute("aria-invalid", "true");
      expect(await name.boundingBox()).toEqual(before);
    });

    test("Add host holds every control still during validation and lookup", async ({ page }) => {
      const sidebar = frame(page);
      await sidebar.addHostButton.click();
      const dialog = sidebar.addHostDialog;
      const quick = dialog.getByRole("textbox", { name: "Quick connect" });
      const port = dialog.getByRole("textbox", { name: "Port" });
      await quick.fill("alice@build.test:22");
      await settle(dialog);
      const before = await geometry(dialog);
      expect(before.panel).toMatchObject({ width: 588, height: 640 });
      expect(before.overflow).toBe(0);
      await expect(dialog.locator(".tm-validation")).toHaveCSS("height", "36px");
      const advanced = dialog.getByRole("button", { name: "Advanced" });
      await expect(advanced).toHaveCSS("height", "30px");
      await expect(advanced).toHaveCSS("font-weight", "500");
      await quick.fill("alice@build.test:70000");
      expect(await geometry(dialog)).toEqual(before);
      await quick.press("Tab");
      await expect(quick).toHaveAttribute("aria-invalid", "true");
      await expect(quick).toHaveAccessibleDescription(/port/i);
      expect(await geometry(dialog)).toEqual(before);
      await quick.fill("alice@build.test:2222");
      await expect(quick).not.toHaveAttribute("aria-invalid");
      await port.fill("70000");
      await port.press("Tab");
      await expect(port).toHaveAccessibleDescription("Port must be 1 to 65535");
      expect(await geometry(dialog)).toEqual(before);
      await port.fill("22");
      await port.press("Tab");
      await expect(port).not.toHaveAttribute("aria-invalid");
      // Cover the 150 ms debounced login lookup and the following paints.
      await dialog.evaluate(async (el) => {
        const start = performance.now();
        const body = el.querySelector(".tm-dialog-body")!;
        while (performance.now() - start < 300) {
          if (
            body.scrollHeight > body.clientHeight ||
            el.textContent?.includes("A vault key this host inherits")
          )
            throw new Error("Unstable login hint");
          // oxlint-disable-next-line no-await-in-loop -- Inspect every successive frame during lookup.
          await new Promise(requestAnimationFrame);
        }
      });
      expect(await geometry(dialog)).toEqual(before);
      await dialog.getByRole("button", { name: "Advanced" }).click();
      await dialog.locator(".tm-dialog-body").evaluate((body) => {
        body.scrollTop = body.scrollHeight;
      });
      await expect(dialog.getByRole("tab", { name: "File or cloud" })).toBeInViewport({ ratio: 1 });
      await expect(dialog.getByRole("button", { name: "Save host" })).toBeInViewport({ ratio: 1 });
    });

    test("the stacked form aligns its title, fields and footer at desktop size", async ({
      page,
    }) => {
      await page.setViewportSize({ width: 1440, height: 900 });
      await frame(page)
        .host("dev-box")
        .getByRole("button", { name: "Add project on dev-box" })
        .click();
      const dialog = page.getByRole("dialog", { name: "Add project" });
      await settle(dialog);
      const title = dialog.getByRole("heading", { name: "Add project" });
      await expect(title).toHaveCSS("font-size", "16px");
      const close = dialog.getByRole("button", { name: "Close", exact: true });
      expect((await close.boundingBox())?.y).toBeCloseTo((await title.boundingBox())!.y, 1);
      const foreground = await title.evaluate((el) => getComputedStyle(el).color);
      const host = dialog.getByText("Host", { exact: true });
      await expect(host).toHaveCSS("font-size", "11px");
      await expect(host).not.toHaveCSS("color", foreground);
      await Promise.all(
        ["Folder", "Name"].map(async (label) => {
          const field = dialog.getByText(label, { exact: true });
          await expect(field).toHaveCSS("color", foreground);
          await expect(field).toHaveCSS("font-size", "12px");
        }),
      );
      const action = dialog.getByRole("button", { name: "Add project", exact: true });
      const { panel, overflow } = await geometry(dialog);
      const button = (await action.boundingBox())!;
      expect(overflow).toBe(0);
      expect(panel.x + panel.width - button.x - button.width).toBeCloseTo(24, 1);
      expect(panel.y + panel.height - button.y - button.height).toBeCloseTo(20, 1);
    });

    test("Folder choices retain keyboard focus in forced colors", async ({ page }) => {
      await page.emulateMedia({ forcedColors: "active" });
      const sidebar = frame(page);
      await sidebar.host("dev-box").getByRole("button", { name: "Add project on dev-box" }).click();
      const dialog = page.getByRole("dialog", { name: "Add project" });
      const home = dialog.getByRole("option", { name: "home", exact: true });
      await home.dblclick();
      const list = dialog.getByRole("listbox", { name: "Folders in /home", exact: true });
      const choices = list.getByRole("option");
      await expect(choices.first()).toBeFocused();
      await page.keyboard.press("ArrowDown");
      const next = choices.nth(1);
      await expect(next).toBeFocused();
      await expect(next).toHaveCSS("outline-style", "solid");
      await expect(next).toHaveCSS("outline-width", "2px");
      await expect(next).toHaveCSS("outline-offset", "-2px");
    });

    test("Add project reserves the picker through navigation, invalid paths and local Browse", async ({
      page,
    }) => {
      const sidebar = frame(page);
      await sidebar.host("dev-box").getByRole("button", { name: "Add project on dev-box" }).click();
      const dialog = page.getByRole("dialog", { name: "Add project" });
      const folder = dialog.getByRole("textbox", { name: "Folder" });
      await expect(folder).toBeFocused();
      await settle(dialog);
      const picker = dialog.locator(".tm-folder-picker");
      const box = await picker.boundingBox();
      expect(box).toMatchObject({ width: 540, height: 204 });
      const before = await geometry(dialog);
      expect(before.panel).toMatchObject({ width: 588, height: 625 });
      expect(before.overflow).toBe(0);
      await dialog.getByRole("option", { name: "home", exact: true }).dblclick();
      await expect(
        dialog.getByRole("listbox", { name: "Folders in /home", exact: true }),
      ).toBeVisible();
      expect(await picker.boundingBox()).toEqual(box);
      await folder.fill("relative");
      await expect(folder).toHaveAttribute("aria-invalid", "true");
      expect(await geometry(dialog)).toEqual(before);
      await dialog.getByRole("button", { name: "Host", exact: true }).click();
      await page.getByRole("option", { name: "This computer" }).click();
      await expect(dialog.getByRole("button", { name: /Browse/ })).toBeVisible();
      expect(await picker.boundingBox()).toEqual(box);
      expect(await geometry(dialog)).toEqual(before);
    });
  });
}
