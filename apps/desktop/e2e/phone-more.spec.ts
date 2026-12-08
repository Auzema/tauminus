// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Page } from "@playwright/test";
import { frame, palette, settings } from "./pages/index.ts";

const phone = { width: 390, height: 844 };
const nav = (page: Page) => page.getByRole("navigation", { name: "Workspace views" });
async function more(page: Page) {
  await page.setViewportSize(phone);
  await nav(page).getByRole("button", { name: "More" }).click();
  return page.getByRole("main", { name: "More" });
}

test("orders the two More groups and opens each destination from the keyboard", async ({
  page,
}) => {
  await page.goto("/", { waitUntil: "domcontentloaded" });
  const list = await more(page);
  const project = list.getByRole("region", { name: "Home on This computer" });
  const app = list.getByRole("region", { name: "App", exact: true });
  const projectLabels = ["Files", "Changes", "Ports", "Transfers", "Preview"];
  await expect(project.getByRole("button")).toHaveText(projectLabels);
  await expect(app.getByRole("button")).toHaveText([
    "Host tools",
    "Settings",
    "Session sharing",
    "Start",
  ]);
  await expect(app.getByRole("button", { name: "Session sharing" })).toBeDisabled();
  await expect(app.getByRole("button", { name: "Session sharing" })).toHaveAccessibleDescription(
    "Sharing needs a relay, which this build does not have",
  );
  await expect(
    list.getByText(
      "The phone resumes sessions that run on your computer or your hosts. It has no shell of its own.",
    ),
  ).toBeVisible();
  await project.getByRole("button", { name: "Files", exact: true }).focus();
  const nextCell = async (name: string) => {
    await page.keyboard.press("Tab");
    const cell = list.getByRole("button", { name, exact: true });
    await expect(cell).toBeFocused();
    if (name === "Session sharing") {
      await expect(cell).toHaveCSS("height", "50px");
      await expect(cell).toHaveAccessibleDescription(
        "Sharing needs a relay, which this build does not have",
      );
      await page.keyboard.press("Enter");
      await expect(list).toBeVisible();
      await expect(cell).toBeFocused();
      await expect(page.getByRole("dialog")).toHaveCount(0);
    }
  };
  for (const name of [
    ...projectLabels.slice(1),
    "Host tools",
    "Settings",
    "Session sharing",
    "Start",
  ]) {
    // oxlint-disable-next-line no-await-in-loop -- observe each successive Tab stop.
    await nextCell(name);
  }
  const visit = async (name: string) => {
    const cell = list.getByRole("button", { name, exact: true });
    await expect(cell).toHaveCSS("height", "50px");
    await cell.focus();
    await page.keyboard.press("Enter");
    await expect(page.getByRole("heading", { name, exact: true }).first()).toBeVisible();
    if (name === "Ports")
      await expect(page.getByRole("button", { name: "Scan ports" })).toBeVisible();
    if (name === "Preview")
      await expect(page.getByRole("region", { name: "Web preview for Home" })).toBeVisible();
    if (name === "Start")
      await expect(page.getByRole("button", { name: "Open terminal", exact: true })).toBeFocused();
    await page.getByRole("button", { name: "Back to More", exact: true }).click();
    await expect(list).toBeVisible();
    if (name === "Start") await expect(cell).toBeFocused();
  };
  for (const name of [...projectLabels, "Host tools", "Settings", "Start"]) {
    // oxlint-disable-next-line no-await-in-loop -- every visit returns through the same navigation.
    await visit(name);
  }
  await palette(page).run("Captured lines");
  const captured = frame(page).inspectorSheet;
  await expect(captured.getByRole("region", { name: "Captured lines" })).toBeVisible();
  await captured
    .getByRole("region", { name: "Captured lines" })
    .getByRole("button", { name: "Close", exact: true })
    .click();
  await expect(captured).toHaveCount(0);
  await expect(list).toBeVisible();
  // More opens the workspace preview. Going back leaves the same preview selected in Terminal.
  await nav(page).getByRole("button", { name: "Terminal", exact: true }).click();
  await expect(page.getByRole("region", { name: "Web preview for Home" })).toBeVisible();
});

test("opens an editor from Files and a Terminal diff from Changes", async ({ page }) => {
  await page.addInitScript(() => {
    window.tauminusSeed = {
      groups: [],
      hosts: [],
      projects: [{ host: null, path: "/demo", name: "Phone demo" }],
      files: [],
    };
  });
  await page.goto("/", { waitUntil: "domcontentloaded" });
  const ui = frame(page);
  await ui.ready();
  await settings(page).openFromAppMenu();
  await settings(page).group("Files & transfers");
  await settings(page).choose("Auto save", "Off");
  await page.keyboard.press("Escape");
  await ui.project("Phone demo").click();
  await page.getByLabel("New tab", { exact: true }).click();
  await ui.launcher.getByRole("menuitem").filter({ hasText: "default" }).first().click();
  await expect(ui.terminalInput).toBeFocused();
  const session = await ui.focusedPaneId();
  const list = await more(page);
  await expect(list.getByRole("heading", { name: "Phone demo on This computer" })).toBeVisible();
  await list.getByRole("button", { name: "Files", exact: true }).click();
  const inspector = page.getByRole("region", { name: "Project Inspector" });
  await inspector.getByRole("button", { name: "Project folder actions" }).click();
  await page.getByRole("menuitem", { name: "New file", exact: true }).click();
  const field = inspector.getByRole("textbox", { name: "New file", exact: true });
  await field.fill("phone-note.txt");
  await field.press("Enter");
  const file = inspector.locator('[data-file-path="phone-note.txt"]');
  await file.press("Enter");
  await expect(page.getByRole("heading", { name: "phone-note.txt", exact: true })).toBeVisible();
  await expect(page.getByRole("region", { name: "Editor: phone-note.txt" })).toBeVisible();
  const doc = page.getByRole("region", { name: "Editor: phone-note.txt" });
  await doc.locator(".cm-content").fill("unsaved phone edit");
  await nav(page).getByRole("button", { name: "Terminal", exact: true }).click();
  await expect(doc).toBeHidden();
  expect(await ui.focusedPaneId()).toBe(session);
  await ui.run("echo phone-terminal");
  await nav(page).getByRole("button", { name: "More" }).click();
  await list.getByRole("button", { name: "Files", exact: true }).click();
  await expect(doc.locator(".cm-content")).toBeFocused();
  await expect(doc.locator(".cm-content")).toHaveText("unsaved phone edit");
  await expect(doc.getByText("Unsaved", { exact: true })).toBeVisible();
  const backToFiles = page.getByRole("button", { name: "Back to Files", exact: true });
  await backToFiles.click();
  await page.getByRole("dialog").getByRole("button", { name: "Keep editing" }).click();
  await expect(doc.locator(".cm-content")).toContainText("unsaved phone edit");
  await backToFiles.click();
  await page.getByRole("dialog").getByRole("button", { name: "Discard", exact: true }).click();
  await expect(file).toBeVisible();
  await page.getByRole("button", { name: "Back to More", exact: true }).click();
  await list.getByRole("button", { name: "Changes", exact: true }).click();
  await page
    .getByRole("region", { name: "Git changes" })
    .getByTitle("README.md", { exact: true })
    .click();
  await expect(nav(page).getByRole("button", { name: "Terminal" })).toHaveAttribute(
    "aria-current",
    "page",
  );
  await expect(page.getByRole("region", { name: "Diff for README.md" })).toBeVisible();
});

test("shows a desktop transfer and opens its destination or a new transfer", async ({ page }) => {
  await page.goto("/", { waitUntil: "domcontentloaded" });
  const ui = frame(page);
  await ui.addHost({ name: "db", address: "db.internal" });
  await ui.hostAction("db", "Files");
  const tools = page.getByRole("dialog", { name: "Host tools" });
  const source = tools.getByRole("region", { name: "Source", exact: true });
  const destination = tools.getByRole("region", { name: "Destination", exact: true });
  await destination.getByRole("button", { name: "Connect to browse" }).click();
  await expect(destination.getByText("app.log", { exact: true })).toBeVisible();
  await source.getByRole("row").filter({ hasText: "notes.txt" }).click();
  const copy = tools.getByRole("button", { name: "Copy selected to Destination" });
  await copy.click();
  await source.getByRole("row").filter({ hasText: "photos" }).dblclick();
  await source.getByRole("row").filter({ hasText: "cat.jpg" }).click();
  await copy.click();
  await tools.getByRole("button", { name: /^Transfers /u }).click();
  const desktopQueue = tools.getByRole("list", { name: "Transfers" });
  await expect(
    desktopQueue.getByRole("button", { name: "Reveal notes.txt in destination" }),
  ).toBeVisible();
  await expect(
    desktopQueue.getByRole("button", { name: "Reveal cat.jpg in destination" }),
  ).toBeVisible();
  const routes = desktopQueue.getByRole("listitem").locator(".transfer-route");
  await expect(routes).toHaveCount(2);
  const desktopOrder = await routes.allTextContents();
  await tools.getByRole("button", { name: "Close", exact: true }).click();
  const list = await more(page);
  await list.getByRole("button", { name: "Transfers", exact: true }).click();
  const phoneQueue = page.getByRole("list", { name: "Transfers" });
  await expect(phoneQueue.getByRole("listitem").locator(".transfer-route")).toHaveText(
    desktopOrder,
  );
  const reveal = phoneQueue.getByRole("button", { name: "Reveal notes.txt in destination" });
  await reveal.click();
  const back = page.getByRole("button", { name: "Back to transfers", exact: true });
  await expect(back).toBeFocused();
  const dest = page.getByRole("region", { name: "Destination", exact: true });
  const connect = dest.getByRole("button", { name: "Connect to browse" });
  const destinationRow = dest.getByRole("row").filter({ hasText: "notes.txt" });
  await expect(connect.or(destinationRow).first()).toBeVisible();
  if (await connect.isVisible()) await connect.click();
  await expect(destinationRow).toHaveAttribute("aria-selected", "true");
  await back.click();
  await expect(reveal).toBeFocused();
  const start = page.getByRole("button", { name: "New transfer", exact: true });
  await start.click();
  await expect(back).toBeFocused();
  await expect(page.getByRole("region", { name: "Source", exact: true })).toBeVisible();
  await back.click();
  await expect(start).toBeFocused();
});
