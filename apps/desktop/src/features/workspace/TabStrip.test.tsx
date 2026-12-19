// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { FAKE_SHELLS, fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { FakeSessionInventory } from "@/ipc/fake-inventory.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { ProjectsStore } from "@/features/hosts/projects-store.ts";
import { fakeRuntimeClient, fakeRuntimeControls } from "@/ipc/fake-runtime.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault, sharedFakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import {
  agentKeyId,
  SessionCommandError,
  type AgentStartView,
  type LocalShellView,
  type ProjectView,
  type SessionClient,
  type SessionSpec,
  type SettingsClient,
} from "@/ipc/index.ts";

import { NO_AGENTS } from "./Launcher.tsx";
import { paneIds } from "./layout.ts";
import { type FileTabView, type FileTabsView, PROD_LABEL, TabStrip } from "./TabStrip.tsx";
import { HOME_TERMINAL } from "./workspace.ts";

const shells: Workbench[] = [];
beforeEach(() => fakeRuntimeControls.reset());
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

interface Setup {
  app: Workbench;
  projectsClient: ReturnType<typeof fakeProjects>;
  home: ProjectView;
  api: ProjectView;
  inventory: FakeSessionInventory;
}

/** This computer with Home, and host web with project api; no tab open. */
async function setup({
  localShells,
  projectPath = "/srv/api",
  settings,
  holdOpen,
}: {
  localShells?: () => Promise<LocalShellView[]>;
  projectPath?: string;
  settings?: SettingsClient;
  /** Opens wait for it before they reach the fake. */
  holdOpen?: Promise<void>;
} = {}): Promise<Setup> {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "web", address: "web.test", tags: [] });
  // The fake signs in to vault.test with the shared vault.
  await hosts.saveHost({ label: "secure", address: "vault.test", tags: [] });
  await hosts.saveHost({ label: "router", address: "10.0.0.1", tags: [], protocol: "telnet" });
  // Marked by its prod tag.
  await hosts.saveHost({ label: "live", address: "web.test", tags: ["prod"] });
  // Holds a tmux session that is attached by its key.
  await hosts.saveHost({ label: "jobs", address: "jobs.test", tags: [] });
  const saved = await hosts.list().then((list) => list.hosts.find((h) => h.label === "web"));
  if (!saved) throw new Error("no host");
  const projects = fakeProjects({
    home: "/home/me",
    folders: [
      { host: null, path: "/home/me" },
      { host: null, path: "/home/me/notes" },
      { host: null, path: "/home/me/archive" },
      { host: null, path: "/home/me/moved" },
      { host: saved.id, path: projectPath },
    ],
    hosts: () => [saved.id],
    windowsHosts: projectPath.startsWith("/") ? [] : [saved.id],
  });
  await projects.add({ host: saved.id, path: projectPath, name: "api" });
  const inventory = new FakeSessionInventory();
  const sessions = fakeSessionsOver(projects);
  const app = new Workbench({
    sessions: {
      ...sessions,
      ...(localShells ? { localShells } : {}),
      ...(holdOpen
        ? {
            open: async (...args: Parameters<SessionClient["open"]>) => {
              await holdOpen;
              return sessions.open(...args);
            },
          }
        : {}),
    },
    agents: () => Promise.resolve(fakeAgents),
    agentSessions: fakeAgents,
    runtime: fakeRuntimeClient,
    inventory,
    projects,
    hosts,
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
    ...(settings ? { settings } : {}),
  });
  shells.push(app);
  await app.hosts.load();
  await app.projects.load();
  const all = app.projects.getSnapshot().projects;
  const home = all.find((p) => p.id === "home");
  const api = all.find((p) => p.name === "api");
  if (!home || !api) throw new Error("no projects");
  return { app, home, api, inventory, projectsClient: projects };
}

/** Codex on This computer, in Home. */
const codexHere: AgentStartView = {
  hostId: null,
  cli: "codex",
  args: [],
  projectId: null,
  folder: "/home/me",
  executable: null,
};

/** Room for two panes side by side at their minimum width. */
const WIDE = 1200;

/** The app at the page's width, as the window holds it, or at `width`. */
async function show(app: Workbench, width?: number) {
  return render(
    <div style={{ height: 600, ...(width === undefined ? {} : { width }) }}>
      <Root shell={app} />
    </div>,
  );
}

/** Opens `count` terminals in `project`, each from the one before it. */
function open(app: Workbench, project: ProjectView, count: number): string[] {
  const ids: string[] = [];
  for (let i = 0; i < count; i += 1) {
    expect(app.tabs.newTerminalIn(project).ok).toBe(true);
    const id = app.workspace.activeTab?.id;
    if (!id) throw new Error("no tab");
    ids.push(id);
  }
  return ids;
}

const strip = () => page.getByRole("tablist", { name: "Terminal tabs" });
const tabNames = () =>
  strip()
    .getByRole("tab")
    .elements()
    .map((el) => el.getAttribute("aria-label"));
const tabEl = (id: string) =>
  document.querySelector<HTMLElement>(`[role="tab"][data-tab-id="${id}"]`);
const wrap = (id: string) => document.querySelector<HTMLElement>(`[data-tab-wrap="${id}"]`);
const running = (app: Workbench, tabId: string) =>
  vi.waitFor(() => {
    const tab = app.workspace.getSnapshot().tabs.find((t) => t.id === tabId);
    const terminal = tab && app.workspace.terminal(tab.focused);
    expect(terminal?.getStatus().kind).toBe("running");
  });
/** The terminal of `tabId`'s focused pane. */
const focusedOf = (app: Workbench, tabId: string) => {
  const tab = app.workspace.getSnapshot().tabs.find((t) => t.id === tabId);
  const terminal = tab && app.workspace.terminal(tab.focused);
  if (!terminal) throw new Error("no terminal");
  return terminal;
};
/** Connects to the saved host `label` in a new tab and returns the tab's id. */
function connect(app: Workbench, label: string): string {
  const host = app.hosts.getSnapshot().view.hosts.find((h) => h.label === label);
  if (!host) throw new Error(`no host ${label}`);
  app.tabs.connectHost(host);
  const id = app.workspace.activeTab?.id;
  if (!id) throw new Error("no tab");
  return id;
}
/** Attaches the fake tmux session `runtimeId` of a host in a tab. */
function attach(app: Workbench, label: string, runtimeId = "$1"): string {
  const host = app.hosts.getSnapshot().view.hosts.find((h) => h.label === label);
  if (!host) throw new Error(`no host ${label}`);
  const witness = runtimeId === "$0" ? 1700000100 : runtimeId === "$2" ? 1700000102 : 1700000101;
  app.tabs.attachRuntimeSession(host.id, { instance: "tmux:4242:1700000000", runtimeId }, witness);
  const id = app.workspace.activeTab?.id;
  if (!id) throw new Error("no tab");
  return id;
}
// The strip scrolls in the element around its tab list, which also holds New tab.
const stripEl = () => document.querySelector<HTMLElement>("[role=tablist]")!.parentElement!;
/** The origin mark of `id`'s tab, if it shows one. */
const origin = (id: string) => tabEl(id)?.querySelector<HTMLElement>("[data-origin]");
const tabIds = (app: Workbench) => app.workspace.getSnapshot().tabs.map((t) => t.id);

describe("TabStrip", () => {
  it("shows the shown project's tabs only, and keeps each project's set across switches", async () => {
    const { app, home, api } = await setup();
    const [a, b, c] = open(app, home, 3);
    for (const id of [a, b, c]) app.workspace.renameTab(id!, "pwsh");
    await show(app);
    await expect.poll(tabNames).toEqual(["pwsh", "pwsh (2)", "pwsh (3)"]);

    const [served] = open(app, api, 1);
    await expect.poll(tabNames).toHaveLength(1);
    app.workspace.activateTab(b!);
    await expect.poll(tabNames).toEqual(["pwsh", "pwsh (2)", "pwsh (3)"]);
    await expect
      .element(strip().getByRole("tab", { name: "pwsh (2)" }))
      .toHaveAttribute("aria-selected", "true");

    app.tabs.selectProject(api);
    await expect.poll(tabNames).toHaveLength(1);
    expect(app.workspace.activeTab?.id).toBe(served);
    app.tabs.selectProject(home);
    // Home shows the tab it showed last.
    expect(app.workspace.activeTab?.id).toBe(b);
    await expect.poll(tabNames).toHaveLength(3);
  });

  it("marks a PowerShell tab with the PowerShell icon and leaves other shells generic", async () => {
    const { app, home } = await setup();
    const [ps, bash] = open(app, home, 2);
    app.workspace.renameTab(ps!, "pwsh");
    app.workspace.renameTab(bash!, "bash");
    await show(app);
    await vi.waitFor(() =>
      expect(
        strip().getByRole("tab", { name: "pwsh" }).element().querySelector("[data-mark]"),
      ).toHaveAttribute("data-mark", "PowerShell"),
    );
    expect(
      strip().getByRole("tab", { name: "bash" }).element().querySelector("[data-mark]"),
    ).toBeNull();
  });

  it("scrolls sideways under a vertical wheel, and the page never does", async () => {
    const { app, home } = await setup();
    const ids = open(app, home, 14);
    app.workspace.activateTab(ids[0]!);
    await show(app);
    const list = stripEl();
    await expect.poll(() => list.scrollWidth > list.clientWidth).toBe(true);
    const before = list.scrollLeft;
    list.dispatchEvent(new WheelEvent("wheel", { deltaY: 120, bubbles: true, cancelable: true }));
    await expect.poll(() => list.scrollLeft).toBeGreaterThan(before);
    expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(
      document.documentElement.clientWidth,
    );
    const work = document.querySelector<HTMLElement>("[data-work-area]");
    expect(work).not.toBeNull();
    expect(getComputedStyle(work!).overflowX).toBe("hidden");
  });

  it("reserves secondary action space and fixes launcher geometry", async () => {
    const { app, home } = await setup();
    const [first, second] = open(app, home, 2);
    await show(app, WIDE);
    await document.fonts.ready;
    const launcher = page.getByRole("button", { name: "New tab", exact: true });
    await expect.element(launcher).toBeVisible();
    const launchBox = launcher.element().getBoundingClientRect();
    expect(launchBox).toMatchObject({ width: 36, height: 32 });
    expect(wrap(first!)!.getBoundingClientRect().top).toBe(launchBox.top);
    expect(
      launcher.element().parentElement!.parentElement!.getBoundingClientRect().bottom -
        launchBox.bottom,
    ).toBe(4);
    const tab = tabEl(first!)!;
    const more = wrap(first!)!.querySelector('button[aria-label^="More actions"]')!;
    const close = wrap(first!)!.querySelector('button[aria-label^="Close "]')!;
    const bounds = () => [
      wrap(first!)!.getBoundingClientRect().width,
      tab.querySelector(".truncate")!.getBoundingClientRect().left,
    ];
    await page.elementLocator(tabEl(second!)!).hover();
    const before = bounds();
    expect(getComputedStyle(more).opacity).toBe("0");
    expect(getComputedStyle(close).opacity).toBe("1");
    await page.elementLocator(tab).hover();
    expect(getComputedStyle(more).opacity).toBe("1");
    expect(bounds()).toEqual(before);
    await page.elementLocator(tab).click();
    await expect.element(page.elementLocator(tab)).toHaveAttribute("aria-selected", "true");
    expect(bounds()).toEqual(before);
    await page.elementLocator(tabEl(second!)!).hover();
    tab.focus();
    expect(getComputedStyle(more).opacity).toBe("1");
    expect(bounds()).toEqual(before);
  });

  it("keeps the selected tab in view and caps each tab at 220 px", async () => {
    const { app, home } = await setup();
    const ids = open(app, home, 14);
    app.workspace.activateTab(ids[0]!);
    app.workspace.renameTab(ids[1]!, "a very long name ".repeat(12));
    await show(app);
    await expect.poll(() => wrap(ids[1]!)?.getBoundingClientRect().width).toBeLessThanOrEqual(220);
    expect(wrap(ids[1]!)!.getBoundingClientRect().width).toBeGreaterThan(200);

    const last = ids.at(-1)!;
    app.workspace.activateTab(last);
    const list = stripEl();
    await expect
      .poll(() => {
        const box = wrap(last)!.getBoundingClientRect();
        const view = list.getBoundingClientRect();
        return box.left >= view.left - 1 && box.right <= view.right + 1;
      })
      .toBe(true);
  });

  it("brings the selected tab back into view when the strip narrows", async () => {
    const { app, home } = await setup();
    const ids = open(app, home, 6);
    const last = ids.at(-1)!;
    const original = { width: window.innerWidth, height: window.innerHeight };
    await page.viewport(1600, 900);
    await show(app);
    const inView = () => {
      const box = wrap(last)?.getBoundingClientRect();
      const view = stripEl()?.getBoundingClientRect();
      return !!box && !!view && box.left >= view.left - 1 && box.right <= view.right + 1;
    };
    await expect.poll(() => stripEl() && stripEl().scrollWidth <= stripEl().clientWidth).toBe(true);
    await expect.poll(inView).toBe(true);
    try {
      // The window narrows; the selection stays the same tab.
      await page.viewport(800, 900);
      await expect.poll(() => stripEl().scrollWidth > stripEl().clientWidth).toBe(true);
      await expect.poll(inView).toBe(true);
      expect(app.workspace.activeTab?.id).toBe(last);
    } finally {
      await page.viewport(original.width, original.height);
    }
  });

  it("asks before a middle click ends a local shell: Cancel is focused, End process is the danger", async () => {
    const { app, home } = await setup();
    const [a] = open(app, home, 1);
    await show(app);
    await running(app, a!);
    tabEl(a!)!.dispatchEvent(new MouseEvent("auxclick", { button: 1, bubbles: true }));
    const dialog = page.getByRole("dialog", { name: "Close Terminal?" });
    await expect.element(dialog).toBeVisible();
    await expect
      .element(dialog.getByText("This is a local shell. Closing the tab ends its process."))
      .toBeVisible();
    await expect.element(dialog.getByRole("button", { name: "Cancel" })).toHaveFocus();
    await expect
      .element(dialog.getByRole("button", { name: "End process" }))
      .toHaveClass(/tm-btn-danger/u);
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(app.workspace.getSnapshot().tabs.map((t) => t.id)).toEqual([a]);
  });

  it("asks once before Close other tabs ends their shells, and keeps them all on Cancel", async () => {
    const { app, home } = await setup();
    const [a, b, c] = open(app, home, 3);
    await show(app);
    await running(app, c!);
    const closeOthers = async () => {
      tabEl(a!)!.focus();
      await userEvent.keyboard("{Shift>}{F10}{/Shift}");
      await page.getByRole("menuitem", { name: "Close Other Tabs" }).click();
    };
    await closeOthers();
    const dialog = page.getByRole("dialog", { name: "Close 2 tabs?" });
    await expect.element(dialog).toBeVisible();
    await expect
      .element(dialog.getByText("This is a local shell. Closing the tab ends its process."))
      .toBeVisible();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(tabIds(app)).toEqual([a, b, c]);

    await closeOthers();
    await dialog.getByRole("button", { name: "End process" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(tabIds(app)).toEqual([a]);
  });

  it("gives a tmux tab's Split entries its reason even when another tab is shown", async () => {
    const { app } = await setup();
    const jobs = attach(app, "jobs", "$0");
    // A plain terminal on the same host, shown in the same strip.
    connect(app, "jobs");
    await show(app);
    tabEl(jobs)!.focus();
    await userEvent.keyboard("{Shift>}{F10}{/Shift}");
    const split = page.getByRole("menuitem", { name: /^Split Right/u });
    await expect.element(split).toHaveAttribute("aria-disabled", "true");
    await expect.element(split).toHaveAccessibleDescription(/A tmux tab shows its windows itself/u);
    await userEvent.keyboard("{Escape}");
  });

  it("keeps a running plain agent when its close is cancelled, and ends it on End process", async () => {
    const { app } = await setup();
    expect(app.tabs.openPlainAgent(codexHere, "Codex", "This computer").ok).toBe(true);
    const id = app.workspace.activeTab!.id;
    await show(app);
    await running(app, id);
    const tab = app.workspace.getSnapshot().tabs.find((t) => t.id === id)!;
    const spec = app.workspace.terminal(tab.focused)?.spec;
    if (spec?.kind !== "plain-agent" || !spec.key) throw new Error("no agent key");
    const key = spec.key;
    const row = () => fakeAgents.rows().find((item) => agentKeyId(item.key) === agentKeyId(key));
    expect(row()).toBeDefined();

    tabEl(id)!.dispatchEvent(new MouseEvent("auxclick", { button: 1, bubbles: true }));
    const dialog = page.getByRole("dialog");
    await expect
      .element(
        dialog.getByText("This is an agent in a local terminal. Closing the tab ends its process."),
      )
      .toBeVisible();
    await expect.element(dialog.getByRole("button", { name: "Cancel" })).toHaveFocus();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(app.workspace.getSnapshot().tabs.map((t) => t.id)).toEqual([id]);
    expect(app.workspace.terminal(tab.focused)?.getStatus().kind).toBe("running");
    expect(row()).toBeDefined();

    tabEl(id)!.dispatchEvent(new MouseEvent("auxclick", { button: 1, bubbles: true }));
    await page.getByRole("dialog").getByRole("button", { name: "End process" }).click();
    await expect.poll(() => app.workspace.getSnapshot().tabs.length).toBe(0);
    await vi.waitFor(() => expect(row()).toBeUndefined());
  });

  it("keeps a lost plain agent's row and last activity on a saved host", async () => {
    const { app } = await setup();
    const web = app.hosts.getSnapshot().view.hosts.find((h) => h.label === "web")!;
    const request = { ...codexHere, hostId: web.id, folder: "/srv/app" };
    expect(app.tabs.openPlainAgent(request, "Codex", "web").ok).toBe(true);
    const id = app.workspace.activeTab!.id;
    await show(app);
    await running(app, id);
    const tab = app.workspace.getSnapshot().tabs.find((t) => t.id === id)!;
    const terminal = app.workspace.terminal(tab.focused)!;
    const spec = terminal.spec;
    if (spec?.kind !== "plain-agent" || !spec.key) throw new Error("no agent key");
    const key = spec.key;
    const row = () => fakeAgents.rows().find((item) => agentKeyId(item.key) === agentKeyId(key));
    const status = () => document.getElementById(`tab-agent-status-${id}`);
    fakeAgents.report(key, { activity: "working" });
    await vi.waitFor(() => expect(status()?.getAttribute("aria-label")).toBe("Working"));

    terminal.type("drop\r");
    await vi.waitFor(() => expect(row()?.stale).toBe(true));
    expect(row()).toMatchObject({ attached: false, activity: "working" });
    await vi.waitFor(() =>
      expect(status()?.getAttribute("aria-label")).toBe("Working (last known)"),
    );
  });

  it("shows a plain agent tab as Starting while its open is pending", async () => {
    let release!: () => void;
    const holdOpen = new Promise<void>((done) => {
      release = done;
    });
    const { app } = await setup({ holdOpen });
    expect(app.tabs.openPlainAgent(codexHere, "Codex", "This computer").ok).toBe(true);
    const id = app.workspace.activeTab!.id;
    await show(app);
    const status = () => document.getElementById(`tab-agent-status-${id}`);
    await vi.waitFor(() => expect(status()?.textContent).toBe("Starting"));
    const tab = app.workspace.getSnapshot().tabs.find((t) => t.id === id)!;
    expect(app.workspace.terminal(tab.focused)?.getStatus().kind).toBe("starting");

    release();
    await running(app, id);
    const spec = app.workspace.terminal(tab.focused)?.spec;
    expect(spec?.kind === "plain-agent" && spec.key !== undefined).toBe(true);
    expect(status()).not.toBeNull();
  });

  it("closes from the Close button to the tab it was opened from, else the last tab", async () => {
    const { app, home } = await setup();
    const [a, b, c] = open(app, home, 3);
    app.workspace.activateTab(b!);
    await show(app);
    await running(app, b!);
    await strip().getByRole("button", { name: "Close Terminal (2)" }).click();
    await page.getByRole("button", { name: "End process" }).click();
    // b was opened from a; the last tab would be c.
    expect(app.workspace.activeTab?.id).toBe(a);
    await expect.poll(tabNames).toEqual(["Terminal", "Terminal (2)"]);

    app.workspace.closeTab(a!);
    expect(app.workspace.activeTab?.id).toBe(c);
  });

  it("closes a tab whose shell ended without asking", async () => {
    const { app, home } = await setup();
    const [a, b] = open(app, home, 2);
    await show(app);
    await running(app, b!);
    const tab = app.workspace.activeTab!;
    const terminal = app.workspace.terminal(tab.focused)!;
    terminal.type("exit 3\r");
    await vi.waitFor(() => expect(terminal.getStatus().kind).toBe("exited"));
    tabEl(b!)!.dispatchEvent(new MouseEvent("auxclick", { button: 1, bubbles: true }));
    await expect.poll(() => app.workspace.getSnapshot().tabs.map((t) => t.id)).toEqual([a]);
    expect(document.querySelector("dialog[open], [role=dialog]")).toBeNull();
  });

  it("leaves the project picked when its last tab closes, with a way to open one", async () => {
    const { app, home, api } = await setup();
    open(app, api, 1);
    const [a] = open(app, home, 1);
    await show(app);
    app.workspace.closeTab(a!);
    expect(app.workspace.activeTab).toBeUndefined();
    expect(app.getState().pickedProject).toBe(home.id);
    await expect.poll(tabNames).toEqual([]);
    await expect.element(page.getByText("No open tabs in Home")).toBeVisible();
    await page.getByRole("button", { name: "Open terminal" }).click();
    expect(app.workspace.activeTab).toMatchObject({ project: home.id });
  });

  it("marks what happened in a hidden tab with a named shape of its own", async () => {
    const { app, home } = await setup();
    const [unread, waiting, error, shown] = open(app, home, 4);
    await show(app);
    // Each pane starts once shown.
    for (const id of [unread, waiting, error, shown]) {
      app.workspace.activateTab(id!);
      // oxlint-disable-next-line no-await-in-loop -- one tab is shown at a time
      await running(app, id!);
    }
    const terminal = (tabId: string) => {
      const tab = app.workspace.getSnapshot().tabs.find((t) => t.id === tabId)!;
      return app.workspace.terminal(tab.focused)!;
    };
    terminal(unread!).type("echo done\r");
    terminal(waiting!).terminal.write("\u0007");
    terminal(error!).type("fail build\r");
    await expect.element(tabEl(unread!)!).toHaveAccessibleDescription("New output");
    await expect.element(tabEl(waiting!)!).toHaveAccessibleDescription("Asks for input");
    await expect.element(tabEl(error!)!).toHaveAccessibleDescription("Error");
    const shapes = ["New output", "Asks for input", "Error"].map(
      (name) => page.getByRole("img", { name }).element().innerHTML,
    );
    expect(new Set(shapes).size).toBe(3);
    expect(tabEl(shown!)!.getAttribute("aria-describedby")).toBeNull();
    // Shown, the mark goes.
    app.workspace.activateTab(waiting!);
    await expect.poll(() => tabEl(waiting!)!.getAttribute("aria-describedby")).toBeNull();
  });

  it("opens the menu from the keyboard with the reference's items in its order", async () => {
    const { app, home } = await setup();
    const [a] = open(app, home, 1);
    await show(app);
    tabEl(a!)!.focus();
    await userEvent.keyboard("{Shift>}{F10}{/Shift}");
    const menu = page.getByRole("menu", { name: "Actions for Terminal" });
    await expect.element(menu).toBeVisible();
    const labels = menu
      .getByRole("menuitem")
      .elements()
      .map((el) => el.querySelector("span")?.textContent ?? "");
    expect(labels).toEqual([
      "Close",
      "Close Other Tabs",
      "Close All Tabs",
      "Close Tabs to the Left",
      "Close Tabs to the Right",
      "Copy Path/Reference…",
      "Split Right",
      "Split Down",
      "Maximize Pane",
      "Close Pane",
      "Pin Tab",
      "Rename Tab…",
      "Rename Pane…",
      "Session",
    ]);
    await expect
      .element(menu.getByRole("menuitem", { name: /Maximize Pane/u }))
      .toHaveAttribute("aria-disabled", "true");
    await expect
      .element(menu.getByRole("menuitem", { name: /Split and Move/u }))
      .not.toBeInTheDocument();
    await userEvent.keyboard("{Escape}");
    await expect.element(menu).not.toBeInTheDocument();
    expect(document.activeElement).toBe(tabEl(a!));
  });

  it("copies the working directory and tab name from Copy Path/Reference…", async () => {
    const { app, home } = await setup();
    const [a] = open(app, home, 1);
    const copied: string[] = [];
    vi.spyOn(app.terminalTools, "copyText").mockImplementation((text) => void copied.push(text));
    await show(app);
    await strip().getByRole("button", { name: "More actions for Terminal" }).click();
    await page.getByRole("menuitem", { name: "Copy Path/Reference…" }).click();
    const sub = page.getByRole("menu", { name: "Copy Path/Reference" });
    await expect.element(sub.getByRole("menuitem", { name: /Back/u })).toBeVisible();
    await expect
      .element(sub.getByRole("menuitem", { name: /Copy session name/u }))
      .toHaveAttribute("data-reason", "Not a tmux or Herdr session");
    await sub.getByRole("menuitem", { name: /Copy working directory/u }).click();
    expect(copied).toEqual(["/home/me"]);
    await strip().getByRole("button", { name: "More actions for Terminal" }).click();
    // Closing left the copy level: the menu opens at its own items again.
    await page.getByRole("menuitem", { name: "Copy Path/Reference…" }).click();
    await page.getByRole("menuitem", { name: /Copy tab name/u }).click();
    expect(copied).toEqual(["/home/me", "Terminal"]);
    expect(tabIds(app)).toEqual([a]);
  });

  it("pins a tab first in the strip, without a Close button, and bulk closes leave it", async () => {
    const { app, home } = await setup();
    const [a, b, c] = open(app, home, 3);
    for (const [id, n] of [
      [a, "one"],
      [b, "two"],
      [c, "three"],
    ] as const)
      app.workspace.renameTab(id!, n);
    await show(app);
    await strip().getByRole("button", { name: "More actions for three" }).click();
    await page.getByRole("menuitem", { name: "Pin Tab" }).click();
    await expect.poll(tabNames).toEqual(["three", "one", "two"]);
    expect(app.workspace.getSnapshot().tabs[0]?.pinned).toBe(true);
    await expect.element(strip().getByRole("img", { name: "Pinned" })).toBeVisible();
    expect(wrap(c!)!.querySelector('[aria-label="Close three"]')).toBeNull();
    await strip().getByRole("button", { name: "More actions for one" }).click();
    await expect
      .element(page.getByRole("menuitem", { name: /Close Tabs to the Left/u }))
      .toHaveAttribute("data-reason", "Only pinned tabs to the left");
    await page.getByRole("menuitem", { name: "Close All Tabs" }).click();
    // Running shells ask first; ending them leaves the pinned tab alone.
    await page.getByRole("dialog").getByRole("button", { name: "End process" }).click();
    await expect.poll(() => tabIds(app)).toEqual([c]);
    await strip().getByRole("button", { name: "More actions for three" }).click();
    await page.getByRole("menuitem", { name: "Unpin Tab" }).click();
    expect(app.workspace.getSnapshot().tabs[0]?.pinned).toBeUndefined();
  });

  it("omits move actions on inactive tabs and preserves the sessions in a joined layout", async () => {
    const { app, home } = await setup();
    const [a, b] = open(app, home, 2);
    app.workspace.renameTab(a!, "one");
    app.workspace.renameTab(b!, "two");
    await show(app, WIDE);
    const moved = app.workspace.getSnapshot().tabs[0]!.focused;
    await strip().getByRole("button", { name: "More actions for one" }).click();
    await expect
      .element(page.getByRole("menuitem", { name: /Split and Move/u }))
      .not.toBeInTheDocument();
    await userEvent.keyboard("{Escape}");
    expect(tabIds(app)).toEqual([a, b]);
    expect(app.workspace.mergeTab(a!, b!, "row").ok).toBe(true);
    await expect.poll(() => tabIds(app)).toEqual([b]);
    const root = app.workspace.activeTab!.root;
    expect(root.kind === "split" && root.direction).toBe("row");
    expect(paneIds(root)).toHaveLength(2);
    expect(paneIds(root)[1]).toBe(moved);
    // No session ended.
    expect(app.workspace.terminal(moved)?.getStatus().kind).not.toBe("exited");
  });

  it.each(["untouched", "after undo", "with surrounding spaces"])(
    "keeps following the shell title when Rename Pane is submitted %s (#913)",
    async (edit) => {
      const { app } = await setup();
      const store = fakeWorkspace();
      await app.savedWorkspaces.restoreWorkspace(store);
      const { id } = app.workspace.activeTab!;
      await show(app);
      await running(app, id);
      const terminal = focusedOf(app, id);
      terminal.terminal.write("\u001b]0;vim notes\u0007");
      await expect.poll(tabNames).toEqual(["vim notes"]);
      await strip().getByRole("button", { name: "More actions for vim notes" }).click();
      await page.getByRole("menuitem", { name: "Rename Pane…" }).click();
      const field = page.getByRole("textbox", { name: "Pane name" });
      await expect.element(field).toHaveValue("vim notes");
      if (edit === "after undo") await userEvent.keyboard("{End}x");
      await expect.element(field).toHaveValue(edit === "after undo" ? "vim notesx" : "vim notes");
      if (edit === "after undo") await userEvent.keyboard("{Backspace}");
      if (edit === "with surrounding spaces") await field.fill("  vim notes  ");
      await expect
        .element(field)
        .toHaveValue(edit === "with surrounding spaces" ? "  vim notes  " : "vim notes");
      terminal.terminal.write("\u001b]0;less log\u0007");
      await expect.poll(() => terminal.title).toBe("less log");
      await userEvent.keyboard("{Enter}");
      await expect.element(field).not.toBeInTheDocument();
      expect(app.workspace.paneName(app.workspace.activeTab!.focused)).toBeUndefined();
      await expect.element(page.getByRole("region", { name: "less log" })).toBeVisible();
      await app.savedWorkspaces.saveNamedWorkspace("Notes");
      await store.close();
      const [named] = await store.listNamed();
      expect(store.saved!.tabs[0]!.tree).not.toHaveProperty("name");
      expect((await store.loadNamed(named!.id)).workspace.tabs[0]!.tree).not.toHaveProperty("name");
    },
  );

  it("renames a pane from Rename Pane…", async () => {
    const { app, home } = await setup();
    open(app, home, 1);
    await show(app);
    await strip().getByRole("button", { name: "More actions for Terminal" }).click();
    await page.getByRole("menuitem", { name: "Rename Pane…" }).click();
    const dialog = page.getByRole("dialog", { name: "Rename pane" });
    await dialog.getByRole("textbox", { name: "Pane name" }).fill("build");
    await userEvent.keyboard("{Enter}");
    await expect.element(dialog).not.toBeInTheDocument();
    const pane = app.workspace.activeTab!.focused;
    expect(app.workspace.paneName(pane)).toBe("build");
    await expect.element(page.getByRole("region", { name: "build" })).toBeInTheDocument();
    await strip().getByRole("button", { name: "More actions for Terminal" }).click();
    await page.getByRole("menuitem", { name: "Rename Pane…" }).click();
    await dialog.getByRole("textbox", { name: "Pane name" }).fill("   ");
    await dialog.getByRole("button", { name: "Rename", exact: true }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(app.workspace.paneName(pane)).toBeUndefined();
  });

  it("previews session sharing without publishing links, sending invitations or reporting viewers", async () => {
    const { app, home } = await setup();
    const [a] = open(app, home, 1);
    await show(app);
    await strip().getByRole("button", { name: "More actions for Terminal" }).click();
    await page.getByRole("menuitem", { name: "Session", exact: true }).click();
    await page.getByRole("menuitem", { name: /Share Session/u }).click();
    const dialog = page.getByRole("dialog", { name: "Session sharing preview" });
    await expect.element(dialog.getByRole("radio", { name: /From now on/u })).toBeChecked();
    await dialog.getByRole("radio", { name: /From the start of the session/u }).click();
    await expect.element(dialog.getByText(/Earlier output can contain secrets/u)).toBeVisible();
    const terminal = focusedOf(app, a!);
    const screen = () => {
      const buffer = terminal.terminal.buffer.active;
      return Array.from({ length: buffer.length }, (_, i) =>
        buffer.getLine(i)?.translateToString(true),
      ).join("\n");
    };
    await expect
      .element(
        dialog.getByText(/Live viewing, share links and invitations require a connected relay/u),
      )
      .toBeVisible();
    await dialog.getByRole("button", { name: "Start preview" }).click();
    await expect
      .element(dialog.getByTestId("share-scope"))
      .toHaveTextContent("Output scope: Whole session");

    // Invite: accents ignored, chips, and an email outside the team is refused.
    const invite = dialog.getByRole("combobox", { name: "Example contacts" });
    await invite.fill("thao");
    await expect.element(dialog.getByRole("option", { name: /Thảo/u })).toBeVisible();
    await userEvent.keyboard("{Enter}");
    await expect.element(dialog.getByRole("button", { name: "Remove Thảo" })).toBeVisible();
    await invite.fill("someone@else.org");
    await userEvent.keyboard(",");
    await expect
      .element(dialog.getByRole("alert"))
      .toHaveTextContent("Choose an example team member for this preview.");
    await invite.fill("");
    await dialog.getByRole("button", { name: "Add to preview", exact: true }).click();
    await expect.element(dialog.getByText("Added Thảo to the preview.")).toBeVisible();
    expect(dialog.getByRole("button", { name: "Copy link" }).query()).toBeNull();
    expect(dialog.element().textContent).not.toMatch(/https:\/\/|is viewing|joined as/u);
    await expect.element(dialog.getByText("Example contact", { exact: true })).toBeVisible();
    await dialog.getByRole("button", { name: "Done" }).click();

    // The pane, tab and status bar all identify the local preview.
    const bar = page.getByRole("region", { name: "Session sharing preview" });
    await expect.element(bar).toBeVisible();
    await expect.element(bar.getByText("Sharing preview", { exact: true })).toBeVisible();
    expect(document.querySelector('[data-pane-id][data-share-preview="true"]')).not.toBeNull();
    await expect
      .element(strip().getByTestId("share-mark"))
      .toHaveAccessibleName("Local sharing preview");
    await expect.element(page.getByRole("button", { name: "1 sharing preview" })).toBeVisible();
    // Nothing was written into the terminal.
    expect(screen()).not.toMatch(/shar/iu);

    await bar.getByRole("button", { name: "End preview" }).click();
    await expect.element(bar).not.toBeInTheDocument();
    expect(page.getByRole("button", { name: "1 sharing preview" }).query()).toBeNull();
  });

  it("maximises the focused pane from the menu and restores the panes", async () => {
    const { app, home } = await setup();
    open(app, home, 1);
    await show(app, WIDE);
    app.tabs.splitPane("row");
    await expect.poll(() => document.querySelectorAll("[data-pane-id]").length).toBe(2);
    await strip().getByRole("button", { name: "More actions for Terminal" }).click();
    await page.getByRole("menuitem", { name: /Maximize Pane/u }).click();
    // The other pane stays mounted, inert and hidden.
    await expect
      .poll(() => document.querySelectorAll("[data-pane-id]:not([inert])").length)
      .toBe(1);
    expect(document.querySelectorAll("[data-pane-id]")).toHaveLength(2);
    expect(document.querySelector('[data-pane-id][data-maximized="true"]')).not.toBeNull();
    expect(app.workspace.getSnapshot().tabs[0]?.root.kind).toBe("split");
    await strip().getByRole("button", { name: "More actions for Terminal" }).click();
    await page.getByRole("menuitem", { name: /Restore Panes/u }).click();
    await expect
      .poll(() => document.querySelectorAll("[data-pane-id]:not([inert])").length)
      .toBe(2);
  });

  it("draws the selected tab as a pill with no outline, and lines it up with the panes", async () => {
    const { app, home } = await setup();
    const [first, second] = open(app, home, 2);
    await show(app, WIDE);
    await expect.poll(tabNames).toHaveLength(2);
    const on = getComputedStyle(wrap(second!)!);
    const off = getComputedStyle(wrap(first!)!);
    expect(on.boxShadow).toBe("none");
    expect(on.borderTopLeftRadius).toBe(on.borderBottomLeftRadius);
    expect(on.backgroundColor).not.toBe(off.backgroundColor);
    // "+" right after the last tab; the strip and the pane card share the left edge.
    const plus = strip().element().parentElement!.querySelector('[aria-label="New tab"]')!;
    expect(plus.getBoundingClientRect().left).toBeGreaterThanOrEqual(
      wrap(second!)!.getBoundingClientRect().right,
    );
    expect(
      plus.getBoundingClientRect().left - wrap(second!)!.getBoundingClientRect().right,
    ).toBeLessThan(8);
    const pane = document.querySelector<HTMLElement>("[data-pane-id]")!;
    await vi.waitFor(() =>
      expect(Math.round(pane.getBoundingClientRect().left)).toBe(
        Math.round(wrap(first!)!.getBoundingClientRect().left),
      ),
    );
    expect(getComputedStyle(pane).borderTopLeftRadius).toBe("10px");
  });

  it("lays the panes out from the Pane layout menu, dims what does not fit and equalizes", async () => {
    const { app, home } = await setup();
    open(app, home, 1);
    await show(app, WIDE);
    const button = page.getByRole("button", { name: "Pane layout", exact: true });
    await button.click();
    const menu = page.getByRole("menu", { name: "Pane layout" });
    const radios = () =>
      menu
        .getByRole("menuitemradio")
        .elements()
        .map((el) => [el.textContent, el.getAttribute("aria-checked"), el.dataset["reason"] ?? ""]);
    expect(radios()).toEqual([
      ["Single", "true", ""],
      ["Side by SideNeeds 2 or more panes", "false", "Needs 2 or more panes"],
      ["StackedNeeds 2 or more panes", "false", "Needs 2 or more panes"],
      ["GridNeeds 3 or more panes", "false", "Needs 3 or more panes"],
      ["Main and SideNeeds 3 or more panes", "false", "Needs 3 or more panes"],
    ]);
    await expect
      .element(menu.getByRole("menuitem", { name: "Equalize Sizes" }))
      .toHaveAttribute("data-reason", "Only one pane in this tab");
    await menu.getByRole("menuitem", { name: "Split Right" }).click();
    await expect.poll(() => document.querySelectorAll("[data-pane-id]").length).toBe(2);
    app.tabs.splitPane("column");
    await expect.poll(() => document.querySelectorAll("[data-pane-id]").length).toBe(3);
    await button.click();
    await menu.getByRole("menuitemradio", { name: "Main and Side" }).click();
    const root = app.workspace.activeTab!.root;
    expect(root.kind === "split" && root.direction).toBe("row");
    expect(root.kind === "split" && root.sizes).toEqual([60, 40]);
    await button.click();
    await expect
      .element(menu.getByRole("menuitemradio", { name: "Main and Side" }))
      .toHaveAttribute("aria-checked", "true");
    await menu.getByRole("menuitemradio", { name: "Single" }).click();
    expect(app.getState().maximized).toBe(app.workspace.activeTab!.id);
    await button.click();
    await menu.getByRole("menuitemradio", { name: "Grid" }).click();
    expect(app.getState().maximized).toBeUndefined();
    expect(paneIds(app.workspace.activeTab!.root)).toHaveLength(3);
  });

  it.each([
    { action: "Split Right", picked: false },
    { action: "Split Down", picked: true },
  ])(
    "retries $action in the failed local pane with its shell and project",
    async ({ action, picked }) => {
      const { app, projectsClient } = await setup();
      const project = (await projectsClient.add({ path: "/home/me/notes" })).added;
      await app.projects.load();
      const cmd = String.raw`C:\Windows\System32\cmd.exe`;
      const backend = fakeSessionsOver(projectsClient);
      const launch = vi
        .spyOn(app.tabs.sessionClient, "open")
        .mockImplementation((spec, size, events) =>
          backend.open(
            spec.kind === "local" ? { ...spec, shell: spec.shell ?? cmd } : spec,
            size,
            events,
          ),
        );
      expect(app.tabs.newTerminalIn(project, picked ? cmd : undefined).ok).toBe(true);
      await show(app, WIDE);
      const tab = app.workspace.activeTab!;
      await running(app, tab.id);
      const original = app.workspace.terminal(tab.focused)!;
      const originalSession = original.sessionId;

      launch.mockRejectedValueOnce(
        new SessionCommandError({
          code: "unavailable",
          message: "The local shell preference could not be read. Try again.",
        }),
      );
      await page.getByRole("button", { name: "Pane layout", exact: true }).click();
      await page.getByRole("menuitem", { name: action }).click();
      const siblingId = app.workspace.activeTab!.focused;
      const sibling = app.workspace.terminal(siblingId)!;
      await expect.poll(() => sibling.status.kind).toBe("failed");
      expect(sibling.sessionId).toBeUndefined();
      const pane = page.elementLocator(
        document.querySelector<HTMLElement>(`[data-pane-id="${siblingId}"]`)!,
      );
      await pane.getByRole("button", { name: "Retry" }).click();

      await expect.poll(() => sibling.status.kind).toBe("running");
      expect(app.workspace.activeTab!.focused).toBe(siblingId);
      expect(paneIds(app.workspace.activeTab!.root)).toEqual([tab.focused, siblingId]);
      expect(app.workspace.terminal(tab.focused)?.sessionId).toBe(originalSession);
      expect(original.status.kind).toBe("running");
      expect(sibling.sessionId).not.toBe(originalSession);
      expect(launch.mock.calls.map(([spec]) => spec)).toEqual(Array(3).fill(original.spec));
      expect(sibling.spec).toMatchObject({ kind: "local", project: project.id });
      await expect
        .poll(() => {
          const screen = sibling.terminal.buffer.active;
          return Array.from({ length: screen.length }, (_, index) =>
            screen.getLine(index)?.translateToString(true),
          ).join("\n");
        })
        .toContain(`Started ${cmd}`);
    },
  );

  it("splits a single pane with Ctrl+Shift+\\, then steps through the layouts", async () => {
    const { app, home } = await setup();
    open(app, home, 1);
    await show(app, WIDE);
    app.commands.run("pane.nextLayout");
    await expect.poll(() => document.querySelectorAll("[data-pane-id]").length).toBe(2);
    let root = app.workspace.activeTab!.root;
    expect(root.kind === "split" && root.direction).toBe("row");
    app.commands.run("pane.nextLayout");
    root = app.workspace.activeTab!.root;
    expect(root.kind === "split" && root.direction).toBe("column");
    expect(app.keymap.chords("pane.nextLayout")).toEqual([
      app.platform === "mac" ? "meta+backslash" : "ctrl+shift+backslash",
    ]);
  });

  it("shows Maximize and Close in a pane's corner on hover, only with two or more panes", async () => {
    const { app, home } = await setup();
    open(app, home, 1);
    await show(app, WIDE);
    await expect.poll(() => document.querySelectorAll("[data-pane-id]").length).toBe(1);
    expect(document.querySelector("[data-pane-controls]")).toBeNull();
    app.tabs.splitPane("row");
    await expect.poll(() => document.querySelectorAll("[data-pane-controls]").length).toBe(2);
    const [left] = paneIds(app.workspace.activeTab!.root);
    const leftPane = page.elementLocator(document.querySelector(`[data-pane-id="${left!}"]`)!);
    const controls = leftPane.element().querySelector<HTMLElement>("[data-pane-controls]")!;
    expect(getComputedStyle(controls).opacity).toBe("0");
    await leftPane.hover();
    await vi.waitFor(() => expect(getComputedStyle(controls).opacity).toBe("1"));
    await leftPane.getByRole("button", { name: "Maximize pane" }).click();
    expect(app.getState().maximized).toBe(app.workspace.activeTab!.id);
    expect(app.workspace.activeTab!.focused).toBe(left);
    await leftPane.getByRole("button", { name: "Restore panes" }).click();
    expect(app.getState().maximized).toBeUndefined();
    await leftPane.hover();
    await leftPane.getByRole("button", { name: "Close pane" }).click();
    // A shell that is still running asks first, about the pane whose button it was.
    await page.getByRole("dialog").getByRole("button", { name: "End process" }).click();
    await expect.poll(() => paneIds(app.workspace.activeTab!.root)).toHaveLength(1);
    expect(paneIds(app.workspace.activeTab!.root)).not.toContain(left);
  });

  it("lists a project's open files for the Files tree, the preview last, the same list until they change", async () => {
    const { app, home } = await setup();
    expect(app.tabs.openFiles(home.id)).toEqual([]);
    app.tabs.fileTab(home.id, "src/a.ts", "keep");
    app.tabs.fileTab(home.id, "src/b.ts", "preview");
    const first = app.tabs.openFiles(home.id);
    expect(first).toEqual(["src/a.ts", "src/b.ts"]);
    expect(app.tabs.openFiles(home.id)).toBe(first);
    app.tabs.fileTab(home.id, "src/a.ts", "drop");
    expect(app.tabs.openFiles(home.id)).toEqual(["src/b.ts"]);
  });

  it("shows Session info from the menu", async () => {
    const { app, home } = await setup();
    const [a] = open(app, home, 1);
    await show(app);
    await running(app, a!);
    await strip().getByRole("button", { name: "More actions for Terminal" }).click();
    await page.getByRole("menuitem", { name: "Session", exact: true }).click();
    await page.getByRole("menuitem", { name: /Session Info/u }).click();
    const dialog = page.getByRole("dialog", { name: "Terminal", exact: true });
    await expect.element(dialog.getByText("This computer", { exact: true })).toBeVisible();
    await expect.element(dialog.getByText("Home (/home/me)")).toBeVisible();
    await expect.element(dialog.getByText("Added manually")).toBeVisible();
    await expect.element(dialog.getByText("Plain local terminal", { exact: true })).toBeVisible();
    await expect.element(dialog.getByText("Ends with its process")).toBeVisible();
    await expect.element(dialog.getByText(/: Running$/u)).toBeVisible();
    await expect.element(dialog.getByText("Working directory: Not reported")).toBeVisible();
    await expect.element(dialog.getByText("Unaffected")).toBeVisible();
    const close = dialog.getByRole("button", { name: "Close", exact: true }).last();
    await close.click();
    await expect.element(dialog).not.toBeInTheDocument();

    // Reachable and closable by keyboard from the tab menu, returning focus to the active pane.
    tabEl(a!)!.focus();
    await userEvent.keyboard("{Shift>}{F10}{/Shift}");
    const menu = page.getByRole("menu", { name: "Actions for Terminal" });
    await expect.element(menu).toBeVisible();
    await userEvent.keyboard("{End}{ArrowRight}");
    const level = page.getByRole("menu", { name: "Session", exact: true });
    const infoItem = level.getByRole("menuitem", { name: /Session Info/u });
    // The first item that can run takes focus; Session Info is the one after it.
    await expect
      .element(level.getByRole("menuitem", { name: "Share Session Preview…" }))
      .toHaveFocus();
    await userEvent.keyboard("{ArrowDown}");
    await expect.element(infoItem).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await expect.element(dialog).toBeVisible();
    await expect.element(close).toHaveFocus();
    await userEvent.keyboard("{Escape}");
    await expect.element(dialog).not.toBeInTheDocument();
    await expect
      .poll(() => document.activeElement?.closest("[data-pane-id]")?.getAttribute("data-pane-id"))
      .toBe(app.workspace.activeTab?.focused);

    // Attached tmux tab shows runtime version, session/window ids, attach state, and pane cwd.
    const jobsHost = app.hosts.getSnapshot().view.hosts.find((h) => h.label === "jobs")!;
    // Through the store, so Session info sees the runtime version.
    await app.inventory!.scan(jobsHost.id);
    const jobs = attach(app, "jobs", "$0");
    await running(app, jobs);
    await vi.waitFor(() => {
      const tab = app.workspace.getSnapshot().tabs.find((t) => t.id === jobs)!;
      expect(app.runtimeTabs.runtimeInfo(tab.focused)?.attachState).toBe("Attached");
    });
    await strip().getByRole("button", { name: "More actions for jobs" }).click();
    await page.getByRole("menuitem", { name: "Session", exact: true }).click();
    await page.getByRole("menuitem", { name: /Session Info/u }).click();
    const runtimeDialog = page.getByRole("dialog", { name: "build", exact: true });
    await expect.element(runtimeDialog.getByText("tmux", { exact: true })).toBeVisible();
    await expect.element(runtimeDialog.getByText("3.4")).toBeVisible();
    await expect.element(runtimeDialog.getByText("$0")).toBeVisible();
    await expect.element(runtimeDialog.getByText("tmux:4242:1700000000")).toBeVisible();
    await expect.element(runtimeDialog.getByText("Attached")).toBeVisible();
    await expect.element(runtimeDialog.getByText("editor (active)")).toBeVisible();
    await expect
      .element(runtimeDialog.getByText("Working directory: /srv/demo/src").first())
      .toBeVisible();
    await runtimeDialog.getByRole("button", { name: "Close", exact: true }).last().click();
    await expect.element(runtimeDialog).not.toBeInTheDocument();
  });

  it("renames by double click and by F2, and Escape keeps the name", async () => {
    const { app, home } = await setup();
    const [a] = open(app, home, 1);
    await show(app);
    await userEvent.dblClick(tabEl(a!)!);
    const field = page.getByRole("textbox", { name: "Tab name" });
    await expect.element(field).toHaveFocus();
    await userEvent.keyboard("build{Enter}");
    await expect.poll(tabNames).toEqual(["build"]);
    await expect.poll(() => document.activeElement).toBe(tabEl(a!));

    await userEvent.keyboard("{F2}");
    await expect.element(field).toHaveFocus();
    await userEvent.keyboard("other{Escape}");
    await expect.poll(tabNames).toEqual(["build"]);
    expect(app.workspace.getSnapshot().tabs[0]?.name).toBe("build");
  });

  it("reorders by drag and drop within the strip", async () => {
    const { app, home } = await setup();
    const [a, b, c] = open(app, home, 3);
    for (const [id, name] of [
      [a, "one"],
      [b, "two"],
      [c, "three"],
    ] as const) {
      app.workspace.renameTab(id!, name);
    }
    await show(app);
    const data = new DataTransfer();
    wrap(c!)!.dispatchEvent(new DragEvent("dragstart", { bubbles: true, dataTransfer: data }));
    await expect.poll(() => wrap(a!)?.getAttribute("draggable")).toBe("true");
    const over = new DragEvent("dragover", { bubbles: true, cancelable: true, dataTransfer: data });
    wrap(a!)!.dispatchEvent(over);
    expect(over.defaultPrevented).toBe(true);
    wrap(a!)!.dispatchEvent(
      new DragEvent("drop", { bubbles: true, cancelable: true, dataTransfer: data }),
    );
    await expect.poll(tabNames).toEqual(["three", "one", "two"]);
  });
  it("asks before discarding a cached SSH screen", async () => {
    const { app } = await setup();
    const vault = sharedFakeVault();
    if (!vault.unlocked()) await vault.create("correct horse");
    const secure = connect(app, "secure");
    await show(app);
    await running(app, secure);
    const terminal = focusedOf(app, secure);
    terminal.type("drop\r");
    await vi.waitFor(() => expect(terminal.getStatus().kind).toBe("cached"));
    await strip().getByRole("button", { name: "Close secure" }).click();
    const dialog = page.getByRole("dialog", { name: "Close secure?" });
    await expect.element(dialog).toBeVisible();
    await expect
      .element(dialog.getByText("Closing this tab discards its cached terminal screen."))
      .toBeVisible();
    await expect
      .element(dialog.getByRole("button", { name: "End process" }))
      .not.toBeInTheDocument();
    await dialog.getByRole("button", { name: "Close tab" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(tabIds(app)).toEqual([]);
  });

  it("asks before discarding a lost Telnet screen", async () => {
    const { app } = await setup();
    const router = connect(app, "router");
    await show(app);
    await running(app, router);
    const terminal = focusedOf(app, router);
    terminal.type("drop\r");
    await vi.waitFor(() => expect(terminal.getStatus().kind).toBe("failed"));
    app.commands.run("tab.close");
    const dialog = page.getByRole("dialog", { name: "Close router?" });
    await expect
      .element(dialog.getByText("Closing this tab discards its cached terminal screen."))
      .toBeVisible();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    expect(tabIds(app)).toEqual([router]);
  });

  it("offers neutral End process and focused primary Detach; Detach keeps tmux in the scan", async () => {
    const { app, inventory } = await setup();
    const jobsHost = app.hosts.getSnapshot().view.hosts.find((h) => h.label === "jobs")!;
    const jobs = attach(app, "jobs");
    await show(app);
    await running(app, jobs);
    expect(focusedOf(app, jobs).spec.kind).toBe("runtime");
    tabEl(jobs)!.dispatchEvent(new MouseEvent("auxclick", { button: 1, bubbles: true }));
    const dialog = page.getByRole("dialog", { name: "Close jobs?" });
    await expect
      .element(
        dialog.getByText(
          "Detach keeps the tmux session running on jobs; you can reattach later. End stops the process.",
        ),
      )
      .toBeVisible();
    const cancel = dialog.getByRole("button", { name: "Cancel" });
    const end = dialog.getByRole("button", { name: "End process" });
    const detach = dialog.getByRole("button", { name: "Detach" });
    await expect.element(cancel).toBeVisible();
    await expect.element(end).toHaveClass(/tm-btn-secondary/u);
    await expect.element(detach).toHaveClass(/tm-btn-primary/u);
    await expect.element(detach).toHaveFocus();
    await detach.click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(tabIds(app)).toEqual([]);
    const scan = await inventory.scan(jobsHost.id);
    expect(scan.sessions.map((s) => s.id)).toContain("$1");
  });

  it("focuses Detach and shows Herdr copy for a live Herdr runtime session", async () => {
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "herdr-box", address: "herdr.test", tags: [] });
    const sessions: SessionClient = {
      async open() {
        return {
          id: 1,
          write: async () => {},
          writeBytes: async () => {},
          resize: async () => {},
          acknowledge: async () => {},
          close: async () => {},
        };
      },
    };
    const app = new Workbench({
      sessions,
      runtime: fakeRuntimeClient,
      hosts,
      vault: fakeVault(),
      userAgent: "test",
      storage: localStorage,
      root: document.documentElement,
      clipboard: undefined,
    });
    shells.push(app);
    await app.hosts.load();
    const host = app.hosts.getSnapshot().view.hosts[0]!;
    app.tabs.attachRuntimeSession(host.id, { instance: "herdr:core-1", runtimeId: "t7" }, 1);
    const tabId = app.workspace.activeTab!.id;
    await show(app);
    await running(app, tabId);
    await strip().getByRole("button", { name: "Close herdr-box" }).click();
    const dialog = page.getByRole("dialog", { name: "Close herdr-box?" });
    await expect
      .element(
        dialog.getByText(
          "Detach keeps the Herdr session running on herdr-box; you can reattach later. End stops the process.",
        ),
      )
      .toBeVisible();
    await expect.element(dialog.getByRole("button", { name: "Detach" })).toHaveFocus();
    await expect
      .element(dialog.getByRole("button", { name: "End process" }))
      .toHaveClass(/tm-btn-secondary/u);
  });

  it("End process ends a multi-pane tmux session once per session key and drops it from the scan", async () => {
    const { app, inventory } = await setup();
    const jobsHost = app.hosts.getSnapshot().view.hosts.find((h) => h.label === "jobs")!;
    const jobs = attach(app, "jobs", "$0");
    await show(app, WIDE);
    await vi.waitFor(() =>
      expect(
        paneIds(app.workspace.getSnapshot().tabs.find((t) => t.id === jobs)!.root),
      ).toHaveLength(2),
    );
    await running(app, jobs);
    await strip().getByRole("button", { name: "Close jobs" }).click();
    const dialog = page.getByRole("dialog", { name: "Close jobs?" });
    await dialog.getByRole("button", { name: "End process" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(tabIds(app)).toEqual([]);
    expect(fakeRuntimeControls.commands().filter((c) => c === "end $0")).toHaveLength(1);
    expect(fakeRuntimeControls.commands().filter((c) => /^detach \d+/u.test(c))).toEqual([]);
    const scan = await inventory.scan(jobsHost.id);
    expect(scan.sessions.map((s) => s.id)).not.toContain("$0");
    expect(scan.sessions.map((s) => s.id)).toEqual(["$1", "$2"]);
  });

  it.each(["verified", "attach failed", "unconfirmed"] as const)(
    "waits for a pending create before ending it (%s)",
    async (outcome) => {
      const { app, home, inventory } = await setup();
      const host = app.hosts.getSnapshot().view.hosts.find((h) => h.label === "jobs")!;
      const split = outcome === "attach failed";
      let reply: (() => void) | undefined;
      fakeRuntimeControls.holdNextCreateReply(
        new Promise<void>((resolve) => {
          reply = resolve;
        }),
      );
      if (outcome === "unconfirmed") fakeRuntimeControls.loseNextCreateReply();
      if (split) fakeRuntimeControls.failNextFirstPaneAttach();
      if (split) open(app, home, 1);
      const opened = split
        ? app.workspace.split("row", {
            kind: "runtime-new",
            hostId: host.id,
            label: host.label,
            name: "pending",
          })
        : app.tabs.newRuntimeSession(host.id, { name: "pending" });
      expect(opened.ok).toBe(true);
      const tabId = app.workspace.activeTab!.id;
      await show(app, WIDE);
      try {
        await expect
          .poll(() => fakeRuntimeControls.sessions(host.id).some((s) => s.id === "$10"))
          .toBe(true);
        app.commands.run(split ? "pane.close" : "tab.close");
        const dialog = page.getByRole("dialog");
        await dialog.getByRole("button", { name: "End process" }).click();
        expect(tabIds(app)).toEqual([tabId]);
        expect(fakeRuntimeControls.commands()).not.toContain("end $10");
        reply?.();

        await expect.element(dialog).not.toBeInTheDocument();
        const scan = await inventory.scan(host.id);
        const unconfirmed = outcome === "unconfirmed";
        expect(tabIds(app)).toEqual(unconfirmed || split ? [tabId] : []);
        const remaining = app.workspace.activeTab;
        expect(remaining && app.workspace.terminal(remaining.focused)?.spec.kind).toBe(
          split ? "local" : unconfirmed ? "runtime-new" : undefined,
        );
        expect(fakeRuntimeControls.commands().filter((c) => c === "end $10")).toHaveLength(
          unconfirmed ? 0 : 1,
        );
        expect(scan.sessions.some((s) => s.id === "$10")).toBe(unconfirmed);
        await expect
          .poll(
            () =>
              page
                .getByRole("status")
                .filter({
                  hasText: "jobs: could not confirm the session ended; the next scan decides",
                })
                .elements().length,
          )
          .toBe(unconfirmed ? 1 : 0);
      } finally {
        reply?.();
      }
    },
  );

  it("reports alreadyGone honestly while closing the tab, and keeps the tab open on failed/unconfirmed", async () => {
    const { app } = await setup();
    const jobs = attach(app, "jobs", "$0");
    await show(app);
    await running(app, jobs);

    fakeRuntimeControls.failNextEnd({ code: "unconfirmed", message: "no answer" });
    await strip().getByRole("button", { name: "Close jobs" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "End process" }).click();
    await expect
      .element(
        page
          .getByRole("status")
          .filter({ hasText: "jobs: could not confirm the session ended; the next scan decides" }),
      )
      .toBeVisible();
    expect(tabIds(app)).toEqual([jobs]);

    fakeRuntimeControls.failNextEnd("alreadyGone");
    await strip().getByRole("button", { name: "Close jobs" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "End process" }).click();
    await expect.element(page.getByRole("dialog")).not.toBeInTheDocument();
    expect(tabIds(app)).toEqual([]);
    await expect
      .element(
        page
          .getByRole("status")
          .filter({ hasText: "jobs: the session had already ended on the host" }),
      )
      .toBeVisible();
  });

  it("routes SSH prompts during End process and keeps the tab open when a prompt is cancelled", async () => {
    const { app, inventory } = await setup();
    await app.hosts.saveHost({ label: "ask", address: "prompt.test", tags: [] });
    const askHost = app.hosts.getSnapshot().view.hosts.find((h) => h.label === "ask")!;
    const tabId = attach(app, "ask", "$0");
    await show(app);
    // Attach prompts first: trust host key and supply password.
    await page.getByRole("button", { name: "Trust once" }).click();
    await page.getByLabelText("Password").fill("secret");
    await page.getByRole("button", { name: "Continue" }).click();
    await running(app, tabId);

    // End process prompts via promptChannel; cancelling the prompt keeps the tab open.
    await strip().getByRole("button", { name: "Close ask" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "End process" }).click();
    await expect
      .element(page.getByRole("heading", { name: /New host: prompt\.test/u }))
      .toBeVisible();
    await page.getByRole("button", { name: "Trust once" }).click();
    const password = page.getByLabelText("Password", { exact: true });
    await expect.element(password).toHaveFocus();
    await page.getByRole("button", { name: "Maximize", exact: true }).click();
    await expect.element(password).toHaveFocus();
    await userEvent.keyboard("draft");
    await expect.element(password).toHaveValue("draft");
    await userEvent.keyboard("{Escape}");
    await expect.element(page.getByRole("dialog")).not.toBeInTheDocument();
    expect(tabIds(app)).toEqual([tabId]);

    // Answering the prompt ends the session and closes the tab.
    await strip().getByRole("button", { name: "Close ask" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "End process" }).click();
    await page.getByRole("button", { name: "Trust once" }).click();
    await page.getByLabelText("Password").fill("secret");
    await page.getByRole("button", { name: "Continue" }).click();
    await expect.element(page.getByRole("dialog")).not.toBeInTheDocument();
    expect(tabIds(app)).toEqual([]);
    const scan = await inventory.scan(askHost.id);
    expect(scan.sessions.map((s) => s.id)).not.toContain("$0");
  });

  it("closes an already detached runtime tab without asking", async () => {
    const { app, inventory } = await setup();
    const jobsHost = app.hosts.getSnapshot().view.hosts.find((h) => h.label === "jobs")!;
    const jobs = attach(app, "jobs", "$0");
    await show(app);
    await running(app, jobs);
    app.commands.run("tmux.detach");
    await vi.waitFor(() => expect(app.tabs.focusedDetached()).toBe(true));
    await strip().getByRole("button", { name: "Close jobs" }).click();
    expect(document.querySelector("[role=dialog]")).toBeNull();
    expect(tabIds(app)).toEqual([]);
    const scan = await inventory.scan(jobsHost.id);
    expect(scan.sessions.map((s) => s.id)).toContain("$0");
  });

  it("handles a mixed runtime + plain tab with Cancel focused, Detach keeping the session and End ending it", async () => {
    const { app, inventory } = await setup();
    const jobsHost = app.hosts.getSnapshot().view.hosts.find((h) => h.label === "jobs")!;
    const first = attach(app, "jobs", "$1");
    await show(app, WIDE);
    await running(app, first);
    app.workspace.split("row", { kind: "local", project: "home" });
    app.workspace.renameTab(first, "mix");
    await vi.waitFor(() =>
      expect(
        paneIds(app.workspace.activeTab!.root).map(
          (id) => app.workspace.terminal(id)?.getStatus().kind,
        ),
      ).toEqual(["running", "running"]),
    );

    await strip().getByRole("button", { name: "Close mix" }).click();
    const dialog = page.getByRole("dialog", { name: "Close mix?" });
    await expect.element(dialog.getByRole("button", { name: "Cancel" })).toHaveFocus();
    await expect
      .element(dialog.getByRole("button", { name: "End process" }))
      .toHaveClass(/tm-btn-secondary/u);
    await expect
      .element(
        dialog.getByText("Detach keeps the tmux session running on jobs; you can reattach later."),
      )
      .toBeVisible();
    await expect
      .element(dialog.getByText("This is a local shell. Closing the tab ends its process."))
      .toBeVisible();
    await expect.element(dialog.getByText("End process ends everything.")).toBeVisible();
    await dialog.getByRole("button", { name: "Detach" }).click();
    expect(tabIds(app)).toEqual([]);
    expect((await inventory.scan(jobsHost.id)).sessions.map((s) => s.id)).toContain("$1");

    const second = attach(app, "jobs", "$1");
    await running(app, second);
    app.workspace.split("row", { kind: "local", project: "home" });
    app.workspace.renameTab(second, "mix2");
    await vi.waitFor(() =>
      expect(
        paneIds(app.workspace.activeTab!.root).map(
          (id) => app.workspace.terminal(id)?.getStatus().kind,
        ),
      ).toEqual(["running", "running"]),
    );
    await strip().getByRole("button", { name: "Close mix2" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "End process" }).click();
    await expect.element(page.getByRole("dialog")).not.toBeInTheDocument();
    expect(tabIds(app)).toEqual([]);
    expect((await inventory.scan(jobsHost.id)).sessions.map((s) => s.id)).not.toContain("$1");
  });

  it("asks before Close pane ends a live local shell, naming the pane", async () => {
    const { app, home } = await setup();
    const [a] = open(app, home, 1);
    await show(app, WIDE);
    app.tabs.splitPane("row");
    await expect.poll(() => document.querySelectorAll("[data-pane-id]").length).toBe(2);
    const tab = () => app.workspace.getSnapshot().tabs[0]!;
    const panes = () => paneIds(tab().root);
    await vi.waitFor(() =>
      expect(panes().map((id) => app.workspace.terminal(id)?.getStatus().kind)).toEqual([
        "running",
        "running",
      ]),
    );
    const focused = tab().focused;

    await strip().getByRole("button", { name: "More actions for Terminal" }).click();
    await page.getByRole("menuitem", { name: /Close Pane/u }).click();
    const dialog = page.getByRole("dialog", { name: "Close the Terminal pane?" });
    await expect
      .element(dialog.getByText("This is a local shell. Closing the pane ends its process."))
      .toBeVisible();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(panes()).toHaveLength(2);

    app.commands.run("pane.close");
    await page.getByRole("dialog").getByRole("button", { name: "End process" }).click();
    await expect.poll(panes).toHaveLength(1);
    expect(panes()).not.toContain(focused);
    expect(tabIds(app)).toEqual([a]);
  });

  it("closes a pane whose shell ended without asking", async () => {
    const { app, home } = await setup();
    open(app, home, 1);
    await show(app, WIDE);
    app.tabs.splitPane("row");
    const tab = () => app.workspace.getSnapshot().tabs[0]!;
    const terminal = app.workspace.terminal(tab().focused)!;
    await vi.waitFor(() => expect(terminal.getStatus().kind).toBe("running"));
    terminal.type("exit 3\r");
    await vi.waitFor(() => expect(terminal.getStatus().kind).toBe("exited"));
    app.commands.run("pane.close");
    await expect.poll(() => paneIds(tab().root)).toHaveLength(1);
    expect(document.querySelector("[role=dialog]")).toBeNull();
  });

  it("drops the close question when the tab's session ends on its own, closing nothing else", async () => {
    const { app, home } = await setup();
    const [a, b] = open(app, home, 2);
    await show(app);
    await running(app, b!);
    await strip().getByRole("button", { name: "Close Terminal (2)" }).click();
    const dialog = page.getByRole("dialog", { name: "Close Terminal (2)?" });
    await expect.element(dialog).toBeVisible();
    // A clean exit closes the tab by itself.
    focusedOf(app, b!).type("exit\r");
    await expect.element(dialog).not.toBeInTheDocument();
    expect(tabIds(app)).toEqual([a]);
    expect(app.getState().closing).toBeUndefined();
  });

  it("marks a tab with a pane on a production host, with a name", async () => {
    const { app, home } = await setup();
    const [plain] = open(app, home, 1);
    const live = connect(app, "live");
    await show(app);
    await expect.element(tabEl(live)!).toHaveAccessibleDescription(PROD_LABEL);
    expect(wrap(live)!.getAttribute("data-prod-host")).toBe("true");
    expect(tabEl(live)!.querySelector("[data-prod]")?.classList.contains("sr-only")).toBe(true);
    expect(tabEl(live)!.querySelector(".tm-pill")).toBeNull();
    // Any pane counts: a local split does not hide it. The tab now shows
    // under this computer, so the saved host gets an origin mark too.
    app.workspace.split("row", { kind: "local", project: "home" });
    await expect.element(tabEl(live)!).toHaveAccessibleDescription(`SSH to live ${PROD_LABEL}`);
    app.workspace.activateTab(plain!);
    await expect.poll(() => wrap(plain!)?.getAttribute("data-prod-host")).toBe("false");
    expect(tabEl(plain!)!.getAttribute("aria-describedby")).toBeNull();
  });

  it("marks where a tab runs when its project does not say it", async () => {
    const { app, home } = await setup();
    const [shell] = open(app, home, 1);
    const jobs = attach(app, "jobs");
    const router = connect(app, "router");
    const web = connect(app, "web");
    await show(app);
    app.workspace.activateTab(jobs);
    await expect.element(page.getByRole("img", { name: "tmux session on jobs" })).toBeVisible();
    expect(origin(jobs)?.getAttribute("data-origin")).toBe("tmux");
    await expect.element(tabEl(jobs)!).toHaveAccessibleDescription("tmux session on jobs");
    app.workspace.activateTab(router);
    await expect.element(page.getByRole("img", { name: "Telnet to router" })).toBeVisible();
    expect(origin(router)?.getAttribute("data-origin")).toBe("remote");
    // A shell of the project's own host has none.
    app.workspace.activateTab(web);
    await expect.poll(() => tabEl(web)).not.toBeNull();
    expect(origin(web)).toBeNull();
    app.workspace.activateTab(shell!);
    await expect.poll(() => tabEl(shell!)).not.toBeNull();
    expect(origin(shell!)).toBeNull();
    // Each kind its own shape.
    app.tabs.openSerial({
      path: "/dev/ttyUSB0",
      baud: 115200,
      dataBits: 8,
      parity: "none",
      stopBits: 1,
      flow: "none",
    });
    expect(app.workspace.activeTab).toMatchObject({ host: null, project: "home" });
    const serial = app.workspace.activeTab!.id;
    await expect.element(page.getByRole("img", { name: "Serial port /dev/ttyUSB0" })).toBeVisible();
    expect(origin(serial)?.getAttribute("data-origin")).toBe("serial");
  });

  it("holds a plain, a tmux and a Herdr tab in one project, each marked by where it runs", async () => {
    const { app, api } = await setup();
    const web = app.hosts.getSnapshot().view.hosts.find((h) => h.label === "web")!;
    const place = { host: web.id, project: api.id, kind: "terminal" } as const;
    const [plain] = open(app, api, 1);
    app.tabs.attachRuntimeSession(
      web.id,
      { instance: fakeRuntimeControls.instance(web.id), runtimeId: "$1" },
      1700000101,
      place,
    );
    const tmux = app.workspace.activeTab!.id;
    fakeRuntimeControls.herdr(web.id, [
      { id: "t1", name: "train", space: "s1", witness: 1_700_000_000_123 },
    ]);
    app.tabs.attachRuntimeSession(
      web.id,
      { instance: "herdr:core", runtimeId: "t1" },
      1_700_000_000_123,
      place,
      { session: "train", space: "s1" },
    );
    const herdr = app.workspace.activeTab!.id;
    await show(app);
    await running(app, herdr);
    // All three are tabs of api, side by side in its strip.
    for (const id of [plain!, tmux, herdr]) {
      const tab = app.workspace.getSnapshot().tabs.find((t) => t.id === id)!;
      expect(app.tabs.tabPlace(tab)).toMatchObject({ host: web.id, project: api.id });
      expect(tabEl(id)).not.toBeNull();
    }
    expect(origin(plain!)).toBeNull();
    expect(origin(tmux)?.getAttribute("data-origin")).toBe("tmux");
    expect(origin(herdr)?.getAttribute("data-origin")).toBe("herdr");
    await expect
      .element(page.getByRole("img", { name: "Herdr session train in space s1 on web" }))
      .toBeVisible();
    app.workspace.activateTab(tmux);
    await running(app, tmux);
    await expect.element(page.getByRole("img", { name: "tmux session on web" })).toBeVisible();
  });

  it("names a restored Herdr tab's session and space as soon as its Rescan attaches", async () => {
    const { app, api } = await setup();
    const web = app.hosts.getSnapshot().view.hosts.find((h) => h.label === "web")!;
    fakeRuntimeControls.herdr(web.id, [
      { id: "t1", name: "train", space: "s1", witness: 1_700_000_000_123 },
    ]);
    // Restored, it knows only its key, and waits for the person.
    app.workspace.newTab(
      { host: web.id, project: api.id, kind: "terminal" },
      {
        kind: "runtime",
        hostId: web.id,
        label: web.label,
        key: { instance: "herdr:core", runtimeId: "t1" },
        witness: 1_700_000_000_123,
        waiting: true,
      },
    );
    const herdr = app.workspace.activeTab!.id;
    // A name the person gave: the mark describes the tab, not its title.
    app.workspace.renameTab(herdr, "build");
    await show(app);
    const terminal = focusedOf(app, herdr);
    await vi.waitFor(() => expect(terminal.getStatus()).toMatchObject({ waiting: true }));
    await expect
      .element(page.getByRole("img", { name: "Herdr session t1, space not known, on web" }))
      .toBeVisible();
    // The Rescan alone, with no other change the strip would draw.
    terminal.rescanHerdr();
    await running(app, herdr);
    await expect
      .element(page.getByRole("img", { name: "Herdr session train in space s1 on web" }))
      .toBeVisible();
    expect(origin(herdr)?.getAttribute("data-origin")).toBe("herdr");
  });

  it("marks a tab that spans two saved SSH hosts, which its place does not name", async () => {
    const { app } = await setup();
    const hostSpec = (label: string): SessionSpec => {
      const host = app.hosts.getSnapshot().view.hosts.find((h) => h.label === label);
      if (!host?.target) throw new Error(`no host ${label}`);
      return { kind: "host", hostId: host.id, label: host.label, target: host.target };
    };
    // As a snippet run on two hosts opens them: one tab, shown under Home.
    app.workspace.newTab(HOME_TERMINAL, hostSpec("web"));
    app.workspace.split("row", hostSpec("secure"));
    const both = app.workspace.activeTab!.id;
    await show(app);
    expect(app.tabs.tabPlace(app.workspace.activeTab!).host).toBeNull();
    await expect.element(page.getByRole("img", { name: "SSH to web" })).toBeVisible();
    expect(origin(both)?.getAttribute("data-origin")).toBe("remote");
    await expect.element(tabEl(both)!).toHaveAccessibleDescription("SSH to web");
  });

  it("asks before closing a serial port with Close port as the answer", async () => {
    const { app } = await setup();
    app.tabs.openSerial({
      path: "/dev/ttyUSB0",
      baud: 115200,
      dataBits: 8,
      parity: "none",
      stopBits: 1,
      flow: "none",
    });
    const port = app.workspace.activeTab!.id;
    await show(app);
    await running(app, port);
    tabEl(port)!.dispatchEvent(new MouseEvent("auxclick", { button: 1, bubbles: true }));
    const dialog = page.getByRole("dialog");
    await expect
      .element(dialog.getByText("This is a serial port. Closing the tab closes the port."))
      .toBeVisible();
    await expect
      .element(dialog.getByRole("button", { name: "End process" }))
      .not.toBeInTheDocument();
    const close = dialog.getByRole("button", { name: "Close port" });
    await expect.element(close).toHaveClass(/tm-btn-danger/u);
    await close.click();
    expect(tabIds(app)).not.toContain(port);
  });

  it("keeps a name read from the pane unfrozen when the title changes while renaming", async () => {
    const { app, home } = await setup();
    const [a] = open(app, home, 1);
    await show(app);
    await running(app, a!);
    focusedOf(app, a!).terminal.write("\u001b]0;vim notes\u0007");
    await expect.poll(tabNames).toEqual(["vim notes"]);
    tabEl(a!)!.focus();
    await userEvent.keyboard("{F2}");
    const field = page.getByRole("textbox", { name: "Tab name" });
    await expect.element(field).toHaveFocus();
    // The program renames itself while the field is open.
    focusedOf(app, a!).terminal.write("\u001b]0;less log\u0007");
    await expect.poll(() => focusedOf(app, a!).title).toBe("less log");
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => tabEl(a!)).not.toBeNull();
    expect(app.workspace.getSnapshot().tabs[0]?.name).toBeUndefined();
    await expect.poll(tabNames).toEqual(["less log"]);
  });

  it("keeps a name read from the pane unfrozen when rename ends unchanged", async () => {
    const { app, home } = await setup();
    const [a] = open(app, home, 1);
    await show(app);
    tabEl(a!)!.focus();
    await userEvent.keyboard("{F2}");
    await expect.element(page.getByRole("textbox", { name: "Tab name" })).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => tabEl(a!)).not.toBeNull();
    expect(app.workspace.getSnapshot().tabs[0]?.name).toBeUndefined();
    // A program's title still names it.
    focusedOf(app, a!).terminal.write("\u001b]0;vim notes\u0007");
    await expect.poll(tabNames).toEqual(["vim notes"]);
  });

  it("clears the name when the field is emptied", async () => {
    const { app, home } = await setup();
    const [a] = open(app, home, 1);
    app.workspace.renameTab(a!, "build");
    await show(app);
    await expect.poll(tabNames).toEqual(["build"]);
    tabEl(a!)!.focus();
    await userEvent.keyboard("{F2}");
    await expect.element(page.getByRole("textbox", { name: "Tab name" })).toHaveFocus();
    await userEvent.keyboard("{Backspace}{Enter}");
    await expect.poll(tabNames).toEqual(["Terminal"]);
    expect(app.workspace.getSnapshot().tabs[0]?.name).toBeUndefined();
  });

  it("leaves a host picked when its last tab with no project closes, and New tab connects to it", async () => {
    const { app, home } = await setup();
    open(app, home, 1);
    const web = connect(app, "web");
    expect(app.tabs.tabPlace(app.workspace.activeTab!)).toMatchObject({
      host: expect.any(String),
      project: null,
    });
    await show(app);
    app.workspace.closeTab(web);
    expect(app.workspace.activeTab).toBeUndefined();
    expect(app.getState().pickedHost).toMatchObject({ label: "web" });
    await expect.poll(tabNames).toEqual([]);
    await expect.element(page.getByText("No open tabs on web")).toBeVisible();
    expect(page.getByText("No open terminals.").query()).toBeNull();

    await page.getByRole("button", { name: "New tab" }).click();
    await page.getByRole("menuitem", { name: "Login shell", exact: true }).click();
    await expect.poll(() => app.workspace.activeTab?.id).toBeDefined();
    const again = app.workspace.activeTab!;
    expect(focusedOf(app, again.id).spec).toMatchObject({ kind: "host", label: "web" });
    expect(app.getState().pickedHost).toBeUndefined();

    app.workspace.closeTab(again.id);
    await page.getByRole("button", { name: "Open terminal" }).click();
    expect(focusedOf(app, app.workspace.activeTab!.id).spec).toMatchObject({ kind: "host" });
  });
});

// The strip's button carries the label; the empty project view has its own
// "New tab" button with that text, so match the label only.
const newTabButton = () => page.getByLabelText("New tab", { exact: true });
const launcher = () => document.querySelector<HTMLElement>('[role="menu"]');
/** A launcher row's name: its label, without the reason or hint beside it. */
const rowName = (row: Element | null) =>
  row && document.getElementById(row.getAttribute("aria-labelledby") ?? "")?.textContent;
const launcherRows = () => Array.from(launcher()?.querySelectorAll('[role="menuitem"]') ?? []);
const focusedRow = () => rowName(document.activeElement);
/** What a screen reader reads after a row's name. */
const rowDescription = (row: Element) =>
  (row.getAttribute("aria-describedby") ?? "")
    .split(" ")
    .map((id) => document.getElementById(id)?.textContent)
    .join(" ");
const launcherRow = (name: string) => launcherRows().find((r) => rowName(r) === name);
async function openLauncher() {
  await newTabButton().click();
  await expect.poll(launcher).not.toBeNull();
  return launcher()!;
}

describe("New tab launcher", () => {
  it("reopens on the folder saved by another window and refuses its removed project", async () => {
    const { app, projectsClient } = await setup();
    const { added: notes } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    const otherWindow = new ProjectsStore(projectsClient);
    await otherWindow.load();
    open(app, notes, 1);
    await show(app);
    const list = vi.spyOn(projectsClient, "list");
    await openLauncher();
    expect(list).toHaveBeenCalledWith({ refresh: true });
    await otherWindow.setPath(notes.id, "/home/me/moved");
    expect(app.projects.getSnapshot().projects.find((p) => p.id === notes.id)?.path).toBe(
      notes.path,
    );
    await userEvent.keyboard("{Escape}");
    await openLauncher();
    const action = page.getByRole("menuitem", { name: "Create task worktree…" });
    await action.click();
    const dialog = page.getByRole("dialog", { name: "Task worktrees for Notes" });
    await dialog.getByRole("textbox", { name: "Task name" }).fill("other-window");
    await expect
      .element(dialog.getByText("/home/me/moved-task-other-window", { exact: true }))
      .toBeVisible();
    await dialog.getByRole("button", { name: "Create worktree" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(await otherWindow.taskWorktrees(notes.id)).toEqual([
      expect.objectContaining({
        branch: "task/other-window",
        path: "/home/me/moved-task-other-window",
      }),
    ]);
    await otherWindow.remove(notes.id);
    await openLauncher();
    await expect.element(action).toHaveAttribute("aria-disabled", "true");
    await expect
      .poll(() => rowDescription(action.element()))
      .toBe("The project folder changed or was removed. Reopen New tab.");
    expect(app.projects.getSnapshot().projects.some((p) => p.id === notes.id)).toBe(false);
    action.element().focus();
    await userEvent.keyboard("{Enter}");
    expect(launcher()).not.toBeNull();
    await expect.element(dialog).not.toBeInTheDocument();
  });

  it("keeps creation disabled during a failed refresh and retries on the next open", async () => {
    const { app, projectsClient } = await setup();
    const { added: notes } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    open(app, notes, 1);
    await show(app);
    let failRead!: (error: Error) => void;
    const read = new Promise<ProjectView[]>((_resolve, reject) => {
      failRead = reject;
    });
    vi.spyOn(projectsClient, "list").mockImplementationOnce(() => read);
    await openLauncher();
    const action = page.getByRole("menuitem", { name: "Create task worktree…" });
    await expect.element(action).toHaveAttribute("aria-disabled", "true");
    expect(rowDescription(action.element())).toBe("Checking the saved project folder…");
    failRead(new Error("Could not read saved projects"));
    await expect
      .poll(() => rowDescription(action.element()))
      .toBe("Could not verify the saved folder. Reopen New tab to retry.");
    action.element().focus();
    await userEvent.keyboard("{Enter}");
    expect(launcher()).not.toBeNull();
    expect(app.projects.getSnapshot().projects.some((project) => project.id === notes.id)).toBe(
      true,
    );
    await userEvent.keyboard("{Escape}");
    await openLauncher();
    await action.click();
    await expect
      .element(page.getByRole("dialog", { name: "Task worktrees for Notes" }))
      .toBeVisible();
  });

  it("ignores the previous launcher's reply after New tab reopens for another project", async () => {
    const { app, projectsClient } = await setup();
    const { added: notes } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    const { added: archive } = await app.projects.add({
      path: "/home/me/archive",
      name: "Archive",
    });
    const [archiveTab] = open(app, archive, 1);
    open(app, notes, 1);
    await show(app);
    let finishRead!: (rows: ProjectView[]) => void;
    const oldRows = await projectsClient.list();
    const delayed = new Promise<ProjectView[]>((resolve) => {
      finishRead = resolve;
    });
    vi.spyOn(projectsClient, "list").mockImplementationOnce(() => delayed);
    await openLauncher();
    const action = page.getByRole("menuitem", { name: "Create task worktree…" });
    await expect.element(action).toHaveAttribute("aria-disabled", "true");
    await userEvent.keyboard("{Escape}");
    app.tabs.showTab(archiveTab!);
    await openLauncher();
    await expect.element(action).not.toHaveAttribute("aria-disabled", "true");
    finishRead(oldRows);
    await delayed;
    await action.click();
    await expect
      .element(page.getByRole("dialog", { name: "Task worktrees for Archive" }))
      .toBeVisible();
  });

  it("shows the new worktree in its phone project card after its last tab closes", async () => {
    await page.viewport(390, 720);
    try {
      const { app } = await setup();
      const { added: notes } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
      const [tab] = open(app, notes, 1);
      await show(app);
      await page.getByRole("button", { name: "New tab", exact: true }).click();
      await page.getByRole("button", { name: "Create task worktree…" }).click();
      const dialog = page.getByRole("dialog", { name: "Task worktrees for Notes" });
      await dialog.getByRole("textbox", { name: "Task name" }).fill("phone");
      await dialog.getByRole("button", { name: "Create worktree" }).click();
      await expect.element(dialog).not.toBeInTheDocument();
      expect(app.workspace.getSnapshot().tabs.map(({ id }) => id)).toEqual([tab]);
      app.workspace.closeTab(tab!);
      expect(
        app.workspace
          .getSnapshot()
          .tabs.filter((entry) => app.tabs.tabPlace(entry).project === notes.id),
      ).toHaveLength(0);
      await page.getByRole("button", { name: "Hosts", exact: true }).click();
      const local = page.getByRole("region", { name: "This computer", exact: true });
      const row = local.getByRole("button", { name: "task/phone", exact: true });
      await expect.element(row).toBeVisible();
      await local.getByRole("button", { name: "Hide tabs and worktrees in Notes" }).click();
      await expect.element(row).not.toBeInTheDocument();
      await local.getByRole("button", { name: "Show tabs and worktrees in Notes" }).click();
      await row.click();
      await expect
        .element(
          page.getByRole("dialog", { name: "task/phone" }).getByText("/home/me/notes-task-phone"),
        )
        .toBeVisible();
    } finally {
      await page.viewport(1200, 760);
    }
  });

  it("creates the task under the local project named by New tab", async () => {
    const { app } = await setup();
    const { added: notes } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    const { added: archive } = await app.projects.add({
      path: "/home/me/archive",
      name: "Archive",
    });
    const [archiveTab] = open(app, archive, 1);
    open(app, notes, 1);
    await show(app);
    await openLauncher();
    // The current tab changes, but the open menu still names Notes.
    app.tabs.showTab(archiveTab!);
    await page.getByRole("menuitem", { name: "Create task worktree…" }).click();
    const dialog = page.getByRole("dialog", { name: "Task worktrees for Notes" });
    await dialog.getByRole("textbox", { name: "Task name" }).fill("from-new-tab");
    await dialog.getByRole("button", { name: "Create worktree" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    await expect
      .element(page.getByRole("treeitem", { name: "task/from-new-tab", exact: true }))
      .toBeVisible();
    expect(await app.projects.taskWorktrees(notes.id)).toEqual([
      expect.objectContaining({
        branch: "task/from-new-tab",
        path: "/home/me/notes-task-from-new-tab",
      }),
    ]);
    expect(await app.projects.taskWorktrees(archive.id)).toEqual([]);
    expect(app.workspace.getSnapshot().tabs).toHaveLength(2);
  });

  it("refuses a retargeted project until New tab is opened for its current folder", async () => {
    const { app } = await setup();
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    open(app, added, 1);
    await show(app);
    await openLauncher();
    const action = page.getByRole("menuitem", { name: "Create task worktree…" });
    await app.projects.setPath(added.id, "/home/me/moved");
    await expect.element(action).toHaveAttribute("aria-disabled", "true");
    expect(rowDescription(action.element())).toBe(
      "The project folder changed or was removed. Reopen New tab.",
    );
    expect(await app.projects.taskWorktrees(added.id)).toEqual([]);
    await userEvent.keyboard("{Escape}");
    await openLauncher();
    await action.click();
    const dialog = page.getByRole("dialog", { name: "Task worktrees for Notes" });
    await dialog.getByRole("textbox", { name: "Task name" }).fill("fresh");
    await expect
      .element(dialog.getByText("/home/me/moved-task-fresh", { exact: true }))
      .toBeVisible();
    await dialog.getByRole("button", { name: "Create worktree" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(await app.projects.taskWorktrees(added.id)).toEqual([
      expect.objectContaining({ branch: "task/fresh", path: "/home/me/moved-task-fresh" }),
    ]);
  });

  it("opens the selected saved host project from New tab", async () => {
    const { app, api } = await setup();
    open(app, api, 1);
    await show(app);
    await openLauncher();
    const action = page.getByRole("menuitem", { name: /Create task worktree/ });
    await action.click();
    expect(app.getState().launcherWorktree).toEqual(api);
    expect(await app.projects.taskWorktrees(api.id)).toEqual([]);
  });

  it("returns focus on Escape and a noninteractive outside press", async () => {
    const { app, api } = await setup();
    open(app, api, 1);
    await show(app);
    await render(
      <div style={{ position: "fixed", bottom: 0, left: 0, zIndex: 50 }}>Outside surface</div>,
    );
    const menu = await openLauncher();
    // The opening animation moves and scales the box: measure where it lands.
    await Promise.all(menu.getAnimations().map((a) => a.finished));
    const button = newTabButton().element().getBoundingClientRect();
    const box = menu.getBoundingClientRect();
    expect(box.top).toBeGreaterThanOrEqual(button.bottom);
    expect(box.top - button.bottom).toBeLessThan(8);
    expect(box.left).toBeLessThan(button.right);
    expect(menu.getAttribute("aria-label")).toBe("New tab on web");
    // A project still announces its target without a duplicate project card.
    const target = document.getElementById(menu.getAttribute("aria-describedby") ?? "");
    expect(target?.textContent).toBe("web/srv/api");
    expect(menu.querySelector(".tm-menu-head")).toBeNull();
    await expect.element(menu).toHaveAccessibleDescription(/web\s*\/srv\/api/u);
    await expect.element(newTabButton()).toHaveAttribute("aria-expanded", "true");

    await userEvent.keyboard("{Escape}");
    await expect.poll(launcher).toBeNull();
    await expect.element(newTabButton()).toHaveFocus();
    await expect.element(newTabButton()).toHaveAttribute("aria-expanded", "false");

    await openLauncher();
    await page.getByText("Outside surface", { exact: true }).click();
    await expect.poll(launcher).toBeNull();
    await expect.element(newTabButton()).toHaveFocus();
    // The button closes it again too.
    await openLauncher();
    await newTabButton().click();
    await expect.poll(launcher).toBeNull();
    expect(app.workspace.getSnapshot().tabs).toHaveLength(1);
  });

  it("leaves focus with a different control pressed outside the launcher", async () => {
    const { app, home } = await setup();
    open(app, home, 1);
    await show(app);
    await render(<button type="button">Another control</button>);
    await openLauncher();
    const other = page.getByRole("button", { name: "Another control" });
    await other.click();
    await expect.poll(launcher).toBeNull();
    await expect.element(other).toHaveFocus();
  });

  it("moves over available and unavailable rows alike, and an unavailable row gives its reason", async () => {
    const { app, home } = await setup();
    open(app, home, 1);
    await show(app);
    await openLauncher();
    expect(launcherRows().map(rowName)).toEqual([
      "bash",
      "zsh",
      "fish",
      "Coding agent",
      "Create task worktree…",
      "Web preview",
      "Host settings",
    ]);
    await expect.poll(focusedRow).toBe("bash");
    await userEvent.keyboard("{ArrowDown}{ArrowDown}{ArrowDown}");
    expect(focusedRow()).toBe("Coding agent");
    const agent = document.activeElement!;
    expect(agent.getAttribute("aria-disabled")).toBe("true");
    expect(rowDescription(agent)).toBe(NO_AGENTS);
    // Choosing it does nothing and keeps the launcher open.
    await userEvent.keyboard("{Enter}");
    expect(launcher()).not.toBeNull();
    expect(app.workspace.getSnapshot().tabs).toHaveLength(1);
    await userEvent.keyboard("{ArrowDown}");
    expect(focusedRow()).toBe("Create task worktree…");
    expect(rowDescription(document.activeElement!)).toBe(
      "Select a saved project other than Home to create a task worktree.",
    );
    await userEvent.keyboard("{Enter}");
    expect(launcher()).not.toBeNull();
    await userEvent.keyboard("{ArrowDown}");
    expect(focusedRow()).toBe("Web preview");
    expect(document.activeElement!.getAttribute("aria-disabled")).not.toBe("true");
    await userEvent.keyboard("{End}");
    expect(focusedRow()).toBe("Host settings");
    await userEvent.keyboard("{ArrowDown}");
    expect(focusedRow()).toBe("bash");
    await userEvent.keyboard("{ArrowUp}");
    expect(focusedRow()).toBe("Host settings");
    await userEvent.keyboard("{Home}");
    expect(focusedRow()).toBe("bash");
  });

  it("keeps the focused action when the local shells finish loading", async () => {
    let offerShells!: (shells: LocalShellView[]) => void;
    const found = new Promise<LocalShellView[]>((resolve) => {
      offerShells = resolve;
    });
    const { app, home } = await setup({
      localShells: () => found,
      settings: fakeSettings(),
    });
    open(app, home, 1);
    await show(app);
    await openLauncher();
    await userEvent.keyboard("{End}");
    expect(focusedRow()).toBe("Host settings");

    offerShells([...FAKE_SHELLS]);
    await expect.element(page.getByRole("menuitem", { name: "zsh", exact: true })).toBeVisible();
    expect(focusedRow()).toBe("Host settings");
    await userEvent.keyboard("{Enter}");
    expect(app.settings.controller.request).toEqual({ group: "terminal" });
  });

  it("keeps the launcher's shell and project in both split directions", async () => {
    const { app } = await setup();
    const { added: project } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    open(app, project, 1);
    await show(app, WIDE);
    await openLauncher();
    await page.getByRole("menuitem", { name: "zsh", exact: true }).click();
    await expect.poll(() => app.workspace.getSnapshot().tabs).toHaveLength(2);
    await expect.poll(launcher).toBeNull();
    const picked = app.workspace.activeTab!;
    expect(app.tabs.tabPlace(picked)).toEqual({ host: null, project: project.id });
    expect(focusedOf(app, picked.id).spec).toEqual({
      kind: "local",
      project: project.id,
      shell: "/bin/zsh",
    });

    async function checkSplit(tabId: string, command: "pane.splitRight" | "pane.splitDown") {
      await running(app, tabId);
      const original = focusedOf(app, tabId);
      const session = original.sessionId;
      app.commands.run(command);
      await running(app, tabId);
      const sibling = focusedOf(app, tabId);
      expect(sibling.sessionId).not.toBe(session);
      expect(sibling.spec).toEqual(original.spec);
      expect(original.sessionId).toBe(session);
    }
    await checkSplit(picked.id, "pane.splitRight");
    await checkSplit(picked.id, "pane.splitDown");

    await openLauncher();
    await page.getByRole("menuitem", { name: "bash", exact: true }).click();
    await expect.poll(() => app.workspace.getSnapshot().tabs).toHaveLength(3);
    const defaultTab = app.workspace.activeTab!.id;
    expect(focusedOf(app, defaultTab).spec).toEqual({ kind: "local", project: project.id });
    await checkSplit(defaultTab, "pane.splitDown");
    await checkSplit(defaultTab, "pane.splitRight");
  });

  it("marks the default shell with the word default, also on a saved host", async () => {
    const { app, home, api } = await setup();
    open(app, home, 1);
    await show(app);
    await openLauncher();
    expect(launcherRow("bash")?.textContent).toContain("default");
    expect(rowDescription(launcherRow("bash")!)).toBe("default");
    expect(launcherRow("zsh")?.textContent).not.toContain("default");
    expect(launcherRow("fish")?.textContent).not.toContain("default");
    await userEvent.keyboard("{Escape}");

    app.tabs.selectProject(api);
    await openLauncher();
    expect(launcherRows().map(rowName).slice(0, 1)).toEqual(["Login shell"]);
    expect(launcherRow("Login shell")?.textContent).toContain("default");
    await page.getByRole("menuitem", { name: "Login shell", exact: true }).click();
    const opened = app.workspace.activeTab!;
    expect(focusedOf(app, opened.id).spec).toMatchObject({
      kind: "host",
      hostId: api.host,
      project: api.id,
    });
  });

  it("disables the login shell on current connection loss and keeps Host settings available", async () => {
    const { app } = await setup({ settings: fakeSettings() });
    const vault = sharedFakeVault();
    if (!vault.unlocked()) await vault.create("correct horse");
    const secure = connect(app, "secure");
    await show(app);
    await running(app, secure);
    await openLauncher();
    const login = page.getByRole("menuitem", { name: "Login shell", exact: true });
    await expect.element(login).not.toBeDisabled();

    const terminal = focusedOf(app, secure);
    terminal.type("drop\r");
    await expect.element(login).toHaveAttribute("aria-disabled", "true");
    expect(rowDescription(login.element())).toBe("secure: the connection was lost default");
    await userEvent.keyboard("{Enter}");
    expect(tabIds(app)).toEqual([secure]);
    await page.getByRole("menuitem", { name: "Host settings", exact: true }).click();
    const host = app.hosts.getSnapshot().view.hosts.find((h) => h.label === "secure")!;
    expect(app.settings.controller.request).toEqual({ group: "terminal", host: host.id });
  });

  it("has no Open file and no Open diff row", async () => {
    const { app, home } = await setup();
    open(app, home, 1);
    await show(app);
    const menu = await openLauncher();
    const groups = Array.from(menu.querySelectorAll('[role="group"]')).map(
      (g) => document.getElementById(g.getAttribute("aria-labelledby") ?? "")?.textContent,
    );
    expect(groups).toEqual(["Terminal", "Coding agents", "Preview & settings"]);
    const text = menu.textContent ?? "";
    expect(text).not.toMatch(/open file/iu);
    expect(text).not.toMatch(/open diff/iu);
    expect(
      launcherRows()
        .map(rowName)
        .filter((n) => /file|diff/iu.test(n ?? "")),
    ).toEqual([]);
  });

  it("explains where the login shell opens for a Windows SSH project", async () => {
    const { app, api } = await setup({ projectPath: "C:\\work\\api" });
    app.tabs.selectProject(api);
    await show(app);
    await openLauncher();
    const menu = page.getByRole("menu", { name: "New tab on web" });
    await expect.element(menu).toHaveAccessibleDescription(/host's default folder/u);
    await expect.element(menu.getByRole("menuitem", { name: "Login shell" })).not.toBeDisabled();
  });

  it("disables the terminal rows with '<host> is deleted' when the host is gone", async () => {
    const { app, home } = await setup();
    open(app, home, 1);
    const web = connect(app, "web");
    await show(app);
    const saved = app.hosts.getSnapshot().view.hosts.find((h) => h.label === "web")!;
    await app.hosts.deleteHost(saved.id);
    await expect
      .poll(() => app.hosts.getSnapshot().view.hosts.some((h) => h.label === "web"))
      .toBe(false);
    app.tabs.showTab(web);
    await openLauncher();
    const login = launcherRow("Login shell")!;
    expect(login.getAttribute("aria-disabled")).toBe("true");
    expect(rowDescription(login)).toBe("web is deleted default");
    if (!(login instanceof HTMLElement)) throw new Error("no row");
    login.click();
    expect(launcher()).not.toBeNull();
    expect(app.workspace.getSnapshot().tabs).toHaveLength(2);
    // The rows that do not reach the host keep their own reasons.
    expect(rowDescription(launcherRow("Coding agent")!)).toBe(NO_AGENTS);
  });

  it("opens Settings on the Terminal group, scoped to the saved host or App for This computer", async () => {
    const { app, home, api } = await setup({ settings: fakeSettings() });
    open(app, api, 1);
    await show(app);
    await openLauncher();
    expect(launcherRow("Host settings")?.textContent).toContain("web");
    await page.getByRole("menuitem", { name: "Host settings", exact: true }).click();
    expect(app.settings.controller.request).toEqual({ group: "terminal", host: api.host });
    // The dialog itself opens on the Terminal group, in Host scope for that host.
    await expect.element(page.getByRole("dialog", { name: "Settings" })).toBeVisible();
    await expect
      .element(page.getByRole("button", { name: "Terminal", exact: true }))
      .toHaveAttribute("aria-current", "page");
    await expect.element(page.getByRole("heading", { name: "Terminal" })).toBeVisible();
    await expect.element(page.getByText("Host scope for web.", { exact: false })).toBeVisible();
    await expect
      .element(page.getByRole("button", { name: "Settings scope" }))
      .toHaveTextContent("Host: web");
    app.settings.controller.close();
    await expect.element(page.getByRole("dialog", { name: "Settings" })).not.toBeInTheDocument();

    app.tabs.selectProject(home);
    open(app, home, 1);
    await openLauncher();
    await page.getByRole("menuitem", { name: "Host settings", exact: true }).click();
    expect(app.settings.controller.request).toEqual({ group: "terminal" });
    await expect
      .element(page.getByRole("button", { name: "Settings scope" }))
      .toHaveTextContent("App: This computer and synced devices");
  });
});

describe("file tabs", () => {
  it("follow the terminal tabs, select in their place, and close their files", async () => {
    const { app, home } = await setup();
    const [first, second] = open(app, home, 2);
    const onShow = vi.fn<(path: string) => void>();
    const onHide = vi.fn<() => void>();
    const onClose = vi.fn<(path: string) => void>();
    const onKeep = vi.fn<(path: string) => void>();
    const files = (tabs: FileTabView[]): FileTabsView => ({
      tabs,
      onShow,
      onHide,
      onClose,
      onKeep,
    });
    const kept: FileTabView = { path: "src/app.ts", preview: false, dirty: false, selected: false };
    const preview: FileTabView = {
      path: "docs/notes.md",
      preview: true,
      dirty: false,
      selected: true,
    };
    const view = await render(<TabStrip shell={app} files={files([kept, preview])} />);
    expect(tabNames()).toEqual([
      "Terminal",
      "Terminal (2)",
      "app.ts, file",
      "notes.md, file, preview",
    ]);
    const tab = strip().getByRole("tab", { name: "notes.md, file, preview" });
    // While a file covers the work area, its tab is the one selected tab.
    await expect.element(tab).toHaveAttribute("aria-selected", "true");
    expect(strip().getByRole("tab", { selected: true }).elements()).toHaveLength(1);
    expect(tab.element().querySelector(".italic")?.textContent).toBe("notes.md");
    await expect.element(tab).toHaveAttribute("data-tip", "docs/notes.md");
    // A double click keeps a preview.
    await tab.dblClick();
    expect(onKeep).toHaveBeenCalledWith("docs/notes.md");
    // Another file's tab opens it.
    await strip().getByRole("tab", { name: "app.ts, file" }).click();
    expect(onShow).toHaveBeenCalledWith("src/app.ts");

    // Picking a terminal tab sends the file behind it.
    tabEl(first!)?.click();
    expect(onHide).toHaveBeenCalledOnce();
    await view.rerender(
      <TabStrip
        shell={app}
        files={files([kept, { ...preview, preview: false, dirty: true, selected: false }])}
      />,
    );
    const dirty = strip().getByRole("tab", { name: "notes.md, file, unsaved changes" });
    await expect.element(dirty).toHaveAttribute("aria-selected", "false");
    expect(dirty.element().querySelector(".italic")).toBeNull();
    await expect
      .element(strip().getByRole("tab", { selected: true }))
      .toHaveAttribute("data-tab-id", first);

    // Arrow keys reach the file tabs after the last terminal tab, and Enter shows one.
    tabEl(first!)?.focus();
    await userEvent.keyboard("{ArrowLeft}");
    await expect.element(dirty).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    expect(onShow).toHaveBeenLastCalledWith("docs/notes.md");
    await userEvent.keyboard("{ArrowLeft}{ArrowLeft}");
    expect(document.activeElement).toBe(tabEl(second!));

    await page.getByRole("button", { name: "Close notes.md, unsaved changes" }).click();
    expect(onClose).toHaveBeenCalledWith("docs/notes.md");
  });
});
