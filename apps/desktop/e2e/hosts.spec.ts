// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Saved hosts against the in-memory store in `src/ipc/fake-hosts.ts`. Its
// ~/.ssh/config names prompt.test, kbd.test and changed.test, the fake SSH
// hosts in `src/ipc/fake.ts`.

import { type Page, expect, test } from "@playwright/test";
import { dialogs, frame, palette as palettePage } from "./pages/index.ts";

const sidebar = (page: Page) => frame(page).sidebar;
const focusedScreen = (page: Page) => frame(page).focusedScreen;

async function importConfig(page: Page) {
  await sidebar(page).getByRole("button", { name: "Import 3 hosts from ~/.ssh/config" }).click();
  await expect(sidebar(page).getByRole("status")).toHaveText(/Imported 3 hosts/);
}

async function newHost(
  page: Page,
  fields: { name: string; address: string; user?: string; group?: string; tags?: string },
) {
  await sidebar(page).getByRole("button", { name: "New host" }).click();
  const dialog = dialogs(page).named("New host");
  await dialog.getByLabel("Name").fill(fields.name);
  await dialog.getByLabel("Address").fill(fields.address);
  if (fields.user) await dialog.getByLabel("User (blank inherits)").fill(fields.user);
  if (fields.group)
    await dialog.getByRole("combobox", { name: "Group" }).selectOption({ label: fields.group });
  if (fields.tags) await dialog.getByLabel("Tags (comma-separated)").fill(fields.tags);
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(dialog).toHaveCount(0);
}

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await expect(focusedScreen(page)).toContainText("$");
});

test("offers to import ~/.ssh/config on first run", async ({ page }) => {
  await expect(sidebar(page)).toContainText("No saved hosts yet.");
  await importConfig(page);
  const tree = sidebar(page).getByRole("list", { name: "Saved hosts" });
  await expect(tree.getByRole("button", { name: "SSH config", exact: true })).toHaveAttribute(
    "aria-expanded",
    "true",
  );
  await Promise.all(
    ["prompt", "kbd", "changed"].map((name) =>
      expect(tree.getByRole("button", { name: new RegExp(`^${name}`) })).toBeVisible(),
    ),
  );
  await expect(sidebar(page)).not.toContainText("No saved hosts yet.");
});

test("imports another client's sessions from the menu and the palette", async ({ page }) => {
  await sidebar(page).getByRole("button", { name: "Import hosts" }).click();
  const menu = sidebar(page).getByRole("menu", { name: "Import hosts" });
  await menu.getByRole("menuitem", { name: /MobaXterm/ }).click();
  await expect(menu).toHaveCount(0);
  await expect(sidebar(page).getByRole("status")).toHaveText(
    "Imported 1 host from MobaXterm; skipped 1: desk (a RDP session, not SSH)",
  );
  const tree = sidebar(page).getByRole("list", { name: "Saved hosts" });
  await expect(tree.getByRole("button", { name: "MobaXterm", exact: true })).toBeVisible();
  await expect(tree.getByRole("button", { name: /^moba-web/ })).toBeVisible();

  // Again from the palette: the host is already saved.
  await page.keyboard.press("Control+Shift+P");
  const input = palettePage(page).input;
  await input.fill("Import hosts from SecureCRT");
  await input.press("Enter");
  await expect(sidebar(page).getByRole("status")).toHaveText(
    /skipped 2: .*moba-web \(already saved\)/,
  );
});

test("imports a cloud account after showing what would change", async ({ page }) => {
  await sidebar(page).getByRole("button", { name: "Import hosts" }).click();
  await sidebar(page).getByRole("menuitem", { name: "From a cloud account…" }).click();
  const dialog = dialogs(page).named("Import from a cloud account");
  await dialog.getByLabel("Provider").selectOption("digitalOcean");
  await dialog.getByRole("button", { name: "List" }).click();
  await expect(dialog.getByText("web-1 203.0.113.7 (nyc3)")).toBeVisible();
  await expect(sidebar(page)).toContainText("No saved hosts yet.");
  await dialog.getByRole("button", { name: "Import" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(sidebar(page).getByRole("status")).toHaveText(
    /^Imported 2 hosts from DigitalOcean; skipped 1: meta/,
  );
  const tree = sidebar(page).getByRole("list", { name: "Saved hosts" });
  await expect(tree.getByRole("button", { name: /^web-1 root@203\.0\.113\.7/ })).toBeVisible();
});

test("connects to a saved host through its prompts", async ({ page }) => {
  await importConfig(page);
  await sidebar(page)
    .getByRole("button", { name: /^prompt alice@prompt\.test/ })
    .click();
  await dialogs(page).trustOnce.click();
  const password = dialogs(page).named("Password for alice@prompt.test");
  await password.getByLabel("Password", { exact: true }).fill("secret");
  await password.getByLabel("Password", { exact: true }).press("Enter");
  await expect(focusedScreen(page)).toContainText("Welcome to prompt.test");
  await expect(frame(page).tab({ name: /^prompt/ })).toHaveAttribute("aria-selected", "true");
});

test("searches by any field and connects to the best match with Enter", async ({ page }) => {
  await importConfig(page);
  const search = sidebar(page).getByRole("searchbox", { name: "Search hosts" });
  await search.fill("bob");
  const results = sidebar(page).getByRole("list", { name: "Search results" });
  await expect(results.getByRole("listitem")).toHaveCount(1);
  await expect(results).toContainText("kbd");
  await search.press("Enter");
  await expect(dialogs(page).named("New host: kbd.test")).toBeVisible();
  await page.getByRole("button", { name: "Cancel" }).click();

  await search.fill("nothing-like-this");
  await expect(sidebar(page)).toContainText("No host matches.");
  await search.press("Escape");
  await expect(sidebar(page).getByRole("list", { name: "Saved hosts" })).toBeVisible();
});

test("adds and edits a host", async ({ page }) => {
  await newHost(page, { name: "web", address: "web.internal", user: "deploy" });
  const row = sidebar(page).getByRole("button", { name: /^web deploy@web\.internal/ });
  await expect(row).toBeVisible();

  await sidebar(page).getByRole("button", { name: "Edit web" }).click();
  const dialog = dialogs(page).named("Edit web");
  await dialog.getByLabel("Port").fill("2222");
  await dialog.getByRole("button", { name: "Save" }).click();
  await expect(
    sidebar(page).getByRole("button", { name: /^web deploy@web\.internal:2222/ }),
  ).toBeVisible();
});

test("a host inherits its group's user until it sets its own", async ({ page }) => {
  await sidebar(page).getByRole("button", { name: "New group" }).click();
  const groupDialog = dialogs(page).named("New group");
  await groupDialog.getByLabel("Name").fill("prod");
  await groupDialog.getByLabel("User").fill("ops");
  await groupDialog.getByRole("button", { name: "Save" }).click();

  await newHost(page, { name: "db", address: "db.internal", group: "prod" });
  await expect(sidebar(page).getByRole("button", { name: /^db ops@db\.internal/ })).toBeVisible();

  // Removing the group keeps the host, now at the top level.
  await sidebar(page).getByRole("button", { name: "Edit group prod" }).click();
  const edit = dialogs(page).named("Edit group prod");
  await edit.getByRole("button", { name: "Delete" }).click();
  await expect(edit).toBeVisible();
  await edit.getByRole("button", { name: "Confirm delete" }).click();
  await expect(sidebar(page).getByRole("button", { name: /^db me@db\.internal/ })).toBeVisible();
});

test("deleting a host takes a second click", async ({ page }) => {
  await newHost(page, { name: "temp", address: "temp.internal" });
  await sidebar(page).getByRole("button", { name: "Edit temp" }).click();
  const dialog = dialogs(page).named("Edit temp");
  await dialog.getByRole("button", { name: "Delete" }).click();
  await expect(dialog.getByRole("button", { name: "Confirm delete" })).toBeVisible();
  await dialog.getByRole("button", { name: "Confirm delete" }).click();
  await expect(sidebar(page).getByRole("button", { name: /^temp/ })).toHaveCount(0);
});

test("the sidebar toggles and remembers its state", async ({ page }) => {
  await frame(page).focusedPane.click();
  await page.keyboard.press("Control+Shift+H");
  await expect(sidebar(page)).toHaveCount(0);
  await page.reload();
  await expect(focusedScreen(page)).toContainText("$");
  await expect(sidebar(page)).toHaveCount(0);
  await page.keyboard.press("Control+Shift+H");
  await expect(sidebar(page)).toBeVisible();
});

async function connectProd(page: Page) {
  await newHost(page, { name: "db", address: "prompt.test", user: "ops", tags: "prod" });
  await sidebar(page)
    .getByRole("button", { name: /^db ops@prompt\.test/ })
    .click();
  await dialogs(page).trustOnce.click();
  const password = dialogs(page).named("Password for ops@prompt.test");
  await password.getByLabel("Password", { exact: true }).fill("secret");
  await password.getByLabel("Password", { exact: true }).press("Enter");
  await expect(focusedScreen(page)).toContainText("Welcome to prompt.test");
}

test("marks a prod host's pane and tab, and asks before a dangerous command", async ({ page }) => {
  await connectProd(page);
  await expect(frame(page).focusedPane).toHaveAttribute("data-guarded", "true");
  await expect(frame(page).tab({ name: /^PROD db/ })).toBeVisible();
  await expect(page.getByTestId("prod-status")).toContainText("PROD · db");

  await page.keyboard.type("rm -rf /srv");
  await expect(focusedScreen(page)).toContainText("$ rm -rf /srv");
  await page.keyboard.press("Enter");
  const dialog = dialogs(page).named("Run this on db?");
  await expect(dialog).toBeVisible();
  await expect(dialog.getByTestId("guard-text")).toHaveText("rm -rf /srv");
  await expect(dialog.getByTestId("guard-findings")).toContainText("Deletes files recursively");

  // Enter lands on Cancel, so a reflex does not run it.
  await page.keyboard.press("Enter");
  await expect(dialog).toHaveCount(0);
  await expect(focusedScreen(page)).not.toContainText("command not found");

  await page.keyboard.press("Enter");
  await dialog.getByRole("button", { name: "Run" }).click();
  await expect(focusedScreen(page)).toContainText("rm: command not found");

  // A harmless line runs without a question.
  await page.keyboard.type("echo fine");
  await page.keyboard.press("Enter");
  await expect(focusedScreen(page)).toContainText(/^.*fine\s*\$/m);
  await expect(dialogs(page).named(/Run this/)).toHaveCount(0);
});

test("asks before a multi-line paste into a prod host", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await connectProd(page);
  await page.evaluate(() => navigator.clipboard.writeText("echo one\necho two\n"));
  await page.keyboard.press("Control+Shift+V");
  const dialog = dialogs(page).named("Paste 2 lines into db?");
  await expect(dialog).toBeVisible();
  await expect(dialog.getByTestId("guard-text")).toHaveText("echo one\necho two");
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect(focusedScreen(page)).not.toContainText("one");

  await page.keyboard.press("Control+Shift+V");
  await dialog.getByRole("button", { name: "Paste" }).click();
  await expect(focusedScreen(page)).toContainText("two");
});

test("turning the guard off in the editor removes the frame", async ({ page }) => {
  await connectProd(page);
  await sidebar(page).getByRole("button", { name: "Edit db" }).click();
  const editor = dialogs(page).named("Edit db");
  await editor.getByText("Prod guard").click();
  await editor
    .getByRole("combobox", { name: "Check commands before they run" })
    .selectOption("off");
  await editor.getByRole("button", { name: "Save" }).click();
  await expect(page.getByTestId("prod-status")).toHaveCount(0);
  await frame(page).focusedPane.click();
  await page.keyboard.type("rm -rf /srv");
  await page.keyboard.press("Enter");
  await expect(focusedScreen(page)).toContainText("rm: command not found");
});

test("sets agent forwarding and environment variables, with a warning", async ({ page }) => {
  await newHost(page, { name: "app", address: "app.internal" });
  await sidebar(page).getByRole("button", { name: "Edit app" }).click();
  let editor = dialogs(page).named("Edit app");
  await editor.getByText("Session").click();
  await editor.getByRole("combobox", { name: "Forward the SSH agent (ssh -A)" }).selectOption("on");
  await expect(editor).toContainText("Anyone with root on the server can use your agent");
  await editor.getByLabel(/Environment variables/).fill("LANG=C.UTF-8\nNOT A PAIR");
  await editor.getByRole("button", { name: "Save" }).click();
  await expect(editor.getByRole("alert")).toHaveText('"NOT A PAIR" is not NAME=value');
  await editor.getByLabel(/Environment variables/).fill("LANG=C.UTF-8\nTEAM=ops");
  await editor.getByRole("button", { name: "Save" }).click();
  await expect(editor).toHaveCount(0);

  await sidebar(page).getByRole("button", { name: "Edit app" }).click();
  editor = dialogs(page).named("Edit app");
  await editor.getByText("Session").click();
  await expect(
    editor.getByRole("combobox", { name: "Forward the SSH agent (ssh -A)" }),
  ).toHaveValue("on");
  await expect(editor.getByLabel(/Environment variables/)).toHaveValue("LANG=C.UTF-8\nTEAM=ops");
});

test("keeps the editor's buttons in reach in a short window", async ({ page }) => {
  await page.setViewportSize({ width: 1200, height: 560 });
  await sidebar(page).getByRole("button", { name: "New host" }).click();
  const editor = dialogs(page).named("New host");
  const save = editor.getByRole("button", { name: "Save" });
  await expect(save).toBeInViewport();
  await editor.getByLabel("Name").fill("web");
  await editor.getByLabel("Address").fill("web.test");
  await save.click();
  await expect(editor).toHaveCount(0);
  await expect(sidebar(page).getByRole("button", { name: /^web / })).toBeVisible();
});
