// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Agents rows as the sidebar shows them: a row opens its session, a
// finished result is marked seen once it is shown, and a row menu offers Open,
// Mark read/unread, Session info and Cancel task. The shell, the tree, the
// runtime tabs and the inventory are the real ones; the host, its sessions,
// the scans and the agent list are fakes.

import "@/app/styles.css";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Workbench } from "@/app/workbench.ts";
import { Root } from "@/app/Root.tsx";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { FakeLifecycle } from "@/ipc/fake-lifecycle.ts";
import { type FilesClient } from "@/ipc/files.ts";
import { hostKey, projectKey } from "@/features/hosts/tree-state.ts";
import { FakeAgents, fakeAgents } from "@/ipc/fake-agents.ts";
import type { AgentKeyView } from "@/ipc/agents.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeRuntimeClient, fakeRuntimeControls } from "@/ipc/fake-runtime.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import { FakeSessionInventory } from "@/ipc/fake-inventory.ts";
import type { SessionInventoryClient } from "@/ipc/inventory.ts";
import { connectedLink, reconnectingLink } from "@/features/hosts/test-support.ts";
import type { HostLinkClient, LinkView } from "@/ipc/host-links.ts";
import { type PaneId, paneIds } from "@/features/workspace/layout.ts";
import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { workspaceSpecOf } from "@/features/workspace/persist.ts";

import { AgentsStore } from "./agents-store.ts";

const shells: Workbench[] = [];
beforeEach(() => fakeRuntimeControls.reset());
afterEach(async () => {
  // An attach the fake host is still answering would log into the next test.
  await new Promise((resolve) => setTimeout(resolve, 60));
  for (const made of shells.splice(0)) made.dispose();
});

/** A host link the test drives by hand, so a host can be shown connected or not. */
class DrivenLinks implements HostLinkClient {
  readonly #watchers = new Set<(link: LinkView) => void>();
  #now: LinkView | undefined;
  subscribe(_id: string, status: (link: LinkView) => void): () => void {
    this.#watchers.add(status);
    if (this.#now) status(this.#now);
    return () => this.#watchers.delete(status);
  }
  emit(link: LinkView): void {
    this.#now = link;
    for (const watcher of this.#watchers) watcher(link);
  }
  reconnect(): Promise<void> {
    return Promise.resolve();
  }
  cancel(): Promise<void> {
    return Promise.resolve();
  }
  disable(): Promise<void> {
    return Promise.resolve();
  }
}

interface SetupOptions {
  readonly files?: FilesClient;
  readonly links?: HostLinkClient;
  readonly agents?: FakeAgents;
  readonly inventory?: SessionInventoryClient;
}

async function setup(options: SetupOptions = {}) {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "dev", address: "dev.test", tags: [] });
  const saved = (await hosts.list()).hosts;
  const projects = fakeProjects({
    home: "/home/me",
    folders: [{ host: null, path: "/home/me" }],
    hosts: () => saved.map((host) => host.id),
  });
  const agents = options.agents ?? new FakeAgents();
  const lifecycle = new FakeLifecycle();
  const inventory = options.inventory ?? new FakeSessionInventory();
  const app = new Workbench({
    sessions: fakeSessions,
    lifecycle,
    runtime: fakeRuntimeClient,
    projects,
    hosts,
    agentSessions: agents,
    agents: () => Promise.resolve(agents),
    inventory,
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
    ...(options.files ? { files: options.files } : {}),
    ...(options.links ? { hostLinks: options.links } : {}),
  });
  shells.push(app);
  await app.hosts.load();
  await app.savedWorkspaces.restoreWorkspace(fakeWorkspace());
  await Promise.all([app.projects.load(), app.tree.load()]);
  const host = app.hosts.getSnapshot().view.hosts[0];
  if (!host) throw new Error("the fake saved a host");
  return { app, agents, inventory, host, projects, lifecycle };
}

async function show(app: Workbench, width = 1400) {
  return render(
    <div style={{ width, height: 700 }}>
      <Root shell={app} />
    </div>,
  );
}

const region = () => page.getByRole("region", { name: "Agents" });
const tabMark = (tabId: string) => document.getElementById(`tab-agent-status-${tabId}`);
const rowButton = (name: string | RegExp) => region().getByRole("button", { name });
const settle = () => new Promise<void>((resolve) => setTimeout(resolve, 40));
const waitFor = (check: () => unknown) => vi.waitFor(check, { timeout: 5000 });

const startRequest = {
  hostId: null,
  cli: "claude-code",
  args: [],
  projectId: null,
  folder: null,
  executable: null,
};

/** A connected saved host with one listed session, the one the row names. */
async function hostRow() {
  const links = new DrivenLinks();
  const { app, agents, host, lifecycle } = await setup({ links });
  links.emit(connectedLink());
  const key = await agents.start({ ...startRequest, hostId: host.id });
  const id = key.runtimeId;
  const instance = fakeRuntimeControls.instance(host.id);
  fakeRuntimeControls.setSessions(host.id, [
    { id, name: "work", witness: 1_700_000_800, windows: [{ index: 0, name: "shell", panes: 1 }] },
  ]);
  return { links, app, agents, host, key, id, instance, lifecycle };
}

/** The tmux pane the agent runs in, in the agent's own window. */
const AGENT_PANE = 7000;

/**
 * A connected saved host whose agent session has `count` windows: the agent
 * runs in the last one, the others are shells the person added.
 */
async function agentWithShells(count: number, client?: FakeAgents) {
  const links = new DrivenLinks();
  const { app, agents, host } = await setup({ links, ...(client && { agents: client }) });
  links.emit(connectedLink());
  const instance = fakeRuntimeControls.instance(host.id);
  const id = "$5";
  const key = { hostId: host.id, instance, runtimeId: id };
  const windows = Array.from({ length: count }, (_, index) =>
    index === count - 1
      ? { index, name: "claude", panes: 1, pane: AGENT_PANE }
      : { index, name: `shell${index}`, panes: 1 },
  );
  const session = { id, name: "work", witness: 1_700_000_900, windows };
  fakeRuntimeControls.setSessions(host.id, [session]);
  agents.restore(key, "claude-code", AGENT_PANE);
  agents.report(key, { activity: "working" });
  return { app, agents, host, key, session, agentWindow: count - 1 };
}

/** The pane of the active tab that draws `window` of the session, if one does. */
function paneOfWindow(app: Workbench, window: number): PaneId | undefined {
  const tab = app.workspace.activeTab;
  if (!tab) return undefined;
  return paneIds(tab.root).find((pane) => {
    const spec = app.workspace.terminal(pane)?.spec;
    return spec?.kind === "runtime" && spec.window === window;
  });
}

/** The pane of the active tab beside `pane`: the shell's, in a tab of two. */
function siblingOf(app: Workbench, pane: PaneId): PaneId | undefined {
  const tab = app.workspace.activeTab;
  return tab ? paneIds(tab.root).find((other) => other !== pane) : undefined;
}

/** Every pane of the active tab holds a running client. */
async function allRunning(app: Workbench, panes: number) {
  await waitFor(() => {
    const tab = app.workspace.activeTab;
    expect(
      tab && paneIds(tab.root).map((p) => app.workspace.terminal(p)?.getStatus().kind),
    ).toEqual(Array.from({ length: panes }, () => "running"));
  });
}

/** The pane of the tab `tabId` that holds a plain agent's session. */
function plainPane(app: Workbench, tabId: string): PaneId | undefined {
  const tab = app.workspace.getSnapshot().tabs.find((entry) => entry.id === tabId);
  return (
    tab &&
    paneIds(tab.root).find((pane) => app.workspace.terminal(pane)?.spec.kind === "plain-agent")
  );
}

/** Waits until the plain agent of `tabId` runs, its pane knowing its key. */
async function plainAgentRunning(app: Workbench, tabId: string): Promise<PaneId> {
  let made: PaneId | undefined;
  await waitFor(() => {
    made = plainPane(app, tabId);
    expect(made).toBeDefined();
    const spec = app.workspace.terminal(made!)?.spec;
    expect(spec?.kind === "plain-agent" && spec.key !== undefined).toBe(true);
    expect(app.workspace.terminal(made!)?.getStatus().kind).toBe("running");
  });
  return made!;
}

/**
 * Clicks the plain agent's row: its own pane takes the focus in its own tab,
 * and nothing attaches and no second agent starts.
 */
async function clickRowOwnPane(app: Workbench, tabId: string, session: string): Promise<void> {
  const attach = vi.spyOn(app.tabs, "attachRuntimeSession");
  const starts = fakeAgents.starts.length;
  await region()
    .getByRole("button", { name: `${session}. Claude Code,`, exact: false })
    .click();
  await waitFor(() => expect(app.workspace.activeTab?.id).toBe(tabId));
  const pane = plainPane(app, tabId);
  expect(pane).toBeDefined();
  expect(app.workspace.activeTab?.focused).toBe(pane);
  const view = document.querySelector(`[data-pane-id="${pane}"]`);
  await waitFor(() => expect(view?.contains(document.activeElement)).toBe(true));
  expect(attach).not.toHaveBeenCalled();
  expect(fakeAgents.starts.length).toBe(starts);
}

/**
 * A session inventory whose scans wait on a promise the test releases, so a
 * scan can be held open while clicks land. `scans` counts the scans that
 * actually reached the real inventory.
 */
function deferredInventory() {
  const inner = new FakeSessionInventory();
  let release!: () => void;
  const gate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const client: SessionInventoryClient = {
    get: (hostId) => inner.get(hostId),
    scan: async (hostId) => {
      await gate;
      return inner.scan(hostId);
    },
    setMapping: (hostId, key, projectId) => inner.setMapping(hostId, key, projectId),
  };
  return { client, scans: inner.scans, release };
}

describe("Needs input", () => {
  it.each(["pending", "rejected"] as const)(
    "keeps the count unknown while the initial list is %s",
    async (state) => {
      const agents = new FakeAgents();
      const original = agents.list.bind(agents);
      let deliver!: () => void;
      let fail!: () => void;
      vi.spyOn(agents, "list").mockImplementation(
        (onEvent) =>
          new Promise((resolve, reject) => {
            deliver = () => resolve(original(onEvent));
            fail = () => reject(new Error("Agent list unavailable"));
          }),
      );
      const { app } = await setup({ agents });
      await show(app);
      if (state === "rejected") fail();
      const label = state === "pending" ? "Checking for input…" : "Input status unavailable";
      const trigger = page.getByRole("button", { name: label });
      await expect.element(trigger).toBeVisible();
      await trigger.click();
      const dialog = page.getByRole("dialog", { name: "Needs input", exact: true });
      await expect
        .element(dialog.getByRole("heading", { name: "Needs input", exact: true }))
        .toBeVisible();
      await expect
        .element(
          dialog.getByText(
            state === "pending" ? "Loading agent sessions…" : /Agent list unavailable/,
          ),
        )
        .toBeVisible();
      await userEvent.keyboard("{Escape}");
      app.setPaletteOpen(true);
      await page.getByRole("combobox").fill("Needs input");
      await expect.element(page.getByRole("option", { name: new RegExp(label) })).toBeVisible();
      if (state === "pending") deliver();
      await expect
        .element(
          page.getByRole("option", {
            name: state === "pending" ? /Nothing needs input/ : /Input status unavailable/,
          }),
        )
        .toBeVisible();
    },
  );

  it("returns Escape to the trigger after the focused request disappears", async () => {
    const { app, agents } = await setup();
    const key = await agents.start(startRequest);
    const other = await agents.start({ ...startRequest, cli: "codex" });
    agents.report(key, { activity: "needsInput", inputKind: "permission", changedMs: 100 });
    agents.report(other, { activity: "needsInput", inputKind: "question", changedMs: 200 });
    await show(app);
    const trigger = page.getByRole("button", { name: "2 need input", exact: true });
    await trigger.click();
    const dialog = page.getByRole("dialog", { name: "Needs input", exact: true });
    await expect.element(dialog.getByRole("button", { name: /permission/ })).toHaveFocus();
    agents.report(key, { activity: "idle", inputKind: null });
    await expect.element(dialog.getByRole("button", { name: /Codex/ })).toHaveFocus();
    agents.report(other, { activity: "idle", inputKind: null });
    await expect.element(dialog).toHaveFocus();
    await userEvent.keyboard("{Escape}");
    await expect.element(dialog).not.toBeInTheDocument();
    await expect
      .element(page.getByRole("button", { name: "Nothing needs input", exact: true }))
      .toHaveFocus();
  });

  it("opens running agent and marked tab events and reveals a lost host without reconnecting", async () => {
    const { app, agents, host, key, links } = await hostRow();
    await app.inventory!.scan(host.id);
    agents.report(key, { activity: "working" });
    await show(app);
    const trigger = page.getByRole("button", { name: "Nothing needs input", exact: true });
    await trigger.click();
    const dialog = page.getByRole("dialog", { name: "Needs input", exact: true });
    await dialog
      .getByRole("region", { name: "Running sessions" })
      .getByRole("button", { name: /work/ })
      .click();
    await allRunning(app, 1);
    const running = app.workspace.activeTab!;
    expect(app.runtimeTabs.openTab(host.id, key)?.id).toBe(running.id);
    app.workspace.newTab(HOME_TERMINAL);
    const terminalTab = app.workspace.activeTab!;
    app.workspace.renameTab(terminalTab.id, "Build log");
    const terminal = app.workspace.terminal(terminalTab.focused)!;
    await allRunning(app, 1);
    app.tabs.showTab(running.id);
    app.windowLayout.setSidebarForm("rail");
    await expect.element(page.getByRole("tree")).not.toBeInTheDocument();
    await trigger.click();
    terminal.type("echo done\r");
    const marked = dialog.getByRole("region", { name: "Tab activity" });
    await expect
      .element(marked.getByRole("button", { name: /Build log.*New output/ }))
      .toBeVisible();
    terminal.type("fail build\r");
    await marked.getByRole("button", { name: /Build log.*Error/ }).click();
    expect(app.workspace.activeTab?.id).toBe(terminalTab.id);
    await expect.poll(terminal.getActivity).toBe("idle");
    await expect
      .poll(() => document.querySelector(`[role="treeitem"][data-key="t:${terminalTab.id}"]`))
      .toBeVisible();
    const reconnect = vi.spyOn(links, "reconnect");
    links.emit(reconnectingLink(1, null));
    app.windowLayout.setSidebarForm("rail");
    app.tree.collapseAll();
    expect(app.commands.run("app.startScreen")).toEqual({ status: "ran" });
    expect(app.start.getSnapshot().open).toBe(true);
    await trigger.click();
    await dialog
      .getByRole("region", { name: "Lost connections" })
      .getByRole("button", { name: /dev/ })
      .click();
    await expect.element(dialog).not.toBeInTheDocument();
    await expect
      .element(
        page
          .getByRole("treeitem")
          .filter({ has: page.getByRole("button", { name: "Add project on dev" }) })
          .first(),
      )
      .toHaveFocus();
    expect(app.tree.isOpen(hostKey(host.id))).toBe(true);
    expect(reconnect).not.toHaveBeenCalled();
  });

  it("shares its count with the Agents region, rail and palette, and sorts questions by their time", async () => {
    const links = new DrivenLinks();
    const { app, agents, host } = await setup({ links });
    const a = await agents.start(startRequest);
    const b = await agents.start({ ...startRequest, cli: "codex" });
    const c = await agents.start({ ...startRequest, cli: "opencode" });
    agents.report(a, { activity: "needsInput", changedMs: null });
    agents.report(b, { activity: "needsInput", inputKind: "permission", changedMs: 200 });
    agents.report(c, {
      activity: "needsInput",
      inputKind: "question",
      question: "Which branch?",
      askedMs: 100,
      changedMs: 300,
    });
    const failed = await agents.start({ ...startRequest, cli: "custom" });
    agents.report(failed, { activity: "idle", result: "failed" });
    await show(app);
    await expect
      .element(region().getByRole("button", { name: "Agents", exact: true }))
      .toHaveAccessibleDescription(/3 need input/u);
    await expect
      .element(region().getByRole("heading", { name: "Need attention (4)" }))
      .toBeVisible();
    await expect
      .poll(() =>
        region()
          .getByRole("img", { name: /^Needs input/ })
          .elements(),
      )
      .toHaveLength(3);
    const trigger = page.getByRole("button", { name: "3 need input", exact: true });
    await trigger.click();
    const dialog = page.getByRole("dialog", { name: "Needs input", exact: true });
    const rows = dialog.getByRole("button");
    expect(rows.elements().map((row) => row.textContent?.split(" · ")[0])).toEqual([
      "Which branch?",
      "Codex",
      "Claude Code",
    ]);
    expect(rows.elements()[0]).toBe(document.activeElement);
    await userEvent.keyboard("{ArrowDown}");
    expect(rows.elements()[1]).toBe(document.activeElement);
    links.emit(reconnectingLink(1, null));
    await expect
      .element(
        dialog
          .getByRole("region", { name: "Lost connections" })
          .getByText(host.label, { exact: false }),
      )
      .toBeVisible();
    await expect.element(trigger).toBeVisible();
    await userEvent.keyboard("{Escape}");
    await expect.element(dialog).not.toBeInTheDocument();
    expect(document.activeElement).toBe(trigger.element());
    app.windowLayout.setSidebarForm("rail");
    await expect.element(page.getByRole("button", { name: "Agents, 3 need input" })).toBeVisible();
    app.setPaletteOpen(true);
    await page.getByRole("combobox").fill("Needs input");
    const command = page.getByRole("option", { name: /Needs input 3 need input/i });
    await expect.element(command).toBeVisible();
    await userEvent.keyboard("{Enter}");
    await expect.element(dialog).toBeVisible();
    await userEvent.keyboard("{Escape}");
    expect(document.activeElement).toBe(trigger.element());

    await page.viewport(390, 844);
    try {
      const nav = page.getByRole("navigation", { name: "Workspace views" });
      const badge = nav.getByRole("button", { name: "Agents, 3 need input" });
      await expect.element(badge).toBeVisible();
      expect(badge.element().querySelector(".tm-phone-count")?.textContent).toBe("3");
      for (const key of [a, b, c]) agents.report(key, { activity: "working" });
      const agentsTab = nav.getByRole("button", { name: "Agents", exact: true });
      await expect.element(agentsTab).toBeVisible();
      expect(agentsTab.element().querySelector(".tm-phone-count")).toBeNull();
    } finally {
      await page.viewport(1280, 720);
    }
  });

  it("shows a failed transfer and a lost host with nothing waiting for input", async () => {
    const files = fakeFiles({ failAlways: ["app.log"], tickMs: 5, steps: 2 });
    const links = new DrivenLinks();
    const { app, host } = await setup({ links, files });
    links.emit(reconnectingLink(1, null));
    const session = await files.open(host.id, async () => ({ kind: "cancel" }));
    await files.download(session.id, "/home/ops/app.log", "/home/me", true);
    await show(app);
    const trigger = page.getByRole("button", { name: "Nothing needs input" });
    await trigger.click();
    const dialog = page.getByRole("dialog", { name: "Needs input", exact: true });
    const failed = dialog
      .getByRole("region", { name: "Failed transfers" })
      .getByRole("button", { name: /app\.log/ });
    await expect.element(failed).toBeVisible();
    await expect.element(dialog.getByRole("region", { name: "Lost connections" })).toBeVisible();
    await expect.element(trigger).toBeVisible();
    await userEvent.keyboard("{End}");
    await expect.element(failed).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await expect.element(dialog).not.toBeInTheDocument();
    const queue = page.getByRole("region", { name: "Transfer queue" });
    await expect
      .element(queue.getByRole("button", { name: /^Transfers/ }))
      .toHaveAttribute("aria-expanded", "true");
    await expect.element(queue.getByText("app.log", { exact: true })).toBeVisible();
    await expect.element(queue.getByRole("button", { name: "Retry app.log" })).toBeVisible();
  });

  it("uses a replayed failed row as a baseline without marking the hidden pane", async () => {
    const client = new FakeAgents();
    const list = client.list.bind(client);
    let replay!: Parameters<FakeAgents["list"]>[0];
    vi.spyOn(client, "list").mockImplementation((receive) => {
      replay = receive;
      return list(receive);
    });
    const { app, host, key, agentWindow } = await agentWithShells(2, client);
    await show(app);
    await rowButton(/^work/).click();
    await allRunning(app, 2);
    const pane = app.workspace.terminal(paneOfWindow(app, agentWindow)!)!;
    expect(app.tabs.connectHost(host).ok).toBe(true);
    const row = client.rows().find((item) => item.key.runtimeId === key.runtimeId)!;
    const failed = {
      ...row,
      activity: "idle",
      result: "failed",
      resultSerial: "7",
      unseen: true,
    } as const;
    replay({ kind: "rows", rows: [failed] });
    expect(pane.getActivity()).toBe("idle");
    replay({ kind: "row", row: { ...failed, resultSerial: "8" }, attention: "failed" });
    await expect.poll(pane.getActivity).toBe("error");
  });

  it("marks an offscreen agent pane for fresh input and failure, and clears its mark when shown", async () => {
    const { app, agents, host, key, agentWindow } = await agentWithShells(2);
    await show(app);
    await rowButton(/^work/).click();
    await allRunning(app, 2);
    const tab = app.workspace.activeTab!;
    const pane = paneOfWindow(app, agentWindow)!;
    const terminal = app.workspace.terminal(pane)!;
    expect(app.tabs.connectHost(host).ok).toBe(true);
    const other = app.workspace.activeTab!;
    agents.report(key, { activity: "needsInput", inputKind: "question" }, "needsInput");
    await expect.poll(terminal.getActivity).toBe("waiting");
    await expect.element(page.getByRole("img", { name: "Asks for input" })).toBeVisible();
    app.tabs.showTab(tab.id);
    await expect.poll(terminal.getActivity).toBe("idle");
    app.tabs.showTab(other.id);
    agents.report(key, { activity: "needsInput", inputKind: "question" });
    expect(terminal.getActivity()).toBe("idle");
    agents.report(key, { activity: "idle", result: "failed", unseen: true }, "failed");
    await expect.element(page.getByRole("img", { name: "Error", exact: true })).toBeVisible();
    app.tabs.showTab(tab.id);
    await expect.poll(terminal.getActivity).toBe("idle");
    app.tabs.showTab(other.id);
    agents.report(key, { activity: "working" });
    expect(agents.rows().find((row) => row.key.runtimeId === key.runtimeId)?.result).toBe("failed");
    expect(terminal.getActivity()).toBe("idle");
    agents.report(key, { activity: "idle", result: "failed", unseen: true }, "failed");
    await expect.element(page.getByRole("img", { name: "Error", exact: true })).toBeVisible();
    app.tabs.showTab(tab.id);
    await expect.poll(terminal.getActivity).toBe("idle");
    app.tabs.showTab(other.id);
    agents.report(key, { activity: "idle", result: "interrupted" }, "interrupted");
    await expect.poll(terminal.getActivity).toBe("error");
    app.tabs.showTab(tab.id);
    await expect.poll(terminal.getActivity).toBe("idle");
    app.tabs.showTab(other.id);
    agents.report(key, { activity: "idle", result: "completed", unseen: true }, "completed");
    await expect.poll(terminal.getActivity).toBe("unread");
  });

  it("marks an offscreen session tab while the agent's tmux window is outside the pane tree", async () => {
    const { app, agents, host, key, agentWindow } = await agentWithShells(5);
    await show(app);
    await rowButton(/^work/).click();
    await allRunning(app, 1);
    const tab = app.workspace.activeTab!;
    await app.runtimeTabs.switchWindow(tab.id, 0);
    await waitFor(() => expect(paneOfWindow(app, 0)).toBeDefined());
    expect(paneOfWindow(app, agentWindow)).toBeUndefined();
    const shell = app.workspace.terminal(app.workspace.activeTab!.focused)!;
    expect(app.tabs.connectHost(host).ok).toBe(true);
    agents.report(
      key,
      { activity: "needsInput", inputKind: "permission", source: "hook" },
      "needsInput",
    );
    const mark = page.getByRole("img", { name: "Asks for input" });
    await expect.element(mark).toBeVisible();
    expect(shell.getActivity()).not.toBe("waiting");
    app.tabs.showTab(tab.id);
    await expect.element(mark).not.toBeInTheDocument();
    expect(paneOfWindow(app, 0)).toBeDefined();
  });

  it.each(["tree", "rail", "closed sheet"] as const)(
    "Enter attaches the selected agent and reveals its tab from the %s",
    async (from) => {
      const links = new DrivenLinks();
      const { app, agents, host, projects } = await setup({ links });
      projects.setFolder({ host: host.id, path: "/srv/ops" });
      const { added } = await app.projects.add({ host: host.id, path: "/srv/ops", name: "Ops" });
      links.emit(connectedLink());
      const key = {
        hostId: host.id,
        instance: fakeRuntimeControls.instance(host.id),
        runtimeId: "$7",
      };
      fakeRuntimeControls.setSessions(host.id, [
        {
          id: key.runtimeId,
          name: "work",
          witness: 30,
          windows: [
            { index: 0, name: "shell", panes: 1 },
            { index: 1, name: "agent", panes: 1, pane: AGENT_PANE },
          ],
        },
      ]);
      await app.inventory!.scan(host.id);
      await app.inventory!.setMapping(host.id, key, added.id);
      agents.restore(key, "codex", AGENT_PANE);
      agents.report(key, { activity: "needsInput", inputKind: "permission" });
      app.windowLayout.setSidebarForm(from === "rail" ? "rail" : "tree");
      await show(app, from === "closed sheet" ? 540 : 1400);
      await expect.poll(() => page.getByRole("tree").elements().length > 0).toBe(from === "tree");
      app.tree.collapseAll();
      const revealed: string[] = [];
      const off = app.tree.onReveal((id) => revealed.push(id));
      await page.getByRole("button", { name: "1 needs input", exact: true }).click();
      const dialog = page.getByRole("dialog", { name: "Needs input", exact: true });
      const row = dialog.getByRole("button", { name: /Codex.*Ops on dev/ });
      await expect.element(row).toBeVisible();
      expect(document.activeElement).toBe(row.element());
      await userEvent.keyboard("{Enter}");
      await expect.element(dialog).not.toBeInTheDocument();
      await allRunning(app, 2);
      await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(paneOfWindow(app, 1)));
      const tab = app.workspace.activeTab!;
      expect(tab.project).toBe(added.id);
      expect(app.tabs.tabPlace(tab).host).toBe(host.id);
      expect(app.tree.isOpen(hostKey(host.id))).toBe(true);
      expect(app.tree.isOpen(projectKey(added.id))).toBe(true);
      expect(revealed).toEqual([tab.id]);
      await expect
        .poll(() => document.querySelector(`[role="treeitem"][data-key="t:${tab.id}"]`))
        .toBeVisible();
      // Start covers an already active destination, so selecting the tab again cannot dismiss it.
      expect(app.commands.run("app.startScreen")).toEqual({ status: "ran" });
      await expect.element(page.getByRole("tree")).not.toBeInTheDocument();
      await page.getByRole("button", { name: "1 needs input", exact: true }).click();
      await expect.element(row).toHaveFocus();
      await userEvent.keyboard("{Enter}");
      await expect.element(dialog).not.toBeInTheDocument();
      expect(app.workspace.activeTab?.id).toBe(tab.id);
      await expect
        .poll(() => document.querySelector(`[role="treeitem"][data-key="t:${tab.id}"]`))
        .toBeVisible();
      off();
    },
  );
});

describe("opening an Agents row", () => {
  it("skips terminal enumeration when checking a tmux row for a plain pane", async () => {
    const { app, key } = await hostRow();
    expect(app.workspace.newTab(HOME_TERMINAL).ok).toBe(true);
    const terminal = vi.spyOn(app.workspace, "terminal");
    expect(app.agentActivity.plainAgentPane(key)).toBeUndefined();
    expect(terminal).not.toHaveBeenCalled();
  });

  it("labels and attaches a rediscovered agent under its inventory project", async () => {
    const links = new DrivenLinks();
    const { app, agents, host, projects } = await setup({ links });
    projects.setFolder({ host: host.id, path: "/srv/ops" });
    const { added } = await app.projects.add({ host: host.id, path: "/srv/ops", name: "Ops" });
    links.emit(connectedLink());
    const key = {
      hostId: host.id,
      instance: fakeRuntimeControls.instance(host.id),
      runtimeId: "$5",
    };
    fakeRuntimeControls.setSessions(host.id, [
      {
        id: key.runtimeId,
        name: "work",
        witness: 30,
        windows: [{ index: 0, name: "shell", panes: 1 }],
      },
    ]);
    await app.inventory!.scan(host.id);
    await app.inventory!.setMapping(host.id, key, added.id);
    agents.restore(key, "codex", null);
    await show(app);
    const row = rowButton(/^work.*Ops on dev/);
    await expect.element(row).toBeVisible();
    app.setPaletteOpen(true);
    const search = page.getByRole("combobox");
    await search.fill("codex");
    await expect.element(page.getByRole("option", { name: /work/i })).toBeVisible();
    await search.fill("Ops");
    await expect.element(page.getByRole("option", { name: /work/i })).toBeVisible();
    app.setPaletteOpen(false);
    await row.click();
    await waitFor(() => expect(app.workspace.activeTab?.project).toBe(added.id));
  });

  it("opens the notified session through the window lifecycle event", async () => {
    const { app, host, key, lifecycle } = await hostRow();
    await show(app);
    expect(app.runtimeTabs.openTab(host.id, key)).toBeUndefined();
    lifecycle.openAgentNotice(key);
    await waitFor(() => {
      const tab = app.runtimeTabs.openTab(host.id, key);
      expect(tab).toBeDefined();
      expect(app.workspace.activeTab?.id).toBe(tab?.id);
    });
  });

  it("opens the second notified session after the first inventory lookup finishes", async () => {
    const links = new DrivenLinks();
    const held = deferredInventory();
    const scan = vi.spyOn(held.client, "scan");
    const { app, agents, host, lifecycle } = await setup({ links, inventory: held.client });
    links.emit(connectedLink());
    const first = await agents.start({ ...startRequest, hostId: host.id });
    const second = await agents.start({ ...startRequest, hostId: host.id });
    fakeRuntimeControls.setSessions(
      host.id,
      [first, second].map((key, index) => ({
        id: key.runtimeId,
        name: `work-${index}`,
        witness: 1_700_000_800 + index,
        windows: [{ index: 0, name: "shell", panes: 1 }],
      })),
    );
    await show(app);
    lifecycle.openAgentNotice(first);
    await waitFor(() => expect(scan).toHaveBeenCalledOnce());
    lifecycle.openAgentNotice(second);
    await settle();
    expect(app.getState().notificationTarget).toEqual(second);
    expect(app.runtimeTabs.openTab(host.id, second)).toBeUndefined();
    held.release();
    await waitFor(() => {
      expect(app.runtimeTabs.openTab(host.id, first)).toBeDefined();
      const secondTab = app.runtimeTabs.openTab(host.id, second);
      expect(secondTab).toBeDefined();
      expect(app.workspace.activeTab?.id).toBe(secondTab?.id);
    });
    expect(app.getState().notificationTarget).toBeUndefined();
    expect(scan).toHaveBeenCalledOnce();
  });

  it("reports the selected pane in order and waits for window focus to mark a result seen", async () => {
    const { app, agents, key } = await hostRow();
    let release!: () => void;
    const pending = new Promise<void>((resolve) => {
      release = resolve;
    });
    const noticePane = vi
      .fn<(key: AgentKeyView | null) => Promise<void>>()
      .mockResolvedValue(undefined)
      .mockReturnValueOnce(pending);
    Object.assign(agents, { noticePane });
    const focused = vi.spyOn(document, "hasFocus").mockReturnValue(false);
    try {
      await show(app);
      await rowButton(/^work/).click();
      await waitFor(() => expect(noticePane.mock.calls).toEqual([[key]]));
      agents.report(key, { activity: "idle", result: "completed", unseen: true });
      expect(agents.seenCalls).toEqual([]);
      focused.mockReturnValue(true);
      window.dispatchEvent(new Event("focus"));
      await waitFor(() => expect(agents.seenCalls).toEqual([key]));
      app.workspace.newTab(HOME_TERMINAL);
      await settle();
      expect(noticePane.mock.calls).toEqual([[key]]);
      release();
      await waitFor(() => expect(noticePane.mock.calls).toEqual([[key], [null]]));
    } finally {
      release();
      focused.mockRestore();
    }
  });

  it("focuses an attached row's pane and leaves the tree's open state unchanged", async () => {
    const { app, agents, host, key, id, instance } = await hostRow();
    agents.report(key, { activity: "working" });
    await show(app);
    // Open the row; the attach brings up its tab.
    const attach = vi.spyOn(app.tabs, "attachRuntimeSession");
    await rowButton(/^work/).click();
    await waitFor(() => expect(attach).toHaveBeenCalledTimes(1));
    // Wait until the session's tab holds a live client.
    const sessionTab = () => app.runtimeTabs.openTab(host.id, { instance, runtimeId: id });
    await waitFor(() => expect(sessionTab()).toBeDefined());
    const sessionTabId = sessionTab()!.id;
    const saved = workspaceSpecOf(
      app.workspace.getSnapshot(),
      (pane) => app.workspace.terminal(pane)?.spec,
    );
    await expect(fakeWorkspace().save(saved)).resolves.toBeUndefined();
    // Another tab becomes the active one.
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    const treeBefore = app.tree.getSnapshot();
    const tabsBefore = app.workspace.getSnapshot().tabs.length;
    attach.mockClear();
    // Click the row: it shows its own tab again, attaching nothing.
    await rowButton(/^work/).click();
    await settle();
    expect(app.workspace.activeTab?.id).toBe(sessionTabId);
    expect(app.runtimeTabs.focused()).toBeDefined();
    expect(app.workspace.getSnapshot().tabs.length).toBe(tabsBefore);
    expect(attach).not.toHaveBeenCalled();
    expect(app.tree.getSnapshot()).toEqual(treeBefore);
  });

  it("focuses the agent's own pane when a sibling pane of its tab had the focus", async () => {
    const { app, host, key, agentWindow } = await agentWithShells(2);
    await show(app);
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.runtimeTabs.openTab(host.id, key)).toBeDefined());
    await allRunning(app, 2);
    const sessionTabId = app.workspace.activeTab!.id;
    const agentPane = paneOfWindow(app, agentWindow)!;
    const shellPane = siblingOf(app, agentPane)!;
    expect(agentPane).toBeDefined();
    expect(shellPane).toBeDefined();
    // The person works in the shell beside the agent, then in another tab.
    app.workspace.focusPane(shellPane);
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    const treeBefore = app.tree.getSnapshot();
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(agentPane));
    expect(app.workspace.activeTab?.id).toBe(sessionTabId);
    // The keyboard reaches the agent: its terminal holds the document focus.
    const view = document.querySelector(`[data-pane-id="${agentPane}"]`);
    await waitFor(() => expect(view?.contains(document.activeElement)).toBe(true));
    expect(app.tree.getSnapshot()).toEqual(treeBefore);
  });

  it("focuses the agent's pane while its tab is already the one shown", async () => {
    const { app, host, key, session, agentWindow } = await agentWithShells(2);
    await show(app);
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.runtimeTabs.openTab(host.id, key)).toBeDefined());
    await allRunning(app, 2);
    const agentPane = paneOfWindow(app, agentWindow)!;
    app.workspace.focusPane(siblingOf(app, agentPane)!);
    expect(app.workspace.activeTab?.focused).not.toBe(agentPane);
    fakeRuntimeControls.setSessions(host.id, [{ ...session, name: "Release review" }]);
    await app.inventory!.scan(host.id);
    const renamed = rowButton(/^Release review\./u);
    await expect.element(renamed.getByText("Release review", { exact: true })).toBeVisible();
    await renamed.click();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(agentPane));
  });

  it("shows the agent's window from under the bar and focuses it", async () => {
    // Five windows: the tab shows one pane under a window bar.
    const { app, host, key, agentWindow } = await agentWithShells(5);
    await show(app);
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.runtimeTabs.openTab(host.id, key)).toBeDefined());
    await allRunning(app, 1);
    // The person shows a shell window in the bar's one pane.
    await app.runtimeTabs.switchWindow(app.workspace.activeTab!.id, 0);
    await waitFor(() => expect(paneOfWindow(app, 0)).toBeDefined());
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    await rowButton(/^work/).click();
    await waitFor(() => expect(paneOfWindow(app, agentWindow)).toBeDefined());
    await waitFor(() =>
      expect(app.workspace.activeTab?.focused).toBe(paneOfWindow(app, agentWindow)),
    );
  });

  it("lands on the agent's pane when the click attaches the session", async () => {
    const { app, agentWindow } = await agentWithShells(2);
    await show(app);
    await rowButton(/^work/).click();
    await allRunning(app, 2);
    await waitFor(() =>
      expect(app.workspace.activeTab?.focused).toBe(paneOfWindow(app, agentWindow)),
    );
  });

  it("finds the launch pane beyond the first 256 tmux windows", async () => {
    const { app, agentWindow } = await agentWithShells(258);
    await show(app);
    await rowButton(/^work/).click();
    await waitFor(() => {
      const pane = paneOfWindow(app, agentWindow);
      expect(pane).toBeDefined();
      expect(app.workspace.activeTab?.focused).toBe(pane);
    });
  });

  it("focuses the agent's pane from the Open item of the row menu", async () => {
    const { app, host, key, agentWindow } = await agentWithShells(2);
    await show(app);
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.runtimeTabs.openTab(host.id, key)).toBeDefined());
    await allRunning(app, 2);
    const agentPane = paneOfWindow(app, agentWindow)!;
    app.workspace.focusPane(siblingOf(app, agentPane)!);
    expect(app.workspace.activeTab?.focused).not.toBe(agentPane);
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    await region()
      .getByRole("button", { name: /^Actions for/ })
      .click();
    await page.getByRole("menuitem", { name: "Open" }).click();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(agentPane));
  });

  it("opens the row as an agent tab whose strip shows the agent's status", async () => {
    const { app, agents, key } = await hostRow();
    agents.report(key, { activity: "working" });
    await show(app);
    const attach = vi.spyOn(app.tabs, "attachRuntimeSession");
    await rowButton(/^work/).click();
    await waitFor(() => expect(attach).toHaveBeenCalledTimes(1));
    // The opened tab is an agent tab, not a terminal one.
    const agentTab = () => app.workspace.getSnapshot().tabs.find((t) => t.kind === "agent");
    await waitFor(() => expect(agentTab()).toBeDefined());
    // Its tab in the strip shows the agent's live status.
    const status = () => document.getElementById(`tab-agent-status-${agentTab()!.id}`);
    await waitFor(() => expect(status()?.textContent).toBe("Working"));
  });

  it("attaches a detached row exactly once on a double click and starts nothing", async () => {
    const links = new DrivenLinks();
    const { app, agents, host } = await setup({ links });
    links.emit(connectedLink());
    const key = await agents.start({ ...startRequest, hostId: host.id });
    // A host of the test's own: one session, the one the row names.
    const id = key.runtimeId;
    const instance = fakeRuntimeControls.instance(host.id);
    fakeRuntimeControls.setSessions(host.id, [
      {
        id,
        name: "work",
        witness: 1_700_000_500,
        windows: [{ index: 0, name: "shell", panes: 1 }],
      },
    ]);
    await app.inventory?.scan(host.id);
    // The agent row names the session the inventory lists.
    const rowKey = { hostId: host.id, instance, runtimeId: id };
    agents.report(rowKey, { activity: "working", stale: false });
    await show(app);
    const button = rowButton(/^work/);
    const treeBefore = app.tree.getSnapshot();
    const tabsBefore = app.workspace.getSnapshot().tabs.length;
    // Count the attach attempts: a second click while one is opening must not.
    const attach = vi.spyOn(app.tabs, "attachRuntimeSession");
    await button.click();
    await button.click();
    // Exactly one attach, and the agent list was never asked to start one.
    await waitFor(() => expect(attach).toHaveBeenCalledTimes(1));
    expect(agents.starts).toHaveLength(1);
    // One tab was added and the tree's open state is untouched.
    expect(app.workspace.getSnapshot().tabs.length).toBe(tabsBefore + 1);
    expect(app.tree.getSnapshot()).toEqual(treeBefore);
  });

  it("scans once and attaches once when two clicks land while the scan is held", async () => {
    const links = new DrivenLinks();
    const held = deferredInventory();
    const { app, agents, host } = await setup({ links, inventory: held.client });
    links.emit(connectedLink());
    const key = await agents.start({ ...startRequest, hostId: host.id });
    const id = key.runtimeId;
    const instance = fakeRuntimeControls.instance(host.id);
    fakeRuntimeControls.setSessions(host.id, [
      {
        id,
        name: "work",
        witness: 1_700_000_500,
        windows: [{ index: 0, name: "shell", panes: 1 }],
      },
    ]);
    // The agent row names the session the inventory will list after the scan.
    agents.report(
      { hostId: host.id, instance, runtimeId: id },
      { activity: "working", stale: false },
    );
    await show(app);
    const button = rowButton(/^\$1/);
    const attach = vi.spyOn(app.tabs, "attachRuntimeSession");
    // Two clicks while the scan is held: the second must not start another.
    await button.click();
    await button.click();
    await settle();
    // The scan is still held: nothing has attached yet.
    expect(attach).not.toHaveBeenCalled();
    held.release();
    // One scan reached the host, and exactly one attach followed.
    await waitFor(() => expect(attach).toHaveBeenCalledTimes(1));
    expect(held.scans).toHaveLength(1);
    expect(agents.starts).toHaveLength(1);
  });

  it("keeps a row on a host that is not connected and explains why on click", async () => {
    const links = new DrivenLinks();
    const { app, agents, host } = await setup({ links });
    // The link never comes up: the host is not connected.
    const key = await agents.start({ ...startRequest, hostId: host.id });
    const id = key.runtimeId;
    fakeRuntimeControls.setSessions(host.id, [
      {
        id,
        name: "work",
        witness: 1_700_000_500,
        windows: [{ index: 0, name: "shell", panes: 1 }],
      },
    ]);
    // Populate the inventory so the row names the session "work".
    await app.inventory?.scan(host.id);
    agents.attach(key);
    // The link drops: the attached row is stale, the last known.
    agents.loseLink(host.id);
    await show(app);
    const row = region().getByRole("listitem").element();
    expect(row.textContent).toContain("last known");
    const before = app.workspace.getSnapshot().tabs.length;
    // The toast is app-wide; listen for it.
    const toasts: string[] = [];
    const off = app.onToast((m) => toasts.push(m));
    await rowButton(/^work/).click();
    await settle();
    off();
    // Nothing attached, the row stays.
    expect(app.workspace.getSnapshot().tabs.length).toBe(before);
    expect(toasts).toContain(
      "Cannot attach work: dev is not connected. Last known status: Unknown",
    );
  });
});

describe("opening a plain agent's row", () => {
  beforeEach(() => fakeAgents.reset());

  it("focuses a running local plain agent's pane while another tab is active", async () => {
    const { app } = await setup({ agents: fakeAgents });
    expect(app.tabs.openPlainAgent(startRequest, "claude-code", "This computer").ok).toBe(true);
    const agentTab = app.workspace.activeTab!.id;
    await show(app);
    const pane = await plainAgentRunning(app, agentTab);
    app.workspace.renameTab(agentTab, "Review compiler");
    const spec = app.workspace.terminal(pane)?.spec;
    if (spec?.kind !== "plain-agent" || !spec.key) throw new Error("missing plain agent key");
    // The person moves to another tab while the agent keeps running.
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    expect(app.workspace.activeTab?.id).not.toBe(agentTab);
    expect(spec.key.hostId).toBe(null);
    fakeAgents.report(spec.key, { activity: "idle", result: "completed", unseen: true });
    expect(fakeAgents.seenCalls).toEqual([]);
    await clickRowOwnPane(app, agentTab, "Review compiler");
    await region().getByRole("button", { name: "Actions for Review compiler" }).click();
    await page.getByRole("menuitem", { name: "Session info" }).click();
    expect(app.getState().sessionInfo).toBe(agentTab);
    await settle();
    expect(fakeAgents.seenCalls).toEqual([spec.key]);
    expect(
      app.agentSessions!.backendRows().find((row) => row.key.runtimeId === "pty")?.unseen,
    ).toBe(false);
  });

  it("focuses a running saved host's plain agent's pane while another tab is active", async () => {
    const links = new DrivenLinks();
    const { app, host } = await setup({ links, agents: fakeAgents });
    links.emit(connectedLink());
    expect(
      app.tabs.openPlainAgent({ ...startRequest, hostId: host.id }, "claude-code", host.label).ok,
    ).toBe(true);
    const agentTab = app.workspace.activeTab!.id;
    await show(app);
    const pane = await plainAgentRunning(app, agentTab);
    const spec = app.workspace.terminal(pane)?.spec;
    if (spec?.kind !== "plain-agent" || !spec.key) throw new Error("missing plain agent key");
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    expect(app.workspace.activeTab?.id).not.toBe(agentTab);
    expect(spec.key.hostId).toBe(host.id);
    fakeAgents.report(spec.key, { activity: "idle", result: "failed", unseen: true });
    expect(fakeAgents.seenCalls).toEqual([]);
    await clickRowOwnPane(app, agentTab, "claude-code");
    await settle();
    expect(fakeAgents.seenCalls).toEqual([spec.key]);
    expect(
      app.agentSessions!.backendRows().find((row) => row.key.runtimeId === "pty")?.unseen,
    ).toBe(false);
  });

  it("keeps the plain agent's row named for its own pane across a split", async () => {
    const { app } = await setup({ agents: fakeAgents });
    expect(app.tabs.openPlainAgent(startRequest, "claude", "This computer").ok).toBe(true);
    const agentTab = app.workspace.activeTab!.id;
    await show(app);
    const pane = await plainAgentRunning(app, agentTab);
    const list = region();
    const expectName = async (name: string) => {
      const row = list.getByRole("button", { name: `${name}. Claude Code,`, exact: false });
      await expect.element(row.getByText(name, { exact: true })).toBeVisible();
    };
    await expectName("claude");
    const spec = app.workspace.terminal(pane)!.spec;
    if (spec.kind !== "plain-agent" || !spec.key) throw new Error("missing plain agent key");
    fakeAgents.report(spec.key, { activity: "needsInput", inputKind: "permission" });
    await expect.element(list.getByRole("img", { name: "Needs input: permission" })).toBeVisible();
    await page.getByRole("button", { name: "Pane layout", exact: true }).click();
    await page.getByRole("menuitem", { name: "Split Right" }).click();
    const shellPane = app.workspace.activeTab!.focused;
    expect(shellPane).not.toBe(pane);
    app.workspace.terminal(shellPane)!.terminal.write("\u001b]0;cmd\u0007");
    await expect.poll(() => app.tabNames.nameOf(agentTab)).toBe("cmd");
    await expectName("claude");

    await page.getByRole("button", { name: "1 needs input", exact: true }).click();
    const flyout = page.getByRole("dialog", { name: "Needs input", exact: true });
    await expect.element(flyout.getByText("Claude Code · claude", { exact: true })).toBeVisible();
    app.workspace.terminal(pane)!.terminal.write("\u001b]0;Review parser\u0007");
    await flyout.getByRole("button", { name: /Claude Code · Review parser/u }).click();
    await expect.element(flyout).not.toBeInTheDocument();
    expect(app.workspace.activeTab?.focused).toBe(pane);
    app.workspace.focusPane(shellPane);
    await expectName("Review parser");
    await clickRowOwnPane(app, agentTab, "Review parser");
    app.workspace.focusPane(shellPane);
    app.workspace.renamePane(pane, "Parser task");
    await expectName("Parser task");
    expect(app.commands.run("pane.close").status).toBe("ran");
    await page.getByRole("dialog").getByRole("button", { name: "End process" }).click();
    await expect.poll(() => paneIds(app.workspace.activeTab!.root)).toEqual([pane]);
    await expectName("Parser task");
    app.workspace.renamePane(pane, "");
    await expectName("Review parser");
  });

  it("distinguishes plain agents with the same title and keeps their names when tabs merge", async () => {
    const { app } = await setup({ agents: fakeAgents });
    expect(app.tabs.openPlainAgent(startRequest, "claude", "This computer").ok).toBe(true);
    const firstTab = app.workspace.activeTab!.id;
    await show(app);
    const first = await plainAgentRunning(app, firstTab);
    expect(app.tabs.openPlainAgent(startRequest, "claude", "This computer").ok).toBe(true);
    const secondTab = app.workspace.activeTab!.id;
    const second = await plainAgentRunning(app, secondTab);
    const list = region();
    const expectBoth = () =>
      Promise.all(
        ["claude", "claude (2)"].map(async (name) => {
          const row = list.getByRole("button", { name: `${name}. Claude Code,`, exact: false });
          await expect.element(row.getByText(name, { exact: true })).toBeVisible();
          await expect
            .element(list.getByRole("button", { name: `Actions for ${name}`, exact: true }))
            .toBeInTheDocument();
        }),
      );
    await expectBoth();
    await page.getByRole("button", { name: "Pane layout", exact: true }).click();
    await page.getByRole("menuitem", { name: "Split Right" }).click();
    const shell = app.workspace.activeTab!.focused;
    expect(shell).not.toBe(second);
    app.workspace.terminal(shell)!.terminal.write("\u001b]0;cmd\u0007");
    await expect.poll(() => app.tabNames.nameOf(secondTab)).toBe("cmd");
    await expectBoth();

    app.workspace.renameTab(firstTab, "Release work");
    app.workspace.terminal(second)!.terminal.write("\u001b]0;Review parser\u0007");
    await expect.element(rowButton(/^Review parser\./u)).toBeVisible();
    expect(app.workspace.mergeTab(secondTab, firstTab, "row").ok).toBe(true);
    await rowButton(/^Release work\./u).click();
    expect(app.workspace.activeTab?.focused).toBe(first);
    await rowButton(/^Review parser\./u).click();
    expect(app.workspace.activeTab?.focused).toBe(second);
  });

  it("renames the moved agent when it is the only pane left in a shell tab", async () => {
    const { app } = await setup({ agents: fakeAgents });
    const shell = app.workspace.activeTab!;
    expect(app.tabs.openPlainAgent(startRequest, "claude", "This computer").ok).toBe(true);
    const agentTab = app.workspace.activeTab!.id;
    await show(app);
    const pane = await plainAgentRunning(app, agentTab);
    const spec = app.workspace.terminal(pane)!.spec;
    if (spec.kind !== "plain-agent" || !spec.key) throw new Error("missing plain agent key");
    fakeAgents.report(spec.key, { activity: "needsInput", inputKind: "permission" });

    app.workspace.renameTab(shell.id, "Shell work");
    await page.getByRole("tab", { name: "Shell work", exact: true }).click();
    expect(app.workspace.mergeTab(agentTab, shell.id, "row").ok).toBe(true);
    await expect.poll(() => app.workspace.activeTab!.id).toBe(shell.id);
    app.workspace.focusPane(shell.focused);
    expect(app.commands.run("pane.close").status).toBe("ran");
    await page.getByRole("dialog").getByRole("button", { name: "End process" }).click();
    await expect.poll(() => paneIds(app.workspace.activeTab!.root)).toEqual([pane]);
    await expect.element(rowButton(/^claude\./u)).toBeVisible();

    await page.getByRole("button", { name: "More actions for Shell work" }).click();
    await page.getByRole("menuitem", { name: "Rename Tab…" }).click();
    await page.getByRole("textbox", { name: "Tab name" }).fill("Release");
    await userEvent.keyboard("{Enter}");
    await expect.element(page.getByRole("tab", { name: "Release", exact: true })).toBeVisible();
    await expect
      .element(rowButton(/^Release\./u).getByText("Release", { exact: true }))
      .toBeVisible();
    await expect
      .element(region().getByRole("button", { name: "Actions for Release" }))
      .toBeInTheDocument();
    await page.getByRole("button", { name: "1 needs input", exact: true }).click();
    const flyout = page.getByRole("dialog", { name: "Needs input", exact: true });
    await flyout.getByRole("button", { name: /Claude Code · Release/u }).click();
    await expect.element(flyout).not.toBeInTheDocument();
    expect(app.workspace.activeTab?.focused).toBe(pane);
  });
});

describe("the seen watcher", () => {
  it("explains why a second phone row cannot open during another session's scan", async () => {
    const links = new DrivenLinks();
    const held = deferredInventory();
    const { app, agents, host } = await setup({ links, inventory: held.client });
    links.emit(connectedLink());
    const first = await agents.start({ ...startRequest, hostId: host.id });
    const second = await agents.start({ ...startRequest, hostId: host.id });
    fakeRuntimeControls.setSessions(host.id, [
      {
        id: first.runtimeId,
        name: "Build",
        witness: 1_700_000_500,
        windows: [{ index: 0, name: "shell", panes: 1 }],
      },
    ]);
    try {
      await page.viewport(390, 844);
      await show(app);
      await page
        .getByRole("navigation", { name: "Workspace views" })
        .getByRole("button", { name: /^Agents/ })
        .click();
      const list = page.getByRole("main", { name: "Agents" });
      const firstButton = list.getByRole("button", { name: first.runtimeId + ".", exact: false });
      await expect.element(firstButton).not.toHaveAttribute("aria-haspopup");
      await firstButton.click();
      await list.getByRole("button", { name: "Actions for " + second.runtimeId }).click();
      const sheet = page.getByRole("dialog", { name: "Actions for " + second.runtimeId });
      await expect.element(sheet.getByText("Wait for the current session to open")).toBeVisible();
      await expect
        .element(sheet.getByRole("button", { name: /^Open/ }))
        .toHaveAttribute("aria-disabled", "true");
      held.release();
      await waitFor(() => expect(app.runtimeTabs.openTab(host.id, first)).toBeDefined());
      expect(app.runtimeTabs.openTab(host.id, second)).toBeUndefined();
      await expect
        .element(
          page
            .getByRole("navigation", { name: "Workspace views" })
            .getByRole("button", { name: "Terminal" }),
        )
        .toHaveAttribute("aria-current", "page");
      expect(held.scans).toHaveLength(1);
    } finally {
      held.release();
      await page.viewport(1200, 760);
    }
  });

  it("opens a phone row in Terminal and only marks the result seen on the phone", async () => {
    const { app, agents, host, key } = await hostRow();
    const seen = vi.spyOn(agents, "seen");
    try {
      await page.viewport(390, 844);
      await show(app);
      const nav = page.getByRole("navigation", { name: "Workspace views" });
      await nav.getByRole("button", { name: /^Agents/ }).click();
      agents.report(key, { activity: "idle", result: "completed", unseen: true });
      const list = page.getByRole("main", { name: "Agents" });
      const target = list.getByRole("button", { name: /^work\./ });
      await expect.element(target).toBeVisible();
      expect(seen.mock.calls).toEqual([]);
      await target.click();
      await expect
        .element(nav.getByRole("button", { name: "Terminal" }))
        .toHaveAttribute("aria-current", "page");
      await waitFor(() => expect(app.runtimeTabs.openTab(host.id, key)).toBeDefined());
      await waitFor(() => expect(seen.mock.calls).toEqual([[key, "phone", expect.any(String)]]));
      expect(agents.rows().find((entry) => entry.key.runtimeId === key.runtimeId)).toMatchObject({
        unseen: true,
        phoneUnseen: false,
      });
    } finally {
      await page.viewport(1200, 760);
    }
  });

  it("records a result behind the phone Agents screen only on the desktop where it becomes visible", async () => {
    const { app, agents, host, key } = await hostRow();
    const sent = vi.spyOn(agents, "seen");
    await show(app);
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.runtimeTabs.openTab(host.id, key)).toBeDefined());
    try {
      await page.viewport(390, 844);
      const nav = page.getByRole("navigation", { name: "Workspace views" });
      await nav.getByRole("button", { name: "Agents", exact: true }).click();
      agents.report(key, { activity: "idle", result: "completed", unseen: true });
      const serial = app
        .agentSessions!.backendRows()
        .find((row) => row.key.runtimeId === key.runtimeId)!.resultSerial;
      expect(sent.mock.calls).toEqual([]);
      await page.viewport(1200, 760);
      await waitFor(() => expect(sent.mock.calls).toEqual([[key, "desktop", serial]]));
      expect(
        app.agentSessions!.backendRows().find((row) => row.key.runtimeId === key.runtimeId)
          ?.phoneUnseen,
      ).toBe(true);
    } finally {
      await page.viewport(1200, 760);
    }
  });

  it("keeps a result unread behind a maximized shell until the agent's row shows its pane", async () => {
    const { app, agents, key, agentWindow } = await agentWithShells(2);
    await show(app);
    await rowButton(/^work/).click();
    await allRunning(app, 2);
    const agentPane = paneOfWindow(app, agentWindow)!;
    app.workspace.focusPane(siblingOf(app, agentPane)!);
    app.tabs.toggleMaximize();
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    expect(agents.seenCalls).toEqual([]);

    await rowButton(/^work/).click();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(agentPane));
    expect(agents.seenCalls).toEqual([key]);
  });

  it("distinguishes matching project names on different hosts without opening either", async () => {
    const { app, agents, host, projects } = await setup({ links: new DrivenLinks() });
    for (const hostId of [null, host.id]) {
      projects.setFolder({ host: hostId, path: "/srv/ops" });
      // oxlint-disable-next-line no-await-in-loop -- each save updates the project snapshot
      const { added } = await app.projects.add({ host: hostId, path: "/srv/ops", name: "Ops" });
      const key = { hostId, instance: "local", runtimeId: "same-title" };
      agents.restore(key, "codex", null);
      agents.report(key, { projectId: added.id, activity: "working" });
    }
    await show(app);
    await expect.element(region().getByText("Ops on This computer")).toBeVisible();
    await expect.element(region().getByText("Ops on " + host.label)).toBeVisible();
  });

  it.each([0, 1])(
    "matches the moved agent in control window %i for the tab, activity and Send notes",
    async (agentWindow) => {
      const links = new DrivenLinks();
      const { app, agents, host, projects } = await setup({ links });
      projects.setFolder({ host: host.id, path: "/srv/ops" });
      const { added } = await app.projects.add({ host: host.id, path: "/srv/ops", name: "Ops" });
      links.emit(connectedLink());
      const session = { instance: fakeRuntimeControls.instance(host.id), runtimeId: "$5" };
      const moved = { hostId: host.id, ...session, runtimeId: "$7" };
      const fallback = { hostId: host.id, ...session };
      fakeRuntimeControls.setSessions(host.id, [
        {
          id: session.runtimeId,
          name: "work",
          witness: 30,
          windows: [0, 1].map((index) =>
            index === agentWindow
              ? { index, name: "agent", panes: 1, pane: AGENT_PANE }
              : { index, name: "shell", panes: 1, pane: AGENT_PANE + 1 },
          ),
        },
      ]);
      agents.restore(fallback, "codex", null);
      agents.report(fallback, { projectId: added.id, activity: "idle" });
      agents.restore(moved, "codex", AGENT_PANE);
      agents.report(moved, { projectId: added.id, activity: "working" });
      await show(app);
      app.tabs.attachRuntimeSession(host.id, session, 30, {
        host: host.id,
        project: added.id,
        kind: "agent",
      });
      await allRunning(app, 2);
      const tab = app.workspace.activeTab!;
      const pane = paneIds(tab.root).find(
        (id) => app.workspace.terminal(id)?.tmuxPane === AGENT_PANE,
      )!;
      expect(pane).toBeDefined();
      app.workspace.focusPane(pane);
      const terminal = app.workspace.terminal(pane)!;
      expect(terminal.spec).toMatchObject({ kind: "runtime", key: session });
      await waitFor(() => expect(tabMark(tab.id)?.getAttribute("aria-label")).toBe("Working"));
      const targets = () => app.diffNotes.targets(added.id);
      expect(targets().find((target) => target.paneId === pane)?.statusLabel).toBe("Working");
      // The unbound session row can identify the primary pane, but cannot vouch for a secondary shell.
      const expectedPanes = agentWindow === 0 ? [pane] : paneIds(tab.root);
      expect(targets().map((target) => target.paneId)).toEqual(expectedPanes);

      agents.report(moved, { activity: "idle", result: "completed", unseen: true }, "completed");
      await waitFor(() => expect(agents.seenCalls).toEqual([moved]));
      app.workspace.newTab(HOME_TERMINAL);
      agents.report(moved, { activity: "needsInput", inputKind: "question" }, "needsInput");
      await expect.poll(terminal.getActivity).toBe("waiting");

      agents.report(moved, { projectId: null });
      expect(targets().map((target) => target.paneId)).not.toContain(pane);
      expect(await app.diffNotes.send(added.id, pane, "Review this line", [])).toEqual({
        ok: false,
        reason: "Target session is not an agent in this project",
      });
    },
  );

  it("marks a moved agent pane seen only when its row reveals it in the other session", async () => {
    const { app, agents, host, key, agentWindow } = await agentWithShells(2);
    const destination = { instance: key.instance, runtimeId: "$6" };
    fakeRuntimeControls.add(host.id, {
      id: destination.runtimeId,
      name: "other",
      witness: 42,
      windows: Array.from({ length: 5 }, (_, index) => ({
        index,
        name: "shell",
        panes: 1,
        pane: 100 + index,
      })),
    });
    await show(app);
    await rowButton(/^work/).click();
    await allRunning(app, 2);
    const sourceTab = app.workspace.activeTab!;
    const sourceControl = app.runtimeTabs.runtimeInfo(sourceTab.focused)!.control!;
    app.tabs.attachRuntimeSession(host.id, destination, 42);
    await waitFor(() => expect(app.runtimeTabs.openTab(host.id, destination)).toBeDefined());
    await allRunning(app, 1);
    const destinationTab = app.workspace.activeTab!;
    const destinationControl = app.runtimeTabs.runtimeInfo(destinationTab.focused)!.control!;

    app.workspace.newTab(HOME_TERMINAL);
    const otherTab = app.workspace.activeTab!.id;
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    fakeRuntimeControls.remoteClose(sourceControl, agentWindow);
    fakeRuntimeControls.replacePane(destinationControl, 4, AGENT_PANE, true);
    app.tabs.showTab(sourceTab.id);
    await allRunning(app, 1);
    expect(agents.seenCalls).toEqual([]);
    expect(tabMark(sourceTab.id)).toBeNull();
    app.tabs.showTab(destinationTab.id);
    expect(paneOfWindow(app, 4)).toBeUndefined();
    expect(app.agentSessions!.backendRows()[0]?.unseen).toBe(true);
    app.tabs.showTab(otherTab);

    await rowButton(/^work/).click();
    await waitFor(() => {
      const pane = paneOfWindow(app, 4);
      expect(pane).toBeDefined();
      expect(app.workspace.activeTab?.id).toBe(destinationTab.id);
      expect(app.workspace.activeTab?.focused).toBe(pane);
      expect(
        document.querySelector(`[data-pane-id="${pane}"]`)?.contains(document.activeElement),
      ).toBe(true);
      expect(agents.seenCalls).toEqual([key]);
      expect(app.agentSessions!.backendRows()[0]?.unseen).toBe(false);
    });
    await waitFor(() =>
      expect(tabMark(destinationTab.id)?.getAttribute("aria-label")).toBe("Completed"),
    );
    agents.report(key, { activity: "working", result: null });
    await page
      .getByRole("tablist")
      .getByRole("button", { name: `More actions for ${app.tabNames.nameOf(destinationTab.id)}` })
      .click();
    await page.getByRole("menuitem", { name: "Agent", exact: true }).click();
    await page.getByRole("menuitem", { name: "Cancel Agent Task" }).click();
    expect(agents.cancels).toEqual([key]);
    agents.report(key, { activity: "needsInput", inputKind: "permission" });
    fakeRuntimeControls.loseLink(host.id);
    agents.loseLink(host.id);
    await waitFor(() => {
      expect(app.workspace.terminal(app.workspace.activeTab!.focused)?.getStatus().kind).toBe(
        "cached",
      );
      expect(tabMark(destinationTab.id)?.getAttribute("aria-label")).toBe(
        "Needs input: permission (last known)",
      );
      expect(tabMark(sourceTab.id)).toBeNull();
    });
    await page
      .getByRole("tablist")
      .getByRole("button", { name: `More actions for ${app.tabNames.nameOf(destinationTab.id)}` })
      .click();
    await page.getByRole("menuitem", { name: "Agent", exact: true }).click();
    const cancel = page.getByRole("menuitem", { name: "Cancel Agent Task" });
    await expect.element(cancel).toHaveAttribute("aria-disabled", "true");
    expect(cancel.element().textContent).toContain("no longer attached");
    expect(agents.cancels).toEqual([key]);
  });

  it("keeps a result unseen in a hidden phone split until that pane receives focus", async () => {
    const { app, agents, host, key } = await hostRow();
    await show(app);
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.runtimeTabs.openTab(host.id, key)).toBeDefined());
    const pane = app.workspace.activeTab!.focused;
    app.windowLayout.setFrameMode("narrow", "phone");
    app.workspace.split("row", { kind: "local", project: "home" });
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await settle();
    expect(agents.seenCalls).toEqual([]);
    app.workspace.focusPane(pane);
    await waitFor(() => expect(agents.seenCalls).toEqual([key]));
  });

  it("keeps the result unread behind Start until its terminal is shown", async () => {
    const { app, agents, host, key } = await hostRow();
    await show(app);
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.runtimeTabs.openTab(host.id, key)).toBeDefined());
    app.savedWorkspaces.openStart();
    agents.report(key, { activity: "idle", result: "failed", unseen: true });
    expect(agents.seenCalls).toHaveLength(0);
    app.savedWorkspaces.closeStart();
    await waitFor(() => expect(agents.seenCalls).toEqual([key]));
  });
  it("marks a result seen once its tab is the visible active tab", async () => {
    const links = new DrivenLinks();
    const { app, agents, host } = await setup({ links });
    links.emit(connectedLink());
    const key = await agents.start({ ...startRequest, hostId: host.id });
    fakeRuntimeControls.setSessions(host.id, [
      {
        id: key.runtimeId,
        name: "work",
        witness: 1_700_000_600,
        windows: [{ index: 0, name: "shell", panes: 1 }],
      },
    ]);
    await show(app);
    // Open the row; the attach brings up a live client.
    const attach = vi.spyOn(app.tabs, "attachRuntimeSession");
    await rowButton(/^work/).click();
    await waitFor(() => expect(attach).toHaveBeenCalledTimes(1));
    // Wait until the session's tab holds a live attached client.
    const instance = fakeRuntimeControls.instance(host.id);
    await waitFor(() =>
      expect(
        app.runtimeTabs.openTab(host.id, { instance, runtimeId: key.runtimeId }),
      ).toBeDefined(),
    );
    // The result arrives while the tab is being looked at.
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await waitFor(() => expect(agents.seenCalls).toHaveLength(1));
    expect(agents.seenCalls[0]).toEqual(key);
    // It stays active: the result is not sent twice.
    await settle();
    expect(agents.seenCalls).toHaveLength(1);
  });

  it("marks a second result that arrives during a pending seen, with exactly two calls", async () => {
    const links = new DrivenLinks();
    const { app, agents, host } = await setup({ links });
    links.emit(connectedLink());
    const key = await agents.start({ ...startRequest, hostId: host.id });
    fakeRuntimeControls.setSessions(host.id, [
      {
        id: key.runtimeId,
        name: "work",
        witness: 1_700_000_600,
        windows: [{ index: 0, name: "shell", panes: 1 }],
      },
    ]);
    await show(app);
    const attach = vi.spyOn(app.tabs, "attachRuntimeSession");
    await rowButton(/^work/).click();
    await waitFor(() => expect(attach).toHaveBeenCalledTimes(1));
    const instance = fakeRuntimeControls.instance(host.id);
    await waitFor(() =>
      expect(
        app.runtimeTabs.openTab(host.id, { instance, runtimeId: key.runtimeId }),
      ).toBeDefined(),
    );
    // Hold the seen call open so a second result can land while it is pending.
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const seen = vi.spyOn(agents, "seen").mockImplementation((k) => {
      agents.seenCalls.push(k);
      return gate;
    });
    // The first result: one seen, held pending.
    agents.now = 1_700_000_000_000;
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await waitFor(() => expect(seen).toHaveBeenCalledTimes(1));
    // A second result arrives while the first seen is pending: it is skipped.
    agents.report(key, { activity: "working" });
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await settle();
    expect(seen).toHaveBeenCalledTimes(1);
    // The pending seen settles: the changed result is checked and marked too.
    release();
    await waitFor(() => expect(seen).toHaveBeenCalledTimes(2));
    expect(agents.seenCalls).toHaveLength(2);
    // It does not loop once nothing more changed.
    await settle();
    expect(seen).toHaveBeenCalledTimes(2);
  });

  it("does not mark a result seen while its tab is not active", async () => {
    const links = new DrivenLinks();
    const { app, agents, host } = await setup({ links });
    links.emit(connectedLink());
    const key = await agents.start({ ...startRequest, hostId: host.id });
    fakeRuntimeControls.setSessions(host.id, [
      {
        id: key.runtimeId,
        name: "work",
        witness: 1_700_000_700,
        windows: [{ index: 0, name: "shell", panes: 1 }],
      },
    ]);
    await show(app);
    // The result arrives with no tab open for it.
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await settle();
    expect(agents.seenCalls).toHaveLength(0);
  });

  it("marks a completed and a failed result seen after each attach, once each", async () => {
    const links = new DrivenLinks();
    const { app, agents, host } = await setup({ links });
    links.emit(connectedLink());
    const keyA = await agents.start({ ...startRequest, hostId: host.id });
    const keyB = await agents.start({ ...startRequest, hostId: host.id });
    fakeRuntimeControls.setSessions(host.id, [
      {
        id: keyA.runtimeId,
        name: "alpha",
        witness: 1_700_000_800,
        windows: [{ index: 0, name: "shell", panes: 1 }],
      },
      {
        id: keyB.runtimeId,
        name: "beta",
        witness: 1_700_000_900,
        windows: [{ index: 0, name: "shell", panes: 1 }],
      },
    ]);
    // Both results are unseen before any click.
    agents.report(keyA, { activity: "idle", result: "completed", unseen: true });
    agents.report(keyB, { activity: "idle", result: "failed", unseen: true });
    await show(app);
    // Open the completed row: its result is seen once.
    await rowButton(/^alpha/).click();
    await waitFor(() => expect(agents.seenCalls).toHaveLength(1));
    expect(agents.seenCalls[0]).toEqual(keyA);
    // Open the failed row: its result is seen once.
    await rowButton(/^beta/).click();
    await waitFor(() => expect(agents.seenCalls).toHaveLength(2));
    expect(agents.seenCalls[1]).toEqual(keyB);
    await settle();
    expect(agents.seenCalls).toHaveLength(2);
  });

  it("keeps a result unseen when the attach fails", async () => {
    const { app, agents, key } = await hostRow();
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await show(app);
    // The next attach's check fails, so no live client ever attaches.
    fakeRuntimeControls.failNextCheck("the host did not answer");
    await rowButton(/^work/).click();
    // Wait until the attach was attempted.
    await waitFor(() =>
      expect(fakeRuntimeControls.commands().some((c) => c.startsWith("attach"))).toBe(true),
    );
    await settle();
    // With no live client the result stays unseen.
    expect(agents.seenCalls).toHaveLength(0);
  });

  it("keeps a result unread while its tab stays active, and clears it on return", async () => {
    const { app, agents, host, key, id, instance } = await hostRow();
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await show(app);
    await rowButton(/^work/).click();
    // The attach makes the result seen once.
    await waitFor(() => expect(agents.seenCalls).toHaveLength(1));
    const sessionTab = () => app.runtimeTabs.openTab(host.id, { instance, runtimeId: id });
    await waitFor(() => expect(sessionTab()).toBeDefined());
    const sessionTabId = sessionTab()!.id;
    // Mark it unread on this device.
    app.agentSessions!.markUnread(key);
    await waitFor(() =>
      expect(
        region()
          .getByRole("button", { name: /Not opened yet/u })
          .elements(),
      ).toHaveLength(1),
    );
    // Another event of the same result keeps it unread and sends no seen.
    agents.report(key, { activity: "idle", result: "completed" });
    await settle();
    expect(
      region()
        .getByRole("button", { name: /Not opened yet/u })
        .elements(),
    ).toHaveLength(1);
    expect(agents.seenCalls).toHaveLength(1);
    // Switching away and back clears the unread override.
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    app.tabs.showTab(sessionTabId);
    await waitFor(() =>
      expect(
        region()
          .getByRole("button", { name: /Not opened yet/u })
          .elements(),
      ).toHaveLength(0),
    );
    expect(agents.seenCalls).toHaveLength(1);
  });

  it("does not mark a result seen while the document is hidden, then once on return", async () => {
    const { app, agents, host, key, id, instance } = await hostRow();
    await show(app);
    await rowButton(/^work/).click();
    const sessionTab = () => app.runtimeTabs.openTab(host.id, { instance, runtimeId: id });
    await waitFor(() => expect(sessionTab()).toBeDefined());
    // The document is hidden while the result arrives.
    let hidden = true;
    Object.defineProperty(document, "hidden", { configurable: true, get: () => hidden });
    try {
      agents.report(key, { activity: "idle", result: "completed", unseen: true });
      await settle();
      expect(agents.seenCalls).toHaveLength(0);
      // The document becomes visible again: exactly one seen.
      hidden = false;
      document.dispatchEvent(new Event("visibilitychange"));
      await waitFor(() => expect(agents.seenCalls).toHaveLength(1));
      expect(agents.seenCalls[0]).toEqual(key);
    } finally {
      Reflect.deleteProperty(document, "hidden");
    }
  });

  it("does not repeat a rejected seen for further events of the same result", async () => {
    const { app, agents, host, key, id, instance } = await hostRow();
    await show(app);
    await rowButton(/^work/).click();
    const sessionTab = () => app.runtimeTabs.openTab(host.id, { instance, runtimeId: id });
    await waitFor(() => expect(sessionTab()).toBeDefined());
    // The backend rejects the seen call.
    const seen = vi.spyOn(agents, "seen").mockRejectedValue(new Error("nope"));
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await waitFor(() => expect(seen).toHaveBeenCalledTimes(1));
    // Further events of the same result do not retry it.
    agents.report(key, { activity: "idle", result: "completed" });
    await settle();
    expect(seen).toHaveBeenCalledTimes(1);
  });
});

/** The row of the session `$7` in a store, if it lists one. */
function sevenOf(store: AgentsStore) {
  return store.getSnapshot().rows.find((r) => r.key.runtimeId === "$7");
}

describe("one remote result on two devices", () => {
  it("stays unseen on one device when the other marks it seen", async () => {
    // Each device has its own agent list client and store: two instances,
    // nothing shared between them but the remote session they both found.
    const desktop = new FakeAgents();
    const phone = new FakeAgents();
    const desktopStore = new AgentsStore(desktop);
    const phoneStore = new AgentsStore(phone);
    desktopStore.start();
    phoneStore.start();
    await settle();
    const key = { hostId: "web", instance: "tmux:4242:1700000000", runtimeId: "$7" };
    // The same session key and the same completion evidence reach both.
    for (const device of [desktop, phone]) {
      device.trackHooks("web");
      device.restore(key, "claude-code", 3);
      device.report(key, { activity: "working", source: "hook" });
      device.report(key, { activity: "idle", result: "completed", source: "hook", unseen: true });
    }
    await settle();
    expect(sevenOf(desktopStore)?.unseen).toBe(true);
    expect(sevenOf(phoneStore)?.unseen).toBe(true);
    // The phone shows the result and marks it seen.
    phoneStore.markRead(key, () => {});
    await settle();
    expect(phone.seenCalls).toEqual([key]);
    expect(sevenOf(phoneStore)?.unseen).toBe(false);
    // The desktop was told nothing and still shows it unseen.
    expect(desktop.seenCalls).toEqual([]);
    expect(sevenOf(desktopStore)?.unseen).toBe(true);
    expect(desktopStore.getSnapshot().rows.filter((r) => r.unseen)).toHaveLength(1);
  });
});

describe("the row menu", () => {
  it.each(["desktop", "phone"] as const)(
    "changes the session mute from the %s row actions",
    async (device) => {
      let muted = true;
      const change = vi.fn<(key: AgentKeyView, value: boolean | null) => Promise<boolean>>(
        (_key, value) => {
          if (value !== null) muted = value;
          return Promise.resolve(muted);
        },
      );
      let releaseRead!: (value: boolean) => void;
      change.mockImplementationOnce(
        () =>
          new Promise<boolean>((resolve) => {
            releaseRead = resolve;
          }),
      );
      const agents = Object.assign(new FakeAgents(), { muteNotices: change });
      const { app } = await setup({ agents });
      const key = await agents.start(startRequest);
      const original = { width: window.innerWidth, height: window.innerHeight };
      try {
        await page.viewport(device === "phone" ? 390 : 1200, 844);
        await show(app);
        if (device === "phone") {
          await page
            .getByRole("navigation", { name: "Workspace views" })
            .getByRole("button", { name: /^Agents/u })
            .click();
        }
        const actions = (
          device === "phone" ? page.getByRole("main", { name: "Agents" }) : region()
        ).getByRole("button", { name: "Actions for " + key.runtimeId });
        const role = device === "phone" ? "button" : "menuitem";
        await actions.click();
        const pending = page.getByRole(role, { name: /^Session notifications/u });
        await expect.element(pending).toHaveAttribute("aria-disabled", "true");
        // A DOM click still reaches an aria-disabled button.
        pending.element().dispatchEvent(new MouseEvent("click", { bubbles: true }));
        expect(change.mock.calls).toEqual([[key, null]]);
        releaseRead(muted);
        await page.getByRole(role, { name: "Unmute session notifications" }).click();
        expect(change).toHaveBeenCalledWith(key, null);
        expect(change).toHaveBeenCalledWith(key, false);
        expect(muted).toBe(false);
        await actions.click();
        await page.getByRole(role, { name: "Mute session notifications" }).click();
        expect(change).toHaveBeenCalledWith(key, true);
        expect(muted).toBe(true);
      } finally {
        await page.viewport(original.width, original.height);
      }
    },
  );

  it("marks a finished result unread then read, and drops unread on a status change", async () => {
    const { app, agents } = await setup();
    agents.trackHooks(null);
    const key = await agents.start(startRequest);
    agents.report(key, { activity: "idle", result: "completed", unseen: false });
    // The seen watcher must not fire: the row is on This computer, with no tab.
    await show(app);
    const more = region().getByRole("button", { name: /^Actions for/ });
    await more.click();
    await page.getByRole("menuitem", { name: "Mark as unread" }).click();
    await waitFor(() => expect(app.agentSessions!.getSnapshot().rows[0]?.unseen).toBe(true));
    await waitFor(() =>
      expect(
        region()
          .getByRole("button", { name: /Not opened yet/u })
          .elements(),
      ).toHaveLength(1),
    );
    // A status change drops the unread override.
    agents.report(key, { activity: "working", result: null });
    await settle();
    expect(
      region()
        .getByRole("button", { name: /Not opened yet/u })
        .elements(),
    ).toHaveLength(0);
    // Mark as read now that it is finished again.
    agents.report(key, { activity: "idle", result: "failed", unseen: true });
    await settle();
    await more.click();
    await page.getByRole("menuitem", { name: "Mark as read" }).click();
    await settle();
    expect(agents.seenCalls).toHaveLength(1);
  });

  it("enables Cancel task while working and calls the client once", async () => {
    const { app, agents, key } = await hostRow();
    agents.report(key, { activity: "working" });
    await show(app);
    const more = region().getByRole("button", { name: /^Actions for/ });
    await more.click();
    const cancel = page.getByRole("menuitem", { name: "Cancel task" });
    await expect.element(cancel).not.toHaveAttribute("aria-disabled", "true");
    await cancel.click();
    await settle();
    expect(agents.cancels).toEqual([key]);
    await expect.element(region().getByRole("img", { name: "Cancelling…" })).toBeVisible();
    await more.click();
    await expect.element(cancel).toHaveAttribute("aria-disabled", "true");
    await userEvent.keyboard("{Escape}");
    agents.report(key, { activity: "idle", result: "cancelled" });
    await expect.element(region().getByRole("img", { name: "Cancelled" })).toBeVisible();
  });

  it("disables Cancel task with a reason when idle and when not connected", async () => {
    const { links, app, agents, key } = await hostRow();
    agents.report(key, { activity: "idle", result: "completed", unseen: false });
    await show(app);
    const more = region().getByRole("button", { name: /^Actions for/ });
    await more.click();
    let cancel = page.getByRole("menuitem", { name: "Cancel task" });
    await expect.element(cancel).toHaveAttribute("aria-disabled", "true");
    expect(cancel.element().textContent).toContain("Nothing to cancel");
    await userEvent.keyboard("{Escape}");
    await settle();
    // The link drops while the row works: the reason names the host.
    links.emit(reconnectingLink(1, null));
    agents.report(key, { activity: "working" });
    await settle();
    await more.click();
    cancel = page.getByRole("menuitem", { name: "Cancel task" });
    await expect.element(cancel).toHaveAttribute("aria-disabled", "true");
    expect(cancel.element().textContent).toContain("is not connected");
  });

  it("disables Session info before the session is open", async () => {
    const { app, agents, key } = await hostRow();
    agents.report(key, { activity: "working" });
    await show(app);
    const more = region().getByRole("button", { name: /^Actions for/ });
    await more.click();
    const info = page.getByRole("menuitem", { name: "Session info" });
    await expect.element(info).toHaveAttribute("aria-disabled", "true");
    expect(info.element().textContent).toContain("Open the session first");
  });

  it("opens Session info for the chosen agent and shows its bounded screen evidence", async () => {
    const { app, agents, host, key, id, instance } = await hostRow();
    const body = "📝".repeat(508) + "秋";
    agents.report(key, {
      activity: "working",
      source: "screen",
      explanation: {
        confirmed: {
          source: "screen",
          rule: "working",
          version: 3,
          observedMs: 100,
          text: "Été\u200e" + body + "suite",
        },
        cause: null,
        disagreement: null,
      },
    });
    await show(app);
    const attach = vi.spyOn(app.tabs, "attachRuntimeSession");
    await rowButton(/^work/).click();
    await waitFor(() => expect(attach).toHaveBeenCalledTimes(1));
    // Wait until the open tab holds a client, so Session info is available.
    await waitFor(() => {
      const tab = app.runtimeTabs.openTab(host.id, { instance, runtimeId: id });
      return expect(tab).toBeDefined();
    });
    const more = region().getByRole("button", { name: /^Actions for/ });
    await more.click();
    const info = page.getByRole("menuitem", { name: "Session info" });
    await expect.element(info).not.toHaveAttribute("aria-disabled", "true");
    await info.click();
    await expect
      .poll(() => app.getState().sessionInfo)
      .toBe(app.runtimeTabs.openTab(host.id, { instance, runtimeId: id })?.id);
    const evidence = page.getByRole("region", { name: "Agent status" }).getByLabelText("Evidence");
    await expect.element(evidence).toBeVisible();
    expect(evidence.element().textContent).toBe("Été" + body);
  });

  it("shows each row's menu button on hover or focus, as the reference does", async () => {
    const { app, agents } = await setup();
    agents.trackHooks(null);
    const a = await agents.start(startRequest);
    const b = await agents.start(startRequest);
    agents.report(a, { activity: "working" });
    agents.report(b, { activity: "idle", result: "completed", unseen: false });
    await show(app);
    // A fine pointer, as on a desktop.
    expect(matchMedia("(pointer: fine)").matches).toBe(true);
    const buttons = region().getByRole("button", { name: /^Actions for/ });
    await waitFor(() => expect(buttons.elements()).toHaveLength(2));
    for (const button of buttons.elements()) {
      const row = button.closest("li")!;
      const holder = button.closest<HTMLElement>("[data-row-actions]")!;
      expect(row.matches(":hover")).toBe(false);
      expect(getComputedStyle(holder).opacity).toBe("0");
      // Focus on the row brings the button in.
      row.querySelector<HTMLElement>("button")!.focus();
      expect(getComputedStyle(holder).opacity).toBe("1");
      expect(getComputedStyle(holder).backgroundColor).toBe("rgba(0, 0, 0, 0)");
    }
  });

  it("opens the menu from the visible button by keyboard", async () => {
    const { app, agents } = await setup();
    agents.trackHooks(null);
    await agents.start(startRequest);
    await show(app);
    const row = rowButton(/^\$1/);
    row.element().focus();
    await userEvent.keyboard("{Tab}");
    const more = region().getByRole("button", { name: /^Actions for/ });
    await expect.element(more).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => document.body.querySelector('[role="menu"]')).not.toBeNull();
  });
});
