// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Recording a pane and playing it back, against the in-memory recordings
// in `src/ipc/fake-recordings.ts`, sealed to the shared fake vault.

import { readFile } from "node:fs/promises";
import { type Page, expect, test } from "@playwright/test";
import { dialogs, frame, palette as palettePage } from "./pages/index.ts";

const vault = (page: Page) => dialogs(page).vault;
const recordings = (page: Page) => page.getByRole("tabpanel", { name: "Session logs" });
const screen = (page: Page) => frame(page).focusedScreen;

async function palette(page: Page, command: string) {
  // The keys go to the pane: wait for it to have focus again.
  await palettePage(page).run(command, { focused: true });
}

async function run(page: Page, command: string) {
  await expect(
    frame(page).focusedPane.getByRole("textbox", { name: "Terminal input" }),
  ).toBeFocused();
  await page.keyboard.type(command);
  await expect(screen(page)).toContainText(command);
  await page.keyboard.press("Enter");
}

async function createVault(page: Page) {
  await frame(page).sidebarAction("Vault");
  await vault(page).getByLabel("Master password").fill("correct horse");
  await vault(page).getByLabel("Repeat it").fill("correct horse");
  await vault(page).getByRole("button", { name: "Create vault" }).click();
  await vault(page).getByRole("button", { name: "Close" }).click();
}

test.beforeEach(async ({ page }) => {
  await page.goto("/");
  await expect(screen(page)).toContainText("$");
});

test("records a pane from what it shows, then plays it back, searches, and bookmarks", async ({
  page,
}) => {
  test.setTimeout(90_000);
  await createVault(page);
  await run(page, "echo before recording");
  await palette(page, "Record this pane, or stop recording it");
  await expect(page.getByTestId("recording-status")).toBeVisible();
  await run(page, "echo during recording");
  await run(page, "sudo test");
  await expect(screen(page)).toContainText("password for me");
  await page.keyboard.type("hidden-input-marker");
  await page.keyboard.press("Enter");
  await expect(screen(page)).toContainText("sudo: ok");
  await run(page, "echo the needle");
  await palette(page, "Record this pane, or stop recording it");
  await expect(page.getByTestId("recording-status")).toHaveCount(0);

  await palette(page, "Recordings: play back recorded sessions");
  const dialog = recordings(page);
  const exported = page.waitForEvent("download");
  await dialog.getByRole("button", { name: /^Export /u }).click();
  const file = await exported;
  expect(file.suggestedFilename()).toMatch(/\.cast$/u);
  const contents = await readFile(await file.path(), "utf8");
  expect(contents).toContain("during recording");
  expect(contents).not.toContain("hidden-input-marker");
  await dialog.getByRole("button", { name: /^Play / }).click();
  const player = dialog.getByTestId("player-screen");
  // It starts from the screen as it was when recording began.
  await expect(player).toContainText("before recording");
  await dialog.getByRole("button", { name: "Play", exact: true }).click();
  await expect(player).toContainText("the needle", { timeout: 10_000 });

  await dialog.getByLabel("Search log").fill("needle");
  await expect(dialog.getByRole("status")).toHaveText(/\d+ of \d+ lines/u);
  const hit = dialog.getByRole("list", { name: "Search results" }).getByRole("button").first();
  await expect(hit).toContainText("the needle");
  const pause = dialog.getByRole("button", { name: "Pause" });
  if (await pause.isVisible()) await pause.click();
  await hit.click();
  await expect(player).toContainText("the needle");

  await dialog.getByLabel("Bookmark", { exact: true }).fill("found it");
  await dialog.getByLabel("Note", { exact: true }).fill("the line we wanted");
  await dialog.getByRole("button", { name: "Add" }).click();
  await expect(dialog.getByRole("list", { name: "Bookmarks" })).toContainText("found it");
  await expect(dialog.getByRole("list", { name: "Bookmarks" })).toContainText("the line we wanted");
});

test("a recording the backend stops loses its badge", async ({ page }) => {
  await createVault(page);
  await palette(page, "Record this pane, or stop recording it");
  await expect(page.getByTestId("recording-status")).toBeVisible();
  await page.evaluate(() => {
    const cut: unknown = Reflect.get(globalThis, "__tauminusCutRecordings");
    if (typeof cut === "function") cut();
  });
  await expect(page.getByTestId("recording-status")).toHaveCount(0, { timeout: 10_000 });
});

test("skip idle plays a long pause short", async ({ page }) => {
  await createVault(page);
  // Ten minutes of nothing between two lines.
  await page.evaluate(() => {
    const seed: unknown = Reflect.get(globalThis, "__tauminusSeedRecording");
    if (typeof seed !== "function") throw new Error("no test hooks");
    const cast = [
      '{"version":2,"width":80,"height":10}',
      JSON.stringify([0.1, "o", "first line\r\n"]),
      JSON.stringify([600.1, "o", "after the pause\r\n"]),
    ].join("\n");
    seed("a long pause", cast);
  });
  await palette(page, "Recordings: play back recorded sessions");
  const dialog = recordings(page);
  await dialog.getByRole("button", { name: "Play a long pause" }).click();
  await dialog.getByLabel("Search log").fill("after");
  await expect(dialog.getByRole("status")).toHaveText("1 of 2 lines");
  const player = dialog.getByTestId("player-screen");
  await expect(dialog.getByTestId("player")).toBeVisible();
  await dialog.getByRole("button", { name: "Play", exact: true }).click();
  await expect(player).toContainText("first line");
  await expect(player).toContainText("after the pause", { timeout: 8000 });
});

test("an hour-long recording seeks anywhere in under 200 ms", async ({ page }) => {
  test.setTimeout(240_000);
  await createVault(page);
  // 40 MB of colourful output over an hour, with full-screen redraws.
  const id = await page.evaluate(async () => {
    const make: unknown = Reflect.get(globalThis, "__tauminusHourLongCast");
    const seed: unknown = Reflect.get(globalThis, "__tauminusSeedRecording");
    if (typeof make !== "function" || typeof seed !== "function") throw new Error("no test hooks");
    const cast: unknown = await make(40 * 1024 * 1024);
    return seed("an hour of logs", cast);
  });
  expect(id).toBeTruthy();
  await palette(page, "Recordings: play back recorded sessions");
  const dialog = recordings(page);
  await dialog.getByRole("button", { name: "Play an hour of logs" }).click();
  await expect(dialog.getByTestId("player")).toBeVisible({ timeout: 60_000 });
  // Seeking is prepared in the background; then every seek is fast.
  await expect(dialog.getByTestId("index-progress")).toHaveCount(0, { timeout: 180_000 });
  const position = dialog.getByLabel("Position");
  const times: number[] = [];
  for (const share of [0.9, 0.1, 0.55, 0.02, 0.99, 0.33, 0.7, 0.45]) {
    // oxlint-disable-next-line no-await-in-loop -- one seek after the other
    const before = Number(await position.getAttribute("data-seeks"));
    // oxlint-disable-next-line no-await-in-loop -- one seek after the other
    await position.evaluate((input, at) => {
      if (!(input instanceof HTMLInputElement)) throw new Error("not an input");
      const seconds = Number(input.max) * at;
      // React reads the value through the prototype's setter.
      const setter: unknown = Reflect.get(
        Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value") ?? {},
        "set",
      );
      if (typeof setter === "function") Reflect.apply(setter, input, [String(seconds)]);
      input.dispatchEvent(new Event("input", { bubbles: true }));
    }, share);
    // oxlint-disable-next-line no-await-in-loop -- waits for this seek
    await expect(position).toHaveAttribute("data-seeks", String(before + 1), { timeout: 5000 });
    // oxlint-disable-next-line no-await-in-loop -- read in turn
    times.push(Number(await position.getAttribute("data-last-seek-ms")));
  }
  test.info().annotations.push({ type: "seek ms", description: times.join(", ") });
  expect(Math.max(...times)).toBeLessThan(200);
});

test("shows the recording badge beside the broadcast one", async ({ page }) => {
  await createVault(page);
  await palette(page, "Split pane right");
  const pane = frame(page).focusedPane;
  // Two panes now: run commands once the focused one has the keyboard.
  const command = async (name: string) => {
    await expect(frame(page).inputOf(pane)).toBeFocused();
    await page.keyboard.press("Control+Shift+P");
    await palettePage(page).input.fill(name);
    await page.keyboard.press("Enter");
  };
  await command("Broadcast input to every pane in this tab");
  await command("Record this pane, or stop recording it");
  const rec = await pane.getByTestId("recording-status").boundingBox();
  const broadcast = await pane.getByTestId("broadcast-badge").boundingBox();
  if (!rec || !broadcast) throw new Error("a badge is missing");
  // toBeVisible ignores what covers an element; the boxes must not overlap.
  const apart =
    rec.y >= broadcast.y + broadcast.height ||
    broadcast.y >= rec.y + rec.height ||
    rec.x >= broadcast.x + broadcast.width ||
    broadcast.x >= rec.x + rec.width;
  expect(apart).toBe(true);
});

test("shows the empty Session logs tab for this host", async ({ page }) => {
  await palette(page, "Recordings: play back recorded sessions");
  await expect(recordings(page)).toContainText("No recordings yet");
  await expect(recordings(page).getByRole("button", { name: /^Export /u })).toHaveCount(0);
});

test("records terminal output while a history decoration is visible and accepts it through broadcast", async ({
  page,
}) => {
  test.setTimeout(90000);
  await createVault(page);
  await run(page, "integrate");
  await run(page, "echo suggestion-needle");
  await expect(screen(page)).toContainText("suggestion-needle");
  await palette(page, "Split pane right");
  const panes = frame(page).panes;
  await expect(panes).toHaveCount(2);
  await run(page, "integrate");
  await palette(page, "Record this pane, or stop recording it");
  await expect(page.getByTestId("recording-status")).toBeVisible();
  await palette(page, "Broadcast input to every pane in this tab");
  await page.keyboard.type("echo sug");
  await expect(panes.nth(1).locator(".terminal-history-suggestion")).toHaveText("gestion-needle");
  await expect(panes.nth(0).locator(".terminal-history-suggestion")).toHaveCount(0);
  await expect(panes.nth(1).locator(".xterm-rows")).not.toContainText("suggestion-needle");
  await palette(page, "Record this pane, or stop recording it");
  await expect(page.getByTestId("recording-status")).toHaveCount(0);
  await page.keyboard.press("End");
  await expect(panes.nth(1).locator(".xterm-rows")).toContainText("echo suggestion-needle");
  await expect(
    panes.nth(0).locator(".xterm-rows > div").filter({ hasText: "$ echo suggestion-needle" }),
  ).toHaveCount(2);
  await palette(page, "Recordings: play back recorded sessions");
  const dialog = recordings(page);
  await dialog.getByRole("button", { name: /^Play / }).click();
  await dialog.getByRole("button", { name: "Play", exact: true }).click();
  await expect(dialog.getByTestId("player-screen")).toContainText("echo sug", { timeout: 10000 });
  await expect(dialog.getByTestId("player-screen")).not.toContainText("gestion-needle");
  await dialog.getByLabel("Search log").fill("gestion-needle");
  await expect(
    dialog.getByRole("list", { name: "Search results" }).getByRole("button"),
  ).toHaveCount(0);
});

test("imports a personal recording and saves a note without a bookmark label", async ({ page }) => {
  await createVault(page);
  await palette(page, "Recordings: play back recorded sessions");
  const logs = recordings(page);
  const chooser = page.waitForEvent("filechooser");
  await logs.getByRole("button", { name: "Import recording" }).click();
  await (
    await chooser
  ).setFiles({
    name: "session.cast",
    mimeType: "application/x-asciicast",
    buffer: Buffer.from('{"version":2,"width":80,"height":24}\n[0,"o","build complete"]\n'),
  });
  await expect(logs.getByTestId("player-screen")).toContainText("build complete");
  await logs.getByLabel("Note", { exact: true }).fill("check the result");
  await logs.getByRole("button", { name: "Add", exact: true }).click();
  await expect(logs.getByRole("list", { name: "Bookmarks" })).toContainText("check the result");
  await logs.getByRole("button", { name: /Session logs$/u }).click();
  await logs.getByRole("button", { name: "Play Imported recording" }).click();
  const marks = logs.getByRole("list", { name: "Bookmarks" });
  await expect(marks).toContainText("check the result");
  await marks.getByRole("button", { name: /^Remove note at/u }).click();
  await expect(marks).not.toContainText("check the result");
});
