// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import type { Seed } from "../src/ipc/fake-seed.ts";
import { GROUPS, HOSTS } from "./fixtures/index.ts";
import { demoRepository } from "./fixtures/demo-repository.ts";
import { frame, settings } from "./pages/index.ts";

test("M7 saves README, includes it, sends its line note to the chosen agent, and commits it", async ({
  page,
}, info) => {
  test.slow();
  const folder = "/demo";
  const original = "# Demo\n";
  const added = "Document the editor workflow.";
  const message = "Document the editor workflow";
  const repository = await demoRepository(page, info.outputPath("demo"), original);
  const devBox = HOSTS.find((entry) => entry.id === "dev-box");
  if (!devBox) throw new Error("The M7 demo needs the dev-box fixture.");
  const seed: Seed = {
    idleAgent: { hostId: "dev-box", projectId: "project-1", cli: "codex" },
    groups: GROUPS.slice(0, 1),
    hosts: [{ ...devBox, address: "reconnect.test" }],
    projects: [{ host: "dev-box", path: folder, name: "demo" }],
    files: [
      { project: "project-1", name: "README.md", bytes: [...new TextEncoder().encode(original)] },
    ],
  };
  await page.addInitScript((fixture: Seed) => {
    window.tauminusSeed = fixture;
  }, seed);
  await page.goto("/");
  const ui = frame(page);
  // Cold Vite startup can still be loading the shell fixtures after navigation.
  await expect(ui.focusedScreen).toContainText("$", { timeout: 30_000 });
  const host = ui.host("dev-box");
  if ((await host.getAttribute("aria-expanded")) === "false") await host.press("ArrowRight");
  await ui.connectHost("dev-box");
  await ui.project("demo").click();
  const options = settings(page);
  await options.openFromAppMenu();
  await options.group("Agents & sessions");
  await options.choose("Default runtime", "Plain terminal");
  await options.group("Terminal");
  await options.dialog.getByRole("button", { name: "Settings scope" }).click();
  await page.getByRole("option", { name: /dev-box/ }).click();
  await options.dialog.getByRole("button", { name: "Check environment", exact: true }).click();
  await expect(
    options.dialog.getByRole("button", { name: "Check environment", exact: true }),
  ).toBeEnabled();
  await options.dialog.getByRole("button", { name: "Close", exact: true }).click();
  const openCodex = async (name: string) => {
    await page
      .getByRole("button", { name: "New tab", exact: true })
      .and(page.locator('[aria-haspopup="menu"]'))
      .click();
    await ui.launcher.getByRole("menuitem", { name: /Codex/u }).first().click();
    const active = ui.tab({ selected: true });
    await expect(active).toContainText("Codex");
    await active.dblclick();
    const title = page.getByRole("textbox", { name: "Tab name" });
    await title.fill(name);
    await title.press("Enter");
    const tab = ui.tab({ name, exact: true });
    await expect(tab).toHaveAttribute("aria-selected", "true");
    await expect(ui.focusedScreen).toContainText("$");
    const pane = await ui.focusedPaneId();
    if (!pane) throw new Error("Expected an open Codex pane");
    return { tab, pane };
  };
  const observer = await openCodex("Codex observer");
  const observerDraft = "QA-M7-observer-draft";
  await ui.inputOf(ui.pane(observer.pane)).pressSequentially(observerDraft);
  await expect(ui.focusedScreen).toContainText(observerDraft);
  const reviewer = await openCodex("Codex reviewer");
  expect(reviewer.pane).not.toBe(observer.pane);
  const inspector = page.getByRole("region", { name: "Project Inspector" });
  await inspector.getByRole("tab", { name: "Files" }).click();
  await inspector.locator('[data-file-path="README.md"]').click();
  const editor = page.getByRole("region", { name: "Editor: README.md" });
  const contents = editor.getByRole("textbox", { name: "Edit README.md" });
  await expect(contents).toHaveText("# Demo");
  await contents.press("Control+End");
  await page.keyboard.insertText(added + "\n");
  await expect(editor.getByText("Saving", { exact: true })).toBeVisible();
  await inspector.getByRole("tab", { name: "Changes" }).click();
  await expect(inspector.getByText("Working tree clean")).toBeVisible();
  await repository.observedPendingSave;
  expect(await repository.contents()).toBe(original);
  repository.finishSave();
  await expect(editor.getByText(/^Saved \d\d:\d\d$/u)).toBeVisible();
  await expect.poll(repository.contents).toBe(original + added + "\n");

  // The edit is included in the commit; Git's index changes only when it is made.
  await expect(
    inspector.getByRole("checkbox", { name: "Include README.md in the commit", exact: true }),
  ).toBeChecked();
  // Keep the user's uncommitted edit when another client switches branches
  // after the destructive dialog opens, even when both branches share HEAD.
  await inspector.getByRole("treeitem", { name: /^README\.md,/u }).click();
  await inspector.getByRole("button", { name: "Roll back…" }).click();
  const rollback = page.getByRole("dialog", { name: "Roll back 1 file?" });
  await expect(rollback).toContainText("on main");
  await repository.git("switch", "-qc", "other");
  await rollback.getByRole("button", { name: "Roll back", exact: true }).click();
  await expect(inspector.getByText(/Git branch, HEAD or upstream changed/u)).toBeVisible();
  expect(await repository.contents()).toBe(original + added + "\n");
  expect(await repository.git("diff", "--cached", "--name-only")).toBe("");
  await repository.git("switch", "-q", "main");
  await inspector.getByRole("button", { name: "Refresh", exact: true }).click();
  await expect(inspector.getByRole("textbox", { name: "Commit message for main" })).toBeVisible();

  await inspector.getByTitle("README.md", { exact: true }).dblclick();
  const diff = page.getByRole("region", { name: "Diff for README.md" });
  await expect(diff).toContainText("Working tree diff");
  await expect(diff.getByText(added, { exact: false })).toBeVisible();

  const note = "QA-M7-reviewer-only";
  await diff.getByRole("button", { name: "Add note on line 2" }).click();
  await diff.getByRole("textbox", { name: "Note", exact: true }).fill(note);
  await diff.getByRole("button", { name: "Save note", exact: true }).click();
  await expect(diff.getByTestId("diff-note-count")).toHaveText("1 note");
  const receive = () => page.evaluate(() => window.tauminusSentToHost ?? []);
  const before = await receive();
  await diff.getByRole("button", { name: "Send notes", exact: true }).click();
  const review = page.getByRole("dialog", { name: "Send 1 note" });
  await expect(review).toContainText("dev-box");
  await expect(review).toContainText("demo");
  await expect(review.getByTestId("send-notes-preview")).toContainText(note);
  const target = review.getByRole("button", { name: "Target session" });
  await target.click();
  await expect(page.getByRole("option", { name: /Codex observer/u })).toBeVisible();
  await page.getByRole("option", { name: /Codex reviewer/u }).click();
  await expect(target).toContainText("Codex reviewer");
  expect(await receive()).toEqual(before);
  await review.getByRole("button", { name: "Send notes", exact: true }).click();
  await expect
    .poll(async () => (await receive()).slice(before.length))
    .toEqual(["\u001b[200~README.md:L2\n> " + added + "\n" + note + "\u001b[201~"]);
  await expect(diff.getByTestId("diff-note-count")).toHaveText("0 notes");
  await expect(diff).toContainText(added);
  await expect(diff).not.toContainText(note);
  expect(await repository.contents()).toBe(original + added + "\n");
  await reviewer.tab.click();
  await expect(ui.focusedPane).toHaveAttribute(ui.paneIdAttribute, reviewer.pane);
  await expect(ui.focusedScreen).toContainText("README.md:L2");
  await expect(ui.focusedScreen).toContainText(note);
  await observer.tab.click();
  await expect(ui.focusedPane).toHaveAttribute(ui.paneIdAttribute, observer.pane);
  await expect(ui.focusedScreen).toContainText(observerDraft);
  await expect(ui.focusedScreen).not.toContainText(note);
  const commitMessage = inspector.getByRole("textbox", { name: "Commit message for main" });
  await expect(commitMessage).toHaveValue("");
  await commitMessage.fill(message);
  await inspector.getByRole("button", { name: "Commit", exact: true }).click();
  await expect(inspector.getByText("Working tree clean")).toBeVisible();
  expect((await repository.git("log", "-1", "--format=%B")).trimEnd()).toBe(message);
  expect(await repository.git("show", "HEAD:README.md")).toBe(original + added + "\n");
});
