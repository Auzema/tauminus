// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import { expect, test } from "@playwright/test";
import { dialogs, frame, palette, settings } from "./pages/index.ts";

test("M9 demo: use a key and snippet, export the log, customise the workspace and postpone an update", async ({
  page,
}) => {
  test.setTimeout(120_000);
  await page.addInitScript(() => localStorage.setItem("e2e.tauminus.update", "1"));
  await page.goto("/", { waitUntil: "domcontentloaded" });
  const app = frame(page);
  const prefs = settings(page);
  const commands = palette(page);
  const tools = page.getByRole("dialog", { name: "Host tools" });
  await expect(app.focusedScreen).toContainText("$");

  await test.step("Unlock the vault and verify the generated Ed25519 fingerprint", async () => {
    await app.sidebarAction("Vault");
    const vault = dialogs(page).vault;
    const password = vault.getByLabel("Master password");
    await password.fill("demo vault password");
    await vault.getByLabel("Repeat it").fill("demo vault password");
    await vault.getByRole("button", { name: "Create vault" }).click();
    await vault.getByRole("button", { name: "Lock", exact: true }).click();
    await password.fill("demo vault password");
    await vault.getByRole("button", { name: "Unlock", exact: true }).click();
    await vault.getByRole("button", { name: "Generate key" }).click();
    const editor = vault.getByRole("form", { name: "New identity" });
    await editor.getByLabel("Name").fill("M9 key");
    await editor.getByRole("button", { name: "Key", exact: true }).click();
    await page.getByRole("listbox").locator('[role=option][data-value="ed25519"]').click();
    await editor.getByRole("button", { name: "Save" }).click();
    await vault
      .getByRole("list", { name: "Identities" })
      .getByRole("button", { name: /^M9 key/ })
      .click();
    const publicKey = vault.getByText(/^ssh-ed25519 [A-Za-z0-9+/=]+ /u);
    const encoded = (await publicKey.innerText()).split(" ")[1];
    if (!encoded) throw new Error("Generated identity has no public key blob");
    const digest = createHash("sha256").update(Buffer.from(encoded, "base64")).digest("base64");
    await expect(
      vault.getByText("SHA256:" + digest.replace(/=+$/u, ""), { exact: true }),
    ).toBeVisible();
    await vault.getByRole("button", { name: "Close", exact: true }).click();
  });

  const marker = "m9-session-output";
  await test.step("Run a variable snippet on the named pane while recording", async () => {
    await app.tab({ selected: true }).dblclick();
    const name = page.getByRole("textbox", { name: "Tab name" });
    await name.fill("Demo terminal");
    await name.press("Enter");
    const paneId = await app.focusedPane.getAttribute("data-pane-id");
    expect(paneId).toBeTruthy();
    await commands.runFromHeader("Start recording");
    await expect(app.focusedPane.getByTestId("recording-status")).toBeVisible();
    await commands.runFromHeader("Snippets");
    const snippets = tools.getByRole("tabpanel", { name: "Snippets" });
    await snippets.getByRole("button", { name: "New snippet" }).click();
    const editor = snippets.getByRole("form", { name: "New snippet" });
    await editor.getByLabel("Name", { exact: true }).fill("Demo output");
    await editor.getByLabel("Command").fill("echo {{message}}");
    await editor.getByRole("button", { name: "Save" }).click();
    await snippets.getByRole("button", { name: "Run on This computer" }).click();
    await snippets.getByLabel("message", { exact: true }).fill(marker);
    await snippets.getByRole("button", { name: "Run", exact: true }).click();
    await expect(snippets.getByRole("region", { name: "Snippet results" })).toContainText(
      "Demo terminal (pane " + paneId + "): sent",
    );
    await tools.getByRole("button", { name: "Close", exact: true }).click();
    await expect(app.focusedScreen.getByText(marker, { exact: true })).toBeVisible();
  });

  await test.step("Export the recording and read the terminal output from the downloaded cast", async () => {
    await commands.runFromHeader("Stop recording");
    await expect(app.focusedPane.getByTestId("recording-status")).toHaveCount(0);
    await commands.runFromHeader("Recordings: play back recorded sessions");
    const download = page.waitForEvent("download");
    await tools
      .getByRole("tabpanel", { name: "Session logs" })
      .getByRole("button", { name: /^Export /u })
      .click();
    const file = await download;
    expect(file.suggestedFilename()).toMatch(/\.cast$/u);
    const contents = await readFile(await file.path(), "utf8");
    const [header, ...frames] = contents.trimEnd().split("\n");
    expect(JSON.parse(header ?? "")).toMatchObject({ version: 2 });
    const output = frames
      .map((line): unknown => JSON.parse(line))
      .flatMap((event) =>
        Array.isArray(event) && event[1] === "o" && typeof event[2] === "string" ? [event[2]] : [],
      )
      .join("");
    expect(output.split(/\r?\n/u)).toContain(marker);
    await tools.getByRole("button", { name: "Close", exact: true }).click();
  });

  await test.step("Apply scrollback to dev-box and check a second host still inherits the app value", async () => {
    await app.addHost({ name: "dev-box", address: "dev.test" });
    await app.addHost({ name: "build-box", address: "build.test" });
    await prefs.footerButton.click();
    await prefs.group("Terminal");
    const field = prefs.dialog.getByRole("textbox", { name: "Scrollback lines" });
    const scope = async (host: string) => prefs.choose("Settings scope", "Host: " + host);
    await prefs.dialog.getByText("Appearance and behavior").click();
    const original = await field.inputValue();
    const override = original === "2000" ? "3000" : "2000";
    await scope("dev-box");
    await prefs.dialog
      .locator(".tm-set-row")
      .filter({ has: page.getByRole("textbox", { name: "Scrollback lines" }) })
      .getByRole("button", { name: "Pin value" })
      .click();
    await field.fill(override);
    await prefs.dialog.getByRole("button", { name: "Apply", exact: true }).click();
    await scope("build-box");
    await expect(field).toBeEnabled();
    await expect(field).toHaveValue(original);
    await scope("dev-box");
    await expect(field).toBeEnabled();
    await expect(field).toHaveValue(override);
  });

  await test.step("Rebind Split right and Maximise pane, read their hints and use both chords", async () => {
    await prefs.choose("Settings scope", "App: This computer and synced devices");
    await prefs.group("Keyboard shortcuts");
    await prefs.record("Split pane right", "Control+Alt+J");
    await prefs.record("Maximise pane", "Control+Alt+M");
    const splitHint = /^(?:Ctrl\+Alt\+J|⌃⌥J)$/u;
    const maximizeHint = /^(?:Ctrl\+Alt\+M|⌃⌥M)$/u;
    await expect(prefs.shortcutKey("Split pane right")).toHaveText(splitHint);
    await expect(prefs.shortcutKey("Maximise pane")).toHaveText(maximizeHint);
    await prefs.dialog.getByRole("button", { name: "Close", exact: true }).click();
    // The tab menu shows the chord beside Split Right.
    await app.tabList.getByRole("button", { name: /^More actions for /u }).click();
    const splitItem = page.getByRole("menuitem", { name: /^Split Right/u });
    await expect(splitItem).toHaveAccessibleDescription(splitHint);
    await splitItem.press("Escape");
    await app.focusedPane.click();
    await page.keyboard.press("Control+Alt+J");
    await expect(app.panes).toHaveCount(2);
    await app.tabList.getByRole("button", { name: /^More actions for /u }).click();
    const menuItem = page.getByRole("menuitem", { name: /Maximize Pane/u });
    await expect(menuItem).toHaveAccessibleDescription(maximizeHint);
    await menuItem.press("Escape");
    await app.focusedPane.click();
    await page.keyboard.press("Control+Alt+M");
    await expect(app.panes.and(page.locator("[data-maximized=true]"))).toHaveCount(1);
    await expect(app.panes.and(page.locator("[inert]"))).toHaveCount(1);
  });

  await test.step("Download the fixture update and choose Later", async () => {
    const mark = page.getByTestId("update-status-mark");
    await expect(mark).toHaveText("Update 9.9.9 available");
    await mark.click();
    const update = prefs.dialog.getByRole("region", { name: "Application update" });
    await update.getByRole("button", { name: "Download 9.9.9" }).click();
    await expect(update).toContainText("Ready to restart.");
    await update.getByRole("button", { name: "Later", exact: true }).click();
    await expect(update).toContainText("Ready to restart, postponed.");
    expect(
      await page.evaluate(() => [
        localStorage.getItem("e2e.tauminus.installed"),
        localStorage.getItem("e2e.tauminus.postponed"),
        localStorage.getItem("e2e.tauminus.restarted"),
      ]),
    ).toEqual(["9.9.9", "9.9.9", null]);
  });
});
