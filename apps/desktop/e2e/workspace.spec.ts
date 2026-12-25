// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type Locator, type Page, expect, test } from "@playwright/test";
import { dialogs, frame, settings, palette as commandPalette } from "./pages/index.ts";

const panes = (page: Page) => frame(page).panes;
const focusedPane = (page: Page) => frame(page).focusedPane;
const tabs = (page: Page) => frame(page).tabs;
const screenOf = (pane: Locator) => pane.locator(".xterm-rows");

async function typeIn(page: Page, text: string) {
  await page.keyboard.type(text);
  await page.keyboard.press("Enter");
}

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await expect(screenOf(focusedPane(page))).toContainText("$");
  await focusedPane(page).click();
});

test("runs commands in the first terminal", async ({ page }) => {
  await typeIn(page, "echo hello from e2e");
  await expect(screenOf(focusedPane(page))).toContainText("hello from e2e");
});

test("marks a plain shell's tab with the agent CLI typed in it, until it exits", async ({
  page,
}) => {
  const tab = frame(page).tab({ selected: true });
  await expect(frame(page).tabMark(tab)).toHaveCount(0);
  await typeIn(page, "claude");
  await expect(frame(page).tabMark(tab)).toHaveAttribute("data-mark", "Claude Code");
  await typeIn(page, "/exit");
  await expect(frame(page).tabMark(tab)).toHaveCount(0);
});

test("opens, cycles and closes tabs with shortcuts, asking before a shell ends", async ({
  page,
}) => {
  await page.keyboard.press("Control+Shift+T");
  await expect(tabs(page)).toHaveCount(2);
  await expect(tabs(page).nth(1)).toHaveAttribute("aria-selected", "true");

  await page.keyboard.press("Control+Tab");
  await expect(tabs(page).nth(0)).toHaveAttribute("aria-selected", "true");

  await page.keyboard.press("Control+Shift+W");
  const ask = frame(page).closeTabDialog;
  await expect(ask).toContainText("This is a local shell. Closing the tab ends its process.");
  await expect(ask.getByRole("button", { name: "Cancel" })).toBeFocused();
  await ask.getByRole("button", { name: "End process" }).click();
  await expect(tabs(page)).toHaveCount(1);
});

test("keeps each tab's screen when switching tabs", async ({ page }) => {
  await typeIn(page, "echo first-tab");
  await page.keyboard.press("Control+Shift+T");
  await expect(screenOf(focusedPane(page))).not.toContainText("first-tab");
  await page.keyboard.press("Control+Shift+Tab");
  await expect(screenOf(focusedPane(page))).toContainText("first-tab");
});

test("splits panes and moves focus between them", async ({ page }) => {
  await page.keyboard.press("Control+Shift+D");
  await expect(panes(page)).toHaveCount(2);
  const right = await frame(page).focusedPaneId();
  await typeIn(page, "echo right-pane");

  await page.keyboard.press("Alt+ArrowLeft");
  await expect(frame(page).focusedPane).not.toHaveAttribute(
    frame(page).paneIdAttribute,
    right ?? "",
  );
  await typeIn(page, "echo left-pane");

  await expect(frame(page).screenOf(frame(page).pane(right))).toContainText("right-pane");
  await expect(frame(page).screenOf(frame(page).pane(right))).not.toContainText("left-pane");

  await page.keyboard.press("Control+Shift+E");
  await expect(panes(page)).toHaveCount(3);
});

for (const side of ["left", "right"] as const) {
  test(`opening a named workspace sends the next command to its saved ${side} pane`, async ({
    page,
  }) => {
    await page.setViewportSize({ width: 1440, height: 900 });
    await page.keyboard.press("Control+Shift+D");
    const selected = side === "left" ? 0 : 1;
    const separator = page.getByRole("separator", { name: "Resize panes side by side" });
    await expect(separator).toHaveAttribute("aria-valuenow", "50");
    await separator.press(side === "left" ? "ArrowLeft" : "ArrowRight");
    const width = side === "left" ? "45" : "55";
    await expect(separator).toHaveAttribute("aria-valuenow", width);
    await panes(page).nth(selected).locator(".xterm-screen").click();
    await commandPalette(page).run("Save workspace as");
    const save = page.getByRole("dialog", { name: "Save workspace as" });
    await save.getByRole("textbox", { name: "Workspace name" }).fill("split workspace");
    await save.getByRole("button", { name: "Save", exact: true }).click();
    await expect(save).toHaveCount(0);
    await separator.press(side === "left" ? "ArrowRight" : "ArrowLeft");
    await expect(separator).toHaveAttribute("aria-valuenow", "50");
    await panes(page)
      .nth(1 - selected)
      .locator(".xterm-screen")
      .click();
    await page.keyboard.press("Control+Shift+T");
    await expect(tabs(page)).toHaveCount(2);
    await commandPalette(page).run("Open workspace");
    const open = page.getByRole("dialog", { name: "Open workspace" });
    await open.getByRole("button", { name: "Open", exact: true }).click();
    await expect(open).toHaveCount(0);
    await expect(tabs(page)).toHaveCount(1);
    await expect(panes(page)).toHaveCount(2);
    await expect(separator).toHaveAttribute("aria-valuenow", width);
    await expect(screenOf(panes(page).nth(selected))).toContainText("$");
    await typeIn(page, "restored-input");
    await expect(screenOf(panes(page).nth(selected))).toContainText(
      "restored-input: command not found",
    );
    await expect(screenOf(panes(page).nth(1 - selected))).not.toContainText("restored-input");
  });
}

async function launchOpenCode(page: Page) {
  const ui = frame(page);
  await ui.newTabButton.click();
  await ui.launcher.getByRole("menuitem", { name: /^OpenCode\b/u }).click();
  await expect(ui.tab({ selected: true })).toContainText("OpenCode");
  await expect(ui.focusedScreen).toContainText("$");
  return ui.pane(await ui.focusedPaneId());
}

test("splits a plain agent into an ordinary shell without restarting the agent", async ({
  page,
}) => {
  const ui = frame(page);
  const agent = await launchOpenCode(page);
  await ui.inputOf(agent).press("Control+Shift+D");
  await expect(ui.panes).toHaveCount(2);
  const sibling = ui.pane(await ui.focusedPaneId());
  await expect(ui.screenOf(sibling)).toContainText("$");
  await typeIn(page, "echo sibling-ready");
  await expect(ui.screenOf(sibling)).toContainText("sibling-ready");
  await expect(ui.screenOf(agent)).not.toContainText("sibling-ready");

  await sibling.hover();
  await sibling.getByRole("button", { name: "Close pane" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("This is a local shell. Closing the pane ends its process.");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(ui.panes).toHaveCount(2);
});

test("keeps the first click on an unfocused pane control when the tab mixes a shell and an agent", async ({
  page,
}) => {
  const ui = frame(page);
  const hint = page.getByRole("region", { name: "Getting started" });
  await expect(hint).toBeVisible();
  const agent = await launchOpenCode(page);
  await ui.inputOf(agent).press("Control+Shift+D");
  await expect(ui.panes).toHaveCount(2);
  const shell = ui.pane(await ui.focusedPaneId());
  await expect(ui.screenOf(shell)).toContainText("$");
  await typeIn(page, "echo still-here");
  await expect(ui.screenOf(shell)).toContainText("still-here");
  await expect(shell).toHaveAttribute("data-focused", "true");
  await agent.hover();
  await agent.getByRole("button", { name: "Maximize pane" }).click();
  await expect(agent).toHaveAttribute("data-maximized", "true");
  await expect(shell).toHaveAttribute("inert", "");
  await agent.getByRole("button", { name: "Restore panes" }).click();
  await expect(ui.screenOf(shell)).toContainText("still-here");
  await shell.hover();
  await shell.getByRole("button", { name: "Close pane" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog).toContainText("This is a local shell. Closing the pane ends its process.");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(hint).toHaveCount(0);
  await expect(ui.panes).toHaveCount(2);
});

test("closes a pane whose shell exits cleanly, and keeps one that fails", async ({ page }) => {
  await page.keyboard.press("Control+Shift+D");
  await expect(panes(page)).toHaveCount(2);
  await typeIn(page, "exit 0");
  await expect(panes(page)).toHaveCount(1);

  await typeIn(page, "exit 3");
  await expect(panes(page)).toHaveCount(1);
  await expect(frame(page).focusedPane.getByRole("status")).toContainText(
    "Process exited with code 3",
  );
});

test("an ended pane stays ended when a neighbour closes", async ({ page }) => {
  await typeIn(page, "exit 3");
  await expect(frame(page).focusedPane.getByRole("status")).toContainText(
    "Process exited with code 3",
  );
  const ended = await frame(page).focusedPaneId();
  await page.keyboard.press("Control+Shift+D");
  await expect(panes(page)).toHaveCount(2);
  // The new pane's shell runs, so closing it asks first.
  await page.keyboard.press("Control+Shift+X");
  const asked = page.getByRole("dialog", { name: /^Close the .+ pane\?$/u });
  await expect(
    asked.getByText("This is a local shell. Closing the pane ends its process."),
  ).toBeVisible();
  await asked.getByRole("button", { name: "End process" }).click();
  await expect(panes(page)).toHaveCount(1);
  // The remount must not start a new shell under the old screen.
  const screen = frame(page).screenOf(frame(page).pane(ended));
  await expect(frame(page).focusedPane.getByRole("status")).toContainText(
    "Process exited with code 3",
  );
  await expect(screen).toHaveText(/^\$ exit 3\s*$/);
});

test("shows the title a program sets", async ({ page }) => {
  await typeIn(page, "title deploy@prod-db-2");
  await expect(tabs(page).first()).toContainText("deploy@prod-db-2");
});

test("keeps the command palette stable on long empty searches and restores keyboard focus", async ({
  page,
}) => {
  const opener = page.getByRole("banner").getByRole("button", { name: "Search commands" });
  await expect(opener.locator("kbd")).toHaveText(/Ctrl\+Shift\+P|\u2318\u21e7P/u);
  await opener.press("Enter");
  const dialog = page.getByRole("dialog", { name: "Command palette" });
  const query = dialog.getByRole("combobox");
  await expect(query).toBeFocused();
  await expect(dialog.getByRole("option").first()).toBeVisible();
  await expect(dialog).toHaveCSS("height", "520px");
  // Layout position, which the opening animation does not move.
  const top = () => dialog.evaluate((el: HTMLElement) => el.offsetTop);
  const openedAt = await top();
  const longQuery = "nomatch".repeat(70);
  await query.fill(longQuery);
  await expect(dialog.getByText(/No command or project matches/)).toBeVisible();
  // The sheet fits its results: it gives up height at the bottom and stays in place.
  const height = () => dialog.evaluate((el: HTMLElement) => el.offsetHeight);
  expect(await height()).toBeLessThan(520);
  expect(await top()).toBe(openedAt);
  await expect(query).toHaveValue(longQuery);
  expect(await dialog.evaluate((el) => el.scrollWidth <= el.clientWidth)).toBe(true);
  await query.fill("");
  await expect(dialog.getByRole("option").first()).toBeVisible();
  await expect(dialog).toHaveCSS("height", "520px");
  await query.press("Escape");
  await expect(dialog).toBeHidden();
  await expect(opener).toBeFocused();
});

test("runs commands from the palette", async ({ page }) => {
  await page.keyboard.press("Control+Shift+P");
  const palette = dialogs(page).named();
  await expect(palette).toBeVisible();
  await page.keyboard.type("split pane right");
  await page.keyboard.press("Enter");
  await expect(palette).toBeHidden();
  await expect(panes(page)).toHaveCount(2);
});

test("switches theme in Settings and remembers it", async ({ page }) => {
  const html = page.locator("html");
  await settings(page).open();
  await page.getByRole("button", { name: "Theme" }).click();
  await page.getByRole("option", { name: "Light" }).click();
  await expect(html).toHaveClass(/light/);
  await page.reload();
  await expect(html).toHaveClass(/light/);
});

test("restores the open tabs and their splits after a reload", async ({ page }) => {
  await page.keyboard.press("Control+Shift+P");
  await page.keyboard.type("split pane right");
  await page.keyboard.press("Enter");
  await expect(panes(page)).toHaveCount(2);
  await page.keyboard.press("Control+Shift+T");
  await expect(tabs(page)).toHaveCount(2);
  await tabs(page).nth(0).click();
  await expect(tabs(page).nth(0)).toHaveAttribute("aria-selected", "true");

  await page.reload();
  await expect(tabs(page)).toHaveCount(2);
  await expect(tabs(page).nth(0)).toHaveAttribute("aria-selected", "true");
  await expect(panes(page)).toHaveCount(2);
  await expect(screenOf(focusedPane(page))).toContainText("$");
});

test("numbers tabs of one name and keeps a renamed tab's name after a reload", async ({ page }) => {
  await frame(page).newTab();
  await frame(page).newTab();
  await expect(tabs(page)).toHaveCount(3);
  const [first] = await tabs(page).evaluateAll((all) =>
    all.map((t) => t.getAttribute("aria-label")),
  );
  expect(
    await tabs(page).evaluateAll((all) => all.map((t) => t.getAttribute("aria-label"))),
  ).toEqual([first, `${first} (2)`, `${first} (3)`]);

  await tabs(page).nth(1).dblclick();
  const field = page.getByRole("textbox", { name: "Tab name" });
  await expect(field).toBeFocused();
  await field.fill("build");
  await field.press("Enter");
  await expect(tabs(page).nth(1)).toHaveAccessibleName("build");
  // The third is numbered again once the second has a name of its own.
  await expect(tabs(page).nth(2)).toHaveAccessibleName(`${first} (2)`);

  await page.reload();
  await expect(tabs(page)).toHaveCount(3);
  await expect(tabs(page).nth(1)).toHaveAccessibleName("build");
});

test("reorders tabs by dragging, and keeps the order after a reload", async ({ page }) => {
  await typeIn(page, "title alpha");
  await page.keyboard.press("Control+Shift+T");
  await focusedPane(page).click();
  await typeIn(page, "title beta");
  await expect(tabs(page)).toHaveText([/alpha/, /beta/]);

  await tabs(page).nth(1).dragTo(tabs(page).nth(0));
  await expect(tabs(page)).toHaveText([/beta/, /alpha/]);

  // A title set by a program is not kept; a name the user gave is.
  await tabs(page).nth(0).dblclick();
  await page.getByRole("textbox", { name: "Tab name" }).fill("second");
  await page.keyboard.press("Enter");
  await expect(tabs(page).nth(0)).toHaveAccessibleName("second");
  await page.reload();
  await expect(tabs(page)).toHaveCount(2);
  await expect(tabs(page).nth(0)).toHaveAccessibleName("second");
});

test("opens the launcher under New tab and starts the shell picked there", async ({ page }) => {
  const button = frame(page).newTabButton;
  await button.click();
  const launcher = frame(page).launcher;
  await expect(launcher).toBeVisible();
  await expect(button).toHaveAttribute("aria-expanded", "true");
  const below = await button.boundingBox();
  const box = await launcher.boundingBox();
  expect(box!.y).toBeGreaterThanOrEqual(below!.y + below!.height);
  await expect(launcher.getByRole("group", { name: "Terminal" })).toBeVisible();
  const agents = launcher.getByRole("group", { name: "Coding agents" });
  // This computer is checked for agents on the first New tab: the ones
  // found, then the ones missing behind one row, then the task worktree
  // entry (#746).
  await expect(agents.getByRole("menuitem")).toHaveText([
    /^Codex/u,
    /^OpenCode/u,
    /^2 more agents not installed/u,
    /^Create task worktree…/u,
  ]);
  await expect(
    agents.getByRole("menuitem", { name: "Agent inventory has not been checked" }),
  ).toHaveCount(0);
  await expect(
    agents.getByRole("menuitem", { name: "Create task worktree…", exact: true, disabled: true }),
  ).toHaveAccessibleDescription(
    "Select a saved project other than Home to create a task worktree.",
  );
  await page.keyboard.press("Escape");
  await expect(launcher).toBeHidden();
  await expect(button).toBeFocused();

  const pane = focusedPane(page);
  await button.click();
  await expect(launcher).toBeVisible();
  // A click on the terminal outside the launcher, which opens over its top left.
  const screen = pane.locator(".xterm-screen");
  const size = (await screen.boundingBox())!;
  await screen.click({ position: { x: size.width - 8, y: size.height - 8 } });
  await expect(launcher).toBeHidden();
  await expect(pane.locator(".xterm-helper-textarea")).toBeFocused();

  await button.click();
  await launcher.getByRole("menuitem", { name: "zsh", exact: true }).click();
  await expect(tabs(page)).toHaveCount(2);
  await expect(screenOf(focusedPane(page))).toContainText("Started /bin/zsh");
});

test("asks before a middle click closes a tab, and Cancel keeps it", async ({ page }) => {
  await frame(page).newTab();
  await expect(tabs(page)).toHaveCount(2);
  await tabs(page).nth(0).click({ button: "middle" });
  const ask = frame(page).closeTabDialog;
  await expect(ask.getByRole("button", { name: "Cancel" })).toBeFocused();
  await expect(ask.getByRole("button", { name: "End process" })).toHaveClass(/tm-btn-danger/u);
  await ask.getByRole("button", { name: "Cancel" }).click();
  await expect(ask).toBeHidden();
  await expect(tabs(page)).toHaveCount(2);

  // The Close button asks the same question.
  await frame(page)
    .tabList.getByRole("button", { name: /^Close /u })
    .first()
    .click();
  await ask.getByRole("button", { name: "End process" }).click();
  await expect(tabs(page)).toHaveCount(1);
});

test("marks a hidden tab with new output by a named shape, until it is shown", async ({ page }) => {
  const first = tabs(page).first();
  await typeIn(page, "later built");
  await frame(page).newTab();
  await expect(tabs(page)).toHaveCount(2);
  const mark = first.getByRole("img", { name: "New output" });
  await expect(mark).toBeVisible();
  await expect(first).toHaveAccessibleDescription("New output");
  await expect(tabs(page).nth(1).getByRole("img")).toHaveCount(0);

  await first.click();
  await expect(mark).toHaveCount(0);
});

test("marks a tab from a pane split after it opened", async ({ page }) => {
  await page.keyboard.press("Control+Shift+D");
  await expect(panes(page)).toHaveCount(2);
  await expect(screenOf(focusedPane(page))).toContainText("$");
  await typeIn(page, "later done");
  await frame(page).newTab();
  await expect(tabs(page).first().getByRole("img", { name: "New output" })).toBeVisible();
});

test("opens the tab menu from the keyboard, and opens the local sharing preview", async ({
  page,
}) => {
  await tabs(page).first().focus();
  await page.keyboard.press("Shift+F10");
  const menu = page.getByRole("menu", { name: /^Actions for /u });
  await expect(menu).toBeVisible();
  await expect(menu.getByRole("menuitem")).toHaveText([
    /^Close/u,
    /Close Other Tabs/u,
    /Close All Tabs/u,
    /Close Tabs to the Left/u,
    /Close Tabs to the Right/u,
    /Copy Path\/Reference…/u,
    /Split Right/u,
    /Split Down/u,
    /Maximize Pane/u,
    /Close Pane/u,
    /Pin Tab/u,
    /Rename Tab…/u,
    /Rename Pane…/u,
    /^Session$/u,
  ]);
  const session = menu.getByRole("menuitem", { name: "Session", exact: true });
  await session.press("ArrowRight");
  const level = page.getByRole("menu", { name: "Session", exact: true });
  await expect(level.getByRole("menuitem")).toHaveText([
    /Back/u,
    /Session Info/u,
    /Start recording/u,
    /Captured Lines/u,
    /Share preview/u,
  ]);
  await page.keyboard.press("ArrowLeft");
  await expect(session).toBeFocused();
  await session.press("Enter");
  await level.getByRole("menuitem", { name: /Share preview/u }).press("Enter");
  const share = page.getByRole("dialog", { name: "Session sharing preview" });
  await expect(share.getByRole("radio", { name: /From now on/u })).toBeChecked();
  await share.getByRole("button", { name: "Cancel" }).click();
  await expect(share).toBeHidden();
  // Closing the dialog returns to the session.
  await expect(frame(page).terminalInput).toBeFocused();
  await tabs(page).first().focus();
  await page.keyboard.press("Shift+F10");
  await expect(menu).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(menu).toBeHidden();
  await expect(tabs(page).first()).toBeFocused();

  await page.keyboard.press("Shift+F10");
  await session.press("Enter");
  await level.getByRole("menuitem", { name: "Captured Lines", exact: true }).press("Enter");
  const captures = page.getByRole("region", { name: "Captured lines" });
  await expect(captures.getByRole("button", { name: "Close" })).toBeFocused();
});

test("maximises a pane from the tab menu and restores the panes", async ({ page }) => {
  await page.keyboard.press("Control+Shift+D");
  await expect(panes(page)).toHaveCount(2);
  await frame(page)
    .tabList.getByRole("button", { name: /^More actions for /u })
    .click();
  await page.getByRole("menuitem", { name: /Maximize Pane/u }).click();
  // The other pane stays mounted, inert, so its session keeps running.
  const shown = panes(page).and(page.locator(":not([inert])"));
  await expect(shown).toHaveCount(1);
  await expect(panes(page)).toHaveCount(2);
  await frame(page)
    .tabList.getByRole("button", { name: /^More actions for /u })
    .click();
  await page.getByRole("menuitem", { name: /Restore Panes/u }).click();
  await expect(shown).toHaveCount(2);
});

test("keeps terminal rows visible while dragging nested and four-pane splits", async ({ page }) => {
  await page.setViewportSize({ width: 1440, height: 900 });
  const f = frame(page);
  await page.keyboard.press("Control+Shift+D");
  await expect(f.panes).toHaveCount(2);
  await page.keyboard.press("Control+Shift+E");
  await expect(f.panes).toHaveCount(3);

  async function drag(name: string, dx: number, dy: number) {
    const input = f.inputOf(f.pane(await f.focusedPaneId()));
    await expect(input).toBeFocused();
    const handle = page.getByRole("separator", { name }).first();
    const start = await handle.boundingBox();
    if (!start) throw new Error("Missing split handle");
    const x = start.x + start.width / 2;
    const y = start.y + start.height / 2;
    await page.mouse.move(x, y);
    // The browser fixture renders DOM rows. WebGL pixels have a separate renderer test.
    const watch = await page.evaluateHandle(() => {
      const screens = Array.from(document.querySelectorAll(".xterm-rows"));
      let frames = 0;
      let blank = 0;
      let next = 0;
      function sample() {
        frames++;
        if (screens.some((s) => !s.checkVisibility() || !s.textContent?.includes("$"))) blank++;
        next = requestAnimationFrame(sample);
      }
      sample();
      return () => {
        cancelAnimationFrame(next);
        return { frames, blank };
      };
    });
    await page.mouse.down();
    await page.mouse.move(x + dx, y + dy, { steps: 12 });
    await page.mouse.up();
    await expect(input).toBeFocused();
    await expect
      .poll(async () => {
        const end = await handle.boundingBox();
        return end && Math.abs(end.x - start.x - dx) + Math.abs(end.y - start.y - dy);
      })
      .toBeLessThan(2);
    const result = await watch.evaluate((stop) => stop());
    await watch.dispose();
    expect(result.frames).toBeGreaterThan(1);
    expect(result.blank).toBe(0);
  }

  async function dragBoth(count: number, delta: number) {
    await expect(f.screens).toHaveText(Array<RegExp>(count).fill(/\$/u));
    // Force wrapping across the moving split. Verify both command and reply
    // after reflow so a surviving prompt alone cannot hide lost output.
    const line = Array.from({ length: 24 }, (_, i) => String(i).padStart(2, "0")).join("-");
    await typeIn(page, "echo " + line);
    async function checkOutput() {
      await expect
        .poll(async () => (await f.focusedScreen.textContent())?.replace(/\s/gu, ""))
        .toContain("echo" + line + line + "$");
      const cursor = f.focusedScreen.locator(".xterm-cursor");
      await expect(cursor).toBeInViewport({ ratio: 1 });
    }
    await checkOutput();
    await drag("Resize panes side by side", delta, 0);
    await checkOutput();
    await drag("Resize panes top and bottom", 0, delta);
    await checkOutput();
  }

  await dragBoth(3, 48);
  await f.panes.first().locator(".xterm-screen").click();
  await page.keyboard.press("Control+Shift+E");
  await dragBoth(4, -48);
  await typeIn(page, "echo after-drag");
  await expect(f.focusedScreen).toContainText("after-drag");
});

test("a separator click or immediate cancel returns typing to the same terminal", async ({
  page,
}) => {
  const f = frame(page);
  await page.keyboard.press("Control+Shift+D");
  await expect(f.panes).toHaveCount(2);
  const input = f.inputOf(f.pane(await f.focusedPaneId()));
  await expect(input).toBeFocused();
  const handle = page.getByRole("separator", { name: "Resize panes side by side" });
  await handle.click();
  await expect(input).toBeFocused();
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("Emulation.setTouchEmulationEnabled", { enabled: true });
  const box = await handle.boundingBox();
  if (!box) throw new Error("Missing split handle");
  await cdp.send("Input.dispatchTouchEvent", {
    type: "touchStart",
    touchPoints: [{ x: box.x + box.width / 2, y: box.y + box.height / 2 }],
  });
  await cdp.send("Input.dispatchTouchEvent", { type: "touchCancel", touchPoints: [] });
  await expect(input).toBeFocused();
  await typeIn(page, "echo immediately");
  await expect(f.focusedScreen).toContainText("immediately");
  await handle.focus();
  await handle.press("ArrowRight");
  await expect(handle).toBeFocused();
});

test("releases each split after touch cancellation and keeps terminal input", async ({ page }) => {
  const f = frame(page);
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("Emulation.setTouchEmulationEnabled", { enabled: true });
  async function cancelSplit(key: string, name: string, dx: number, dy: number) {
    await page.keyboard.press(`Control+Shift+${key}`);
    const handle = page.getByRole("separator", { name });
    await expect(handle).toBeVisible();
    const input = f.inputOf(f.pane(await f.focusedPaneId()));
    await expect(input).toBeFocused();
    const start = await handle.boundingBox();
    if (!start) throw new Error("Missing split handle");
    const x = start.x + start.width / 2;
    const y = start.y + start.height / 2;
    const pointer = await handle.evaluateHandle((el) => {
      if (!(el instanceof HTMLElement)) throw new Error("Expected a split handle");
      let id = -1;
      el.addEventListener(
        "gotpointercapture",
        (event) => {
          id = event.pointerId;
        },
        { once: true },
      );
      return () => el.hasPointerCapture(id);
    });
    await cdp.send("Input.dispatchTouchEvent", { type: "touchStart", touchPoints: [{ x, y }] });
    await cdp.send("Input.dispatchTouchEvent", {
      type: "touchMove",
      touchPoints: [{ x: x + dx, y: y + dy }],
    });
    const captured = () => pointer.evaluate((check) => check());
    await expect.poll(captured).toBe(true);
    await cdp.send("Input.dispatchTouchEvent", { type: "touchCancel", touchPoints: [] });
    await expect.poll(captured).toBe(false);
    await pointer.dispose();
    await expect(input).toBeFocused();
    await typeIn(page, `echo cancelled-${key}`);
    await expect(f.focusedScreen).toContainText(`cancelled-${key}`);
    const after = await handle.boundingBox();
    if (!after) throw new Error("Missing split handle after cancel");
    await page.mouse.move(after.x + after.width / 2, after.y + after.height / 2);
    await page.mouse.down();
    await page.mouse.move(after.x + after.width / 2 - dx, after.y + after.height / 2 - dy);
    await page.mouse.up();
    await expect
      .poll(async () => (await handle.boundingBox())?.[dx ? "x" : "y"])
      .toBeCloseTo((dx ? after.x : after.y) - 42, 0);
  }
  await cancelSplit("D", "Resize panes side by side", 42, 0);
  await cancelSplit("E", "Resize panes top and bottom", 0, 42);
});

test("keeps a keyboard resize of the panes across a reload", async ({ page }) => {
  // Leave room for the real docked Inspector and the deliberate asymmetric split.
  await page.setViewportSize({ width: 1440, height: 900 });
  await page.keyboard.press("Control+Shift+D");
  await expect(panes(page)).toHaveCount(2);
  const separator = page.getByRole("separator", { name: "Resize panes side by side" });
  await expect(separator).toHaveAttribute("aria-valuenow", "50");
  await separator.focus();
  await page.keyboard.press("ArrowLeft");
  await page.keyboard.press("ArrowLeft");
  await expect(separator).toHaveAttribute("aria-valuenow", "40");
  await page.reload();
  await expect(panes(page)).toHaveCount(2);
  await expect(separator).toHaveAttribute("aria-valuenow", "40");
});

test("scrolls the strip sideways under a vertical wheel, and never the page", async ({ page }) => {
  // The narrowest window with a tab strip: the phone frame takes over below 760 px.
  await page.setViewportSize({ width: 760, height: 600 });
  for (let i = 0; i < 12; i += 1) {
    // oxlint-disable-next-line no-await-in-loop -- one tab after another
    await frame(page).newTab();
  }
  await expect(tabs(page)).toHaveCount(13);
  // The last tab opened is selected and in view.
  await expect(tabs(page).last()).toBeInViewport();
  await tabs(page).first().click();
  await expect(tabs(page).first()).toBeInViewport();
  const strip = frame(page).tabScroller;
  const before = await strip.evaluate((el) => el.scrollLeft);
  await strip.hover();
  await page.mouse.wheel(0, 300);
  await expect.poll(() => strip.evaluate((el) => el.scrollLeft)).toBeGreaterThan(before);
  expect(await frame(page).sideOverflow()).toBeLessThanOrEqual(0);
});

test("leaves plain Ctrl+K to the shell", async ({ page }) => {
  await page.keyboard.press("Control+K");
  await expect(dialogs(page).named()).toHaveCount(0);
});

test("opens a link only on Ctrl+click, and only http and https", async ({ page }) => {
  await typeIn(page, "echo docs https://example.com/docs file:///etc/passwd");
  const screen = screenOf(focusedPane(page));
  await expect(screen).toContainText("https://example.com/docs");
  const terminal = focusedPane(page).locator(".xterm");
  const opened = () => page.evaluate(() => window.tauminusOpenedLinks ?? []);
  // A point inside `text` on screen. xterm.js may split a word across spans
  // (a hovered link, a selection), so this walks the spans of the row.
  const pointAt = async (text: string) => {
    const row = screen.locator("> div", { hasText: text }).last();
    const spans = await row.locator("span").evaluateAll((nodes) =>
      nodes.map((node) => {
        const box = node.getBoundingClientRect();
        return {
          text: node.textContent ?? "",
          x: box.x,
          y: box.y,
          width: box.width,
          height: box.height,
        };
      }),
    );
    const line = spans.map((span) => span.text).join("");
    const at = line.indexOf(text);
    if (at < 0) throw new Error(`no ${text} on screen`);
    let start = 0;
    for (const span of spans) {
      if (at < start + span.text.length) {
        const cell = span.width / span.text.length;
        return { x: span.x + (at - start + 1.5) * cell, y: span.y + span.height / 2 };
      }
      start += span.text.length;
    }
    throw new Error(`no ${text} on screen`);
  };
  const { x, y } = await pointAt("example.com");

  // xterm finds links on hover; its title says how to open one.
  await page.mouse.move(x, y + 40);
  await page.mouse.move(x, y);
  await expect(terminal).toHaveAttribute("title", "Ctrl+click to open");

  // A plain click selects; it never opens a page.
  await page.mouse.click(x, y);
  expect(await opened()).toEqual([]);

  await page.mouse.move(x, y + 40);
  await page.mouse.move(x + 2, y);
  await expect(terminal).toHaveAttribute("title", "Ctrl+click to open");
  await page.keyboard.down("Control");
  await page.mouse.click(x + 2, y);
  await page.keyboard.up("Control");
  await expect.poll(opened).toEqual(["https://example.com/docs"]);

  // file: is not a link Tauminus offers to open.
  const passwd = await pointAt("passwd");
  await page.mouse.move(passwd.x, passwd.y);
  await page.keyboard.down("Control");
  await page.mouse.click(passwd.x, passwd.y);
  await page.keyboard.up("Control");
  expect(await opened()).toEqual(["https://example.com/docs"]);
});

test("takes text from an input method, as Telex sends it", async ({ page }) => {
  // An IME such as ibus-unikey composes "tiếng" from "tieesng": the page
  // sees a composition, then the committed text once.
  await page.keyboard.type("echo ");
  const cdp = await page.context().newCDPSession(page);
  for (const step of ["t", "ti", "tie", "tiê", "tiế", "tiến", "tiếng"]) {
    // oxlint-disable-next-line no-await-in-loop -- composition steps arrive in order
    await cdp.send("Input.imeSetComposition", {
      text: step,
      selectionStart: step.length,
      selectionEnd: step.length,
    });
  }
  await cdp.send("Input.insertText", { text: "tiếng" });
  // A person types the next key after the committed word is on screen;
  // xterm.js settles a composition on a timer that must run first.
  const prompt = screenOf(focusedPane(page)).locator("> div").first();
  await expect(prompt).toContainText("echo tiếng");
  await page.keyboard.type(" ");
  for (const step of ["V", "Vi", "Việ", "Việt"]) {
    // oxlint-disable-next-line no-await-in-loop -- composition steps arrive in order
    await cdp.send("Input.imeSetComposition", {
      text: step,
      selectionStart: step.length,
      selectionEnd: step.length,
    });
  }
  await cdp.send("Input.insertText", { text: "Việt" });
  await expect(prompt).toContainText("echo tiếng Việt");
  await page.keyboard.press("Enter");
  const rows = screenOf(focusedPane(page)).locator("> div");
  // The echo prints the text once: nothing doubled, nothing lost.
  await expect(rows.nth(1)).toHaveText(/^tiếng Việt\s*$/);
});

test("takes text from IBus on WebKitGTK, which never starts a composition", async ({ page }) => {
  await page.keyboard.type("echo ");
  // What WebKitGTK sends for ibus-unikey typing "tieesng Vieejt", all
  // inside the keydown: keydown 229, beforeinput and input of type
  // insertFromComposition, compositionend. No compositionstart.
  const commit = (word: string) =>
    page.evaluate((text) => {
      const textarea = document.querySelector<HTMLTextAreaElement>(
        'section[data-focused="true"] textarea',
      );
      if (!textarea) throw new Error("no terminal textarea");
      // Chromium blanks input types it does not implement; WebKit sends this one.
      const composed = (type: string) => {
        const event = new InputEvent(type, { data: text, bubbles: true });
        Object.defineProperty(event, "inputType", { value: "insertFromComposition" });
        return event;
      };
      const keydown = new KeyboardEvent("keydown", { key: "Unidentified", bubbles: true });
      Object.defineProperty(keydown, "keyCode", { value: 229 });
      textarea.dispatchEvent(keydown);
      textarea.dispatchEvent(composed("beforeinput"));
      textarea.value += text;
      textarea.dispatchEvent(composed("input"));
      textarea.dispatchEvent(new CompositionEvent("compositionend", { data: text, bubbles: true }));
    }, word);
  const rows = screenOf(focusedPane(page)).locator("> div");
  const prompt = rows.first();
  await expect(prompt).toContainText("echo");
  await commit("tiếng ");
  await expect(prompt).toContainText("echo tiếng");
  await commit("Việt");
  await expect(prompt).toContainText("echo tiếng Việt");
  await page.keyboard.press("Enter");
  await expect(rows.nth(1)).toHaveText(/^tiếng Việt\s*$/);
});

test("keeps spaces in the input textarea, so WebKit never commits them as U+00A0", async ({
  page,
}) => {
  const whiteSpace = await page
    .locator('section[data-focused="true"] textarea')
    .evaluate((textarea) => getComputedStyle(textarea).whiteSpace);
  expect(whiteSpace).toBe("pre");
});
