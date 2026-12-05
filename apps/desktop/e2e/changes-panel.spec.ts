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
  await inspector.getByRole("checkbox", { name: "Stage new notes.txt", exact: true }).click();
  await expect(
    inspector.getByRole("checkbox", { name: "Unstage new notes.txt", exact: true }),
  ).toBeChecked();
  await inspector.getByTitle("new notes.txt", { exact: true }).click();
  await expect(page.getByRole("region", { name: "Diff for new notes.txt" })).toContainText(
    "Staged diff",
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
