// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { FakeGitClient } from "@/ipc/fake-git.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { tauriInspector } from "@/ipc/inspector.ts";
import { InspectorStore } from "@/features/inspector/inspector-store.ts";
import { Root } from "@/app/Root.tsx";
import { HOME_TERMINAL, MAX_PANES } from "@/features/workspace/workspace.ts";
import { paneIds, paneRects } from "@/features/workspace/layout.ts";
import { restoreNote, restoreUnavailable } from "@/features/start/start-store.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { fakeRuntimeClient, fakeRuntimeControls } from "@/ipc/fake-runtime.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeSnippets } from "@/ipc/fake-snippets.ts";
import { fakeSync } from "@/ipc/fake-sync.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import { fakeLayout } from "@/ipc/fake-layout.ts";
import type { RuntimeClient, SessionClient, WorkspacesClient } from "@/ipc/index.ts";
import { SessionCommandError } from "@/ipc/index.ts";
import "@/app/styles.css";

import { Workbench } from "@/app/workbench.ts";

const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
});

function shell(
  hosts = fakeHosts(),
  sessions: SessionClient = fakeSessions,
  runtime?: RuntimeClient,
  projects?: ReturnType<typeof fakeProjects>,
  snippets = fakeSnippets(() => []),
): Workbench {
  const made = new Workbench({
    sessions,
    ...(projects ? { projects } : {}),
    ...(runtime ? { runtime } : {}),
    hosts,
    vault: fakeVault(),
    snippets,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(made);
  return made;
}

/** The Herdr commands the fake host was sent, in order. */
const herdr = () => fakeRuntimeControls.commands().filter((c) => c.startsWith("herdr"));

async function settle(): Promise<void> {
  // Saves go out once per task.
  await new Promise((resolve) => setTimeout(resolve, 0));
}

/** A store whose tabs read as the placeholder the loader supplies, until `repair()`. */
function tornStore(
  store: WorkspacesClient,
  torn: (tabId: string, index: number) => boolean,
): { client: WorkspacesClient; repair: () => void } {
  let broken = true;
  const client: WorkspacesClient = {
    ...store,
    load: async () => {
      const view = await store.load();
      if (!broken) return view;
      const unreadableTabs: string[] = [];
      const tabs = view.workspace.tabs.map((tab, index) => {
        if (!torn(tab.id, index)) return tab;
        unreadableTabs.push(tab.id);
        return {
          ...tab,
          tree: {
            kind: "pane" as const,
            launch: {
              kind: "unavailable" as const,
              label: "This tab could not be read",
              reason: "notRestorable" as const,
            },
          },
        };
      });
      return { ...view, workspace: { ...view.workspace, tabs }, unreadableTabs };
    },
  };
  return {
    client,
    repair: () => {
      broken = false;
    },
  };
}

/** A saved tab row as the store holds it, with the kind a test gives it. */
function row(id: string, kind: string | null) {
  return {
    id,
    title: "",
    hostId: null,
    projectId: "api",
    kind,
    tree: { kind: "pane", launch: { kind: "local" } },
  };
}

const attaches = () => fakeRuntimeControls.commands().filter((c) => c.startsWith("attach"));

function expectSplit(app: Workbench, names: (string | undefined)[], focus: number) {
  const tab = app.workspace.activeTab!;
  const ids = paneIds(tab.root);
  expect(tab.name).toBe("Release");
  expect(ids.map((id) => app.workspace.paneName(id))).toEqual(names);
  expect(tab.focused).toBe(ids[focus]);
}

function widths(app: Workbench) {
  const root = app.workspace.activeTab!.root;
  return root.kind === "split" ? root.sizes : [];
}

async function expectDisplayedOrder(app: Workbench) {
  await vi.waitFor(() => {
    const displayed = [
      ...document.querySelectorAll<HTMLElement>("section[data-pane-id]:not([inert])"),
    ]
      .map((pane) => ({ id: pane.dataset["paneId"], rect: pane.getBoundingClientRect() }))
      .toSorted((a, b) => a.rect.top - b.rect.top || a.rect.left - b.rect.left);
    const positions = [...paneRects(app.workspace.activeTab!.root)].toSorted(
      ([, a], [, b]) => a.y - b.y || a.x - b.x,
    );
    expect(displayed.map(({ id }) => id)).toEqual(positions.map(([id]) => id));
  });
}

function fallbackShares(a: number, b: number) {
  return [a / 2, a / 2, b].map((share) => expect.closeTo((100 * share) / (a + b)));
}

async function sessionWorkspace(
  delayed: string,
  selection: string,
  previous?: { hosts: ReturnType<typeof fakeHosts>; host: string },
) {
  fakeRuntimeControls.reset();
  const hosts = previous?.hosts ?? fakeHosts();
  const host =
    previous?.host ??
    (await hosts.saveHost({ label: "work", address: "reconnect.test" })).hosts[0]!.id;
  const pty = selection === "unchanged PTY";
  const other = {
    id: "$1",
    name: "other",
    witness: 1_700_000_101,
    windows: [{ index: 0, name: "other", panes: pty ? 2 : 1, pane: 3 }],
  };
  fakeRuntimeControls.add(host, other);
  const received: [number, string][] = [];
  const writes: [number, string][] = [];
  const holds = new Map<string, Promise<void>>();
  const delayNext = (session = delayed) => {
    let release!: () => void;
    holds.set(
      session,
      new Promise<void>((resolve) => {
        release = resolve;
      }),
    );
    return release;
  };
  const app = shell(
    hosts,
    {
      ...fakeSessions,
      async open(spec, size, events) {
        if (
          spec.kind === "runtime" &&
          spec.control === undefined &&
          holds.has(spec.key.runtimeId)
        ) {
          const pending = holds.get(spec.key.runtimeId);
          holds.delete(spec.key.runtimeId);
          await pending;
          if (selection === "failed") fakeRuntimeControls.end(host, delayed);
          if (selection === "changed")
            fakeRuntimeControls.add(host, {
              ...other,
              windows: [{ index: 7, name: "new", panes: 1, pane: 4 }],
            });
        }
        const session = await fakeSessions.open(spec, size, events);
        const write = session.write.bind(session);
        vi.spyOn(session, "write").mockImplementation(async (data) => {
          await write(data);
          received.push([session.tmuxPane ?? 0, data]);
          writes.push([session.id, data]);
        });
        return session;
      },
    },
    fakeRuntimeClient,
  );
  const ws = app.workspace;
  ws.usePaneRatios(fakeLayout(), (message) => {
    throw new Error(message);
  });
  const store = fakeWorkspace();
  await app.savedWorkspaces.restoreWorkspace(store);
  const view = await render(<Root shell={app} />);
  const pane = (index: number) => ws.terminal(paneIds(ws.activeTab!.root)[index]!)!;
  const openLatest = async (copy?: string) => {
    const id = copy ?? (await store.listNamed()).at(-1)!.id;
    app.savedWorkspaces.setWorkspaceAction("open");
    expect(await app.savedWorkspaces.openNamedWorkspace(id)).toBe(true);
    app.savedWorkspaces.setWorkspaceAction(undefined);
  };
  const checkInput = async (expected: number) => {
    await vi.waitFor(() => {
      expect(app.activeController()?.getStatus().kind).toBe("running");
      expect(app.activeController()?.inputLocked).toBe(false);
      expect(document.activeElement).toBe(app.activeController()?.terminal.textarea);
    });
    await userEvent.keyboard("x");
    await userEvent.keyboard("{Enter}");
    await vi.waitFor(() =>
      expect(received).toEqual([
        [expected, "x"],
        [expected, "\r"],
      ]),
    );
    await vi.waitFor(() =>
      expect(app.activeController()?.screenSnapshot()).toContain("x: command not found"),
    );
    expect(app.activeController()?.tmuxPane).toBe(expected);
  };
  const checkAndClearInput = async (expected: number) => {
    await checkInput(expected);
    received.length = 0;
  };
  const windows = [
    { index: 0, name: "first", panes: 1, pane: 1 },
    { index: 1, name: "second", panes: 1, pane: 2 },
  ];
  const reply = (returned: typeof windows) =>
    fakeRuntimeControls.add(host, {
      id: "$0",
      name: "work",
      witness: 1_700_000_100,
      windows: returned,
    });
  const checkCommands = async (expected: number, index: number) => {
    await vi.waitFor(() => {
      expect(app.activeController()?.inputLocked).toBe(false);
      expect(document.activeElement).toBe(app.activeController()?.terminal.textarea);
    });
    const session = pane(index).sessionId!;
    expect(session).toBeDefined();
    await userEvent.keyboard("x{Enter}z{Enter}");
    const keys = ["x", "\r", "z", "\r"];
    await vi.waitFor(() => expect(writes).toHaveLength(4));
    expect.soft(writes).toEqual(keys.map((key) => [session, key]));
    expect.soft(received).toEqual(keys.map((key) => [expected, key]));
    expect.soft(app.activeController()?.tmuxPane).toBe(expected);
    writes.length = received.length = 0;
  };
  const reopenWithPeerLast = async (peer: string, copy?: string) => {
    const resume = delayNext(peer);
    try {
      await openLatest(copy);
      await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(peer === "$0" ? 3 : 2));
    } finally {
      resume();
    }
    await vi.waitFor(() => expect(pane(2).getStatus().kind).toBe("running"));
  };
  return {
    app,
    ws,
    store,
    view,
    pane,
    received,
    writes,
    delayNext,
    openLatest,
    checkInput,
    checkCommands,
    checkAndClearInput,
    reopenWithPeerLast,
    windows,
    reply,
    hosts,
    host,
    other,
  };
}

type SessionWorkspace = Awaited<ReturnType<typeof sessionWorkspace>>;

function openSessionPair({ ws, host, other }: SessionWorkspace) {
  const runtime = (runtimeId: string, witness: number) => ({
    kind: "runtime" as const,
    hostId: host,
    label: "work",
    key: { instance: fakeRuntimeControls.instance(host), runtimeId },
    witness,
  });
  ws.openTemplate(
    {
      kind: "split",
      direction: "row",
      sizes: [50, 50],
      children: [
        { kind: "pane", spec: runtime("$0", 1_700_000_100) },
        { kind: "pane", spec: runtime(other.id, other.witness) },
      ],
    },
    HOME_TERMINAL,
  );
}

async function expandedSession(count: number, layout: "rows" | "cols") {
  const fixture = await sessionWorkspace("$1", "saved");
  const { ws, pane, reply, windows } = fixture;
  const returning = [
    ...windows,
    { index: 2, name: "third", panes: 1, pane: 4 },
    { index: 3, name: "last", panes: 1, pane: 5 },
  ].slice(0, count);
  const order = [...returning.map(({ pane: id }) => id), 3];
  reply(returning);
  openSessionPair(fixture);
  const checkOrder = async () => {
    await vi.waitFor(() => expect(order.map((_, i) => pane(i).tmuxPane)).toEqual(order));
    await expectDisplayedOrder(fixture.app);
  };
  await vi.waitFor(() => expect(order.map((_, i) => pane(i).tmuxPane)).toEqual(order));
  ws.arrange(layout);
  ws.focusPane(paneIds(ws.activeTab!.root)[1]!);
  return { ...fixture, returning, checkOrder };
}

async function twoSessions(delayed: string, selection: string, historyControl = false) {
  const fixture = await sessionWorkspace(delayed, selection);
  const { app, ws, pane, host, other } = fixture;
  const pairs = selection.endsWith(" pairs");
  if (pairs) {
    other.windows.push({ index: 1, name: "other second", panes: 1, pane: 4 });
    fakeRuntimeControls.add(host, other);
  }
  openSessionPair(fixture);
  await vi.waitFor(() => {
    expect(pane(pairs ? 3 : 2).getStatus().kind).toBe("running");
    expect([0, 1, 2].map((i) => pane(i).tmuxPane)).toEqual([
      1,
      2,
      selection === "unchanged PTY" ? undefined : 3,
    ]);
  });
  if (selection.startsWith("stacked")) ws.arrange("rows");
  if (selection.endsWith("inverse first")) {
    ws.focusPane(paneIds(ws.activeTab!.root)[0]!);
    ws.movePane(selection.startsWith("stacked") ? "down" : "right");
  }
  const tab = ws.activeTab!;
  let desktop = historyControl ? [23, 54, 23] : [20, 30, 50];
  let phone = historyControl ? [27, 39, 34] : [12, 72, 16];
  if (pairs) {
    desktop = selection === "uneven pairs" ? [19, 31, 28, 22] : [20, 30, 40, 10];
    phone = selection === "uneven pairs" ? [26, 18, 36, 20] : [12, 36, 48, 4];
  }
  ws.resize(tab.id, tab.root.id, desktop);
  ws.setLayoutClass("phone");
  ws.resize(tab.id, tab.root.id, phone);
  ws.setLayoutClass("desktop");
  const first = [
    "initial first",
    "stacked first",
    "inverse first",
    "stacked inverse first",
  ].includes(selection);
  ws.focusPane(paneIds(tab.root)[first ? 0 : 1]!);
  await app.savedWorkspaces.saveNamedWorkspace("Two sessions");
  return { ...fixture, release: fixture.delayNext(), desktop, phone };
}

describe("named workspaces", () => {
  it("restores each split's own pane names and focus after a rename or clear (#913)", async () => {
    const store = fakeWorkspace();
    const app = shell();
    await app.savedWorkspaces.restoreWorkspace(store);
    const { workspace, savedWorkspaces } = app;
    const left = workspace.activeTab!.focused;
    workspace.renameTab(workspace.activeTab!.id, "Release");
    workspace.split("row");
    const right = workspace.activeTab!.focused;
    workspace.renamePane(left, "  Build  ");
    workspace.renamePane(right, "Review");
    workspace.focusPane(left);
    await savedWorkspaces.saveNamedWorkspace("Both");

    workspace.focusPane(right);
    workspace.renamePane(left, "   ");
    workspace.renamePane(right, "Deploy");
    workspace.terminal(left)!.terminal.write("\u001b]0;Runtime title\u0007");
    await vi.waitFor(() => expect(workspace.terminal(left)!.title).toBe("Runtime title"));
    await savedWorkspaces.saveNamedWorkspace("Cleared");
    await store.close();
    const saved = store.saved?.tabs[0]?.tree;
    expect(saved?.kind === "split" && saved.children).toEqual([
      { kind: "pane", launch: { kind: "local" } },
      { kind: "pane", launch: { kind: "local" }, name: "Deploy" },
    ]);
    const [both, cleared] = await store.listNamed();
    savedWorkspaces.setWorkspaceAction("open");
    await savedWorkspaces.openNamedWorkspace(both!.id);
    expectSplit(app, ["Build", "Review"], 0);
    await store.close();
    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(store);
    expectSplit(fresh, ["Build", "Review"], 0);

    fresh.savedWorkspaces.setWorkspaceAction("open");
    await fresh.savedWorkspaces.openNamedWorkspace(cleared!.id);
    expectSplit(fresh, [undefined, "Deploy"], 1);
    await fresh.savedWorkspaces.openNamedWorkspace(both!.id);
    expectSplit(fresh, ["Build", "Review"], 0);
  });

  it.each([
    ["diff", "connected"],
    ["diff", "retired"],
    ["preview", "connected"],
    ["preview", "retired"],
  ] as const)(
    "returns focus after opening a %s with a %s Search commands opener",
    async (kind, openerState) => {
      const app = shell(undefined, undefined, undefined, fakeProjects({ home: "/demo" }));
      await app.projects.load();
      await app.savedWorkspaces.restoreWorkspace(fakeWorkspace());
      if (kind === "diff") {
        app.workspace.openDiff({ id: "home", host: null, path: "/demo" }, "file.ts", "unstaged");
      } else {
        app.workspace.openPreview(HOME_TERMINAL, "service");
      }
      await app.savedWorkspaces.saveNamedWorkspace("Work");
      const inspector = new InspectorStore(
        { ...tauriInspector, context: async () => "test" },
        new FakeGitClient(),
      );
      const view = await render(<Root shell={app} inspector={inspector} />);
      const search = view.getByRole("button", { name: "Search commands", exact: true });
      const opener = search.element();
      opener.focus();
      await userEvent.keyboard("{Enter}");
      const query = view.getByRole("combobox", { name: "Search commands" });
      await query.fill("Open workspace");
      await userEvent.keyboard("{Enter}");
      const dialog = view.getByRole("dialog", { name: "Open workspace" });
      const open = dialog.getByRole("button", { name: "Open", exact: true });
      await expect.element(open).toBeEnabled();
      const retired = openerState === "retired";
      if (retired) {
        const { innerWidth, innerHeight } = window;
        try {
          await page.viewport(390, 844);
          await vi.waitUntil(() => !opener.isConnected);
        } finally {
          await page.viewport(innerWidth, innerHeight);
        }
      }
      await expect.element(search).toBeVisible();
      expect(opener.isConnected).toBe(!retired);
      open.element().focus();
      await userEvent.keyboard("{Enter}");
      await expect.element(dialog).not.toBeInTheDocument();
      expect(app.workspace.activeTab?.kind).toBe(kind);
      expect(app.activeController()).toBeUndefined();
      const target = retired ? view.getByRole("main").element() : opener;
      expect(document.activeElement, `Focus landed on ${document.activeElement?.tagName}`).toBe(
        target,
      );
      await userEvent.keyboard(retired ? "{Tab}" : "{Enter}");
      const next = retired ? view.getByRole("main").getByRole("tab", { selected: true }) : query;
      await expect.element(next).toHaveFocus();
    },
  );

  it.each([0, 1])(
    "restores keyboard writes to saved serial port %i across an open from its sibling",
    async (saved) => {
      const paths = ["COM41", "COM42"];
      const received = new Map(paths.map((path) => [path, [] as string[]]));
      const opens: string[] = [];
      const app = shell(undefined, {
        ...fakeSessions,
        async open(spec, size, events) {
          const session = await fakeSessions.open(spec, size, events);
          if (spec.kind === "serial") {
            opens.push(spec.port.path);
            const device = received.get(spec.port.path)!;
            vi.spyOn(session, "write").mockImplementation(async (data) => {
              device.push(data);
            });
          }
          return session;
        },
      });
      const store = fakeWorkspace();
      await store.save({
        activeTab: "cables",
        tabs: [
          {
            id: "cables",
            projectId: "home",
            hostId: null,
            kind: "terminal",
            title: "Cables",
            tree: {
              kind: "split",
              direction: "row",
              sizes: [1, 1],
              children: paths.map((path) => ({
                kind: "pane",
                launch: {
                  kind: "serial",
                  port: {
                    path,
                    baud: 9600,
                    dataBits: 8,
                    parity: "none",
                    stopBits: 1,
                    flow: "none",
                  },
                },
              })),
            },
          },
        ],
      });
      await app.savedWorkspaces.restoreWorkspace(store);
      const view = await render(<Root shell={app} />);
      await vi.waitFor(() => expect(opens).toHaveLength(2));
      const inputs = view.getByRole("textbox", { name: "Terminal input" });
      const savedInput = inputs.nth(saved).element();
      const opener = inputs.nth(1 - saved).element();
      savedInput.focus();
      await app.savedWorkspaces.saveNamedWorkspace("Cables");
      opener.focus();
      await userEvent.keyboard("c");
      const sibling = received.get(paths[1 - saved]!)!;
      const selected = received.get(paths[saved]!)!;
      await vi.waitFor(() => expect(sibling).toEqual(["c"]));
      app.setPaletteOpen(true);
      await view
        .getByRole("option", { name: /Open workspace/u })
        .first()
        .click();
      await view.getByRole("button", { name: "Open", exact: true }).click();
      await vi.waitFor(() => expect(app.getState().workspaceAction).toBeUndefined());
      await userEvent.keyboard("a");
      await userEvent.keyboard("b");
      expect(opener.isConnected && savedInput.isConnected).toBe(true);
      expect(opens).toHaveLength(2);
      expect({ selected, sibling }).toEqual({ selected: ["a", "b"], sibling: ["c"] });
    },
  );

  it("returns to the opener on cancel or failure and respects the next focus change after Open", async () => {
    const store = fakeWorkspace();
    const app = shell();
    await app.savedWorkspaces.restoreWorkspace(store);
    const view = await render(<Root shell={app} />);
    await app.savedWorkspaces.saveNamedWorkspace("Desk");
    const input = view.getByRole("textbox", { name: "Terminal input" });
    const openDialog = async () => {
      app.setPaletteOpen(true);
      await view
        .getByRole("option", { name: /Open workspace/u })
        .first()
        .click();
      return view.getByRole("dialog", { name: "Open workspace" });
    };
    const opener = input.element();
    opener.focus();
    const cancel = await openDialog();
    await cancel.getByRole("button", { name: "Cancel" }).click();
    await expect.element(input).toHaveFocus();

    vi.spyOn(store, "loadNamed").mockRejectedValueOnce(new Error("Unavailable snapshot"));
    const failed = await openDialog();
    await failed.getByRole("button", { name: "Open", exact: true }).click();
    await expect.element(failed.getByText("Unavailable snapshot")).toBeVisible();
    await failed.getByRole("button", { name: "Cancel" }).click();
    await expect.element(input).toHaveFocus();

    const dialog = await openDialog();
    const modal = dialog.element();
    const search = view.getByRole("button", { name: "Search commands", exact: true });
    const next = search.element();
    const observer = new MutationObserver(() => {
      if (modal.isConnected) return;
      observer.disconnect();
      next.focus();
    });
    observer.observe(document.body, { childList: true, subtree: true });
    try {
      await dialog.getByRole("button", { name: "Open", exact: true }).click();
      await expect.element(dialog).not.toBeInTheDocument();
      await new Promise<void>((resolve) =>
        requestAnimationFrame(() => requestAnimationFrame(() => resolve())),
      );
      expect(document.activeElement).toBe(next);
    } finally {
      observer.disconnect();
    }
  });

  it("saves and deletes a named layout from the palette and reports an invalid name in its field", async () => {
    const store = fakeWorkspace();
    const app = shell();
    await app.savedWorkspaces.restoreWorkspace(store);
    const screen = await render(<Root shell={app} />);
    app.setPaletteOpen(true);
    await screen.getByRole("option", { name: /Save workspace as/u }).click();
    await screen.getByRole("button", { name: "Save", exact: true }).click();
    await expect
      .element(screen.getByText("Enter a workspace name of 1 to 64 characters.", { exact: true }))
      .toBeVisible();
    await screen.getByRole("textbox", { name: "Workspace name" }).fill("Development");
    await screen.getByRole("button", { name: "Save", exact: true }).click();
    await vi.waitFor(async () => expect(await store.listNamed()).toHaveLength(1));
    app.setPaletteOpen(true);
    await screen.getByRole("option", { name: /Delete workspace/u }).click();
    await screen.getByRole("button", { name: "Delete", exact: true }).click();
    await vi.waitFor(async () => expect(await store.listNamed()).toEqual([]));
    expect(app.workspace.getSharedSnapshot().tabs).toHaveLength(1);
  });

  it("repairs a named workspace's missing folder while retaining the old shell and original snapshot", async () => {
    sessionStorage.clear();
    const store = fakeWorkspace({ storage: sessionStorage });
    let confirm!: () => void;
    const pending = new Promise<void>((resolve) => {
      confirm = resolve;
    });
    const made = shell(undefined, {
      ...fakeSessions,
      async open(spec, size, events) {
        if (spec.kind === "local" && (spec.folder === "/gone" || spec.folder === "/wrong")) {
          throw new SessionCommandError({
            code: "folder_unavailable",
            message: `Saved folder ${spec.folder} no longer exists.`,
          });
        }
        if (spec.kind === "local" && spec.folder === "/fixed") await pending;
        return fakeSessions.open(spec, size, events);
      },
    });
    await made.savedWorkspaces.restoreWorkspace(store);
    const view = await render(<Root shell={made} />);
    const old = made.activeController()!;
    await vi.waitFor(() => expect(old.getStatus().kind).toBe("running"));
    await store.saveNamed("Analysis", {
      activeTab: "analysis",
      tabs: [
        {
          id: "analysis",
          hostId: null,
          projectId: "home",
          kind: "terminal",
          title: "Analysis",
          folder: "/gone",
          tree: { kind: "pane", launch: { kind: "local" } },
        },
      ],
    });
    const id = (await store.listNamed())[0]!.id;
    made.savedWorkspaces.setWorkspaceAction("open");
    await made.savedWorkspaces.openNamedWorkspace(id);
    made.savedWorkspaces.setWorkspaceAction(undefined);
    await expect.element(view.getByText("Saved folder /gone no longer exists.")).toBeVisible();
    const field = view.getByRole("textbox", { name: "New folder" });
    await field.fill("/wrong");
    await view.getByRole("button", { name: "Open in this folder" }).click();
    await expect.element(view.getByText("Saved folder /wrong no longer exists.")).toBeVisible();
    await made.savedWorkspaces.saveNamedWorkspace("After failure");
    await field.fill("/fixed");
    await view.getByRole("button", { name: "Open in this folder" }).click();
    await vi.waitFor(() => expect(made.activeController()?.getStatus().kind).toBe("starting"));
    await made.savedWorkspaces.saveNamedWorkspace("Pending confirmation");
    confirm();
    await vi.waitFor(() => expect(made.activeController()?.getStatus().kind).toBe("running"));
    await vi.waitFor(() => expect(store.saved?.tabs[0]?.folder).toBe("/fixed"));
    expect((await store.loadNamed(id)).workspace.tabs[0]?.folder).toBe("/gone");
    expect(old.getStatus().kind).toBe("running");
    await made.savedWorkspaces.saveNamedWorkspace("Confirmed");
    await view.unmount();
    made.dispose();

    const reloaded = fakeWorkspace({ storage: sessionStorage });
    const names = await reloaded.listNamed();
    const copy = async (name: string) => {
      const item = names.find((entry) => entry.name === name)!;
      return (await reloaded.loadNamed(item.id)).workspace.tabs[0];
    };
    expect((await copy("Analysis"))?.folder).toBe("/gone");
    const unconfirmed = await Promise.all([copy("After failure"), copy("Pending confirmation")]);
    for (const snapshot of unconfirmed) {
      expect(snapshot).toMatchObject({
        folder: "/gone",
        tree: { launch: { folder: "/gone" } },
      });
    }
    expect(await copy("Confirmed")).toMatchObject({
      folder: "/fixed",
      tree: { launch: { folder: "/fixed" } },
    });
    expect((await reloaded.load()).workspace.tabs[0]?.folder).toBe("/fixed");
    sessionStorage.clear();
  });

  it("recovers a deleted local project folder after opening its named snapshot from the palette", async () => {
    const projects = fakeProjects({
      home: "/home",
      folders: [
        { host: null, path: "/deleted" },
        { host: null, path: "/replacement" },
      ],
    });
    const { added: project } = await projects.add({
      host: null,
      name: "Reports",
      path: "/deleted",
    });
    const store = fakeWorkspace();
    await store.saveNamed("Report review", {
      activeTab: "reports",
      tabs: [
        {
          id: "reports",
          title: "Report shell",
          hostId: null,
          projectId: project.id,
          folder: "/deleted",
          kind: "terminal",
          tree: { kind: "pane", launch: { kind: "local" } },
        },
      ],
    });
    const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
      if (spec.kind === "local" && spec.folder === "/deleted") {
        throw new SessionCommandError({
          code: "folder_unavailable",
          message: "The saved project folder no longer exists.",
        });
      }
      return fakeSessions.open(spec, size, events);
    });
    const app = shell(undefined, { ...fakeSessions, open }, undefined, projects);
    await app.projects.load();
    await app.savedWorkspaces.restoreWorkspace(store);
    const view = await render(<Root shell={app} />);
    app.setPaletteOpen(true);
    await view.getByRole("option", { name: /Open workspace/u }).click();
    await view.getByRole("button", { name: "Open", exact: true }).click();
    await expect
      .element(view.getByText("The saved project folder no longer exists."))
      .toBeVisible();
    expect(open.mock.lastCall?.[0]).toMatchObject({
      kind: "local",
      project: project.id,
      folder: "/deleted",
    });
    const recovery = view.getByRole("button", { name: "Choose another folder" });
    await expect.element(recovery).toBeVisible();
    await recovery.click();
    await expect
      .element(view.getByRole("dialog", { name: "Change path of Reports" }))
      .toBeVisible();
    await view.getByRole("textbox", { name: "Folder", exact: true }).fill("/replacement");
    await view.getByRole("button", { name: "Save", exact: true }).click();
    await vi.waitFor(() => expect(app.activeController()?.getStatus().kind).toBe("running"));
    expect(open.mock.lastCall?.[0]).toMatchObject({
      kind: "local",
      project: project.id,
      folder: "/replacement",
    });
    await vi.waitFor(() => expect(store.saved?.tabs[0]?.folder).toBe("/replacement"));
    expect(
      (await store.loadNamed((await store.listNamed())[0]!.id)).workspace.tabs[0]?.folder,
    ).toBe("/deleted");
  });

  it.each(["SSH", "local"])(
    "returns and splits a %s pane whose repair completed in the background",
    async (kind) => {
      const hosts = fakeHosts();
      const hostId = (await hosts.saveHost({ label: "Build", address: "reconnect.test" })).hosts[0]!
        .id;
      const store = fakeWorkspace();
      const launch =
        kind === "SSH"
          ? ({ kind: "host", hostId, transport: "plainSsh" } as const)
          : ({ kind: "local" } as const);
      await store.save({
        tabs: [
          {
            id: "repair",
            title: "Repair",
            hostId: kind === "SSH" ? hostId : null,
            projectId: kind === "SSH" ? "api" : "home",
            kind: "terminal",
            folder: "/gone",
            tree: { kind: "pane", launch },
          },
        ],
      });
      await store.saveNamed("Empty", { tabs: [] });
      let confirm!: () => void;
      const pending = new Promise<void>((resolve) => {
        confirm = resolve;
      });
      const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
        if (spec.kind === "local" || spec.kind === "host") {
          if (spec.folder === "/gone")
            throw new SessionCommandError({
              code: "folder_unavailable",
              message: "Folder disappeared",
            });
          if (spec.folder === "/fixed") await pending;
        }
        return fakeSessions.open(spec, size, events);
      });
      const app = shell(hosts, { ...fakeSessions, open });
      await app.savedWorkspaces.restoreWorkspace(store);
      const view = await render(<Root shell={app} />);
      const original = app.activeController()!;
      await view.getByRole("textbox", { name: "New folder" }).fill("/fixed");
      await view.getByRole("button", { name: "Open in this folder" }).click();
      await vi.waitFor(() => expect(open.mock.lastCall?.[0]).toMatchObject({ folder: "/fixed" }));
      app.savedWorkspaces.setWorkspaceAction("open");
      await app.savedWorkspaces.openNamedWorkspace((await store.listNamed())[0]!.id);
      app.savedWorkspaces.setWorkspaceAction(undefined);
      const retained = app.workspace
        .getRetainedTerminals()
        .find((entry) => entry.terminal === original)!;
      expect(retained.terminal.getStatus().kind).toBe("starting");
      confirm();
      await vi.waitFor(() => expect(original.getStatus().kind).toBe("running"));
      app.setPaletteOpen(true);
      await view.getByRole("option", { name: /Return to running terminal/u }).click();
      await view.getByRole("button", { name: new RegExp(retained.paneId, "u") }).click();
      expect(app.activeController()).toBe(original);
      expect(app.workspace.split("row").ok).toBe(true);
      await vi.waitFor(() => expect(app.activeController()?.getStatus().kind).toBe("running"));
      expect(open.mock.lastCall?.[0]).toMatchObject({ kind: launch.kind, folder: "/fixed" });
      expect(app.workspace.activeTab?.folder).toBe(kind === "local" ? "/fixed" : "/gone");
    },
  );

  it("returns a retained shell to a visible tab and closes that original process", async () => {
    const app = shell();
    const store = fakeWorkspace();
    await app.savedWorkspaces.restoreWorkspace(store);
    const screen = await render(<Root shell={app} />);
    const original = app.activeController()!;
    await vi.waitFor(() => expect(original.getStatus().kind).toBe("running"));
    await store.saveNamed("Empty", { tabs: [] });
    app.savedWorkspaces.setWorkspaceAction("open");
    await app.savedWorkspaces.openNamedWorkspace((await store.listNamed())[0]!.id);
    app.savedWorkspaces.setWorkspaceAction(undefined);
    const [retained] = app.workspace.getRetainedTerminals();
    expect(retained?.terminal).toBe(original);
    app.setPaletteOpen(true);
    await screen.getByRole("option", { name: /Return to running terminal/u }).click();
    await screen.getByRole("button", { name: new RegExp(retained!.paneId, "u") }).click();
    expect(app.activeController()).toBe(original);
    expect(app.workspace.getRetainedTerminals()).toHaveLength(0);
    const close = vi.spyOn(original, "dispose");
    app.workspace.closeTab(app.workspace.activeTab!.id);
    expect(close).toHaveBeenCalledOnce();
  });

  it("reuses a pending exclusive serial controller across repeated opens and rejects incompatible line settings", async () => {
    const store = fakeWorkspace();
    const port = {
      path: "/dev/ttyUSB0",
      baud: 9600,
      dataBits: 8,
      parity: "none",
      stopBits: 1,
      flow: "none",
    } as const;
    const serial = {
      tabs: [
        {
          id: "serial",
          projectId: "home",
          hostId: null,
          kind: "terminal" as const,
          title: "Cable",
          tree: { kind: "pane" as const, launch: { kind: "serial" as const, port } },
        },
      ],
    };
    await store.save(serial);
    await store.saveNamed("Cable", serial);
    let release!: () => void;
    const waiting = new Promise<void>((resolve) => {
      release = resolve;
    });
    const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
      if (spec.kind === "serial") await waiting;
      return fakeSessions.open(spec, size, events);
    });
    const app = shell(undefined, { ...fakeSessions, open });
    await app.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={app} />);
    const original = app.activeController()!;
    await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(1));
    const id = (await store.listNamed())[0]!.id;
    app.workspace.renamePane(app.workspace.activeTab!.focused, "Temporary name");
    app.savedWorkspaces.setWorkspaceAction("open");
    await app.savedWorkspaces.openNamedWorkspace(id);
    expect(app.activeController()).toBe(original);
    expect(app.workspace.paneName(app.workspace.activeTab!.focused)).toBeUndefined();
    release();
    await vi.waitFor(() => expect(original.getStatus().kind).toBe("running"));
    await app.savedWorkspaces.openNamedWorkspace(id);
    expect(app.activeController()).toBe(original);
    expect(app.workspace.getRetainedTerminals()).toHaveLength(0);
    expect(app.workspace.paneCount).toBe(1);
    expect(open).toHaveBeenCalledTimes(1);
    await store.saveNamed("Other settings", {
      tabs: [
        {
          ...serial.tabs[0]!,
          tree: { kind: "pane", launch: { kind: "serial", port: { ...port, baud: 115200 } } },
        },
      ],
    });
    const incompatible = (await store.listNamed()).find((item) => item.name === "Other settings")!;
    await expect(app.savedWorkspaces.openNamedWorkspace(incompatible.id)).rejects.toThrow(
      "different settings",
    );
    expect(app.activeController()).toBe(original);
  });

  it("returns to an inactive tab when its SSH prompt arrives during Open workspace", async () => {
    const hosts = fakeHosts();
    const host = (await hosts.saveHost({ label: "work", address: "reconnect.test" })).hosts[0]!.id;
    const store = fakeWorkspace();
    let ask!: () => void;
    const beforePrompt = new Promise<void>((resolve) => {
      ask = resolve;
    });
    const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
      if (spec.kind !== "runtime") return fakeSessions.open(spec, size, events);
      await beforePrompt;
      await events.onPrompt!({ kind: "password", endpoint: "me@work" });
      return fakeSessions.open({ kind: "local", project: "home" }, size, events);
    });
    const app = shell(hosts, { ...fakeSessions, open });
    await app.savedWorkspaces.restoreWorkspace(store);
    const view = await render(<Root shell={app} />);
    const localTab = app.workspace.activeTab!.id;
    await store.saveNamed("Local", {
      activeTab: "local",
      tabs: [
        {
          id: "local",
          title: "Local",
          kind: "terminal",
          hostId: null,
          projectId: "home",
          tree: { kind: "pane", launch: { kind: "local" } },
        },
      ],
    });
    app.tabs.connect({
      kind: "runtime",
      label: "work",
      hostId: host,
      key: { instance: "tmux:1:2", runtimeId: "$0" },
      witness: 11,
    });
    const tab = app.workspace.activeTab!;
    const terminal = app.activeController()!;
    await vi.waitFor(() =>
      expect(open.mock.calls.some(([spec]) => spec.kind === "runtime")).toBe(true),
    );
    app.tabs.showTab(localTab);
    const waiting = vi.spyOn(terminal, "waitForRuntimeOpen");
    app.savedWorkspaces.setWorkspaceAction("open");
    await view.getByRole("button", { name: "Open", exact: true }).click();
    await vi.waitFor(() => expect(waiting).toHaveBeenCalled());
    ask();
    await vi.waitFor(() => {
      expect(app.getState().workspaceAction).toBeUndefined();
      expect(app.workspace.activeTab?.id).toBe(tab.id);
      expect(app.activeController()?.getPrompt()?.kind).toBe("password");
    });
    expect(app.workspace.getSnapshot().tabs).toHaveLength(2);
    await expect.element(view.getByLabelText("Password", { exact: true })).toBeVisible();
  });

  it("waits for an opening runtime PTY, keeps the layout on close failure and waits for a successful retry", async () => {
    const hosts = fakeHosts();
    const host = (await hosts.saveHost({ label: "work", address: "reconnect.test" })).hosts[0]!.id;
    const store = fakeWorkspace();
    await store.save({
      tabs: [
        {
          id: "old",
          hostId: host,
          projectId: "project",
          kind: "terminal",
          title: "Old",
          tree: {
            kind: "pane",
            launch: {
              kind: "session",
              hostId: host,
              instance: "tmux:1:2",
              runtimeId: "$0",
              witness: 11,
            },
          },
        },
      ],
    });
    await store.saveNamed("New", {
      tabs: [
        {
          id: "new",
          hostId: null,
          projectId: "home",
          kind: "terminal",
          title: "New",
          tree: { kind: "pane", launch: { kind: "local" } },
        },
      ],
    });
    let allowOpening!: () => void;
    const opening = new Promise<void>((done) => {
      allowOpening = done;
    });
    let allowClose!: () => void;
    const closing = new Promise<void>((done) => {
      allowClose = done;
    });
    const close = vi
      .fn<() => Promise<void>>()
      .mockRejectedValueOnce(new Error("detach refused"))
      .mockImplementation(async () => closing);
    const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
      if (spec.kind !== "runtime") return fakeSessions.open(spec, size, events);
      await opening;
      const session = await fakeSessions.open({ kind: "local", project: "home" }, size, events);
      vi.spyOn(session, "close").mockImplementation(close);
      return session;
    });
    const app = shell(hosts, { ...fakeSessions, open });
    await app.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={app} />);
    await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(1));
    const old = app.activeController()!;
    const waiting = vi.spyOn(old, "waitForRuntimeOpen");
    app.savedWorkspaces.setWorkspaceAction("open");
    const id = (await store.listNamed())[0]!.id;
    const failed = app.savedWorkspaces.openNamedWorkspace(id).catch((error: unknown) => error);
    await vi.waitFor(() => expect(waiting).toHaveBeenCalled());
    expect(close).not.toHaveBeenCalled();
    allowOpening();
    expect(await failed).toEqual(new Error("Could not detach the current session: detach refused"));
    expect(app.activeController()).toBe(old);
    expect(open).toHaveBeenCalledTimes(1);
    const retry = app.savedWorkspaces.openNamedWorkspace(id);
    await vi.waitFor(() => expect(close).toHaveBeenCalledTimes(2));
    expect(app.activeController()).toBe(old);
    allowClose();
    await retry;
    await vi.waitFor(() => expect(app.activeController()?.getStatus().kind).toBe("running"));
    expect(app.activeController()).not.toBe(old);
    expect(open).toHaveBeenCalledTimes(2);
  });

  it("restores both device shares when the same tmux windows reattach, including after restart", async () => {
    fakeRuntimeControls.reset();
    const hosts = fakeHosts();
    const host = (await hosts.saveHost({ label: "work", address: "reconnect.test" })).hosts[0]!.id;
    const storage = sessionStorage;
    storage.clear();
    const store = fakeWorkspace({ storage });
    const start = async (client: WorkspacesClient) => {
      const app = shell(hosts, fakeSessions, fakeRuntimeClient);
      app.workspace.usePaneRatios(fakeLayout({ storage }), (message) => {
        throw new Error(message);
      });
      await app.savedWorkspaces.restoreWorkspace(client);
      await render(<Root shell={app} />);
      return app;
    };
    const first = await start(store);
    const key = { instance: fakeRuntimeControls.instance(host), runtimeId: "$0" };
    first.tabs.attachRuntimeSession(host, key, 1_700_000_100);
    await vi.waitFor(() => expect(widths(first)).toEqual([50, 50]));
    // The host always returns window zero first, regardless of the saved order.
    first.workspace.movePane("right");
    first.workspace.flipLayout();
    const tab = first.workspace.activeTab!;
    if (tab.root.kind !== "split") throw new Error("expected a split");
    const order = tab.root.children.map((child) => first.runtimeTabs.windowKey(child.id));
    expect(tab.root.direction).toBe("column");
    expect(tab.focused).toBe(tab.root.children[1]!.id);
    const resize = (width: number) =>
      first.workspace.resize(tab.id, tab.root.id, [width, 100 - width]);
    resize(37);
    first.workspace.setLayoutClass("phone");
    resize(72);
    const saving = first.savedWorkspaces.saveNamedWorkspace("Session");
    resize(81);
    await saving;
    const [named] = await store.listNamed();
    const saved = (await store.loadNamed(named!.id)).workspace.tabs.at(-1)!;
    expect(saved.tree).toMatchObject({
      kind: "pane",
      launch: { kind: "session", runtimeId: "$0" },
    });
    expect(Object.values(saved.windowRatios!)).toEqual(
      expect.arrayContaining([
        [37, 63],
        [72, 28],
      ]),
    );
    const reopen = async (app: Workbench) => {
      app.workspace.setLayoutClass("desktop");
      app.savedWorkspaces.setWorkspaceAction("open");
      expect(await app.savedWorkspaces.openNamedWorkspace(named!.id)).toBe(true);
      app.savedWorkspaces.setWorkspaceAction(undefined);
      await vi.waitFor(() => expect(widths(app)).toEqual([37, 63]));
      const restored = app.workspace.activeTab!;
      if (restored.root.kind !== "split") throw new Error("expected a restored split");
      expect(restored.root.direction).toBe("column");
      expect(restored.root.children.map((child) => app.runtimeTabs.windowKey(child.id))).toEqual(
        order,
      );
      expect(restored.focused).toBe(restored.root.children[1]!.id);
      app.workspace.setLayoutClass("phone");
      expect(widths(app)).toEqual([72, 28]);
      const session = app.runtimeTabs.focused();
      if (session?.kind !== "control") throw new Error("Expected a tmux client");
      return session.control;
    };
    await reopen(first);
    await store.close();
    first.dispose();
    const fresh = await start(fakeWorkspace({ storage }));
    await vi.waitFor(() => expect(widths(fresh)).toHaveLength(2));
    const next = await reopen(fresh);
    fakeRuntimeControls.vanish(next, 0);
    await fakeRuntimeClient.newWindow(next);
    fresh.savedWorkspaces.setWorkspaceAction("open");
    expect(await fresh.savedWorkspaces.openNamedWorkspace(named!.id)).toBe(true);
    await vi.waitFor(() => expect(widths(fresh)).toEqual([50, 50]));
    await fresh.workspace.drainPaneRatios();
    storage.clear();
  });

  it.each([
    ["same", 2, [37, 63], [72, 28]],
    ["changed", 1, [50, 50], [50, 50]],
  ] as const)(
    "saves an unopened tab while the same tmux session is inactive and reopens it with %s windows (#916)",
    async (windows, expected, desktop, phone) => {
      fakeRuntimeControls.reset();
      const hosts = fakeHosts();
      const host = (await hosts.saveHost({ label: "work", address: "reconnect.test" })).hosts[0]!
        .id;
      const store = fakeWorkspace();
      const received: [number, string][] = [];
      const app = shell(
        hosts,
        {
          ...fakeSessions,
          async open(spec, size, events) {
            const session = await fakeSessions.open(spec, size, events);
            const write = session.write.bind(session);
            vi.spyOn(session, "write").mockImplementation(async (data) => {
              await write(data);
              received.push([session.tmuxPane ?? 0, data]);
            });
            return session;
          },
        },
        fakeRuntimeClient,
      );
      const { workspace: ws, savedWorkspaces: saved } = app;
      ws.usePaneRatios(fakeLayout(), (message) => {
        throw new Error(message);
      });
      await saved.restoreWorkspace(store);
      await render(<Root shell={app} />);
      const local = ws.activeTab!;
      ws.renamePane(local.focused, "Build");
      const key = { instance: fakeRuntimeControls.instance(host), runtimeId: "$0" };
      app.tabs.attachRuntimeSession(host, key, 1_700_000_100);
      await vi.waitFor(() => expect(widths(app)).toEqual([50, 50]));
      const tab = ws.activeTab!;
      ws.resize(tab.id, tab.root.id, [37, 63]);
      ws.setLayoutClass("phone");
      ws.resize(tab.id, tab.root.id, [72, 28]);
      ws.setLayoutClass("desktop");
      ws.focusPane(paneIds(tab.root)[1]!);
      app.tabs.showTab(local.id);
      await saved.saveNamedWorkspace("A");
      const [a] = await store.listNamed();
      const original = await store.loadNamed(a!.id);
      const session = original.workspace.tabs[1]!;
      expect(session.tree).toMatchObject({ kind: "pane", launch: { kind: "session" } });
      const open = async (id: string) => {
        saved.setWorkspaceAction("open");
        expect(await saved.openNamedWorkspace(id)).toBe(true);
        saved.setWorkspaceAction(undefined);
        await vi.waitFor(() => expect(app.activeController()?.getStatus().kind).toBe("running"));
        expect(ws.paneName(ws.activeTab!.focused)).toBe("Build");
        expect(ws.getSnapshot().tabs[1]!.root.kind).toBe("pane");
        expect(attaches()).toEqual(["attach $0"]);
      };
      await open(a!.id);
      await saved.saveNamedWorkspace("B");
      const [, b] = await store.listNamed();
      const copy = await store.loadNamed(b!.id);
      expect(copy.workspace.tabs[1]!.windowRatios).toEqual(session.windowRatios);
      await open(b!.id);
      if (windows === "changed") {
        fakeRuntimeControls.add(host, {
          id: "$0",
          name: "work",
          witness: 1_700_000_100,
          windows: [
            { index: 0, name: "first", panes: 1 },
            { index: 7, name: "new", panes: 1 },
          ],
        });
      }
      app.tabs.showTab(ws.getSnapshot().tabs[1]!.id);
      await vi.waitFor(() => {
        expect(widths(app)).toEqual(desktop);
        expect(app.activeController()?.tmuxPane).toBe(expected);
        expect(app.activeController()?.getStatus().kind).toBe("running");
        expect(document.activeElement).toBe(app.activeController()?.terminal.textarea);
      });
      expect(attaches()).toEqual(["attach $0", "attach $0"]);
      await userEvent.keyboard("x");
      await userEvent.keyboard("{Enter}");
      await vi.waitFor(() =>
        expect(received).toEqual([
          [expected, "x"],
          [expected, "\r"],
        ]),
      );
      await vi.waitFor(() =>
        expect(app.activeController()?.screenSnapshot()).toContain("x: command not found"),
      );
      ws.setLayoutClass("phone");
      expect(widths(app)).toEqual(phone);
      ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, [61, 39]);
      await ws.drainPaneRatios();
      expect(await store.loadNamed(a!.id)).toEqual(original);
    },
  );

  it.each([
    ["attach", "saved", 2],
    ["attach", "local", 0],
    ["attach", "back to the first window", 1],
    ["digest", "saved", 2],
    ["digest", "local", 0],
    ["digest", "back to the first window", 1],
  ] as const)(
    "routes the first key to the selected pane after a delayed tmux %s (%s, #916)",
    async (phase, selection, expected) => {
      fakeRuntimeControls.reset();
      const hosts = fakeHosts();
      const host = (await hosts.saveHost({ label: "work", address: "reconnect.test" })).hosts[0]!
        .id;
      const store = fakeWorkspace();
      const received: [number, string][] = [];
      let release!: () => void;
      const hold = new Promise<void>((resolve) => {
        release = resolve;
      });
      let reopening = false;
      const app = shell(
        hosts,
        {
          ...fakeSessions,
          async open(spec, size, events) {
            if (
              reopening &&
              phase === "attach" &&
              spec.kind === "runtime" &&
              spec.control === undefined
            )
              await hold;
            const session = await fakeSessions.open(spec, size, events);
            const write = session.write.bind(session);
            vi.spyOn(session, "write").mockImplementation(async (data) => {
              // The fake host reports pane IDs 1 and 2. Zero is the local shell.
              await write(data);
              received.push([session.tmuxPane ?? 0, data]);
            });
            return session;
          },
        },
        fakeRuntimeClient,
      );
      const ws = app.workspace;
      ws.usePaneRatios(fakeLayout(), (message) => {
        throw new Error(message);
      });
      await app.savedWorkspaces.restoreWorkspace(store);
      const view = await render(<Root shell={app} />);
      ws.split("row", {
        kind: "runtime",
        hostId: host,
        label: "work",
        key: { instance: fakeRuntimeControls.instance(host), runtimeId: "$0" },
        witness: 1_700_000_100,
      });
      await vi.waitFor(() => expect(widths(app)).toHaveLength(3));
      const tab = ws.activeTab!;
      ws.resize(tab.id, tab.root.id, [20, 30, 50]);
      ws.focusPane(paneIds(tab.root)[2]!);
      await app.savedWorkspaces.saveNamedWorkspace("Mixed");
      reopening = true;
      const digest = crypto.subtle.digest.bind(crypto.subtle);
      const pending =
        phase === "digest"
          ? vi.spyOn(crypto.subtle, "digest").mockImplementationOnce(async (algorithm, data) => {
              const hash = await digest(algorithm, data);
              await hold;
              return hash;
            })
          : undefined;
      try {
        app.savedWorkspaces.setWorkspaceAction("open");
        await view.getByRole("dialog").getByRole("button", { name: "Open", exact: true }).click();
        await vi.waitFor(() => expect(app.getState().workspaceAction).toBeUndefined());
        // During verification the other window can already be live, but the
        // first one is still provisional. A dialog restoring focus isn't a choice.
        await vi.waitFor(() => {
          const ids = paneIds(ws.activeTab!.root);
          expect(ids).toHaveLength(pending ? 3 : 2);
          expect(ws.terminal(ids.at(-1)!)?.getStatus().kind).toBe(pending ? "running" : "starting");
        });
        const [local, primary] = paneIds(ws.activeTab!.root);
        expect(ws.activeTab!.focused).toBe(primary);
        expect(document.activeElement).toBe(ws.terminal(primary!)!.terminal.textarea);
        // The opening lock drops early keys. Never replay one on either window.
        await userEvent.keyboard("q");
        await userEvent.keyboard("{Enter}w{Enter}");
        expect(received).toEqual([]);
        expect(ws.terminal(primary!)!.inputLocked).toBe(true);
        const panes = view.getByTestId("terminal-host");
        if (selection !== "saved") await panes.nth(0).click();
        expect(ws.activeTab!.focused).toBe(selection === "saved" ? primary : local);
        if (selection === "back to the first window") await panes.nth(1).click();
        expect(ws.activeTab!.focused).toBe(selection === "local" ? local : primary);
      } finally {
        pending?.mockRestore();
        release();
      }
      await vi.waitFor(() => expect(widths(app)).toEqual([20, 30, 50]));
      expect(ws.activeTab!.focused).toBe(paneIds(ws.activeTab!.root)[expected]);
      expect(attaches()).toEqual(["attach $0", "attach $0"]);
      const chosen = ws.terminal(ws.activeTab!.focused)!;
      // Restoring the split can precede the second window's open reply.
      await vi.waitFor(() => expect(chosen.getStatus().kind).toBe("running"));
      expect(chosen.inputLocked).toBe(false);
      expect(document.activeElement).toBe(chosen.terminal.textarea);
      await userEvent.keyboard("x");
      await vi.waitFor(() => expect(received).toEqual([[expected, "x"]]));
      await userEvent.keyboard("{Enter}");
      await vi.waitFor(() =>
        expect(received).toEqual([
          [expected, "x"],
          [expected, "\r"],
        ]),
      );
      await vi.waitFor(() => expect(chosen.screenSnapshot()).toContain("x: command not found"));
      await userEvent.keyboard("y{Enter}");
      await vi.waitFor(() => expect(chosen.screenSnapshot()).toContain("y: command not found"));
      expect(received).toEqual([
        [expected, "x"],
        [expected, "\r"],
        [expected, "y"],
        [expected, "\r"],
      ]);
      await ws.drainPaneRatios();
    },
  );

  it.each([
    [1, 0, "desktop"],
    [0, 1, "desktop"],
    [1, 0, "phone"],
    [0, 1, "phone"],
    [0, 0, "desktop"],
    [0, 0, "phone"],
  ] as const)(
    "keeps focus from window %i to %i through a later %s resize-only copy (#916)",
    async (first, last, device) => {
      const { app, ws, pane, view, delayNext, release, openLatest, checkInput, desktop, phone } =
        await twoSessions("$1", "saved");
      const savePending = async (
        name: string,
        resume: () => void,
        choice: number | undefined,
        sizes?: number[],
      ) => {
        try {
          await openLatest();
          await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(2));
          expect(pane(2).getStatus().kind).toBe("starting");
          if (choice !== undefined) await view.getByTestId("terminal-host").nth(choice).click();
          if (sizes) {
            ws.setLayoutClass(device);
            ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, sizes);
          }
          await app.savedWorkspaces.saveNamedWorkspace(name);
        } finally {
          resume();
        }
        await vi.waitFor(() => {
          expect(pane(2).getStatus().kind).toBe("running");
          expect(app.activeController()?.tmuxPane).toBe((choice ?? last) + 1);
        });
        ws.setLayoutClass("desktop");
      };
      const final = [32, 41, 27];
      await savePending("First choice and resize", release, first, [25, 35, 40]);
      // Without a second choice the replaced resize carries the only selection.
      if (first !== last) await savePending("New choice", delayNext(), last);
      await savePending("Resize only", delayNext(), undefined, final);
      await openLatest();
      await vi.waitFor(() => expect(pane(2).getStatus().kind).toBe("running"));
      await checkInput(last + 1);
      expect(widths(app)).toEqual(device === "desktop" ? final : desktop);
      ws.setLayoutClass("phone");
      expect(widths(app)).toEqual(device === "phone" ? final : phone);
      const opens = first === last ? 4 : 5;
      expect(attaches().filter((a) => a === "attach $0")).toHaveLength(opens);
      expect(attaches().filter((a) => a === "attach $1")).toHaveLength(opens);
      await ws.drainPaneRatios();
    },
  );

  it.each([
    ["clicked", 1],
    ["untouched", 2],
  ] as const)(
    "reopens a copy of one %s placeholder on the chosen window (#916)",
    async (action, expected) => {
      const {
        app,
        ws,
        view,
        host,
        pane,
        delayNext,
        openLatest,
        checkAndClearInput: checkInput,
      } = await sessionWorkspace("$0", "saved");
      const key = { instance: fakeRuntimeControls.instance(host), runtimeId: "$0" };
      app.tabs.attachRuntimeSession(host, key, 1_700_000_100);
      await vi.waitFor(() => expect(pane(1).getStatus().kind).toBe("running"));
      const tab = ws.activeTab!;
      ws.resize(tab.id, tab.root.id, [37, 63]);
      ws.setLayoutClass("phone");
      ws.resize(tab.id, tab.root.id, [72, 28]);
      ws.setLayoutClass("desktop");
      ws.focusPane(paneIds(tab.root)[1]!);
      await app.savedWorkspaces.saveNamedWorkspace("Two windows");
      const release = delayNext();
      try {
        await openLatest();
        await vi.waitFor(() => expect(pane(0).getStatus().kind).toBe("starting"));
        expect(ws.activeTab!.root.kind).toBe("pane");
        if (action === "clicked") await view.getByTestId("terminal-host").click();
        await app.savedWorkspaces.saveNamedWorkspace("Before attach");
      } finally {
        release();
      }
      await vi.waitFor(() => {
        expect(widths(app)).toEqual([37, 63]);
        expect(app.activeController()?.tmuxPane).toBe(expected);
      });
      await checkInput(expected);
      await openLatest();
      await vi.waitFor(() => expect(widths(app)).toEqual([37, 63]));
      await checkInput(expected);
      ws.setLayoutClass("phone");
      expect(widths(app)).toEqual([72, 28]);
      ws.setLayoutClass("desktop");
      await app.savedWorkspaces.saveNamedWorkspace("After attach");
      await openLatest();
      await vi.waitFor(() => expect(widths(app)).toEqual([37, 63]));
      await checkInput(expected);
      ws.setLayoutClass("phone");
      expect(widths(app)).toEqual([72, 28]);
      expect(attaches()).toEqual(["attach $0", "attach $0", "attach $0", "attach $0"]);
      await ws.drainPaneRatios();
    },
  );

  it.each([
    ["untouched", 1, false],
    ["clicked", 1, false],
    ["clicked", 0, false],
    ["clicked", 1, true],
    ["reverse saved order", 0, false],
  ] as const)(
    "opens a fresh Workbench, saves the pending launch and reverses window replies (%s, saved A%i, reverse first %s, #916)",
    async (action, initial, reverseFirst) => {
      const first = await sessionWorkspace("$0", "saved");
      const key = { instance: fakeRuntimeControls.instance(first.host), runtimeId: "$0" };
      first.app.tabs.attachRuntimeSession(first.host, key, 1_700_000_100);
      await vi.waitFor(() => expect(first.pane(1).tmuxPane).toBe(2));
      const reversed = action === "reverse saved order";
      if (reversed) first.ws.movePane("right");
      const tab = first.ws.activeTab!;
      first.ws.resize(tab.id, tab.root.id, [37, 63]);
      first.ws.setLayoutClass("phone");
      first.ws.resize(tab.id, tab.root.id, [72, 28]);
      first.ws.focusPane(paneIds(tab.root)[reversed ? 1 : initial]!);
      await first.app.savedWorkspaces.saveNamedWorkspace("Original");
      const original = (await first.store.loadNamed((await first.store.listNamed())[0]!.id))
        .workspace;
      await first.ws.drainPaneRatios();
      await first.view.unmount();
      first.app.dispose();

      // Transfer the complete named document. This Workbench has never
      // attached the session and cannot rely on a previously seen client.
      const {
        app,
        ws,
        view,
        store,
        pane,
        delayNext,
        openLatest,
        writes,
        checkCommands,
        windows,
        reply,
      } = await sessionWorkspace("$0", "saved", first);
      await store.saveNamed("Original", original);
      reply(reverseFirst ? windows.toReversed() : windows);
      const release = delayNext();
      const save = async (name: string) => {
        await app.savedWorkspaces.saveNamedWorkspace(name);
        const id = (await store.listNamed()).at(-1)!.id;
        const copy = (await store.loadNamed(id)).workspace.tabs.at(-1)!;
        expect(copy.tree).toMatchObject({
          kind: "pane",
          launch: { kind: "session", runtimeId: "$0" },
        });
        expect(Object.values(copy.windowRatios!)).toEqual(
          expect.arrayContaining([
            [37, 63],
            [72, 28],
          ]),
        );
        return id;
      };
      let before: string;
      let again: string;
      try {
        await openLatest();
        await vi.waitFor(() => expect(pane(0).getStatus().kind).toBe("starting"));
        if (action !== "untouched") await view.getByTestId("terminal-host").click();
        expect(pane(0).inputLocked).toBe(true);
        await userEvent.keyboard("q");
        expect(writes).toEqual([]);
        before = await save("Before attach");
        again = await save("Still waiting");
      } finally {
        release();
      }
      const expected = action === "untouched" ? initial + 1 : reversed ? 2 : 1;
      const check = async (target: number, order = reversed ? [2, 1] : [1, 2], changed = false) => {
        await vi.waitFor(() => expect([pane(0).tmuxPane, pane(1).tmuxPane]).toEqual(order));
        await expectDisplayedOrder(app);
        await checkCommands(target, order.indexOf(target));
        expect(widths(app)).toEqual(changed ? [50, 50] : [37, 63]);
        ws.setLayoutClass("phone");
        expect(widths(app)).toEqual(changed ? [50, 50] : [72, 28]);
        ws.setLayoutClass("desktop");
      };
      await check(expected);
      const after = await save("After attach");
      reply(reverseFirst ? windows : windows.toReversed());
      await openLatest(before);
      await check(expected);
      await openLatest(again);
      await check(expected);
      await openLatest(after);
      await check(expected);
      const later = 3 - expected;
      await view
        .getByTestId("terminal-host")
        .nth((reversed ? [2, 1] : [1, 2]).indexOf(later))
        .click();
      const explicit = await save("Later choice");
      reply(windows);
      await openLatest(explicit);
      await check(later);
      reply([{ index: 7, name: "new", panes: 1, pane: 8 }, windows[1]!]);
      await openLatest(before);
      await check(8, [8, 2], true);
      expect(attaches()).toEqual(Array<string>(6).fill("attach $0"));
      await ws.drainPaneRatios();
    },
  );

  it.each([
    [2, "rows", "desktop"],
    [3, "rows", "desktop"],
    [3, "rows", "phone"],
    [4, "rows", "phone"],
    [3, "cols", "desktop"],
    [4, "cols", "phone"],
  ] as const)(
    "resizes a pending launch once across %i returning windows (%s, %s, #916)",
    async (count, layout, edited) => {
      const {
        app,
        ws,
        store,
        pane,
        reply,
        returning,
        delayNext,
        openLatest,
        checkOrder,
        checkCommands,
        writes,
      } = await expandedSession(count, layout);
      const tab = ws.activeTab!;
      const desktop = [...Array<number>(count).fill(30 / (count - 1)), 50];
      desktop[0] = 20;
      const phone = [...Array<number>(count).fill(72 / (count - 1)), 16];
      phone[0] = 12;
      ws.resize(tab.id, tab.root.id, desktop);
      ws.setLayoutClass("phone");
      ws.resize(tab.id, tab.root.id, phone);
      ws.setLayoutClass(edited);
      await app.savedWorkspaces.saveNamedWorkspace("Full");
      const latest = async () => (await store.listNamed()).at(-1)!.id;
      const release = delayNext("$0");
      try {
        await openLatest();
        await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(3));
        expect(pane(0).inputLocked).toBe(true);
        await userEvent.keyboard("q");
        expect(writes).toEqual([]);
        ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, [46, 54]);
        await app.savedWorkspaces.saveNamedWorkspace("Resized");
      } finally {
        release();
      }
      const pending = await latest();
      const copy = (await store.loadNamed(pending)).workspace.tabs.at(-1)!;
      expect(copy.tree).toMatchObject({
        children: [{ launch: { runtimeId: "$0" } }, { launch: { runtimeId: "$1" } }],
      });
      const vectors = (saved: typeof copy, device: string) =>
        Object.entries(saved.windowRatios!)
          .filter(([key]) => key.includes(":" + device + ":"))
          .map(([, sizes]) => sizes);
      expect(vectors(copy, edited)).toContainEqual([46, 54]);
      const division = [...Array<number>(count).fill(46 / count), 54];
      const expected = {
        desktop: edited === "desktop" ? division : desktop,
        phone: edited === "phone" ? division : phone,
      };
      const check = async () => {
        await checkOrder();
        await checkCommands(2, 1);
        for (const device of ["desktop", "phone"] as const) {
          ws.setLayoutClass(device);
          expect.soft(widths(app)).toEqual(expected[device].map((n) => expect.closeTo(n)));
        }
        ws.setLayoutClass("desktop");
      };
      await check();
      await app.savedWorkspaces.saveNamedWorkspace("Settled");
      const after = await latest();
      const settled = (await store.loadNamed(after)).workspace.tabs.at(-1)!;
      for (const device of ["desktop", "phone"] as const)
        expect
          .soft(vectors(settled, device))
          .toContainEqual(expected[device].map((n) => expect.closeTo(n)));
      const reopen = async (last: string) => {
        const resume = delayNext(last);
        try {
          await openLatest(pending);
          await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(last === "$0" ? 3 : 2));
        } finally {
          resume();
        }
        await check();
      };
      reply(returning.toReversed());
      await reopen("$0");
      reply(returning);
      await reopen("$1");
      await openLatest(after);
      await check();
      for (const id of ["$0", "$1"])
        expect(attaches().filter((command) => command === "attach " + id)).toHaveLength(5);
      await ws.drainPaneRatios();
    },
  );

  it.each([
    [3, "rows", "desktop"],
    [4, "cols", "phone"],
  ] as const)(
    "keeps a nested drag after a pending flip reorders %i windows (%s, %s, #916)",
    async (count, layout, edited) => {
      const {
        app,
        ws,
        pane,
        reply,
        returning,
        view,
        delayNext,
        openLatest,
        checkOrder,
        checkCommands,
        writes,
        store,
      } = await expandedSession(count, layout);
      await app.savedWorkspaces.saveNamedWorkspace("Original");
      const releaseA = delayNext("$0");
      const releaseB = delayNext();
      const inner = () => {
        let node = ws.activeTab!.root;
        while (node.kind === "split") {
          const child = node.children.find((c) => c.kind === "split");
          if (!child) return node;
          node = child;
        }
        throw new Error("Expected a nested split");
      };
      try {
        reply(returning.toReversed());
        await openLatest();
        await view.getByTestId("terminal-host").nth(0).click();
        ws.flipLayout();
        releaseA();
        await vi.waitFor(() => expect(pane(count - 1).tmuxPane).toBe(1));
        expect(pane(count).getStatus().kind).toBe("starting");
        await userEvent.keyboard("q");
        expect(writes).toEqual([]);
        ws.setLayoutClass(edited);
        ws.resize(ws.activeTab!.id, inner().id, [35, 65]);
        await app.savedWorkspaces.saveNamedWorkspace("Inner drag");
      } finally {
        releaseA();
        releaseB();
      }
      const check = async () => {
        await checkOrder();
        await checkCommands(1, 0);
        for (const device of ["desktop", "phone"] as const) {
          ws.setLayoutClass(device);
          expect.soft(inner().sizes).toEqual(device === edited ? [35, 65] : [50, 50]);
        }
        ws.setLayoutClass("desktop");
      };
      const saved = async () => {
        const id = (await store.listNamed()).at(-1)!.id;
        const tab = (await store.loadNamed(id)).workspace.tabs.at(-1)!;
        const vectors = Object.entries(tab.windowRatios!).filter(([key]) =>
          key.includes(":" + edited + ":"),
        );
        expect(vectors.map(([, sizes]) => sizes)).toContainEqual([35, 65]);
        return id;
      };
      const pending = await saved();
      await check();
      await app.savedWorkspaces.saveNamedWorkspace("After attachment");
      const settled = await saved();
      const reopen = async (last: string) => {
        const release = delayNext(last);
        try {
          await openLatest(pending);
          await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(last === "$0" ? 3 : 2));
        } finally {
          release();
        }
        await check();
      };
      reply(returning);
      await reopen("$1");
      reply(returning.toReversed());
      await reopen("$0");
      await openLatest(settled);
      await check();
      // A later transform can replace the collapsed tree. The earlier
      // drag still belongs to the split created as that tree expanded.
      const resumeA = delayNext("$0");
      const resumeB = delayNext();
      try {
        await openLatest(pending);
        await view.getByTestId("terminal-host").nth(0).click();
        ws.flipLayout();
        resumeA();
        await vi.waitFor(() => expect(pane(count - 1).tmuxPane).toBe(1));
        await app.savedWorkspaces.saveNamedWorkspace("Another flip");
      } finally {
        resumeA();
        resumeB();
      }
      const repeated = await saved();
      await check();
      reply(returning);
      await openLatest(repeated);
      await check();
      for (const id of ["$0", "$1"])
        expect(attaches().filter((command) => command === "attach " + id)).toHaveLength(7);
      await ws.drainPaneRatios();
    },
  );

  it.each([
    [1, false, "flip before A"],
    [0, true, "flip before A"],
    [1, true, "flip before A"],
    [1, false, "flip before A desktop drag"],
    [0, true, "flip before A phone drag"],
    [1, false, "flip"],
    [1, true, "flip"],
    [0, false, "flip"],
    [0, true, "flip"],
    [1, false, "move"],
    [0, true, "move"],
    [1, false, "no change"],
    [1, false, "reselect"],
    [1, false, "untouched"],
    [1, false, "save click first"],
    [1, true, "swap and flip"],
    [0, false, "flip twice"],
    [1, false, "desktop drag"],
    [0, true, "phone drag"],
    [1, false, "malformed later tree"],
    [1, false, "reopen click"],
    [0, true, "reopen click"],
    [1, false, "reopen click with B ready"],
  ] as const)(
    "keeps a pending click on previously moved A%i across another save (reverse %s, %s, #916)",
    async (first, reverse, action) => {
      const early = action.startsWith("flip before A");
      const initial = first ? "initial first" : "inverse first";
      const stacked = first ? "stacked first" : "stacked inverse first";
      const source = await twoSessions("$1", early ? stacked : initial);
      const moved = first + 1;
      const other = 3 - moved;
      // Start with the opposite order in the complete layout. The only
      // record of this Move comes from a Save while B is still opening.
      try {
        if (!first) source.reply(source.windows.toReversed());
        await source.openLatest();
        await vi.waitFor(() => expect(source.pane(1).tmuxPane).toBe(moved));
        expect(source.pane(2).getStatus().kind).toBe("starting");
        await source.view.getByTestId("terminal-host").nth(1).click();
        source.ws.movePane("left");
        source.ws.renameTab(source.ws.activeTab!.id, "Release");
        source.ws.renamePane(paneIds(source.ws.activeTab!.root)[2]!, "Peer");
        await source.app.savedWorkspaces.saveNamedWorkspace("Moved");
      } finally {
        source.release();
      }
      await vi.waitFor(() => expect(source.pane(2).tmuxPane).toBe(3));
      await source.checkInput(moved);
      const original = (await source.store.loadNamed((await source.store.listNamed()).at(-1)!.id))
        .workspace;
      await source.ws.drainPaneRatios();
      await source.view.unmount();
      source.app.dispose();

      const {
        app,
        ws,
        store,
        view,
        pane,
        delayNext,
        openLatest,
        writes,
        checkCommands,
        reopenWithPeerLast,
        reply,
        windows,
      } = await sessionWorkspace("$1", "saved", source);
      const ratios = original.tabs.at(-1)!.windowRatios!;
      if (action === "malformed later tree") {
        const hash = Object.keys(ratios)
          .find((key) => key.includes(":[["))!
          .split(":")[0];
        ratios[`${hash}:[[1],1,[],2,["row",1,1,0]]:desktop:0`] = [40, 60];
      }
      await store.saveNamed("Moved", original);
      reply(reverse ? windows.toReversed() : windows);
      const copied = action.startsWith("reopen click");
      const named = action !== "reopen click with B ready";
      const drag = early ? [25, 35, 40] : [32, 41, 27];
      const resolvedDrag = early && reverse !== Boolean(first) ? [35, 25, 40] : drag;
      const desktop = action.endsWith("desktop drag") ? resolvedDrag : source.desktop;
      const phone = action.endsWith("phone drag") ? resolvedDrag : source.phone;
      const save = async (name: string, pending: boolean) => {
        await app.savedWorkspaces.saveNamedWorkspace(name);
        const id = (await store.listNamed()).at(-1)!.id;
        const { workspace } = await store.loadNamed(id);
        const tab = workspace.tabs.at(-1)!;
        expect(tab.title).toBe("Release");
        expect(tab.tree).toMatchObject({
          children: [
            { launch: { runtimeId: "$0" } },
            { launch: { runtimeId: "$1" }, ...(pending && named ? { name: "Peer" } : {}) },
          ],
        });
        const records = Object.entries(tab.windowRatios!);
        expect(records.length).toBeLessThanOrEqual(30);
        for (const [device, sizes] of [
          ["desktop", desktop],
          ["phone", phone],
        ] as const)
          expect(
            records.filter(([key]) => key.includes(":" + device + ":")).map(([, vector]) => vector),
          ).toContainEqual(pending && sizes === resolvedDrag ? drag : sizes);
        // Native stores can return map keys in a different order.
        if (pending) {
          tab.windowRatios = Object.fromEntries(records.toReversed());
          await store.saveNamed("Shuffled", workspace);
          return (await store.listNamed()).at(-1)!.id;
        }
        return id;
      };
      const target = action === "reselect" ? other : moved;
      const swapping = action === "move" || action === "swap and flip";
      const flipped = !["no change", "move", "flip twice"].includes(action);
      const swapped = early || action === "no change" ? first === 1 : reverse !== swapping;
      const order = swapped ? [2, 1, 3] : [1, 2, 3];
      const prior = {
        order: [moved, other, 3],
        direction: early ? "column" : "row",
        desktop: (early ? [200 / 7, 500 / 7] : source.desktop).map((size) => expect.closeTo(size)),
        phone: (early ? [300 / 7, 400 / 7] : source.phone).map((size) => expect.closeTo(size)),
        target: moved,
      };
      const result = {
        order,
        direction: !early && flipped ? "column" : "row",
        desktop,
        phone,
        target,
      };
      const check = async (layout = result, hasName = named) => {
        await vi.waitFor(() =>
          expect([0, 1, 2].map((i) => pane(i).tmuxPane)).toEqual(layout.order),
        );
        await checkCommands(layout.target, layout.order.indexOf(layout.target));
        await expectDisplayedOrder(app);
        expect(ws.activeTab!.name).toBe("Release");
        // A control window's explicit name stays live. Only the pending
        // launch carries it in a named copy.
        expect(ws.paneName(paneIds(ws.activeTab!.root)[2]!)).toBe(hasName ? "Peer" : undefined);
        for (const device of ["desktop", "phone"] as const) {
          ws.setLayoutClass(device);
          expect.soft(ws.activeTab!.root).toMatchObject({
            direction: layout.direction,
            sizes: layout[device],
            ...(early && layout === prior
              ? {
                  children: [{ direction: "row", sizes: [50, 50] }, { kind: "pane" }],
                }
              : {}),
          });
        }
        ws.setLayoutClass("desktop");
      };
      const savePendingClick = async () => {
        const resumeA = delayNext("$0");
        const resumeB = action === "reopen click" ? delayNext() : undefined;
        try {
          await openLatest();
          await vi.waitFor(() => expect(pane(0).getStatus().kind).toBe("starting"));
          await vi.waitFor(() =>
            expect(pane(1).getStatus().kind).toBe(resumeB ? "starting" : "running"),
          );
          await view.getByTestId("terminal-host").nth(0).click();
          await app.savedWorkspaces.saveNamedWorkspace("Click only");
        } finally {
          resumeA();
          resumeB?.();
        }
        await check(prior, true);
      };
      if (copied) await savePendingClick();
      const releaseA = delayNext("$0");
      const releaseB = delayNext();
      let pending: string;
      try {
        await openLatest();
        await vi.waitFor(() => expect(pane(1).getStatus().kind).toBe("starting"));
        if (!copied && action !== "untouched")
          await view.getByTestId("terminal-host").nth(0).click();
        if (action === "save click first")
          await app.savedWorkspaces.saveNamedWorkspace("Both pending");
        if (early) ws.flipLayout();
        releaseA();
        await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(reverse ? 1 : 2));
        expect(pane(2).getStatus().kind).toBe("starting");
        await userEvent.keyboard("q");
        expect(writes).toEqual([]);
        if (swapping) ws.movePane("right");
        if (flipped && !early) ws.flipLayout();
        if (action === "flip twice") {
          ws.flipLayout();
          ws.flipLayout();
        }
        if (action.endsWith(" drag")) {
          ws.setLayoutClass(action.endsWith("phone drag") ? "phone" : "desktop");
          ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, drag);
          ws.setLayoutClass("desktop");
        }
        if (action === "reselect")
          await view.getByTestId("terminal-host").nth(order.indexOf(target)).click();
        pending = await save("Before B", true);
      } finally {
        releaseA();
        releaseB();
      }
      await check();
      const after = await save("After B", false);
      const clickPending = async (last: string) => {
        const resumeA = delayNext("$0");
        const resumeB = delayNext();
        try {
          await openLatest(pending);
          await view.getByTestId("terminal-host").nth(0).click();
          await userEvent.keyboard("q");
          expect(writes).toEqual([]);
          if (last === "$0") resumeB();
          else resumeA();
          await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(last === "$0" ? 3 : 2));
        } finally {
          resumeA();
          resumeB();
        }
      };
      const reopen = async (last: string) => {
        reply(last === "$0" ? windows.toReversed() : windows);
        if (early) await clickPending(last);
        else await reopenWithPeerLast(last, pending);
        await check();
      };
      await reopen("$0");
      await reopen("$1");
      if (early) {
        await openLatest(pending);
        await check();
      }
      await openLatest(after);
      await check(result, false);
      await openLatest((await store.listNamed())[0]!.id);
      await check(prior, true);
      for (const id of ["$0", "$1"])
        expect(attaches().filter((command) => command === "attach " + id)).toHaveLength(
          copied || early ? 6 : 5,
        );
      const checkFallback = async () => {
        if (first)
          fakeRuntimeControls.add(source.host, {
            ...source.other,
            windows: [{ index: 7, name: "new", panes: 1, pane: 4 }],
          });
        else fakeRuntimeControls.end(source.host, "$1");
        await openLatest(pending);
        await vi.waitFor(() => expect(pane(2).getStatus().kind).not.toBe("starting"));
        await checkCommands(1, 0);
        expect(pane(2).tmuxPane).toBe(first ? 4 : undefined);
        expect(widths(app)).toEqual(fallbackShares(early ? 10 : 5, 50));
        ws.setLayoutClass("phone");
        expect(widths(app)).toEqual(fallbackShares(early ? 6 : 3, 16));
      };
      if (action === "move" || action === "flip before A") await checkFallback();
      await ws.drainPaneRatios();
    },
  );

  it("binds the launch against the most recent layout that showed its windows (#916)", async () => {
    const { app, ws, pane, openLatest, view, delayNext, release, host, checkCommands } =
      await twoSessions("$1", "initial first");
    const third = {
      id: "$2",
      name: "third",
      witness: 1_700_000_102,
      windows: [{ index: 0, name: "third", panes: 1, pane: 4 }],
    };
    fakeRuntimeControls.add(host, third);
    ws.focusPane(paneIds(ws.activeTab!.root)[2]!);
    ws.split("row", {
      kind: "runtime",
      hostId: host,
      label: "work",
      key: { instance: fakeRuntimeControls.instance(host), runtimeId: third.id },
      witness: third.witness,
    });
    await vi.waitFor(() => expect(pane(3).tmuxPane).toBe(4));
    ws.focusPane(paneIds(ws.activeTab!.root)[0]!);
    const resize = (device: "desktop" | "phone", sizes: number[]) => {
      ws.setLayoutClass(device);
      ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, sizes);
    };
    resize("phone", [12, 36, 48, 4]);
    resize("desktop", [20, 30, 40, 10]);
    await app.savedWorkspaces.saveNamedWorkspace("Three sessions");
    const check = async (target: number, moved = false) => {
      const order = moved ? [2, 1, 3, 4] : [1, 2, 3, 4];
      await vi.waitFor(() => expect([0, 1, 2, 3].map((i) => pane(i).tmuxPane)).toEqual(order));
      await checkCommands(target, order.indexOf(target));
      await expectDisplayedOrder(app);
      expect(widths(app)).toEqual([20, 30, 40, 10]);
      ws.setLayoutClass("phone");
      expect(widths(app)).toEqual([12, 36, 48, 4]);
      ws.setLayoutClass("desktop");
    };
    const saveWhileWaiting = async (step: "Move" | "Flip with B ready" | "Click while waiting") => {
      const resumeA = step === "Click while waiting" ? delayNext("$0") : undefined;
      const resumeB = step === "Move" ? release : resumeA && delayNext("$1");
      const resumeC = delayNext("$2");
      try {
        await openLatest();
        if (resumeA) {
          await view.getByTestId("terminal-host").nth(0).click();
          resumeA();
        }
        await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(2));
        await vi.waitFor(() =>
          expect(pane(2).getStatus().kind).toBe(resumeB ? "starting" : "running"),
        );
        if (step === "Move") {
          await view.getByTestId("terminal-host").nth(1).click();
          ws.movePane("left");
        } else ws.flipLayout();
        await app.savedWorkspaces.saveNamedWorkspace(step);
      } finally {
        resumeA?.();
        resumeB?.();
        resumeC();
      }
      await check(resumeA ? 1 : 2, step === "Move");
    };
    await saveWhileWaiting("Move");
    await saveWhileWaiting("Flip with B ready");
    await saveWhileWaiting("Click while waiting");
    await openLatest();
    await check(1);
    for (const id of ["$0", "$1", "$2"])
      expect(attaches().filter((command) => command === "attach " + id)).toHaveLength(5);
    await ws.drainPaneRatios();
  });

  it.each(["keep launch", "choose visible window", "move after click"])(
    "clicks A with both sessions pending, saves again while B waits and reopens (%s, #916)",
    async (action) => {
      const {
        app,
        ws,
        store,
        view,
        windows,
        reply,
        pane,
        release,
        delayNext,
        openLatest,
        checkAndClearInput,
        writes,
        phone,
      } = await twoSessions("$1", "saved");
      const releaseA = delayNext("$0");
      const sizes = [32, 41, 27];
      const choose = action === "choose visible window";
      const move = action === "move after click";
      reply(move ? windows : windows.toReversed());
      try {
        await openLatest();
        await vi.waitFor(() => expect(pane(1).getStatus().kind).toBe("starting"));
        await view.getByTestId("terminal-host").nth(0).click();
        await app.savedWorkspaces.saveNamedWorkspace("Neither session attached");
        releaseA();
        await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(move ? 2 : 1));
        expect(pane(2).getStatus().kind).toBe("starting");
        expect(pane(0).inputLocked).toBe(true);
        await userEvent.keyboard("q");
        expect(writes).toEqual([]);
        ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, sizes);
        await app.savedWorkspaces.saveNamedWorkspace("Only A attached");
        if (move) ws.movePane("right");
        if (choose) await view.getByTestId("terminal-host").nth(0).click();
        await app.savedWorkspaces.saveNamedWorkspace("Last choice");
      } finally {
        releaseA();
        release();
      }
      // Restoring A0 on the left carries its own drag share. A deliberate
      // Move instead swaps the panes in their existing slots.
      const check = async (target: number, desktop: number[], swapped = false) => {
        const order = swapped ? [2, 1, 3] : [1, 2, 3];
        await vi.waitFor(() => expect([0, 1, 2].map((i) => pane(i).tmuxPane)).toEqual(order));
        await checkAndClearInput(target);
        await expectDisplayedOrder(app);
        expect(widths(app)).toEqual(desktop);
        ws.setLayoutClass("phone");
        expect(widths(app)).toEqual(phone);
        ws.setLayoutClass("desktop");
      };
      const restored = move ? sizes : [41, 32, 27];
      await check(choose ? 2 : 1, restored, move);
      const [, neither, partial, last] = await store.listNamed();
      // The native store does not preserve insertion order. Exercise the
      // same save with its tree before its focus record.
      const { workspace } = await store.loadNamed(last!.id);
      const tab = workspace.tabs.at(-1)!;
      tab.windowRatios = Object.fromEntries(Object.entries(tab.windowRatios!).toReversed());
      await store.saveNamed("Reordered records", workspace);
      reply(move ? windows.toReversed() : windows);
      await openLatest();
      await check(choose ? 2 : 1, restored, move);
      await openLatest(partial!.id);
      await check(1, restored);
      reply(windows.toReversed());
      await openLatest(neither!.id);
      await check(1, [20, 30, 50]);
      expect(attaches().toSorted()).toEqual([
        ...Array<string>(5).fill("attach $0"),
        ...Array<string>(5).fill("attach $1"),
      ]);
      await ws.drainPaneRatios();
    },
  );

  it.each([
    ["live", "move"],
    ["before", "move"],
    ["after", "move"],
    ["before", "reselect"],
    ["before", "multiple moves"],
    ["before", "resize first"],
    ["before", "resize last"],
    ["before", "flip"],
    ["before", "arrange"],
    ["before", "missing peer"],
  ] as const)(
    "keeps the same local receiver across attachment (%s, %s) (#916)",
    async (save, action) => {
      const { app, ws, store, view, pane, host, writes, delayNext, openLatest } =
        await sessionWorkspace("$0", action === "missing peer" ? "failed" : "saved");
      const local = { kind: "local", project: "home", folder: "/work" } as const;
      ws.openTemplate(
        {
          kind: "split",
          direction: "row",
          sizes: [50, 25, 25],
          children: [
            {
              kind: "pane",
              spec: {
                kind: "runtime",
                hostId: host,
                label: "work",
                key: { instance: fakeRuntimeControls.instance(host), runtimeId: "$0" },
                witness: 1_700_000_100,
              },
            },
            { kind: "pane", name: "Shell", spec: local },
            { kind: "pane", name: "Build", spec: local },
          ],
        },
        HOME_TERMINAL,
        { focusedPaneIndex: 2 },
      );
      await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(2));
      const original = ws.activeTab!;
      ws.resize(original.id, original.root.id, [20, 30, 21, 29]);
      ws.setLayoutClass("phone");
      ws.resize(original.id, original.root.id, [12, 24, 28, 36]);
      ws.setLayoutClass("desktop");
      await app.savedWorkspaces.saveNamedWorkspace("Same folder");
      const release = delayNext();
      const sessions = new Set<number>();
      const buildSession = () => {
        const ids = paneIds(ws.activeTab!.root);
        const locals = ["Shell", "Build"].map(
          (name) => ws.terminal(ids.find((id) => ws.paneName(id) === name)!)!.sessionId!,
        );
        for (const id of locals) {
          expect(id).toBeDefined();
          expect(sessions.has(id)).toBe(false);
          sessions.add(id);
        }
        return locals[1]!;
      };
      buildSession();
      let build: number;
      const resize = () => ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, [40, 25, 35]);
      try {
        await openLatest();
        await vi.waitFor(() => expect(pane(2).getStatus().kind).toBe("running"));
        expect(pane(0).getStatus().kind).toBe("starting");
        build = buildSession();
        if (action === "reselect") await view.getByTestId("terminal-host").nth(2).click();
        if (action === "resize first") resize();
        ws.movePane("left");
        if (action === "multiple moves") {
          ws.movePane("right");
          ws.movePane("left");
        }
        if (action === "resize last") resize();
        if (action === "flip") ws.flipLayout();
        if (action === "arrange") ws.arrange("rows");
        if (save === "before") await app.savedWorkspaces.saveNamedWorkspace("Pending");
        await vi.waitFor(() => expect(document.activeElement).toBe(pane(1).terminal.textarea));
        await userEvent.keyboard("x");
        await vi.waitFor(() => expect(writes).toEqual([[build, "x"]]));
      } finally {
        release();
      }
      const check = async (live: boolean) => {
        const missing = action === "missing peer";
        await vi.waitFor(() => {
          expect(pane(1).tmuxPane).toBe(missing ? undefined : 2);
          expect(pane(0).getStatus().kind).toBe(missing ? "failed" : "running");
          expect(document.activeElement).toBe(app.activeController()?.terminal.textarea);
        });
        const expected = live ? build : buildSession();
        await userEvent.keyboard(live ? "{Enter}y{Enter}" : "x{Enter}y{Enter}");
        await vi.waitFor(() => expect(writes).toHaveLength(4));
        expect.soft(writes).toEqual(["x", "\r", "y", "\r"].map((key) => [expected, key]));
        writes.length = 0;
        expect.soft(ws.paneName(ws.activeTab!.focused)).toBe("Build");
        expect(paneIds(ws.activeTab!.root).map((id) => ws.paneName(id))).toEqual([
          undefined,
          ...(missing ? [] : [undefined]),
          "Build",
          "Shell",
        ]);
        await expectDisplayedOrder(app);
        const equal = [100 / 3, 100 / 3, 100 / 3];
        const collapsed = action === "flip" || missing;
        const collapsedDesktop = [20, 21, 29].map((n) => expect.closeTo((n * 100) / 70));
        const collapsedPhone = [12, 28, 36].map((n) => expect.closeTo((n * 100) / 76));
        const desktop = collapsed
          ? collapsedDesktop
          : action.startsWith("resize")
            ? [20, 20, 25, 35]
            : [20, 30, 21, 29];
        const phone = collapsed ? collapsedPhone : [12, 24, 28, 36];
        expect.soft(widths(app)).toEqual(action === "arrange" ? equal : desktop);
        ws.setLayoutClass("phone");
        expect.soft(widths(app)).toEqual(action === "arrange" ? equal : phone);
        ws.setLayoutClass("desktop");
      };
      await check(true);
      if (save === "after") await app.savedWorkspaces.saveNamedWorkspace("Settled");
      const latest = (await store.listNamed()).at(-1)!;
      const copy = await store.loadNamed(latest.id);
      const names = save === "live" ? ["Shell", "Build"] : ["Build", "Shell"];
      expect(copy.workspace.tabs.at(-1)!.tree).toMatchObject({
        focusedChild: save === "live" ? 2 : 1,
        children: [
          { launch: { kind: "session" } },
          ...names.map((name) => ({ name, launch: { kind: "local", folder: "/work" } })),
        ],
      });
      if (save !== "live") {
        app.savedWorkspaces.setWorkspaceAction("open");
        const dialog = view.getByRole("dialog", { name: "Open workspace" });
        await dialog.getByRole("button", { name: "Workspace", exact: true }).click();
        await page.getByRole("option", { name: latest.name, exact: true }).click();
        await dialog.getByRole("button", { name: "Open", exact: true }).click();
        await check(false);
      }
      expect(attaches()).toEqual(Array<string>(save === "live" ? 2 : 3).fill("attach $0"));
      await ws.drainPaneRatios();
    },
  );

  it.each([
    ["$0", "move"],
    ["$1", "move"],
    ["$1", "resize"],
    ["$0", "resize first"],
    ["$1", "changed peer"],
  ] as const)(
    "keeps both device shares when a pane crosses stacked groups, %s last, %s (#916)",
    async (delayed, action) => {
      const {
        app,
        ws,
        store,
        host,
        other,
        pane,
        view,
        release,
        openLatest,
        checkAndClearInput,
        reopenWithPeerLast,
      } = await twoSessions("$1", "stacked");
      const outer = [expect.closeTo(200 / 7), expect.closeTo(500 / 7)];
      const desktop = action.startsWith("resize") ? [36, 64] : outer;
      const phone = [expect.closeTo(300 / 7), expect.closeTo(400 / 7)];
      const check = async (changed = false) => {
        await checkAndClearInput(changed ? 1 : 2);
        expect([0, 1, 2].map((i) => pane(i).tmuxPane)).toEqual(changed ? [1, 2, 4] : [1, 3, 2]);
        await expectDisplayedOrder(app);
        for (const device of ["desktop", "phone"] as const) {
          ws.setLayoutClass(device);
          expect.soft(ws.activeTab!.root).toMatchObject(
            changed
              ? { direction: "row", sizes: [25, 25, 50] }
              : {
                  direction: "column",
                  sizes: device === "desktop" ? desktop : phone,
                  children: [{ direction: "row", sizes: [50, 50] }, { kind: "pane" }],
                },
          );
        }
        ws.setLayoutClass("desktop");
      };
      try {
        await openLatest();
        await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(2));
        await view.getByTestId("terminal-host").nth(1).click();
        if (action === "resize first") ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, [36, 64]);
        ws.movePane("down");
        expect(pane(1).getStatus().kind).toBe("starting");
        if (action === "resize") ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, [36, 64]);
        await app.savedWorkspaces.saveNamedWorkspace("Across groups");
        const copy = await store.loadNamed((await store.listNamed()).at(-1)!.id);
        const tab = copy.workspace.tabs.at(-1)!;
        // Deduplication drops the bottom A1 pane. Only the A0/B row survives.
        expect(tab.tree).toMatchObject({
          direction: "row",
          children: [{ launch: { runtimeId: "$0" } }, { launch: { runtimeId: "$1" } }],
        });
        const records = Object.entries(tab.windowRatios!);
        expect.soft(records.find(([key]) => key.endsWith(":desktop:1"))?.[1]).toEqual(desktop);
        expect.soft(records.find(([key]) => key.endsWith(":phone:1"))?.[1]).toEqual(phone);
      } finally {
        release();
      }
      await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(3));
      await check();
      const changed = action === "changed peer";
      if (changed)
        fakeRuntimeControls.add(host, {
          ...other,
          windows: [{ index: 7, name: "new", panes: 1, pane: 4 }],
        });
      await reopenWithPeerLast(delayed);
      await check(changed);
      expect(attaches().toSorted()).toEqual([
        "attach $0",
        "attach $0",
        "attach $0",
        "attach $1",
        "attach $1",
        "attach $1",
      ]);
      await ws.drainPaneRatios();
    },
  );

  it.each([
    ["$0", "move only"],
    ["$1", "move only"],
    ["$0", "resize"],
    ["$1", "resize"],
    ["$1", "unrelated split"],
  ] as const)(
    "retains both stacked shares after an inner move with %s last, %s (#916)",
    async (delayed, action) => {
      const {
        app,
        ws,
        store,
        pane,
        view,
        release,
        openLatest,
        checkAndClearInput,
        reopenWithPeerLast,
      } = await twoSessions("$1", "stacked");
      const resize = action === "resize";
      const desktop = [expect.closeTo(200 / 7), expect.closeTo(500 / 7)];
      const phone = [expect.closeTo(300 / 7), expect.closeTo(400 / 7)];
      const inner = resize ? [35, 65] : [50, 50];
      const checkLayout = async () => {
        await checkAndClearInput(2);
        expect([0, 1, 2].map((i) => pane(i).tmuxPane)).toEqual([2, 1, 3]);
        for (const device of ["desktop", "phone"] as const) {
          ws.setLayoutClass(device);
          expect.soft(ws.activeTab!.root).toMatchObject({
            direction: "column",
            sizes: device === "desktop" ? desktop : phone,
            children: [
              { direction: "row", sizes: device === "desktop" ? inner : [50, 50] },
              { kind: "pane" },
            ],
          });
        }
        ws.setLayoutClass("desktop");
      };
      try {
        if (action === "unrelated split") {
          // A saved A1/B row occupies the same split index as the new A1/A0
          // row. Neither device's A1/B sizes belong to that new row.
          const { workspace } = await store.loadNamed((await store.listNamed())[0]!.id);
          const ratios = workspace.tabs.at(-1)!.windowRatios!;
          const hash = Object.keys(ratios)[0]!.split(":")[0];
          const key = `${hash}:[1,["column",0,["row",1,2]]]`;
          for (const old of Object.keys(ratios)) delete ratios[old];
          ratios[`${key}:desktop:0`] = [63, 37];
          ratios[`${key}:phone:0`] = [71, 29];
          ratios[`${key}:desktop:1`] = [200 / 7, 500 / 7];
          ratios[`${key}:phone:1`] = [300 / 7, 400 / 7];
          await store.saveNamed("Different group", workspace);
        }
        await openLatest();
        await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(2));
        await view.getByTestId("terminal-host").nth(1).click();
        ws.movePane("left");
        const tab = ws.activeTab!;
        if (tab.root.kind !== "split") throw new Error("Expected stacked sessions");
        if (resize) ws.resize(tab.id, tab.root.children[0]!.id, inner);
        expect(pane(2).getStatus().kind).toBe("starting");
        await app.savedWorkspaces.saveNamedWorkspace("Inner move");
        const copy = await store.loadNamed((await store.listNamed()).at(-1)!.id);
        expect(copy.workspace.tabs.at(-1)!.tree).toMatchObject({
          direction: "column",
          desktopSizes: desktop,
          phoneSizes: phone,
        });
      } finally {
        release();
      }
      await vi.waitFor(() => expect(pane(2).tmuxPane).toBe(3));
      await checkLayout();
      await reopenWithPeerLast(delayed);
      await checkLayout();
      await app.savedWorkspaces.saveNamedWorkspace("Settled move");
      await openLatest();
      await vi.waitFor(() => expect(pane(2).tmuxPane).toBe(3));
      await checkLayout();
      expect(attaches()).toHaveLength(8);
      await ws.drainPaneRatios();
    },
  );

  it.each([
    ["flip", "$0"],
    ["flip", "$1"],
    ["arrange", "$1"],
    ["move", "$0"],
    ["resize", "$1"],
    ["flip after desktop drags", "$1"],
    ["flip after phone drags", "$0"],
  ] as const)(
    "keeps provisional input locked after %s without a pane choice, %s last (#916)",
    async (action, delayed) => {
      const {
        app,
        ws,
        pane,
        received,
        release,
        openLatest,
        checkInput,
        reopenWithPeerLast,
        desktop,
        phone,
      } = await twoSessions("$1", action.startsWith("flip after") ? "stacked" : "saved");
      const sizes = [25, 35, 40];
      const equal = [100 / 3, 100 / 3, 100 / 3];
      const collapsed = [21, 39, 40].map((n) => expect.closeTo(n));
      const expectedDesktop = action === "flip after desktop drags" ? collapsed : desktop;
      const expectedPhone = action === "flip after phone drags" ? collapsed : phone;
      const checkLayout = () => {
        expect([0, 1, 2].map((i) => pane(i).tmuxPane)).toEqual(
          action === "move" ? [2, 1, 3] : [1, 2, 3],
        );
        expect(ws.activeTab!.root).toMatchObject({
          direction: action.startsWith("flip") || action === "arrange" ? "column" : "row",
          sizes: action === "arrange" ? equal : action === "resize" ? sizes : expectedDesktop,
        });
        ws.setLayoutClass("phone");
        expect(widths(app)).toEqual(action === "arrange" ? equal : expectedPhone);
        ws.setLayoutClass("desktop");
      };
      try {
        await openLatest();
        await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(2));
        expect(pane(2).getStatus().kind).toBe("starting");
        if (action.startsWith("flip after")) {
          const tab = ws.activeTab!;
          if (tab.root.kind !== "split") throw new Error("Expected stacked sessions");
          if (action === "flip after phone drags") ws.setLayoutClass("phone");
          ws.resize(tab.id, tab.root.id, [60, 40]);
          ws.resize(tab.id, tab.root.children[0]!.id, [35, 65]);
          ws.setLayoutClass("desktop");
        }
        if (action.startsWith("flip")) ws.flipLayout();
        if (action === "arrange") ws.arrange("rows");
        if (action === "move") ws.movePane("right");
        if (action === "resize") ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, sizes);
        await app.savedWorkspaces.saveNamedWorkspace("Layout only");
        await vi.waitFor(() =>
          expect(document.activeElement).toBe(app.activeController()?.terminal.textarea),
        );
        await userEvent.keyboard("x");
        expect.soft(app.activeController()?.inputLocked).toBe(true);
        expect.soft(received).toEqual([]);
      } finally {
        release();
      }
      await vi.waitFor(() => {
        expect(pane(2).tmuxPane).toBe(3);
        expect(app.activeController()?.inputLocked).toBe(false);
        expect(document.activeElement).toBe(app.activeController()?.terminal.textarea);
      });
      await userEvent.keyboard("{Enter}");
      await vi.waitFor(() => expect(received.at(-1)?.[1]).toBe("\r"));
      expect.soft(received).toEqual([[2, "\r"]]);
      received.length = 0;
      checkLayout();
      await reopenWithPeerLast(delayed);
      await checkInput(2);
      checkLayout();
      await ws.drainPaneRatios();
    },
  );

  it.each([
    ["$0", "malformed"],
    ["$1", "malformed"],
    ["$1", "clean"],
    ["$0", "repeated flip"],
    ["$1", "repeated flip"],
  ] as const)(
    "preserves a pending choice across resize with %s last, %s (#916)",
    async (delayed, variant) => {
      const {
        app,
        ws,
        store,
        view,
        pane,
        release,
        delayNext,
        openLatest,
        reopenWithPeerLast,
        checkAndClearInput,
        phone,
      } = await twoSessions("$1", "initial first");
      const saveResize = async (resume: () => void, choose: boolean, sizes: number[]) => {
        try {
          await openLatest();
          await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(2));
          expect(pane(2).getStatus().kind).toBe("starting");
          if (choose) await view.getByTestId("terminal-host").nth(1).click();
          if (variant === "repeated flip") ws.flipLayout();
          ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, sizes);
          await app.savedWorkspaces.saveNamedWorkspace(choose ? "Choice" : "Resize only");
        } finally {
          resume();
        }
        await vi.waitFor(() => expect(pane(2).tmuxPane).toBe(3));
        await checkAndClearInput(2);
        expect(widths(app)).toEqual(sizes);
      };
      await saveResize(release, true, [25, 35, 40]);
      if (variant === "malformed") {
        const { workspace } = await store.loadNamed((await store.listNamed()).at(-1)!.id);
        const ratios = workspace.tabs.at(-1)!.windowRatios!;
        const hash = Object.keys(ratios)
          .find((key) => key.includes(":[["))!
          .split(":")[0];
        ratios[`${hash}:[[1],1,[],2,["row",1,1,0]]:desktop:0`] = [40, 60];
        await store.saveNamed("Bad tree", workspace);
      }
      const final = [32, 41, 27];
      await saveResize(delayNext(), false, final);
      await reopenWithPeerLast(delayed);
      await checkAndClearInput(2);
      expect(ws.activeTab!.root).toMatchObject({
        direction: variant === "repeated flip" ? "column" : "row",
      });
      expect(widths(app)).toEqual(final);
      ws.setLayoutClass("phone");
      expect(widths(app)).toEqual(phone);
      await ws.drainPaneRatios();
    },
  );

  it.each([
    ["move", "$0", "stacked first"],
    ["move", "$1", "stacked first"],
    ["flip", "$0", "stacked pairs"],
    ["flip", "$1", "stacked pairs"],
    ["flip then drag", "$1", "stacked pairs"],
    ["flip then phone drag", "$0", "stacked pairs"],
    ["flip", "$0", "side by side pairs"],
    ["flip", "$1", "side by side pairs"],
    ["flip then drag", "$1", "side by side pairs"],
    ["flip then phone drag", "$0", "side by side pairs"],
    ["swap and flip", "$1", "side by side pairs"],
    ["flip twice", "$0", "side by side pairs"],
    ["flip and reverse replies", "$0", "side by side pairs"],
    ["flip and reverse replies", "$1", "side by side pairs"],
    ["flip before reversed peer", "$1", "side by side pairs"],
    ["flip", "$0", "uneven pairs"],
  ] as const)(
    "keeps the live receiver and shares across pending copies after %s with %s last (%s, #916)",
    async (action, last, layout) => {
      const moving = action === "move";
      const {
        app,
        ws,
        store,
        pane,
        view,
        writes,
        received,
        release,
        delayNext,
        openLatest,
        checkAndClearInput,
        host,
        other,
        desktop: originalDesktop,
        phone: originalPhone,
      } = await twoSessions("$1", layout);
      const swapped = action === "swap and flip";
      const twice = action === "flip twice";
      const order = moving ? [3, 2, 1] : swapped ? [2, 1, 3, 4] : [1, 2, 3, 4];
      // A0 and B0 survive the original save. On expansion A divides
      // its share between two siblings, while B stays a single group.
      const outer = (original: number[]) => {
        if (twice) return original;
        const a = (100 * original[0]!) / (original[0]! + original[2]!);
        return moving ? [a, 100 - a] : [a / 2, a / 2, 100 - a];
      };
      const desktop = action === "flip then drag" ? [21, 39, 40] : outer(originalDesktop);
      const phone = action === "flip then phone drag" ? [18, 27, 55] : outer(originalPhone);
      const latest = async () => (await store.listNamed()).at(-1)!.id;
      const openFirst = async () => {
        await openLatest();
        await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(2));
        expect(pane(2).getStatus().kind).toBe("starting");
      };
      const saveChoice = async () => {
        // This choice is in the prior copy only. The next Open initially
        // focuses A0, the single retained launch for the two A windows.
        try {
          await openFirst();
          await view.getByTestId("terminal-host").nth(1).click();
          await app.savedWorkspaces.saveNamedWorkspace("A1 chosen");
        } finally {
          release();
        }
        await vi.waitFor(() => expect(pane(2).tmuxPane).toBe(3));
        await checkAndClearInput(2);
        writes.length = 0;
        return delayNext();
      };
      const resume = moving ? await saveChoice() : release;
      try {
        await openFirst();
        if (action === "flip before reversed peer")
          fakeRuntimeControls.add(host, { ...other, windows: other.windows.toReversed() });
        if (swapped) ws.movePane("right");
        if (twice) ws.flipLayout();
        if (moving) ws.movePane("down");
        else ws.flipLayout();
        if (action === "flip then drag")
          ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, desktop);
        if (action === "flip then phone drag") {
          ws.setLayoutClass("phone");
          ws.resize(ws.activeTab!.id, ws.activeTab!.root.id, phone);
          ws.setLayoutClass("desktop");
        }
        await app.savedWorkspaces.saveNamedWorkspace("Before attachment");
        await vi.waitFor(() =>
          expect(document.activeElement).toBe(app.activeController()?.terminal.textarea),
        );
        expect(app.activeController()?.inputLocked).toBe(true);
        await userEvent.keyboard("x");
        expect(writes).toEqual([]);
      } finally {
        resume();
      }
      const sessions = new Set<number>();
      const check = async (live: boolean) => {
        await vi.waitFor(() => {
          expect(order.map((_, i) => pane(i).tmuxPane)).toEqual(order);
          expect(app.activeController()?.inputLocked).toBe(false);
          expect(document.activeElement).toBe(app.activeController()?.terminal.textarea);
        });
        const target = pane(order.indexOf(2)).sessionId!;
        expect(target).toBeDefined();
        expect(sessions.has(target)).toBe(false);
        sessions.add(target);
        await userEvent.keyboard(live ? "{Enter}y{Enter}" : "x{Enter}y{Enter}");
        const keys = live ? ["\r", "y", "\r"] : ["x", "\r", "y", "\r"];
        await vi.waitFor(() => expect(writes).toHaveLength(keys.length));
        expect.soft(writes).toEqual(keys.map((key) => [target, key]));
        expect.soft(received).toEqual(keys.map((key) => [2, key]));
        writes.length = 0;
        received.length = 0;
        await expectDisplayedOrder(app);
        for (const device of ["desktop", "phone"] as const) {
          ws.setLayoutClass(device);
          const pair = { direction: "row", sizes: [50, 50] };
          expect.soft(ws.activeTab!.root).toMatchObject({
            direction: twice ? "row" : "column",
            sizes: (device === "desktop" ? desktop : phone).map((n) => expect.closeTo(n)),
            children: twice
              ? order.map(() => ({ kind: "pane" }))
              : moving
                ? [pair, { kind: "pane" }]
                : [{ kind: "pane" }, { kind: "pane" }, pair],
          });
        }
        ws.setLayoutClass("desktop");
      };
      await check(true);
      const before = await latest();
      await app.savedWorkspaces.saveNamedWorkspace("After attachment");
      const after = await latest();
      const reopen = async (id: string) => {
        const tab = (await store.loadNamed(id)).workspace.tabs.at(-1)!;
        const entries = Object.entries(tab.windowRatios!);
        expect(entries.length).toBeLessThanOrEqual(30);
        for (const [key, sizes] of entries) {
          expect(key).toMatch(
            /^[a-f0-9]{64}:[\d[\]",rowclumn]{2,256}:(desktop|phone):([0-9]|1[0-4])$/u,
          );
          expect(sizes.reduce<number>((sum, n) => sum + (n ?? 0), 0)).toBeCloseTo(100);
        }
        for (const [device, sizes] of [
          ["desktop", desktop],
          ["phone", phone],
        ] as const) {
          const vectors = entries
            .filter(([key]) => key.includes(":" + device + ":"))
            .map(([, values]) => values);
          expect.soft(vectors).toContainEqual(sizes.map((n) => expect.closeTo(n)));
        }
        expect(tab.tree).toMatchObject({
          children: (moving ? ["$1", "$0"] : ["$0", "$1"]).map((runtimeId) => ({
            launch: { kind: "session", runtimeId },
          })),
        });
        const releasePeer = delayNext(last);
        try {
          await openLatest(id);
          await vi.waitFor(() => {
            const ids = paneIds(ws.activeTab!.root);
            const ready = last === "$0" ? 3 : 2;
            expect(ids.some((p) => ws.terminal(p)?.tmuxPane === ready)).toBe(true);
            expect(ids.some((p) => ws.terminal(p)?.getStatus().kind === "starting")).toBe(true);
          });
        } finally {
          releasePeer();
        }
        await check(false);
      };
      if (action === "flip and reverse replies") {
        fakeRuntimeControls.add(host, { ...other, windows: other.windows.toReversed() });
      }
      await reopen(before);
      await reopen(after);
      for (const id of ["$0", "$1"]) {
        expect(attaches().filter((command) => command === "attach " + id)).toHaveLength(
          moving ? 5 : 4,
        );
      }
      const moveAgain = async () => {
        // The launch order was B/A in the pending copy. Move A back ahead
        // of B on another Open, still without choosing a terminal.
        const finish = delayNext("$1");
        try {
          await openLatest(before);
          await vi.waitFor(() => expect(pane(2).tmuxPane).toBe(2));
          ws.movePane("left");
          expect(pane(1).getStatus().kind).toBe("starting");
          expect(app.activeController()?.inputLocked).toBe(true);
          await app.savedWorkspaces.saveNamedWorkspace("Moved again");
        } finally {
          finish();
        }
        await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(3));
        await checkAndClearInput(2);
        await expectDisplayedOrder(app);
        const again = await latest();
        await openLatest(again);
        await vi.waitFor(() => expect([0, 1, 2].map((i) => pane(i).tmuxPane)).toEqual([1, 3, 2]));
        await checkAndClearInput(2);
        await expectDisplayedOrder(app);
        // Changing the peer invalidates the full projection, including
        // the earlier A1 choice. Use the retained A launch for both keys.
        fakeRuntimeControls.add(host, {
          ...other,
          windows: [{ index: 7, name: "new", panes: 1, pane: 4 }],
        });
        await openLatest(again);
        await vi.waitFor(() => expect([0, 1, 2].map((i) => pane(i).tmuxPane)).toEqual([1, 2, 4]));
        await checkAndClearInput(1);
        await userEvent.keyboard("y{Enter}");
        await vi.waitFor(() =>
          expect(received).toEqual([
            [1, "y"],
            [1, "\r"],
          ]),
        );
        expect(attaches()).toHaveLength(16);
      };
      if (moving) await moveAgain();
      await ws.drainPaneRatios();
    },
  );

  it("keeps a move made during the full digest when the peer attaches (#916)", async () => {
    const { app, ws, pane, release, view, openLatest, checkInput, desktop, phone } =
      await twoSessions("$1", "saved");
    let finish!: () => void;
    const hold = new Promise<void>((resolve) => {
      finish = resolve;
    });
    await openLatest();
    await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(2));
    await view.getByTestId("terminal-host").nth(1).click();
    const digest = crypto.subtle.digest.bind(crypto.subtle);
    const pending = vi
      .spyOn(crypto.subtle, "digest")
      .mockImplementationOnce(async (algorithm, data) => {
        const hash = await digest(algorithm, data);
        await hold;
        return hash;
      });
    try {
      release();
      await vi.waitFor(() => expect(pending).toHaveBeenCalled());
      ws.movePane("left");
      await app.savedWorkspaces.saveNamedWorkspace("During verification");
    } finally {
      pending.mockRestore();
      finish();
    }
    await vi.waitFor(() => expect(pane(2).tmuxPane).toBe(3));
    const live = widths(app);
    await openLatest();
    await vi.waitFor(() => expect(pane(2).tmuxPane).toBe(3));
    await checkInput(2);
    expect([0, 1, 2].map((i) => pane(i).tmuxPane)).toEqual([2, 1, 3]);
    expect(live).toEqual(desktop);
    expect(widths(app)).toEqual(desktop);
    ws.setLayoutClass("phone");
    expect(widths(app)).toEqual(phone);
    await ws.drainPaneRatios();
  });

  it("refuses an incomplete window set after a new split and allows retry after attach (#916)", async () => {
    const { app, ws, pane, release, view, openLatest, checkInput, store } = await twoSessions(
      "$1",
      "saved",
    );
    const save = () => app.savedWorkspaces.saveNamedWorkspace("With local pane");
    try {
      await openLatest();
      await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(2));
      expect(ws.split("row", { kind: "local", project: "home" }).ok).toBe(true);
      await view.getByTestId("terminal-host").nth(2).click();
      expect(pane(3).getStatus().kind).toBe("starting");
      await expect(save()).rejects.toThrow(/save again after the sessions finish opening/iu);
      expect(await store.listNamed()).toHaveLength(1);
    } finally {
      release();
    }
    await vi.waitFor(() => expect(pane(3).tmuxPane).toBe(3));
    await save();
    await openLatest();
    await vi.waitFor(() => expect(pane(3).tmuxPane).toBe(3));
    await checkInput(2);
    expect([0, 1, 2, 3].map((i) => pane(i).tmuxPane)).toEqual([1, undefined, 2, 3]);
    expect(attaches()).toHaveLength(6);
    await ws.drainPaneRatios();
  });

  it.each([
    ["move and resize", "$0"],
    ["move and resize", "$1"],
    ["move only", "$0"],
    ["move after resize", "$1"],
    ["move with a replaced peer", "$0"],
    ["move with reversed windows", "$1"],
    ["resize only", "$1"],
    ["outer resize", "$0"],
    ["outer resize", "$1"],
    ["stack", "$1"],
    ["flip", "$0"],
    ["stale order", "$0"],
  ] as const)(
    "preserves %s before a peer attaches with %s last on reopen (#916)",
    async (action, delayed) => {
      const stacked = action === "outer resize";
      const moved = action.startsWith("move");
      const stale = action === "stale order";
      const {
        app,
        ws,
        view,
        store,
        pane,
        release,
        delayNext,
        openLatest,
        checkInput,
        desktop,
        phone,
        host,
        other,
      } = await twoSessions("$1", stacked ? "stacked" : "saved");
      const order = () => [0, 1, 2].map((i) => pane(i).tmuxPane);
      const expected = moved ? [2, 1, 3] : [1, 2, 3];
      const ready = () => vi.waitFor(() => expect(order().every(Boolean)).toBe(true));
      const saving = app.savedWorkspaces;
      const edited = stale ? [32, 41, 27] : [25, 35, 40];
      const arranged = action === "stack";
      const changed = action === "move with a replaced peer";
      const dragFirst = action === "move after resize";
      try {
        if (stale) {
          const { workspace } = await store.loadNamed((await store.listNamed())[0]!.id);
          const ratios = workspace.tabs.at(-1)!.windowRatios!;
          const hash = Object.keys(ratios)[0]!.split(":")[0];
          const shape = JSON.stringify([[], 2, [[0], [1], [3]], Number.MAX_SAFE_INTEGER]);
          ratios[`${hash}:${shape}:desktop:0`] = [25, 35, 40];
          await store.saveNamed("Stale edit", workspace);
        }
        await openLatest();
        await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(2));
        expect(pane(2).getStatus().kind).toBe("starting");
        await view
          .getByTestId("terminal-host")
          .nth(stale ? 0 : 1)
          .click();
        if (moved && !dragFirst) ws.movePane("left");
        if (arranged) ws.arrange("rows");
        if (action === "flip") ws.flipLayout();
        const tab = ws.activeTab!;
        if (action !== "move only") ws.resize(tab.id, tab.root.id, stacked ? [60, 40] : edited);
        if (dragFirst) ws.movePane("left");
        expect(order().slice(0, 2)).toEqual(expected.slice(0, 2));
        await saving.saveNamedWorkspace("Pending changes");
      } finally {
        release();
      }
      await ready();
      const live = { order: order(), sizes: widths(app), focus: app.activeController()?.tmuxPane };
      if (changed)
        fakeRuntimeControls.add(host, {
          ...other,
          windows: [{ index: 7, name: "new", panes: 1, pane: 4 }],
        });
      if (action === "move with reversed windows")
        fakeRuntimeControls.add(host, {
          id: "$0",
          name: "work",
          witness: 1_700_000_100,
          windows: [
            { index: 1, name: "second", panes: 1, pane: 2 },
            { index: 0, name: "first", panes: 1, pane: 1 },
          ],
        });
      const resume = delayNext(delayed);
      try {
        await openLatest();
        await vi.waitFor(() =>
          expect(pane(1).tmuxPane).toBe(
            changed ? 4 : delayed === "$0" ? 3 : action === "move with reversed windows" ? 1 : 2,
          ),
        );
      } finally {
        resume();
      }
      await ready();
      await checkInput(stale || changed ? 1 : 2);
      const sizes = stacked ? [30, 30, 40] : action === "move only" ? desktop : edited;
      expect(live).toEqual({ order: expected, sizes, focus: stale ? 1 : 2 });
      expect(order()).toEqual(changed ? [1, 2, 4] : expected);
      const direction = stacked || arranged || action === "flip" ? "column" : "row";
      const axis = direction === "column" ? "top" : "left";
      await vi.waitFor(() => {
        const displayed = [
          ...document.querySelectorAll<HTMLElement>("section[data-pane-id]:not([inert])"),
        ]
          .toSorted((a, b) => a.getBoundingClientRect()[axis] - b.getBoundingClientRect()[axis])
          .map((element) => ws.terminal(element.dataset["paneId"]!)?.tmuxPane);
        expect(displayed).toEqual(order());
      });
      expect(ws.activeTab!.root).toMatchObject({
        direction,
        sizes: changed ? fallbackShares(25, 40) : sizes,
      });
      ws.setLayoutClass("phone");
      expect(widths(app)).toEqual(
        changed ? fallbackShares(6, 16) : arranged ? [100 / 3, 100 / 3, 100 / 3] : phone,
      );
      expect(attaches().filter((a) => a === "attach $0")).toHaveLength(3);
      expect(attaches().filter((a) => a === "attach $1")).toHaveLength(3);
      await ws.drainPaneRatios();
    },
  );

  it.each([
    ["duplicate", [[0], [0], [2]], 2],
    ["empty", [[0], [], [2]], 2],
    ["out-of-range", [[0], [1], [3]], 2],
    ["valid", [[0], [1], [2]], 3],
  ] as const)(
    "checks %s pane ranks before applying pending focus (#916)",
    async (_, groups, expected) => {
      const { app, ws, store, release, openLatest, checkInput, desktop, phone } = await twoSessions(
        "$1",
        "saved",
      );
      release();
      const { workspace } = await store.loadNamed((await store.listNamed())[0]!.id);
      const ratios = workspace.tabs.at(-1)!.windowRatios!;
      // A previously saved combined record chooses B and resizes the row.
      const hash = Object.keys(ratios)[0]!.split(":")[0];
      const edited = [25, 35, 40];
      ratios[`${hash}:${JSON.stringify([[], 2, groups, 1])}:desktop:0`] = edited;
      await store.saveNamed("With pending edit", workspace);
      await openLatest();
      await checkInput(expected);
      expect(widths(app)).toEqual(expected === 3 ? edited : desktop);
      ws.setLayoutClass("phone");
      expect(widths(app)).toEqual(phone);
      await ws.drainPaneRatios();
    },
  );

  it.each([
    ["$1", "saved", "none", 2],
    ["$1", "first", "none", 1],
    ["$1", "second", "none", 2],
    ["$1", "saved", "desktop", 2],
    ["$1", "first", "phone", 1],
    ["$0", "other session", "none", 3],
    ["$0", "saved", "desktop", 2],
    ["$1", "replacement", "desktop", 1],
    ["$1", "reordered", "desktop", 2],
    ["$1", "saved", "before failure", 2],
    ["$1", "second", "before failure", 2],
    ["$1", "resized", "before failure", 2],
  ] as const)(
    "reopens a copy saved during delayed tmux %s (%s, %s, #916)",
    async (delayed, selection, resize, expected) => {
      const missing = resize === "before failure";
      const {
        app,
        ws,
        store,
        view,
        pane,
        received,
        release,
        host,
        other,
        desktop,
        phone,
        checkInput,
      } = await twoSessions(delayed, selection, missing);
      const { savedWorkspaces: saved } = app;
      const [first] = await store.listNamed();
      const original = await store.loadNamed(first!.id);
      const open = async (id: string) => {
        saved.setWorkspaceAction("open");
        expect(await saved.openNamedWorkspace(id)).toBe(true);
        saved.setWorkspaceAction(undefined);
      };
      const collapsed = delayed === "$0";
      const changed = selection === "replacement";
      const sizes = collapsed ? [46, 54] : missing ? [32, 41, 27] : [25, 35, 40];
      const edited = resize === "desktop" || resize === "phone" || selection === "resized";
      try {
        await open(first!.id);
        await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(collapsed ? 3 : 2));
        if (selection !== "saved" && selection !== "resized")
          await view
            .getByTestId("terminal-host")
            .nth(selection === "first" ? 0 : 1)
            .click();
        const tab = ws.activeTab!;
        if (edited) {
          ws.setLayoutClass(resize === "phone" ? "phone" : "desktop");
          ws.resize(tab.id, tab.root.id, sizes);
        }
        const saving = saved.saveNamedWorkspace("While waiting");
        ws.focusPane(paneIds(tab.root)[0]!);
        ws.resize(tab.id, tab.root.id, collapsed ? [60, 40] : [15, 25, 60]);
        await saving;
      } finally {
        release();
      }
      await vi.waitFor(() => expect(pane(2).getStatus().kind).toBe("running"));
      const [, copy] = await store.listNamed();
      const tree = (await store.loadNamed(copy!.id)).workspace.tabs.at(-1)!.tree;
      if (tree.kind !== "split") throw new Error("Expected one launch per session");
      expect(tree.children).toMatchObject([
        { kind: "pane", launch: { kind: "session", runtimeId: "$0" } },
        { kind: "pane", launch: { kind: "session", runtimeId: "$1" } },
      ]);
      expect(tree.focusedChild ?? 0).toBe(expected === 3 ? 1 : 0);
      if (changed)
        fakeRuntimeControls.add(host, {
          ...other,
          windows: [{ index: 7, name: "new", panes: 1, pane: 4 }],
        });
      if (selection === "reordered")
        fakeRuntimeControls.add(host, {
          id: "$0",
          name: "work",
          witness: 1_700_000_100,
          windows: [
            { index: 1, name: "second", panes: 1, pane: 2 },
            { index: 0, name: "first", panes: 1, pane: 1 },
          ],
        });
      ws.setLayoutClass("desktop");
      await open(copy!.id);
      await vi.waitFor(() => expect(pane(2).getStatus().kind).toBe("running"));
      await checkInput(expected);
      const restored = collapsed ? [23, 23, 54] : sizes;
      expect(widths(app)).toEqual(
        changed ? fallbackShares(25, 40) : edited && resize !== "phone" ? restored : desktop,
      );
      ws.setLayoutClass("phone");
      expect(widths(app)).toEqual(
        changed ? fallbackShares(6, 16) : resize === "phone" ? restored : phone,
      );
      expect(attaches().toSorted()).toEqual([
        "attach $0",
        "attach $0",
        "attach $0",
        "attach $1",
        "attach $1",
        "attach $1",
      ]);
      await ws.drainPaneRatios();
      expect(await store.loadNamed(first!.id)).toEqual(original);
      if (!missing) return;
      // A missing session only has its retained launch. No window or
      // history can be inferred from the successful open above.
      fakeRuntimeControls.end(host, "$0");
      await open(copy!.id);
      await vi.waitFor(() => {
        expect(pane(0).getStatus().kind).toBe("failed");
        expect(pane(1).tmuxPane).toBe(3);
      });
      expect(ws.activeTab!.focused).toBe(paneIds(ws.activeTab!.root)[0]);
      expect(pane(0).inputLocked).toBe(true);
      expect(pane(0).spec).toMatchObject({ kind: "runtime", key: { runtimeId: "$0" } });
      await userEvent.keyboard("q");
      await view.getByTestId("terminal-host").nth(1).click();
      await userEvent.keyboard("y");
      await vi.waitFor(() =>
        expect(received).toEqual([
          [expected, "x"],
          [expected, "\r"],
          [3, "y"],
        ]),
      );
      expect(attaches()).toHaveLength(8);
    },
  );

  it.each([
    ["$1", "saved", 2],
    ["$0", "saved", 2],
    ["$1", "unchanged PTY", 2],
    ["$1", "first", 1],
    ["$1", "second", 2],
    ["$0", "other session", 3],
    ["$1", "failed", 1],
    ["$0", "failed", 3],
    ["$1", "changed", 1],
  ] as const)(
    "keeps input together with delayed tmux session %s (%s, #916)",
    async (delayed, selection, expected) => {
      const { app, ws, store, view, pane, received, release } = await twoSessions(
        delayed,
        selection,
      );
      const explicit =
        selection === "first" || selection === "second" || selection === "other session";
      const early = explicit ? [[expected, "x"]] : [];
      try {
        app.savedWorkspaces.setWorkspaceAction("open");
        await view.getByRole("dialog").getByRole("button", { name: "Open", exact: true }).click();
        await vi.waitFor(() => expect(app.getState().workspaceAction).toBeUndefined());
        // With $0 held only its placeholder and the other session are present.
        await vi.waitFor(() => expect(pane(1).tmuxPane).toBe(delayed === "$0" ? 3 : 2));
        expect(document.activeElement).toBe(pane(0).terminal.textarea);
        if (explicit) {
          await view
            .getByTestId("terminal-host")
            .nth(selection === "first" ? 0 : 1)
            .click();
        }
        await vi.waitFor(() => expect(app.activeController()?.inputLocked).toBe(!explicit));
        await userEvent.keyboard("x");
        await vi.waitFor(() => expect(received).toEqual(early));
        if (selection === "saved") {
          // The peer can already have expanded the tree, or still be a single pane.
          await app.savedWorkspaces.saveNamedWorkspace("While waiting");
        }
        const [first, ...copies] = await store.listNamed();
        const ratios = async (id: string) =>
          (await store.loadNamed(id)).workspace.tabs.at(-1)!.windowRatios;
        const copiedRatios = await Promise.all(copies.map(({ id }) => ratios(id)));
        expect(copiedRatios).toEqual(selection === "saved" ? [await ratios(first!.id)] : []);
      } finally {
        release();
      }
      const fallback = selection === "failed" || selection === "changed";
      const savedFailed = delayed === "$0" && selection === "failed";
      // A failed saved session stays read-only. Choosing the survivor must work.
      const last = savedFailed ? 1 : 2;
      // Without the saved projection, A and B keep their collapsed 20:50
      // shares. A's two windows divide its share equally if it attaches.
      const shares = savedFailed
        ? [200 / 7, 500 / 7]
        : fallback
          ? [100 / 7, 100 / 7, 500 / 7]
          : [20, 30, 50];
      await vi.waitFor(() => {
        expect(pane(0).getStatus().kind).toBe(savedFailed ? "failed" : "running");
        expect(pane(last).getStatus().kind).toBe(
          selection === "failed" && !savedFailed ? "failed" : "running",
        );
        expect(pane(0).inputLocked).toBe(savedFailed);
        const approximate = shares.map((size) => expect.closeTo(size));
        expect(widths(app)).toEqual(fallback ? approximate : shares);
      });
      if (savedFailed) await view.getByTestId("terminal-host").nth(last).click();
      await vi.waitFor(() => expect(app.activeController()?.tmuxPane).toBe(expected));
      expect(attaches().toSorted()).toEqual(["attach $0", "attach $0", "attach $1", "attach $1"]);
      const chosen = app.activeController()!;
      expect(document.activeElement).toBe(chosen.terminal.textarea);
      expect(received).toEqual(early);
      if (!explicit) await userEvent.keyboard("y");
      await userEvent.keyboard("{Enter}");
      const command = explicit ? "x" : "y";
      await vi.waitFor(() =>
        expect(received).toEqual([
          [expected, command],
          [expected, "\r"],
        ]),
      );
      await vi.waitFor(() =>
        expect(chosen.screenSnapshot()).toContain(command + ": command not found"),
      );
      await ws.drainPaneRatios();
    },
  );

  it("waits for the old tmux client to end before the incoming snapshot attaches", async () => {
    fakeRuntimeControls.reset();
    const hosts = fakeHosts();
    const host = (await hosts.saveHost({ label: "work", address: "reconnect.test" })).hosts[0]!.id;
    const store = fakeWorkspace();
    const layout = {
      tabs: [
        {
          id: "build",
          hostId: host,
          projectId: "project",
          kind: "terminal" as const,
          title: "Build",
          tree: {
            kind: "pane" as const,
            launch: {
              kind: "session" as const,
              hostId: host,
              instance: fakeRuntimeControls.instance(host),
              runtimeId: "$0",
              witness: 1_700_000_100,
            },
          },
        },
      ],
    };
    await store.save(layout);
    await store.saveNamed("Build", layout);
    const app = shell(hosts, fakeSessions, fakeRuntimeClient);
    await app.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={app} />);
    await vi.waitFor(() => expect(app.activeController()?.getStatus().kind).toBe("running"));
    fakeRuntimeControls.holdEnds(true);
    try {
      app.savedWorkspaces.setWorkspaceAction("open");
      const switching = app.savedWorkspaces.openNamedWorkspace((await store.listNamed())[0]!.id);
      await vi.waitFor(() =>
        expect(fakeRuntimeControls.commands().some((c) => c.startsWith("detach "))).toBe(true),
      );
      expect(attaches()).toEqual(["attach $0"]);
      fakeRuntimeControls.releaseEnds();
      await switching;
      await vi.waitFor(() => expect(attaches()).toEqual(["attach $0", "attach $0"]));
    } finally {
      fakeRuntimeControls.holdEnds(false);
      fakeRuntimeControls.releaseEnds();
    }
  });

  it.each([
    ["$0", "running"],
    ["$99", "failed"],
  ] as const)(
    "opens the saved agent tab by the tmux key %s and leaves the previous shell running",
    async (runtimeId, status) => {
      fakeRuntimeControls.reset();
      const hosts = fakeHosts();
      await hosts.saveHost({ label: "work", address: "reconnect.test" });
      const store = fakeWorkspace();
      const closed = vi.fn<() => void>();
      const app = shell(
        hosts,
        {
          ...fakeSessions,
          open: async (spec, size, events) => {
            const session = await fakeSessions.open(spec, size, events);
            if (spec.kind === "local")
              vi.spyOn(session, "close").mockImplementation(async () => {
                closed();
              });
            return session;
          },
        },
        fakeRuntimeClient,
      );
      await app.savedWorkspaces.restoreWorkspace(store);
      const screen = await render(<Root shell={app} />);
      const old = app.activeController()!;
      await vi.waitFor(() => expect(old.getStatus().kind).toBe("running"));
      const host = app.hosts.getSnapshot().view.hosts[0]!.id;
      await store.saveNamed("Build", {
        tabs: [
          {
            id: "build",
            hostId: host,
            projectId: "project",
            title: "Build",
            kind: "agent",
            tree: {
              kind: "pane",
              launch: {
                kind: "session",
                hostId: host,
                instance: fakeRuntimeControls.instance(host),
                runtimeId,
                witness: 1_700_000_100,
              },
            },
          },
        ],
        activeTab: "build",
      });
      app.setPaletteOpen(true);
      await screen.getByRole("option", { name: /Open workspace/u }).click();
      await screen.getByRole("button", { name: "Open", exact: true }).click();
      await vi.waitFor(() => expect(app.workspace.activeTab?.kind).toBe("agent"));
      await vi.waitFor(() => expect(app.activeController()?.getStatus().kind).toBe(status));
      expect(fakeRuntimeControls.commands()).toContain(`attach ${runtimeId}`);
      expect(fakeRuntimeControls.commands().filter((c) => /create|start/u.test(c))).toEqual([]);
      expect(old.getStatus().kind).toBe("running");
      expect(closed).not.toHaveBeenCalled();
      expect(app.workspace.getSharedSnapshot().tabs).toHaveLength(1);
    },
  );
});

describe("Workbench restore outcome", () => {
  it.each(["pane", "tab"])(
    "preserves an explicit saved %s folder through failure and lets the user repair it",
    async (source) => {
      const store = fakeWorkspace();
      await store.save({
        activeTab: "kept",
        tabs: [
          {
            id: "kept",
            title: "Analysis",
            projectId: "home",
            hostId: null,
            kind: "terminal",
            ...(source === "tab" ? { folder: "/gone" } : {}),
            tree: {
              kind: "pane",
              launch: { kind: "local", ...(source === "pane" ? { folder: "/gone" } : {}) },
            },
          },
        ],
      });
      const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
        if (spec.kind === "local" && spec.folder === "/gone") {
          throw new SessionCommandError({
            code: "folder_unavailable",
            message: "Saved folder /gone no longer exists.",
          });
        }
        return fakeSessions.open(spec, size, events);
      });
      const made = shell(undefined, { ...fakeSessions, open });
      await made.savedWorkspaces.restoreWorkspace(store);
      const view = await render(<Root shell={made} />);
      await expect.element(view.getByText("Saved folder /gone no longer exists.")).toBeVisible();
      expect(made.workspace.activeTab?.id).toBe("kept");
      expect(open.mock.calls.map(([spec]) => spec)).toEqual([
        { kind: "local", project: "home", folder: "/gone" },
      ]);
      await view.getByRole("textbox", { name: "New folder" }).fill("/fixed");
      await view.getByRole("button", { name: "Open in this folder" }).click();
      await vi.waitFor(() =>
        expect(made.workspace.terminal(made.workspace.activeTab!.focused)?.getStatus().kind).toBe(
          "running",
        ),
      );
      // A restored local tab runs a new shell, and says nothing about it.
      await vi.waitFor(() =>
        expect(made.workspace.terminal(made.workspace.activeTab!.focused)?.getStatus().kind).toBe(
          "running",
        ),
      );
      expect(view.getByText(/previous local shell/u).query()).toBeNull();
      expect(made.workspace.activeTab?.id).toBe("kept");
      await vi.waitFor(() =>
        expect(store.saved?.tabs[0]?.tree).toMatchObject({
          launch: { kind: "local", folder: "/fixed" },
        }),
      );
      await vi.waitFor(() => expect(store.saved?.tabs[0]?.folder).toBe("/fixed"));
      made.dispose();
      await view.unmount();
      const again = shell(undefined, { ...fakeSessions, open });
      await again.savedWorkspaces.restoreWorkspace(store);
      const reopened = await render(<Root shell={again} />);
      // A restored local tab runs a new shell, and says nothing about it.
      await vi.waitFor(() =>
        expect(again.workspace.terminal(again.workspace.activeTab!.focused)?.getStatus().kind).toBe(
          "running",
        ),
      );
      expect(reopened.getByText(/previous local shell/u).query()).toBeNull();
      expect(open.mock.lastCall?.[0]).toEqual({
        kind: "local",
        project: "home",
        folder: "/fixed",
      });
    },
  );

  it.each(["/old", "/fixed"])(
    "repairs an explicit folder when the current project path is %s",
    async (projectPath) => {
      const projects = fakeProjects({
        home: "/home",
        folders: [
          { host: null, path: "/old" },
          { host: null, path: "/fixed" },
        ],
      });
      const { added: project } = await projects.add({
        host: null,
        path: projectPath,
        name: "Work",
      });
      const store = fakeWorkspace();
      await store.save({
        activeTab: "work",
        tabs: [
          {
            id: "work",
            title: "Work",
            projectId: project.id,
            hostId: null,
            kind: "terminal",
            folder: "/old",
            tree: { kind: "pane", launch: { kind: "local" } },
          },
        ],
      });
      const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
        if (spec.kind === "local" && spec.folder === "/old")
          throw new SessionCommandError({
            code: "folder_unavailable",
            message: "Saved project folder is gone",
          });
        return fakeSessions.open(spec, size, events);
      });
      const make = () => shell(undefined, { ...fakeSessions, open }, undefined, projects);
      const first = make();
      await first.projects.load();
      await first.savedWorkspaces.restoreWorkspace(store);
      const view = await render(<Root shell={first} />);
      await view.getByRole("button", { name: "Choose another folder" }).click();
      await expect.element(view.getByRole("dialog", { name: "Change path of Work" })).toBeVisible();
      // Cancelling must not apply the existing project path to the saved pane.
      await view.getByRole("button", { name: "Cancel", exact: true }).click();
      expect(open.mock.lastCall?.[0]).toMatchObject({ folder: "/old" });
      await view.getByRole("button", { name: "Choose another folder" }).click();
      const folder = view.getByRole("textbox", { name: "Folder", exact: true });
      await folder.fill("/fixed");
      await view.getByRole("button", { name: "Save", exact: true }).click();
      await vi.waitFor(() =>
        expect(open.mock.lastCall?.[0]).toMatchObject({ folder: "/fixed", project: project.id }),
      );
      await vi.waitFor(() =>
        expect(store.saved?.tabs[0]).toMatchObject({
          folder: "/fixed",
          tree: { launch: { folder: "/fixed" } },
        }),
      );
      first.dispose();
      await view.unmount();
      const second = make();
      await second.projects.load();
      await second.savedWorkspaces.restoreWorkspace(store);
      const next = await render(<Root shell={second} />);
      // A restored local tab runs a new shell, and says nothing about it.
      await vi.waitFor(() =>
        expect(
          second.workspace.terminal(second.workspace.activeTab!.focused)?.getStatus().kind,
        ).toBe("running"),
      );
      expect(next.getByText(/previous local shell/u).query()).toBeNull();
      expect(open.mock.lastCall?.[0]).toEqual({
        kind: "local",
        folder: "/fixed",
        project: project.id,
      });
    },
  );

  it("persists an SSH repair only after native open, while other workspace changes keep saving", async () => {
    const hosts = fakeHosts();
    const hostId = (await hosts.saveHost({ label: "Build", address: "reconnect.test" })).hosts[0]!
      .id;
    const store = fakeWorkspace();
    await store.save({
      activeTab: "kept",
      tabs: [
        {
          id: "kept",
          title: "Build",
          hostId,
          projectId: "api",
          kind: "terminal",
          folder: "/legacy",
          tree: {
            kind: "pane",
            launch: { kind: "host", hostId, transport: "plainSsh", folder: "/original" },
          },
        },
      ],
    });
    let confirm!: () => void;
    const pending = new Promise<void>((done) => {
      confirm = done;
    });
    const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
      if (spec.kind === "host") {
        if (spec.folder !== "/correct")
          throw new SessionCommandError({
            code: "folder_unavailable",
            message: `Could not enter ${spec.folder}`,
          });
        await pending;
      }
      return fakeSessions.open(spec, size, events);
    });
    const app = shell(hosts, { ...fakeSessions, open });
    await app.savedWorkspaces.restoreWorkspace(store);
    const view = await render(<Root shell={app} />);
    const field = view.getByRole("textbox", { name: "New folder" });
    const submit = view.getByRole("button", { name: "Open in this folder" });
    await expect.element(field).toBeVisible();
    const overlong = "/" + "\u754c".repeat(1366);
    await field.fill(overlong);
    await submit.click();
    const input = field.element();
    expect(input instanceof HTMLInputElement && input.validationMessage).toContain(
      "4096 UTF-8 bytes",
    );
    expect(open).toHaveBeenCalledTimes(1);

    await field.fill("/still-gone");
    await submit.click();
    await expect.element(view.getByText("Could not enter /still-gone")).toBeVisible();
    const saved = (title: string, folder: string) =>
      expect(store.saved?.tabs[0]).toMatchObject({
        title,
        folder: "/legacy",
        tree: { launch: { folder } },
      });
    app.workspace.renameTab("kept", "After failure");
    await vi.waitFor(() => saved("After failure", "/original"));
    await field.fill("/correct");
    await submit.click();
    await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(3));
    app.workspace.renameTab("kept", "While opening");
    await vi.waitFor(() => saved("While opening", "/original"));
    confirm();
    await vi.waitFor(() => saved("While opening", "/correct"));
    await view.unmount();
    app.dispose();
    const next = shell(hosts, { ...fakeSessions, open });
    await next.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={next} />);
    await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(4));
    expect(open.mock.lastCall?.[0]).toMatchObject({ kind: "host", hostId, folder: "/correct" });
  });

  it.each([false, true])(
    "uses the confirmed project folder after an inline SSH repair failed (explicit folder: %s)",
    async (explicit) => {
      const hosts = fakeHosts();
      const hostId = (await hosts.saveHost({ label: "Build", address: "reconnect.test" })).hosts[0]!
        .id;
      const projects = fakeProjects({
        hosts: () => [hostId],
        folders: ["/old", "/fixed", "/moved"].map((path) => ({ host: hostId, path })),
      });
      const { added: project } = await projects.add({ host: hostId, path: "/old", name: "Work" });
      const store = fakeWorkspace();
      const launch = { kind: "host", hostId, transport: "plainSsh" } as const;
      await store.save({
        activeTab: "work",
        tabs: [
          {
            id: "work",
            title: "Work",
            projectId: project.id,
            hostId,
            kind: "terminal",
            tree: { kind: "pane", launch: { ...launch, ...(explicit ? { folder: "/old" } : {}) } },
          },
        ],
      });
      const attempts: string[] = [];
      const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
        if (spec.kind === "host") {
          const folder =
            spec.folder ?? (await projects.list()).find((p) => p.id === spec.project)!.path;
          attempts.push(folder);
          if (folder !== "/fixed" && folder !== "/moved") {
            throw new SessionCommandError({
              code: "folder_unavailable",
              message: "Missing " + folder,
            });
          }
        }
        return fakeSessions.open(spec, size, events);
      });
      const make = () => shell(hosts, { ...fakeSessions, open }, undefined, projects);
      const first = make();
      await first.projects.load();
      await first.savedWorkspaces.restoreWorkspace(store);
      const view = await render(<Root shell={first} />);
      await view.getByRole("textbox", { name: "New folder" }).fill("/typo");
      await view.getByRole("button", { name: "Open in this folder" }).click();
      await expect.element(view.getByText("Missing /typo")).toBeVisible();
      const choose = view.getByRole("button", { name: "Choose another folder" });
      await choose.click();
      await view.getByRole("button", { name: "Cancel", exact: true }).click();
      await view.getByRole("button", { name: "Retry", exact: true }).click();
      await vi.waitFor(() => expect(attempts).toEqual(["/old", "/typo", "/typo"]));
      await choose.click();
      await view.getByRole("textbox", { name: "Folder", exact: true }).fill("/fixed");
      await view.getByRole("button", { name: "Save", exact: true }).click();
      await vi.waitFor(() => expect(attempts).toEqual(["/old", "/typo", "/typo", "/fixed"]));
      await vi.waitFor(() =>
        expect(
          first.workspace.terminal(first.workspace.activeTab!.focused)?.getStatus(),
        ).toMatchObject({ kind: "running" }),
      );
      await vi.waitFor(() =>
        expect(store.saved?.tabs[0]?.tree).toEqual({
          kind: "pane",
          launch: { ...launch, ...(explicit ? { folder: "/fixed" } : {}) },
        }),
      );
      first.dispose();
      await view.unmount();
      await projects.setPath(project.id, "/moved");
      const second = make();
      await second.projects.load();
      await second.savedWorkspaces.restoreWorkspace(store);
      await render(<Root shell={second} />);
      await vi.waitFor(() => expect(attempts[4]).toBe(explicit ? "/fixed" : "/moved"));
    },
  );

  it("opens two cold SSH panes on their own channels and skips startup on folder repair", async () => {
    const hosts = fakeHosts();
    const snippets = fakeSnippets(() => ["snippet-1"]);
    await snippets.save({ name: "Agent", body: "start-agent" });
    const startup = vi.spyOn(snippets, "startup");
    const {
      hosts: [host],
    } = await hosts.saveHost({
      label: "Build",
      address: "reconnect.test",
      startup: ["snippet-1"],
    });
    const hostId = host!.id;
    const projects = fakeProjects({
      hosts: () => [hostId],
      folders: [{ host: hostId, path: "/fixed" }],
    });
    const { added: project } = await projects.add({
      host: hostId,
      path: "/fixed",
      name: "Build files",
    });
    const check = vi.spyOn(projects, "check").mockRejectedValue(new Error("SFTP is disabled"));
    const checkPath = vi
      .spyOn(projects, "checkPath")
      .mockRejectedValue(new Error("SFTP is disabled"));
    const store = fakeWorkspace();
    const pane = { kind: "pane", launch: { kind: "host", hostId, transport: "plainSsh" } } as const;
    await store.save({
      activeTab: "split",
      tabs: [
        {
          id: "split",
          title: "Remote",
          kind: "terminal",
          projectId: project.id,
          hostId,
          folder: "/gone",
          tree: { kind: "split", direction: "row", sizes: [0.5, 0.5], children: [pane, pane] },
        },
      ],
    });
    const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
      if (spec.kind === "host" && spec.folder === "/gone") {
        throw new SessionCommandError({
          code: "folder_unavailable",
          message: "Could not enter /gone",
        });
      }
      return fakeSessions.open(spec, size, events);
    });
    const app = shell(hosts, { ...fakeSessions, open }, undefined, projects, snippets);
    await app.projects.load();
    await app.savedWorkspaces.restoreWorkspace(store);
    const view = await render(<Root shell={app} />);
    await vi.waitFor(() => expect(open).toHaveBeenCalledTimes(2));
    const destination = { kind: "host", hostId, project: project.id };
    expect(open.mock.calls.map(([spec]) => spec)).toMatchObject([
      { ...destination, folder: "/gone" },
      { ...destination, folder: "/gone" },
    ]);
    expect(check).not.toHaveBeenCalled();
    expect(checkPath).not.toHaveBeenCalled();
    const repair = async (path: string, remaining: number) => {
      const fields = view.getByRole("textbox", { name: "New folder" });
      await vi.waitFor(() => expect(fields.elements()).toHaveLength(remaining));
      await fields.first().fill(path);
      await expect.element(fields.first()).toHaveFocus();
      await expect.element(fields.first()).toHaveValue(path);
      await view.getByRole("button", { name: "Open in this folder" }).first().click();
      await vi.waitFor(() =>
        expect(
          open.mock.calls.some(
            ([spec]) => spec.kind === "host" && spec.folder === path && spec.hostId === hostId,
          ),
        ).toBe(true),
      );
    };
    await repair("/one", 2);
    await vi.waitFor(() => {
      const statuses: string[] = [];
      app.workspace.forEachTerminal((terminal) => statuses.push(terminal.getStatus().kind));
      expect(statuses.toSorted()).toEqual(["failed", "running"]);
    });
    await repair("/two", 1);
    await vi.waitFor(() =>
      expect(store.saved?.tabs[0]?.tree).toMatchObject({
        children: [{ launch: { folder: "/one" } }, { launch: { folder: "/two" } }],
      }),
    );
    expect(check).not.toHaveBeenCalled();
    expect(checkPath).not.toHaveBeenCalled();
    app.dispose();
    await view.unmount();
    const next = shell(hosts, { ...fakeSessions, open }, undefined, projects, snippets);
    await next.projects.load();
    await next.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={next} />);
    await vi.waitFor(() =>
      expect(open.mock.calls.slice(-2).map(([spec]) => spec)).toMatchObject([
        { ...destination, folder: "/one" },
        { ...destination, folder: "/two" },
      ]),
    );
    expect(startup).not.toHaveBeenCalled();
  });

  it("starts a fresh local process and explains what happened to the previous shell", async () => {
    const store = fakeWorkspace();
    await store.save({
      tabs: [
        {
          id: "local-tab",
          title: "",
          hostId: null,
          projectId: "home",
          kind: "terminal",
          tree: { kind: "pane", launch: { kind: "local" } },
        },
      ],
    });
    const open = vi.fn<SessionClient["open"]>((...args) => fakeSessions.open(...args));
    const first = shell(undefined, { ...fakeSessions, open });
    await first.savedWorkspaces.restoreWorkspace(store);
    const initial = await render(<Root shell={first} />);
    // A restored local tab runs a new shell, and says nothing about it.
    await vi.waitFor(() =>
      expect(first.workspace.terminal(first.workspace.activeTab!.focused)?.getStatus().kind).toBe(
        "running",
      ),
    );
    expect(initial.getByText(/previous local shell/u).query()).toBeNull();
    const firstSession = await open.mock.results[0]!.value;
    first.dispose();
    await initial.unmount();
    const second = shell(undefined, { ...fakeSessions, open });
    await second.savedWorkspaces.restoreWorkspace(store);
    const reopened = await render(<Root shell={second} />);
    // A restored local tab runs a new shell, and says nothing about it.
    await vi.waitFor(() =>
      expect(second.workspace.terminal(second.workspace.activeTab!.focused)?.getStatus().kind).toBe(
        "running",
      ),
    );
    expect(reopened.getByText(/previous local shell/u).query()).toBeNull();
    expect((await open.mock.results[1]!.value).id).not.toBe(firstSession.id);
  });

  it("keeps an ended tmux session in its saved tab without sending a create or agent start", async () => {
    fakeRuntimeControls.reset();
    const hosts = fakeHosts();
    const { id: host } = (await hosts.saveHost({ label: "Work", address: "work.test" })).hosts[0]!;
    const store = fakeWorkspace();
    await store.save({
      activeTab: "ended",
      tabs: [
        {
          id: "ended",
          title: "Build",
          hostId: host,
          projectId: "project",
          kind: "terminal",
          tree: {
            kind: "pane",
            launch: {
              kind: "session",
              hostId: host,
              instance: fakeRuntimeControls.instance(host),
              runtimeId: "$99",
              witness: 1700000100,
            },
          },
        },
      ],
    });
    const made = shell(hosts, fakeSessions, fakeRuntimeClient);
    await made.savedWorkspaces.restoreWorkspace(store);
    const view = await render(<Root shell={made} />);
    await expect
      .element(view.getByRole("heading", { name: "This session has ended on Work" }))
      .toBeVisible();
    await expect.element(view.getByRole("button", { name: "New session" })).toBeVisible();
    expect(made.workspace.activeTab?.id).toBe("ended");
    expect(fakeRuntimeControls.commands().filter((c) => /create|start|agent/iu.test(c))).toEqual(
      [],
    );
  });
  it("opens a Home terminal and keeps Restore available when the only saved tab is unreadable", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    await settle();
    const kept = structuredClone(store.saved);
    const saves = store.saves;
    const { client, repair } = tornStore(store, () => true);

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(client);
    // Start does not say the workspace is open: nothing usable opened.
    const state = fresh.start.getSnapshot().restore;
    expect(state.kind).toBe("unusable");
    expect(restoreUnavailable(state)).toBeUndefined();
    expect(restoreNote(state)).toMatch(
      /Nothing in the last workspace could be opened: 1 tab could not be read/u,
    );
    // The window is a usable terminal, not a placeholder pane.
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(1);
    expect(fresh.workspace.focusedSpec()).toEqual({ kind: "local", project: "home" });
    // The saved copy is untouched, and nothing in this window overwrites it.
    fresh.workspace.newTab(HOME_TERMINAL);
    await settle();
    expect(store.saves).toBe(saves);
    expect(store.saved).toEqual(kept);

    // The data reads once repaired, and the same button opens it.
    repair();
    await fresh.savedWorkspaces.restoreSession();
    expect(fresh.start.getSnapshot().restore).toEqual({ kind: "open" });
    expect(fresh.workspace.focusedSpec()).toEqual({ kind: "local", project: "home" });
    await settle();
    expect(store.saves).toBeGreaterThan(saves);
  });

  it("saves nothing while every saved tab fails to load, and keeps the rejected row until a restore works", async () => {
    // One row the store would refuse (an empty kind), one it would not load.
    localStorage.setItem(
      "e2e.tauminus.workspace",
      JSON.stringify({
        tabs: [row("empty-kind", ""), row("no-kind", null)],
        activeTab: "empty-kind",
        selections: [],
      }),
    );
    try {
      const store = fakeWorkspace({ storage: localStorage });
      const kept = structuredClone(store.saved);
      expect(kept?.tabs.map((t) => t.id)).toEqual(["empty-kind", "no-kind"]);
      let repaired: WorkspacesClient | undefined;
      let reachable = true;
      const client: WorkspacesClient = {
        ...store,
        load: () => {
          if (!reachable) return Promise.reject(new Error("state.db is locked"));
          return (repaired ?? store).load();
        },
      };

      const app = shell();
      await app.savedWorkspaces.restoreWorkspace(client);
      expect(app.start.getSnapshot().restore.kind).toBe("unusable");
      expect(app.workspace.getSnapshot().tabs).toHaveLength(1);
      // The fallback terminal is not saved, and work in this window is not either.
      await settle();
      expect(store.saves).toBe(0);
      app.workspace.newTab(HOME_TERMINAL);
      await settle();
      expect(store.saves).toBe(0);
      expect(store.saved).toEqual(kept);

      // A retry that cannot read the store changes nothing either.
      reachable = false;
      await app.savedWorkspaces.restoreSession();
      expect(app.start.getSnapshot().restore.kind).toBe("failed");
      app.workspace.newTab(HOME_TERMINAL);
      await settle();
      expect(store.saves).toBe(0);
      expect(store.saved).toEqual(kept);

      // Saving starts once a restore works.
      const good = fakeWorkspace();
      const other = shell();
      await other.savedWorkspaces.restoreWorkspace(good);
      other.workspace.newTab(HOME_TERMINAL);
      await settle();
      repaired = good;
      reachable = true;
      await app.savedWorkspaces.restoreSession();
      expect(app.start.getSnapshot().restore).toEqual({ kind: "open" });
      await settle();
      expect(store.saves).toBeGreaterThan(0);
    } finally {
      localStorage.removeItem("e2e.tauminus.workspace");
    }
  });

  it("does not save before the outcome is known when launch chose a terminal and the tabs fail to load", async () => {
    localStorage.setItem(
      "e2e.tauminus.workspace",
      JSON.stringify({
        tabs: [
          {
            id: "empty-kind",
            title: "",
            hostId: null,
            projectId: "api",
            kind: "",
            tree: { kind: "pane", launch: { kind: "local" } },
          },
        ],
        activeTab: "empty-kind",
        selections: [],
      }),
    );
    try {
      const store = fakeWorkspace({ storage: localStorage });
      const kept = structuredClone(store.saved);
      const app = shell();
      await app.savedWorkspaces.restoreWorkspace(store, false);
      await app.savedWorkspaces.restoreSession();
      expect(app.start.getSnapshot().restore.kind).toBe("unusable");
      app.workspace.newTab(HOME_TERMINAL);
      await settle();
      expect(store.saves).toBe(0);
      expect(store.saved).toEqual(kept);
    } finally {
      localStorage.removeItem("e2e.tauminus.workspace");
    }
  });

  describe.each([
    ["launch restore", false],
    ["New local terminal, then Restore session", true],
  ])("one valid tab and one the store would drop (%s)", (_name, held) => {
    it("pauses saving, keeps the snapshot with the rejected row, and saves again after a repaired restore", async () => {
      localStorage.setItem(
        "e2e.tauminus.workspace",
        JSON.stringify({
          tabs: [row("good", "terminal"), row("bad", "")],
          activeTab: "good",
          selections: [],
        }),
      );
      try {
        const store = fakeWorkspace({ storage: localStorage });
        const kept = structuredClone(store.saved);
        expect(kept?.tabs.map((t) => t.id)).toEqual(["good", "bad"]);
        const app = shell();
        await app.savedWorkspaces.restoreWorkspace(store, !held);
        if (held) await app.savedWorkspaces.restoreSession();

        // The good tab is open and Start says what is left, and that saving waits.
        const state = app.start.getSnapshot().restore;
        expect(state.kind).toBe("partial");
        expect(restoreUnavailable(state)).toMatch(
          /1 tab could not be kept by the store and stays as saved\. The rest stays saved, and changes in this window are not saved for now$/u,
        );
        app.workspace.newTab(HOME_TERMINAL);
        app.workspace.split("row");
        await settle();
        await store.close();
        // Nothing was saved, and the snapshot, rejected row included, is whole.
        expect(store.saves).toBe(0);
        expect(store.saved).toEqual(kept);

        // After a repair, a later launch restores it and saving resumes.
        const repaired = fakeWorkspace();
        const seed = shell();
        await seed.savedWorkspaces.restoreWorkspace(repaired);
        await settle();
        const next = shell();
        await next.savedWorkspaces.restoreWorkspace(repaired);
        expect(next.start.getSnapshot().restore).toEqual({ kind: "open" });
        const saves = repaired.saves;
        next.workspace.newTab(HOME_TERMINAL);
        await settle();
        expect(repaired.saves).toBeGreaterThan(saves);
      } finally {
        localStorage.removeItem("e2e.tauminus.workspace");
      }
    });
  });

  it("keeps saving when the failed tabs are ones the store can hold", async () => {
    localStorage.setItem(
      "e2e.tauminus.workspace",
      JSON.stringify({
        tabs: [row("good", "terminal"), row("no-kind", null)],
        activeTab: "good",
        selections: [],
      }),
    );
    try {
      const store = fakeWorkspace({ storage: localStorage });
      const app = shell();
      await app.savedWorkspaces.restoreWorkspace(store);
      const state = app.start.getSnapshot().restore;
      expect(state.kind).toBe("partial");
      expect(restoreUnavailable(state)).not.toMatch(/not saved/u);
      app.workspace.newTab(HOME_TERMINAL);
      await settle();
      expect(store.saves).toBeGreaterThan(0);
      // The tab that did not load is written back after the open ones.
      expect(store.saved?.tabs.map((t) => t.id).at(-1)).toBe("no-kind");
    } finally {
      localStorage.removeItem("e2e.tauminus.workspace");
    }
  });

  it("keeps trying while the workspace stays unreadable, without piling up terminals", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    await settle();
    const { client } = tornStore(store, () => true);

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(client);
    await fresh.savedWorkspaces.restoreSession();
    await fresh.savedWorkspaces.restoreSession();
    expect(fresh.start.getSnapshot().restore.kind).toBe("unusable");
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(1);
  });

  it("says it opened part of the workspace when one of several tabs is unreadable", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    first.workspace.newTab(HOME_TERMINAL);
    first.workspace.newTab(HOME_TERMINAL);
    await settle();
    const kept = structuredClone(store.saved);
    const saves = store.saves;
    const { client } = tornStore(store, (_id, index) => index === 1);

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(client);
    const state = fresh.start.getSnapshot().restore;
    expect(state.kind).toBe("partial");
    // The rest is open (3 saved tabs, one of them the unreadable placeholder),
    // the missing tab is named, and Restore would only duplicate.
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(3);
    expect(restoreUnavailable(state)).toMatch(
      /Part of the last workspace is open: 1 tab could not be read/u,
    );
    fresh.workspace.newTab(HOME_TERMINAL);
    await settle();
    expect(store.saves).toBe(saves);
    expect(store.saved).toEqual(kept);
  });

  it("holds the same outcome when launch opened a terminal and Restore session meets an unreadable tab", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    await settle();
    const kept = structuredClone(store.saved);
    const { client, repair } = tornStore(store, () => true);

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(client, false);
    expect(fresh.start.getSnapshot().restore).toEqual({ kind: "held" });
    await fresh.savedWorkspaces.restoreSession();
    expect(fresh.start.getSnapshot().restore.kind).toBe("unusable");
    // Start stays up to say so, and one terminal is open.
    expect(fresh.start.getSnapshot().open).toBe(false);
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(1);
    expect(store.saved).toEqual(kept);

    repair();
    await fresh.savedWorkspaces.restoreSession();
    expect(fresh.start.getSnapshot().restore).toEqual({ kind: "open" });
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(1);
  });

  it("keeps Restore available when the saved workspace could not be read, and retries", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    first.workspace.newTab(HOME_TERMINAL);
    await settle();
    let readable = false;
    const client: WorkspacesClient = {
      ...store,
      load: () => (readable ? store.load() : Promise.reject(new Error("state.db is locked"))),
    };

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(client);
    const state = fresh.start.getSnapshot().restore;
    expect(state).toEqual({ kind: "failed", message: "state.db is locked" });
    expect(restoreUnavailable(state)).toBeUndefined();
    expect(restoreNote(state)).toMatch(
      /could not be read: state.db is locked\. Tabs in this window are not saved until it opens\. Restore tries again/u,
    );

    // Still locked: it says so again and opens nothing more.
    await fresh.savedWorkspaces.restoreSession();
    expect(fresh.start.getSnapshot().restore.kind).toBe("failed");
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(1);

    readable = true;
    await fresh.savedWorkspaces.restoreSession();
    expect(fresh.start.getSnapshot().restore).toEqual({ kind: "open" });
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(2);
  });
});

describe("Workbench workspaces", () => {
  it("warns when the current layout is too large to save and retries after a shorter name", async () => {
    const app = shell();
    const store = fakeWorkspace();
    const save = store.save.bind(store);
    store.save = async (workspace) => {
      const tree = workspace.tabs[0]?.tree;
      if (tree?.kind === "pane" && tree.name === "Long name") {
        throw new SessionCommandError({
          code: "limit_reached",
          message: "pane tree is over its limit of 65536",
        });
      }
      await save(workspace);
    };
    await app.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={app} />);
    const { focused, id } = app.workspace.activeTab!;
    app.workspace.renamePane(focused, "Old");
    await store.close();
    app.workspace.renamePane(focused, "Long name");
    await store.close();
    const warning = page.getByText(/workspace is too large to save.*Shorten a pane name/iu);
    await expect.element(warning).toBeVisible();
    expect(store.saved!.tabs[0]!.tree).toMatchObject({ name: "Old" });
    app.workspace.renameTab(id, "Review");
    await store.close();
    expect(warning.elements()).toHaveLength(1);
    app.workspace.renamePane(focused, "New");
    await store.close();
    expect(store.saved!.tabs[0]).toMatchObject({ title: "Review", tree: { name: "New" } });
  });

  it("restores the tabs it saved", async () => {
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "db", address: "prompt.test" });
    const store = fakeWorkspace();
    const app = shell(hosts);
    await app.savedWorkspaces.restoreWorkspace(store);
    // Nothing kept: one local tab.
    expect(app.workspace.getSnapshot().tabs).toHaveLength(1);
    const db = app.hosts.getSnapshot().view.hosts[0]!;
    app.workspace.newTab(HOME_TERMINAL, {
      kind: "host",
      hostId: db.id,
      label: db.label,
      target: db.target!,
    });
    await settle();

    const fresh = shell(hosts);
    await fresh.savedWorkspaces.restoreWorkspace(store);
    const { tabs, activeTabId } = fresh.workspace.getSnapshot();
    expect(tabs).toHaveLength(2);
    expect(activeTabId).toBe(tabs[1]!.id);
    expect(fresh.workspace.templates()[1]).toMatchObject({
      kind: "pane",
      spec: { kind: "host", hostId: db.id },
    });
  });

  it("restores a Herdr tab waiting for the person: no Herdr command runs until Rescan", async () => {
    fakeRuntimeControls.reset();
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "work", address: "reconnect.test" });
    const store = fakeWorkspace();
    const first = shell(hosts, fakeSessions, fakeRuntimeClient);
    await first.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={first} />);
    const { id } = first.hosts.getSnapshot().view.hosts[0]!;
    const witness = 1_700_000_000_123;
    fakeRuntimeControls.herdr(id, [{ id: "t1", name: "train", witness }]);
    const key = { instance: "herdr:core", runtimeId: "t1" };
    first.tabs.attachRuntimeSession(id, key, witness, undefined, { session: "train", space: "s1" });
    await vi.waitFor(() => expect(herdr()).toEqual(["herdr attach t1"]));
    await settle();
    expect(store.saved!.tabs.at(-1)!.tree).toMatchObject({
      kind: "pane",
      launch: { kind: "session", hostId: id, ...key, witness },
    });
    first.dispose();

    // The app starts again: every Herdr command can start a stopped core, so
    // the tab says so and waits.
    const fresh = shell(hosts, fakeSessions, fakeRuntimeClient);
    await fresh.savedWorkspaces.restoreWorkspace(store);
    const screen = await render(<Root shell={fresh} />);
    await expect
      .element(screen.getByText("Waiting for you. Rescan or start the Herdr core on work."))
      .toBeVisible();
    const pane = fresh.workspace.activeTab!.focused;
    expect(fresh.workspace.terminal(pane)?.getStatus()).toMatchObject({
      kind: "failed",
      waiting: true,
    });
    expect(herdr()).toEqual(["herdr attach t1"]);

    await screen.getByRole("button", { name: "Start core" }).click();
    await expect
      .element(screen.getByText("The Herdr core runs on work. Rescan to attach."))
      .toBeVisible();
    expect(herdr()).toEqual(["herdr attach t1", `herdr-start ${id}`]);

    await screen.getByRole("button", { name: "Rescan" }).click();
    await vi.waitFor(() =>
      expect(fresh.workspace.terminal(pane)?.getStatus().kind).toBe("running"),
    );
    expect(herdr()).toEqual(["herdr attach t1", `herdr-start ${id}`, "herdr attach t1"]);
  });

  it("attaches a waiting Herdr tab again when its terminal is attached from the tree", async () => {
    fakeRuntimeControls.reset();
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "work", address: "reconnect.test" });
    const store = fakeWorkspace();
    const first = shell(hosts, fakeSessions, fakeRuntimeClient);
    await first.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={first} />);
    const { id } = first.hosts.getSnapshot().view.hosts[0]!;
    const witness = 1_700_000_000_123;
    fakeRuntimeControls.herdr(id, [{ id: "t1", name: "train", witness }]);
    const key = { instance: "herdr:core", runtimeId: "t1" };
    first.tabs.attachRuntimeSession(id, key, witness);
    await vi.waitFor(() => expect(fakeRuntimeControls.commands()).toContain("herdr attach t1"));
    await settle();
    first.dispose();

    const fresh = shell(hosts, fakeSessions, fakeRuntimeClient);
    await fresh.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={fresh} />);
    const pane = fresh.workspace.activeTab!.focused;
    await vi.waitFor(() =>
      expect(fresh.workspace.terminal(pane)?.getStatus()).toMatchObject({ waiting: true }),
    );
    const before = fresh.workspace.getSnapshot().tabs.length;
    // The person chose this terminal: its waiting tab attaches, no second tab.
    expect(fresh.tabs.attachRuntimeSession(id, key, witness).ok).toBe(true);
    await vi.waitFor(() =>
      expect(fresh.workspace.terminal(pane)?.getStatus().kind).toBe("running"),
    );
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(before);
    expect(fakeRuntimeControls.commands().filter((c) => c === "herdr attach t1")).toHaveLength(2);
  });

  it("reattaches a session by key without moving a closed window's name to its sibling", async () => {
    fakeRuntimeControls.reset();
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "work", address: "reconnect.test" });
    const store = fakeWorkspace();
    const first = shell(hosts);
    await first.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={first} />);
    const { id } = first.hosts.getSnapshot().view.hosts[0]!;
    // `$0` has two windows with one pane each: it attaches through control mode.
    first.tabs.attachRuntimeSession(
      id,
      { instance: fakeRuntimeControls.instance(id), runtimeId: "$0" },
      1_700_000_100,
    );
    await vi.waitFor(() => expect(first.workspace.paneCount).toBe(3));
    const attached = first.runtimeTabs.focused();
    if (attached?.kind !== "control") throw new Error("Expected a tmux control client");
    const [editor, shellPane] = paneIds(first.workspace.activeTab!.root);
    first.workspace.renamePane(editor!, "Build");
    first.workspace.renamePane(shellPane!, "Review");
    await first.savedWorkspaces.saveNamedWorkspace("Work");
    await store.close();
    expect(first.workspace.paneName(editor!)).toBe("Build");
    expect(first.workspace.paneName(shellPane!)).toBe("Review");
    // One pane per tab is kept: the session by its key, not one pane per window.
    const saved = store.saved!.tabs.at(-1)!;
    expect(saved.tree).toEqual({
      kind: "pane",
      launch: {
        kind: "session",
        hostId: id,
        instance: fakeRuntimeControls.instance(id),
        runtimeId: "$0",
        witness: 1_700_000_100,
      },
    });
    const [named] = await store.listNamed();
    expect((await store.loadNamed(named!.id)).workspace.tabs.at(-1)!.tree).toEqual(saved.tree);
    // The editor closes on the host. The same session now starts with the shell.
    fakeRuntimeControls.vanish(attached.control, 0);
    const before = fakeRuntimeControls.commands();
    first.dispose();
    // A fresh process has no client left holding the fake host's session key.
    await fakeRuntimeClient.detach(attached.control);

    const open = vi.fn<SessionClient["open"]>((...args) => fakeSessions.open(...args));
    const fresh = shell(hosts, { open });
    await fresh.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={fresh} />);
    expect(fresh.workspace.focusedSpec()).toMatchObject({ kind: "runtime", hostId: id });
    await vi.waitFor(() => expect(open).toHaveBeenCalled());
    // Restoring attached the session by its key.
    await vi.waitFor(() =>
      expect(fakeRuntimeControls.commands().slice(before.length)).toContain("attach $0"),
    );
    await vi.waitFor(() => {
      const restored = fresh.runtimeTabs.focused();
      if (restored?.kind !== "control") throw new Error("Expected a restored tmux control client");
      expect(fakeRuntimeControls.commands().slice(before.length)).toContain(
        `pane ${restored.control} 1`,
      );
    });
    expect(fresh.workspace.paneName(fresh.workspace.activeTab!.focused)).toBeUndefined();
    expect(fakeRuntimeControls.commands().join("\n")).not.toContain("create");
  });

  it("restores a tab the person detached as detached, and attaches nothing until they do", async () => {
    fakeRuntimeControls.reset();
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "work", address: "reconnect.test" });
    const store = fakeWorkspace();
    const first = shell(hosts, fakeSessions, fakeRuntimeClient);
    await first.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={first} />);
    const { id } = first.hosts.getSnapshot().view.hosts[0]!;
    first.tabs.attachRuntimeSession(
      id,
      { instance: fakeRuntimeControls.instance(id), runtimeId: "$0" },
      1_700_000_100,
    );
    await vi.waitFor(() => expect(first.workspace.paneCount).toBe(3));
    await vi.waitFor(() => expect(first.runtimeTabs.focused()).toMatchObject({ kind: "control" }));
    first.commands.run("tmux.detach");
    await vi.waitFor(() => expect(first.tabs.focusedDetached()).toBe(true));
    await vi.waitFor(() =>
      expect(store.saved!.tabs.at(-1)!.tree).toMatchObject({
        kind: "pane",
        launch: { kind: "session", runtimeId: "$0", detached: true },
      }),
    );
    first.dispose();
    const before = attaches().length;

    // The app starts again: the tab is detached, and nothing attaches.
    const fresh = shell(hosts, fakeSessions, fakeRuntimeClient);
    await fresh.savedWorkspaces.restoreWorkspace(store);
    await render(<Root shell={fresh} />);
    await vi.waitFor(() => expect(fresh.tabs.focusedDetached()).toBe(true));
    await new Promise((resolve) => setTimeout(resolve, 100));
    expect(attaches()).toHaveLength(before);
    const tab = fresh.workspace.activeTab!;
    expect(fresh.workspace.terminal(tab.focused)!.getStatus().kind).toBe("exited");
    // It keeps being saved as detached.
    expect(store.saved!.tabs.at(-1)!.tree).toMatchObject({ launch: { detached: true } });
    // The person attaches it: the same key, and the bit is gone.
    fresh.commands.run("tmux.attachAgain");
    await vi.waitFor(() => expect(attaches()).toHaveLength(before + 1));
    await vi.waitFor(() => expect(fresh.tabs.focusedDetached()).toBe(false));
    await vi.waitFor(() =>
      expect(store.saved!.tabs.at(-1)!.tree).not.toMatchObject({ launch: { detached: true } }),
    );
  });

  it("keeps the tab of a session whose server restarted, with the cause and New session", async () => {
    fakeRuntimeControls.reset();
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "work", address: "reconnect.test" });
    const store = fakeWorkspace();
    const first = shell(hosts);
    await first.savedWorkspaces.restoreWorkspace(store);
    const { id } = first.hosts.getSnapshot().view.hosts[0]!;
    first.tabs.attachRuntimeSession(
      id,
      { instance: fakeRuntimeControls.instance(id), runtimeId: "$1" },
      1_700_000_101,
    );
    await vi.waitFor(() => expect(first.workspace.paneCount).toBe(2));
    await settle();
    first.dispose();
    // The server restarts while the app is away.
    fakeRuntimeControls.restart(id);

    const fresh = shell(hosts);
    await fresh.savedWorkspaces.restoreWorkspace(store);
    const tab = fresh.workspace.activeTab!;
    const controller = fresh.workspace.terminal(tab.focused)!;
    const view = await render(
      <div style={{ height: 600, width: 1200 }}>
        <Root shell={fresh} />
      </div>,
    );
    await expect
      .element(view.getByRole("heading", { name: /This session is gone from/u }))
      .toBeVisible();
    // Nothing attached, nothing created, and the tab is still here.
    expect(fakeRuntimeControls.commands().join("\n")).not.toContain("create");
    expect(fresh.workspace.getSnapshot().tabs.map(({ id: tabId }) => tabId)).toContain(tab.id);
    expect(controller.getStatus()).toMatchObject({ kind: "failed", code: "session_changed" });
    await view.getByRole("button", { name: "New session" }).click();
    // An explicit create, in a tab of its own; the old tab stays.
    await vi.waitFor(() =>
      expect(fakeRuntimeControls.commands().filter((c) => c.startsWith("create"))).toHaveLength(1),
    );
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(3);
    expect(fresh.workspace.getSnapshot().tabs.map(({ id: tabId }) => tabId)).toContain(tab.id);
  });

  it("keeps a session pane whose key does not read as a placeholder", async () => {
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "work", address: "reconnect.test" });
    const store = fakeWorkspace();
    const first = shell(hosts);
    await first.savedWorkspaces.restoreWorkspace(store);
    const { id } = first.hosts.getSnapshot().view.hosts[0]!;
    first.dispose();
    const hostile = [
      { instance: "", runtimeId: "$0", witness: 1 },
      { instance: "tmux:1:2", runtimeId: "", witness: 1 },
      { instance: "tmux:1:2", runtimeId: "$0", witness: -1 },
      { instance: "tmux:1:2", runtimeId: "$0", witness: 1.5 },
      { instance: "tmux:1:2", runtimeId: "$0", witness: null },
    ];
    for (const key of hostile) {
      const damaged: WorkspacesClient = {
        ...store,
        load: async () => {
          const view = await store.load();
          const tab = {
            id: "t1",
            title: "",
            hostId: id,
            projectId: "home",
            kind: "terminal" as const,
            folder: null,
            tree: {
              kind: "pane" as const,
              launch: { kind: "session" as const, hostId: id, ...key },
            },
          };
          return {
            ...view,
            workspace: { ...view.workspace, tabs: [tab], activeTab: "t1" },
          };
        },
      };
      const fresh = shell(hosts);
      // oxlint-disable-next-line no-await-in-loop -- each shell restores on its own
      await fresh.savedWorkspaces.restoreWorkspace(damaged);
      expect(fresh.workspace.templates().at(-1)).toMatchObject({
        kind: "pane",
        spec: { kind: "unavailable" },
      });
    }
  });

  it("keeps a renamed tab's name and the tab order across a restart", async () => {
    const store = fakeWorkspace();
    const app = shell();
    await app.savedWorkspaces.restoreWorkspace(store);
    const first = app.workspace.getSnapshot().tabs[0]!.id;
    app.workspace.newTab(HOME_TERMINAL);
    const second = app.workspace.activeTab!.id;
    app.workspace.renameTab(second, "  build  ");
    app.workspace.moveTabTo(second, first);
    await settle();
    // Only a name the user gave is kept; the other tab is named by its shell.
    expect(store.saved?.tabs.map((t) => t.title)).toEqual(["build", ""]);

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(store);
    const tabs = fresh.workspace.getSnapshot().tabs;
    expect(tabs.map((t) => t.name)).toEqual(["build", undefined]);
  });

  it.each([false, true])(
    "restores the saved project for SSH panes on its host, plain %s",
    async (plain) => {
      const hosts = fakeHosts();
      await hosts.saveHost({ label: "db", address: "db.test" });
      await hosts.saveHost({ label: "web", address: "web.test" });
      const store = fakeWorkspace();
      const first = shell(hosts);
      await first.savedWorkspaces.restoreWorkspace(store);
      const [db, web] = first.hosts.getSnapshot().view.hosts;
      const project = "api";
      const dbSpec = {
        kind: "host",
        hostId: db!.id,
        label: db!.label,
        target: db!.target!,
        ...(plain ? { plain: true } : {}),
      } as const;
      const webSpec = {
        kind: "host",
        hostId: web!.id,
        label: web!.label,
        target: web!.target!,
      } as const;
      first.workspace.newTab({ host: db!.id, project, kind: "terminal" }, { ...dbSpec, project });
      first.workspace.split("row", webSpec);
      await settle();

      const fresh = shell(hosts);
      await fresh.savedWorkspaces.restoreWorkspace(store);
      expect(fresh.workspace.templates().at(-1)).toMatchObject({
        kind: "split",
        children: [{ spec: { ...dbSpec, project } }, { spec: webSpec }],
      });
      expect(fresh.workspace.templates().at(-1)).not.toMatchObject({
        children: [{ spec: dbSpec }, { spec: { ...webSpec, project } }],
      });
    },
  );

  it("restores the preview rule without a terminal or a saved device address", async () => {
    const store = fakeWorkspace();
    const app = shell();
    await app.savedWorkspaces.restoreWorkspace(store);
    app.workspace.openPreview(HOME_TERMINAL, "service");
    await settle();
    const saved = (await store.load()).workspace.tabs.find((tab) => tab.kind === "preview");
    expect(saved?.tree).toEqual({ kind: "pane", launch: { kind: "preview", rule: "service" } });
    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(store);
    expect(fresh.workspace.activeTab).toMatchObject({
      id: saved!.id,
      kind: "preview",
      previewRule: "service",
    });
    expect(fresh.workspace.terminal(fresh.workspace.activeTab!.focused)).toBeUndefined();
  });

  it("restores one diff per project file and returns to the invoking tab", async () => {
    const store = fakeWorkspace();
    const app = shell();
    await app.savedWorkspaces.restoreWorkspace(store);
    app.workspace.newTab(HOME_TERMINAL);
    const project = { id: HOME_TERMINAL.project, host: null, path: "/demo" };
    const source = app.workspace.activeTab!.id;
    app.workspace.openDiff(project, "file.ts", "staged", "file.ts");
    const original = app.workspace.activeTab!.id;
    app.workspace.newTab(HOME_TERMINAL);
    app.workspace.openDiff(project, "file.ts", "unstaged", "file.ts");
    expect(app.workspace.activeTab?.opener).toBe(source);
    app.workspace.moveTabTo(original, source);
    expect(app.workspace.activeTab!.id).toBe(original);
    expect(app.workspace.getSnapshot().tabs.filter((tab) => tab.diff)).toHaveLength(1);
    await settle();
    const projects = fakeProjects({ home: "/demo" });
    const fresh = shell(undefined, undefined, undefined, projects);
    await fresh.projects.load();
    const git = new FakeGitClient();
    let text = "before restoring";
    vi.spyOn(git, "diff").mockImplementation(async () => ({
      path: "file.ts",
      origPath: null,
      content: {
        kind: "patch",
        stats: { additions: 1, deletions: 0, binary: false },
        hunks: [
          {
            header: "@@ -0,0 +1 @@",
            oldStart: 0,
            oldCount: 0,
            newStart: 1,
            newCount: 1,
            lines: [{ kind: "addition", text, newLine: 1, oldLine: null, noNewline: false }],
          },
        ],
      },
    }));
    const inspector = new InspectorStore({ ...tauriInspector, context: async () => "test" }, git);
    const reused = fresh.workspace.openDiff(project, "file.ts", "unstaged", "file.ts")!;
    const view = await render(<Root shell={fresh} inspector={inspector} />);
    await expect.element(view.getByText("before restoring", { exact: true })).toBeVisible();
    text = "changed on disk";
    await fresh.savedWorkspaces.restoreWorkspace(store);
    await expect.element(view.getByText("changed on disk", { exact: true })).toBeVisible();
    expect(fresh.workspace.activeTab).toMatchObject({
      id: reused,
      opener: source,
      diff: { path: "file.ts", scope: "unstaged", root: "/demo", editorPath: "file.ts" },
    });
    await expect
      .element(view.getByRole("button", { name: "Pane layout", exact: true }))
      .toBeDisabled();
    await expect.element(view.getByRole("button", { name: "New tab", exact: true })).toBeDisabled();
    const before = fresh.workspace.activeTab!.root;
    fresh.commands.run("pane.splitRight");
    expect(fresh.workspace.activeTab!.root).toEqual(before);
    fresh.workspace.closeTab(reused);
    expect(fresh.workspace.activeTab!.id).toBe(source);
  });

  it("restores tabs without openers, so closing one shows the last tab", async () => {
    const store = fakeWorkspace();
    const app = shell();
    await app.savedWorkspaces.restoreWorkspace(store);
    app.workspace.newTab(HOME_TERMINAL);
    app.workspace.newTab(HOME_TERMINAL);
    const [a, b] = app.workspace.getSnapshot().tabs.map((t) => t.id);
    app.workspace.moveTabTo(b!, a!);
    await settle();

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(store);
    const tabs = fresh.workspace.getSnapshot().tabs;
    expect(tabs).toHaveLength(3);
    // Saved order B, A, C: A was opened before B, so B is not its opener.
    const [, restoredA, restoredC] = tabs.map((t) => t.id);
    expect(tabs.map((t) => t.opener)).toEqual([undefined, undefined, undefined]);
    fresh.workspace.activateTab(restoredA!);
    fresh.workspace.closeTab(restoredA!);
    expect(fresh.workspace.getSnapshot().activeTabId).toBe(restoredC);
  });

  it("shows a pane whose host is gone in an error state, never as a local shell", async () => {
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "db", address: "prompt.test" });
    const store = fakeWorkspace();
    const app = shell(hosts);
    await app.savedWorkspaces.restoreWorkspace(store);
    const db = app.hosts.getSnapshot().view.hosts[0]!;
    app.workspace.closeTab(app.workspace.getSnapshot().tabs[0]!.id);
    app.workspace.newTab(HOME_TERMINAL, {
      kind: "host",
      hostId: db.id,
      label: db.label,
      target: db.target!,
    });
    await settle();

    await hosts.deleteHost(db.id);
    const fresh = shell(hosts);
    await fresh.savedWorkspaces.restoreWorkspace(store);
    expect(fresh.workspace.focusedSpec()).toMatchObject({
      kind: "unavailable",
      saved: { kind: "host", hostId: db.id },
    });
    expect(fresh.hosts.getSnapshot().notice).toMatch(/1 saved host is gone/u);
    // Saving again keeps the host's pane as it was.
    await settle();
    expect(store.saved?.tabs[0]?.tree).toEqual({
      kind: "pane",
      launch: { kind: "host", hostId: db.id, transport: "ssh" },
    });
  });

  it("opens one terminal instead when the person chose that at launch, and keeps the saved tabs", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    first.workspace.newTab(HOME_TERMINAL);
    await settle();
    expect(store.saved?.tabs).toHaveLength(2);
    const kept = structuredClone(store.saved);
    const saves = store.saves;

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(store, false);
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(1);
    expect(fresh.workspace.focusedSpec()).toEqual({ kind: "local", project: "home" });
    expect(fresh.start.getSnapshot().restore).toEqual({ kind: "held" });
    // Work in this window does not replace what Restore session opens.
    fresh.workspace.newTab(HOME_TERMINAL);
    fresh.workspace.split("row");
    await settle();
    await store.close();
    expect(store.saves).toBe(saves);
    expect(store.saved).toEqual(kept);

    // A later launch still finds it.
    const again = shell();
    await again.savedWorkspaces.restoreWorkspace(store, false);
    expect(again.start.getSnapshot().restore).toEqual({ kind: "held" });
  });

  it("opens the held workspace on Restore session and saves from then on", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    first.workspace.newTab(HOME_TERMINAL);
    first.workspace.split("row");
    first.workspace.activateTab(first.workspace.getSnapshot().tabs[0]!.id);
    await settle();

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(store, false);
    const launched = fresh.workspace.activeTab!.id;
    await fresh.savedWorkspaces.restoreSession();
    const { tabs, activeTabId } = fresh.workspace.getSnapshot();
    // The launch terminal nobody typed in gives way to the saved tabs and trees.
    expect(tabs).toHaveLength(2);
    expect(tabs.map((t) => t.id)).not.toContain(launched);
    expect(fresh.workspace.templates()[1]).toMatchObject({ kind: "split" });
    expect(activeTabId).toBe(tabs[0]!.id);
    expect(fresh.start.getSnapshot().restore).toEqual({ kind: "open" });
    await settle();
    expect(store.saved?.tabs).toHaveLength(2);

    // A second Restore session opens nothing more.
    await fresh.savedWorkspaces.restoreSession();
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(2);
  });

  it("keeps the launch terminal on Restore session once the person typed in it", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    first.workspace.newTab(HOME_TERMINAL);
    await settle();

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(store, false);
    const launched = fresh.workspace.activeTab!;
    expect(launched.root.kind).toBe("pane");
    const pane = launched.root.kind === "pane" ? launched.root.id : "";
    fresh.workspace.terminal(pane)!.type("ls\r");
    await fresh.savedWorkspaces.restoreSession();
    const { tabs } = fresh.workspace.getSnapshot();
    expect(tabs).toHaveLength(3);
    expect(tabs[0]!.id).toBe(launched.id);
  });

  it("keeps the saved tab count steady over repeated terminal launches and restores", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    first.workspace.newTab(HOME_TERMINAL);
    await settle();
    expect(store.saved?.tabs).toHaveLength(2);

    // Each launch opens a terminal, and Restore session brings back the rest.
    const launchAndRestore = async (): Promise<void> => {
      const next = shell();
      await next.savedWorkspaces.restoreWorkspace(store, false);
      await next.savedWorkspaces.restoreSession();
      await settle();
      expect(next.workspace.getSnapshot().tabs).toHaveLength(2);
      expect(store.saved?.tabs).toHaveLength(2);
    };
    await launchAndRestore();
    await launchAndRestore();
    await launchAndRestore();
  });

  it("keeps the workspace held when it cannot fit, and opens it once panes are closed", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    first.workspace.newTab(HOME_TERMINAL);
    first.workspace.split("row");
    await settle();
    const savedPanes = 3;
    const kept = structuredClone(store.saved);

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(store, false);
    const launch = fresh.workspace.activeTab!;
    const launchPane = launch.root.kind === "pane" ? launch.root.id : "";
    // The person types in the launch shell, so it stays, and fills the rest.
    fresh.workspace.terminal(launchPane)!.type("ls\r");
    const toasts: string[] = [];
    fresh.onToast((message) => toasts.push(message));
    const filler: string[] = [];
    while (fresh.workspace.paneCount < MAX_PANES - 1) {
      const opened = fresh.workspace.newTab(HOME_TERMINAL);
      if (!opened.ok) break;
      filler.push(fresh.workspace.activeTab!.id);
    }
    expect(fresh.workspace.paneCount).toBe(MAX_PANES - 1);
    const tabsBefore = fresh.workspace.getSnapshot().tabs.length;

    await fresh.savedWorkspaces.restoreSession();
    // Nothing changed: no tab opened, no tab closed, still held, said why.
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(tabsBefore);
    expect(fresh.start.getSnapshot().restore).toEqual({ kind: "held" });
    expect(toasts).toHaveLength(1);
    expect(toasts[0]).toMatch(/needs 3 panes and 1 is free/u);
    await settle();
    expect(store.saved).toEqual(kept);

    // Room is made, and the same button works.
    for (const id of filler.slice(0, savedPanes)) fresh.workspace.closeTab(id);
    await fresh.savedWorkspaces.restoreSession();
    expect(fresh.start.getSnapshot().restore).toEqual({ kind: "open" });
    expect(fresh.workspace.getSnapshot().tabs.length).toBe(tabsBefore - savedPanes + 2);
    expect(toasts).toHaveLength(1);
  });

  it("counts the unused launch shell as room, since Restore session closes it", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    first.workspace.newTab(HOME_TERMINAL);
    await settle();

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(store, false);
    // Leave room for the 2 saved panes only by the launch shell giving way.
    while (fresh.workspace.paneCount < MAX_PANES - 1) {
      if (!fresh.workspace.newTab(HOME_TERMINAL).ok) break;
    }
    const toasts: string[] = [];
    fresh.onToast((message) => toasts.push(message));
    // Home first: the launch tab is the oldest, so it is not the active one.
    await fresh.savedWorkspaces.restoreSession();
    expect(toasts).toEqual([]);
    expect(fresh.start.getSnapshot().restore).toEqual({ kind: "open" });
  });

  it("opens a pane whose host was deleted after launch in an error state on Restore session", async () => {
    const hosts = fakeHosts();
    await hosts.saveHost({ label: "db", address: "prompt.test" });
    const store = fakeWorkspace();
    const first = shell(hosts);
    await first.savedWorkspaces.restoreWorkspace(store);
    const db = first.hosts.getSnapshot().view.hosts[0]!;
    first.workspace.newTab(HOME_TERMINAL, {
      kind: "host",
      hostId: db.id,
      label: db.label,
      target: db.target!,
    });
    await settle();

    const fresh = shell(hosts);
    await fresh.savedWorkspaces.restoreWorkspace(store, false);
    // Launch connects nothing: the held host pane is not open.
    expect(fresh.workspace.getSnapshot().tabs).toHaveLength(1);
    expect(fresh.workspace.focusedSpec()).toEqual({ kind: "local", project: "home" });
    await fresh.hosts.deleteHost(db.id);
    await fresh.savedWorkspaces.restoreSession();
    expect(fresh.workspace.focusedSpec()).toMatchObject({
      kind: "unavailable",
      saved: { kind: "host", hostId: db.id },
    });
    expect(fresh.hosts.getSnapshot().notice).toMatch(/1 saved host is gone/u);
  });

  it("keeps a held workspace that did not read whole, and saves nothing after Restore session", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    first.workspace.newTab(HOME_TERMINAL);
    await settle();
    const kept = structuredClone(store.saved);
    const saves = store.saves;
    const torn: WorkspacesClient = {
      ...store,
      load: async () => ({ ...(await store.load()), unreadableTabs: [kept!.tabs[0]!.id] }),
    };

    const fresh = shell();
    await fresh.savedWorkspaces.restoreWorkspace(torn, false);
    expect(fresh.start.getSnapshot().restore).toEqual({ kind: "held" });
    await fresh.savedWorkspaces.restoreSession();
    fresh.workspace.newTab(HOME_TERMINAL);
    await settle();
    expect(fresh.hosts.getSnapshot().notice).toMatch(/not saved/u);
    expect(store.saves).toBe(saves);
    expect(store.saved).toEqual(kept);
  });

  it("saves as usual when the person chose a new terminal and nothing was saved", async () => {
    const store = fakeWorkspace();
    const app = shell();
    await app.savedWorkspaces.restoreWorkspace(store, false);
    expect(app.start.getSnapshot().restore).toEqual({ kind: "none" });
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    expect(store.saved?.tabs).toHaveLength(2);
    await app.savedWorkspaces.restoreSession();
    expect(app.workspace.getSnapshot().tabs).toHaveLength(2);
  });

  it("says why Restore session cannot run", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    expect(first.start.getSnapshot().restore).toEqual({ kind: "none" });
    await settle();

    const restored = shell();
    await restored.savedWorkspaces.restoreWorkspace(store);
    expect(restored.start.getSnapshot().restore).toEqual({ kind: "open" });

    const broken = shell();
    await broken.savedWorkspaces.restoreWorkspace(
      { ...store, load: () => Promise.reject(new Error("state.db unavailable")) },
      false,
    );
    expect(broken.start.getSnapshot().restore).toEqual({
      kind: "failed",
      message: "state.db unavailable",
    });
    expect(broken.workspace.getSnapshot().tabs).toHaveLength(1);
    // What could not be read is not overwritten.
    broken.workspace.newTab(HOME_TERMINAL);
    await settle();
    expect(store.saved?.tabs).toHaveLength(1);
    expect(broken.hosts.getSnapshot().notice).toMatch(/not saved/u);
  });

  it("knows a first launch: nothing saved, nothing read wrong, no saved host", async () => {
    const empty = shell();
    const store = fakeWorkspace();
    await empty.savedWorkspaces.restoreWorkspace(store);
    expect(empty.start.getSnapshot().firstLaunch).toBe(true);
    await settle();

    // The tab it opened is kept, so the next launch is not the first.
    const next = shell();
    await next.savedWorkspaces.restoreWorkspace(store);
    expect(next.start.getSnapshot().firstLaunch).toBe(false);

    const hosts = fakeHosts();
    await hosts.saveHost({ label: "db", address: "prompt.test" });
    const withHosts = shell(hosts);
    await withHosts.savedWorkspaces.restoreWorkspace(fakeWorkspace());
    expect(withHosts.start.getSnapshot().firstLaunch).toBe(false);

    const unreadable = shell();
    await unreadable.savedWorkspaces.restoreWorkspace({
      ...fakeWorkspace(),
      load: () => Promise.reject(new Error("state.db unavailable")),
    });
    expect(unreadable.start.getSnapshot().firstLaunch).toBe(false);

    const hostsDown = shell({
      ...fakeHosts(),
      list: () => Promise.reject(new Error("hosts.toml unreadable")),
    });
    await hostsDown.savedWorkspaces.restoreWorkspace(fakeWorkspace());
    expect(hostsDown.start.getSnapshot().firstLaunch).toBe(false);
  });

  it("opens a local tab when the backend is out of reach", async () => {
    const app = shell();
    await app.savedWorkspaces.restoreWorkspace({
      ...fakeWorkspace(),
      load: () => Promise.reject(new Error("state.db unavailable")),
      save: () => Promise.reject(new Error("state.db unavailable")),
      importLegacy: () => Promise.reject(new Error("state.db unavailable")),
      onClose: () => Promise.reject(new Error("state.db unavailable")),
    });
    expect(app.workspace.focusedSpec()).toEqual({ kind: "local", project: "home" });
    expect(app.workspace.getSnapshot().tabs).toHaveLength(1);
    expect(app.hosts.getSnapshot().notice).toMatch(/could not be restored/u);
  });

  it("saves nothing after a restore that left kept tabs behind", async () => {
    const store = fakeWorkspace();
    const first = shell();
    await first.savedWorkspaces.restoreWorkspace(store);
    first.workspace.newTab(HOME_TERMINAL);
    await settle();
    const kept = structuredClone(store.saved);
    const saves = store.saves;

    // The store refuses what it holds, or a tab does not read back.
    const restoreWith = async (client: WorkspacesClient) => {
      const fresh = shell();
      await fresh.savedWorkspaces.restoreWorkspace(client);
      expect(fresh.workspace.getSnapshot().tabs.length).toBeGreaterThan(0);
      fresh.workspace.newTab(HOME_TERMINAL);
      await settle();
      expect(fresh.hosts.getSnapshot().notice).toMatch(/not saved/u);
    };
    await restoreWith({ ...store, load: () => Promise.reject(new Error("panes: at most 64")) });
    await restoreWith({
      ...store,
      load: async () => ({ ...(await store.load()), unreadableTabs: [kept!.tabs[0]!.id] }),
    });
    expect(store.saves).toBe(saves);
    expect(store.saved).toEqual(kept);
  });

  it("hands its last change to the backend before the window closes", async () => {
    const store = fakeWorkspace();
    const app = shell();
    await app.savedWorkspaces.restoreWorkspace(store);
    await settle();
    // Changed, then closed in the same turn: the close waits for the save.
    app.workspace.newTab(HOME_TERMINAL);
    app.workspace.split("row");
    await store.close();
    expect(store.saved?.tabs).toHaveLength(2);
    expect(store.saved?.tabs[1]?.tree.kind).toBe("split");
  });

  it("closes only after the changes made while its last save was on its way", async () => {
    const store = fakeWorkspace();
    const app = shell();
    await app.savedWorkspaces.restoreWorkspace(store);
    await settle();
    const releaseFirst = store.holdSaves();
    app.workspace.newTab(HOME_TERMINAL);
    await settle();
    // The close starts while that save is still with the backend, and the
    // layout changes once more before it lands.
    let closed = false;
    const closing = store.close().then(() => {
      closed = true;
    });
    const releaseSecond = store.holdSaves();
    app.workspace.split("row");
    releaseFirst();
    await settle();
    expect(closed).toBe(false);
    releaseSecond();
    await closing;
    expect(store.saved?.tabs).toHaveLength(2);
    expect(store.saved?.tabs[1]?.tree.kind).toBe("split");
  });

  it("does not save the tabs it closes when it goes away", async () => {
    const store = fakeWorkspace();
    const app = shell();
    await app.savedWorkspaces.restoreWorkspace(store);
    await settle();
    const saves = store.saves;
    app.dispose();
    await settle();
    expect(store.saves).toBe(saves);
    expect(store.saved?.tabs).toHaveLength(1);
  });
});

describe("Workbench sync", () => {
  it("opens sync from the palette and retries a connect once reviews are done", async () => {
    const made = new Workbench({
      sessions: fakeSessions,
      hosts: fakeHosts(),
      vault: fakeVault(),
      sync: fakeSync(),
      settings: fakeSettings(),
      userAgent: "test",
      storage: localStorage,
      root: document.documentElement,
      clipboard: undefined,
    });
    shells.push(made);
    expect(made.sync).toBeDefined();
    made.commands.run("sync.open");
    const settings = made.settings.controller;
    expect(settings.request?.group).toBe("security");
    settings.close();
    let retried = 0;
    made.hostActions.reviewSyncThen(() => (retried += 1), "db");
    expect(settings.request?.group).toBe("security");
    // Another host accepted: the connect to `db` still waits.
    made.hostActions.syncReviewed(["web"]);
    expect([settings.request?.group, retried]).toEqual(["security", 0]);
    made.hostActions.syncReviewed(["web", "db"]);
    expect([settings.request, retried]).toEqual([undefined, 1]);
    // Closing without finishing drops the retry.
    made.hostActions.reviewSyncThen(() => (retried += 1), "db");
    settings.close();
    made.hostActions.syncReviewed(["db"]);
    expect(retried).toBe(1);
  });
});
