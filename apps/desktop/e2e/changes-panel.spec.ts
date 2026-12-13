// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
import { expect, test } from "@playwright/test";
test("opens a project diff from Changes without launching another terminal", async ({ page }) => {
  await page.addInitScript(() => {
    window.tauminusSeed = {
      groups: [],
      hosts: [],
      projects: [],
      folders: [
        { host: null, path: "/demo" },
        { host: null, path: "/changed" },
      ],
    };
  });
  await page.goto("/");
  await page.getByRole("button", { name: "Add project on This computer" }).click();
  const dialog = page.getByRole("dialog", { name: "Add project" });
  await dialog.getByRole("textbox", { name: "Folder" }).fill("/demo");
  await dialog.getByRole("textbox", { name: "Name" }).fill("Changes repository");
  await dialog.getByRole("button", { name: "Add project", exact: true }).click();
  const inspector = page.getByRole("region", { name: "Project Inspector" });
  if (!(await inspector.isVisible()))
    await page.getByRole("button", { name: "Show Inspector" }).click();
  await inspector.getByRole("tab", { name: "Changes" }).click();
  // Unversioned Files starts closed; a box includes a file without staging it.
  const changes = inspector.getByRole("tree", { name: "Changes" });
  await changes.getByRole("treeitem", { name: /^Unversioned Files,/u }).dblclick();
  const notes = inspector.getByRole("checkbox", {
    name: "Include new notes.txt in the commit",
    exact: true,
  });
  await notes.click();
  await expect(notes).toBeChecked();
  await inspector.getByTitle("new notes.txt", { exact: true }).dblclick();
  await expect(page.getByRole("region", { name: "Diff for new notes.txt" })).toContainText(
    "Working tree diff",
  );
  await expect(
    page.getByRole("region", { name: "Diff for new notes.txt" }).getByText(/Updated content/),
  ).toBeVisible();
  await page
    .getByRole("treeitem", { name: /Changes repository/ })
    .first()
    .click({ button: "right" });
  await page.getByRole("menuitem", { name: /Change path/ }).click();
  const change = page.getByRole("dialog", { name: "Change path of Changes repository" });
  await change.getByRole("textbox", { name: "Folder" }).fill("/changed");
  await change.getByRole("button", { name: /Save|Change path/i }).click();
  await expect(
    page.getByText("The project folder changed. Reopen the diff from Changes."),
  ).toBeVisible();
});

test("the project menu opens the hidden Inspector on Changes, then on Files", async ({ page }) => {
  await page.addInitScript(() => {
    window.tauminusSeed = {
      groups: [],
      hosts: [],
      projects: [],
      folders: [{ host: null, path: "/demo" }],
      repos: [{ host: null, root: "/demo", branch: "main" }],
    };
  });
  await page.goto("/");
  await page.getByRole("button", { name: "Add project on This computer" }).click();
  const dialog = page.getByRole("dialog", { name: "Add project" });
  await dialog.getByRole("textbox", { name: "Folder" }).fill("/demo");
  await dialog.getByRole("textbox", { name: "Name" }).fill("Menu repository");
  await dialog.getByRole("button", { name: "Add project", exact: true }).click();
  const inspector = page.getByRole("region", { name: "Project Inspector" });
  const hide = page.getByRole("button", { name: "Hide Inspector" });
  if (await hide.isVisible()) await hide.click();
  await expect(inspector).toBeHidden();
  const row = page.getByRole("treeitem", { name: /Menu repository/u }).first();
  const menu = page.getByRole("menu", { name: "Actions for Menu repository" });
  await row.click({ button: "right" });
  await menu.getByRole("menuitem", { name: "Changes", exact: true }).click();
  await expect(inspector.getByRole("tab", { name: "Changes" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await row.click({ button: "right" });
  await menu.getByRole("menuitem", { name: "Files", exact: true }).click();
  await expect(inspector.getByRole("tab", { name: "Files" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
});
