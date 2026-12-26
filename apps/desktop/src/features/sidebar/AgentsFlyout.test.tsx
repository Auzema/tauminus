// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Agents flyout beside the rail button (issue #155): the rail
// badge counts Needs input, the button opens a flyout of the same groups and
// rows as the sidebar, a row opens once and closes the flyout on success, a
// row's menu does not close it, Pin opens the tree with the region expanded,
// and the host and Agents flyouts are never open together. The shell and the
// tree are the real ones; the host and the agents are fakes.

import "@/app/styles.css";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Workbench } from "@/app/workbench.ts";
import { Root } from "@/app/Root.tsx";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import type { LiveSessionView } from "@/ipc/index.ts";
import type { SessionClient } from "@/ipc/sessions.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import { connectedLink } from "@/features/hosts/test-support.ts";
import type { HostLinkClient, LinkView } from "@/ipc/host-links.ts";
import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";

import { Rail } from "./Rail.tsx";

const shells: Workbench[] = [];
beforeEach(() => fakeAgents.reset());
afterEach(async () => {
  // An open the fake host is still answering would log into the next test.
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
  /** Give the saved host a project, so it has a rail button (default true). */
  readonly hostProject?: boolean;
  readonly sessions?: SessionClient;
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
  const agents = fakeAgents;
  const app = new Workbench({
    sessions: options.sessions ?? fakeSessions,
    projects,
    hosts,
    agentSessions: agents,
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
  return { app, agents, host };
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

/** The agent "work" running in a tab on a connected saved host, with the sidebar as the rail. */
async function hostRow() {
  const links = new DrivenLinks();
  const { app, agents, host } = await setup({ links, hostProject: false });
  links.emit(connectedLink());
  expect(app.tabs.openPlainAgent({ ...startRequest, hostId: host.id }, "work", "dev").ok).toBe(
    true,
  );
  app.windowLayout.setSidebar({ form: "rail", width: 256 });
  await render(
    <div style={{ width: 1200, height: 700 }}>
      <Root shell={app} />
    </div>,
  );
  await waitFor(() => expect(app.activeController()?.getStatus().kind).toBe("running"));
  const { spec } = app.activeController()!;
  if (spec.kind !== "plain-agent" || !spec.key) throw new Error("missing plain agent key");
  const { id: tabId, focused: pane } = app.workspace.activeTab!;
  return { app, agents, key: spec.key, tabId, pane };
}

describe("Rail Agents button and badge", () => {
  it("badges the Needs input count as events arrive and hides it at 0", async () => {
    const { app, agents } = await setup({ hostProject: false });
    await show(app);
    expect(badge()).toBeNull();
    expect(agentsButton().element().getAttribute("aria-label")).toBe("Agents");

    const a = agents.openPlain(startRequest);
    agents.report(a, { activity: "needsInput", inputKind: "permission" });
    await waitFor(() => expect(badge()?.textContent).toBe("1"));
    expect(agentsButton().element().getAttribute("aria-label")).toBe("Agents, 1 needs input");

    const b = agents.openPlain(startRequest);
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
    const a = agents.openPlain(startRequest);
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
    agents.openPlain(startRequest);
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

const done = async () => {};

describe("opening a row from the Agents flyout", () => {
  it("keeps a session accessible when Settings turns off pinning to the sidebar", async () => {
    const { app, agents, key, tabId } = await hostRow();
    agents.report(key, { activity: "working" });
    app.workspace.newTab(HOME_TERMINAL);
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
    await waitFor(() => expect(app.workspace.activeTab?.id).toBe(tabId));
    await vi.waitFor(() => expect(flyoutEl()).toBeNull());
  });

  it("focuses the agent's own pane in its open tab, not the sibling that had the focus", async () => {
    const { app, key, tabId, pane } = await hostRow();
    fakeAgents.report(key, { activity: "working" });
    expect(app.workspace.split("row", { kind: "local", project: "home" }).ok).toBe(true);
    expect(app.workspace.activeTab?.focused).not.toBe(pane);
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    await userEvent.click(agentsButton().element());
    const fly = flyout();
    await expect.element(fly).toBeVisible();
    await fly.getByRole("button", { name: /^work/ }).click();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(pane));
    expect(app.workspace.activeTab?.id).toBe(tabId);
    await vi.waitFor(() => expect(flyoutEl()).toBeNull());
  });

  it("keeps the flyout open and says so when no terminal of the agent is found", async () => {
    const { app, agents, host } = await setup({ hostProject: false });
    agents.openPlain({ ...startRequest, hostId: host.id });
    await show(app);
    await userEvent.click(agentsButton().element());
    const fly = flyout();
    await expect.element(fly).toBeVisible();
    const toasts: string[] = [];
    const off = app.onToast((m) => toasts.push(m));
    await fly.getByRole("button", { name: /^Claude Code\./u }).click();
    await settle();
    off();
    expect(toasts).toEqual(["No running terminal was found for this agent."]);
    await expect.element(flyout()).toBeVisible();
  });

  it("closes only once the session of an agent with no pane is open", async () => {
    let answer!: (list: LiveSessionView[] | Error) => void;
    let held = false;
    const list = () =>
      !held
        ? Promise.resolve([])
        : new Promise<LiveSessionView[]>((resolve, reject) => {
            answer = (result) => (result instanceof Error ? reject(result) : resolve(result));
          });
    const attached: string[] = [];
    const attach: NonNullable<SessionClient["attach"]> = async (id) => {
      attached.push(id);
      return { id, write: done, writeBytes: done, resize: done, acknowledge: done, close: done };
    };
    const { app, agents } = await setup({
      hostProject: false,
      sessions: { ...fakeSessions, list, attach },
    });
    held = true;
    const key = agents.openPlain(startRequest);
    await show(app);
    await userEvent.click(agentsButton().element());
    const fly = flyout();
    await expect.element(fly).toBeVisible();
    const toasts: string[] = [];
    const off = app.onToast((m) => toasts.push(m));
    await fly.getByRole("button", { name: /^Claude Code\./u }).click();
    answer(new Error("The list did not come."));
    await vi.waitFor(() => expect(toasts).toEqual(["The list did not come."]));
    await expect.element(flyout()).toBeVisible();
    await fly.getByRole("button", { name: /^Claude Code\./u }).click();
    await expect.element(flyout()).toBeVisible();
    answer([
      {
        id: "session-1",
        kind: "local",
        hostId: null,
        outlives: false,
        runsAgent: true,
        agent: { key, cli: "claude-code", project: null, conversation: null },
        end: null,
        seen: false,
      },
    ]);
    await vi.waitFor(() => expect(flyoutEl()).toBeNull());
    off();
    expect(app.workspace.activeTab?.kind).toBe("agent");
    await vi.waitFor(() => expect(attached).toEqual(["session-1"]));
  });

  it("shows a row's menu button on hover or focus, as the reference does", async () => {
    const { app, agents } = await setup({ hostProject: false });
    const key = agents.openPlain(startRequest);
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
    const key = agents.openPlain(startRequest);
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
    agents.openPlain(startRequest);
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
