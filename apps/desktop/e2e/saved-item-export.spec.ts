// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { readFile } from "node:fs/promises";
import { expect, test, type Locator, type Page } from "@playwright/test";
import { frame, palette, settings } from "./pages/index.ts";

async function download(page: Page, button: Locator, filename: string): Promise<unknown> {
  const next = page.waitForEvent("download");
  await button.click();
  const file = await next;
  expect(file.suggestedFilename()).toBe(filename);
  return JSON.parse(await readFile(await file.path(), "utf8"));
}

async function exportsInSettings(page: Page) {
  await settings(page).openFromAppMenu();
  await settings(page).group("Workspace & navigation");
  return settings(page).dialog.getByRole("region", { name: "Export saved items" });
}

test("a snippet download includes command text only for the selected, explicitly reviewed item", async ({
  page,
}) => {
  await page.goto("/", { waitUntil: "domcontentloaded" });
  await palette(page).runFromHeader("Snippets");
  const tools = page.getByRole("dialog", { name: "Host tools" });
  const panel = tools.getByRole("tabpanel", { name: "Snippets" });
  async function add(name: string, body: string) {
    await panel.getByRole("button", { name: "New snippet" }).click();
    const form = panel.getByRole("form", { name: "New snippet" });
    await form.getByLabel("Name", { exact: true }).fill(name);
    await form.getByLabel("Folder").fill("Operations");
    await form.getByLabel("Description").fill("private-description");
    await form.getByLabel("Command").fill(body);
    await form.getByRole("button", { name: "Save" }).click();
    await expect(form).toHaveCount(0);
  }
  const body = "echo fixture-literal {{argument:fixture-default}}";
  await add("One", body);
  await add("Two", "echo unselected-fixture");
  await tools.getByRole("button", { name: "Close", exact: true }).click();
  const section = await exportsInSettings(page);
  await section.getByLabel("Export category").selectOption("snippet");
  await expect(section.getByRole("button", { name: "Download snippet" })).toHaveCount(0);
  const select = section.getByLabel("Saved snippet");
  await select.selectOption({ label: "Operations / One" });
  const include = section.getByLabel("Include command text and defaults");
  const button = section.getByRole("button", { name: "Download snippet" });
  await expect(include).not.toBeChecked();
  await expect(section.getByText(body, { exact: true })).toHaveCount(0);
  const meta = { name: "One", folder: "Operations" };
  expect(await download(page, button, "tauminus-snippet.json")).toEqual({
    version: 1,
    snippet: meta,
  });
  await include.check();
  await expect(section.getByText(body, { exact: true })).toBeVisible();
  expect(await download(page, button, "tauminus-snippet.json")).toEqual({
    version: 1,
    snippet: { ...meta, body },
  });
  await select.selectOption({ label: "Operations / Two" });
  await expect(include).not.toBeChecked();
  expect(await download(page, button, "tauminus-snippet.json")).toEqual({
    version: 1,
    snippet: { name: "Two", folder: "Operations" },
  });
});

test("exports a chosen saved workspace layout without restoring its private sessions", async ({
  page,
}) => {
  await page.addInitScript(() => {
    const tree = {
      kind: "split",
      direction: "row",
      sizes: [0.4, 0.6],
      children: [
        {
          kind: "pane",
          launch: {
            kind: "host",
            hostId: "build-host",
            transport: "ssh",
            folder: "/private/checkout",
          },
        },
        {
          kind: "pane",
          launch: {
            kind: "session",
            hostId: "agent-host",
            instance: "private-core",
            runtimeId: "private-runtime",
            witness: 1234,
            conversation: { cli: "codex", id: "private-conversation", hostId: "agent-host" },
          },
        },
      ],
    };
    const tab = {
      id: "private-tab-id",
      title: "private tab title",
      projectId: "build-project",
      hostId: "build-host",
      kind: "terminal",
      folder: "/private/project",
      tree,
    };
    const workspace = { activeTab: tab.id, tabs: [tab] };
    sessionStorage.setItem(
      "e2e.tauminus.workspace.named",
      JSON.stringify([
        { id: "alpha", name: "Build layout", workspace },
        { id: "other", name: "Other layout", workspace: { tabs: [], activeTab: null } },
        { id: "invalid", name: "Unreadable layout", workspace: { tabs: [tab, tab] } },
      ]),
    );
  });
  await page.goto("/", { waitUntil: "domcontentloaded" });
  const tabs = frame(page).tabs;
  await expect(tabs).toHaveCount(1);
  const openTab = await tabs.first().innerText();
  const section = await exportsInSettings(page);
  await section.getByLabel("Export category").selectOption("workspace");
  const pick = section.getByLabel("Saved workspace");
  await pick.selectOption("alpha");
  const button = section.getByRole("button", { name: "Download workspace" });
  const include = section.getByLabel("Include saved host and project IDs");
  await expect(include).not.toBeChecked();
  const layout = {
    kind: "split",
    direction: "row",
    sizes: [0.4, 0.6],
    children: [
      { kind: "pane", launch: "host" },
      { kind: "pane", launch: "session" },
    ],
  };
  expect(await download(page, button, "tauminus-workspace.json")).toEqual({
    version: 1,
    workspace: {
      name: "Build layout",
      activeTabIndex: 0,
      tabs: [{ kind: "terminal", tree: layout }],
    },
  });
  await include.check();
  expect(await download(page, button, "tauminus-workspace.json")).toEqual({
    version: 1,
    workspace: {
      name: "Build layout",
      activeTabIndex: 0,
      tabs: [
        {
          kind: "terminal",
          hostId: "build-host",
          projectId: "build-project",
          tree: {
            ...layout,
            children: [
              { kind: "pane", launch: "host", hostId: "build-host" },
              { kind: "pane", launch: "session", hostId: "agent-host" },
            ],
          },
        },
      ],
    },
  });
  await pick.selectOption("other");
  await expect(include).not.toBeChecked();
  expect(await download(page, button, "tauminus-workspace.json")).toEqual({
    version: 1,
    workspace: { name: "Other layout", activeTabIndex: null, tabs: [] },
  });
  await pick.selectOption("invalid");
  await expect(section.getByRole("alert")).toContainText(
    "Could not read the complete saved layout",
  );
  await expect(button).toHaveCount(0);
  await settings(page).dialog.getByRole("button", { name: "Close", exact: true }).click();
  await expect(tabs).toHaveCount(1);
  await expect(tabs.first()).toHaveText(openTab);
});
