// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";

import { afterEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Root } from "@/app/Root.tsx";
import { AppShell } from "@/app/shell.ts";
import { fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { ProjectView } from "@/ipc/index.ts";

import { NO_RELAY } from "./TabStrip.tsx";

const shells: AppShell[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

interface Setup {
  app: AppShell;
  home: ProjectView;
  api: ProjectView;
}

/** This computer with Home, and host web with project api; no tab open. */
async function setup(): Promise<Setup> {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "web", address: "web.test", tags: [] });
  const [saved] = await hosts.list().then((list) => list.hosts);
  if (!saved) throw new Error("no host");
  const projects = fakeProjects({
    home: "/home/me",
    folders: [
      { host: null, path: "/home/me" },
      { host: saved.id, path: "/srv/api" },
    ],
    hosts: () => [saved.id],
  });
  await projects.add({ host: saved.id, path: "/srv/api", name: "api" });
  const app = new AppShell({
    sessions: fakeSessionsOver(projects),
    projects,
    hosts,
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(app);
  await app.hosts.load();
  await app.projects.load();
  const all = app.projects.getSnapshot().projects;
  const home = all.find((p) => p.id === "home");
  const api = all.find((p) => p.name === "api");
  if (!home || !api) throw new Error("no projects");
  return { app, home, api };
}

/** The app at the page's width, as the window holds it. */
async function show(app: AppShell) {
  return render(
    <div style={{ height: 600 }}>
      <Root shell={app} />
    </div>,
  );
}

/** Opens `count` terminals in `project`, each from the one before it. */
function open(app: AppShell, project: ProjectView, count: number): string[] {
  const ids: string[] = [];
  for (let i = 0; i < count; i += 1) {
    expect(app.newTerminalIn(project).ok).toBe(true);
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
const running = (app: AppShell, tabId: string) =>
  vi.waitFor(() => {
    const tab = app.workspace.getSnapshot().tabs.find((t) => t.id === tabId);
    const terminal = tab && app.workspace.terminal(tab.focused);
    expect(terminal?.getStatus().kind).toBe("running");
  });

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

    app.selectProject(api);
    await expect.poll(tabNames).toHaveLength(1);
    expect(app.workspace.activeTab?.id).toBe(served);
    app.selectProject(home);
    // Home shows the tab it showed last.
    expect(app.workspace.activeTab?.id).toBe(b);
    await expect.poll(tabNames).toHaveLength(3);
  });

  it("scrolls sideways under a vertical wheel, and the page never does", async () => {
    const { app, home } = await setup();
    const ids = open(app, home, 14);
    app.workspace.activateTab(ids[0]!);
    await show(app);
    const list = document.querySelector<HTMLElement>("[role=tablist]")!;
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
    const list = document.querySelector<HTMLElement>("[role=tablist]")!;
    await expect
      .poll(() => {
        const box = wrap(last)!.getBoundingClientRect();
        const view = list.getBoundingClientRect();
        return box.left >= view.left - 1 && box.right <= view.right + 1;
      })
      .toBe(true);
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
    await expect.element(page.getByText("No open tabs in Home.")).toBeVisible();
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

  it("opens the menu from the keyboard, with Share session disabled and why", async () => {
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
      .map((el) => el.querySelector(".truncate, span")?.textContent ?? el.textContent);
    expect(labels.join("|")).toMatch(
      /Maximise pane.*Close pane.*Share session.*Session info.*Rename tab.*Close tab/u,
    );
    const share = menu.getByRole("menuitem", { name: /Share session/u });
    await expect.element(share).toHaveAttribute("aria-disabled", "true");
    await expect.element(share).toHaveAccessibleDescription(NO_RELAY);
    await expect
      .element(menu.getByRole("menuitem", { name: /Maximise pane/u }))
      .toHaveAttribute("aria-disabled", "true");
    await userEvent.keyboard("{Escape}");
    await expect.element(menu).not.toBeInTheDocument();
    expect(document.activeElement).toBe(tabEl(a!));
  });

  it("maximises the focused pane from the menu and restores the panes", async () => {
    const { app, home } = await setup();
    open(app, home, 1);
    await show(app);
    app.splitPane("row");
    await expect.poll(() => document.querySelectorAll("[data-pane-id]").length).toBe(2);
    await strip().getByRole("button", { name: "More actions for Terminal" }).click();
    await page.getByRole("menuitem", { name: /Maximise pane/u }).click();
    await expect.poll(() => document.querySelectorAll("[data-pane-id]").length).toBe(1);
    expect(document.querySelector('[data-maximized="true"]')).not.toBeNull();
    expect(app.workspace.getSnapshot().tabs[0]?.root.kind).toBe("split");
    await strip().getByRole("button", { name: "More actions for Terminal" }).click();
    await page.getByRole("menuitem", { name: /Restore panes/u }).click();
    await expect.poll(() => document.querySelectorAll("[data-pane-id]").length).toBe(2);
  });

  it("shows Session info from the menu", async () => {
    const { app, home } = await setup();
    const [a] = open(app, home, 1);
    await show(app);
    await running(app, a!);
    await strip().getByRole("button", { name: "More actions for Terminal" }).click();
    await page.getByRole("menuitem", { name: /Session info/u }).click();
    const dialog = page.getByRole("dialog", { name: "Session info" });
    await expect.element(dialog.getByText("This computer: /home/me")).toBeVisible();
    await expect.element(dialog.getByText(/: Running$/u)).toBeVisible();
    await dialog.getByRole("button", { name: "Done" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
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
});
