// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type Page, expect } from "@playwright/test";

import type { Seed } from "../../src/ipc/fake-seed.ts";
import { frame, palette } from "../pages/index.ts";
import { GROUPS, LOCAL_ONLY, TEN_HOSTS } from "./data.ts";

/**
 * A named starting state. `seed` fills the in-memory hosts and projects
 * before the app loads; `setup` then drives the app with the page objects to
 * a state no seed can express (open panes, collapsed groups); `check` asserts
 * the state is there. The names mirror the reference's DEMOS list
 * (src/routes/index.tsx line 71) where the app has the matching feature.
 */
export interface Scenario {
  readonly label: string;
  readonly seed?: Seed;
  readonly setup?: (page: Page) => Promise<void>;
  readonly check: (page: Page) => Promise<void>;
}

/** The sidebar's group headers of the reference's four groups, each a button that carries `aria-expanded`. */
const groupHeaders = (page: Page) =>
  frame(page).sidebar.getByRole("button", {
    name: new RegExp(`^(${GROUPS.map((group) => group.name).join("|")})$`, "u"),
  });

/**
 * Runs `look` with the sidebar showing. A narrow window shows it as a sheet,
 * which is opened for the look and closed after, so the scenario leaves the
 * window as it found it.
 */
async function withSidebar(page: Page, look: () => Promise<void>): Promise<void> {
  const sheet = !(await frame(page).sidebar.isVisible());
  if (sheet) await frame(page).sidebarToggle.click();
  await expect(frame(page).sidebar).toBeVisible();
  await look();
  if (sheet) {
    await frame(page).closeSheet(frame(page).sidebarSheet).click();
    await expect(frame(page).sidebarSheet).toHaveCount(0);
    await expect(frame(page).terminalInput.first()).toBeFocused();
  }
}

/** Every scenario, in the order the README lists them. */
export const SCENARIO_NAMES = [
  "first-launch",
  "local-only",
  "ten-hosts",
  "tree-collapsed",
  "many-panes",
] as const;
export type ScenarioName = (typeof SCENARIO_NAMES)[number];

export const SCENARIOS: Record<ScenarioName, Scenario> = {
  "first-launch": {
    label: "First launch: nothing saved, This computer only",
    check: async (page) => {
      await withSidebar(page, async () => {
        await expect(
          frame(page).sidebar.getByRole("button", { name: /^Import \d+ hosts/ }),
        ).toBeVisible();
      });
      await expect(frame(page).tabs).toHaveCount(1);
      await expect(frame(page).statusBar).toContainText("Local shell");
    },
  },
  "local-only": {
    label: "This computer only: no saved hosts, a Windows home folder",
    seed: LOCAL_ONLY,
    check: async (page) => {
      await withSidebar(page, async () => {
        await expect(groupHeaders(page)).toHaveCount(0);
      });
      await expect(frame(page).statusBar).toContainText("Local shell");
    },
  },
  "ten-hosts": {
    label: "Ten hosts: This computer and the reference's nine saved hosts in four groups",
    seed: TEN_HOSTS,
    check: async (page) => {
      await withSidebar(page, async () => {
        await expect(groupHeaders(page)).toHaveCount(4);
        await expect(frame(page).sidebar.getByRole("button", { name: /^dev-box / })).toBeVisible();
        await expect(frame(page).sidebar.getByRole("button", { name: /^staging / })).toBeVisible();
      });
    },
  },
  "tree-collapsed": {
    label: "Tree collapsed: the ten hosts with every group closed",
    seed: TEN_HOSTS,
    setup: async (page) => {
      await withSidebar(page, async () => {
        for (const header of await groupHeaders(page).all()) {
          // oxlint-disable-next-line no-await-in-loop -- one click at a time keeps the list stable
          if ((await header.getAttribute("aria-expanded")) === "true") await header.click();
        }
      });
    },
    check: async (page) => {
      await withSidebar(page, async () => {
        await expect(groupHeaders(page)).toHaveCount(4);
        for (const header of await groupHeaders(page).all()) {
          // oxlint-disable-next-line no-await-in-loop -- few headers
          await expect(header).toHaveAttribute("aria-expanded", "false");
        }
        await expect(frame(page).sidebar.getByRole("button", { name: /^dev-box / })).toHaveCount(0);
      });
    },
  },
  "many-panes": {
    label: "Many panes: four panes in one tab",
    setup: async (page) => {
      for (let count = 2; count <= 4; count += 1) {
        // oxlint-disable-next-line no-await-in-loop -- each split waits for the last
        await palette(page).run("Split pane right", { focused: true });
        // oxlint-disable-next-line no-await-in-loop -- each split waits for the last
        await expect(frame(page).panes).toHaveCount(count);
      }
    },
    check: async (page) => {
      await expect(frame(page).panes).toHaveCount(4);
      await expect(frame(page).tabs).toHaveCount(1);
    },
  },
};

/**
 * Opens the app in a scenario's state. The seed goes in through an init
 * script, so it is there before the first line of the app runs.
 */
export async function bootScenario(page: Page, name: ScenarioName): Promise<void> {
  const scenario = SCENARIOS[name];
  if (scenario.seed) {
    await page.addInitScript((seed) => {
      window.tauminusSeed = seed;
    }, scenario.seed);
  }
  await page.goto("/");
  await frame(page).ready();
  await scenario.setup?.(page);
  await scenario.check(page);
}
