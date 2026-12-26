// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Agents rows as the sidebar shows them: a row shows the pane its agent
// runs in, a finished result is marked seen once it is shown, and a row menu
// offers Open, Mark read/unread, Session info and Cancel task. The shell and
// the tree are the real ones; the host and the agents are fakes.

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
import { type LiveSessionView, SessionCommandError } from "@/ipc/index.ts";
import type { SessionClient } from "@/ipc/sessions.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import { connectedLink, reconnectingLink } from "@/features/hosts/test-support.ts";
import type { HostLinkClient, LinkView } from "@/ipc/host-links.ts";
import { type PaneId, paneIds } from "@/features/workspace/layout.ts";
import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { workspaceSpecOf } from "@/features/workspace/persist.ts";
import { activateRun } from "./run-activation.ts";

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
  readonly files?: FilesClient;
  readonly links?: HostLinkClient;
  readonly agents?: FakeAgents;
  readonly sessions?: SessionClient;
  readonly store?: ReturnType<typeof fakeWorkspace>;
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
  const agents = options.agents ?? fakeAgents;
  const lifecycle = new FakeLifecycle();
  const app = new Workbench({
    sessions: options.sessions ?? fakeSessions,
    lifecycle,
    projects,
    hosts,
    agentSessions: agents,
    agents: () => Promise.resolve(agents),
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
  await app.savedWorkspaces.restoreWorkspace(options.store ?? fakeWorkspace());
  await Promise.all([app.projects.load(), app.tree.load()]);
  const host = app.hosts.getSnapshot().view.hosts[0];
  if (!host) throw new Error("the fake saved a host");
  return { app, agents, host, projects, lifecycle };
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

/**
 * An agent named "work" that runs in a tab of its own on a connected saved
 * host, shown in the whole window `width` px wide.
 */
async function hostRow({ width, ...options }: SetupOptions & { width?: number } = {}) {
  const links = new DrivenLinks();
  const made = await setup({ links, ...options });
  links.emit(connectedLink());
  const { tabId } = openWork(made.app, made.host.id);
  await show(made.app, width);
  return { ...made, links, tabId, ...(await agentIn(made.app, tabId)) };
}

/** Opens an agent named `name` on the host in a new tab. */
function openWork(app: Workbench, hostId: string, name = "work", projectId: string | null = null) {
  expect(app.tabs.openPlainAgent({ ...startRequest, hostId, projectId }, name, "dev").ok).toBe(
    true,
  );
  return { tabId: app.workspace.activeTab!.id };
}

/** The pane and the key of the agent of `tabId`, once it runs. */
async function agentIn(app: Workbench, tabId: string) {
  const pane = await plainAgentRunning(app, tabId);
  const spec = app.workspace.terminal(pane)?.spec;
  if (spec?.kind !== "plain-agent" || !spec.key) throw new Error("missing plain agent key");
  return { pane, key: spec.key };
}

/** Splits a shell beside the agent, which takes the focus. */
function shellBeside(app: Workbench): PaneId {
  expect(app.workspace.split("row", { kind: "local", project: "home" }).ok).toBe(true);
  return app.workspace.activeTab!.focused;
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

/** Shows another tab, so the agent's is hidden. */
function leave(app: Workbench): string {
  app.workspace.newTab(HOME_TERMINAL);
  return app.workspace.activeTab!.id;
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
 * and no second agent starts.
 */
async function clickRowOwnPane(app: Workbench, tabId: string, session: string): Promise<void> {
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
  expect(fakeAgents.starts.length).toBe(starts);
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
    const key = agents.openPlain(startRequest);
    const other = agents.openPlain({ ...startRequest, cli: "codex" });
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
    const { app, agents, host, key, links, tabId } = await hostRow();
    agents.report(key, { activity: "working" });
    const shellTab = leave(app);
    const terminalTab = app.workspace.getSnapshot().tabs.find((tab) => tab.id === shellTab)!;
    app.workspace.renameTab(terminalTab.id, "Build log");
    const terminal = app.workspace.terminal(terminalTab.focused)!;
    await allRunning(app, 1);
    const trigger = page.getByRole("button", { name: "Nothing needs input", exact: true });
    await trigger.click();
    const dialog = page.getByRole("dialog", { name: "Needs input", exact: true });
    await dialog
      .getByRole("region", { name: "Running sessions" })
      .getByRole("button", { name: /work/ })
      .click();
    expect(app.workspace.activeTab?.id).toBe(tabId);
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
    const a = agents.openPlain(startRequest);
    const b = agents.openPlain({ ...startRequest, cli: "codex" });
    const c = agents.openPlain({ ...startRequest, cli: "opencode" });
    agents.report(a, { activity: "needsInput", changedMs: null });
    agents.report(b, { activity: "needsInput", inputKind: "permission", changedMs: 200 });
    agents.report(c, {
      activity: "needsInput",
      inputKind: "question",
      question: "Which branch?",
      askedMs: 100,
      changedMs: 300,
    });
    const failed = agents.openPlain({ ...startRequest, cli: "custom" });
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
    const list = fakeAgents.list.bind(fakeAgents);
    let replay!: Parameters<FakeAgents["list"]>[0];
    const listed = vi.spyOn(fakeAgents, "list").mockImplementation((receive) => {
      replay = receive;
      return list(receive);
    });
    try {
      const { app, agents, host, pane: agentPane } = await hostRow();
      const pane = app.workspace.terminal(agentPane)!;
      expect(app.tabs.connectHost(host).ok).toBe(true);
      const failed = {
        ...agents.rows()[0]!,
        activity: "idle",
        result: "failed",
        resultSerial: "7",
        unseen: true,
      } as const;
      replay({ kind: "rows", rows: [failed] });
      expect(pane.getActivity()).toBe("idle");
      replay({ kind: "row", row: { ...failed, resultSerial: "8" }, attention: "failed" });
      await expect.poll(pane.getActivity).toBe("error");
    } finally {
      listed.mockRestore();
    }
  });

  it("marks an offscreen agent pane for fresh input and failure, and clears its mark when shown", async () => {
    const { app, agents, host, key, pane } = await hostRow();
    const tab = app.workspace.activeTab!;
    const terminal = app.workspace.terminal(pane)!;
    openWork(app, host.id, "other");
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
    expect(agents.rows()[0]?.result).toBe("failed");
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

  it.each(["tree", "rail", "closed sheet"] as const)(
    "Enter shows the selected agent and reveals its tab from the %s",
    async (from) => {
      const links = new DrivenLinks();
      const { app, agents, host, projects } = await setup({ links });
      projects.setFolder({ host: host.id, path: "/srv/ops" });
      const { added } = await app.projects.add({ host: host.id, path: "/srv/ops", name: "Ops" });
      links.emit(connectedLink());
      const { tabId } = openWork(app, host.id, "work", added.id);
      app.windowLayout.setSidebarForm(from === "rail" ? "rail" : "tree");
      await show(app, from === "closed sheet" ? 540 : 1400);
      const { pane, key } = await agentIn(app, tabId);
      agents.report(key, { activity: "needsInput", inputKind: "permission" });
      shellBeside(app);
      leave(app);
      await expect.poll(() => page.getByRole("tree").elements().length > 0).toBe(from === "tree");
      app.tree.collapseAll();
      const revealed: string[] = [];
      const off = app.tree.onReveal((id) => revealed.push(id));
      await page.getByRole("button", { name: "1 needs input", exact: true }).click();
      const dialog = page.getByRole("dialog", { name: "Needs input", exact: true });
      const row = dialog.getByRole("button", { name: /Claude Code.*Ops on dev/ });
      await expect.element(row).toBeVisible();
      expect(document.activeElement).toBe(row.element());
      await userEvent.keyboard("{Enter}");
      await expect.element(dialog).not.toBeInTheDocument();
      await allRunning(app, 2);
      await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(pane));
      const tab = app.workspace.activeTab!;
      expect(tab.id).toBe(tabId);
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
  it("labels an agent with its project, also in the palette, and shows it there", async () => {
    const links = new DrivenLinks();
    const { app, host, projects } = await setup({ links });
    projects.setFolder({ host: host.id, path: "/srv/ops" });
    const { added } = await app.projects.add({ host: host.id, path: "/srv/ops", name: "Ops" });
    links.emit(connectedLink());
    const { tabId } = openWork(app, host.id, "work", added.id);
    await show(app);
    await agentIn(app, tabId);
    leave(app);
    const row = rowButton(/^work.*Ops on dev/);
    await expect.element(row).toBeVisible();
    app.setPaletteOpen(true);
    const search = page.getByRole("combobox");
    await search.fill("claude code");
    await expect.element(page.getByRole("option", { name: /work.*Ops on dev/i })).toBeVisible();
    await search.fill("Ops");
    // The agent and its tab.
    await expect
      .poll(() => page.getByRole("option", { name: /work.*Ops on dev/i }).elements())
      .toHaveLength(2);
    app.setPaletteOpen(false);
    await row.click();
    await waitFor(() => expect(app.workspace.activeTab?.id).toBe(tabId));
    expect(app.workspace.activeTab?.project).toBe(added.id);
  });

  it("opens the notified session through the window lifecycle event", async () => {
    const { app, key, lifecycle, tabId } = await hostRow();
    leave(app);
    lifecycle.openAgentNotice(key);
    await waitFor(() => expect(app.workspace.activeTab?.id).toBe(tabId));
  });

  it("opens the notified sessions one after the other", async () => {
    const { app, host, key: first, lifecycle } = await hostRow();
    const { tabId } = openWork(app, host.id, "review");
    const { key: second } = await agentIn(app, tabId);
    leave(app);
    lifecycle.openAgentNotice(first);
    lifecycle.openAgentNotice(second);
    await waitFor(() => expect(app.workspace.activeTab?.id).toBe(tabId));
    await waitFor(() => expect(app.getState().notificationTarget).toBeUndefined());
    expect(app.workspace.activeTab?.id).toBe(tabId);
  });

  it("reports the selected pane in order and waits for window focus to mark a result seen", async () => {
    const { app, agents, key } = await hostRow();
    leave(app);
    await settle();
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
      Reflect.deleteProperty(agents, "noticePane");
    }
  });

  it("focuses a row's pane and leaves the tree's open state unchanged", async () => {
    const { app, agents, key, tabId, pane } = await hostRow();
    agents.report(key, { activity: "working" });
    const saved = workspaceSpecOf(
      app.workspace.getSnapshot(),
      (id) => app.workspace.terminal(id)?.spec,
    );
    await expect(fakeWorkspace().save(saved)).resolves.toBeUndefined();
    // Another tab becomes the active one.
    leave(app);
    await settle();
    const treeBefore = app.tree.getSnapshot();
    const tabsBefore = app.workspace.getSnapshot().tabs.length;
    // Click the row: it shows its own tab again and starts nothing.
    await rowButton(/^work/).click();
    await settle();
    expect(app.workspace.activeTab?.id).toBe(tabId);
    expect(app.workspace.activeTab?.focused).toBe(pane);
    expect(app.workspace.getSnapshot().tabs.length).toBe(tabsBefore);
    expect(agents.starts).toHaveLength(1);
    expect(app.tree.getSnapshot()).toEqual(treeBefore);
  });

  it("focuses the agent's own pane when a sibling pane of its tab had the focus", async () => {
    const { app, tabId, pane } = await hostRow();
    // The person works in the shell beside the agent, then in another tab.
    expect(shellBeside(app)).not.toBe(pane);
    leave(app);
    await settle();
    const treeBefore = app.tree.getSnapshot();
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(pane));
    expect(app.workspace.activeTab?.id).toBe(tabId);
    // The keyboard reaches the agent: its terminal holds the document focus.
    const view = document.querySelector(`[data-pane-id="${pane}"]`);
    await waitFor(() => expect(view?.contains(document.activeElement)).toBe(true));
    expect(app.tree.getSnapshot()).toEqual(treeBefore);
  });

  it("focuses the agent's pane while its tab is already the one shown", async () => {
    const { app, pane } = await hostRow();
    shellBeside(app);
    expect(app.workspace.activeTab?.focused).not.toBe(pane);
    app.workspace.renamePane(pane, "Release review");
    const renamed = rowButton(/^Release review\./u);
    await expect.element(renamed.getByText("Release review", { exact: true })).toBeVisible();
    await renamed.click();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(pane));
  });

  it("focuses the agent's pane from the Open item of the row menu", async () => {
    const { app, pane } = await hostRow();
    shellBeside(app);
    leave(app);
    await settle();
    await region()
      .getByRole("button", { name: /^Actions for/ })
      .click();
    await page.getByRole("menuitem", { name: "Open" }).click();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(pane));
  });

  it("runs in an agent tab whose strip shows the agent's status", async () => {
    const { app, agents, key, tabId } = await hostRow();
    agents.report(key, { activity: "working" });
    expect(app.workspace.activeTab).toMatchObject({ id: tabId, kind: "agent" });
    await waitFor(() => expect(tabMark(tabId)?.textContent).toBe("Working"));
  });

  it("shows one tab on a double click and starts nothing", async () => {
    const { app, agents, tabId } = await hostRow();
    leave(app);
    const button = rowButton(/^work/);
    const treeBefore = app.tree.getSnapshot();
    const tabsBefore = app.workspace.getSnapshot().tabs.length;
    await button.click();
    await button.click();
    expect(app.workspace.activeTab?.id).toBe(tabId);
    expect(agents.starts).toHaveLength(1);
    expect(app.workspace.getSnapshot().tabs.length).toBe(tabsBefore);
    expect(app.tree.getSnapshot()).toEqual(treeBefore);
  });

  it("keeps the row of an agent whose connection was lost and shows its pane", async () => {
    const { app, agents, links, tabId, pane } = await hostRow();
    app.workspace.terminal(pane)!.type("drop\r");
    links.emit(reconnectingLink(1, null));
    await waitFor(() => expect(agents.rows()[0]).toMatchObject({ stale: true, attached: false }));
    leave(app);
    const row = region().getByRole("listitem");
    await expect.element(row.getByText("last known").first()).toBeVisible();
    const toasts: string[] = [];
    const off = app.onToast((m) => toasts.push(m));
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.workspace.activeTab?.id).toBe(tabId));
    await settle();
    off();
    expect(app.workspace.activeTab?.focused).toBe(pane);
    expect(toasts).toEqual([]);
    expect(agents.starts).toHaveLength(1);
    await expect.element(row).toBeVisible();
  });

  it("drops the row of an agent whose terminal ended", async () => {
    const { app, agents, pane } = await hostRow();
    await expect.element(rowButton(/^work/)).toBeVisible();
    app.workspace.terminal(pane)!.type("exit\r");
    await waitFor(() => expect(agents.rows()).toEqual([]));
    await expect.element(region().getByRole("listitem")).not.toBeInTheDocument();
  });

  it("says no terminal was found when nothing lists the agent, and starts nothing", async () => {
    const { app, agents } = await setup();
    // Another window holds its terminal.
    agents.openPlain(startRequest);
    await show(app);
    const before = app.workspace.getSnapshot().tabs.length;
    const toasts: string[] = [];
    const off = app.onToast((m) => toasts.push(m));
    await rowButton(/^Claude Code\./u).click();
    await settle();
    off();
    expect(toasts).toEqual(["No running terminal was found for this agent."]);
    expect(app.workspace.getSnapshot().tabs.length).toBe(before);
    expect(agents.starts).toHaveLength(1);
    await expect.element(rowButton(/^Claude Code\./u)).toBeVisible();
  });
});

describe("opening a plain agent's row", () => {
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

  it("distinguishes plain agents with the same title and keeps their names across focus changes", async () => {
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
    await rowButton(/^Release work\./u).click();
    expect(app.workspace.activeTab?.focused).toBe(first);
    await rowButton(/^Review parser\./u).click();
    expect(app.workspace.activeTab?.focused).toBe(second);
  });

  it("renames the agent when it is the only pane left after closing a shell", async () => {
    const { app } = await setup({ agents: fakeAgents });
    const shell = app.workspace.activeTab!;
    expect(app.tabs.openPlainAgent(startRequest, "claude", "This computer").ok).toBe(true);
    const agentTab = app.workspace.activeTab!.id;
    await show(app);
    const pane = await plainAgentRunning(app, agentTab);
    const spec = app.workspace.terminal(pane)!.spec;
    if (spec.kind !== "plain-agent" || !spec.key) throw new Error("missing plain agent key");
    fakeAgents.report(spec.key, { activity: "needsInput", inputKind: "permission" });

    expect(app.workspace.split("row", app.workspace.terminal(shell.focused)!.spec).ok).toBe(true);
    app.workspace.renameTab(agentTab, "Shell work");
    expect(app.commands.run("pane.close").status).toBe("ran");
    await page.getByRole("dialog").getByRole("button", { name: "End process" }).click();
    await expect.poll(() => paneIds(app.workspace.activeTab!.root)).toEqual([pane]);
    await expect.element(rowButton(/^Shell work\./u)).toBeVisible();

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
  it("opens a phone row in Terminal and only marks the result seen on the phone", async () => {
    const { app, agents, key, tabId } = await hostRow();
    leave(app);
    const seen = vi.spyOn(agents, "seen");
    try {
      await page.viewport(390, 844);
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
      expect(app.workspace.activeTab?.id).toBe(tabId);
      await waitFor(() => expect(seen.mock.calls).toEqual([[key, "phone", expect.any(String)]]));
      expect(agents.rows()[0]).toMatchObject({
        unseen: true,
        phoneUnseen: false,
      });
    } finally {
      seen.mockRestore();
      await page.viewport(1200, 760);
    }
  });

  it("records a result behind the phone Agents screen only on the desktop where it becomes visible", async () => {
    const { app, agents, key } = await hostRow();
    const sent = vi.spyOn(agents, "seen");
    try {
      await page.viewport(390, 844);
      const nav = page.getByRole("navigation", { name: "Workspace views" });
      await nav.getByRole("button", { name: "Agents", exact: true }).click();
      agents.report(key, { activity: "idle", result: "completed", unseen: true });
      const serial = app.agentSessions!.backendRows()[0]!.resultSerial;
      expect(sent.mock.calls).toEqual([]);
      await page.viewport(1200, 760);
      await waitFor(() => expect(sent.mock.calls).toEqual([[key, "desktop", serial]]));
      expect(app.agentSessions!.backendRows()[0]?.phoneUnseen).toBe(true);
    } finally {
      sent.mockRestore();
      await page.viewport(1200, 760);
    }
  });

  it("keeps a result unread behind a maximized shell until the agent's row shows its pane", async () => {
    const { app, agents, key, pane } = await hostRow();
    shellBeside(app);
    app.tabs.toggleMaximize();
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    expect(agents.seenCalls).toEqual([]);

    await rowButton(/^work/).click();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(pane));
    expect(agents.seenCalls).toEqual([key]);
  });

  it("distinguishes matching project names on different hosts without opening either", async () => {
    const { app, agents, host, projects } = await setup({ links: new DrivenLinks() });
    for (const hostId of [null, host.id]) {
      projects.setFolder({ host: hostId, path: "/srv/ops" });
      // oxlint-disable-next-line no-await-in-loop -- each save updates the project snapshot
      const { added } = await app.projects.add({ host: hostId, path: "/srv/ops", name: "Ops" });
      const key = { hostId, instance: "plain:9", runtimeId: "pty" };
      agents.restore(key, "codex");
      agents.report(key, { projectId: added.id, activity: "working" });
    }
    await show(app);
    await expect.element(region().getByText("Ops on This computer")).toBeVisible();
    await expect.element(region().getByText("Ops on " + host.label)).toBeVisible();
  });

  it("cancels an agent from its tab menu, and not once its connection was lost", async () => {
    const { app, agents, key, tabId, pane } = await hostRow();
    agents.report(key, { activity: "working" });
    const openCancel = async () => {
      await page
        .getByRole("tablist")
        .getByRole("button", { name: `More actions for ${app.tabNames.nameOf(tabId)}` })
        .click();
      await page.getByRole("menuitem", { name: "Agent", exact: true }).click();
      return page.getByRole("menuitem", { name: "Cancel Agent Task" });
    };
    await (await openCancel()).click();
    expect(agents.cancels).toEqual([key]);
    agents.report(key, { activity: "needsInput", inputKind: "permission" });
    app.workspace.terminal(pane)!.type("drop\r");
    await waitFor(() =>
      expect(tabMark(tabId)?.getAttribute("aria-label")).toBe(
        "Needs input: permission (last known)",
      ),
    );
    const cancel = await openCancel();
    await expect.element(cancel).toHaveAttribute("aria-disabled", "true");
    expect(cancel.element().textContent).toContain("no longer attached");
    expect(agents.cancels).toEqual([key]);
  });

  it("keeps a result unseen in a hidden phone split until that pane receives focus", async () => {
    const { app, agents, key, pane } = await hostRow();
    app.windowLayout.setFrameMode("narrow", "phone");
    app.workspace.split("row", { kind: "local", project: "home" });
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await settle();
    expect(agents.seenCalls).toEqual([]);
    app.workspace.focusPane(pane);
    await waitFor(() => expect(agents.seenCalls).toEqual([key]));
  });

  it("keeps the result unread behind Start until its terminal is shown", async () => {
    const { app, agents, key } = await hostRow();
    app.savedWorkspaces.openStart();
    agents.report(key, { activity: "idle", result: "failed", unseen: true });
    expect(agents.seenCalls).toHaveLength(0);
    app.savedWorkspaces.closeStart();
    await waitFor(() => expect(agents.seenCalls).toEqual([key]));
  });
  it("marks a result seen once its tab is the visible active tab", async () => {
    const { agents, key } = await hostRow();
    // The result arrives while the tab is being looked at.
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await waitFor(() => expect(agents.seenCalls).toHaveLength(1));
    expect(agents.seenCalls[0]).toEqual(key);
    // It stays active: the result is not sent twice.
    await settle();
    expect(agents.seenCalls).toHaveLength(1);
  });

  it("marks a second result that arrives during a pending seen, with exactly two calls", async () => {
    const { agents, key } = await hostRow();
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
    seen.mockRestore();
  });

  it("does not mark a result seen while its tab is not active", async () => {
    const { app, agents, key } = await hostRow();
    leave(app);
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await settle();
    expect(agents.seenCalls).toHaveLength(0);
  });

  it("marks a completed and a failed result seen as each row shows its pane, once each", async () => {
    const { app, agents, host, key: keyA } = await hostRow();
    const { tabId } = openWork(app, host.id, "beta");
    const { key: keyB } = await agentIn(app, tabId);
    leave(app);
    // Both results are unseen before any click.
    agents.report(keyA, { activity: "idle", result: "completed", unseen: true });
    agents.report(keyB, { activity: "idle", result: "failed", unseen: true });
    await settle();
    expect(agents.seenCalls).toHaveLength(0);
    // Open the completed row: its result is seen once.
    await rowButton(/^work/).click();
    await waitFor(() => expect(agents.seenCalls).toHaveLength(1));
    expect(agents.seenCalls[0]).toEqual(keyA);
    // Open the failed row: its result is seen once.
    await rowButton(/^beta/).click();
    await waitFor(() => expect(agents.seenCalls).toHaveLength(2));
    expect(agents.seenCalls[1]).toEqual(keyB);
    await settle();
    expect(agents.seenCalls).toHaveLength(2);
  });

  it("keeps a result unseen when the pane's connection was lost", async () => {
    const { app, agents, key, tabId, pane } = await hostRow();
    leave(app);
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    app.workspace.terminal(pane)!.type("drop\r");
    await waitFor(() => expect(agents.rows()[0]?.attached).toBe(false));
    await rowButton(/^work/).click();
    await waitFor(() => expect(app.workspace.activeTab?.id).toBe(tabId));
    await settle();
    // With no live terminal the result stays unseen.
    expect(agents.seenCalls).toHaveLength(0);
  });

  it("keeps a result unread while its tab stays active, and clears it on return", async () => {
    const { app, agents, key, tabId } = await hostRow();
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await waitFor(() => expect(agents.seenCalls).toHaveLength(1));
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
    app.tabs.showTab(tabId);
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
    const { agents, key } = await hostRow();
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
    const { agents, key } = await hostRow();
    // The backend rejects the seen call.
    const seen = vi.spyOn(agents, "seen").mockRejectedValue(new Error("nope"));
    agents.report(key, { activity: "idle", result: "completed", unseen: true });
    await waitFor(() => expect(seen).toHaveBeenCalledTimes(1));
    // Further events of the same result do not retry it.
    agents.report(key, { activity: "idle", result: "completed" });
    await settle();
    expect(seen).toHaveBeenCalledTimes(1);
    seen.mockRestore();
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
      const key = agents.openPlain(startRequest);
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
        ).getByRole("button", { name: "Actions for Claude Code" });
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
    const key = agents.openPlain(startRequest);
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
    const { agents, key } = await hostRow();
    agents.report(key, { activity: "working" });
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
    const { app, links, agents, key, pane } = await hostRow();
    agents.report(key, { activity: "idle", result: "completed", unseen: false });
    const more = region().getByRole("button", { name: /^Actions for/ });
    await more.click();
    let cancel = page.getByRole("menuitem", { name: "Cancel task" });
    await expect.element(cancel).toHaveAttribute("aria-disabled", "true");
    expect(cancel.element().textContent).toContain("Nothing to cancel");
    await userEvent.keyboard("{Escape}");
    await settle();
    // The connection drops while the row works.
    agents.report(key, { activity: "working" });
    app.workspace.terminal(pane)!.type("drop\r");
    links.emit(reconnectingLink(1, null));
    await settle();
    await more.click();
    cancel = page.getByRole("menuitem", { name: "Cancel task" });
    await expect.element(cancel).toHaveAttribute("aria-disabled", "true");
    expect(cancel.element().textContent).toContain("terminal is no longer attached");
  });

  it("disables Session info while no pane here holds the agent", async () => {
    const { app, agents } = await setup();
    agents.report(agents.openPlain(startRequest), { activity: "working" });
    await show(app);
    const more = region().getByRole("button", { name: /^Actions for/ });
    await more.click();
    const info = page.getByRole("menuitem", { name: "Session info" });
    await expect.element(info).toHaveAttribute("aria-disabled", "true");
    expect(info.element().textContent).toContain("Open the session first");
  });

  it("opens Session info for the chosen agent and shows its bounded screen evidence", async () => {
    const { app, agents, key, tabId } = await hostRow();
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
    const more = region().getByRole("button", { name: /^Actions for/ });
    await more.click();
    const info = page.getByRole("menuitem", { name: "Session info" });
    await expect.element(info).not.toHaveAttribute("aria-disabled", "true");
    await info.click();
    await expect.poll(() => app.getState().sessionInfo).toBe(tabId);
    const evidence = page.getByRole("region", { name: "Agent status" }).getByLabelText("Evidence");
    await expect.element(evidence).toBeVisible();
    expect(evidence.element().textContent).toBe("Été" + body);
  });

  it("shows each row's menu button on hover or focus, as the reference does", async () => {
    const { app, agents } = await setup();
    const a = agents.openPlain(startRequest);
    const b = agents.openPlain(startRequest);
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
    agents.openPlain(startRequest);
    await show(app);
    const row = rowButton(/^Claude Code\./u);
    row.element().focus();
    await userEvent.keyboard("{Tab}");
    const more = region().getByRole("button", { name: /^Actions for/ });
    await expect.element(more).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => document.body.querySelector('[role="menu"]')).not.toBeNull();
  });
});

const SIZE = { cols: 80, rows: 24 };
const CLOSED = "This agent's terminal is closed.";
const NOT_FOUND = "No running terminal was found for this agent.";
const UNLISTED =
  "The terminals that go on without the app could not be listed. This one may still run.";
const codex = { ...startRequest, cli: "codex" };
const LOST = "The connection to this agent was lost and it may still run.";

/** The session of the agent `key` as the backend lists it. */
function running(id: string, key: AgentKeyView): LiveSessionView {
  return {
    id,
    kind: "local",
    hostId: key.hostId,
    outlives: false,
    runsAgent: true,
    agent: { key, cli: "codex", project: null, conversation: null },
    end: null,
    seen: false,
  };
}

/** A backend with sessions that no pane of this page may have; a held list answers late. */
class Listed {
  readonly live: LiveSessionView[] = [];
  readonly attached: string[] = [];
  lists = 0;
  failure: Error | undefined;
  #held: Promise<void> = Promise.resolve();

  /** Holds every later answer until the returned function runs. */
  hold(): () => void {
    let release!: () => void;
    this.#held = new Promise<void>((resolve) => (release = resolve));
    return release;
  }

  readonly client: SessionClient = {
    ...fakeSessions,
    list: async () => {
      this.lists += 1;
      await this.#held;
      if (this.failure) throw this.failure;
      return [...this.live];
    },
    attach: async (id, events) => {
      this.attached.push(id);
      events.onGrid?.(SIZE);
      events.onAttached?.({
        size: SIZE,
        at: 0,
        inputEpoch: 0,
        shell: {
          title: null,
          folder: null,
          program: null,
          firstFolder: null,
          prompted: false,
          numbered: 0,
          marks: [],
        },
      });
      events.onScreenSnapshot?.(SIZE, "Allow this command?", [], 0);
      return {
        id,
        write: async () => {},
        writeBytes: async () => {},
        resize: async () => {},
        acknowledge: async () => {},
        close: async () => {},
      };
    },
  };
}

/** A page with a Codex session, "session-1", that no pane shows. */
async function paneless({ width, ...options }: SetupOptions & { width?: number } = {}) {
  const backend = new Listed();
  const made = await setup({ ...options, sessions: backend.client });
  const key = made.agents.openPlain(codex);
  backend.live.push(running("session-1", key));
  await show(made.app, width);
  backend.lists = 0;
  const toasts: string[] = [];
  made.app.onToast((message) => toasts.push(message));
  const tabs = () => made.app.workspace.getSnapshot().tabs;
  return { ...made, backend, key, toasts, tabs, before: tabs().length };
}

const codexRow = () => rowButton(/^Codex\./u);

/** A second agent, "work", running in a tab of its own that is not the shown one. */
async function openedWork(app: Workbench) {
  expect(app.tabs.openPlainAgent(startRequest, "work", "This computer").ok).toBe(true);
  const tabId = app.workspace.activeTab!.id;
  const agent = await agentIn(app, tabId);
  leave(app);
  return { tabId, ...agent };
}

function screen(app: Workbench, pane: PaneId): string {
  const { active } = app.workspace.terminal(pane)!.terminal.buffer;
  return Array.from(
    { length: active.length },
    (_, y) => active.getLine(y)?.translateToString(true) ?? "",
  ).join("\n");
}

describe("opening a row whose agent has no pane", () => {
  it("shows its running session in one tab after two quick clicks", async () => {
    const { app, agents, backend, tabs, before } = await paneless();
    const release = backend.hold();
    await codexRow().click();
    await codexRow().click();
    release();
    await waitFor(() => expect(backend.attached).toEqual(["session-1"]));
    await settle();
    expect(backend.lists).toBe(1);
    expect(tabs()).toHaveLength(before + 1);
    const tab = app.workspace.activeTab!;
    expect(tab).toMatchObject({ kind: "agent", host: null, project: "home" });
    expect(app.workspace.terminal(tab.focused)!.spec).toMatchObject({
      kind: "plain-agent",
      label: "Codex",
      key: agents.rows()[0]!.key,
    });
    await waitFor(() => expect(screen(app, tab.focused)).toContain("Allow this command?"));
    const view = document.querySelector(`[data-pane-id="${tab.focused}"]`);
    await waitFor(() => expect(view?.contains(document.activeElement)).toBe(true));
    // It opened a view of the session, never a second agent.
    expect(agents.starts).toHaveLength(1);
    await codexRow().click();
    expect(backend.lists).toBe(1);
    expect(tabs()).toHaveLength(before + 1);
  });

  it("brings back the pane kept from another workspace, with its name and output", async () => {
    const backend = new Listed();
    const store = fakeWorkspace();
    await store.saveNamed("Empty", { tabs: [], activeTab: null });
    const { app, agents } = await setup({ sessions: backend.client, store });
    const request = { ...codex, folder: "/home/me" };
    expect(app.tabs.openPlainAgent(request, "Codex", "This computer").ok).toBe(true);
    const agentTab = app.workspace.activeTab!.id;
    await show(app);
    const { pane, key } = await agentIn(app, agentTab);
    const controller = app.workspace.terminal(pane)!;
    app.workspace.renameTab(agentTab, "Release review");
    app.workspace.renamePane(pane, "Reviewer");
    controller.type("echo walnut\r");
    await waitFor(() => expect(screen(app, pane)).toContain("walnut"));
    app.savedWorkspaces.setWorkspaceAction("open");
    const [empty] = await store.listNamed();
    expect(await app.savedWorkspaces.openNamedWorkspace(empty!.id)).toBe(true);
    app.savedWorkspaces.setWorkspaceAction(undefined);
    expect(app.workspace.getRetainedTerminals().map(({ paneId }) => paneId)).toEqual([pane]);
    backend.live.push(running(controller.sessionId!, key));
    // Without a tab it is called what its CLI is.
    await codexRow().click();
    await waitFor(() => expect(app.workspace.terminal(pane)).toBe(controller));
    expect(app.workspace.getRetainedTerminals()).toEqual([]);
    expect(app.workspace.activeTab).toMatchObject({
      name: "Release review",
      folder: "/home/me",
      focused: pane,
    });
    expect(app.workspace.paneName(pane)).toBe("Reviewer");
    expect(screen(app, pane)).toContain("walnut");
    expect(backend.attached).toEqual([]);
    expect(agents.starts).toHaveLength(1);
    await expect.element(rowButton(/^Reviewer\./u)).toBeVisible();
  });

  it("does not give the agent the name of the terminal tab it was in", async () => {
    const store = fakeWorkspace();
    await store.saveNamed("Empty", { tabs: [], activeTab: null });
    const { app, key, backend, tabs } = await paneless({ store });
    const spec = {
      kind: "plain-agent",
      label: "Codex",
      hostId: null,
      hostLabel: "This computer",
      key,
    } as const;
    expect(
      app.workspace.openTemplate({ kind: "pane", spec, session: "session-1" }, HOME_TERMINAL).ok,
    ).toBe(true);
    const pane = app.workspace.activeTab!.focused;
    app.workspace.renameTab(app.workspace.activeTab!.id, "Build");
    await waitFor(() => expect(app.workspace.terminal(pane)!.getStatus().kind).toBe("running"));
    app.savedWorkspaces.setWorkspaceAction("open");
    const [empty] = await store.listNamed();
    expect(await app.savedWorkspaces.openNamedWorkspace(empty!.id)).toBe(true);
    app.savedWorkspaces.setWorkspaceAction(undefined);
    await codexRow().click();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(pane));
    expect(app.workspace.activeTab).toMatchObject({ kind: "agent" });
    expect(app.workspace.activeTab?.name).toBeUndefined();
    expect(tabs().filter((tab) => tab.focused === pane)).toHaveLength(1);
    expect(backend.attached).toEqual(["session-1"]);
  });

  it.each([
    ["has left the list", NOT_FOUND],
    ["is listed as ended", CLOSED],
  ] as const)(
    "says what is known when the agent %s between the click and the answer",
    async (how, said) => {
      const { backend, toasts, tabs, before } = await paneless();
      const release = backend.hold();
      await codexRow().click();
      await waitFor(() => expect(backend.lists).toBe(1));
      expect(toasts).toEqual([]);
      const ended = { ...backend.live[0]!, end: { exitCode: 0, lost: false } };
      backend.live.splice(0, 1, ...(how === "is listed as ended" ? [ended] : []));
      release();
      await waitFor(() => expect(toasts).toEqual([said]));
      expect(backend.attached).toEqual([]);
      expect(tabs()).toHaveLength(before);
    },
  );

  it.each([
    ["has left the list", undefined, LOST],
    ["is listed as ended with its link lost", { exitCode: null, lost: true }, LOST],
    ["is listed as ended", { exitCode: 0, lost: false }, CLOSED],
  ] as const)("goes by what is known of a stale row whose session %s", async (_, end, said) => {
    const { agents, backend, key, toasts, tabs, before } = await paneless();
    agents.detach(key);
    backend.live.splice(0, 1, ...(end ? [{ ...backend.live[0]!, end }] : []));
    await codexRow().click();
    await waitFor(() => expect(toasts).toEqual([said]));
    expect(backend.attached).toEqual([]);
    expect(tabs()).toHaveLength(before);
  });

  it.each([
    ["says a lost link may still run before the row turns stale", [true], LOST],
    ["says closed when the list also confirms an end", [true, false], CLOSED],
  ] as const)("%s", async (_, ends, said) => {
    const { backend, toasts, tabs, before } = await paneless();
    const [one] = backend.live.splice(0);
    backend.live.push(...ends.map((lost) => ({ ...one!, end: { exitCode: null, lost } })));
    await codexRow().click();
    await waitFor(() => expect(toasts).toEqual([said]));
    expect(backend.attached).toEqual([]);
    expect(tabs()).toHaveLength(before);
  });

  it("says no terminal was found once the app dropped a lost session", async () => {
    const { backend, toasts } = await paneless();
    // The row is not stale yet, and nothing ties the session to it any more.
    const end = { exitCode: null, lost: true };
    backend.live.splice(0, 1, { ...backend.live[0]!, agent: null, end });
    await codexRow().click();
    await waitFor(() => expect(toasts).toEqual([NOT_FOUND]));
  });

  it.each([
    ["turns stale", false, LOST],
    ["is current again", true, NOT_FOUND],
  ] as const)("takes the row as it is when the list answers: it %s", async (_, stale, said) => {
    const { agents, backend, key, toasts } = await paneless();
    if (stale) agents.detach(key);
    const release = backend.hold();
    await codexRow().click();
    await waitFor(() => expect(backend.lists).toBe(1));
    if (stale) agents.report(key, { activity: "working" });
    else agents.detach(key);
    backend.live.splice(0);
    release();
    await waitFor(() => expect(toasts).toEqual([said]));
  });

  it("says why the list failed, and opens the session on the next try", async () => {
    const { backend, toasts, tabs, before } = await paneless();
    backend.failure = new SessionCommandError({ code: "unavailable", message: UNLISTED });
    await codexRow().click();
    await waitFor(() => expect(toasts).toEqual([UNLISTED]));
    expect(tabs()).toHaveLength(before);
    backend.failure = undefined;
    await codexRow().click();
    await waitFor(() => expect(backend.attached).toEqual(["session-1"]));
    expect(tabs()).toHaveLength(before + 1);
    expect(toasts).toEqual([UNLISTED]);
  });

  it.each(["host", "instance"] as const)(
    "takes no session whose key differs only in its %s",
    async (part) => {
      const { backend, key, toasts, tabs, before } = await paneless();
      const other =
        part === "host" ? { ...key, hostId: "elsewhere" } : { ...key, instance: "plain:other" };
      backend.live.splice(0, 1, running("session-9", other));
      await codexRow().click();
      await waitFor(() => expect(toasts).toEqual([NOT_FOUND]));
      expect(backend.attached).toEqual([]);
      expect(tabs()).toHaveLength(before);
      backend.live.push(running("session-1", key));
      await codexRow().click();
      await waitFor(() => expect(backend.attached).toEqual(["session-1"]));
    },
  );

  it("focuses a pane that took the session while the list ran", async () => {
    const { app, backend, tabs, before, toasts } = await paneless();
    const release = backend.hold();
    await codexRow().click();
    // Nobody told this pane which agent it shows.
    expect(
      app.workspace.openTemplate(
        { kind: "pane", spec: { kind: "local", project: "home" }, session: "session-1" },
        HOME_TERMINAL,
      ).ok,
    ).toBe(true);
    const taken = app.workspace.activeTab!.focused;
    leave(app);
    release();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(taken));
    await settle();
    expect(tabs()).toHaveLength(before + 2);
    expect(backend.attached).toEqual(["session-1"]);
    expect(toasts).toEqual([]);
  });

  it("focuses a pane of the agent that appeared, though the list says it ended", async () => {
    const { app, backend, key, toasts } = await paneless();
    const release = backend.hold();
    await codexRow().click();
    const spec = {
      kind: "plain-agent",
      label: "Codex",
      hostId: null,
      hostLabel: "This computer",
      key,
    } as const;
    expect(
      app.workspace.openTemplate({ kind: "pane", spec, session: "session-1" }, HOME_TERMINAL).ok,
    ).toBe(true);
    const taken = app.workspace.activeTab!.focused;
    leave(app);
    backend.live.splice(0);
    release();
    await waitFor(() => expect(app.workspace.activeTab?.focused).toBe(taken));
    expect(toasts).toEqual([]);
  });

  it("waits for a pane that is still opening the agent instead of making a second", async () => {
    const backend = new Listed();
    let release!: () => void;
    const answered = new Promise<void>((resolve) => (release = resolve));
    const { app, agents } = await setup({
      sessions: {
        ...backend.client,
        open: async (spec, size, events) => {
          const session = await fakeSessions.open(spec, size, events);
          if (spec.kind !== "plain-agent") return session;
          // The backend lists it before the pane hears its key.
          backend.live.push(running(session.id, session.agentKey!));
          await answered;
          return session;
        },
      },
    });
    await show(app);
    expect(app.tabs.openPlainAgent(codex, "Codex", "This computer").ok).toBe(true);
    const agentTab = app.workspace.activeTab!.id;
    await waitFor(() => expect(agents.rows()).toHaveLength(1));
    leave(app);
    const tabs = app.workspace.getSnapshot().tabs.length;
    backend.lists = 0;
    await codexRow().click();
    await settle();
    // The list is read once that pane has its answer.
    expect(backend.lists).toBe(0);
    expect(app.workspace.getSnapshot().tabs).toHaveLength(tabs);
    release();
    await waitFor(() => expect(app.workspace.activeTab?.id).toBe(agentTab));
    expect(app.workspace.getSnapshot().tabs).toHaveLength(tabs);
    expect(backend.attached).toEqual([]);
  });

  it.each(["disposed", "switched to another workspace"] as const)(
    "opens nothing and says nothing once the window is %s",
    async (how) => {
      const store = fakeWorkspace();
      await store.saveNamed("Empty", { tabs: [], activeTab: null });
      const { app, backend, toasts, tabs } = await paneless({ store });
      const release = backend.hold();
      await codexRow().click();
      await waitFor(() => expect(backend.lists).toBe(1));
      const switchAway = async () => {
        app.savedWorkspaces.setWorkspaceAction("open");
        const [empty] = await store.listNamed();
        return app.savedWorkspaces.openNamedWorkspace(empty!.id);
      };
      if (how === "disposed") app.dispose();
      else await switchAway();
      const after = tabs().length;
      release();
      await settle();
      expect(tabs()).toHaveLength(after);
      expect(backend.attached).toEqual([]);
      expect(toasts).toEqual([]);
    },
  );

  it("goes by the sessions there are once a pane still opening has its answer", async () => {
    const backend = new Listed();
    let release!: () => void;
    const answered = new Promise<void>((resolve) => (release = resolve));
    const { app, agents } = await setup({
      sessions: {
        ...backend.client,
        open: async (spec, size, events) => {
          const session = await fakeSessions.open(spec, size, events);
          if (spec.kind === "plain-agent") await answered;
          return session;
        },
      },
    });
    backend.live.push(running("session-1", agents.openPlain(startRequest)));
    await show(app);
    expect(app.tabs.openPlainAgent(codex, "Codex", "This computer").ok).toBe(true);
    await waitFor(() => expect(agents.rows()).toHaveLength(2));
    leave(app);
    const tabs = app.workspace.getSnapshot().tabs.length;
    const toasts: string[] = [];
    app.onToast((message) => toasts.push(message));
    await rowButton(/^Claude Code\./u).click();
    await settle();
    // The agent ends while the other pane still opens.
    backend.live.splice(0);
    release();
    await waitFor(() => expect(toasts).toEqual([NOT_FOUND]));
    expect(app.workspace.getSnapshot().tabs).toHaveLength(tabs);
    expect(backend.attached).toEqual([]);
  });

  it("takes a pick made after a workspace switch as its own", async () => {
    const store = fakeWorkspace();
    await store.saveNamed("Empty", { tabs: [], activeTab: null });
    const { app, backend, toasts } = await paneless({ store });
    const releaseOld = backend.hold();
    await codexRow().click();
    await waitFor(() => expect(backend.lists).toBe(1));
    app.savedWorkspaces.setWorkspaceAction("open");
    const [empty] = await store.listNamed();
    expect(await app.savedWorkspaces.openNamedWorkspace(empty!.id)).toBe(true);
    app.savedWorkspaces.setWorkspaceAction(undefined);
    const tabs = app.workspace.getSnapshot().tabs.length;
    const releaseNew = backend.hold();
    await codexRow().click();
    await waitFor(() => expect(backend.lists).toBe(2));
    releaseOld();
    await settle();
    // The old pick is done; the new one still takes a second click as its own.
    await codexRow().click();
    await settle();
    expect(backend.lists).toBe(2);
    releaseNew();
    await waitFor(() => expect(backend.attached).toEqual(["session-1"]));
    expect(app.workspace.getSnapshot().tabs).toHaveLength(tabs + 1);
    expect(toasts).toEqual([]);
  });

  it("leaves a palette opened since the pick open", async () => {
    const { app, backend } = await paneless();
    const release = backend.hold();
    app.setPaletteOpen(true);
    await page.getByRole("combobox").fill("codex");
    await page.getByRole("option", { name: /^Codex/u }).click();
    await expect.element(page.getByRole("combobox")).not.toBeInTheDocument();
    await waitFor(() => expect(backend.lists).toBe(1));
    app.setPaletteOpen(true);
    await expect.element(page.getByRole("combobox")).toBeVisible();
    release();
    await waitFor(() => expect(backend.attached).toEqual(["session-1"]));
    await settle();
    expect(app.getState().paletteOpen).toBe(true);
  });

  it.each([
    ["closes the sidebar sheet it was picked from", false],
    ["leaves a sidebar sheet opened since the pick open", true],
  ] as const)("%s", async (_, reopened) => {
    const { app, backend } = await paneless({ width: 540 });
    const openAnother = async () => {
      app.windowLayout.setNavSheet(false);
      await expect.element(codexRow()).not.toBeInTheDocument();
      app.windowLayout.setNavSheet(true);
      await expect.element(codexRow()).toBeVisible();
    };
    const release = backend.hold();
    app.windowLayout.setNavSheet(true);
    await codexRow().click();
    await waitFor(() => expect(backend.lists).toBe(1));
    if (reopened) await openAnother();
    release();
    await waitFor(() => expect(backend.attached).toEqual(["session-1"]));
    await settle();
    expect(app.getState().navSheet).toBe(reopened);
  });

  it.each([
    ["goes from the phone's Agents screen to the agent", [], "Terminal"],
    ["leaves the phone screen gone to since the pick", ["More"], "More"],
    ["leaves a later visit to the phone's Agents screen open", ["More", "Agents"], "Agents"],
  ] as const)("%s", async (_, visits, shown) => {
    const original = { width: window.innerWidth, height: window.innerHeight };
    try {
      await page.viewport(390, 844);
      const { backend } = await paneless({ width: 390 });
      const views = page.getByRole("navigation", { name: "Workspace views" });
      const view = (name: string) =>
        views.getByRole("button", { name: new RegExp(`^${name}`, "u") });
      await view("Agents").click();
      const release = backend.hold();
      await page
        .getByRole("main", { name: "Agents" })
        .getByRole("button", { name: /^Codex\./u })
        .click();
      await waitFor(() => expect(backend.lists).toBe(1));
      for (const name of visits) {
        // oxlint-disable-next-line no-await-in-loop -- one screen after the other
        await view(name).click();
      }
      release();
      await waitFor(() => expect(backend.attached).toEqual(["session-1"]));
      await settle();
      await expect.element(view(shown)).toHaveAttribute("aria-current", "page");
    } finally {
      await page.viewport(original.width, original.height);
    }
  });

  it.each([
    "another agent's row",
    "a notice for another agent",
    "a tab picked in the palette or Needs input",
    "a run picked in the list",
  ] as const)("gives way to %s picked while the sessions are listed", async (newer) => {
    const { app, backend, key, lifecycle, toasts, tabs } = await paneless();
    const work = await openedWork(app);
    const count = tabs().length;
    const release = backend.hold();
    lifecycle.openAgentNotice(key);
    await waitFor(() => expect(backend.lists).toBe(1));
    const picks = {
      "another agent's row": () => rowButton(/^work\./u).click(),
      "a notice for another agent": async () => lifecycle.openAgentNotice(work.key),
      "a tab picked in the palette or Needs input": async () =>
        app.tabs.showTabFromPalette(work.tabId),
      "a run picked in the list": async () => {
        activateRun(app, { kind: "managed", key: work.key });
      },
    };
    await picks[newer]();
    await waitFor(() => expect(app.workspace.activeTab?.id).toBe(work.tabId));
    release();
    await settle();
    expect(app.workspace.activeTab?.id).toBe(work.tabId);
    expect(tabs()).toHaveLength(count);
    expect(backend.attached).toEqual([]);
    expect(toasts).toEqual([]);
  });

  it.each(["older", "newer"] as const)(
    "shows the newer of two agents looked for when the %s list answers first",
    async (first) => {
      const { app, agents, backend, toasts, tabs, before } = await paneless();
      backend.live.push(running("session-2", agents.openPlain(startRequest)));
      const releaseOlder = backend.hold();
      await codexRow().click();
      await waitFor(() => expect(backend.lists).toBe(1));
      const releaseNewer = backend.hold();
      await rowButton(/^Claude Code\./u).click();
      await waitFor(() => expect(backend.lists).toBe(2));
      const releases = [releaseOlder, releaseNewer];
      if (first === "newer") releases.reverse();
      releases[0]!();
      await settle();
      releases[1]!();
      await waitFor(() => expect(backend.attached).toEqual(["session-2"]));
      await settle();
      expect(tabs()).toHaveLength(before + 1);
      expect(app.workspace.terminal(app.workspace.activeTab!.focused)!.spec).toMatchObject({
        key: agents.rows()[1]!.key,
      });
      expect(toasts).toEqual([]);
    },
  );

  it("shows an agent picked again after another one", async () => {
    const { app, backend, tabs } = await paneless();
    await openedWork(app);
    const count = tabs().length;
    const release = backend.hold();
    await codexRow().click();
    await rowButton(/^work\./u).click();
    await codexRow().click();
    release();
    await waitFor(() => expect(backend.attached).toEqual(["session-1"]));
    await settle();
    expect(tabs()).toHaveLength(count + 1);
    expect(app.workspace.terminal(app.workspace.activeTab!.focused)!.spec).toMatchObject({
      label: "Codex",
    });
  });

  it.each(["fails", "has no such session"] as const)(
    "says nothing for a replaced pick whose list %s",
    async (how) => {
      const { app, backend, toasts } = await paneless();
      const work = await openedWork(app);
      const release = backend.hold();
      await codexRow().click();
      await rowButton(/^work\./u).click();
      if (how === "fails") backend.failure = new Error("The list did not come.");
      else backend.live.splice(0);
      release();
      await settle();
      expect(app.workspace.activeTab?.id).toBe(work.tabId);
      expect(toasts).toEqual([]);
    },
  );

  it("leaves the sheet a replaced pick was made in alone", async () => {
    const { app, backend, tabs } = await paneless({ width: 540 });
    const work = await openedWork(app);
    const count = tabs().length;
    const release = backend.hold();
    app.windowLayout.setNavSheet(true);
    await codexRow().click();
    await waitFor(() => expect(backend.lists).toBe(1));
    app.tabs.showTabFromPalette(work.tabId);
    release();
    await settle();
    expect(app.getState().navSheet).toBe(true);
    expect(tabs()).toHaveLength(count);
  });

  it("shows why the tab was refused", async () => {
    const { app, backend, toasts, tabs, before } = await paneless();
    const refused = vi
      .spyOn(app.workspace, "openTemplate")
      .mockReturnValue({ ok: false, reason: "There is no room" });
    await codexRow().click();
    await waitFor(() => expect(toasts).toEqual(["There is no room"]));
    refused.mockRestore();
    expect(backend.attached).toEqual([]);
    expect(tabs()).toHaveLength(before);
  });

  it("opens the session a notice names", async () => {
    const { key, backend, lifecycle } = await paneless();
    lifecycle.openAgentNotice(key);
    await waitFor(() => expect(backend.attached).toEqual(["session-1"]));
  });
});

describe("what a session is called", () => {
  it("is its tab name, else its CLI, in the region, the palette and Needs input", async () => {
    const { app, agents } = await setup();
    // A pane starts its agent once it is shown.
    await show(app);
    expect(app.tabs.openPlainAgent(codex, "work", "This computer").ok).toBe(true);
    await agentIn(app, app.workspace.activeTab!.id);
    expect(app.tabs.openPlainAgent(codex, "work", "This computer").ok).toBe(true);
    await agentIn(app, app.workspace.activeTab!.id);
    // Two sessions no tab shows, and one whose CLI nobody knows.
    const lost = agents.openPlain(codex);
    agents.openPlain(codex);
    agents.restore({ hostId: null, instance: "found", runtimeId: "pty" }, null);
    agents.report(lost, { activity: "needsInput", inputKind: "permission" });
    await expect.element(rowButton(/^work\./u)).toBeVisible();
    await expect.element(rowButton(/^work \(2\)\./u)).toBeVisible();
    await waitFor(() => expect(codexRow().elements()).toHaveLength(2));
    await expect.element(rowButton(/^Agent\./u)).toBeVisible();
    await expect.element(rowButton(/\bpty\b/u)).not.toBeInTheDocument();

    await page.getByRole("button", { name: "1 needs input", exact: true }).click();
    const dialog = page.getByRole("dialog", { name: "Needs input", exact: true });
    await expect
      .element(dialog.getByRole("button", { name: /^Codex \u00b7 Codex Needs input/u }))
      .toBeVisible();
    await userEvent.keyboard("{Escape}");

    app.setPaletteOpen(true);
    await page.getByRole("combobox").fill("agent session codex");
    await expect
      .poll(() => page.getByRole("option", { name: /^Codex/u }).elements())
      .not.toEqual([]);
    await page.getByRole("combobox").fill("pty");
    await expect.element(page.getByRole("option")).not.toBeInTheDocument();
  });

  it("is the pane's own name in the palette, not its tab's", async () => {
    const { app } = await hostRow();
    const tab = app.workspace.activeTab!;
    const agent = tab.focused;
    shellBeside(app);
    app.workspace.renameTab(tab.id, "Split work");
    app.workspace.renamePane(agent, "Reviewer");
    app.setPaletteOpen(true);
    await page.getByRole("combobox").fill("claude code");
    await expect.element(page.getByRole("option", { name: /^Reviewer/u })).toBeVisible();
    app.workspace.renamePane(agent, "Second reader");
    await expect.element(page.getByRole("option", { name: /^Second reader/u })).toBeVisible();
    await expect
      .element(page.getByRole("option", { name: /^Split work/u }))
      .not.toBeInTheDocument();
  });
});
