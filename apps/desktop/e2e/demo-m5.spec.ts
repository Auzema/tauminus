// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, test, type Page } from "@playwright/test";
import { frame } from "./pages/index.ts";
import type { AgentRowView } from "../src/ipc/agents.ts";
import type { FakeAgents } from "../src/ipc/fake-agents.ts";

test("M5 keeps the agent across detach, answers its question and opens its completed turn", async ({
  page,
}) => {
  test.slow();
  await page.addInitScript(() => {
    localStorage.setItem(
      "e2e.tauminus.settings",
      JSON.stringify({ hosts: { demo: { "agents.defaultRuntime": "tmux" } } }),
    );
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
  await page.evaluate(
    async (paths) => {
      const { fakeInventory }: { fakeInventory: { run(host: string): Promise<unknown> } } =
        await import(paths.inventory);
      await fakeInventory.run("demo");
      const { fakeAgents }: { fakeAgents: FakeAgents } = await import(paths.agents);
      fakeAgents.trackHooks("demo");
    },
    { agents: fixturePath, inventory: "/src/ipc/fake-preflight.ts" },
  );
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
      const waiting = { ...launched, runtimeId: "$201" };
      const working = { ...launched, runtimeId: "$202" };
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
  await expect(ui.tabs).toHaveAttribute("data-lifecycle", "persistent");
  await expect(ui.tabs).toContainText("Needs input");
  await expect(ui.tabs).toHaveAttribute("aria-selected", "true");
  await ui.tabList
    .locator('[data-tab-wrap][data-selected="true"]')
    .getByRole("button", { name: /^Close /u })
    .click();
  await ui.closeTabDialog.getByRole("button", { name: "Detach", exact: true }).click();
  await expect(ui.closeTabDialog).toHaveCount(0);
  await expect(ui.tabs).toHaveCount(0);
  await expect(waiting).toHaveCount(1);
  await waiting.click();
  await expect(ui.tabs).toHaveCount(1);
  const reopenedTab = await ui.tabs.getAttribute("data-tab-id");
  if (!reopenedTab) throw new Error("reattached tab has no id");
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
  await expect(ui.tabs).toHaveAttribute("data-tab-id", reopenedTab);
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

async function openWorkerProject(page: Page) {
  await page.addInitScript(() => {
    localStorage.setItem(
      "e2e.tauminus.settings",
      JSON.stringify({
        hosts: { demo: { "agents.defaultRuntime": "tmux" } },
      }),
    );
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
  await page.evaluate(async (path) => {
    const { fakeInventory }: { fakeInventory: { run(host: string): Promise<unknown> } } =
      await import(path);
    await fakeInventory.run("demo");
  }, "/src/ipc/fake-preflight.ts");
  await ui.project("sample").click();

  return ui;
}

test("the phone launcher keeps worktree and worker access selected until an agent starts", async ({
  page,
}) => {
  await openWorkerProject(page);
  await page.setViewportSize({ width: 390, height: 844 });
  await page
    .getByRole("navigation", { name: "Workspace views" })
    .getByRole("button", { name: "Terminal", exact: true })
    .click();
  await page.getByRole("button", { name: "New tab", exact: true }).click();
  const launcher = page.getByRole("main", { name: "New tab" });
  const consent = launcher.getByRole("checkbox", { name: /Allow worktrees and workers/u });
  await expect(consent).not.toBeChecked();
  await consent.click();
  await expect(consent).toBeChecked();
  await launcher.getByRole("button", { name: /^Codex\b/u }).click();
  await expect(launcher).toHaveCount(0);
  await expect
    .poll(() =>
      page.evaluate(async (path) => {
        const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
        return fakeAgents.starts.map(({ cli, orchestration }) => ({ cli, orchestration }));
      }, "/src/ipc/fake-agents.ts"),
    )
    .toEqual([{ cli: "codex", orchestration: {} }]);
});

test("the project launcher opts in to worktrees and workers for one tmux run", async ({ page }) => {
  test.slow();
  const ui = await openWorkerProject(page);
  const newTab = page.getByLabel("New tab", { exact: true });
  const choice = page.getByRole("menuitemcheckbox", { name: "Allow worktrees and workers" });
  const codex = page.getByRole("menuitem", { name: "Codex", exact: true });
  const flags = () =>
    page.evaluate(async (path) => {
      const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
      return fakeAgents.starts.map((request) => ({
        host: request.hostId,
        project: request.projectId,
        folder: request.folder,
        cli: request.cli,
        orchestration: request.orchestration ?? null,
      }));
    }, "/src/ipc/fake-agents.ts");
  await newTab.click();
  await expect(choice).not.toBeChecked();
  await choice.focus();
  await choice.press("Space");
  await expect(choice).toBeChecked();
  await codex.click();
  const target = { host: "demo", project: expect.any(String), folder: "/srv/sample", cli: "codex" };
  await expect.poll(flags).toEqual([{ ...target, orchestration: {} }]);
  await expect(ui.tabs).toHaveAttribute("data-lifecycle", "persistent");
  await expect(ui.tabs).toHaveAttribute("aria-selected", "true");

  await page.evaluate(async (path) => {
    const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
    const read = fakeAgents.orchestrationActive.bind(fakeAgents);
    const revoke = fakeAgents.revokeOrchestration.bind(fakeAgents);
    sessionStorage.setItem("fixture.readGrantError", "1");
    fakeAgents.orchestrationActive = (session) =>
      sessionStorage.getItem("fixture.readGrantError")
        ? Promise.reject(new Error("Status unavailable"))
        : read(session);
    fakeAgents.revokeOrchestration = () => {
      fakeAgents.revokeOrchestration = revoke;
      return Promise.reject(new Error("Request interrupted"));
    };
  }, "/src/ipc/fake-agents.ts");
  const { dialog } = await openSessionAccess(page);
  await expect(dialog.getByRole("alert")).toContainText("Status unavailable");
  await page.evaluate(() => sessionStorage.removeItem("fixture.readGrantError"));
  await dialog.getByRole("button", { name: "Retry checking access" }).click();
  const revoke = dialog.getByRole("button", { name: "Revoke worktree and worker access" });
  await revoke.press("Enter");
  await expect(dialog.getByRole("alert")).toContainText("Request interrupted");
  await dialog.getByRole("button", { name: "Retry revoking access" }).press("Enter");
  const result = dialog
    .getByRole("status")
    .filter({ hasText: "Worktree and worker access revoked." });
  await expect(result).toBeVisible();
  await expect(result).toBeFocused();
  await expect(dialog.getByRole("alert")).toHaveCount(0);
  await page.keyboard.press("Escape");

  await newTab.click();
  await expect(choice).not.toBeChecked();
  await choice.click();
  await choice.click();
  await expect(choice).not.toBeChecked();
  await codex.click();
  await expect.poll(flags).toEqual([
    { ...target, orchestration: {} },
    { ...target, orchestration: null },
  ]);
});

async function openSessionAccess(page: Page) {
  await frame(page)
    .tabList.getByRole("button", { name: /^More actions/u })
    .last()
    .click();
  await page.getByRole("menuitem", { name: "Session", exact: true }).click();
  await page.getByRole("menuitem", { name: "Session Info", exact: true }).click();
  const dialog = page.getByRole("dialog");
  const close = dialog
    .getByRole("button", { name: "Close", exact: true })
    .filter({ hasText: "Close" });
  return { dialog, close };
}

for (const outcome of ["active", "inactive", "active after tabbing away"] as const) {
  test(`Session info keeps keyboard focus when an access retry returns ${outcome}`, async ({
    page,
  }) => {
    test.slow();
    const ui = await openWorkerProject(page);
    await page.getByLabel("New tab", { exact: true }).click();
    await page.getByRole("menuitem", { name: "Codex", exact: true }).click();
    await expect(ui.tabs).toHaveAttribute("data-lifecycle", "persistent");

    const fixturePath = "/src/ipc/fake-agents.ts";
    await page.evaluate(async (path) => {
      const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
      fakeAgents.orchestrationActive = () => Promise.reject(new Error("Status unavailable"));
    }, fixturePath);
    const { dialog, close } = await openSessionAccess(page);
    await expect(dialog.getByRole("alert")).toContainText("Status unavailable");
    await expect(close).toBeFocused();
    const active = outcome !== "inactive";
    await page.evaluate(
      async ({ path, grantActive }) => {
        const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
        const response = new Promise<boolean>((resolve) =>
          window.addEventListener("finish-access-check", () => resolve(grantActive), {
            once: true,
          }),
        );
        fakeAgents.orchestrationActive = () => response;
      },
      { path: fixturePath, grantActive: active },
    );
    await page.keyboard.press("Tab");
    await page.keyboard.press("Tab");
    await expect(dialog.getByRole("button", { name: "Retry checking access" })).toBeFocused();
    await page.keyboard.press("Enter");
    const status = dialog.getByRole("status");
    await expect(status.filter({ hasText: "Checking worktree and worker access" })).toBeFocused();

    const tabAway = outcome === "active after tabbing away";
    if (tabAway) await page.keyboard.press("Tab");
    await page.evaluate(() => window.dispatchEvent(new Event("finish-access-check")));
    const result = active
      ? dialog.getByRole("button", { name: "Revoke worktree and worker access" })
      : status.filter({ hasText: "Worktree and worker access is inactive." });
    await expect(result).toBeVisible();
    if (tabAway) {
      await expect(close).toBeFocused();
    } else {
      await expect(result).toBeFocused();
    }
  });
}

test("Session info keeps focus on Close when revocation finishes after tabbing away", async ({
  page,
}) => {
  test.slow();
  const ui = await openWorkerProject(page);
  await page.getByLabel("New tab", { exact: true }).click();
  await page.getByRole("menuitemcheckbox", { name: "Allow worktrees and workers" }).click();
  await page.getByRole("menuitem", { name: "Codex", exact: true }).click();
  await expect(ui.tabs).toHaveAttribute("data-lifecycle", "persistent");
  await page.evaluate(async (path) => {
    const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
    const revoke = fakeAgents.revokeOrchestration.bind(fakeAgents);
    const pending = new Promise<void>((resolve) =>
      window.addEventListener("finish-access-revocation", () => resolve(), { once: true }),
    );
    fakeAgents.revokeOrchestration = async (session) => {
      await pending;
      return revoke(session);
    };
  }, "/src/ipc/fake-agents.ts");
  const { dialog, close } = await openSessionAccess(page);
  const revoke = dialog.getByRole("button", { name: "Revoke worktree and worker access" });
  await expect(revoke).toBeVisible();
  await expect(close).toBeFocused();
  await page.keyboard.press("Tab");
  await page.keyboard.press("Tab");
  await expect(revoke).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(revoke).toHaveAttribute("aria-disabled", "true");
  await expect(revoke).toBeFocused();
  await page.keyboard.press("Tab");
  await expect(close).toBeFocused();
  await page.evaluate(() => window.dispatchEvent(new Event("finish-access-revocation")));
  await expect(
    dialog.getByRole("status").filter({ hasText: "Worktree and worker access revoked." }),
  ).toBeVisible();
  await expect(close).toBeFocused();
});

test("retry attaching a granted parent reuses its original tmux session", async ({ page }) => {
  test.slow();
  const ui = await openWorkerProject(page);
  const newTab = page.getByLabel("New tab", { exact: true });
  const choice = page.getByRole("menuitemcheckbox", { name: "Allow worktrees and workers" });
  const codex = page.getByRole("menuitem", { name: "Codex", exact: true });
  await newTab.click();
  await choice.click();
  await page.evaluate(() => {
    globalThis.tauminusInventory = { fail: Array<string>(32).fill("Inventory unavailable") };
  });
  await codex.click();
  await expect(page.getByText(/To retry attaching this session/u)).toBeVisible();
  const evidence = () =>
    page.evaluate(async (path) => {
      const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
      return {
        requests: fakeAgents.starts.map((start) => start.orchestration),
        rows: fakeAgents.rows().map((row) => row.key),
      };
    }, "/src/ipc/fake-agents.ts");
  const before = await evidence();
  expect(before.requests).toEqual([{}]);
  expect(before.rows).toHaveLength(1);
  const original = before.rows[0];
  if (!original) throw new Error("The approved parent session is missing.");
  await newTab.click();
  await expect(choice).not.toBeChecked();
  const retry = page.getByRole("menuitem", { name: "Retry attaching Codex", exact: true });
  await expect(retry).toHaveAccessibleDescription(/Worktrees and workers enabled/u);
  await expect(codex).toHaveAttribute("aria-disabled", "true");
  await page.evaluate(async (path) => {
    const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
    const read = fakeAgents.orchestrationActive.bind(fakeAgents);
    fakeAgents.orchestrationActive = () => {
      fakeAgents.orchestrationActive = read;
      return Promise.reject(new Error("Status unavailable"));
    };
  }, "/src/ipc/fake-agents.ts");
  await retry.click();
  await expect(page.getByText(/Worktree and worker access could not be verified/u)).toBeVisible();
  await newTab.click();
  await expect(retry).toHaveAccessibleDescription(
    original.runtimeId +
      " · Worktree and worker access could not be verified. Check Session Info for this session.",
  );
  await page.evaluate(() => {
    globalThis.tauminusInventory = undefined;
  });
  await retry.click();
  await expect(ui.tabs).toHaveAttribute("data-lifecycle", "persistent");
  await expect
    .poll(() => page.evaluate(() => window.tauminusFakeRuntime?.commands() ?? []))
    .toContain("attach " + original.runtimeId);
  await expect.poll(evidence).toEqual({ requests: [{}], rows: [original] });
  await newTab.click();
  await expect(retry).toHaveCount(0);
  await expect(codex).toBeEnabled();
});

test("recovering an interrupted parent attaches its original session with access inactive", async ({
  page,
}) => {
  test.slow();
  const ui = await openWorkerProject(page);
  const agentsPath = "/src/ipc/fake-agents.ts";
  await page.evaluate(async (path) => {
    const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
    const start = fakeAgents.start.bind(fakeAgents);
    fakeAgents.start = async (request) => {
      const original = await start(request);
      await fakeAgents.revokeOrchestration(original);
      // The remote session survived. The next exact start returns its key.
      fakeAgents.start = async (retry) => {
        if (JSON.stringify(retry) !== JSON.stringify(request))
          throw new Error("Expected the original start request.");
        fakeAgents.start = start;
        return { ...original, orchestrationActive: false };
      };
      throw new Error("SSH disconnected before worktree and worker access was registered.");
    };
  }, agentsPath);
  const newTab = page.getByLabel("New tab", { exact: true });
  const choice = page.getByRole("menuitemcheckbox", { name: "Allow worktrees and workers" });
  const codex = page.getByRole("menuitem", { name: "Codex", exact: true });
  const sessions = () =>
    page.evaluate(async (path) => {
      const { fakeAgents }: { fakeAgents: FakeAgents } = await import(path);
      return Promise.all(
        fakeAgents.rows().map(async ({ key }) => ({
          session: key.runtimeId,
          active: await fakeAgents.orchestrationActive(key),
        })),
      );
    }, agentsPath);
  await newTab.click();
  await choice.click();
  await codex.click();
  await expect(page.getByText(/SSH disconnected before worktree and worker access/u)).toBeVisible();
  const [original] = await sessions();
  if (!original) throw new Error("Missing the original remote tmux session.");
  expect(original.active).toBe(false);
  await newTab.click();
  await expect(choice).not.toBeChecked();
  await choice.click();
  await page.evaluate(() => {
    globalThis.tauminusInventory = { fail: Array<string>(32).fill("Inventory unavailable") };
  });
  await codex.click();
  await expect(page.getByText(/To retry attaching this session/u)).toBeVisible();
  await newTab.click();
  const retry = page.getByRole("menuitem", { name: "Retry attaching Codex", exact: true });
  const inactive =
    "Worktree and worker access is inactive. Start a new run and approve access to enable it.";
  await expect(retry).toHaveAccessibleDescription(original.session + " · " + inactive);
  await expect(codex).toHaveAttribute("aria-disabled", "true");
  await page.evaluate(() => {
    globalThis.tauminusInventory = undefined;
  });
  await retry.click();
  await expect(ui.tabs).toHaveAttribute("data-lifecycle", "persistent");
  await expect
    .poll(() => page.evaluate(() => window.tauminusFakeRuntime?.commands() ?? []))
    .toContain("attach " + original.session);
  await expect(
    page.getByText(`Opened Codex session ${original.session}. ${inactive}`, { exact: true }),
  ).toBeVisible();
  await expect.poll(sessions).toEqual([original]);
  await newTab.click();
  await expect(retry).toHaveCount(0);
  await expect(choice).not.toBeChecked();
  await choice.click();
  await codex.click();
  await expect
    .poll(sessions)
    .toEqual(expect.arrayContaining([original, { session: expect.any(String), active: true }]));
  const runs = await sessions();
  expect(runs).toHaveLength(2);
  expect(new Set(runs.map((run) => run.session)).size).toBe(2);
});
