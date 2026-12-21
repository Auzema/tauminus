// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { dialogs, frame, settings } from "./pages/index.ts";

test("opens from the sidebar, the app menu and the palette, one dialog each time", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  const dialog = settings(page).dialog;

  await page.keyboard.press("Control+,");
  await expect(dialog).toHaveCount(0);
  await settings(page).footerButton.click();
  await expect(dialog).toBeVisible();
  await page.keyboard.press("Control+,");
  await expect(dialogs(page).named()).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  await settings(page).openFromAppMenu();
  await expect(dialog).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  await settings(page).openFromPalette();
  await expect(dialog).toBeVisible();
  await expect(dialogs(page).named()).toHaveCount(1);
});

test("a theme chosen in Settings applies, survives a reload and reaches the store", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).open();
  await settings(page).choose("Theme", "Dark");
  await expect(page.locator("html")).toHaveClass(/dark/);
  await settings(page).choose("Density", "Compact");
  await expect(page.locator("html")).toHaveAttribute("data-density", "compact");
  await page.reload();
  await expect(frame(page).tabs.first()).toBeVisible();
  await expect(page.locator("html")).toHaveClass(/dark/);
  await expect(page.locator("html")).toHaveAttribute("data-density", "compact");
  // The page keeps no `tauminus.theme` key; the store holds the value.
  expect(await page.evaluate(() => window.localStorage.getItem("tauminus.theme"))).toBeNull();
  await settings(page).open();
  await settings(page).choose("Theme", "System");
  await expect(page.locator("html")).not.toHaveClass(/dark/);
});

test("the interface font chosen in Settings reaches the page and its buttons", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).open();
  await settings(page).choose("Interface font", /Segoe UI/);
  const families = await page.evaluate(() => [
    getComputedStyle(document.body).fontFamily,
    getComputedStyle(document.querySelectorAll("button")[0] ?? document.body).fontFamily,
  ]);
  for (const family of families) expect(family).toContain("Segoe UI");
});

test("the sidebar footer opens Settings", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).footerButton.click();
  await expect(settings(page).dialog).toBeVisible();
  await expect(dialogs(page).named()).toHaveCount(1);
  await expect(settings(page).search).toBeFocused();
});

test("host labels update on the collapsed rail and keep their setting after reload (#863)", async ({
  page,
}) => {
  const ui = frame(page);
  const prefs = settings(page);
  const host = ui.railHost("This computer");
  const label = host.getByText("Local", { exact: true });
  const toggle = prefs.dialog.getByRole("switch", { name: "Host names under rail icons" });
  const changeLabels = async (enabled: boolean) => {
    await prefs.open();
    await prefs.group("Workspace & navigation");
    await expect(toggle).toBeChecked({ checked: !enabled });
    await toggle.press("Space");
    await expect(toggle).toBeChecked({ checked: enabled });
    await page.keyboard.press("Escape");
    await expect(prefs.dialog).toBeHidden();
  };

  await page.goto("/");
  await expect(ui.hostTree).toBeVisible();
  await ui.sidebarToggle.click();
  await expect(label).toBeVisible();
  await changeLabels(false);
  await expect(label).toBeHidden();
  await expect(host).toHaveAccessibleName(/^This computer, .+/u);
  await host.press("Enter");
  await expect(ui.flyout("This computer")).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(host).toBeFocused();

  await page.reload();
  await expect(host).toBeVisible();
  await expect(label).toBeHidden();
  await changeLabels(true);
  await expect(label).toBeVisible();
  await page.reload();
  await expect(label).toBeVisible();
});

test("the Agents sidebar region follows its setting in both directions after reload (#853)", async ({
  page,
}) => {
  const sidebar = frame(page);
  const prefs = settings(page);
  const region = page.getByRole("region", { name: "Agents", exact: true });
  const empty = region.getByText("No agent sessions", { exact: true });
  const divider = page.getByRole("separator", { name: "Resize Agents" });
  const toggle = prefs.dialog.getByRole("switch", { name: "Agents region in sidebar" });
  const openPreference = async () => {
    await prefs.footerButton.click();
    await prefs.group("Workspace & navigation");
  };

  await page.goto("/");
  await expect(empty).toBeVisible();
  await openPreference();
  await expect(toggle).toBeChecked();
  await toggle.click();
  await expect(toggle).not.toBeChecked();
  await page.keyboard.press("Escape");
  await expect(sidebar.hostTree).toBeVisible();
  await expect(region).toBeHidden();
  await expect(divider).toBeHidden();

  await page.reload();
  await expect(sidebar.hostTree).toBeVisible();
  await expect(region).toBeHidden();
  await openPreference();
  await expect(toggle).not.toBeChecked();
  await toggle.click();
  await expect(toggle).toBeChecked();
  await page.keyboard.press("Escape");
  await expect(empty).toBeVisible();
  await expect(divider).toBeVisible();

  await page.reload();
  await expect(empty).toBeVisible();
  await openPreference();
  await expect(toggle).toBeChecked();
});

test("a shortcut recorded in Settings runs the action, shows in the palette and survives a reload", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  const before = await frame(page).tabs.count();
  await settings(page).open();
  await settings(page).group("Keyboard shortcuts");
  await settings(page).record("New local terminal", "Control+Alt+N");
  await expect(settings(page).shortcutKey("New local terminal")).toHaveText("Ctrl+Alt+N");

  // A key the terminal keeps is refused, and Escape cancels without closing Settings.
  await settings(page).record("Close tab", "Control+R");
  await expect(
    settings(page).dialog.getByText("Ctrl+R stays with the terminal (Reverse search)."),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(settings(page).dialog).toBeVisible();
  await expect(settings(page).shortcutKey("Close tab")).toHaveText("Ctrl+Shift+W");

  await page.keyboard.press("Escape");
  await expect(settings(page).dialog).toHaveCount(0);
  await page.keyboard.press("Control+Shift+T");
  await expect(frame(page).tabs).toHaveCount(before);
  await page.keyboard.press("Control+Alt+N");
  await expect(frame(page).tabs).toHaveCount(before + 1);

  await page.reload();
  await expect(frame(page).tabs.first()).toBeVisible();
  await page.keyboard.press("Control+Shift+P");
  const row = page.getByRole("option", { name: /New local terminal/ });
  await expect(row.locator("kbd")).toHaveText("Ctrl+Alt+N");
});

for (const hasTouch of [false, true]) {
  for (const pointer of [
    { label: "plain content", x: 150, y: 0.6 },
    { label: "another tooltip", x: 60, y: 0.7 },
  ]) {
    test.describe(
      hasTouch ? "Environment help on touch screens" : "Environment help on desktop",
      () => {
        test.use({ hasTouch });

        test(`keeps keyboard help anchored when Tab scrolls beneath a pointer over ${pointer.label}`, async ({
          page,
        }) => {
          await page.goto("/");
          await expect(frame(page).tabs.first()).toBeVisible();
          await settings(page).open();
          await settings(page).group("Terminal");
          await page.setViewportSize({ width: 1200, height: 460 });
          const dialog = settings(page).dialog;
          await dialog.getByRole("button", { name: "Check environment" }).click();
          const help = dialog.getByRole("button", { name: "About this environment" });
          const pane = dialog.locator(".tm-set-main");
          const settleScroll = () =>
            page.evaluate(
              () =>
                new Promise<void>((done) =>
                  requestAnimationFrame(() => requestAnimationFrame(() => done())),
                ),
            );
          await help.focus();
          await page.keyboard.press("Shift+Tab");
          const paneBox = (await pane.boundingBox())!;
          await page.mouse.move(paneBox.x + pointer.x, paneBox.y + paneBox.height * pointer.y);
          const before = await help.evaluate((button) => {
            const scroller = button.closest<HTMLElement>(".tm-set-main")!;
            scroller.scrollTop +=
              button.getBoundingClientRect().top - scroller.getBoundingClientRect().bottom - 4;
            return scroller.scrollTop;
          });
          await settleScroll();
          const helpBox = await help.boundingBox();
          expect(helpBox!.y).toBeGreaterThan(paneBox.y + paneBox.height);
          await page.keyboard.press("Tab");
          await settleScroll();
          await expect(help).toBeFocused();
          expect(await pane.evaluate((el) => el.scrollTop)).toBeGreaterThan(before);
          const tip = page.getByRole("tooltip");
          // Give both hover timers a chance to replace or dismiss the focused help.
          await page.waitForTimeout(550);
          await expect(tip).toHaveText("What the last check found on This computer.");
          const anchor = (await help.boundingBox())!;
          const box = (await tip.boundingBox())!;
          expect(
            Math.min(
              Math.abs(box.y - anchor.y - anchor.height),
              Math.abs(anchor.y - box.y - box.height),
            ),
          ).toBeCloseTo(6, 0);
          await page.keyboard.press("Escape");
          await settleScroll();
          await expect(tip).toHaveCount(0);
          await expect(help).toBeFocused();
          await expect(dialog).toBeVisible();
        });
      },
    );
  }
}

test.describe("Environment help", () => {
  test.use({ hasTouch: true });
  test("reveals environment help with touch, mouse and keyboard", async ({ page }) => {
    await page.goto("/");
    await expect(frame(page).tabs.first()).toBeVisible();
    await settings(page).open();
    await settings(page).group("Terminal");
    const dialog = settings(page).dialog;
    const check = dialog.getByRole("button", { name: "Check environment" });
    await check.click();
    const help = dialog.getByRole("button", { name: "About this environment", exact: true });
    const tip = page.getByRole("tooltip");
    // The panel follows the settings rows: scroll to it first, as a person
    // would, since a scroll hides an open tooltip.
    await help.scrollIntoViewIfNeeded();
    await page.evaluate(
      () => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))),
    );
    await help.hover();
    await expect(tip).toHaveText("What the last check found on This computer.");
    await page.keyboard.press("Escape");
    await help.tap();
    await expect(tip).toHaveText("What the last check found on This computer.");
    // Dismiss nearby. Jumping back to the group heading scrolls the anchor
    // away and a later scroll event can dismiss the next mouse tooltip.
    await dialog.getByText(/^Checked /).click();
    await expect(tip).toHaveCount(0);
    await help.click();
    await expect(tip).toHaveText("What the last check found on This computer.");
    await page.keyboard.press("Escape");
    await expect(tip).toHaveCount(0);
    await expect(help).toBeFocused();
    await page.keyboard.press("Shift+Tab");
    await page.keyboard.press("Tab");
    await expect(help).toBeFocused();
    expect(
      await help.evaluate(
        (el) => el.matches(":focus-visible") && getComputedStyle(el).outlineStyle !== "none",
      ),
    ).toBe(true);
    const openAndDismiss = async (key: "Enter" | "Space") => {
      await page.keyboard.press(key);
      await expect(tip).toHaveText("What the last check found on This computer.");
      await page.keyboard.press("Escape");
      await expect(tip).toHaveCount(0);
      await page.evaluate(
        () =>
          new Promise<void>((done) =>
            requestAnimationFrame(() => requestAnimationFrame(() => done())),
          ),
      );
      await expect(help).toBeFocused();
      await expect(dialog).toBeVisible();
    };
    await openAndDismiss("Enter");
    await openAndDismiss("Space");
    await expect(dialog.getByText("Login shell", { exact: true })).toBeVisible();
  });
});

test("the Terminal group checks This computer and chooses its default shell", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).open();
  await settings(page).group("Terminal");
  const dialog = settings(page).dialog;
  await expect(dialog.getByText("Check which shells are available.")).toBeVisible();
  await dialog.getByText("Appearance and behavior", { exact: true }).click();
  const row = dialog.locator('[data-setting="terminal.scrollback"]');
  await expect(row.locator("label")).toHaveAttribute("data-tip", "Syncs");
  await expect(row.locator(".tm-set-meta")).toHaveText("Applies after Apply");
  await expect(row.locator(".tm-set-meta")).not.toHaveCSS("margin-left", "0px");
  await dialog.getByRole("button", { name: "Check environment" }).click();
  await expect(dialog.getByText("Shells", { exact: true })).toBeVisible();
  await dialog.getByRole("button", { name: /Default shell/ }).click();
  await page.getByRole("option", { name: /fish/ }).click();
  await expect(dialog.getByText("Chosen")).toBeVisible();
});

test("a font size chosen in Terminal settings resizes the open terminal and survives a reload", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  const rows = page.locator(".xterm-rows").first();
  await expect(rows).toBeVisible();
  const size = () => rows.evaluate((el) => getComputedStyle(el).fontSize);
  expect(await size()).toBe("13px");
  await settings(page).open();
  await settings(page).group("Terminal");
  const field = settings(page).dialog.getByRole("spinbutton", { name: "Size" });
  // A size outside 10 to 20 is refused and changes nothing.
  await field.fill("21");
  await expect(
    settings(page).dialog.getByText("Enter a whole number from 10 to 20."),
  ).toBeVisible();
  expect(await size()).toBe("13px");
  await field.fill("17");
  await field.press("Enter");
  await expect.poll(size).toBe("17px");
  await page.reload();
  await expect(rows).toBeVisible();
  await expect.poll(size).toBe("17px");
});

test("the Connections group keeps a connect timeout across a reload and reads 'Applies after reconnecting'", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).open();
  await settings(page).group("Connections & hosts");
  const dialog = settings(page).dialog;
  await expect(dialog.getByText("Applies after reconnecting").first()).toBeVisible();
  await dialog.getByRole("textbox", { name: "Connect timeout" }).fill("60");
  await dialog.getByRole("button", { name: "Apply" }).click();
  await expect(dialog.getByText("Applied 1 setting.")).toBeVisible();
  await page.reload();
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).open();
  await settings(page).group("Connections & hosts");
  await expect(dialog.getByRole("textbox", { name: "Connect timeout" })).toHaveValue("60");
});

for (const { scenario, width, name } of [
  { scenario: "desktop", width: 1200, name: "M3 loopback dev-box" },
  { scenario: "desktop with a long host name", width: 1200, name: "w".repeat(128) },
  { scenario: "narrow with a long host name", width: 320, name: "w".repeat(128) },
]) {
  test(`host connection actions fit and work by keyboard on ${scenario}`, async ({ page }) => {
    await page.setViewportSize({ width, height: 760 });
    await page.addInitScript((label) => {
      window.tauminusSeed = {
        groups: [],
        hosts: [{ id: "dev", label, address: "reconnect.test" }],
        projects: [],
      };
    }, name);
    await page.goto("/");
    const prefs = settings(page);
    if (width === 320) {
      await page
        .getByRole("navigation", { name: "Workspace views" })
        .getByRole("button", { name: "More" })
        .click();
      await page
        .getByRole("main", { name: "More" })
        .getByRole("button", { name: "Settings" })
        .click();
    } else {
      await expect(frame(page).tabs.first()).toBeVisible();
      await prefs.open();
    }
    await prefs.group("Connections & hosts");
    await prefs.choose("Settings scope", `Host: ${name}`);

    const pane = prefs.dialog.locator(".tm-set-main");
    const run = pane.getByRole("button", { name: "Run preflight again" });
    const tools = pane.getByRole("button", { name: "Open in Host tools" });
    const overflow = () => pane.evaluate((el) => el.scrollWidth - el.clientWidth);
    await expect(run).toBeVisible();
    expect(await overflow()).toBe(0);
    await expect(prefs.dialog.getByRole("button", { name: "Settings scope" })).toBeInViewport({
      ratio: 1,
    });
    const pin = pane.getByRole("button", { name: "Pin value" }).first();
    await pin.focus();
    await expect(pin).toBeInViewport({
      ratio: 1,
    });
    await prefs.tagText.focus();
    await page.keyboard.press("Tab");
    await expect(run).toBeFocused();
    await expect(run).toBeInViewport({ ratio: 1 });
    if (width === 320) {
      expect((await run.boundingBox())!.height).toBeGreaterThanOrEqual(44);
    }
    await page.keyboard.press("Enter");
    await expect(pane.getByRole("status").filter({ hasText: name })).toBeVisible();
    expect(await overflow()).toBe(0);
    await page.keyboard.press("Tab");
    await expect(tools).toBeFocused();
    await expect(tools).toBeInViewport({ ratio: 1 });
    await page.keyboard.press("Enter");
    await expect(page.getByRole("dialog", { name: "Host tools" })).toBeVisible();
  });
}

test("About shows and copies the same local diagnostics without network requests", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).open();
  await expect(settings(page).dialog).toBeVisible();
  const requests: string[] = [];
  page.on("request", (request) => requests.push(request.url()));
  await settings(page).group("About & diagnostics");
  const dialog = settings(page).dialog;
  await dialog.getByRole("button", { name: "View diagnostics" }).click();
  const report = await dialog.getByLabel("Diagnostics", { exact: true }).innerText();
  expect(report).toContain("User names, addresses, paths and secrets removed.");
  await dialog.getByRole("button", { name: "Copy diagnostics" }).click();
  await expect(page.getByText("Diagnostics copied.")).toBeVisible();
  // Windows uses CRLF on the system clipboard. Compare the displayed lines verbatim.
  const clipboard = await page.evaluate(() => navigator.clipboard.readText());
  expect(clipboard.replaceAll("\r\n", "\n")).toBe(report);
  expect(requests).toEqual([]);
});

test.describe("Narrow Settings", () => {
  test.use({ hasTouch: true, viewport: { width: 390, height: 844 } });

  test.beforeEach(async ({ page }) => {
    await page.goto("/");
    await page
      .getByRole("navigation", { name: "Workspace views" })
      .getByRole("button", { name: "More" })
      .tap();
    await page.getByRole("main", { name: "More" }).getByRole("button", { name: "Settings" }).tap();
  });

  test("wraps file descriptions and keeps switches in view across groups", async ({ page }) => {
    const { dialog } = settings(page);
    await dialog.getByRole("button", { name: "Files & transfers" }).tap();
    const description = dialog.getByText(/^Single click opens a preview tab/);
    await expect(description).toBeVisible();
    const pane = dialog.locator(".tm-set-main");
    // Try to scroll to the end of the description before changing groups.
    const offset = await pane.evaluate((el) => {
      el.scrollLeft = el.scrollWidth;
      return el.scrollLeft;
    });
    const fits = await description.evaluate((el) => el.scrollWidth <= el.clientWidth);
    await dialog.getByRole("button", { name: "Back", exact: true }).tap();
    await dialog.getByRole("button", { name: "Workspace & navigation" }).tap();
    const rail = dialog.getByRole("switch", { name: "Host names under rail icons" });
    const agents = dialog.getByRole("switch", { name: "Agents region in sidebar" });
    await expect(rail).toBeInViewport({ ratio: 1 });
    await expect(agents).toBeInViewport({ ratio: 1 });
    expect(offset).toBe(0);
    expect(fits).toBe(true);
    await rail.tap();
    await expect(rail).not.toBeChecked();
    await page.keyboard.press("Tab");
    await expect(agents).toBeFocused();
    await page.keyboard.press("Space");
    await expect(agents).not.toBeChecked();
  });

  test("Secret sources help works by touch and keyboard beside Keys & vaults", async ({ page }) => {
    const { dialog } = settings(page);
    await dialog.getByRole("button", { name: "Security, vault & sync" }).tap();
    const explanation = /^Identities can store secrets/;
    const help = dialog.getByRole("button", { name: explanation });
    const tip = page.getByRole("tooltip");
    // Tap the visible icon itself, even if a neighbouring button intercepts it.
    const icon = (await help.locator("svg").boundingBox())!;
    await page.touchscreen.tap(icon.x + icon.width / 2, icon.y + icon.height / 2);
    await expect(tip).toHaveText(explanation);
    await page.keyboard.press("Escape");
    await expect(tip).toHaveCount(0);
    await expect(dialog).toBeVisible();
    await dialog.getByRole("button", { name: "Create vault" }).focus();
    await page.keyboard.press("Tab");
    await expect(help).toBeFocused();
    await expect(tip).toHaveText(explanation);
    await page.keyboard.press("Escape");
    await page.keyboard.press("Tab");
    await expect(dialog.getByRole("button", { name: "Keys & vaults" })).toBeFocused();
    await page.keyboard.press("Enter");
    await expect(dialogs(page).vault).toBeVisible();
  });

  test("Create vault leaves the vault status readable at 320px", async ({ page }) => {
    await page.setViewportSize({ width: 320, height: 568 });
    const { dialog } = settings(page);
    await dialog.getByRole("button", { name: "Security, vault & sync" }).tap();
    const status = dialog.getByText("Not created", { exact: true });
    const create = dialog.getByRole("button", { name: "Create vault" });
    await expect(status).toBeInViewport({ ratio: 1 });
    await expect(create).toBeInViewport({ ratio: 1 });
    const pill = (await status.boundingBox())!;
    const button = (await create.boundingBox())!;
    expect(pill.x + pill.width <= button.x || pill.y + pill.height <= button.y).toBe(true);
  });
});

test("Files describes manual saves and Security opens the known-hosts tool", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).open();
  await settings(page).group("Files & transfers");
  const dialog = settings(page).dialog;
  await expect(dialog.getByText(/Read-only files and failed saves save by hand/)).toBeVisible();
  await settings(page).choose("Auto save", "Off");
  await settings(page).group("Security, vault & sync");
  await expect(dialog.getByRole("button", { name: "Keys & vaults" })).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Generate key" })).toHaveCount(0);
  await dialog.getByRole("button", { name: "Known hosts" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Known hosts", exact: true })).toBeVisible();
});

for (const width of [820, 680, 390, 320]) {
  test(`the full App scope stays readable at ${width}px`, async ({ page }) => {
    await page.goto("/");
    await expect(frame(page).tabs.first()).toBeVisible();
    await settings(page).open();
    const scope = page.getByRole("button", { name: /^(Settings scope|Phạm vi cài đặt)$/u });
    const label = scope.locator(".tm-select-value");
    await expect(label).toHaveText("App: This computer and synced devices");
    if (width === 820) {
      await settings(page).choose("Interface language", "Tiếng Việt");
      await expect(label).toHaveText("Ứng dụng: máy tính này và các thiết bị đồng bộ");
    }
    await page.evaluate(() => document.fonts.ready);
    await page.setViewportSize({ width, height: 800 });
    await expect(scope).toBeInViewport({ ratio: 1 });
    await expect
      .poll(() =>
        label.evaluate(
          (e) => e.scrollWidth <= e.clientWidth && e.scrollHeight <= e.parentElement!.clientHeight,
        ),
      )
      .toBe(true);
  });
}

for (const viewport of [
  { width: 1120, height: 720 },
  { width: 1440, height: 900 },
]) {
  test(`Settings navigation and theme picker at ${viewport.width}px`, async ({ page }) => {
    await page.setViewportSize(viewport);
    await page.goto("/");
    await expect(frame(page).tabs.first()).toBeVisible();
    await settings(page).open();
    const dialog = settings(page).dialog;
    const groups = dialog.getByRole("navigation", { name: "Settings groups" }).getByRole("button");
    await expect(groups).toHaveCount(12);
    const appearance = groups.getByText("Appearance & preferences", { exact: true });
    await expect(groups.first()).toHaveAttribute("aria-current", "page");
    await expect(appearance).toBeVisible();
    await page.evaluate(() => document.fonts.ready);
    await Promise.all(
      [
        appearance,
        dialog.getByRole("button", { name: "Settings scope" }).locator(".tm-select-value"),
      ].map(async (label) => {
        expect(
          await label.evaluate(
            (e) => e.scrollWidth <= e.clientWidth && e.scrollHeight <= e.clientHeight,
          ),
        ).toBe(true);
      }),
    );
    const selectors = dialog.locator(".tm-set-ctl > .tm-select");
    await expect(selectors.first()).toBeVisible();
    await Promise.all(
      (await selectors.all()).map(async (selector) => {
        await expect(selector).toHaveCSS("width", "128px");
        await expect(selector).toHaveCSS("font-weight", "400");
      }),
    );
    await dialog.getByRole("button", { name: "Theme", exact: true }).click();
    const list = page.getByRole("listbox");
    await Promise.all(
      ["System", "Light", "Dark"].map(async (name) => {
        await expect(
          list.getByRole("option", { name, exact: true }).locator("[data-theme-sample]"),
        ).toBeVisible();
      }),
    );
    await page.keyboard.press("Escape");
    await expect(list).toHaveCount(0);
    const visit = async (group: typeof appearance) => {
      await group.click();
      await expect(group).toHaveAttribute("aria-current", "page");
      expect(
        await dialog.locator(".tm-set-main").evaluate((e) => e.scrollWidth <= e.clientWidth),
      ).toBe(true);
    };
    for (const group of await groups.all()) {
      // oxlint-disable-next-line no-await-in-loop -- each group replaces the previous page
      await visit(group);
    }
  });
}
