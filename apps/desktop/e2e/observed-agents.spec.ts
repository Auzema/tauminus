// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Agent runs found in ordinary terminals (#1048, ADR 0051), driven through the
// e2e build's fake observed source beside a managed session: each run shows
// once, the tab keeps its focused pane's icon and its user-given name, and an
// attention mark focuses the right pane or offers a choice.
// Each width of 320, 390, 680 and 820 px is checked in light and dark;
// TAUMINUS_SCREENS=<dir> also writes their PNGs.

import { type Page, expect, test } from "@playwright/test";

import { LOCAL_ONLY } from "./fixtures/index.ts";
import { frame, palette } from "./pages/index.ts";

const OUT = process.env["TAUMINUS_SCREENS"];
const WIDTHS = [320, 390, 680, 820] as const;

interface Row {
  observationId: string;
  sessionId: string;
  cliId: string;
  activity: "unknown" | "working" | "needsInput";
  inputKind?: "question" | "permission" | null;
  stale?: boolean;
  revision?: number;
}

/** Puts observed runs into the fake source, as the #1047 store would publish them. */
async function put(page: Page, rows: readonly Row[]): Promise<void> {
  await page.evaluate((list) => {
    for (const row of list)
      window.tauminusObserved!.source.put({
        generation: 1,
        result: null,
        source: null,
        inputKind: null,
        stale: false,
        revision: 1,
        ...row,
      });
  }, rows);
}

async function remove(page: Page, observationId: string): Promise<void> {
  await page.evaluate((id) => window.tauminusObserved!.source.remove(id), observationId);
}

/** The sessions of the first tab's pane and the second tab's three panes, which `boot` waited for. */
function started(tabs: (string | null)[][]) {
  const [background, first, second, third] = [tabs[0]?.[0], ...(tabs[1] ?? [])];
  if (background == null || first == null || second == null || third == null)
    throw new Error("a pane has no session");
  return { background, panes: { first, second, third } };
}

async function paneSessions(page: Page): Promise<(string | null)[][]> {
  return page.evaluate(() => window.tauminusObserved!.paneSessions());
}

/**
 * This computer with a managed Codex session in the Agents list, a first
 * tab the user named "build shell" and a second tab of three panes, all
 * started. The second tab is shown, its first pane focused.
 */
async function boot(page: Page, colorScheme: "dark" | "light") {
  await page.emulateMedia({ colorScheme });
  await page.setViewportSize({ width: 1200, height: 760 });
  await page.addInitScript(
    ({ name, seed }) => {
      localStorage.setItem("tauminus.theme", name);
      window.tauminusSeed = {
        ...seed,
        agentSessions: [
          {
            key: { hostId: null, instance: "e2e", runtimeId: "release-notes" },
            cli: "codex",
            projectId: null,
            activity: "working",
            result: null,
          },
        ],
      };
    },
    { name: colorScheme, seed: LOCAL_ONLY },
  );
  await page.goto("/");
  const f = frame(page);
  await f.ready();
  await expect.poll(() => page.evaluate(() => window.tauminusObserved !== undefined)).toBe(true);
  const first = f.tabs.first();
  await first.focus();
  await page.keyboard.press("F2");
  await page.keyboard.press("ControlOrMeta+A");
  await page.keyboard.type("build shell");
  await page.keyboard.press("Enter");
  await expect(f.tab({ name: "build shell", exact: true })).toBeVisible();
  await f.newTab();
  await f.ready();
  await palette(page).run("Split pane right", { focused: true });
  await expect(f.panes).toHaveCount(2);
  await palette(page).run("Split pane down", { focused: true });
  await expect(f.panes).toHaveCount(3);
  await expect
    .poll(async () => (await paneSessions(page)).flat().every((id) => id !== null))
    .toBe(true);
  // The first pane of the second tab.
  await f.panes.first().click();
  return { f, ...started(await paneSessions(page)) };
}

const agents = (page: Page) => page.getByRole("region", { name: "Agents" });

test("shows each run once beside a managed session and focuses the right pane by keyboard", async ({
  page,
}) => {
  const { f, background, panes } = await boot(page, "dark");
  const focusedBefore = await f.focusedPaneId();
  await put(page, [
    { observationId: "bg", sessionId: background, cliId: "claude-code", activity: "unknown" },
    { observationId: "p1", sessionId: panes.first, cliId: "codex", activity: "unknown" },
    { observationId: "p2", sessionId: panes.second, cliId: "codex", activity: "unknown" },
  ]);
  const region = agents(page);
  // The managed row keeps its actions; each observed run is one row, panes apart.
  await expect(region.getByRole("button", { name: "Actions for Codex", exact: true })).toHaveCount(
    1,
  );
  const observedRows = region.getByRole("button", { name: /found in terminal/ });
  await expect(observedRows).toHaveCount(3);
  await expect(
    region.getByRole("button", {
      name: "build shell. Claude Code, found in terminal. Unknown",
      exact: true,
    }),
  ).toBeVisible();
  await expect(
    region.getByRole("button", { name: /, pane 1\. Codex, found in terminal/ }),
  ).toBeVisible();
  await expect(
    region.getByRole("button", { name: /, pane 2\. Codex, found in terminal/ }),
  ).toBeVisible();
  await expect(region.getByRole("button", { name: /^Actions for build shell/ })).toHaveCount(0);
  // The background tab carries its run's status and keeps the name the user gave it.
  const backgroundTab = f.tab({ name: "build shell", exact: true });
  await expect(backgroundTab).toHaveAccessibleDescription(/Unknown/);

  // Attention in another pane: offered, never taken.
  await put(page, [
    {
      observationId: "p2",
      sessionId: panes.second,
      cliId: "codex",
      activity: "needsInput",
      inputKind: "question",
      revision: 2,
    },
  ]);
  const go = f.tabList.getByRole("button", {
    name: "Go to Codex in pane 2: Needs input: question",
    exact: true,
  });
  await expect(go).toBeVisible();
  expect(await f.focusedPaneId()).toBe(focusedBefore);
  await go.focus();
  await page.keyboard.press("Enter");
  await expect.poll(() => f.focusedPaneId()).not.toBe(focusedBefore);
  await expect(go).toHaveCount(0);

  // Two panes waiting: a chooser, keyboard only. One run exits while it is open.
  await f.panes.first().click();
  await put(page, [
    { observationId: "p3", sessionId: panes.third, cliId: "claude-code", activity: "needsInput" },
  ]);
  const choose = f.tabList.getByRole("button", { name: "2 agents in other panes need input" });
  await choose.focus();
  await page.keyboard.press("Enter");
  const menu = page.getByRole("menu", { name: /^Agents that need input in/ });
  await expect(menu.getByRole("menuitem")).toHaveCount(2);
  await remove(page, "p2");
  await expect(menu.getByRole("menuitem")).toHaveCount(1);
  await expect(menu.getByRole("menuitem")).toHaveAccessibleName(
    "Claude Code in pane 3: Needs input",
  );
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Enter");
  await expect(menu).toHaveCount(0);
  const third = await page.locator("section[data-pane-id]").nth(2).getAttribute("data-pane-id");
  await expect.poll(() => f.focusedPaneId()).toBe(third);

  // An observed row by keyboard: Enter shows its background tab and focuses its pane.
  const row = region.getByRole("button", { name: /^build shell\. Claude Code/ });
  await row.focus();
  await page.keyboard.press("Shift+F10");
  await expect(page.getByRole("menu")).toHaveCount(0);
  await page.keyboard.press("Enter");
  await expect(backgroundTab).toHaveAttribute("aria-selected", "true");
  await expect(f.terminalInput.first()).toBeFocused();
});

/** Writes `name`.png when TAUMINUS_SCREENS names a folder. */
async function shot(page: Page, name: string): Promise<void> {
  if (OUT) await page.screenshot({ animations: "disabled", path: `${OUT}/${name}.png` });
}

/** Checks one width and writes its screenshots: the terminal and Agents screens, or the strip and the list. */
async function shoot(
  page: Page,
  f: ReturnType<typeof frame>,
  width: number,
  colorScheme: "dark" | "light",
): Promise<void> {
  await page.setViewportSize({ width, height: 760 });
  const phone = page.getByRole("navigation", { name: "Workspace views" });
  if (width < 760) {
    // The phone frame has no tab strip; its Agents screen lists every run.
    await expect(phone).toBeVisible();
    await shot(page, `observed-terminal-${width}-${colorScheme}`);
    await phone.getByRole("button", { name: /^Agents/ }).click();
    await expect(page.getByRole("button", { name: /found in terminal/ })).toHaveCount(4);
    await expect(page.getByRole("button", { name: "Actions for Codex", exact: true })).toHaveCount(
      1,
    );
    expect(await f.sideOverflow()).toBe(0);
    await shot(page, `observed-agents-${width}-${colorScheme}`);
    if (width === 390) {
      // A tap focuses its pane and puts the Agents screen away for the terminal.
      await page
        .getByRole("button", { name: /^build shell\. Claude Code, found in terminal/ })
        .click();
      await expect(page.getByRole("button", { name: /found in terminal/ })).toHaveCount(0);
      await expect(f.terminalInput.first()).toBeFocused();
      return;
    }
    await phone.getByRole("button", { name: /^Terminal/ }).click();
    return;
  }
  await expect(phone).toHaveCount(0);
  // The tab strip with its attention mark; the stale pane calls for no one.
  await expect(
    f.tabList.getByRole("button", {
      name: "Go to Codex in pane 2: Needs input: permission",
      exact: true,
    }),
  ).toBeVisible();
  expect(await f.sideOverflow()).toBe(0);
  await shot(page, `observed-tabs-${width}-${colorScheme}`);
  // The Agents list, in a sheet where the window is too narrow for the sidebar.
  const sheet = !(await f.sidebar.isVisible());
  if (sheet) await f.sidebarToggle.click();
  await expect(agents(page).getByRole("button", { name: /found in terminal/ })).toHaveCount(4);
  await shot(page, `observed-agents-${width}-${colorScheme}`);
  if (sheet) {
    await f.sidebarToggle.click();
    await expect(f.sidebarSheet).toHaveCount(0);
  }
}

for (const colorScheme of ["light", "dark"] as const) {
  test(`observed and managed runs at narrow widths in ${colorScheme}`, async ({ page }) => {
    const { f, background, panes } = await boot(page, colorScheme);
    await put(page, [
      { observationId: "bg", sessionId: background, cliId: "claude-code", activity: "unknown" },
      { observationId: "p1", sessionId: panes.first, cliId: "codex", activity: "working" },
      {
        observationId: "p2",
        sessionId: panes.second,
        cliId: "codex",
        activity: "needsInput",
        inputKind: "permission",
      },
      {
        observationId: "p3",
        sessionId: panes.third,
        cliId: "claude-code",
        activity: "needsInput",
        stale: true,
      },
    ]);
    for (const width of WIDTHS) {
      // oxlint-disable-next-line no-await-in-loop -- one width at a time
      await shoot(page, f, width, colorScheme);
    }
  });
}
