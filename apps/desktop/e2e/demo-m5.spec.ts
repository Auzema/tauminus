// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test } from "@playwright/test";
import { frame } from "./pages/index.ts";
import type { AgentRowView } from "../src/ipc/agents.ts";
import type { FakeAgents } from "../src/ipc/fake-agents.ts";

test("M5 keeps the agent in its tab, answers its question and opens its completed turn", async ({
  page,
}) => {
  test.slow();
  await page.addInitScript(() => {
    globalThis.tauminusSeed = {
      groups: [],
      hosts: [{ id: "demo", label: "demo", address: "reconnect.test" }],
      projects: [{ host: "demo", name: "sample", path: "/srv/sample" }],
    };
  });
  await page.goto("/");
  const ui = frame(page);
  await ui.connectHost("demo");
  await expect(ui.focusedScreen).toContainText("Welcome to reconnect.test");
  const fixturePath = "/src/ipc/fake-agents.ts";
  await page.evaluate(async (path) => {
    const { fakeInventory }: { fakeInventory: { run(host: string): Promise<unknown> } } =
      await import(path);
    await fakeInventory.run("demo");
  }, "/src/ipc/fake-preflight.ts");
  await ui.project("sample").click();
  await page.getByLabel("New tab", { exact: true }).click();
  await page.getByRole("menuitem", { name: "Codex", exact: true }).click();
  await expect
    .poll(() =>
      page.evaluate(async (path) => {
        const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
        return fakeAgents.starts;
      }, fixturePath),
    )
    .toMatchObject([{ hostId: "demo", cli: "codex", folder: "/srv/sample" }]);
  const key = await page.evaluate(async (path) => {
    const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
    const [row] = fakeAgents.rows();
    if (!row) throw new Error("launcher did not create an agent");
    return row.key;
  }, fixturePath);
  const report = (update: Partial<AgentRowView>) =>
    page.evaluate(
      async ({ path, key: target, update: patch }) => {
        const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
        fakeAgents.report(target, patch);
      },
      { path: fixturePath, key, update },
    );
  const region = page.getByRole("region", { name: "Agents", exact: true });
  await report({ activity: "working", source: "hook" });
  await expect(region.getByRole("button", { name: /Codex.*Working/u })).toBeVisible();
  await report({ activity: "needsInput", inputKind: "permission", source: "hook" });
  await page.evaluate(
    async ({ path, key: launched }) => {
      const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
      const waiting = { ...launched, instance: "plain:201" };
      const working = { ...launched, instance: "plain:202" };
      fakeAgents.restore(waiting, "claude-code");
      fakeAgents.restore(working, "gemini-cli");
      fakeAgents.report(waiting, {
        activity: "needsInput",
        inputKind: "permission",
        source: "hook",
      });
      fakeAgents.report(working, { activity: "working", source: "hook" });
    },
    { path: fixturePath, key },
  );
  const waiting = region.getByRole("button", { name: /Codex.*Needs input/u });
  await expect(waiting).toHaveCount(1);
  await expect(
    region.getByRole("button", { name: "Agents", exact: true }),
  ).toHaveAccessibleDescription(/2 needs? input/u);
  await expect(
    page
      .getByRole("contentinfo", { name: "Status bar" })
      .getByRole("button", { name: /^2 needs? input$/u }),
  ).toBeVisible();
  await page.getByRole("button", { name: "Collapse sidebar", exact: true }).click();
  await expect(page.getByRole("button", { name: /^Agents, 2 needs? input$/u })).toBeVisible();
  await page
    .getByRole("banner")
    .getByRole("button", { name: "Search commands", exact: true })
    .click();
  await page.getByRole("combobox").fill("Needs input");
  await expect(page.getByRole("option", { name: /Needs input 2 needs? input/iu })).toBeVisible();
  await page.keyboard.press("Escape");
  await page
    .getByRole("banner")
    .getByRole("button", { name: "Expand sidebar", exact: true })
    .click();
  await expect(ui.tabs).toHaveCount(1);
  await expect(ui.tabs).toHaveAttribute("data-lifecycle", "connection");
  await expect(ui.tabs).toContainText("Needs input");
  await expect(ui.tabs).toHaveAttribute("aria-selected", "true");
  const agentTab = await ui.tabs.getAttribute("data-tab-id");
  if (!agentTab) throw new Error("the agent's tab has no id");
  await ui.project("Home").click();
  await waiting.click();
  await expect(ui.tabs).toHaveAttribute("data-tab-id", agentTab);
  await ui.terminalInput.focus();
  await ui.run("ask Continue the fixture?");
  await ui.run("continue");
  await expect(ui.focusedScreen).toContainText("answer: continue");
  await ui.project("Home").click();
  await report({
    activity: "idle",
    inputKind: null,
    result: "completed",
    unseen: true,
    source: "hook",
    explanation: {
      confirmed: {
        source: "hook",
        text: "Codex finished reading sample.",
        observedMs: 1_700_000_000_000,
        rule: null,
        version: null,
      },
      cause: null,
      disagreement: null,
    },
  });
  await expect(
    region.getByRole("button", { name: "Agents", exact: true }),
  ).toHaveAccessibleDescription(/1 needs? input/u);
  const completed = region.getByRole("button", { name: /Codex.*Completed/u });
  await expect(completed).toHaveAccessibleName(/Not opened yet/u);
  await completed.click();
  await expect(ui.tabs).toHaveCount(1);
  await expect(ui.tabs).toHaveAttribute("data-tab-id", agentTab);
  await expect(ui.tabs).toHaveAttribute("aria-selected", "true");
  await expect(completed).not.toHaveAccessibleName(/Not opened yet/u);
  await ui.tabList.getByRole("button", { name: /^More actions/u }).click();
  await page.getByRole("menuitem", { name: "Session", exact: true }).click();
  await page.getByRole("menuitem", { name: "Session Info", exact: true }).click();
  const dialog = page.getByRole("dialog");
  const status = dialog.getByRole("region", { name: "Agent status", exact: true });
  await expect(status.getByRole("heading", { name: "Explain status", exact: true })).toBeVisible();
  await expect(status.getByText("Completed", { exact: true })).toBeVisible();
  await expect(status.getByLabel("Evidence", { exact: true })).toHaveText(
    "Codex finished reading sample.",
  );
  await expect(status.getByText("Agent hook", { exact: true })).toBeVisible();
  await page.keyboard.press("Escape");
  await expect(dialog).toHaveCount(0);
  const starts = await page.evaluate(async (path) => {
    const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
    return fakeAgents.starts.length;
  }, fixturePath);
  expect(starts).toBe(1);
});
