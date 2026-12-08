// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import type { Seed } from "../src/ipc/fake-seed.ts";
import { GROUPS, HOSTS } from "./fixtures/index.ts";
import { demoRepository } from "./fixtures/demo-repository.ts";
import { frame } from "./pages/index.ts";

test("M7 saves README on dev-box, stages its edited line, and commits it", async ({
  page,
}, info) => {
  test.slow();
  const folder = "/demo";
  const original = "# Demo\n";
  const added = "Document the editor workflow.";
  const message = "Document the editor workflow";
  const repository = await demoRepository(page, info.outputPath("demo"), original);
  const seed: Seed = {
    groups: GROUPS.slice(0, 1),
    hosts: HOSTS.slice(0, 1),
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
  await ui.project("demo").click();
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

  await inspector.getByRole("checkbox", { name: "Stage README.md", exact: true }).click();
  const staged = inspector.getByRole("region", { name: "Staged", exact: true });
  await expect(staged.getByRole("checkbox", { name: "Unstage README.md" })).toBeChecked();
  await staged.getByTitle("README.md", { exact: true }).click();
  const diff = page.getByRole("region", { name: "Diff for README.md" });
  await expect(diff).toContainText("Staged diff");
  await expect(diff.getByText(added, { exact: false })).toBeVisible();

  await inspector.getByRole("textbox", { name: "Commit message for main" }).fill(message);
  await inspector.getByRole("button", { name: "Commit (1)" }).click();
  await expect(inspector.getByText("Working tree clean")).toBeVisible();
  expect(await repository.git("log", "-1", "--format=%s")).toBe(message + "\n");
  expect(await repository.git("show", "HEAD:README.md")).toBe(original + added + "\n");
});
