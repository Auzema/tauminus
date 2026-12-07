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

import { AppShell } from "@/app/shell.ts";
import { Root } from "@/app/Root.tsx";
import { FakeAgents, fakeAgents } from "@/ipc/fake-agents.ts";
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
import { HOME_PROJECT, HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { workspaceSpecOf } from "@/features/workspace/persist.ts";

import { AgentsStore } from "./agents-store.ts";

const shells: AppShell[] = [];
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
  const inventory = options.inventory ?? new FakeSessionInventory();
  const app = new AppShell({
    sessions: fakeSessions,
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
    ...(options.links ? { hostLinks: options.links } : {}),
  });
  shells.push(app);
  await app.hosts.load();
  await app.restoreWorkspace(fakeWorkspace());
  await Promise.all([app.projects.load(), app.tree.load()]);
  const host = app.hosts.getSnapshot().view.hosts[0];
  if (!host) throw new Error("the fake saved a host");
  return { app, agents, inventory, host, projects };
}

async function show(app: AppShell) {
  return render(
    <div style={{ width: 1400, height: 700 }}>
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
  const { app, agents, host } = await setup({ links });
  links.emit(connectedLink());
  const key = await agents.start({ ...startRequest, hostId: host.id });
  const id = key.runtimeId;
  const instance = fakeRuntimeControls.instance(host.id);
  fakeRuntimeControls.setSessions(host.id, [
    { id, name: "work", witness: 1_700_000_800, windows: [{ index: 0, name: "shell", panes: 1 }] },
  ]);
  return { links, app, agents, host, key, id, instance };
}

/** The tmux pane the agent runs in, in the agent's own window. */
const AGENT_PANE = 7000;

/**
 * A connected saved host whose agent session has `count` windows: the agent
 * runs in the last one, the others are shells the person added.
 */
async function agentWithShells(count: number) {
  const links = new DrivenLinks();
  const { app, agents, host } = await setup({ links });
  links.emit(connectedLink());
  const instance = fakeRuntimeControls.instance(host.id);
  const id = "$5";
  const key = { hostId: host.id, instance, runtimeId: id };
  const windows = Array.from({ length: count }, (_, index) =>
    index === count - 1
      ? { index, name: "claude", panes: 1, pane: AGENT_PANE }
      : { index, name: `shell${index}`, panes: 1 },
  );
  fakeRuntimeControls.setSessions(host.id, [{ id, name: "work", witness: 1_700_000_900, windows }]);
  agents.restore(key, "claude-code", AGENT_PANE);
  agents.report(key, { activity: "working" });
  return { app, agents, host, key, agentWindow: count - 1 };
}

/** The pane of the active tab that draws `window` of the session, if one does. */
function paneOfWindow(app: AppShell, window: number): PaneId | undefined {
  const tab = app.workspace.activeTab;
  if (!tab) return undefined;
  return paneIds(tab.root).find((pane) => {
    const spec = app.workspace.terminal(pane)?.spec;
    return spec?.kind === "runtime" && spec.window === window;
  });
}

/** The pane of the active tab beside `pane`: the shell's, in a tab of two. */
function siblingOf(app: AppShell, pane: PaneId): PaneId | undefined {
  const tab = app.workspace.activeTab;
  return tab ? paneIds(tab.root).find((other) => other !== pane) : undefined;
}

/** Every pane of the active tab holds a running client. */
async function allRunning(app: AppShell, panes: number) {
  await waitFor(() => {
    const tab = app.workspace.activeTab;
    expect(
      tab && paneIds(tab.root).map((p) => app.workspace.terminal(p)?.getStatus().kind),
    ).toEqual(Array.from({ length: panes }, () => "running"));
  });
}

/** The pane of the tab `tabId` that holds a plain agent's session. */
function plainPane(app: AppShell, tabId: string): PaneId | undefined {
  const tab = app.workspace.getSnapshot().tabs.find((entry) => entry.id === tabId);
  return (
    tab &&
    paneIds(tab.root).find((pane) => app.workspace.terminal(pane)?.spec.kind === "plain-agent")
  );
}

/** Waits until the plain agent of `tabId` runs, its pane knowing its key. */
async function plainAgentRunning(app: AppShell, tabId: string): Promise<PaneId> {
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
async function clickRowOwnPane(app: AppShell, tabId: string): Promise<void> {
  const attach = vi.spyOn(app, "attachRuntimeSession");
  const starts = fakeAgents.starts.length;
  await region()
    .getByRole("button", { name: `${app.tabNames.nameOf(tabId)}.`, exact: false })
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

describe("opening an Agents row", () => {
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

  it("focuses an attached row's pane and leaves the tree's open state unchanged", async () => {
    const { app, agents, host, key, id, instance } = await hostRow();
    agents.report(key, { activity: "working" });
    await show(app);
    // Open the row; the attach brings up its tab.
    const attach = vi.spyOn(app, "attachRuntimeSession");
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
    const { app, host, key, agentWindow } = await agentWithShells(2);
    await show(app);
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.runtimeTabs.openTab(host.id, key)).toBeDefined());
    await allRunning(app, 2);
    const agentPane = paneOfWindow(app, agentWindow)!;
    app.workspace.focusPane(siblingOf(app, agentPane)!);
    expect(app.workspace.activeTab?.focused).not.toBe(agentPane);
    await settle();
    await rowButton(/^work/).click();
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
    const attach = vi.spyOn(app, "attachRuntimeSession");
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
    const attach = vi.spyOn(app, "attachRuntimeSession");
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
    const attach = vi.spyOn(app, "attachRuntimeSession");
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
    expect(app.openPlainAgent(startRequest, "claude-code", "This computer").ok).toBe(true);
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
    await clickRowOwnPane(app, agentTab);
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
      app.openPlainAgent({ ...startRequest, hostId: host.id }, "claude-code", host.label).ok,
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
    await clickRowOwnPane(app, agentTab);
    await settle();
    expect(fakeAgents.seenCalls).toEqual([spec.key]);
    expect(
      app.agentSessions!.backendRows().find((row) => row.key.runtimeId === "pty")?.unseen,
    ).toBe(false);
  });

  it("focuses the plain agent's own pane when a sibling pane of its tab had the focus", async () => {
    const { app } = await setup({ agents: fakeAgents });
    expect(app.openPlainAgent(startRequest, "claude-code", "This computer").ok).toBe(true);
    const agentTab = app.workspace.activeTab!.id;
    await show(app);
    const pane = await plainAgentRunning(app, agentTab);
    // A shell beside the agent holds the focus, then another tab.
    expect(app.workspace.split("row", { kind: "local", project: HOME_PROJECT }).ok).toBe(true);
    const tab = app.workspace.getSnapshot().tabs.find((entry) => entry.id === agentTab)!;
    const shellPane = paneIds(tab.root).find((other) => other !== pane)!;
    expect(shellPane).toBeDefined();
    app.workspace.focusPane(shellPane);
    expect(app.workspace.activeTab?.focused).toBe(shellPane);
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    await clickRowOwnPane(app, agentTab);
  });
});

describe("the seen watcher", () => {
  it("keeps a result unread behind a maximized shell until the agent's row shows its pane", async () => {
    const { app, agents, key, agentWindow } = await agentWithShells(2);
    await show(app);
    await rowButton(/^work/).click();
    await allRunning(app, 2);
    const agentPane = paneOfWindow(app, agentWindow)!;
    app.workspace.focusPane(siblingOf(app, agentPane)!);
    app.toggleMaximize();
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    expect(agents.seenCalls).toEqual([]);

    await rowButton(/^work/).click();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(agentPane));
    expect(agents.seenCalls).toEqual([key]);
  });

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
    app.attachRuntimeSession(host.id, destination, 42);
    await waitFor(() => expect(app.runtimeTabs.openTab(host.id, destination)).toBeDefined());
    await allRunning(app, 1);
    const destinationTab = app.workspace.activeTab!;
    const destinationControl = app.runtimeTabs.runtimeInfo(destinationTab.focused)!.control!;

    app.workspace.newTab(HOME_TERMINAL);
    const otherTab = app.workspace.activeTab!.id;
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    fakeRuntimeControls.remoteClose(sourceControl, agentWindow);
    fakeRuntimeControls.replacePane(destinationControl, 4, AGENT_PANE, true);
    app.showTab(sourceTab.id);
    await allRunning(app, 1);
    expect(agents.seenCalls).toEqual([]);
    expect(tabMark(sourceTab.id)).toBeNull();
    app.showTab(destinationTab.id);
    expect(paneOfWindow(app, 4)).toBeUndefined();
    expect(app.agentSessions!.backendRows()[0]?.unseen).toBe(true);
    app.showTab(otherTab);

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
    await page.getByRole("menuitem", { name: "Cancel agent task" }).click();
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
    const cancel = page.getByRole("menuitem", { name: "Cancel agent task" });
    await expect.element(cancel).toHaveAttribute("aria-disabled", "true");
    expect(cancel.element().textContent).toContain("no longer attached");
    expect(agents.cancels).toEqual([key]);
  });

  it("keeps the result unread behind Start until its terminal is shown", async () => {
    const { app, agents, host, key } = await hostRow();
    await show(app);
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.runtimeTabs.openTab(host.id, key)).toBeDefined());
    app.openStart();
    agents.report(key, { activity: "idle", result: "failed", unseen: true });
    expect(agents.seenCalls).toHaveLength(0);
    app.closeStart();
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
    const attach = vi.spyOn(app, "attachRuntimeSession");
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
    const attach = vi.spyOn(app, "attachRuntimeSession");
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
    agents.now = 1_700_000_000_100;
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
      expect(region().getByRole("img", { name: "Unseen" }).elements()).toHaveLength(1),
    );
    // Another event of the same result keeps it unread and sends no seen.
    agents.report(key, { activity: "idle", result: "completed" });
    await settle();
    expect(region().getByRole("img", { name: "Unseen" }).elements()).toHaveLength(1);
    expect(agents.seenCalls).toHaveLength(1);
    // Switching away and back clears the unread override.
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    app.showTab(sessionTabId);
    await waitFor(() =>
      expect(region().getByRole("img", { name: "Unseen" }).elements()).toHaveLength(0),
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
      expect(region().getByRole("img", { name: "Unseen" }).elements()).toHaveLength(1),
    );
    // A status change drops the unread override.
    agents.report(key, { activity: "working", result: null });
    await settle();
    expect(region().getByRole("img", { name: "Unseen" }).elements()).toHaveLength(0);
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

  it("opens Session info after the row was opened", async () => {
    const { app, agents, host, key, id, instance } = await hostRow();
    agents.report(key, { activity: "working" });
    await show(app);
    const attach = vi.spyOn(app, "attachRuntimeSession");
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
  });

  it("shows each row's menu button at rest, before any hover or focus", async () => {
    const { app, agents } = await setup();
    agents.trackHooks(null);
    const a = await agents.start(startRequest);
    const b = await agents.start(startRequest);
    agents.report(a, { activity: "working" });
    agents.report(b, { activity: "idle", result: "completed", unseen: false });
    await show(app);
    // A fine pointer, as on a desktop: nothing makes the button show but itself.
    expect(matchMedia("(pointer: fine)").matches).toBe(true);
    const buttons = region().getByRole("button", { name: /^Actions for/ });
    await waitFor(() => expect(buttons.elements()).toHaveLength(2));
    for (const button of buttons.elements()) {
      const row = button.closest("li")!;
      expect(row.matches(":hover")).toBe(false);
      expect(row.contains(document.activeElement)).toBe(false);
      expect(button.getAttribute("aria-expanded")).not.toBe("true");
      // Neither the button nor what holds it is transparent or hidden.
      for (let el: Element | null = button; el && el !== row; el = el.parentElement) {
        const style = getComputedStyle(el);
        expect(style.opacity).toBe("1");
        expect(style.visibility).toBe("visible");
      }
      // oxlint-disable-next-line no-await-in-loop -- each row is checked in turn
      await expect.element(button).toBeVisible();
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
