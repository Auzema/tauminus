// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// M2 exit gate (#122): the real UI over e2e adapters. Reload destroys the
// application and recreates it from its saved fake backend, not from carried DOM.
// tests/demo_m2_restart.rs separately checks real state.db + projects.json.
import { expect, test, type Page } from "@playwright/test";
import type { WorkspaceSpec } from "../src/ipc/workspaces.ts";
import { frame } from "./pages/index.ts";

// The Inspector docks beside the demo; retain room for its deliberate 40/60 split.
test.use({ viewport: { width: 1440, height: 900 } });

const shortcut = process.platform === "darwin" ? "Meta" : "Control";
const seed = {
  groups: [],
  hosts: [],
  projects: [{ host: null, path: "/work/second", name: "Second project" }],
  folders: [{ host: null, path: "/work/demo" }],
};

async function noLegacyWorkspace(page: Page): Promise<void> {
  expect(
    await page.evaluate(() => [
      localStorage.getItem("tauminus.workspaces"),
      sessionStorage.getItem("tauminus.workspaces"),
    ]),
  ).toEqual([null, null]);
}

function isWorkspace(value: unknown): value is WorkspaceSpec {
  if (typeof value !== "object" || value === null || !("tabs" in value) || !("activeTab" in value))
    return false;
  return (
    Array.isArray(value.tabs) &&
    (value.activeTab === null || typeof value.activeTab === "string") &&
    value.tabs.every(
      (tab: unknown) =>
        typeof tab === "object" &&
        tab !== null &&
        "id" in tab &&
        typeof tab.id === "string" &&
        "title" in tab &&
        typeof tab.title === "string" &&
        "projectId" in tab &&
        typeof tab.projectId === "string" &&
        "tree" in tab &&
        typeof tab.tree === "object" &&
        tab.tree !== null,
    )
  );
}

function logical(saved: WorkspaceSpec | null) {
  // Hydration deliberately creates new runtime IDs, those of the panes' sessions
  // too; compare the stored launch data and map selection through distinct
  // titles, never rewrite a fixture.
  const tabs: unknown = JSON.parse(
    JSON.stringify(saved?.tabs.map(({ id: _id, ...tab }) => tab) ?? [], (key, value: unknown) =>
      key === "session" ? undefined : value,
    ),
  );
  return {
    tabs,
    active: saved?.tabs.find((tab) => tab.id === saved.activeTab)?.title,
    selections: saved?.selections?.map((choice) => ({
      projectId: choice.projectId,
      title: saved.tabs.find((tab) => tab.id === choice.tabId)?.title,
    })),
  };
}

async function savedWorkspace(page: Page): Promise<WorkspaceSpec | null> {
  const value: unknown = await page.evaluate(() => {
    const raw = sessionStorage.getItem("e2e.tauminus.workspace");
    return raw ? JSON.parse(raw) : null;
  });
  if (value === null) return null;
  if (!isWorkspace(value)) throw new Error("The saved fake workspace is malformed");
  return value;
}

async function renameTab(page: Page, index: number, name: string): Promise<void> {
  await frame(page).tabs.nth(index).dblclick();
  const field = page.getByRole("textbox", { name: "Tab name" });
  await field.fill(name);
  await field.press("Enter");
  await expect(frame(page).tabs.nth(index)).toHaveAccessibleName(name);
}

test("M2 demo: add, split, maximise, flyout, reorder and restart", async ({ page }) => {
  await page.addInitScript((initial) => {
    window.tauminusSeed = initial;
  }, seed);
  await page.goto("/");
  const f = frame(page);
  await f.ready();
  await noLegacyWorkspace(page);

  await test.step("add a local project without opening a shell", async () => {
    await f
      .host("This computer")
      .getByRole("button", { name: "Add project on This computer" })
      .click();
    const dialog = page.getByRole("dialog", { name: "Add project" });
    await dialog.getByRole("textbox", { name: "Folder" }).fill("/work/demo");
    await dialog.getByRole("textbox", { name: "Name" }).fill("M2 demo");
    await dialog.getByRole("button", { name: "Add project", exact: true }).click();
    await expect(dialog).toHaveCount(0);
    await expect(f.host("This computer")).toHaveAttribute("aria-expanded", "true");
    await expect(f.project("M2 demo")).toHaveAttribute("aria-selected", "true");
    await expect(f.tabs).toHaveCount(0);
  });

  const separator = page.getByRole("separator", { name: "Resize panes side by side" });
  await test.step("open two shell tabs, split and preserve a non-default ratio", async () => {
    await page
      .getByRole("region", { name: "No open tabs in M2 demo" })
      .getByRole("button", { name: "Open terminal", exact: true })
      .click();
    await renameTab(page, 0, "Build");
    await f.newTab();
    await renameTab(page, 1, "Review");
    await expect(f.tabs).toHaveCount(2);
    await f.tabs.nth(0).click();
    await page.keyboard.press(`${shortcut}+Shift+D`);
    await expect(f.panes).toHaveCount(2);
    await separator.focus();
    await page.keyboard.press("ArrowLeft");
    await page.keyboard.press("ArrowLeft");
    await expect(separator).toHaveAttribute("aria-valuenow", "40");
    await f.focusedPane.click();
    await f.inputOf(f.focusedPane).focus();
    await page.keyboard.type("echo m2-session-survives-collapse");
    await page.keyboard.press("Enter");
    await expect(f.focusedScreen).toContainText("m2-session-survives-collapse");
    await f.tabList.getByRole("button", { name: "More actions for Build" }).click();
    await page.getByRole("menuitem", { name: /Maximize Pane/u }).click();
    await expect(f.panes.and(page.locator(":not([inert])"))).toHaveCount(1);
    await expect(f.panes).toHaveCount(2);
    await f.tabList.getByRole("button", { name: "More actions for Build" }).click();
    await page.getByRole("menuitem", { name: /Restore Panes/u }).click();
    await expect(separator).toHaveAttribute("aria-valuenow", "40");
    await expect(f.focusedScreen).toContainText("m2-session-survives-collapse");
  });

  await test.step("select the first tab through the rail flyout", async () => {
    await f.tabs.nth(1).click();
    await expect(f.tabs.nth(1)).toHaveAttribute("aria-selected", "true");
    await page.keyboard.press(`${shortcut}+Shift+H`);
    await expect(f.rail).toBeVisible();
    await f.railHost("This computer").click();
    const flyout = f.flyout("This computer");
    await expect(flyout).toBeVisible();
    await flyout.locator(".tm-flyout-tab").filter({ hasText: "Build" }).click();
    await expect(flyout).toHaveCount(0);
    await expect(f.tabs.nth(0)).toHaveAttribute("aria-selected", "true");
    await expect(f.panes).toHaveCount(2);
    await expect(f.focusedScreen).toContainText("m2-session-survives-collapse");
    // Build is deliberately not the last restored tab: ignoring activeTab must fail.
    await page.keyboard.press(`${shortcut}+Shift+H`);
    await expect(f.sidebar).toBeVisible();
  });

  const projectRows = f.hostTree.locator('[aria-level="2"]');
  const projectOrder = () =>
    projectRows.evaluateAll((rows) => rows.map((row) => row.getAttribute("aria-label")));
  await test.step("Alt+Down reorders projects without moving their tabs", async () => {
    await expect.poll(projectOrder).toEqual(["Home", "Second project", "M2 demo"]);
    await f.project("Second project").focus();
    await page.keyboard.press("Alt+ArrowDown");
    await expect.poll(projectOrder).toEqual(["Home", "M2 demo", "Second project"]);
    await f.project("Second project").click();
    await expect(f.tabs).toHaveCount(0);
    await f.project("M2 demo").click();
    await expect(f.tabs.nth(0)).toHaveAttribute("aria-selected", "true");
    await expect(separator).toHaveAttribute("aria-valuenow", "40");
  });

  // Keep a non-default tree branch state, and compare identities as well as names.
  await f.project("M2 demo").getByRole("button", { name: "Show tabs in M2 demo" }).click();
  await expect(f.project("M2 demo")).toHaveAttribute("aria-expanded", "true");
  const ids = await f.tabs.evaluateAll((tabs) =>
    tabs.map((tab) => tab.getAttribute("data-tab-id")),
  );
  expect(ids.every((id) => id !== null)).toBe(true);
  expect(new Set(ids).size).toBe(2);
  const [buildId, reviewId] = ids;
  const treeSnapshot = () =>
    f.hostTree.getByRole("treeitem").evaluateAll((rows) =>
      rows.map((row) => ({
        name: row.getAttribute("aria-label"),
        level: row.getAttribute("aria-level"),
        expanded: row.getAttribute("aria-expanded"),
        selected: row.getAttribute("aria-selected"),
      })),
    );
  // Poll the saved backend, never inject topology or wait an arbitrary time.
  await expect
    .poll(async () => {
      const saved = await savedWorkspace(page);
      const tabs = saved?.tabs.filter((tab) => ids.includes(tab.id));
      const split = tabs?.find((tab) => tab.id === buildId);
      return {
        ids: tabs?.map((tab) => tab.id),
        names: tabs?.map((tab) => tab.title),
        active: saved?.activeTab,
        direction: split?.tree.kind === "split" ? split.tree.direction : undefined,
        sizes: split?.tree.kind === "split" ? split.tree.sizes : undefined,
        children: split?.tree.kind === "split" ? split.tree.children.length : undefined,
      };
    })
    .toEqual({
      ids: [buildId, reviewId],
      names: ["Build", "Review"],
      active: buildId,
      direction: "row",
      sizes: [50, 50],
      children: 2,
    });
  const before = logical(await savedWorkspace(page));
  const treeBefore = await treeSnapshot();
  await noLegacyWorkspace(page);
  await page.reload();
  await f.ready();
  await expect.poll(treeSnapshot).toEqual(treeBefore);
  await expect(f.project("M2 demo")).toHaveAttribute("aria-selected", "true");
  await expect(f.tabs).toHaveCount(2);
  await expect(f.tabs.nth(0)).toHaveAccessibleName("Build");
  await expect(f.tabs.nth(1)).toHaveAccessibleName("Review");
  await expect(f.tabs.nth(0)).toHaveAttribute("aria-selected", "true");
  await expect(f.panes).toHaveCount(2);
  await expect(separator).toHaveAttribute("aria-valuenow", "40");
  expect((await f.screens.allTextContents()).join("\n")).not.toContain(
    "m2-session-survives-collapse",
  );
  await expect.poll(async () => logical(await savedWorkspace(page))).toEqual(before);
  await noLegacyWorkspace(page);
});
