// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";

import { fakeSessions } from "@/ipc/fake.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeLayout } from "@/ipc/fake-layout.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import type { InspectorSpec, LayoutClient, SidebarSpec } from "@/ipc/layout.ts";
import { hostKey } from "@/features/hosts/tree-state.ts";
import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { type LayoutNode, paneIds } from "@/features/workspace/layout.ts";

import { Workbench } from "@/app/workbench.ts";

const LEGACY = "tauminus.sidebar";
const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
  localStorage.removeItem(LEGACY);
});

function shell(layout: LayoutClient | undefined, storage: Storage = localStorage): Workbench {
  const made = new Workbench({
    sessions: fakeSessions,
    hosts: fakeHosts(),
    ...(layout ? { layout } : {}),
    vault: fakeVault(),
    userAgent: "test",
    storage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(made);
  return made;
}

/** A layout whose sidebar reads and saves wait until the test lets them go. */
function heldLayout() {
  const inner = fakeLayout();
  const waiting: (() => void)[] = [];
  const written: SidebarSpec[] = [];
  let reads: ((value: SidebarSpec | null) => void) | undefined;
  const client: LayoutClient = {
    ...inner,
    sidebar: () =>
      new Promise((resolve) => {
        reads = resolve;
      }),
    saveSidebar: (spec) =>
      new Promise((resolve) => {
        waiting.push(() => {
          written.push(spec);
          resolve();
        });
      }),
  };
  return {
    client,
    written,
    answer: (value: SidebarSpec | null) => reads?.(value),
    /** Lets the oldest waiting save finish. */
    release: async () => {
      waiting.shift()?.();
      await new Promise((r) => setTimeout(r, 0));
    },
    get pending() {
      return waiting.length;
    },
  };
}

describe("Workbench sidebar", () => {
  it("retries a failed phone tree read on the next visit", async () => {
    const layout = fakeLayout();
    await layout.saveOpenBranches({ hostsOpen: false, projectsOpen: false, flipped: [] }, "phone");
    const reads = vi.spyOn(layout, "openBranches").mockRejectedValueOnce(new Error("unavailable"));
    const app = shell(layout);
    app.windowLayout.selectDeviceLayout("phone");
    await app.windowLayout.loadDeviceTree();
    expect(app.tree.isOpen(hostKey(null))).toBe(true);
    app.windowLayout.selectDeviceLayout("desktop");
    await app.windowLayout.loadDeviceTree();
    app.windowLayout.selectDeviceLayout("phone");
    await app.windowLayout.loadDeviceTree();
    expect(app.tree.isOpen(hostKey(null))).toBe(false);
    expect(reads.mock.calls).toEqual([["phone"], ["desktop"], ["phone"]]);
  });

  it("keeps desktop panel settings when resetting the phone layout", async () => {
    const layout = fakeLayout();
    await layout.saveSidebar({ form: "rail", width: 350 });
    await layout.saveInspector({ width: 400 });
    const app = shell(layout);
    app.windowLayout.selectDeviceLayout("phone");
    await app.windowLayout.resetLayout();
    expect(await layout.sidebar()).toEqual({ form: "rail", width: 350 });
    expect(await layout.inspector()).toEqual({ width: 400 });
  });

  it("loads this device's sidebar from state.db, clamped", async () => {
    const layout = fakeLayout();
    await layout.saveSidebar({ form: "rail", width: 300 });
    const app = shell(layout);
    expect(app.getState().sidebar).toEqual({ form: "tree", width: 232 });
    await app.windowLayout.loadSidebar();
    expect(app.getState().sidebar).toEqual({ form: "rail", width: 300 });
  });

  it("clamps a corrupt saved width instead of hiding the sidebar", async () => {
    const corrupt: LayoutClient = {
      ...fakeLayout(),
      sidebar: async () => ({ form: "tree", width: 9000 }),
    };
    const app = shell(corrupt);
    await app.windowLayout.loadSidebar();
    expect(app.getState().sidebar).toEqual({ form: "tree", width: 420 });
    const unknown: LayoutClient = {
      ...fakeLayout(),
      // An older or edited store; the type allows no such form.
      sidebar: async () => JSON.parse('{"form":"hidden","width":10}'),
    };
    const other = shell(unknown);
    await other.windowLayout.loadSidebar();
    expect(other.getState().sidebar).toEqual({ form: "tree", width: 232 });
  });

  it("moves an older build's hidden sidebar into state.db once, as the rail", async () => {
    localStorage.setItem(LEGACY, "0");
    const layout = fakeLayout();
    const app = shell(layout);
    expect(app.getState().sidebar).toEqual({ form: "rail", width: 232 });
    await app.windowLayout.loadSidebar();
    await expect.poll(() => layout.sidebar()).toEqual({ form: "rail", width: 232 });
    // The old key is read, never written.
    app.windowLayout.setSidebarForm("tree");
    expect(localStorage.getItem(LEGACY)).toBe("0");
    // Once state.db holds a sidebar, the old key no longer counts.
    await expect.poll(() => layout.sidebar()).toEqual({ form: "tree", width: 232 });
    const again = shell(layout);
    await again.windowLayout.loadSidebar();
    expect(again.getState().sidebar.form).toBe("tree");
  });

  it("starts with the tree when an older build left the sidebar shown or nothing", async () => {
    localStorage.setItem(LEGACY, "1");
    const layout = fakeLayout();
    const app = shell(layout);
    await app.windowLayout.loadSidebar();
    expect(app.getState().sidebar).toEqual({ form: "tree", width: 232 });
    await expect.poll(() => layout.sidebar()).toEqual({ form: "tree", width: 232 });
  });

  it("keeps a change made while the sidebar loads", async () => {
    const held = heldLayout();
    const app = shell(held.client);
    const loading = app.windowLayout.loadSidebar();
    app.windowLayout.setSidebar({ form: "tree", width: 320 });
    held.answer({ form: "rail", width: 200 });
    await loading;
    expect(app.getState().sidebar).toEqual({ form: "tree", width: 320 });
  });

  it("says why when the sidebar cannot be read or saved, and keeps it showing", async () => {
    const layout = fakeLayout();
    layout.fail(true);
    const app = shell(layout);
    await app.windowLayout.loadSidebar();
    expect(app.hosts.getSnapshot().notice).toMatch(/^The sidebar layout could not be read: /u);
    expect(app.getState().sidebar).toEqual({ form: "tree", width: 232 });
    app.windowLayout.setSidebarForm("rail");
    expect(app.getState().sidebar.form).toBe("rail");
    await expect
      .poll(() => app.hosts.getSnapshot().notice)
      .toMatch(/^The sidebar layout could not be saved: /u);
  });

  it("writes the same layout again after a failed save, and only then", async () => {
    const layout = fakeLayout();
    const app = shell(layout);
    layout.fail(true);
    app.windowLayout.setSidebar({ form: "tree", width: 300 });
    await expect
      .poll(() => app.hosts.getSnapshot().notice)
      .toMatch(/^The sidebar layout could not be saved: /u);
    layout.fail(false);
    app.windowLayout.setSidebar({ form: "tree", width: 300 });
    await expect.poll(() => layout.saves).toBe(1);
    expect(await layout.sidebar()).toEqual({ form: "tree", width: 300 });
    // Saved now, so the same layout again writes nothing.
    app.windowLayout.setSidebar({ form: "tree", width: 300 });
    await new Promise((r) => setTimeout(r, 0));
    expect(layout.saves).toBe(1);
  });

  it("clamps a width it sets, and writes saves one at a time, keeping only the latest waiting one", async () => {
    const held = heldLayout();
    const app = shell(held.client);
    app.windowLayout.setSidebar({ form: "tree", width: 9000 });
    expect(app.getState().sidebar).toEqual({ form: "tree", width: 420 });
    app.windowLayout.setSidebar({ form: "tree", width: 300 });
    app.windowLayout.setSidebar({ form: "rail", width: 300 });
    app.windowLayout.setSidebar({ form: "tree", width: 250 });
    // One save runs; the rest wait as one.
    expect(held.pending).toBe(1);
    await held.release();
    expect(held.pending).toBe(1);
    await held.release();
    expect(held.written).toEqual([
      { form: "tree", width: 420 },
      { form: "tree", width: 250 },
    ]);
    expect(held.pending).toBe(0);
    // The same layout again saves nothing.
    app.windowLayout.setSidebar({ form: "tree", width: 250 });
    expect(held.pending).toBe(0);
  });

  it("toggles between the tree and the rail, or the sheet of a narrow window", () => {
    const layout = fakeLayout();
    const app = shell(layout);
    app.windowLayout.setFrameMode("wide");
    app.windowLayout.toggleSidebar();
    expect(app.getState().sidebar.form).toBe("rail");
    app.windowLayout.toggleSidebar();
    expect(app.getState().sidebar.form).toBe("tree");
    app.windowLayout.setFrameMode("narrow");
    app.windowLayout.toggleSidebar();
    expect(app.getState().navSheet).toBe(true);
    expect(app.getState().sidebar.form).toBe("tree");
    app.windowLayout.toggleSidebar();
    expect(app.getState().navSheet).toBe(false);
    // showTree opens the sheet in a narrow window and docks the tree elsewhere.
    app.windowLayout.setSidebarForm("rail");
    app.windowLayout.showTree();
    expect(app.getState().navSheet).toBe(true);
    expect(app.getState().sidebar.form).toBe("rail");
    app.windowLayout.setFrameMode("medium");
    expect(app.getState().navSheet).toBe(false);
    app.windowLayout.showTree();
    expect(app.getState().sidebar.form).toBe("tree");
  });

  it("holds the tree for Add host until its editor closes, in the sheet of a narrow window", () => {
    const app = shell(fakeLayout());
    app.windowLayout.setFrameMode("wide");
    app.windowLayout.setSidebarForm("rail");
    app.hostActions.addHost();
    expect(app.getState()).toMatchObject({ addingHost: true, navSheet: false });
    // The user's form is kept for when the editor closes.
    expect(app.getState().sidebar.form).toBe("rail");
    app.hostActions.addHostDone();
    expect(app.getState().addingHost).toBe(false);
    app.windowLayout.setFrameMode("narrow");
    app.hostActions.addHost();
    expect(app.getState()).toMatchObject({ addingHost: true, navSheet: true });
  });

  it("opens Add host on the list of ~/.ssh/config from the palette's import", () => {
    const app = shell(fakeLayout());
    app.windowLayout.setFrameMode("wide");
    expect(app.getState().addHostMode).toBe("create");
    app.commands.run("hosts.import");
    expect(app.getState()).toMatchObject({ addingHost: true, addHostMode: "sshConfig" });
    app.hostActions.addHostDone();
    // An Add host asked while one is open changes nothing; the next opens as asked.
    app.hostActions.addHost();
    expect(app.getState().addHostMode).toBe("create");
  });
});

/** A layout whose Inspector saves wait until the test lets them go. */
function heldInspector() {
  const inner = fakeLayout();
  const waiting: (() => void)[] = [];
  const written: InspectorSpec[] = [];
  let reads: ((value: InspectorSpec | null) => void) | undefined;
  const client: LayoutClient = {
    ...inner,
    inspector: () =>
      new Promise((resolve) => {
        reads = resolve;
      }),
    saveInspector: (spec) =>
      new Promise((resolve) => {
        waiting.push(() => {
          written.push(spec);
          resolve();
        });
      }),
  };
  return {
    client,
    written,
    answer: (value: InspectorSpec | null) => reads?.(value),
    release: async () => {
      waiting.shift()?.();
      await new Promise((r) => setTimeout(r, 0));
    },
    get pending() {
      return waiting.length;
    },
  };
}

describe("Workbench Inspector width", () => {
  it("loads this device's width from state.db, and keeps the default when none was saved", async () => {
    const layout = fakeLayout();
    const fresh = shell(layout);
    await fresh.windowLayout.loadInspector();
    expect(fresh.getState().inspectorWidth).toBe(248);
    // Nothing is written for a width nobody chose.
    expect(layout.saves).toBe(0);
    await layout.saveInspector({ width: 400 });
    const app = shell(layout);
    await app.windowLayout.loadInspector();
    expect(app.getState().inspectorWidth).toBe(400);
  });

  it("falls back to the default for a corrupt record, with no error shown", async () => {
    const corrupt: LayoutClient = {
      ...fakeLayout(),
      // An older or edited store; the type allows no such width.
      inspector: async () => JSON.parse('{"width":"wide"}'),
    };
    const app = shell(corrupt);
    await app.windowLayout.loadInspector();
    expect(app.getState().inspectorWidth).toBe(248);
    expect(app.hosts.getSnapshot().notice).toBeUndefined();
    const wide: LayoutClient = { ...fakeLayout(), inspector: async () => ({ width: 9000 }) };
    const clamped = shell(wide);
    await clamped.windowLayout.loadInspector();
    expect(clamped.getState().inspectorWidth).toBe(460);
  });

  it("keeps a change made while the width loads", async () => {
    const held = heldInspector();
    const app = shell(held.client);
    const loading = app.windowLayout.loadInspector();
    app.windowLayout.setInspectorWidth(380);
    held.answer({ width: 240 });
    await loading;
    expect(app.getState().inspectorWidth).toBe(380);
  });

  it("writes the same width again after a failed save, and only then", async () => {
    const layout = fakeLayout();
    const app = shell(layout);
    layout.fail(true);
    app.windowLayout.setInspectorWidth(400);
    await expect
      .poll(() => app.hosts.getSnapshot().notice)
      .toMatch(/^The Inspector layout could not be saved: /u);
    layout.fail(false);
    app.windowLayout.setInspectorWidth(400);
    await expect.poll(() => layout.saves).toBe(1);
    expect(await layout.inspector()).toEqual({ width: 400 });
    app.windowLayout.setInspectorWidth(400);
    await new Promise((r) => setTimeout(r, 0));
    expect(layout.saves).toBe(1);
  });

  it("clamps a width it sets to 200 to 460, and writes saves one at a time, keeping only the latest waiting one", async () => {
    const held = heldInspector();
    const app = shell(held.client);
    app.windowLayout.setInspectorWidth(9000);
    expect(app.getState().inspectorWidth).toBe(460);
    app.windowLayout.setInspectorWidth(10);
    expect(app.getState().inspectorWidth).toBe(200);
    app.windowLayout.setInspectorWidth(300);
    expect(held.pending).toBe(1);
    await held.release();
    await held.release();
    expect(held.written).toEqual([{ width: 460 }, { width: 300 }]);
    app.windowLayout.setInspectorWidth(300);
    expect(held.pending).toBe(0);
  });

  it("says why when the width cannot be read or saved, and keeps the Inspector showing", async () => {
    const layout = fakeLayout();
    layout.fail(true);
    const app = shell(layout);
    await app.windowLayout.loadInspector();
    expect(app.hosts.getSnapshot().notice).toMatch(/^The Inspector layout could not be read: /u);
    expect(app.getState().inspectorWidth).toBe(248);
    app.windowLayout.setInspectorWidth(400);
    expect(app.getState().inspectorWidth).toBe(400);
    await expect
      .poll(() => app.hosts.getSnapshot().notice)
      .toMatch(/^The Inspector layout could not be saved: /u);
  });
});

/** Every split's sizes in `node`, depth first. */
function splitSizes(node: LayoutNode): number[][] {
  return node.kind === "pane" ? [] : [[...node.sizes], ...node.children.flatMap(splitSizes)];
}

function createSplitTab(target: Workbench, savedId: string) {
  target.workspace.openTemplate(
    {
      kind: "split",
      direction: "row",
      sizes: [40, 60],
      children: [
        { kind: "pane", spec: undefined },
        { kind: "pane", spec: undefined },
      ],
    },
    HOME_TERMINAL,
    { savedId, restored: true },
  );
  return target.workspace.activeTab!;
}

function resizeActiveSplit(target: Workbench, width: number): void {
  const active = target.workspace.activeTab!;
  if (active.root.kind !== "split") throw new Error("expected a split");
  target.workspace.resize(active.id, active.root.id, [width, 100 - width]);
}

async function openNamedSplit(target: Workbench, id: string): Promise<void> {
  target.savedWorkspaces.setWorkspaceAction("open");
  expect(await target.savedWorkspaces.openNamedWorkspace(id)).toBe(true);
  target.savedWorkspaces.setWorkspaceAction(undefined);
}

function activePaneNames(target: Workbench) {
  return paneIds(target.workspace.activeTab!.root).map((pane) => target.workspace.paneName(pane));
}

it("restores each named split's device sizes after later edits and restart (#916)", async () => {
  const storage = sessionStorage;
  storage.clear();
  const store = fakeWorkspace({ storage });
  const app = shell(fakeLayout({ storage }));
  await app.savedWorkspaces.restoreWorkspace(store);
  createSplitTab(app, "build");
  const sizes = (target: Workbench) => splitSizes(target.workspace.activeTab!.root);
  const [build, review] = paneIds(app.workspace.activeTab!.root);
  app.workspace.renamePane(build!, "Build");
  app.workspace.renamePane(review!, "Review");
  resizeActiveSplit(app, 37);
  const saving = app.savedWorkspaces.saveNamedWorkspace("Left");
  app.workspace.renamePane(review!, "Deploy");
  resizeActiveSplit(app, 63);
  await saving;
  app.windowLayout.setFrameMode("narrow");
  expect(sizes(app)).toEqual([[40, 60]]);
  resizeActiveSplit(app, 72);
  await app.savedWorkspaces.saveNamedWorkspace("Right");
  const [left, right] = await store.listNamed();
  resizeActiveSplit(app, 80);
  await openNamedSplit(app, left!.id);
  expect(sizes(app)).toEqual([[40, 60]]);
  app.windowLayout.setFrameMode("wide");
  expect(sizes(app)).toEqual([[37, 63]]);
  expect(activePaneNames(app)).toEqual(["Build", "Review"]);
  await openNamedSplit(app, right!.id);
  expect(sizes(app)).toEqual([[63, 37]]);
  expect(activePaneNames(app)).toEqual(["Build", "Deploy"]);
  expect(splitSizes(app.workspace.getSharedSnapshot().tabs[1]!.root)).toEqual([[40, 60]]);
  app.windowLayout.setFrameMode("narrow");
  expect(sizes(app)).toEqual([[72, 28]]);
  resizeActiveSplit(app, 85);
  await store.close();
  app.dispose();

  const fresh = shell(fakeLayout({ storage }));
  await fresh.savedWorkspaces.restoreWorkspace(fakeWorkspace({ storage }));
  await expect.poll(() => sizes(fresh)).toEqual([[63, 37]]);
  fresh.windowLayout.setFrameMode("narrow");
  await expect.poll(() => sizes(fresh)).toEqual([[85, 15]]);
  await openNamedSplit(fresh, right!.id);
  expect(sizes(fresh)).toEqual([[72, 28]]);
  expect(activePaneNames(fresh)).toEqual(["Build", "Deploy"]);
  fresh.windowLayout.setFrameMode("wide");
  expect(sizes(fresh)).toEqual([[63, 37]]);
  await openNamedSplit(fresh, left!.id);
  expect(sizes(fresh)).toEqual([[37, 63]]);
  expect(activePaneNames(fresh)).toEqual(["Build", "Review"]);
  await fresh.workspace.drainPaneRatios();
  storage.clear();
});

const tmuxSession = {
  kind: "runtime",
  hostId: "web",
  label: "web",
  key: { instance: "tmux:4242:1700000000", runtimeId: "$3" },
  witness: 1700000005,
} as const;

it.each([
  ["column", [37, 63], [37, 63], [37, 63]],
  ["row", [20, 30, 50], [40, 60], [20, 30, 50]],
] as const)(
  "keeps the %s shares when a named layout saves one attachment per session",
  async (direction, live, saved, expanded) => {
    const store = fakeWorkspace();
    const app = shell(fakeLayout());
    await app.savedWorkspaces.restoreWorkspace(store);
    const ws = app.workspace;
    ws.split(direction, tmuxSession);
    const tab = ws.activeTab!;
    ws.splitIn(tab.id, tab.focused, "row", { ...tmuxSession, window: 1 });
    const windowKey = (pane: string) => {
      const i = paneIds(ws.activeTab!.root).indexOf(pane);
      return i > 0 ? String(i - 1) : undefined;
    };
    vi.spyOn(app.runtimeTabs, "windowKey").mockImplementation(windowKey);
    ws.resize(tab.id, tab.root.id, live);
    await app.savedWorkspaces.saveNamedWorkspace("Mixed");
    const [copy] = await store.listNamed();
    await openNamedSplit(app, copy!.id);
    const restored = ws.activeTab!;
    expect(restored.focused).not.toBe(tab.focused);
    expect(splitSizes(restored.root)).toEqual([saved]);
    expect(restored.focused).toBe(paneIds(restored.root)[1]);
    ws.splitIn(restored.id, restored.focused, "row", { ...tmuxSession, window: 1 });
    await ws.restoreWindowRatios(restored.focused, windowKey);
    expect(splitSizes(ws.activeTab!.root)[0]).toEqual(expanded);
    await ws.drainPaneRatios();
  },
);

it.each([
  ["column", [37, 63], [64, 36], [72, 28]],
  ["row", [20, 30, 50], [64, 18, 18], [72, 12, 16]],
] as const)(
  "keeps a resize during reattachment before the host reports its windows (%s)",
  async (direction, desktop, edited, phone) => {
    const store = fakeWorkspace();
    const app = shell(fakeLayout());
    await app.savedWorkspaces.restoreWorkspace(store);
    const ws = app.workspace;
    const windowKey = (pane: string) => {
      const i = paneIds(ws.activeTab!.root).indexOf(pane);
      return i > 0 ? String(i - 1) : undefined;
    };
    vi.spyOn(app.runtimeTabs, "windowKey").mockImplementation(windowKey);
    ws.split(direction, tmuxSession);
    const tab = ws.activeTab!;
    ws.splitIn(tab.id, tab.focused, "row", { ...tmuxSession, window: 1 });
    ws.resize(tab.id, tab.root.id, desktop);
    ws.setLayoutClass("phone");
    ws.resize(tab.id, tab.root.id, phone);
    await app.savedWorkspaces.saveNamedWorkspace("Before discovery");
    const [copy] = await store.listNamed();
    ws.setLayoutClass("desktop");
    await openNamedSplit(app, copy!.id);
    const restored = ws.activeTab!;
    ws.resize(restored.id, restored.root.id, [64, 36]);
    ws.splitIn(restored.id, restored.focused, "row", { ...tmuxSession, window: 1 });
    await ws.restoreWindowRatios(restored.focused, windowKey);
    expect(splitSizes(ws.activeTab!.root)[0]).toEqual(edited);
    ws.setLayoutClass("phone");
    expect(splitSizes(ws.activeTab!.root)[0]).toEqual(phone);
    await ws.drainPaneRatios();
  },
);

it.each([0, 1])(
  "keeps the local pane's share when tmux returns window %i first in an interleaved row (#916)",
  async (firstWindow) => {
    const store = fakeWorkspace();
    const app = shell(fakeLayout());
    await app.savedWorkspaces.restoreWorkspace(store);
    const ws = app.workspace;
    const local = ws.activeTab!.focused;
    ws.renamePane(local, "Build");
    ws.split("row", tmuxSession);
    const tab = ws.activeTab!;
    const second = ws.splitIn(tab.id, tab.focused, "row", { ...tmuxSession, window: 1 });
    ws.focusPane(local);
    ws.movePane("right");
    vi.spyOn(app.runtimeTabs, "windowKey").mockImplementation((id) =>
      id === tab.focused ? "0" : id === second.pane ? "1" : undefined,
    );
    ws.resize(tab.id, tab.root.id, [20, 30, 50]);
    ws.setLayoutClass("phone");
    ws.resize(tab.id, tab.root.id, [12, 72, 16]);
    await app.savedWorkspaces.saveNamedWorkspace("Interleaved");
    const [copy] = await store.listNamed();
    ws.setLayoutClass("desktop");
    await openNamedSplit(app, copy!.id);
    const restored = ws.activeTab!;
    const [anchor, build] = paneIds(restored.root);
    // The temporary row grows from [session, local] to [first, other, local].
    ws.resize(restored.id, restored.root.id, [46, 54]);
    const other = ws.splitIn(restored.id, anchor!, "row", {
      ...tmuxSession,
      window: 1 - firstWindow,
    });
    const windows = firstWindow === 0 ? [anchor, other.pane] : [other.pane, anchor];
    await ws.restoreWindowRatios(anchor!, (id) =>
      id === build ? undefined : String(windows.indexOf(id)),
    );
    expect(paneIds(ws.activeTab!.root)).toEqual([windows[0], build, windows[1]]);
    expect(ws.paneName(build!)).toBe("Build");
    expect(ws.activeTab!.root).toMatchObject({ direction: "row", sizes: [23, 54, 23] });
    ws.setLayoutClass("phone");
    expect(splitSizes(ws.activeTab!.root)).toEqual([[12, 72, 16]]);
    await ws.drainPaneRatios();
  },
);

it.each(["nested", "main"] as const)(
  "keeps a resize during reattachment scoped to the edited split and device (%s)",
  async (choice) => {
    const store = fakeWorkspace();
    const app = shell(fakeLayout());
    await app.savedWorkspaces.restoreWorkspace(store);
    const ws = app.workspace;
    const windowKey = (pane: string) => {
      const i = paneIds(ws.activeTab!.root).indexOf(pane);
      if (choice === "main") return i < 2 ? String(i) : undefined;
      return i > 0 ? String(i - 1) : undefined;
    };
    vi.spyOn(app.runtimeTabs, "windowKey").mockImplementation(windowKey);
    if (choice === "main") ws.newTab(HOME_TERMINAL, tmuxSession);
    else ws.split("column", tmuxSession);
    const first = ws.activeTab!;
    if (choice === "main") ws.split("row", { kind: "local", project: "home" });
    ws.splitIn(first.id, first.focused, "row", { ...tmuxSession, window: 1 });
    if (choice === "main") ws.arrange("main");
    else ws.movePane("right");
    const root = ws.activeTab!.root;
    if (root.kind !== "split") throw new Error("expected a split");
    const inner = root.children[1]!;
    ws.resize(first.id, root.id, [37, 63]);
    ws.resize(first.id, inner.id, [40, 60]);
    ws.setLayoutClass("phone");
    ws.resize(first.id, root.id, [72, 28]);
    ws.resize(first.id, inner.id, [65, 35]);
    await app.savedWorkspaces.saveNamedWorkspace("Nested session");
    ws.setLayoutClass("desktop");
    const [copy] = await store.listNamed();
    await openNamedSplit(app, copy!.id);
    const restored = ws.activeTab!;
    const anchor = choice === "main" ? paneIds(restored.root)[0]! : restored.focused;
    const second = ws.splitIn(restored.id, anchor, "row", { ...tmuxSession, window: 1 });
    const applying = ws.restoreWindowRatios(
      anchor,
      choice === "main"
        ? windowKey
        : (pane) => (pane === anchor ? "1" : pane === second.pane ? "0" : undefined),
    );
    ws.resize(restored.id, restored.root.id, choice === "main" ? [64, 22, 14] : [64, 36]);
    await applying;
    expect(paneIds(ws.activeTab!.root)[1]).toBe(second.pane);
    expect(splitSizes(ws.activeTab!.root)).toEqual([
      [64, 36],
      [40, 60],
    ]);
    ws.setLayoutClass("phone");
    expect(splitSizes(ws.activeTab!.root)).toEqual([
      [72, 28],
      [65, 35],
    ]);
    await ws.drainPaneRatios();
  },
);

it("combines nested row shares when reopening a named layout collapses a session window", async () => {
  const store = fakeWorkspace();
  const app = shell(fakeLayout());
  await app.savedWorkspaces.restoreWorkspace(store);
  const ws = app.workspace;
  ws.newTab(HOME_TERMINAL, tmuxSession);
  const first = ws.activeTab!;
  ws.split("row", { kind: "local", project: "home" });
  ws.splitIn(first.id, first.focused, "row", { ...tmuxSession, window: 1 });
  ws.arrange("main");
  ws.split("row");
  const root = ws.activeTab!.root;
  const side = root.kind === "split" && root.children[1];
  if (!side || side.kind !== "split") throw new Error("expected stacked side panes");
  ws.resize(first.id, root.id, [37, 63]);
  ws.resize(first.id, side.children[1]!.id, [40, 60]);
  await app.savedWorkspaces.saveNamedWorkspace("Main and side");
  const [copy] = await store.listNamed();
  await openNamedSplit(app, copy!.id);
  const restored = ws.activeTab!;
  expect(splitSizes(restored.root)).toEqual([[37, 25.2, 37.8]]);
  app.windowLayout.setFrameMode("narrow");
  expect(splitSizes(ws.activeTab!.root)).toEqual([[60, 20, 20]]);
  ws.splitIn(restored.id, paneIds(restored.root)[0]!, "row", { ...tmuxSession, window: 1 });
  expect(splitSizes(ws.activeTab!.root)).toEqual([[30, 30, 20, 20]]);
  app.windowLayout.setFrameMode("wide");
  expect(splitSizes(ws.activeTab!.root)).toEqual([[18.5, 18.5, 25.2, 37.8]]);
  await ws.drainPaneRatios();
});

it("isolates both tabs' split sizes by device class through a pending save and restart", async () => {
  const storage = sessionStorage;
  const inner = fakeLayout({ storage });
  let release!: () => void;
  const hold = new Promise<void>((done) => {
    release = done;
  });
  let first = true;
  const app = shell({
    ...inner,
    savePaneRatios: async (...args) => {
      if (first) {
        first = false;
        await hold;
      }
      await inner.savePaneRatios(...args);
    },
  });
  const a = createSplitTab(app, "layout-test-a");
  const b = createSplitTab(app, "layout-test-b");
  const resize = (id: string, size: number) => {
    const root = app.workspace.tab(id)!.root;
    if (root.kind !== "split") throw new Error("expected split");
    app.workspace.resize(id, root.id, [size, 100 - size]);
  };
  const sizes = (target: Workbench) =>
    target.workspace.getSnapshot().tabs.map((tab) => splitSizes(tab.root));
  const panes = app.workspace.getSnapshot().tabs.flatMap((tab) => paneIds(tab.root));
  expect(sizes(app)).toEqual([[[40, 60]], [[40, 60]]]);
  resize(a.id, 25);
  resize(b.id, 35);
  app.windowLayout.setFrameMode("narrow");
  expect(sizes(app)).toEqual([[[40, 60]], [[40, 60]]]);
  resize(a.id, 65);
  resize(b.id, 75);
  app.windowLayout.setFrameMode("wide");
  expect(sizes(app)).toEqual([[[25, 75]], [[35, 65]]]);
  release();
  await app.workspace.drainPaneRatios();
  expect(app.workspace.getSharedSnapshot().tabs.map((t) => splitSizes(t.root))).toEqual([
    [[40, 60]],
    [[40, 60]],
  ]);
  const reloaded = shell(fakeLayout({ storage }));
  createSplitTab(reloaded, a.id);
  createSplitTab(reloaded, b.id);
  await expect.poll(() => sizes(reloaded)).toEqual([[[25, 75]], [[35, 65]]]);
  reloaded.windowLayout.setFrameMode("narrow");
  await expect.poll(() => sizes(reloaded)).toEqual([[[65, 35]], [[75, 25]]]);
  await reloaded.windowLayout.resetLayout();
  expect(sizes(reloaded)).toEqual([[[50, 50]], [[50, 50]]]);
  reloaded.windowLayout.setFrameMode("wide");
  expect(sizes(reloaded)).toEqual([[[25, 75]], [[35, 65]]]);
  app.workspace.split("column");
  expect(app.workspace.getSnapshot().tabs.flatMap((t) => paneIds(t.root))).toEqual(
    expect.arrayContaining(panes),
  );
  expect(splitSizes(app.workspace.tab(b.id)!.root)).toEqual([
    [35, 65],
    [50, 50],
  ]);
  app.windowLayout.setFrameMode("narrow");
  expect(splitSizes(app.workspace.tab(b.id)!.root)).toEqual([
    [75, 25],
    [50, 50],
  ]);
  expect(splitSizes(app.workspace.tab(a.id)!.root)).toEqual([[65, 35]]);
  await app.workspace.drainPaneRatios();
  storage.removeItem("e2e.tauminus.paneRatios.desktop");
  storage.removeItem("e2e.tauminus.paneRatios.phone");
});

it("merges pending resizes after a failed ratio read and suppresses a superseded reset", async () => {
  const backing = fakeLayout();
  await backing.savePaneRatios("desktop", "saved", { "root:row(p,p)": [30, 70] });
  let reads = 0;
  const writes: string[] = [];
  let release!: () => void;
  const parked = new Promise<void>((resolve) => {
    release = resolve;
  });
  const app = shell({
    ...backing,
    paneRatios: async (device) => {
      if (++reads === 1) throw new Error("read unavailable");
      return backing.paneRatios(device);
    },
    savePaneRatios: async (device, tab, ratios) => {
      writes.push(tab);
      await parked;
      await backing.savePaneRatios(device, tab, ratios);
    },
  });
  createSplitTab(app, "saved");
  const other = createSplitTab(app, "other");
  if (other.root.kind !== "split") throw new Error("expected split");
  const toasts: string[] = [];
  app.onToast((message) => toasts.push(message));
  app.workspace.resize(other.id, other.root.id, [20, 80]);
  await expect.poll(() => writes.length).toBe(1);
  expect(splitSizes(app.workspace.tab("saved")!.root)).toEqual([[30, 70]]);
  const reset = app.windowLayout.resetLayout();
  app.workspace.resize(other.id, other.root.id, [45, 55]);
  release();
  await reset;
  await app.workspace.drainPaneRatios();
  expect(toasts.filter((t) => t.startsWith("Layout reset"))).toEqual([]);
  expect((await backing.paneRatios("desktop"))["other"]).toEqual({ "root:row(p,p)": [45, 55] });
});

it("keeps a live launch pane when a restored tab claims its legacy ID", async () => {
  const layout = fakeLayout();
  const app = shell(layout);
  app.workspace.newTab(HOME_TERMINAL, undefined, { savedId: "tab-2" });
  const launch = app.workspace.activeTab!;
  const [pane] = paneIds(launch.root);
  const terminal = app.workspace.terminal(pane!);
  terminal!.type("pwd\r");
  await layout.savePaneRatios("desktop", "tab-2", { "root:row(p,p)": [35, 65] });
  createSplitTab(app, "tab-2");
  const [live, saved] = app.workspace.getSnapshot().tabs;
  expect(saved?.id).toBe("tab-2");
  expect(live?.id).not.toBe(saved?.id);
  expect(paneIds(live!.root)).toEqual([pane]);
  expect(app.workspace.terminal(pane!)).toBe(terminal);
  expect(app.workspace.getSnapshot().activeTabId).toBe(saved?.id);
  await expect.poll(() => splitSizes(app.workspace.tab("tab-2")!.root)).toEqual([[35, 65]]);
});

describe("Workbench Reset layout", () => {
  it("puts sizes back to their defaults, says what it reset, and keeps every tab and the open branches", async () => {
    const layout = fakeLayout();
    const app = shell(layout);
    const toasts: string[] = [];
    app.onToast((message) => toasts.push(message));
    app.windowLayout.setSidebar({ form: "rail", width: 400 });
    app.windowLayout.setInspectorWidth(440);
    app.workspace.newTab(HOME_TERMINAL);
    app.commands.run("pane.splitRight");
    const split = app.workspace.activeTab!;
    if (split.root.kind !== "split") throw new Error("no split");
    app.workspace.resize(split.id, split.root.id, [75, 25]);
    app.tabs.toggleMaximize(split.id);
    app.workspace.newTab(HOME_TERMINAL);
    const panes = app.workspace.getSnapshot().tabs.map((tab) => paneIds(tab.root));
    app.tree.toggle(hostKey(null));
    const branches = app.tree.getSnapshot();

    app.commands.run("layout.reset");

    expect(app.getState().sidebar).toEqual({ form: "tree", width: 232 });
    expect(app.getState().inspectorWidth).toBe(248);
    expect(app.getState().maximized).toBeUndefined();
    const { tabs } = app.workspace.getSnapshot();
    expect(tabs.map((tab) => paneIds(tab.root))).toEqual(panes);
    expect(splitSizes(tabs[0]!.root)).toEqual([[50, 50]]);
    expect(app.tree.getSnapshot()).toBe(branches);
    // The toast waits until both defaults are saved for this device.
    await expect
      .poll(() => toasts)
      .toEqual([
        "Layout reset: the sidebar, the Inspector and every split are back to their default sizes. Your tabs stay open.",
      ]);
    expect(await layout.sidebar()).toEqual({ form: "tree", width: 232 });
    expect(await layout.inspector()).toEqual({ width: 248 });
  });

  it("says nothing about the reset when a resize made before its save ends wins", async () => {
    const held = heldInspector();
    const app = shell(held.client);
    const toasts: string[] = [];
    app.onToast((message) => toasts.push(message));
    app.windowLayout.setInspectorWidth(400);
    // Reset's default waits behind the running save, and a resize replaces it.
    const resetting = app.windowLayout.resetLayout();
    app.windowLayout.setInspectorWidth(380);
    await held.release();
    await held.release();
    await resetting;
    expect(held.written).toEqual([{ width: 400 }, { width: 380 }]);
    expect(app.getState().inspectorWidth).toBe(380);
    // The Inspector is not at its default, so no toast says it is.
    expect(toasts).toEqual([]);
    expect(app.hosts.getSnapshot().notice).toBeUndefined();
  });

  it("says nothing about the reset when the sidebar changes before its save ends", async () => {
    const held = heldLayout();
    const app = shell(held.client);
    const toasts: string[] = [];
    app.onToast((message) => toasts.push(message));
    app.windowLayout.setSidebar({ form: "tree", width: 300 });
    const resetting = app.windowLayout.resetLayout();
    app.windowLayout.setSidebarForm("rail");
    await held.release();
    await held.release();
    await resetting;
    expect(held.written).toEqual([
      { form: "tree", width: 300 },
      { form: "rail", width: 232 },
    ]);
    expect(toasts).toEqual([]);
  });

  it("says the sizes were not saved when a write fails, and Reset again writes the defaults it shows", async () => {
    const layout = fakeLayout();
    await layout.saveSidebar({ form: "rail", width: 400 });
    await layout.saveInspector({ width: 440 });
    const app = shell(layout);
    await Promise.all([app.windowLayout.loadSidebar(), app.windowLayout.loadInspector()]);
    const toasts: string[] = [];
    app.onToast((message) => toasts.push(message));

    layout.fail(true);
    await app.windowLayout.resetLayout();
    // The panels show the defaults, and the toast does not claim they are saved.
    expect(app.getState().sidebar).toEqual({ form: "tree", width: 232 });
    expect(app.getState().inspectorWidth).toBe(248);
    expect(toasts).toEqual([
      "Layout reset for now, but the panel sizes could not be saved, so a restart brings the old ones back. Choose Reset layout again to retry.",
    ]);
    expect(app.hosts.getSnapshot().notice).toMatch(/ layout could not be saved: /u);

    // The store recovers; the panels already show the defaults, and Reset
    // writes them all the same.
    layout.fail(false);
    expect(await layout.sidebar()).toEqual({ form: "rail", width: 400 });
    await app.windowLayout.resetLayout();
    expect(toasts.at(-1)).toBe(
      "Layout reset: the sidebar, the Inspector and every split are back to their default sizes. Your tabs stay open.",
    );
    // A restart reads the defaults back.
    expect(await layout.sidebar()).toEqual({ form: "tree", width: 232 });
    expect(await layout.inspector()).toEqual({ width: 248 });
  });
});
