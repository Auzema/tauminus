// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { readFile } from "node:fs/promises";
import { dialogs, frame, settings } from "./pages/index.ts";

test("exports saved hosts and nested groups without login or private settings", async ({
  page,
}) => {
  await page.addInitScript(() => {
    window.tauminusSeed = {
      groups: [
        {
          id: "lab",
          name: "Lab",
          settings: { port: 2222, user: "private-login", identity: "fixture-identity" },
        },
        { id: "rack", name: "Rack", parent: "lab" },
        { id: "spare", name: "Spare" },
      ],
      hosts: [
        {
          id: "build",
          label: "Build",
          address: "build.example",
          group: "rack",
          protocol: "mosh",
          notes: "private notes",
          settings: {
            env: [{ name: "TOKEN", value: "fixture-token" }],
            identityFiles: ["~/.ssh/fixture-key"],
            identityAgent: "/private/socket",
          },
        },
        {
          id: "switch",
          label: "Switch",
          address: "192.0.2.4",
          protocol: "telnet",
          settings: { port: 2323 },
        },
      ],
      projects: [],
    };
  });
  await page.goto("/");
  await settings(page).openFromAppMenu();
  await settings(page).group("Connections & hosts");
  const button = settings(page).dialog.getByRole("button", { name: "Export host inventory" });
  await expect(button).toBeEnabled();
  const file = page.waitForEvent("download");
  await button.click();
  const download = await file;
  expect(download.suggestedFilename()).toBe("tauminus-host-inventory.json");
  expect(JSON.parse(await readFile(await download.path(), "utf8"))).toEqual({
    version: 1,
    groups: [
      { id: "lab", name: "Lab", parent: null, port: 2222 },
      { id: "rack", name: "Rack", parent: "lab", port: null },
      { id: "spare", name: "Spare", parent: null, port: null },
    ],
    hosts: [
      {
        id: "build",
        label: "Build",
        address: "build.example",
        group: "rack",
        protocol: "mosh",
        port: null,
      },
      {
        id: "switch",
        label: "Switch",
        address: "192.0.2.4",
        group: null,
        protocol: "telnet",
        port: 2323,
      },
    ],
  });
});

test("opens from Ctrl+comma, the app menu and the palette, one dialog each time", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  const dialog = settings(page).dialog;

  await settings(page).openWithShortcut();
  await expect(dialog).toBeVisible();
  // A second press while it is open does not stack another dialog.
  await settings(page).openWithShortcut();
  await expect(dialogs(page).named()).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  await settings(page).openFromAppMenu();
  await expect(dialog).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);

  await settings(page).openFromPalette();
  await expect(dialog).toBeVisible();
  await expect(dialogs(page).named()).toHaveCount(1);
});

test("a theme chosen in Settings applies, survives a reload and reaches the store", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).openWithShortcut();
  await settings(page).choose("Theme", "Dark");
  await expect(page.locator("html")).toHaveClass(/dark/);
  await settings(page).choose("Density", "Compact");
  await expect(page.locator("html")).toHaveAttribute("data-density", "compact");
  await page.reload();
  await expect(frame(page).tabs.first()).toBeVisible();
  await expect(page.locator("html")).toHaveClass(/dark/);
  await expect(page.locator("html")).toHaveAttribute("data-density", "compact");
  // The page keeps no `tauminus.theme` key; the store holds the value.
  expect(await page.evaluate(() => window.localStorage.getItem("tauminus.theme"))).toBeNull();
  await settings(page).openWithShortcut();
  await settings(page).choose("Theme", "System");
  await expect(page.locator("html")).not.toHaveClass(/dark/);
});

test("the interface font chosen in Settings reaches the page and its buttons", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).openWithShortcut();
  await settings(page).choose("Interface font", /Segoe UI/);
  const families = await page.evaluate(() => [
    getComputedStyle(document.body).fontFamily,
    getComputedStyle(document.querySelectorAll("button")[0] ?? document.body).fontFamily,
  ]);
  for (const family of families) expect(family).toContain("Segoe UI");
});

test("the sidebar footer opens Settings", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).footerButton.click();
  await expect(settings(page).dialog).toBeVisible();
  await expect(dialogs(page).named()).toHaveCount(1);
  await expect(settings(page).search).toBeFocused();
});

test("a shortcut recorded in Settings runs the action, shows in the palette and survives a reload", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  const before = await frame(page).tabs.count();
  await settings(page).openWithShortcut();
  await settings(page).group("Keyboard shortcuts");
  await settings(page).record("New local terminal", "Control+Alt+N");
  await expect(settings(page).shortcutKey("New local terminal")).toHaveText("Ctrl+Alt+N");

  // A key the terminal keeps is refused, and Escape cancels without closing Settings.
  await settings(page).record("Close tab", "Control+R");
  await expect(
    settings(page).dialog.getByText("Ctrl+R stays with the terminal (Reverse search)."),
  ).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(settings(page).dialog).toBeVisible();
  await expect(settings(page).shortcutKey("Close tab")).toHaveText("Ctrl+Shift+W");

  await page.keyboard.press("Escape");
  await expect(settings(page).dialog).toHaveCount(0);
  await page.keyboard.press("Control+Shift+T");
  await expect(frame(page).tabs).toHaveCount(before);
  await page.keyboard.press("Control+Alt+N");
  await expect(frame(page).tabs).toHaveCount(before + 1);

  await page.reload();
  await expect(frame(page).tabs.first()).toBeVisible();
  await page.keyboard.press("Control+Shift+P");
  const row = page.getByRole("option", { name: /New local terminal/ });
  await expect(row.locator("kbd")).toHaveText("Ctrl+Alt+N");
});

test("the Terminal group checks This computer and chooses its default shell", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).openWithShortcut();
  await settings(page).group("Terminal");
  const dialog = settings(page).dialog;
  await expect(dialog.getByText("Not checked yet.")).toBeVisible();
  await dialog.getByRole("button", { name: "Check environment" }).click();
  await expect(dialog.getByText("Shells", { exact: true })).toBeVisible();
  await dialog.getByRole("button", { name: /Default shell/ }).click();
  await page.getByRole("option", { name: /fish/ }).click();
  await expect(dialog.getByText("Chosen")).toBeVisible();
});

test("a font size chosen in Terminal settings resizes the open terminal and survives a reload", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  const rows = page.locator(".xterm-rows").first();
  await expect(rows).toBeVisible();
  const size = () => rows.evaluate((el) => getComputedStyle(el).fontSize);
  expect(await size()).toBe("13px");
  await settings(page).openWithShortcut();
  await settings(page).group("Terminal");
  const field = settings(page).dialog.getByRole("textbox", { name: "Font size" });
  // A size outside 10 to 20 is refused and changes nothing.
  await field.fill("21");
  await expect(
    settings(page).dialog.getByText("Enter a whole number from 10 to 20."),
  ).toBeVisible();
  expect(await size()).toBe("13px");
  await field.fill("17");
  await expect.poll(size).toBe("17px");
  await page.reload();
  await expect(rows).toBeVisible();
  await expect.poll(size).toBe("17px");
});

test("the Connections group keeps a connect timeout across a reload and reads 'Applies after reconnecting'", async ({
  page,
}) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).openWithShortcut();
  await settings(page).group("Connections & hosts");
  const dialog = settings(page).dialog;
  await expect(dialog.getByText("Applies after reconnecting").first()).toBeVisible();
  await dialog.getByRole("textbox", { name: "Connect timeout" }).fill("60");
  await dialog.getByRole("button", { name: "Apply" }).click();
  await expect(dialog.getByText("Applied 1 setting.")).toBeVisible();
  await page.reload();
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).openWithShortcut();
  await settings(page).group("Connections & hosts");
  await expect(dialog.getByRole("textbox", { name: "Connect timeout" })).toHaveValue("60");
});

test("About shows and copies the same local diagnostics without network requests", async ({
  page,
  context,
}) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).openWithShortcut();
  await expect(settings(page).dialog).toBeVisible();
  const requests: string[] = [];
  page.on("request", (request) => requests.push(request.url()));
  await settings(page).group("About & diagnostics");
  const dialog = settings(page).dialog;
  await dialog.getByRole("button", { name: "View diagnostics" }).click();
  const report = await dialog.getByLabel("Diagnostics", { exact: true }).innerText();
  expect(report).toContain("User names, addresses, paths and secrets removed.");
  await dialog.getByRole("button", { name: "Copy diagnostics" }).click();
  await expect(dialog.getByText("Diagnostics copied.")).toBeVisible();
  // Windows uses CRLF on the system clipboard. Compare the displayed lines verbatim.
  const clipboard = await page.evaluate(() => navigator.clipboard.readText());
  expect(clipboard.replaceAll("\r\n", "\n")).toBe(report);
  expect(requests).toEqual([]);
});

test("Files describes manual saves and Security opens the known-hosts tool", async ({ page }) => {
  await page.goto("/");
  await expect(frame(page).tabs.first()).toBeVisible();
  await settings(page).openWithShortcut();
  await settings(page).group("Files & transfers");
  const dialog = settings(page).dialog;
  await expect(
    dialog.getByText(/Production hosts and read-only files always save by hand/),
  ).toBeVisible();
  await settings(page).choose("Auto save", "Off");
  await settings(page).group("Security, vault & sync");
  await expect(dialog.getByRole("button", { name: "Keys & vaults" })).toBeVisible();
  await expect(dialog.getByRole("button", { name: "Generate key" })).toHaveCount(0);
  await dialog.getByRole("button", { name: "Known hosts" }).click();
  await expect(dialog).toHaveCount(0);
  await expect(page.getByRole("heading", { name: "Known hosts", exact: true })).toBeVisible();
});
