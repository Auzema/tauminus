// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Layout across window sizes, host navigation, adaptive dialogs, touch targets and theme changes.

import { type Locator, type Page, expect, test } from "@playwright/test";
import { bootScenario, TEN_HOSTS } from "./fixtures/index.ts";
import { dialogs, frame, settings as settingsPage, palette as palettePage } from "./pages/index.ts";
import { expectPhoneDialogBounds } from "./phone-controls.ts";

const sidebar = (page: Page) => frame(page).sidebar;
const hostsButton = (page: Page) => frame(page).sidebarToggle;
const phoneTab = (page: Page, name: string) =>
  page
    .getByRole("navigation", { name: "Workspace views" })
    .getByRole("button", { name, exact: true });
const focusedScreen = (page: Page) => frame(page).focusedScreen;

const PHONE = { width: 390, height: 844 };

for (const theme of ["dark", "light"] as const) {
  for (const [width, height] of [
    [1440, 900],
    [1080, 720],
  ] as const) {
    test(`aligns desktop headers and theme surfaces at ${width} in ${theme}`, async ({ page }) => {
      await page.setViewportSize({ width, height });
      await page.addInitScript((mode) => localStorage.setItem("tauminus.theme", mode), theme);
      await bootScenario(page, "ten-hosts");
      await page.evaluate(() => document.fonts.ready);
      const f = frame(page);
      const terminal = f.tab({ selected: true });
      const inspector = page.getByRole("region", { name: "Project Inspector" });
      const files = inspector.getByRole("tab", { name: "Files", exact: true });
      const hosts = f.sidebar.getByRole("button", { name: "Hosts", exact: true });
      await expect(inspector.getByRole("tab", { name: "Changes" })).toHaveCount(0);
      const controls = [
        hosts,
        terminal,
        f.newTabButton,
        page.getByRole("button", { name: "Pane layout" }),
        files,
        inspector.getByRole("tab", { name: "Ports", exact: true }),
      ];
      const centers = await Promise.all(
        controls.map((control) =>
          control.evaluate((el) => {
            const box = el.getBoundingClientRect();
            return box.y + box.height / 2;
          }),
        ),
      );
      expect(Math.max(...centers) - Math.min(...centers)).toBeLessThanOrEqual(1);
      const toggle = await f.inspectorToggle.evaluate((el) => {
        const box = el.getBoundingClientRect();
        return box.y + box.height / 2;
      });
      expect(toggle).toBe(20);
      expect(centers[0]).toBe(56);
      expect(await f.newTabButton.boundingBox()).toMatchObject({ y: 40, width: 36, height: 32 });
      expect(await f.panes.first().boundingBox()).toMatchObject({ y: 76, height: height - 100 });
      const tab = terminal.locator("..");
      await Promise.all(
        [tab, files].map(async (item) => {
          await expect(item).toHaveCSS("height", "32px");
          await expect(item).toHaveCSS("border-bottom-width", "0px");
          await expect(item).toHaveCSS("text-decoration-line", "none");
          await expect(item).toHaveCSS("border-radius", "7px");
        }),
      );
      const root = inspector.locator(".inspector-root");
      await expect(root).toHaveCSS("margin-top", "6px");
      await expect(root).toHaveCSS("margin-bottom", "6px");
      const samples = await Promise.all(
        [page.getByRole("banner"), f.panes.first(), tab, files].map((surface) =>
          surface.evaluate((el) => {
            const ctx = document.createElement("canvas").getContext("2d")!;
            ctx.fillStyle = getComputedStyle(el).backgroundColor;
            ctx.fillRect(0, 0, 1, 1);
            return Array.from(ctx.getImageData(0, 0, 1, 1).data);
          }),
        ),
      );
      expect(samples).toEqual(
        theme === "dark"
          ? [
              [14, 14, 14, 255],
              [18, 18, 18, 255],
              [24, 24, 24, 255],
              // The hover tint, over the Inspector's surface.
              [255, 255, 255, 14],
            ]
          : [
              [241, 244, 246, 255],
              [255, 255, 255, 255],
              [255, 255, 255, 255],
              [18, 36, 36, 14],
            ],
      );
    });
  }
}

test("the terminal grid fits inside its padded pane after maximizing and restoring", async ({
  page,
}) => {
  await page.goto("/");
  const host = page.getByTestId("terminal-host").first();
  const checkSize = async (width: number, height: number) => {
    await page.setViewportSize({ width, height });
    await expect
      .poll(() =>
        host.evaluate((el) => {
          const screen = el.querySelector(".xterm-screen")?.getBoundingClientRect();
          if (!screen?.height) return false;
          const bounds = el.getBoundingClientRect();
          const style = getComputedStyle(el);
          return (
            screen.bottom <= bounds.bottom - parseFloat(style.paddingBottom) + 1 &&
            screen.right <= bounds.right - parseFloat(style.paddingRight) + 1
          );
        }),
      )
      .toBe(true);
  };
  await checkSize(996, 712);
  await checkSize(1707, 912);
  await checkSize(996, 712);
});

async function noSideScroll(page: Page) {
  expect(await frame(page).sideOverflow()).toBeLessThanOrEqual(0);
}

async function importConfig(page: Page) {
  await frame(page).importSshConfig();
  // The toast says so; dismissed, it covers no button at the bottom.
  const toast = page.getByRole("region", { name: "Notifications" }).getByRole("status");
  await expect(toast).toHaveText(/^Imported 3 hosts\. Connect to run preflight\./u);
  await toast.getByRole("button", { name: "Dismiss" }).click();
  await expect(toast).toHaveCount(0);
}

async function expectPointer(control: Locator) {
  await control.hover();
  await expect(control).toHaveCSS("cursor", "pointer");
}

test("desktop cursors distinguish actions, disabled commands, typing and resize", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/");
  await expect(page.getByRole("button", { name: "More sidebar actions" })).toHaveCount(0);
  await expectPointer(page.getByRole("treeitem").first());
  await expectPointer(page.getByRole("tab").first());
  await expect(page.getByRole("separator", { name: "Resize sidebar" })).toHaveCSS(
    "cursor",
    "col-resize",
  );
  await page.keyboard.press("Control+Shift+P");
  await expect(palettePage(page).input).toHaveCSS("cursor", "text");
  const options = page.getByRole("option");
  await expect(options.and(page.locator('[aria-disabled="true"]')).first()).toHaveCSS(
    "cursor",
    "not-allowed",
  );
  await expect(options.and(page.locator(':not([aria-disabled="true"])')).first()).toHaveCSS(
    "cursor",
    "pointer",
  );
});

for (const width of [1200, 683, 390]) {
  test(`keeps the window controls and drag region usable over Add host at ${width} px`, async ({
    page,
  }) => {
    await page.setViewportSize({ width, height: 760 });
    await page.addInitScript(() => Object.assign(window, { isTauri: true }));
    await page.goto("/");
    if (width < 760) await phoneTab(page, "Hosts").click();
    const opener =
      width < 760
        ? page.getByRole("banner").getByRole("button", { name: "Add host", exact: true })
        : frame(page).addHostButton;
    await opener.click();
    const dialog = frame(page).addHostDialog;
    const address = dialog.getByRole("textbox", { name: "Host name or IP", exact: true });
    await address.fill("draft.test");

    const controls = page.getByRole("group", { name: "Window", exact: true });
    const caption = await controls.evaluate((group) => {
      const bar = group.closest("[data-tauri-drag-region]")!.getBoundingClientRect();
      // This point would hit Search in the unobstructed desktop header.
      const x = bar.left + bar.width / 2;
      const y = bar.top + bar.height / 2;
      return {
        x,
        y,
        bottom: bar.bottom,
        drag: document.elementFromPoint(x, y)?.hasAttribute("data-tauri-drag-region"),
      };
    });
    expect(caption.drag).toBe(true);
    if (width < 760) await expectPhoneDialogBounds(dialog, caption.bottom);
    else expect((await dialog.boundingBox())!.y).toBeGreaterThanOrEqual(caption.bottom);
    await page.mouse.click(caption.x, caption.y);
    await expect(address).toBeFocused();
    await controls
      .getByRole("button", { name: "Maximize", exact: true })
      .click({ position: { x: 1, y: 1 } });
    await controls.getByRole("button", { name: "Restore down" }).click();
    const state = () => page.evaluate(() => globalThis.tauminusFakeLifecycle?.windowState);
    await controls.getByRole("button", { name: "Minimize", exact: true }).click();
    await expect.poll(state).toBe("minimized");
    const close = controls.getByRole("button", { name: "Close to tray" });
    await expect(close).toBeVisible();
    // The last pixel belongs to Close even over a modal.
    await page.mouse.move(width - 1, 1);
    expect(await close.evaluate((button) => button.matches(":hover"))).toBe(true);
    await page.mouse.click(width - 1, 1);
    await expect.poll(state).toBe("tray");
    await expect(address).toBeFocused();
    await expect(address).toHaveValue("draft.test");

    await page.keyboard.press("Escape");
    const keep = dialog.getByRole("button", { name: "Keep editing" });
    await expect(keep).toBeFocused();
    const discard = dialog.getByRole("button", { name: "Discard" });
    await discard.focus();
    await page.keyboard.press("Tab");
    expect(await dialog.evaluate((el) => el.contains(document.activeElement))).toBe(true);
    await page.keyboard.press("Shift+Tab");
    await expect(discard).toBeFocused();
    await page.keyboard.press("Escape");
    await expect(address).toBeFocused();
    await page.keyboard.press("Escape");
    await discard.click();
    await expect(dialog).toHaveCount(0);
    await expect(opener).toBeFocused();
  });
}

test("a narrow desktop window gives the Appearance switch a 44 px hit target", async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 760 });
  await page.addInitScript(() => Object.assign(window, { isTauri: true }));
  await page.goto("/");
  await phoneTab(page, "More").click();
  await page.getByRole("main", { name: "More" }).getByRole("button", { name: "Settings" }).click();
  const settings = dialogs(page).named("Settings");
  await settings.getByRole("button", { name: "Appearance & preferences", exact: true }).click();
  const avatars = settings.getByRole("switch", { name: "Show repository avatars" });
  await expect(avatars).toBeChecked();
  await avatars.scrollIntoViewIfNeeded();
  const track = (await avatars.boundingBox())!;
  // One pixel inside the top-left corner of the hit target, outside the visible track.
  await page.mouse.click(track.x + track.width / 2 - 21, track.y + track.height / 2 - 21);
  await expect(avatars).not.toBeChecked();
});

test.describe("on a phone", () => {
  test.use({ viewport: PHONE });

  test.beforeEach(async ({ page }) => {
    await page.goto("/");
    await expect(focusedScreen(page)).toContainText("$");
  });

  test("answers the host-key and password prompts at 390 px", async ({ page }) => {
    await phoneTab(page, "Hosts").click();
    await importConfig(page);
    await frame(page).connectHost("prompt");
    await expect(dialogs(page).fingerprint).toBeInViewport();
    for (const name of ["Cancel", "Trust once", "Trust and remember"]) {
      // oxlint-disable-next-line no-await-in-loop -- check each of the three actual actions
      await expect(page.getByRole("button", { name, exact: true })).toBeInViewport();
    }
    await noSideScroll(page);
    await dialogs(page).trustOnce.click();
    const password = dialogs(page).named("Password for alice@prompt.test");
    await password.getByLabel("Password", { exact: true }).fill("secret");
    await password.getByLabel("Password", { exact: true }).press("Enter");
    await expect(focusedScreen(page)).toContainText("Welcome to prompt.test");
    await page.keyboard.press("Control+Shift+D");
    await expect(frame(page).panes).toHaveCount(1);
  });

  test("opens Hosts across the phone width and returns to the terminal", async ({ page }) => {
    await expect(phoneTab(page, "Terminal")).toHaveAttribute("aria-current", "page");
    await phoneTab(page, "Hosts").click();
    await expect(phoneTab(page, "Hosts")).toHaveAttribute("aria-current", "page");
    await expect(sidebar(page)).toBeVisible();
    await expect(frame(page).sidebarSheet).toHaveCount(0);
    expect((await page.getByRole("main", { name: "Hosts" }).boundingBox())?.width).toBe(
      PHONE.width,
    );
    await noSideScroll(page);
    await phoneTab(page, "Terminal").click();
    await expect(focusedScreen(page)).toContainText("$");
  });

  test("keeps host-search keystrokes out of the terminal", async ({ page }) => {
    await phoneTab(page, "Hosts").click();
    const search = sidebar(page).getByRole("searchbox", { name: "Search hosts" });
    await search.click();
    await page.keyboard.type("zz");
    await expect(search).toHaveValue("zz");
    await page.keyboard.press("Escape");
    await expect(search).toHaveValue("");
    await expect(sidebar(page)).toBeVisible();
    await phoneTab(page, "Terminal").click();
    await expect(focusedScreen(page)).not.toContainText("zz");
    await frame(page).terminalInput.focus();
    await page.keyboard.type("echo back");
    await expect(focusedScreen(page)).toContainText("echo back");
  });

  test("returns to Hosts after closing its dialog and to Terminal on connect", async ({ page }) => {
    await phoneTab(page, "Hosts").click();
    await importConfig(page);
    await sidebar(page).getByRole("button", { name: "Add host", exact: true }).click();
    const editor = frame(page).addHostDialog;
    await expect(editor).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(editor).toHaveCount(0);
    await expect(phoneTab(page, "Hosts")).toHaveAttribute("aria-current", "page");
    await frame(page).connectHost("prompt");
    await expect(phoneTab(page, "Terminal")).toHaveAttribute("aria-current", "page");
    await expect(dialogs(page).trustOnce).toBeVisible();
  });

  test("shows dialogs as sheets along the bottom edge", async ({ page }) => {
    await phoneTab(page, "Hosts").click();
    await importConfig(page);
    const editor = await frame(page).editHost("prompt");
    // Measure the resting sheet, not its opening animation.
    await page.waitForFunction(() => document.getAnimations().length === 0);
    const box = await editor.boundingBox();
    expect(box?.width).toBe(PHONE.width);
    expect(Math.round((box?.y ?? 0) + (box?.height ?? 0))).toBe(PHONE.height);
    await expect(editor.getByRole("button", { name: "Save" })).toBeInViewport();
  });
});

test("switches from the desktop tree to phone navigation and back", async ({ page }) => {
  await page.goto("/");
  await expect(sidebar(page)).toBeVisible();
  await expect(frame(page).rail).toHaveCount(0);
  await page.setViewportSize(PHONE);
  await expect(sidebar(page)).toHaveCount(0);
  await expect(phoneTab(page, "Terminal")).toHaveAttribute("aria-current", "page");
  await page.setViewportSize({ width: 1200, height: 760 });
  await expect(sidebar(page)).toBeVisible();
  await expect(frame(page).rail).toHaveCount(0);
});

test("keeps the saved host-list choice through a narrow window", async ({ page }) => {
  await page.goto("/");
  await expect(sidebar(page)).toBeVisible();
  await page.setViewportSize(PHONE);
  await expect(sidebar(page)).toHaveCount(0);
  await phoneTab(page, "Hosts").click();
  await importConfig(page);
  await frame(page).connectHost("prompt");
  await expect(sidebar(page)).toHaveCount(0);
  // Quit while narrow, start again wide: the list is open, as last chosen there.
  await page.reload();
  await page.setViewportSize({ width: 1200, height: 760 });
  await expect(sidebar(page)).toBeVisible();
});

for (const [width, height, left, right] of [
  [1440, 900, 232, 248],
  [1120, 720, 184, 200],
] as const) {
  test(`keeps independent sidebars and steady chrome at ${width} px`, async ({ page }) => {
    await page.setViewportSize({ width, height });
    await page.addInitScript((seed) => {
      window.tauminusSeed = seed;
    }, TEN_HOSTS);
    await page.goto("/");
    const shell = frame(page);
    await shell.ready();
    const inspector = page.getByRole("separator", { name: "Resize Inspector" });
    if (width === 1120) {
      await shell.sidebarEdge.press("Home");
      await inspector.press("Home");
    }
    const geometry = async () => {
      await expect(shell.sidebarEdge).toHaveAttribute("aria-valuenow", String(left));
      await expect(inspector).toHaveAttribute("aria-valuenow", String(right));
      await expect(shell.header).toHaveCSS("height", "40px");
      await expect(shell.statusBar).toHaveCSS("height", "24px");
      expect(await shell.searchButton.boundingBox()).toEqual({
        x: (width - 280) / 2,
        y: 6,
        width: 280,
        height: 28,
      });
      expect(
        await shell.hostTree.evaluate((tree) => {
          const list = tree.parentElement!;
          return list.scrollWidth - list.clientWidth;
        }),
      ).toBe(0);
    };
    await geometry();
    const checkToggle = async (toggle: Locator, other: Locator) => {
      await expect(toggle).toHaveAttribute("aria-expanded", "true");
      const glyph = toggle.locator("svg");
      const open = await glyph.innerHTML();
      const color = await toggle.evaluate((el) => getComputedStyle(el).color);
      await expect(toggle).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
      await toggle.press("Enter");
      await expect(toggle).toHaveAttribute("aria-expanded", "false");
      await expect(other).toHaveAttribute("aria-expanded", "true");
      expect(await glyph.innerHTML()).not.toBe(open);
      await expect(toggle).toHaveCSS("color", color);
      await expect(toggle).toHaveCSS("background-color", "rgba(0, 0, 0, 0)");
      await toggle.press("Enter");
      await expect(toggle).toHaveAttribute("aria-expanded", "true");
      await geometry();
    };
    await checkToggle(shell.sidebarToggle, shell.inspectorToggle);
    await checkToggle(shell.inspectorToggle, shell.sidebarToggle);
    await page.reload();
    await shell.ready();
    await geometry();
  });
}

test.describe("minimum touch sidebar", () => {
  test.use({ hasTouch: true, viewport: { width: 1120, height: 720 } });
  test("keeps the host name, production tag and touch actions within the row", async ({ page }) => {
    await page.addInitScript((seed) => {
      window.tauminusSeed = seed;
    }, TEN_HOSTS);
    await page.goto("/");
    const shell = frame(page);
    await shell.ready();
    await shell.sidebarEdge.press("Home");
    const host = shell.host("prod-web");
    const title = (await host.getByText("prod-web", { exact: true }).boundingBox())!;
    const badge = (await host.locator(".tm-host-tag").boundingBox())!;
    expect(title.width).toBeGreaterThanOrEqual(badge.width);
    expect(title.y + title.height).toBeLessThanOrEqual(badge.y);
    expect(await host.evaluate((row) => row.scrollWidth - row.clientWidth)).toBe(0);
  });
});

test("keeps the sidebar's width through a restart, and Reset layout puts it back and keeps the tabs", async ({
  page,
}) => {
  await page.goto("/");
  await expect(focusedScreen(page)).toContainText("$");
  const edge = frame(page).sidebarEdge;
  await expect(edge).toHaveAttribute("aria-valuenow", "232");
  await edge.focus();
  await edge.press("ArrowRight");
  await edge.press("ArrowRight");
  await expect(edge).toHaveAttribute("aria-valuetext", "264 px");
  // A restart finds the sidebar as it was left on this device.
  await page.reload();
  await expect(focusedScreen(page)).toContainText("$");
  await expect(frame(page).sidebarEdge).toHaveAttribute("aria-valuenow", "264");
  const tabs = await frame(page).tabs.count();
  await palettePage(page).runFromHeader("Reset layout");
  await expect(page.getByRole("status").filter({ hasText: "Layout reset" })).toBeVisible();
  await expect(frame(page).sidebarEdge).toHaveAttribute("aria-valuenow", "232");
  await expect(frame(page).tabs).toHaveCount(tabs);
  await page.reload();
  await expect(frame(page).sidebarEdge).toHaveAttribute("aria-valuenow", "232");
});

test("keeps the sidebar footer inside it without a default Settings shortcut", async ({ page }) => {
  await page.goto("/");
  await expect(focusedScreen(page)).toContainText("$");
  const side = (await sidebar(page).boundingBox())!;
  const settings = sidebar(page).getByRole("button", { name: "Settings" });
  const names = ["Host tools", "Settings", "Add host"];
  const controls = names.map((name) => sidebar(page).getByRole("button", { name, exact: true }));
  for (const box of await Promise.all(controls.map((control) => control.boundingBox()))) {
    expect(box!.x).toBeGreaterThanOrEqual(side.x);
    expect(box!.x + box!.width).toBeLessThanOrEqual(side.x + side.width);
  }
  // Nothing lies over them: a click lands on each control itself.
  await Promise.all(controls.map((control) => control.click({ trial: true })));
  // The unbound Settings command has no shortcut hint on the row or in the tooltip.
  await expect(settings.locator(".tm-btn-text")).toHaveText("Settings");
  expect(
    await settings.locator(".tm-btn-text").evaluate((text) => text.scrollWidth <= text.clientWidth),
  ).toBe(true);
  await expect(settings.locator("kbd")).toBeHidden();
  await settings.hover();
  await expect(page.getByRole("tooltip")).toContainText("Settings");
  await expect(page.getByRole("tooltip").locator("kbd")).toHaveCount(0);
});

test("names hosts as written, whatever their typeface", async ({ page }) => {
  await page.goto("/");
  await importConfig(page);
  // The engine's own accessibility tree, which applies text-transform; the
  // role queries in other tests read the DOM and would not notice.
  const cdp = await page.context().newCDPSession(page);
  const { nodes } = (await cdp.send("Accessibility.getFullAXTree")) as {
    nodes: { role?: { value?: string }; name?: { value?: string } }[];
  };
  const rows = nodes.filter((node) => node.role?.value === "treeitem");
  const names = rows.map((node) => node.name?.value);
  expect(names).toEqual(expect.arrayContaining(["This computer", "prompt", "kbd", "changed"]));
  expect(names).not.toContain("THIS COMPUTER");
});

/** A pane's frame and terminal opacity. */
const look = (pane: Locator) =>
  pane.evaluate((element) => ({
    ring: getComputedStyle(element).boxShadow,
    opacity: getComputedStyle(element.querySelector(".terminal-host")!).opacity,
  }));

test("keeps active and inactive terminal text at full opacity in a split", async ({ page }) => {
  await page.goto("/");
  await expect(focusedScreen(page)).toContainText("$");
  expect(await look(frame(page).focusedPane)).toEqual({ ring: "none", opacity: "1" });
  await page.locator("body").press("Control+Shift+D");
  await expect(frame(page).panes).toHaveCount(2);
  const other = frame(page).panes.and(page.locator('[data-focused="false"]'));
  await expect.poll(() => look(other)).toEqual({ ring: "none", opacity: "1" });
  expect(await look(frame(page).focusedPane)).toEqual({ ring: "none", opacity: "1" });
});

test("avoids fades when motion is reduced", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.goto("/");
  await expect(focusedScreen(page)).toContainText("$");
  await page.locator("body").press("Control+Shift+D");
  await expect(frame(page).panes).toHaveCount(2);
  const fade = await frame(page)
    .focusedPane.locator(".terminal-host")
    .evaluate((element) => getComputedStyle(element).transitionDuration);
  expect(fade).toBe("0s");
  // The size badge appears and goes without a fade too.
  const badge = await frame(page)
    .focusedPane.locator(".pane-size")
    .evaluate((element) => getComputedStyle(element).transitionDuration);
  expect(badge).toBe("0s");
});

test.describe("on a touch screen", () => {
  test.use({ viewport: { width: 820, height: 1180 }, hasTouch: true, isMobile: true });

  test("taps the bottom edge of Maximize above Add host at Small UI size", async ({ page }) => {
    await page.goto("/");
    await expect(focusedScreen(page)).toContainText("$");
    await page.evaluate(() => document.documentElement.style.setProperty("--tm-fs-md", "12px"));
    await frame(page).addHostButton.tap();
    const dialog = frame(page).addHostDialog;
    await expect(dialog).toBeVisible();
    const controls = page.getByRole("group", { name: "Window", exact: true });
    const button = (await controls.getByRole("button", { name: "Maximize" }).boundingBox())!;
    expect(button.height).toBeGreaterThanOrEqual(40);
    await page.touchscreen.tap(
      button.x + button.width / 2,
      Math.floor(button.y + button.height - 1),
    );
    await expect(controls.getByRole("button", { name: "Restore down" })).toBeVisible();
    await expect(dialog).toBeVisible();
  });

  test("gives buttons and fields 40 px targets", async ({ page }) => {
    await page.goto("/");
    await expect(focusedScreen(page)).toContainText("$");
    await importConfig(page);
    // An import from the palette leaves its report in the sidebar, with Dismiss.
    await page.keyboard.press("Control+Shift+P");
    await palettePage(page).input.fill("Import hosts from MobaXterm");
    await palettePage(page).input.press("Enter");
    const dialog = frame(page).addHostDialog;
    await dialog.getByRole("button", { name: /MobaXterm/ }).click();
    await dialog.getByRole("button", { name: "Import selected hosts" }).click();
    await expect(sidebar(page).getByRole("status")).toHaveText(/^Imported 2 hosts from MobaXterm/u);
    await dialog.getByRole("button", { name: "Done" }).click();
    const names = [
      "Collapse sidebar",
      "Minimize",
      "Maximize",
      "Close to tray",
      "New tab",
      "Search commands",
      "Collapse all hosts and projects",
      "More host actions",
      "Show tabs in Home",
      "Add project on prompt",
      "More actions for prompt",
      "Add host",
      "Dismiss",
    ];
    const boxes = await Promise.all(
      names.map((name) => page.getByRole("button", { name, exact: true }).boundingBox()),
    );
    for (const [index, box] of boxes.entries()) {
      expect(box?.height, names[index]).toBeGreaterThanOrEqual(40);
      expect(box?.width, names[index]).toBeGreaterThanOrEqual(40);
    }
  });
});

test("switches the theme in Settings, terminal included", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("tauminus.theme", "system"));
  await page.emulateMedia({ colorScheme: "dark" });
  await page.goto("/");
  await expect(focusedScreen(page)).toContainText("$");
  const terminalBackground = () =>
    page.evaluate(() => {
      // xterm.js 6 paints its theme background here.
      const viewport = document.querySelector(
        'section[data-focused="true"] .xterm-scrollable-element',
      );
      return viewport ? getComputedStyle(viewport).backgroundColor : "";
    });
  await expect.poll(terminalBackground).toBe("rgb(18, 18, 18)");

  const choose = async (theme: "Light" | "Dark") => {
    await settingsPage(page).open();
    await page.getByRole("button", { name: "Theme" }).click();
    await page.getByRole("option", { name: theme }).click();
    await page.keyboard.press("Escape");
    await expect(dialogs(page).named()).toHaveCount(0);
  };
  await choose("Light");
  await expect(page.locator("html")).toHaveClass(/\blight\b/u);
  await expect.poll(terminalBackground).toBe("rgb(255, 255, 255)");

  await choose("Dark");
  await expect(page.locator("html")).toHaveClass(/\bdark\b/u);
  await expect.poll(terminalBackground).toBe("rgb(18, 18, 18)");
});

test("shows code as typed, without ligatures", async ({ page }) => {
  await page.goto("/");
  await frame(page).importSshConfig();
  await frame(page).connectHost("prompt");
  const fingerprint = dialogs(page).fingerprint;
  await expect(fingerprint).toBeVisible();
  const ligatures = (locator: typeof fingerprint) =>
    locator.evaluate((element) => getComputedStyle(element).fontVariantLigatures);
  expect(await ligatures(fingerprint)).toBe("none");
  expect(await ligatures(frame(page).xterm.first())).toBe("none");
});

test("follows the system theme when the OS switches", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("tauminus.theme", "system"));
  await page.emulateMedia({ colorScheme: "dark" });
  await page.goto("/");
  await expect(focusedScreen(page)).toContainText("$");
  const terminalBackground = () =>
    page.evaluate(() => {
      const viewport = document.querySelector(
        'section[data-focused="true"] .xterm-scrollable-element',
      );
      return viewport ? getComputedStyle(viewport).backgroundColor : "";
    });
  await expect.poll(terminalBackground).toBe("rgb(18, 18, 18)");
  await page.emulateMedia({ colorScheme: "light" });
  await expect.poll(terminalBackground).toBe("rgb(255, 255, 255)");
});

for (const [command, name] of [
  ["Snippets", "Host tools"],
  ["Highlight sets and triggers", "Settings"],
] as const) {
  test(`a dialog opened from the palette keeps focus: ${command}`, async ({ page }) => {
    await page.goto("/");
    await expect(frame(page).terminalInput).toBeFocused();
    await page.keyboard.press("Control+Shift+P");
    await palettePage(page).input.fill(command);
    await page.keyboard.press("Enter");
    const dialog = dialogs(page).named(name);
    await expect(dialog).toBeVisible();
    // The palette hands focus back to the terminal as it closes; the dialog must win.
    await page.waitForTimeout(100);
    expect(await dialog.evaluate((el) => el.contains(document.activeElement))).toBe(true);
    await page.keyboard.press("Escape");
    await expect(dialog).toHaveCount(0);
  });
}

// The frame's breakpoints (app/frame.ts): wide from sidebar + Inspector + 520
// = 1000 px. The phone frame takes over below 760 px.
const MODES = [
  { width: 1440, mode: "wide" },
  { width: 1000, mode: "wide" },
  { width: 999, mode: "medium" },
  { width: 760, mode: "medium" },
] as const;

test("keeps both panes and the desktop split ratio after using the phone pane picker", async ({
  page,
}) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.goto("/");
  await expect(focusedScreen(page)).toContainText("$");
  await palettePage(page).run("Split pane down");
  const edge = page.getByRole("separator", { name: "Resize panes top and bottom" });
  await expect(edge).toHaveAttribute("aria-valuenow", "50");
  const terminals = await page
    .locator("section[data-pane-id]")
    .evaluateAll((nodes) => nodes.map((n) => n.getAttribute("data-pane-id")));
  await edge.focus();
  await page.keyboard.press("ArrowUp");
  await page.keyboard.press("ArrowUp");
  await expect(edge).toHaveAttribute("aria-valuenow", "40");
  // The phone frame shows the focused pane alone; the other stays mounted, hidden.
  await page.setViewportSize({ width: 700, height: 900 });
  await expect(edge).toBeHidden();
  expect(
    await page
      .locator("section[data-pane-id]")
      .evaluateAll((nodes) => nodes.map((n) => n.getAttribute("data-pane-id"))),
  ).toEqual(terminals);
  // The phone pane picker focuses a pane; the split stays mounted, hidden.
  await page.getByRole("banner").getByRole("button", { name: "Show 1 tab" }).click();
  const sheet = page.getByRole("dialog", { name: "Tabs in Home" });
  await sheet.getByRole("button", { name: /^Pane 1,/u }).click();
  await expect(sheet).toHaveCount(0);
  await expect(frame(page).panes.first()).toHaveAttribute("data-focused", "true");
  await expect(frame(page).panes.nth(1)).toBeHidden();
  await expect(edge).toBeHidden();
  await page.setViewportSize({ width: 1440, height: 900 });
  await expect(edge).toHaveAttribute("aria-valuenow", "40");
  expect(
    await page
      .locator("section[data-pane-id]")
      .evaluateAll((nodes) => nodes.map((n) => n.getAttribute("data-pane-id"))),
  ).toEqual(terminals);
  await edge.focus();
  await edge.press("ArrowUp");
  await expect(edge).toHaveAttribute("aria-valuenow", "35");
});

test.describe("frame modes", () => {
  for (const { width, mode } of MODES) {
    test(`is ${mode} at ${width} px`, async ({ page }) => {
      await page.setViewportSize({ width, height: 760 });
      await page.goto("/");
      await frame(page).ready();
      await expect(frame(page).root).toHaveAttribute("data-frame-mode", mode);
      await expect(sidebar(page)).toBeVisible();
      await expect(frame(page).rail).toHaveCount(0);
      await expect(frame(page).sidebarSheet).toHaveCount(0);
      await expect(frame(page).statusBar).toContainText("Local shell");
      await noSideScroll(page);
    });
  }

  test("undocks Files during a split resize without a resize observer loop", async ({ page }) => {
    await page.goto("/");
    const app = frame(page);
    await app.ready();
    await page.locator("body").press("Control+Shift+D");
    await expect(app.panes).toHaveCount(2);
    const files = page.locator(".inspector-tree");
    await expect(files).toBeVisible();
    const errors = await page.evaluateHandle(() => {
      const messages: string[] = [];
      window.addEventListener("error", (event) => {
        if (event.message.includes("ResizeObserver")) messages.push(event.message);
      });
      return messages;
    });
    await page.setViewportSize({ width: 900, height: 760 });
    await expect(app.root).toHaveAttribute("data-frame-mode", "medium");
    await expect(files).toBeHidden();
    await page.setViewportSize({ width: 1200, height: 760 });
    await expect(files).toBeVisible();
    await expect(app.panes).toHaveCount(2);
    expect(await errors.jsonValue()).toEqual([]);
    await errors.dispose();
  });

  test("insets Inspector tabs and closes the responsive sheet from the same toggle", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 828, height: 760 });
    await page.goto("/");
    const app = frame(page);
    await app.ready();
    await app.inspectorToggle.click();
    const sheet = app.inspectorSheet;
    await expect(sheet).toBeVisible();
    await page.mouse.move(320, 320);
    const selected = await app.inspectorToggle.evaluate((el) => {
      // Compare computed colors even when the build rewrites OKLCH lightness as a percentage.
      const sample = document.createElement("span");
      sample.style.color = "var(--tm-select-text)";
      sample.style.backgroundColor = "var(--tm-select)";
      el.append(sample);
      const { color, backgroundColor } = getComputedStyle(sample);
      sample.remove();
      return { color, background: backgroundColor };
    });
    await expect(app.inspectorToggle).toHaveCSS("color", selected.color);
    await expect(app.inspectorToggle).toHaveCSS("background-color", selected.background);
    await expect(sheet).toHaveCSS("border-left-width", "0px");
    await expect(sheet.getByRole("button", { name: "Close", exact: true })).toHaveCount(0);
    const inspector = sheet.getByRole("region", { name: "Project Inspector" });
    await expect(inspector).toBeVisible();
    const top = await sheet.evaluate((el) => el.getBoundingClientRect().top);
    await expect
      .poll(() => inspector.evaluate((el) => el.getBoundingClientRect().top))
      .toBe(top + 8);
    await expect(sheet).toHaveCSS("border-top-left-radius", "10px");
    await expect(sheet).toHaveCSS("border-bottom-left-radius", "10px");
    await expect(sheet).toHaveCSS("border-top-right-radius", "0px");
    const width = () => sheet.evaluate((el) => Math.round(el.getBoundingClientRect().width));
    await expect.poll(width).toBe(298);
    await page.setViewportSize({ width: 960, height: 760 });
    await expect.poll(width).toBe(340);
    await page.setViewportSize({ width: 828, height: 760 });
    await expect.poll(width).toBe(298);
    await app.inspectorToggle.click();
    await expect(sheet).toHaveCount(0);
    await expect(app.inspectorToggle).toBeFocused();
    await app.inspectorToggle.click();
    await expect(sheet).toBeVisible();
    await page.keyboard.press("Escape");
    await expect(app.inspectorToggle).toBeFocused();
    await app.inspectorToggle.click();
    await expect(sheet).toBeVisible();
    await page.mouse.click(320, 320);
    await expect(sheet).toHaveCount(0);
    await expect(app.inspectorToggle).toBeFocused();
  });

  test("opens the Inspector dock or sheet in every window mode", async ({ page }) => {
    await page.goto("/");
    await frame(page).ready();
    for (const { width, mode } of [MODES[0], MODES[2]]) {
      // oxlint-disable-next-line no-await-in-loop -- each viewport owns its dock/sheet
      await page.setViewportSize({ width, height: 760 });
      // oxlint-disable-next-line no-await-in-loop -- wait for this viewport's real frame
      await expect(frame(page).root).toHaveAttribute("data-frame-mode", mode);
      // oxlint-disable-next-line no-await-in-loop -- controls remain available in every mode
      await expect(frame(page).inspectorToggle).toBeEnabled();
      if (mode === "wide") {
        // oxlint-disable-next-line no-await-in-loop -- close the default dock then reopen it
        await frame(page).inspectorToggle.click();
        // oxlint-disable-next-line no-await-in-loop -- verify actual dock content is hidden
        await expect(page.getByRole("region", { name: "Project Inspector" })).not.toBeVisible();
        // oxlint-disable-next-line no-await-in-loop -- reopen the wide dock
        await frame(page).inspectorToggle.click();
      } else {
        // oxlint-disable-next-line no-await-in-loop -- sheets open explicitly after each size change
        await frame(page).inspectorToggle.click();
        // oxlint-disable-next-line no-await-in-loop -- verify actual sheet
        await expect(frame(page).inspectorSheet).toBeVisible();
      }
      // oxlint-disable-next-line no-await-in-loop -- both slot types contain the real Inspector
      await expect(page.getByRole("region", { name: "Project Inspector" })).toBeVisible();
      if (mode !== "wide") {
        // oxlint-disable-next-line no-await-in-loop -- Escape closes only this sheet
        await page.keyboard.press("Escape");
        // oxlint-disable-next-line no-await-in-loop -- no carried modal between viewport cases
        await expect(frame(page).inspectorSheet).toHaveCount(0);
      }
    }
  });

  test("switches the docked sidebar between the tree and the rail in a medium window", async ({
    page,
  }) => {
    await page.setViewportSize({ width: 900, height: 760 });
    await page.goto("/");
    await frame(page).ready();
    await expect(sidebar(page)).toBeVisible();
    await hostsButton(page).click();
    await expect(sidebar(page)).toHaveCount(0);
    await expect(frame(page).rail).toBeVisible();
    await expect(frame(page).sidebarSheet).toHaveCount(0);
    await hostsButton(page).click();
    await expect(sidebar(page)).toBeVisible();
    await expect(frame(page).sidebarSheet).toHaveCount(0);
  });

  test("keeps a host draft while the window changes mode", async ({ page }) => {
    await page.setViewportSize({ width: 1300, height: 760 });
    await page.goto("/");
    await frame(page).ready();
    await sidebar(page).getByRole("button", { name: "Add host", exact: true }).click();
    const editor = frame(page).addHostDialog;
    const name = editor.getByRole("textbox", { name: "Name", exact: true });
    const address = editor.getByRole("textbox", { name: "Host name or IP", exact: true });
    await name.fill("draft-host");
    await address.fill("draft.test");
    await editor.getByRole("textbox", { name: "User name", exact: true }).fill("me");
    for (const width of [900, 500, 900, 1300]) {
      // oxlint-disable-next-line no-await-in-loop -- one window size at a time
      await page.setViewportSize({ width, height: 760 });
      // oxlint-disable-next-line no-await-in-loop -- one window size at a time
      await expect(editor).toBeVisible();
      // oxlint-disable-next-line no-await-in-loop -- one window size at a time
      await expect(name).toHaveValue("draft-host");
      // oxlint-disable-next-line no-await-in-loop -- one window size at a time
      await expect(address).toHaveValue("draft.test");
    }
    await editor.getByRole("button", { name: "Save host" }).click();
    await expect(editor).toHaveCount(0);
    await expect(frame(page).host("draft-host")).toBeVisible();
  });
});
