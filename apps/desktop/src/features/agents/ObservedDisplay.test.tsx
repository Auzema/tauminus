// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import type { AgentsClient } from "@/ipc/agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeObservedAgents } from "@/ipc/fake-observed-agents.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { ObservedAgentView } from "@/ipc/observed-agents.ts";
import { paneIds } from "@/features/workspace/layout.ts";
import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { RUN_GONE } from "./run-activation.ts";

let source: FakeObservedAgents;
const shells: Workbench[] = [];

beforeEach(() => {
  fakeAgents.reset();
  source = new FakeObservedAgents();
});
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

function observed(patch: Partial<ObservedAgentView> & { sessionId: string }): ObservedAgentView {
  return {
    observationId: `o${patch.sessionId}`,
    generation: 1,
    cliId: "claude-code",
    activity: "unknown",
    inputKind: null,
    result: null,
    source: null,
    stale: false,
    revision: 1,
    ...patch,
  };
}

async function boot(agentSessions: AgentsClient = fakeAgents) {
  const shell = new Workbench({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    agentSessions,
    observedAgents: source,
    userAgent: "test",
    storage: undefined,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(shell);
  shell.windowLayout.setSidebar({ form: "tree", width: 300 });
  await render(
    <div style={{ width: 1400, height: 700 }}>
      <Root shell={shell} />
    </div>,
  );
  return shell;
}

/**
 * The running session of every pane, in tab order then pane order. A tab's
 * panes start when it is first shown, so each tab is shown once and the
 * tab that was active is shown again.
 */
async function sessions(shell: Workbench, count: number): Promise<string[]> {
  const read = () =>
    shell.workspace
      .getSnapshot()
      .tabs.flatMap((tab) => paneIds(tab.root))
      .map((pane) => shell.workspace.terminal(pane))
      .filter((terminal) => terminal?.getStatus().kind === "running")
      .map((terminal) => terminal!.sessionId!);
  const active = shell.workspace.activeTab;
  for (const tab of shell.workspace.getSnapshot().tabs) {
    shell.workspace.activateTab(tab.id);
    // oxlint-disable-next-line no-await-in-loop -- each tab starts when shown
    await vi.waitFor(
      () =>
        expect(
          paneIds(tab.root).every(
            (pane) => shell.workspace.terminal(pane)?.getStatus().kind === "running",
          ),
        ).toBe(true),
      { timeout: 10_000 },
    );
  }
  if (active) shell.workspace.activateTab(active.id);
  await vi.waitFor(() => expect(read()).toHaveLength(count), { timeout: 10_000 });
  return read();
}

const agents = () => page.getByRole("region", { name: "Agents" });
const observedRows = () => agents().getByRole("button", { name: /found in terminal/ });

it("lists a run in a background tab once, under the name the user gave the tab, and focuses it on click", async () => {
  const shell = await boot();
  shell.workspace.newTab(HOME_TERMINAL);
  const background = shell.workspace.activeTab!;
  shell.workspace.renameTab(background.id, "build shell");
  shell.workspace.newTab(HOME_TERMINAL);
  const [first] = await sessions(shell, 2);
  const front = shell.workspace.activeTab!;
  expect(front.id).not.toBe(background.id);

  source.put(observed({ sessionId: first! }));
  const row = agents().getByRole("button", {
    name: "build shell. Claude Code, found in terminal. Unknown",
    exact: true,
  });
  await expect.element(row).toBeVisible();
  await expect.element(observedRows()).toHaveLength(1);
  // The explanation is its description and its tooltip.
  expect(row.element().getAttribute("data-tip")).toContain(
    "No status report: activity is unknown.",
  );
  await expect
    .element(row)
    .toHaveAccessibleDescription(/Tauminus did not start it, so it can only show and focus it\./);
  // The background tab names its run by its own status icon; the name stays the user's.
  const tab = page.getByRole("tab", { name: "build shell", exact: true });
  await expect.element(tab).toHaveAccessibleDescription(/Unknown/);
  // Unknown activity is static: the dashed ring, never the spinner.
  expect(tab.element().querySelector(".tm-spinner")).toBeNull();

  // Appearing took no focus from the front tab.
  expect(shell.workspace.activeTab?.id).toBe(front.id);
  await row.click();
  expect(shell.workspace.activeTab?.id).toBe(background.id);
  expect(shell.workspace.activeTab?.focused).toBe(background.focused);
  await expect.element(tab).toBeVisible();
  expect(shell.workspace.getSnapshot().tabs.find((t) => t.id === background.id)?.name).toBe(
    "build shell",
  );
});

it("shows managed and observed runs side by side, controls on the managed row only", async () => {
  const shell = await boot();
  expect(
    shell.tabs.openPlainAgent(
      { cli: "codex", hostId: null, projectId: null, folder: null, executable: null, args: [] },
      "Codex",
      "This computer",
    ).ok,
  ).toBe(true);
  shell.workspace.newTab(HOME_TERMINAL);
  const [managedSession, plainSession] = await sessions(shell, 2);
  // A row for the managed pane's own session is the managed row's: it never shows twice.
  source.put(observed({ sessionId: managedSession!, observationId: "dup" }));
  source.put(observed({ sessionId: plainSession!, cliId: "codex" }));

  await expect.element(observedRows()).toHaveLength(1);
  const items = agents().getByRole("listitem");
  await vi.waitFor(() => expect(items.elements()).toHaveLength(2));
  // The managed row keeps its menu; the observed row has none.
  await expect.element(agents().getByRole("button", { name: /^Actions for/ })).toHaveLength(1);
  const observedItem = observedRows().element().closest("li")!;
  expect(observedItem.querySelector("[aria-haspopup]")).toBeNull();
  expect(observedItem.querySelectorAll("button")).toHaveLength(1);
  expect(observedItem.textContent).not.toMatch(/Cancel|Send|Restart|Resume|Mute/);
});

it("keeps two panes with the same CLI apart and offers their attention from the other pane", async () => {
  const shell = await boot();
  shell.workspace.newTab(HOME_TERMINAL);
  shell.workspace.split("row");
  shell.workspace.split("row");
  const [a, b, c] = await sessions(shell, 3);
  const tab = shell.workspace.activeTab!;
  const [paneA, paneB, paneC] = paneIds(tab.root);
  shell.workspace.focusPane(paneA!);
  source.put(observed({ sessionId: a! }));
  source.put(observed({ sessionId: b! }));
  await expect.element(observedRows()).toHaveLength(2);
  await expect
    .element(agents().getByRole("button", { name: /, pane 1\. Claude Code/ }))
    .toBeVisible();
  await expect
    .element(agents().getByRole("button", { name: /, pane 2\. Claude Code/ }))
    .toBeVisible();

  // One pane waiting: the tab keeps the focused pane's icon and offers the other.
  source.put(
    observed({ sessionId: b!, activity: "needsInput", inputKind: "question", revision: 2 }),
  );
  const go = page.getByRole("button", {
    name: "Go to Claude Code in pane 2: Needs input: question",
    exact: true,
  });
  await expect.element(go).toBeVisible();
  const strip = page.getByRole("tab").first();
  await expect.element(strip).toHaveAccessibleDescription(/^Unknown/);
  await go.click();
  expect(shell.workspace.activeTab?.focused).toBe(paneB);

  // Two other panes waiting: a chooser. One exits while it is open.
  shell.workspace.focusPane(paneA!);
  source.put(observed({ sessionId: c!, activity: "needsInput", inputKind: "permission" }));
  const choose = page.getByRole("button", { name: "2 agents in other panes need input" });
  await choose.click();
  const menu = page.getByRole("menu", { name: /Agents that need input in/ });
  await expect.element(menu.getByRole("menuitem")).toHaveLength(2);
  source.remove(`o${c}`);
  await expect.element(menu.getByRole("menuitem")).toHaveLength(1);
  await menu.getByRole("menuitem", { name: /pane 2/ }).click();
  expect(shell.workspace.activeTab?.focused).toBe(paneB);
  expect(paneC).toBeDefined();
});

it("drops a replaced run from an open chooser and never routes to the replacement", async () => {
  const shell = await boot();
  const toasts: string[] = [];
  shell.onToast((message) => toasts.push(message));
  shell.workspace.newTab(HOME_TERMINAL);
  shell.workspace.split("row");
  shell.workspace.split("row");
  const [, b, c] = await sessions(shell, 3);
  const tab = shell.workspace.activeTab!;
  const [paneA, , paneC] = paneIds(tab.root);
  shell.workspace.focusPane(paneA!);
  source.put(observed({ sessionId: b!, activity: "needsInput" }));
  source.put(observed({ sessionId: c!, activity: "needsInput" }));
  await page.getByRole("button", { name: "2 agents in other panes need input" }).click();
  const menu = page.getByRole("menu", { name: /Agents that need input in/ });
  await expect.element(menu.getByRole("menuitem")).toHaveLength(2);
  // The run in pane 2 exits and another starts there under a new id.
  const old = { observationId: `o${b}`, generation: 1 };
  source.remove(old.observationId);
  source.put(observed({ sessionId: b!, observationId: "new", generation: 2 }));
  await expect.element(menu.getByRole("menuitem")).toHaveLength(1);
  // A pick made for the old run, as a click that raced the update would carry.
  const { activateRun } = await import("./run-activation.ts");
  expect(activateRun(shell, { kind: "observed", ref: old })).toBe(false);
  expect(toasts).toEqual([RUN_GONE]);
  expect(shell.workspace.activeTab?.focused).toBe(paneA);
  await menu.getByRole("menuitem", { name: /pane 3/ }).click();
  expect(shell.workspace.activeTab?.focused).toBe(paneC);
});

it("follows panes that move while the chooser is open, within a tab and into another", async () => {
  const shell = await boot();
  shell.workspace.newTab(HOME_TERMINAL);
  shell.workspace.split("row");
  shell.workspace.split("row");
  const tab = shell.workspace.activeTab!;
  shell.workspace.newTab(HOME_TERMINAL);
  const other = shell.workspace.activeTab!;
  const [, b, c, d] = await sessions(shell, 4);
  const [paneA, paneB] = paneIds(tab.root);
  const [paneD] = paneIds(other.root);
  shell.workspace.activateTab(tab.id);
  shell.workspace.focusPane(paneA!);
  source.put(observed({ sessionId: b!, activity: "needsInput" }));
  source.put(observed({ sessionId: c!, activity: "needsInput" }));
  source.put(observed({ sessionId: d!, activity: "needsInput" }));
  await page.getByRole("button", { name: "2 agents in other panes need input" }).click();
  const menu = page.getByRole("menu", { name: /Agents that need input in/ });
  await expect.element(menu.getByRole("menuitem")).toHaveLength(2);
  // Pane 1 and pane 2 swap places; the run in pane B is now pane 1.
  shell.workspace.movePane("right");
  await expect.element(menu.getByRole("menuitem", { name: /pane 1/ })).toBeVisible();
  await menu.getByRole("menuitem", { name: /pane 1/ }).click();
  expect(shell.workspace.activeTab?.focused).toBe(paneB);

  // The other tab's pane joins this tab: its run goes with its session.
  const ref = { observationId: `o${d}`, generation: 1 };
  expect(shell.observedRuns.resolve(ref)?.tabId).toBe(other.id);
  expect(shell.workspace.mergeTab(other.id, tab.id, "row").ok).toBe(true);
  await vi.waitFor(() => expect(shell.observedRuns.resolve(ref)?.tabId).toBe(tab.id));
  expect(shell.observedRuns.resolve(ref)?.pane).toBe(paneD);
});

it("refuses a gone run without moving focus", async () => {
  const shell = await boot();
  const toasts: string[] = [];
  shell.onToast((message) => toasts.push(message));
  shell.workspace.newTab(HOME_TERMINAL);
  shell.workspace.newTab(HOME_TERMINAL);
  const [first] = await sessions(shell, 2);
  const front = shell.workspace.activeTab!;
  source.put(observed({ sessionId: first! }));
  const row = observedRows();
  await expect.element(row).toBeVisible();
  const { activateRun } = await import("./run-activation.ts");
  source.remove(`o${first}`);
  expect(
    activateRun(shell, { kind: "observed", ref: { observationId: `o${first}`, generation: 1 } }),
  ).toBe(false);
  expect(toasts).toContain(RUN_GONE);
  expect(shell.workspace.activeTab?.id).toBe(front.id);
  await expect.element(row).not.toBeInTheDocument();
});

it("silences stale attention and clears indicators on removal and replacement", async () => {
  const shell = await boot();
  shell.workspace.newTab(HOME_TERMINAL);
  shell.workspace.split("row");
  const [a, b] = await sessions(shell, 2);
  const tab = shell.workspace.activeTab!;
  shell.workspace.focusPane(paneIds(tab.root)[0]!);
  source.put(observed({ sessionId: b!, activity: "needsInput", stale: true }));
  const row = agents().getByRole("button", { name: /found in terminal/ });
  await expect.element(row).toHaveAccessibleName(/Needs input\. Last known$/);
  // Stale: grouped as Unknown, and no way to it from the tab as attention.
  await expect.element(agents().getByRole("heading", { name: "Unknown (1)" })).toBeVisible();
  expect(page.getByRole("button", { name: /^Go to / }).elements()).toHaveLength(0);

  // A replacement in pane 1: the old run's icon goes, the new one shows.
  source.replay("replacement", { 1: a! }, 1);
  const strip = page.getByRole("tab").first();
  await expect.element(strip).toHaveAccessibleDescription(/^Unknown/);
  source.replay("replacement", { 1: a! });
  await vi.waitFor(() =>
    expect(shell.observedRuns.getSnapshot().runs.map((run) => run.row.cliId)).toEqual([
      "codex",
      "claude-code",
    ]),
  );
  await expect
    .element(agents().getByRole("button", { name: /Codex, found in terminal/ }))
    .toBeVisible();
  source.reset();
  await expect.element(observedRows()).toHaveLength(0);
  await expect.element(page.getByRole("tab").first()).not.toHaveAccessibleDescription(/Unknown/);
});

it("focuses an observed row by keyboard and opens no action menu for it", async () => {
  const shell = await boot();
  shell.workspace.newTab(HOME_TERMINAL);
  const [first] = await sessions(shell, 1);
  source.put(observed({ sessionId: first!, activity: "working", source: "osc7501" }));
  const row = observedRows();
  await expect.element(row).toBeVisible();
  row.element().focus();
  await userEvent.keyboard("{Shift>}{F10}{/Shift}");
  expect(page.getByRole("menu").elements()).toHaveLength(0);
  await userEvent.keyboard("{Enter}");
  expect(document.activeElement?.closest("[data-observed-row]")).toBeNull();
});

it("tells a background tab's description of attention in its other panes", async () => {
  const shell = await boot();
  shell.workspace.newTab(HOME_TERMINAL);
  shell.workspace.split("row");
  const background = shell.workspace.activeTab!;
  shell.workspace.renameTab(background.id, "review");
  shell.workspace.focusPane(paneIds(background.root)[0]!);
  shell.workspace.newTab(HOME_TERMINAL);
  const [, b] = await sessions(shell, 3);
  source.put(observed({ sessionId: b!, activity: "needsInput", inputKind: "permission" }));
  const tab = page.getByRole("tab", { name: "review", exact: true });
  await expect
    .element(tab)
    .toHaveAccessibleDescription(/Claude Code in pane 2: Needs input: permission/);
  // Stale evidence calls for no one.
  source.put(observed({ sessionId: b!, activity: "needsInput", stale: true, revision: 2 }));
  await expect.element(tab).not.toHaveAccessibleDescription(/in pane 2/);
});

it("keeps focus on the attention button when its chooser empties and closes", async () => {
  const shell = await boot();
  shell.workspace.newTab(HOME_TERMINAL);
  shell.workspace.split("row");
  shell.workspace.split("row");
  const [, b, c] = await sessions(shell, 3);
  shell.workspace.focusPane(paneIds(shell.workspace.activeTab!.root)[0]!);
  source.put(observed({ sessionId: b!, activity: "needsInput" }));
  source.put(observed({ sessionId: c!, activity: "needsInput" }));
  const choose = page.getByRole("button", { name: "2 agents in other panes need input" });
  await choose.click();
  const menu = page.getByRole("menu", { name: /Agents that need input in/ });
  await expect.element(menu.getByRole("menuitem")).toHaveLength(2);
  source.remove(`o${b}`);
  source.remove(`o${c}`);
  await expect
    .element(menu.getByRole("menuitem", { name: /Go to agent/ }))
    .toHaveAttribute("aria-disabled", "true");
  await userEvent.keyboard("{Escape}");
  await expect.element(menu).not.toBeInTheDocument();
  const button = page.getByRole("button", { name: "No agent in another pane needs input now" });
  await expect.element(button).toHaveFocus();
  await expect.element(button).toHaveAttribute("aria-disabled", "true");
  // Once focus moves on, it goes away.
  shell.workspace.focusPane(paneIds(shell.workspace.activeTab!.root)[0]!);
  await expect.element(button).not.toBeInTheDocument();
});

it("still lists observed runs when the managed list could not load", async () => {
  // The fake's methods keep their own `this`; only the stream refuses.
  const failing = new Proxy(fakeAgents, {
    get(target, key) {
      if (key === "list") return () => Promise.reject(new Error("boom"));
      const value: unknown = Reflect.get(target, key);
      return typeof value === "function" ? value.bind(target) : value;
    },
  });
  const shell = await boot(failing);
  shell.workspace.newTab(HOME_TERMINAL);
  const [first] = await sessions(shell, 1);
  source.put(observed({ sessionId: first! }));
  await expect.element(agents().getByRole("alert")).toHaveTextContent("boomRetry");
  await expect.element(observedRows()).toHaveLength(1);
});
