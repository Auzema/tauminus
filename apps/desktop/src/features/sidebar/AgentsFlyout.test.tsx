// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Agents flyout beside the rail button (issue #155): the rail
// badge counts Needs input, the button opens a flyout of the same groups and
// rows as the sidebar, a row opens once and closes the flyout on success, a
// row's menu does not close it, Pin opens the tree with the region expanded,
// and the host and Agents flyouts are never open together. The shell, tree,
// runtime tabs and inventory are the real ones; the host, its sessions, the
// scans and the agent list are fakes.

import "@/app/styles.css";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Workbench } from "@/app/workbench.ts";
import { Root } from "@/app/Root.tsx";
import { FakeAgents } from "@/ipc/fake-agents.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeRuntimeClient, fakeRuntimeControls } from "@/ipc/fake-runtime.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import { FakeSessionInventory } from "@/ipc/fake-inventory.ts";
import type { SessionInventoryClient } from "@/ipc/inventory.ts";
import { connectedLink } from "@/features/hosts/test-support.ts";
import type { HostLinkClient, LinkView } from "@/ipc/host-links.ts";
import { type PaneId, paneIds } from "@/features/workspace/layout.ts";
import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";

import { Rail } from "./Rail.tsx";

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
  readonly links?: HostLinkClient;
  readonly agents?: FakeAgents;
  readonly inventory?: SessionInventoryClient;
  /** Give the saved host a project, so it has a rail button (default true). */
  readonly hostProject?: boolean;
}

async function setup(options: SetupOptions = {}) {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "dev", address: "dev.test", tags: [] });
  const saved = (await hosts.list()).hosts.find((host) => host.label === "dev");
  if (!saved) throw new Error("the fake saved a host");
  const withProject = options.hostProject !== false;
  const folders: { host: string | null; path: string }[] = [{ host: null, path: "/home/me" }];
  if (withProject) folders.push({ host: saved.id, path: "/srv/api" });
  const projects = fakeProjects({ home: "/home/me", folders, hosts: () => [saved.id] });
  if (withProject) await projects.add({ host: saved.id, path: "/srv/api", name: "api" });
  const agents = options.agents ?? new FakeAgents();
  const inventory = options.inventory ?? new FakeSessionInventory();
  const app = new Workbench({
    sessions: fakeSessions,
    runtime: fakeRuntimeClient,
    projects,
    hosts,
    agentSessions: agents,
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
  await app.savedWorkspaces.restoreWorkspace(fakeWorkspace());
  await Promise.all([app.projects.load(), app.tree.load()]);
  const host = app.hosts.getSnapshot().view.hosts[0];
  if (!host) throw new Error("the fake saved a host");
  return { app, agents, inventory, host };
}

async function show(app: Workbench) {
  return render(
    <div style={{ width: 60, height: 640, display: "flex" }}>
      <Rail shell={app} />
    </div>,
  );
}

const rail = () => page.getByRole("navigation", { name: "Hosts (collapsed)" });
const agentsButton = () => rail().getByRole("button", { name: /^Agents/ });
const flyout = () => page.getByRole("dialog", { name: "Agent sessions on all hosts" });
const flyoutEl = () =>
  document.querySelector<HTMLElement>('dialog[aria-label="Agent sessions on all hosts"]');
const hostFlyout = (host: string) =>
  page.getByRole("dialog", { name: `${host} projects and tabs` });
const hostButton = (name: string) => {
  const found = rail()
    .getByRole("list", { name: "Hosts with projects" })
    .getByRole("button")
    .elements()
    .find((el) => el.getAttribute("aria-label")?.startsWith(`${name},`));
  if (!found) throw new Error(`no rail button for ${name}`);
  return found;
};
const settle = () => new Promise<void>((resolve) => setTimeout(resolve, 40));
const waitFor = (check: () => unknown) => vi.waitFor(check, { timeout: 5000 });
const badge = () => document.querySelector<HTMLElement>(".tm-rail-badge");

const startRequest = {
  hostId: null,
  cli: "claude-code",
  args: [],
  projectId: null,
  folder: null,
  executable: null,
};

/** A connected saved host with one listed session the row names "work". */
async function hostRow() {
  const links = new DrivenLinks();
  const { app, agents, host } = await setup({ links, hostProject: false });
  links.emit(connectedLink());
  const key = await agents.start({ ...startRequest, hostId: host.id });
  const id = key.runtimeId;
  const instance = fakeRuntimeControls.instance(host.id);
  fakeRuntimeControls.setSessions(host.id, [
    { id, name: "work", witness: 1_700_000_800, windows: [{ index: 0, name: "shell", panes: 1 }] },
  ]);
  return { links, app, agents, host, key, id, instance };
}

/** A session inventory whose scans wait on a promise the test releases. */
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

describe("Rail Agents button and badge", () => {
  it("badges the Needs input count as events arrive and hides it at 0", async () => {
    const { app, agents } = await setup({ hostProject: false });
    agents.trackHooks(null);
    await show(app);
    expect(badge()).toBeNull();
    expect(agentsButton().element().getAttribute("aria-label")).toBe("Agents");

    const a = await agents.start(startRequest);
    agents.report(a, { activity: "needsInput", inputKind: "permission" });
    await waitFor(() => expect(badge()?.textContent).toBe("1"));
    expect(agentsButton().element().getAttribute("aria-label")).toBe("Agents, 1 needs input");

    const b = await agents.start(startRequest);
    agents.report(b, { activity: "needsInput", inputKind: "question" });
    await waitFor(() => expect(badge()?.textContent).toBe("2"));
    expect(agentsButton().element().getAttribute("aria-label")).toBe("Agents, 2 need input");

    // Both stop needing input: the badge goes away.
    agents.report(a, { activity: "working" });
    agents.report(b, { activity: "working" });
    await waitFor(() => expect(badge()).toBeNull());
  });

  it("opens the flyout with the same groups and rows, and Escape gives the button focus back", async () => {
    const { app, agents } = await setup({ hostProject: false });
    agents.trackHooks(null);
    const a = await agents.start(startRequest);
    agents.report(a, { activity: "working" });
    await show(app);
    const button = agentsButton();
    await userEvent.click(button.element());
    await expect.element(flyout()).toBeVisible();
    expect(button.element().getAttribute("aria-expanded")).toBe("true");
    // The same group and row the sidebar region shows.
    await expect.element(flyout().getByRole("region", { name: "In progress (1)" })).toBeVisible();
    expect(focusedLabel()).not.toBe("");
    expect(document.activeElement?.closest(".tm-flyout")).not.toBeNull();
    await userEvent.keyboard("{Escape}");
    await vi.waitFor(() => expect(flyoutEl()).toBeNull());
    expect(document.activeElement).toBe(button.element());
    expect(button.element().getAttribute("aria-expanded")).toBe("false");
    // A press outside closes it too.
    await userEvent.click(button.element());
    await expect.element(flyout()).toBeVisible();
    document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    await vi.waitFor(() => expect(flyoutEl()).toBeNull());
  });

  it("never shows the host flyout and the Agents flyout together", async () => {
    const { app, agents } = await setup();
    agents.trackHooks(null);
    await agents.start(startRequest);
    await show(app);
    const dev = hostButton("dev");
    await userEvent.click(dev);
    await expect.element(hostFlyout("dev")).toBeVisible();
    // Opening Agents closes the host flyout.
    await userEvent.click(agentsButton().element());
    await expect.element(flyout()).toBeVisible();
    expect(hostFlyout("dev").elements()).toHaveLength(0);
    // Opening the host flyout closes the Agents flyout.
    await userEvent.click(dev);
    await expect.element(hostFlyout("dev")).toBeVisible();
    expect(flyoutEl()).toBeNull();
  });
});

describe("opening a row from the Agents flyout", () => {
  it("keeps a session accessible when Settings turns off pinning to the sidebar", async () => {
    const { app, agents, key } = await hostRow();
    agents.report(key, { activity: "working" });
    await show(app);
    const attach = vi.spyOn(app.tabs, "attachRuntimeSession");
    await userEvent.click(agentsButton().element());
    const fly = flyout();
    await expect.element(fly).toBeVisible();
    const pin = fly.getByRole("button", { name: "Pin sidebar open" });
    await expect.element(pin).toBeVisible();
    const settings = fakeSettings();
    await settings.set("workspace.agentsRegion", false);
    app.settings.take(await settings.list());
    await expect.element(pin).not.toBeInTheDocument();
    await userEvent.keyboard("{Home}");
    await expect.element(fly.getByRole("button", { name: /^work/ })).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await waitFor(() => expect(attach).toHaveBeenCalledTimes(1));
    await vi.waitFor(() => expect(flyoutEl()).toBeNull());
  });

  it("focuses the agent's own pane in its open tab, not the sibling that had the focus", async () => {
    const links = new DrivenLinks();
    const { app, agents, host } = await setup({ links, hostProject: false });
    links.emit(connectedLink());
    const key = {
      hostId: host.id,
      instance: fakeRuntimeControls.instance(host.id),
      runtimeId: "$5",
    };
    // The agent runs in window 1; window 0 is a shell the person added.
    fakeRuntimeControls.setSessions(host.id, [
      {
        id: "$5",
        name: "work",
        witness: 1_700_000_900,
        windows: [
          { index: 0, name: "shell", panes: 1 },
          { index: 1, name: "claude", panes: 1, pane: 70 },
        ],
      },
    ]);
    agents.restore(key, "claude-code", 70);
    agents.report(key, { activity: "working" });
    // The whole window with the sidebar as a rail: the panes draw, so the
    // session attaches and shows both windows.
    app.windowLayout.setSidebar({ form: "rail", width: 256 });
    await render(
      <div style={{ width: 1200, height: 700 }}>
        <Root shell={app} />
      </div>,
    );
    await app.inventory?.scan(host.id);
    app.tabs.attachRuntimeSession(host.id, key, 1_700_000_900);
    const panes = () => {
      const tab = app.workspace.activeTab;
      return tab ? paneIds(tab.root) : [];
    };
    await waitFor(() =>
      expect(panes().map((p) => app.workspace.terminal(p)?.getStatus().kind)).toEqual([
        "running",
        "running",
      ]),
    );
    const windowOf = (pane: PaneId) => {
      const spec = app.workspace.terminal(pane)?.spec;
      return spec?.kind === "runtime" ? spec.window : undefined;
    };
    const agentPane = panes().find((p) => windowOf(p) === 1)!;
    const shellPane = panes().find((p) => p !== agentPane)!;
    const sessionTab = app.workspace.activeTab!.id;
    app.workspace.focusPane(shellPane);
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    await userEvent.click(agentsButton().element());
    const fly = flyout();
    await expect.element(fly).toBeVisible();
    await fly.getByRole("button", { name: /^work/ }).click();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(agentPane));
    expect(app.workspace.activeTab?.id).toBe(sessionTab);
    await vi.waitFor(() => expect(flyoutEl()).toBeNull());
  });

  it("keeps the flyout open and explains why on a host that is not connected", async () => {
    const links = new DrivenLinks();
    const { app, agents, host } = await setup({ links, hostProject: false });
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
    await app.inventory?.scan(host.id);
    agents.attach(key);
    agents.loseLink(host.id);
    await show(app);
    await userEvent.click(agentsButton().element());
    const fly = flyout();
    await expect.element(fly).toBeVisible();
    const toasts: string[] = [];
    const off = app.onToast((m) => toasts.push(m));
    await fly.getByRole("button", { name: /^work/ }).click();
    await settle();
    off();
    expect(toasts.some((t) => t.includes("is not connected"))).toBe(true);
    await expect.element(flyout()).toBeVisible();
  });

  it("still attaches once when the flyout closes while the scan is held", async () => {
    const links = new DrivenLinks();
    const held = deferredInventory();
    const { app, agents, host } = await setup({
      links,
      inventory: held.client,
      hostProject: false,
    });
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
    agents.report(
      { hostId: host.id, instance, runtimeId: id },
      { activity: "working", stale: false },
    );
    await show(app);
    const attach = vi.spyOn(app.tabs, "attachRuntimeSession");
    await userEvent.click(agentsButton().element());
    const fly = flyout();
    await expect.element(fly).toBeVisible();
    // The inventory has not been scanned yet, so the row is named by its key.
    await fly.getByRole("button", { name: /^\$1/ }).click();
    await settle();
    expect(attach).not.toHaveBeenCalled();
    // Close the flyout while the scan is still held.
    document.body.dispatchEvent(new PointerEvent("pointerdown", { bubbles: true }));
    await vi.waitFor(() => expect(flyoutEl()).toBeNull());
    held.release();
    await waitFor(() => expect(attach).toHaveBeenCalledTimes(1));
    expect(held.scans).toHaveLength(1);
  });

  it("shows a row's menu button on hover or focus, as the reference does", async () => {
    const { app, agents } = await setup({ hostProject: false });
    agents.trackHooks(null);
    const key = await agents.start(startRequest);
    agents.report(key, { activity: "working" });
    await show(app);
    await userEvent.click(agentsButton().element());
    const fly = flyout();
    await expect.element(fly).toBeVisible();
    // Focus starts on the row: it leaves, so neither focus nor the pointer,
    // which stays on the rail button, is on the row.
    expect(matchMedia("(pointer: fine)").matches).toBe(true);
    const button = fly.getByRole("button", { name: /^Actions for/ });
    const row = button.element().closest("li")!;
    const holder = button.element().closest<HTMLElement>("[data-row-actions]")!;
    if (document.activeElement instanceof HTMLElement) document.activeElement.blur();
    expect(row.contains(document.activeElement)).toBe(false);
    expect(row.matches(":hover")).toBe(false);
    expect(getComputedStyle(holder).opacity).toBe("0");
    row.querySelector<HTMLElement>("button")!.focus();
    expect(getComputedStyle(holder).opacity).toBe("1");
    await expect.element(button).toBeVisible();
  });

  it("runs a row's menu without closing the flyout", async () => {
    const { app, agents } = await setup({ hostProject: false });
    agents.trackHooks(null);
    const key = await agents.start(startRequest);
    agents.report(key, { activity: "idle", result: "completed", unseen: false });
    await show(app);
    await userEvent.click(agentsButton().element());
    const fly = flyout();
    await expect.element(fly).toBeVisible();
    await fly.getByRole("button", { name: /^Actions for/ }).click();
    const menu = page.getByRole("menu");
    await expect.element(menu).toBeVisible();
    await menu.getByRole("menuitem", { name: "Mark as unread" }).click();
    await settle();
    // The flyout stayed open through the menu.
    await expect.element(flyout()).toBeVisible();
  });

  it("pins the tree open with the Agents region expanded", async () => {
    const { app, agents } = await setup({ hostProject: false });
    agents.trackHooks(null);
    await agents.start(startRequest);
    app.agentSessions!.setCollapsed(true);
    await show(app);
    await userEvent.click(agentsButton().element());
    const fly = flyout();
    await expect.element(fly).toBeVisible();
    await userEvent.click(fly.getByRole("button", { name: "Pin sidebar open" }));
    expect(app.getState().sidebar.form).toBe("tree");
    expect(app.agentSessions!.getChrome().collapsed).toBe(false);
    await vi.waitFor(() => expect(flyoutEl()).toBeNull());
  });
});

const focusedLabel = () => document.activeElement?.textContent ?? "";
