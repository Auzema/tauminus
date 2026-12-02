// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it } from "vitest";

import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeSnippets } from "@/ipc/fake-snippets.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";

import { AppShell } from "./shell.ts";

/** Where the fake workspace keeps its copy in storage. */
const KEPT = "tauminus.e2e.workspace";

const shells: AppShell[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
  localStorage.removeItem(KEPT);
});

function shell(): AppShell {
  const made = new AppShell({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    vault: fakeVault(),
    snippets: fakeSnippets(() => []),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(made);
  return made;
}

/** Ctrl+Shift+T, the new-local-terminal shortcut off macOS. */
function newLocalTerminalKey(app: AppShell): void {
  const key = new KeyboardEvent("keydown", {
    key: "T",
    code: "KeyT",
    ctrlKey: true,
    shiftKey: true,
    bubbles: true,
    cancelable: true,
  });
  expect(app.handleKey(key)).toBe(true);
}

const focusedSpec = (app: AppShell) => app.workspace.focusedSpec();

async function settle(): Promise<void> {
  // Saves go out once per task.
  await new Promise((resolve) => setTimeout(resolve, 0));
}

describe("This computer and the Home project", () => {
  it("a workspace without any saved host has This computer, Home and one terminal tab", async () => {
    const app = shell();
    const projects = fakeProjects({ home: "/home/me" });
    await app.restoreWorkspace(fakeWorkspace());
    expect(app.hosts.getSnapshot().view.hosts).toEqual([]);
    expect(await projects.list()).toMatchObject([
      { id: "home", host: null, name: "Home", home: true },
    ]);
    const { tabs } = app.workspace.getSnapshot();
    expect(tabs).toHaveLength(1);
    expect(tabs[0]).toMatchObject({ host: null, project: "home", kind: "terminal" });
    expect(focusedSpec(app)).toEqual({ kind: "local", project: "home" });
  });

  it("Ctrl+Shift+T in a local project opens in that folder; in an SSH project it opens in Home", () => {
    const app = shell();
    const api = { host: null, project: "api", kind: "terminal" } as const;
    app.workspace.newTab(api, { kind: "local", project: "api" });
    newLocalTerminalKey(app);
    expect(app.workspace.getSnapshot().tabs).toHaveLength(2);
    expect(app.workspace.activeTab).toMatchObject(api);
    expect(focusedSpec(app)).toEqual({ kind: "local", project: "api" });

    app.workspace.newTab(
      { host: "web", project: "site", kind: "terminal" },
      {
        kind: "ssh",
        target: {
          destination: { user: "me", host: "web.test", port: 22 },
          route: { kind: "direct" },
        },
      },
    );
    newLocalTerminalKey(app);
    expect(app.workspace.activeTab).toMatchObject(HOME_TERMINAL);
    expect(focusedSpec(app)).toEqual({ kind: "local", project: "home" });
  });

  it("every tab in the store has a host, a project and a kind; a tab without them fails to load with an error entry", async () => {
    const pane = { kind: "pane", launch: { kind: "local" } };
    localStorage.setItem(
      KEPT,
      JSON.stringify({
        tabs: [
          {
            id: "good",
            title: "api",
            hostId: null,
            projectId: "api",
            kind: "terminal",
            tree: pane,
          },
          { id: "loose", title: "old", hostId: null, kind: "terminal", tree: pane },
          { id: "kindless", title: "old", hostId: null, projectId: "home", tree: pane },
        ],
        activeTab: "good",
        selections: [],
      }),
    );
    const store = fakeWorkspace({ storage: localStorage });
    const app = shell();
    await app.restoreWorkspace(store);
    const { tabs } = app.workspace.getSnapshot();
    expect(tabs).toHaveLength(1);
    expect(tabs[0]).toMatchObject({ host: null, project: "api", kind: "terminal" });
    expect(focusedSpec(app)).toEqual({ kind: "local", project: "api" });
    expect(app.hosts.getSnapshot().notice).toBe(
      "Restored tabs: tab loose did not load: it has no project; " +
        "tab kindless did not load: it has no kind. " +
        "Tabs in this window are not saved, so the kept ones stay as they are",
    );
    await settle();
    expect(store.saves).toBe(0);

    // A workspace that loads whole is saved with every tab placed.
    localStorage.removeItem(KEPT);
    const fresh = fakeWorkspace();
    const next = shell();
    await next.restoreWorkspace(fresh);
    newLocalTerminalKey(next);
    await settle();
    expect(
      fresh.saved?.tabs.map(({ hostId, projectId, kind }) => ({ hostId, projectId, kind })),
    ).toEqual([
      { hostId: null, projectId: "home", kind: "terminal" },
      { hostId: null, projectId: "home", kind: "terminal" },
    ]);
  });

  it("This computer has no reconnect, disable or delete command", async () => {
    const app = shell();
    await app.restoreWorkspace(fakeWorkspace());
    // This computer is no saved host: there is no row to delete or disable.
    expect(app.hosts.getSnapshot().view.hosts).toEqual([]);
    const labels = app.commands.list().map((command) => command.label);
    expect(labels.filter((label) => /reconnect|disable|delete/iu.test(label))).toEqual([]);
  });

  it("the 65th open returns a reason and says it", () => {
    const app = shell();
    for (let i = 0; i < 64; i += 1) expect(app.newLocalTerminal()).toEqual({ ok: true });
    const reason = "At most 64 terminals can be open at once";
    expect(app.newLocalTerminal()).toEqual({ ok: false, reason });
    expect(app.hosts.getSnapshot().notice).toBe(reason);
    expect(app.workspace.paneCount).toBe(64);
  });
});
