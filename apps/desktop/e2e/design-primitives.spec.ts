// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The primitives in the app's real stylesheet and a real window, on the
// gallery page (design-gallery.html, dev server only). Reduced motion uses
// the real media query, which a Vitest component test cannot switch.

import { type Locator, type Page, expect, test } from "@playwright/test";
import { dialogs, palette } from "./pages/index.ts";
import { auditPhoneControls, expectPhoneDialogBounds } from "./phone-controls.ts";

const GALLERY = "/design-gallery.html";

/** Waits for an element's entrance animation, which scales it slightly while it runs. */
const settled = (locator: Locator) =>
  locator.evaluate((el) => Promise.all(el.getAnimations().map((a) => a.finished)));

/** Infinite animations running anywhere in the document, with the properties they change. */
async function repeating(page: Page) {
  return page.evaluate(() =>
    document
      .getAnimations()
      .filter((a) => a.effect?.getTiming().iterations === Infinity)
      .map((a) => {
        const keyframes = a.effect instanceof KeyframeEffect ? a.effect.getKeyframes() : [];
        const skip = new Set(["offset", "easing", "composite", "computedOffset"]);
        return {
          name: a instanceof CSSAnimation ? a.animationName : "",
          props: [...new Set(keyframes.flatMap((k) => Object.keys(k).filter((p) => !skip.has(p))))],
        };
      }),
  );
}

test("the busy spinner is the only repeating animation, turns by transform and is 16 px or less", async ({
  page,
}) => {
  await page.goto(GALLERY);
  const found = await repeating(page);
  expect(found.length).toBeGreaterThanOrEqual(2);
  for (const animation of found) {
    expect(animation.name).toBe("tm-spin");
    expect(animation.props).toEqual(["transform"]);
  }
  // The wrapper is measured: the arc inside is turning, so its own box swells.
  const box = await page
    .getByRole("button", { name: "Saving" })
    .locator(".tm-spinner")
    .boundingBox();
  expect(box?.width).toBeLessThanOrEqual(16);
  expect(box?.height).toBeLessThanOrEqual(16);
  await expect(page.getByRole("button", { name: "Saving" })).toHaveAttribute("aria-busy", "true");
  await expect(page.getByRole("button", { name: "Saving" })).toContainText("Saving");
});

test("under prefers-reduced-motion the spinner stops, a static mark shows and the text is the same", async ({
  page,
}) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.goto(GALLERY);
  expect(await repeating(page)).toEqual([]);
  const button = page.getByRole("button", { name: "Saving" });
  await expect(button.locator(".tm-spinner-arc")).toBeHidden();
  await expect(button.locator(".tm-spinner-mark")).toBeVisible();
  await expect(button).toContainText("Saving");
  const pill = page.locator(".tm-pill-busy");
  await expect(pill.locator(".tm-spinner-mark")).toBeVisible();
  await expect(pill).toContainText("Saving");
});

test("the benchmark measures a turning arc on a reduced-motion desktop", async ({ page }) => {
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.goto(GALLERY);
  const saving = page.getByRole("button", { name: "Saving" });
  await expect(saving.locator(".tm-spinner-mark")).toBeVisible();
  const sampled = await page.evaluate(async () => {
    const path = "/src/bench/run.ts";
    const bench: unknown = await import(path);
    if (
      !bench ||
      typeof bench !== "object" ||
      !("withAnimatedSpinner" in bench) ||
      typeof bench.withAnimatedSpinner !== "function"
    )
      throw new Error("Missing benchmark workload");
    const withAnimatedSpinner: (
      inspector: Element,
      workload: () => Promise<void>,
    ) => Promise<void> = bench.withAnimatedSpinner.bind(bench);
    let turning = false;
    const inspector = document.createElement("section");
    document.body.append(inspector);
    try {
      await withAnimatedSpinner(inspector, async () => {
        const arc = inspector.querySelector(".tm-spinner-arc")!;
        const initial = getComputedStyle(arc).transform;
        await new Promise((resolve) => setTimeout(resolve, 80));
        turning =
          getComputedStyle(arc).transform !== initial && arc.getBoundingClientRect().width > 0;
      });
      return { turning, requested: matchMedia("(prefers-reduced-motion: reduce)").matches };
    } finally {
      inspector.remove();
    }
  });
  expect(sampled).toEqual({ turning: true, requested: true });
  await expect(saving.locator(".tm-spinner-arc")).toBeHidden();
});

test("data-motion=reduced does the same without the media query", async ({ page }) => {
  await page.goto(GALLERY);
  await page.evaluate(() => document.documentElement.setAttribute("data-motion", "reduced"));
  expect(await repeating(page)).toEqual([]);
  await expect(
    page.getByRole("button", { name: "Saving" }).locator(".tm-spinner-mark"),
  ).toBeVisible();
});

for (const [size, width] of [
  ["sm", 440],
  ["confirmation", 464],
  ["md", 540],
  ["lg", 900],
  ["palette", 600],
] as const) {
  test(`Dialog ${size} is ${width} px wide`, async ({ page }) => {
    await page.goto(GALLERY);
    await page.getByRole("button", { name: `Open ${size}` }).click();
    const dialog = dialogs(page).named(`Dialog ${size}`);
    await expect(dialog).toBeVisible();
    await settled(dialog);
    const box = await dialog.boundingBox();
    expect(Math.round(box?.width ?? 0)).toBe(width);
    await expect(page.getByLabel("Name", { exact: true })).toBeFocused();
  });
}

test("Dialog keeps focus, asks before discarding and returns focus to the opener", async ({
  page,
}) => {
  await page.goto(GALLERY);
  const opener = page.getByRole("button", { name: "Open md" });
  await opener.click();
  await page.getByLabel("Name", { exact: true }).fill("web-1");
  await page.keyboard.press("Escape");
  await expect(page.getByRole("button", { name: "Keep editing" })).toBeFocused();
  await page.getByRole("button", { name: "Keep editing" }).click();
  await expect(page.getByLabel("Name", { exact: true })).toHaveValue("web-1");
  await page.mouse.click(4, 4);
  await expect(page.getByRole("button", { name: "Discard" })).toBeVisible();
  await page.getByRole("button", { name: "Discard" }).click();
  await expect(dialogs(page).named()).toHaveCount(0);
  await expect(opener).toBeFocused();
});

test("a tooltip waits 800 ms on hover, shows a disabled control's reason, and shows at once on focus", async ({
  page,
}) => {
  await page.goto(GALLERY);
  const upload = page.getByRole("button", { name: /Upload/ });
  const started = Date.now();
  await upload.hover();
  const tip = page.getByRole("tooltip");
  await expect(tip).toBeVisible();
  expect(Date.now() - started).toBeGreaterThanOrEqual(800);
  await expect(tip).toHaveText("Upload. Connect the host first");
  await page.mouse.move(600, 600);
  await expect(tip).toHaveCount(0);
  await page.getByRole("button", { name: "More actions" }).focus();
  await page.keyboard.press("Shift+Tab");
  await page.keyboard.press("Tab");
  await expect(page.getByRole("tooltip")).toContainText("More actions");
  await expect(page.getByRole("tooltip")).toContainText("Ctrl+M");
});

test("Menu opens at the pointer and stays 8 px inside the window", async ({ page }) => {
  await page.goto(GALLERY);
  const row = page.getByTestId("row");
  await row.click({ button: "right", position: { x: 20, y: 10 } });
  const menu = page.getByRole("menu", { name: "dev-box actions" });
  await expect(menu).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(row).toBeFocused();
  const view = page.viewportSize() ?? { width: 0, height: 0 };
  await page.evaluate(
    ({ x, y }) =>
      document.querySelector('[data-testid="row"]')?.dispatchEvent(
        new MouseEvent("contextmenu", {
          bubbles: true,
          cancelable: true,
          clientX: x,
          clientY: y,
        }),
      ),
    { x: view.width - 2, y: view.height - 2 },
  );
  await expect(menu).toBeVisible();
  await page.waitForTimeout(250);
  const box = await menu.boundingBox();
  expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual(view.width - 8);
  expect((box?.y ?? 0) + (box?.height ?? 0)).toBeLessThanOrEqual(view.height - 8);
  await expect(page.getByRole("menuitem", { name: /New terminal/ })).toContainText(
    "dev-box is disconnected",
  );
});

test("Select works by keyboard in the app stylesheet", async ({ page }) => {
  await page.goto(GALLERY);
  const select = page.getByRole("button", { name: "Role" });
  await select.focus();
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  await expect(select).toContainText("Admin");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Escape");
  await expect(select).toContainText("Admin");
  await expect(page.getByRole("listbox")).toHaveCount(0);
});

/** Switches the root class and returns the Plain button's text color, after toggling the switch. */
async function paint(page: Page, theme: "light" | "dark"): Promise<string> {
  await page.evaluate((t) => {
    document.documentElement.classList.remove("light", "dark");
    document.documentElement.classList.add(t);
  }, theme);
  const sw = page.getByRole("switch", { name: "Reconnect on start" });
  await sw.click();
  await expect(sw).toHaveAttribute("aria-checked", "true");
  await sw.click();
  await expect(sw).toHaveAttribute("aria-checked", "false");
  return page.getByRole("button", { name: "Plain" }).evaluate((el) => getComputedStyle(el).color);
}

test("both themes paint the primitives from tokens", async ({ page }) => {
  await page.goto(GALLERY);
  const light = await paint(page, "light");
  const dark = await paint(page, "dark");
  expect(light).not.toBe(dark);
});

test("under prefers-reduced-motion transitions stop too", async ({ page }) => {
  await page.goto(GALLERY);
  const read = () =>
    page.evaluate(() => {
      // oxlint-disable-next-line unicorn/consistent-function-scoping -- runs in the page, cannot be shared
      const duration = (el: Element | null) =>
        el ? getComputedStyle(el).transitionDuration : "missing";
      return {
        button: duration(document.querySelector(".tm-btn")),
        knob: duration(document.querySelector(".tm-switch > span")),
        input: duration(document.querySelector(".tm-input")),
      };
    });
  const normal = await read();
  expect(normal.button).toBe("0.12s, 0.12s, 0.12s");
  await page.emulateMedia({ reducedMotion: "reduce" });
  expect(await read()).toEqual({ button: "0s", knob: "0s", input: "0s" });
});

test("a coarse pointer gives the primitives 40 px targets and 16 px field text", async ({
  browser,
}) => {
  const context = await browser.newContext({
    hasTouch: true,
    viewport: { width: 1100, height: 800 },
  });
  const page = await context.newPage();
  await page.goto(GALLERY);
  expect(await page.evaluate(() => matchMedia("(pointer: coarse)").matches)).toBe(true);
  // UI size and density never shrink a touch target.
  await page.evaluate(() => {
    document.documentElement.style.setProperty("--tm-fs-md", "12px");
    document.documentElement.setAttribute("data-density", "compact");
  });
  const size = (selector: string) =>
    page
      .locator(selector)
      .first()
      .evaluate((el) => {
        const r = el.getBoundingClientRect();
        return { w: r.width, h: r.height, font: getComputedStyle(el).fontSize };
      });
  for (const selector of [".tm-btn", ".tm-btn-sm", ".tm-icon-btn", ".tm-input", ".tm-select"]) {
    // oxlint-disable-next-line no-await-in-loop -- one control at a time
    const box = await size(selector);
    expect(box.h, `${selector} height`).toBeGreaterThanOrEqual(40);
    if (selector !== ".tm-input" && selector !== ".tm-select")
      expect(box.w, `${selector} width`).toBeGreaterThanOrEqual(40);
  }
  expect((await size(".tm-input")).font).toBe("16px");
  expect((await size(".tm-select")).font).toBe("16px");
  // The switch keeps its look and has a 40 px hit area through its ::before.
  const hit = await page.locator(".tm-switch").evaluate((el) => {
    const pseudo = getComputedStyle(el, "::before");
    const look = el.getBoundingClientRect();
    return {
      w: Number.parseFloat(pseudo.width),
      h: Number.parseFloat(pseudo.height),
      look: [look.width, look.height],
    };
  });
  expect(hit.h).toBeGreaterThanOrEqual(40);
  expect(hit.w).toBeGreaterThanOrEqual(40);
  expect(hit.look).toEqual([38, 22]);
  // A choice row is 40 px high.
  expect((await size(".tm-choice")).h).toBeGreaterThanOrEqual(40);
  // Rows of an open listbox and menu.
  await page.getByRole("button", { name: "Role" }).tap();
  await settled(page.getByRole("listbox"));
  expect((await size(".tm-select-opt")).h).toBeGreaterThanOrEqual(40);
  await page.keyboard.press("Escape");
  await page.evaluate(() =>
    document.querySelector('[data-testid="row"]')?.dispatchEvent(
      new MouseEvent("contextmenu", {
        bubbles: true,
        cancelable: true,
        clientX: 200,
        clientY: 200,
      }),
    ),
  );
  await expect(page.getByRole("menu")).toBeVisible();
  await settled(page.getByRole("menu"));
  expect((await size(".tm-menu-item")).h).toBeGreaterThanOrEqual(40);
  await page.keyboard.press("Escape");
  // Dialog Close.
  await page.getByRole("button", { name: "Open md" }).tap();
  await settled(dialogs(page).named());
  const close = await dialogs(page).named().getByRole("button", { name: "Close" }).boundingBox();
  expect(close?.width).toBeGreaterThanOrEqual(40);
  expect(close?.height).toBeGreaterThanOrEqual(40);
  await context.close();
});

test("a fine pointer keeps the compact sizes", async ({ page }) => {
  await page.goto(GALLERY);
  const h = await page
    .locator(".tm-btn")
    .first()
    .evaluate((el) => el.getBoundingClientRect().height);
  expect(h).toBeLessThan(40);
});

test("a long menu stays inside a short window and its last item is reachable by keyboard", async ({
  page,
}) => {
  await page.setViewportSize({ width: 480, height: 420 });
  await page.goto(GALLERY);
  const row = page.getByTestId("long-row");
  await row.scrollIntoViewIfNeeded();
  await row.focus();
  await page.keyboard.press("Shift+F10");
  const menu = page.getByRole("menu", { name: "Long actions" });
  await expect(menu).toBeVisible();
  await settled(menu);
  const inside = async () => {
    const box = await menu.boundingBox();
    expect(box?.y ?? 0).toBeGreaterThanOrEqual(8);
    expect((box?.y ?? 0) + (box?.height ?? 0)).toBeLessThanOrEqual(420 - 8 + 0.5);
    expect((box?.x ?? 0) + (box?.width ?? 0)).toBeLessThanOrEqual(480 - 8 + 0.5);
  };
  await inside();
  const scrolls = await menu.evaluate((el) => el.scrollHeight > el.clientHeight);
  expect(scrolls).toBe(true);
  await page.keyboard.press("End");
  const last = page.getByRole("menuitem", { name: "Action 20" });
  await expect(last).toBeFocused();
  // The focused row is inside the menu's visible area.
  const visible = await last.evaluate((el) => {
    const m = el.closest('[role="menu"]')?.getBoundingClientRect();
    const r = el.getBoundingClientRect();
    return m !== undefined && r.top >= m.top - 1 && r.bottom <= m.bottom + 1;
  });
  expect(visible).toBe(true);
  await inside();
});

test("a five-option Select shows every row or scrolls to it with a coarse pointer", async ({
  browser,
}) => {
  const context = await browser.newContext({
    hasTouch: true,
    viewport: { width: 480, height: 420 },
  });
  const page = await context.newPage();
  await page.goto(GALLERY);
  const trigger = page.getByRole("button", { name: "Zone" });
  // Park the trigger at the bottom edge, where the room above is what matters.
  await trigger.evaluate((el) => {
    el.style.position = "fixed";
    el.style.left = "24px";
    el.style.bottom = "4px";
    el.style.width = "200px";
  });
  await trigger.tap();
  const list = page.getByRole("listbox", { name: "Zone" });
  await expect(list).toBeVisible();
  await settled(list);
  const box = await list.boundingBox();
  expect(box?.y ?? 0).toBeGreaterThanOrEqual(8);
  expect((box?.y ?? 0) + (box?.height ?? 0)).toBeLessThanOrEqual(420 - 8 + 0.5);
  const rows = await list.evaluate((el) => ({
    scroll: el.scrollHeight,
    client: el.clientHeight,
    row: el.querySelector('[role="option"]')?.getBoundingClientRect().height ?? 0,
  }));
  expect(rows.row).toBeGreaterThanOrEqual(40);
  // Either the whole list fits, or it scrolls (overflow-y: auto) to reach the rest.
  expect(
    rows.scroll <= rows.client + 1 ||
      (await list.evaluate((el) => getComputedStyle(el).overflowY === "auto")),
  ).toBe(true);
  await page.keyboard.press("End");
  const last = page.getByRole("option", { name: "Zone e" });
  const fits = await last.evaluate((el) => {
    const l = el.closest('[role="listbox"]')?.getBoundingClientRect();
    const r = el.getBoundingClientRect();
    return l !== undefined && r.top >= l.top - 1 && r.bottom <= l.bottom + 1;
  });
  expect(fits).toBe(true);
  await context.close();
});

test("a second press outside a dirty dialog keeps the confirmation and the typed text", async ({
  page,
}) => {
  await page.goto(GALLERY);
  await page.getByRole("button", { name: "Open md" }).click();
  await page.getByLabel("Name", { exact: true }).fill("web-1");
  await page.mouse.click(4, 4);
  await expect(page.getByRole("button", { name: "Discard" })).toBeVisible();
  await page.mouse.click(4, 4);
  await page.mouse.click(6, 6);
  await expect(page.getByRole("button", { name: "Discard" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Keep editing" })).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(page.getByLabel("Name", { exact: true })).toHaveValue("web-1");
});

test("a bare dialog with a title is named by its title", async ({ page }) => {
  await page.goto(GALLERY);
  await page.getByRole("button", { name: "Open bare" }).click();
  await expect(dialogs(page).named("Bare title")).toBeVisible();
  await expect(dialogs(page).named()).toMatchAriaSnapshot(`
    - dialog "Bare title":
      - paragraph: No header here
  `);
});

for (const [name, viewport] of [
  ["a phone in portrait", { width: 390, height: 844 }],
  ["a short landscape window", { width: 900, height: 500 }],
] as const) {
  test(`a Dialog is full screen on ${name}, with Back at the top`, async ({ page }) => {
    await page.setViewportSize(viewport);
    await page.goto(GALLERY);
    await page.getByRole("button", { name: "Open md" }).click();
    const dialog = dialogs(page).named("Dialog md");
    await expect(dialog).toBeVisible();
    await settled(dialog);
    const box = await dialog.boundingBox();
    expect(box).toEqual({ x: 0, y: 0, width: viewport.width, height: viewport.height });
    const radius = await dialog.evaluate((el) => getComputedStyle(el).borderTopLeftRadius);
    expect(radius).toBe("0px");
    const back = await dialog.getByRole("button", { name: "Back" }).boundingBox();
    expect(back?.y ?? 99).toBeLessThan(60);
    expect(back?.width).toBeGreaterThanOrEqual(44);
    expect(back?.height).toBeGreaterThanOrEqual(44);
  });
}

async function tapPhoneDialogBack(dialog: Locator, name: string) {
  await expect(dialog).toBeVisible();
  await settled(dialog);
  await expectPhoneDialogBounds(dialog);
  const back = dialog.getByRole("button", { name, exact: true });
  const box = await back.boundingBox();
  expect(box?.width).toBeGreaterThanOrEqual(44);
  expect(box?.height).toBeGreaterThanOrEqual(44);
  await auditPhoneControls(dialog);
  await back.tap();
}

test.describe("phone dialogs", () => {
  test.use({ hasTouch: true, viewport: { width: 390, height: 844 } });

  test.beforeEach(async ({ page }) => {
    await page.goto("/");
    await expect(page.getByRole("navigation", { name: "Workspace views" })).toBeVisible();
  });

  const hostSections = ["Hosts", "Groups", "SFTP", "Keys & vaults", "Tunnels", "Terminal tools"];
  test("Add host, Settings and Host tools fill the phone screen with a reachable Back action", async ({
    page,
  }) => {
    const views = page.getByRole("navigation", { name: "Workspace views" });
    await expect(views.getByRole("button", { name: "Terminal" })).toHaveAttribute(
      "aria-current",
      "page",
    );
    await palette(page).run("Add host");
    const addHost = dialogs(page).named("Add host");
    await tapPhoneDialogBack(addHost, "Back to Hosts");
    await expect(addHost).toHaveCount(0);
    await expect(views.getByRole("button", { name: "Hosts" })).toHaveAttribute(
      "aria-current",
      "page",
    );
    await expect(page.getByRole("main", { name: "Hosts" })).toBeVisible();
    await views.getByRole("button", { name: "More", exact: true }).tap();
    const more = page.getByRole("main", { name: "More", exact: true });
    await more.getByRole("button", { name: "Settings", exact: true }).tap();
    const settings = dialogs(page).named("Settings");
    const groups = settings.getByRole("navigation", { name: "Settings groups" });
    await groups.getByRole("button", { name: "Appearance & preferences", exact: true }).tap();
    await expect(
      settings.getByRole("heading", { name: "Appearance & preferences", exact: true }),
    ).toBeVisible();
    await tapPhoneDialogBack(settings, "Back");
    await expect(groups).toBeVisible();
    await tapPhoneDialogBack(settings, "Back to More");
    await expect(settings).toHaveCount(0);
    await expect(more).toBeVisible();

    await palette(page).run("Port forwarding");
    const tools = dialogs(page).named("Host tools");
    await expect(tools.getByRole("region", { name: "Tunnels", exact: true })).toBeVisible();
    await tapPhoneDialogBack(tools, "Back");
    const sections = tools.getByRole("navigation", { name: "Host tools sections" });
    await expect(sections.getByRole("button")).toHaveText(hostSections);
    await tapPhoneDialogBack(tools, "Back to More");
    await expect(tools).toHaveCount(0);
    await expect(more).toBeVisible();
  });
  for (const section of hostSections) {
    test(`audits the phone controls in ${section}`, async ({ page }) => {
      await palette(page).run("Port forwarding");
      const tools = dialogs(page).named("Host tools");
      const back = tools.getByRole("button", { name: "Back", exact: true });
      await back.click();
      const nav = tools.getByRole("navigation", { name: "Host tools sections" });
      await nav.getByRole("button", { name: section, exact: true }).click();
      await expect(tools.getByRole("region", { name: section, exact: true })).toBeVisible();
      await expect(
        tools.getByRole("heading", { name: section, exact: true }).first(),
      ).toBeVisible();
      await auditPhoneControls(tools);
      if (section === "SFTP") {
        const step = (name: string) =>
          expect(tools.locator('[aria-current="step"]')).toHaveText(name);
        await step("Source");
        await expect(tools.getByRole("row").filter({ hasText: "notes.txt" })).toBeVisible();
        await auditPhoneControls(tools);
        await tools.getByRole("button", { name: "Next: destination" }).click();
        await step("Destination");
        await tools.getByRole("row").filter({ hasText: "photos" }).click();
        await auditPhoneControls(tools);
        await tools.getByRole("button", { name: "New folder" }).click();
        const folder = dialogs(page).named("New folder");
        await settled(folder);
        await auditPhoneControls(folder);
        await folder.getByRole("button", { name: "Back", exact: true }).click();
        await tools.getByRole("button", { name: "Next: files" }).click();
        await step("Files");
        await tools.getByRole("row").filter({ hasText: "notes.txt" }).click();
        await auditPhoneControls(tools);
        await tools.getByRole("button", { name: "Next: review" }).click();
        await step("Review");
        await auditPhoneControls(tools);
        await back.click();
        await back.click();
        await back.click();
      }
      if (section === "Keys & vaults") {
        await tools.getByLabel("Master password").fill("phone audit fixture");
        await tools.getByLabel("Repeat it").fill("phone audit fixture");
        await tools.getByRole("button", { name: "Create vault" }).click();
        await tools.getByRole("button", { name: "Generate key" }).click();
        const identity = dialogs(page).named("New identity");
        await settled(identity);
        await auditPhoneControls(identity);
        await identity.getByRole("button", { name: "Back", exact: true }).click();
        await auditPhoneControls(tools);
      }
      await back.click();
      await expect(nav).toBeVisible();
    });
  }

  test("audits the Serial form on a phone", async ({ page }) => {
    await palette(page).run("Open a serial port");
    const serial = dialogs(page).named("Open a serial port");
    await settled(serial);
    await auditPhoneControls(serial);
  });
});

test("a Dialog stays a centred box on a roomy window", async ({ page }) => {
  await page.setViewportSize({ width: 1200, height: 760 });
  await page.goto(GALLERY);
  await page.getByRole("button", { name: "Open md" }).click();
  const dialog = dialogs(page).named("Dialog md");
  await settled(dialog);
  const box = await dialog.boundingBox();
  expect(box?.width).toBe(540);
  expect(box?.x ?? 0).toBeGreaterThan(100);
});
