// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { startupNotices } from "@/app/startup-notices.ts";
import { scanManagedMachines } from "@/ipc/managed-machines.ts";
import { Palette } from "@/app/Palette.tsx";
import "@/app/styles.css";

import { afterEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { EditorStore } from "@/features/editor/editor-store.ts";
import { InspectorStore } from "@/features/inspector/inspector-store.ts";
import { FakeProjectFilesClient } from "@/ipc/fake-project-files.ts";
import type { InspectorClient } from "@/ipc/inspector.ts";
import type { CloudMachinesClient } from "@/ipc/cloud-machines.ts";
import type { TextClipboard } from "@/ipc/clipboard.ts";
import { Workbench } from "@/app/workbench.ts";
import { Root } from "@/app/Root.tsx";
import { FakeGitClient } from "@/ipc/fake-git.ts";
import { FakeLifecycle } from "@/ipc/fake-lifecycle.ts";
import { notifyGitRefresh } from "@/ipc/git-refresh.ts";
import { PhoneTerminalHeader } from "@/features/mobile/PhoneTerminal.tsx";
import { PhoneFrame } from "@/app/PhoneFrame.tsx";
import { PhoneScreenHeader } from "@/features/mobile/PhoneScreen.tsx";
import { SyncSettings } from "@/features/sync/SyncSettings.tsx";
import { SyncStore } from "@/features/sync/sync-store.ts";
import { FAKE_FINGERPRINT, fakeSessionsOver } from "@/ipc/fake.ts";
import { FAKE_NEW_FINGERPRINT } from "@/ipc/fake-host-test.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { type FakeLayout, fakeLayout } from "@/ipc/fake-layout.ts";
import { type FakeProjects, type FakeRepo, fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeSync } from "@/ipc/fake-sync.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import type {
  ConnectionView,
  HostLinkClient,
  HostRuntimeView,
  HostView,
  HostsClient,
  HostsView,
  LinkView,
  ProjectView,
  ProjectsClient,
  SessionClient,
  SessionEvents,
  SessionInventoryClient,
  SessionInventoryView,
  SyncClient,
  SyncStatusView,
} from "@/ipc/index.ts";
import { paneIds } from "@/features/workspace/layout.ts";

import { hostKey, projectKey } from "./tree-state.ts";
import { PLACE_LABEL } from "./HostTree.tsx";
import { HostsPanel, NO_OPEN_TAB } from "./HostsPanel.tsx";
import { TaskWorktreesDialog } from "./TaskWorktreesDialog.tsx";

const KEPT = "e2e.tauminus.workspace";
/** A 1 px PNG. */
const PNG =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
const shells: Workbench[] = [];
afterEach(() => {
  for (const made of shells.splice(0)) made.dispose();
  localStorage.removeItem(KEPT);
});

function deferred<T = Awaited<ReturnType<ProjectsClient["taskWorktrees"]>>>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: Error) => void;
  const promise = new Promise<T>((done, fail) => {
    resolve = done;
    reject = fail;
  });
  return { promise, resolve, reject };
}

async function startConcurrentCreation() {
  const lifecycle = new FakeLifecycle();
  const gate = deferred<void>();
  const cli = deferred();
  const list = vi.fn<ProjectsClient["taskWorktrees"]>();
  const create = vi.fn<ProjectsClient["createWorktree"]>();
  const { app, projects } = await setup({ lifecycle, taskWorktrees: list, createWorktree: create });
  list.mockImplementation((id) => projects.taskWorktrees(id));
  const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
  create.mockImplementation(async (...args) => {
    await gate.promise;
    return projects.createWorktree(...args);
  });
  const panel = await show(app);
  await page.getByRole("button", { name: "More actions for Notes" }).click();
  await page.getByRole("menuitem", { name: "Task worktrees..." }).click();
  const dialog = page.getByRole("dialog", { name: "Task worktrees for Notes" });
  await dialog.getByRole("textbox", { name: "Task name" }).fill("dialog");
  await dialog.getByRole("button", { name: "Create worktree" }).click();
  await expect.poll(() => create.mock.calls.length).toBe(1);
  const task = await projects.createWorktree(added.id, added.path, "cli");
  list.mockClear().mockReturnValueOnce(cli.promise);
  lifecycle.worktreeCreated(added.id);
  return { app, added, projects, panel, lifecycle, cli, task, gate, dialog, list };
}

async function closeDuringCliRefresh() {
  const pending = await startConcurrentCreation();
  const replacement = deferred();
  pending.list.mockReturnValueOnce(replacement.promise);
  pending.gate.resolve();
  await expect.element(pending.dialog).not.toBeInTheDocument();
  await expect.element(item("task/dialog")).toBeVisible();
  expect(pending.list.mock.calls).toEqual([[pending.added.id], [pending.added.id]]);
  return { ...pending, replacement };
}

async function startWorktreeRemoval() {
  const lifecycle = new FakeLifecycle();
  const gate = deferred<void>();
  const list = vi.fn<ProjectsClient["taskWorktrees"]>();
  const remove = vi.fn<ProjectsClient["removeWorktree"]>();
  const { app, projects } = await setup({
    lifecycle,
    taskWorktrees: list,
    removeWorktree: remove,
  });
  const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
  await projects.createWorktree(added.id, added.path, "old");
  list.mockImplementation((id) => projects.taskWorktrees(id));
  remove.mockImplementation(async (...args) => {
    await gate.promise;
    return projects.removeWorktree(...args);
  });
  const panel = await show(app);
  await page.getByRole("button", { name: "More actions for Notes" }).click();
  await page.getByRole("menuitem", { name: "Task worktrees..." }).click();
  const dialog = page.getByRole("dialog", { name: "Task worktrees for Notes" });
  await dialog.getByRole("button", { name: "Remove task/old" }).click();
  const confirmation = page.getByRole("dialog", { name: "Remove task worktree?" });
  await confirmation.getByRole("button", { name: "Remove worktree", exact: true }).click();
  await expect.poll(() => remove.mock.calls.length).toBe(1);
  list.mockClear();
  return { app, panel, lifecycle, gate, list, projects, added, dialog, confirmation };
}

async function closeDuringRemovalFallback() {
  const pending = await startWorktreeRemoval();
  const { lifecycle, gate, list, projects, added, dialog } = pending;
  const cli = deferred();
  const task = await projects.createWorktree(added.id, added.path, "cli");
  const snapshot = structuredClone(await projects.taskWorktrees(added.id));
  list.mockReturnValueOnce(cli.promise).mockRejectedValueOnce(new Error("Refresh failed"));
  lifecycle.worktreeCreated(added.id);
  gate.resolve();
  await expect
    .element(dialog.getByRole("alert"))
    .toHaveTextContent(
      "Worktree removed. Reopen Task worktrees to refresh the list. Refresh failed",
    );
  await userEvent.keyboard("{Escape}");
  await expect.element(dialog).not.toBeInTheDocument();
  expect(list.mock.calls).toEqual([[added.id], [added.id]]);
  return { ...pending, task, finish: () => cli.resolve(snapshot) };
}

async function openPendingSshReview() {
  const lifecycle = new FakeLifecycle();
  const review = deferred<[string, string[][]]>();
  const list = vi
    .fn<ProjectsClient["taskWorktrees"]>()
    .mockResolvedValue([{ branch: "task/cli", path: "/srv/api-task-cli" }]);
  const { app, api } = await setup({
    lifecycle,
    worktreeSetup: () => review.promise,
    taskWorktrees: list,
  });
  await render(<TaskWorktreesDialog shell={app} project={api} onClose={() => {}} />);
  await page.getByRole("textbox", { name: "Task name" }).fill("remote");
  lifecycle.worktreeCreated(api.id);
  await expect.element(page.getByText("task/cli", { exact: true })).toBeVisible();
  const create = page.getByRole("button", { name: "Create worktree" });
  await expect.element(create).toBeDisabled();
  await expect.element(create).toHaveAccessibleDescription("Checking worktree setup over SSH...");
  return { review, list, create };
}

async function openSetupReview() {
  const commands = [["/usr/bin/make", "prepare assets"]];
  const run = vi
    .fn<ProjectsClient["createWorktreeWithSetup"]>()
    .mockResolvedValue([
      { branch: "task/docs", path: "/home/me/notes-task-docs", identity: "fixture" },
      "Setup command 1 exited with status 2.",
    ]);
  const { app, projects } = await setup({
    worktreeSetup: async () => ["reviewed-project", commands],
    createWorktreeWithSetup: run,
  });
  const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
  await show(app);
  await page.getByRole("button", { name: "More actions for Notes" }).click();
  await page.getByRole("menuitem", { name: "Task worktrees..." }).click();
  await page.getByRole("textbox", { name: "Task name" }).fill("docs");
  await page.getByRole("button", { name: "Create worktree" }).click();
  const review = page.getByRole("dialog", { name: "Set up the new worktree?" });
  await expect
    .element(review.getByText(JSON.stringify(commands[0]), { exact: true }))
    .toBeVisible();
  await expect.element(review.getByText("/home/me/notes-task-docs", { exact: true })).toBeVisible();
  return { review, projects, added, run, commands };
}

interface Setup {
  app: Workbench;
  layout: FakeLayout;
  projects: FakeProjects;
  api: ProjectView;
  web: HostView;
}

interface Options {
  lifecycle?: FakeLifecycle;
  cloudMachines?: CloudMachinesClient;
  layout?: FakeLayout;
  tabs?: boolean;
  /** Tags `prod` on web, which turns its guard on. */
  prod?: boolean;
  /** Replaces the projects list, such as with one that fails. */
  list?: ProjectsClient["list"];
  worktreeSetup?: ProjectsClient["worktreeSetup"];
  createWorktreeWithSetup?: ProjectsClient["createWorktreeWithSetup"];
  createWorktree?: ProjectsClient["createWorktree"];
  removeWorktree?: ProjectsClient["removeWorktree"];
  taskStatus?: ProjectsClient["taskStatus"];
  taskPortInUse?: ProjectsClient["taskPortInUse"];
  taskDiff?: ProjectsClient["taskDiff"];
  taskPullRequestText?: ProjectsClient["taskPullRequestText"];
  taskWorktrees?: ProjectsClient["taskWorktrees"];
  remove?: ProjectsClient["remove"];
  /** Wraps the sessions, such as to count the closes. */
  sessions?: (client: SessionClient) => SessionClient;
  /** Saves alpha too, which sorts before web. */
  alpha?: boolean;
  /** Optional sync client for verifying live refresh after sync. */
  sync?: SyncClient;
  /** Makes /srv/api on web a repository whose origin is `forge`. */
  repo?: Omit<FakeRepo, "host" | "root" | "branch">;
  /** What the forge sends for an owner, as the fake's `avatars`. */
  avatars?: Readonly<Record<string, string | null>>;
  /** The session inventory and the links that decide when it scans. */
  inventory?: SessionInventoryClient;
  links?: HostLinkClient;
  /** web's address, `web.test` by default. */
  address?: string;
  /** Gives the shell a settings client, so Settings can open. */
  settings?: boolean;
  /** The clipboard the shell writes to; none by default. */
  clipboard?: TextClipboard;
  /** Wraps the saved hosts' client, such as to hold a delete. */
  hostsClient?: (client: HostsClient) => HostsClient;
}

/** This computer with Home and one tab, and host web with project api. */
async function setup(options: Options = {}): Promise<Setup> {
  const hosts = fakeHosts();
  await hosts.saveHost({
    label: "web",
    address: options.address ?? "web.test",
    tags: options.prod ? ["prod"] : [],
  });
  const [saved] = await hosts.list().then((list) => list.hosts);
  if (!saved) throw new Error("no host");
  if (options.alpha) await hosts.saveHost({ label: "alpha", address: "alpha.test", tags: [] });
  const projects = fakeProjects({
    home: "/home/me",
    folders: [
      { host: null, path: "/home/me" },
      { host: null, path: "/home/me/notes" },
      { host: null, path: "/home/me/archive" },
      { host: saved.id, path: "/srv/api" },
    ],
    hosts: () => [saved.id],
    ...(options.repo && {
      repos: [{ host: saved.id, root: "/srv/api", branch: "main", ...options.repo }],
    }),
    ...(options.avatars && { avatars: options.avatars }),
  });
  const { added: api } = await projects.add({ host: saved.id, path: "/srv/api", name: "api" });
  const layout = options.layout ?? fakeLayout();
  const sessions = fakeSessionsOver(projects);
  const app = new Workbench({
    ...(options.lifecycle && { lifecycle: options.lifecycle }),
    sessions: options.sessions ? options.sessions(sessions) : sessions,
    projects: {
      ...projects,
      ...(options.list && { list: options.list }),
      ...(options.worktreeSetup && { worktreeSetup: options.worktreeSetup }),
      ...(options.createWorktreeWithSetup && {
        createWorktreeWithSetup: options.createWorktreeWithSetup,
      }),
      ...(options.createWorktree && { createWorktree: options.createWorktree }),
      ...(options.removeWorktree && { removeWorktree: options.removeWorktree }),
      ...(options.taskPortInUse && { taskPortInUse: options.taskPortInUse }),
      ...(options.taskStatus && { taskStatus: options.taskStatus }),
      ...(options.taskDiff && { taskDiff: options.taskDiff }),
      ...(options.taskPullRequestText && { taskPullRequestText: options.taskPullRequestText }),
      ...(options.taskWorktrees && { taskWorktrees: options.taskWorktrees }),
      ...(options.remove && { remove: options.remove }),
    },
    hosts: options.hostsClient ? options.hostsClient(hosts) : hosts,
    cloudMachines: options.cloudMachines,
    layout,
    vault: fakeVault(),
    ...(options.inventory && { inventory: options.inventory }),
    ...(options.links && { hostLinks: options.links }),
    ...(options.sync && { sync: options.sync }),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: options.clipboard,
    // Show repository avatars is read from the settings, on by default.
    ...((options.repo || options.settings) && { settings: fakeSettings() }),
  });
  shells.push(app);
  if (options.repo) await app.settings.load();
  await app.hosts.load();
  if (options.tabs !== false) await app.savedWorkspaces.restoreWorkspace(fakeWorkspace());
  await Promise.all([app.projects.load(), app.tree.load()]);
  const web = app.hosts.getSnapshot().view.hosts.find((host) => host.label === "web");
  if (!web) throw new Error("no host");
  return { app, layout, projects, api, web };
}

async function show(app: Workbench, connected: HostView[] = []) {
  return render(
    <div style={{ width: 280, height: 700, display: "flex", flexDirection: "column" }}>
      <HostsPanel shell={app} onConnect={(host) => connected.push(host)} />
    </div>,
  );
}

/** Waits `count` animation frames. */
async function frames(count: number): Promise<void> {
  for (let left = count; left > 0; left -= 1) {
    // oxlint-disable-next-line no-await-in-loop -- one frame after another
    await new Promise((done) => requestAnimationFrame(done));
  }
}

const isWaiting = (name: string | null) =>
  name?.startsWith("Unassigned") === true || name?.startsWith("tmux session ") === true;
const item = (name: string) => page.getByRole("treeitem", { name, exact: true });

/** Chooses Copy address in web's row menu. */
async function copyAddressOfWeb() {
  await page.getByRole("button", { name: "More actions for web" }).click();
  await page.getByRole("menuitem", { name: "Copy address" }).click();
}

/**
 * As the backend lists a host whose user only a vault identity supplies:
 * no display target, the port it connects on all the same.
 */
const identityPending = (view: HostsView): HostsView => ({
  ...view,
  hosts: view.hosts.map((h) => (h.settings.identity ? { ...h, target: null } : h)),
});

/** The link status mark of the host web. */
const webStatus = () => item("web").element().querySelector("[data-status]");
const names = () =>
  page
    .getByRole("treeitem")
    .elements()
    .map((el) => el.getAttribute("aria-label"));

/** A link status with `connection` and the runtime the check gave. */
function linkStatus(
  connection: ConnectionView,
  runtime: HostRuntimeView = { kind: "unchecked" },
): LinkView {
  return {
    kind: "status",
    connection,
    runtime,
    freshness: { kind: "live", atMs: 1 },
    runtimes: [],
    survivesLogout: "unknown",
    survivesReboot: "unknown",
  };
}

/** Links the test drives. */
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
  readonly reconnected: string[] = [];
  reconnect = (id: string) => {
    this.reconnected.push(id);
    return Promise.resolve();
  };
  cancel = () => Promise.resolve();
  disable = () => Promise.resolve();
}

/** What a scan answers: these sessions, and a failure when given. */
function inventoryAnswer(sessionNames: string[], failure?: string): SessionInventoryView {
  return {
    scanning: false,
    scannedMs: sessionNames.length > 0 ? 1 : null,
    runtimes: [{ kind: "tmux", state: "running", version: "3.4", reason: null }],
    sessions: sessionNames.map((name, i) => ({
      runtime: "tmux",
      instance: "tmux:1:2",
      id: `$${i}`,
      witness: 1_700_000_000 + i,
      name,
      attached: 0,
      space: null,
      metadataUnavailable: false,
      windows: [],
      paneDirectories: [],
      placement: { kind: "unassigned", reason: "Window 0 has no working directory" },
    })),
    skipped: 0,
    unassigned: sessionNames.length,
    new: sessionNames.length,
    spaces: [],
    failure: failure === undefined ? null : { message: failure, atMs: 2 },
  };
}

/** A host whose scans end when the test says. */
class HeldInventory implements SessionInventoryClient {
  readonly calls: string[] = [];
  #open: ((answer: SessionInventoryView) => void) | undefined;
  get(): Promise<SessionInventoryView> {
    return Promise.resolve(inventoryAnswer([]));
  }
  scan(host: string): Promise<SessionInventoryView> {
    this.calls.push(host);
    return new Promise((resolve) => {
      this.#open = resolve;
    });
  }
  end(view: SessionInventoryView): void {
    this.#open?.(view);
  }
}

const rescan = () => page.getByRole("menuitem", { name: "Rescan sessions" });
const scanning = () => page.getByRole("treeitem", { name: "Scanning sessions" });

const deleteItem = () => page.getByRole("menuitem", { name: "Delete host…" });

describe("phone terminal with a saved host", () => {
  it("refreshes the displayed branch for the same project and ignores an older reply", async () => {
    const { app } = await setup({ tabs: false });
    app.workspace.newTab({ host: null, project: "home", kind: "terminal" });
    const git = new FakeGitClient();
    const snapshot = await git.status("sample", "openChanges");
    let name = "main";
    const read = vi.spyOn(git, "status").mockImplementation(async () => ({
      ...snapshot,
      branch: { ...snapshot.branch, name },
    }));
    const view = await render(
      <PhoneFrame
        active="Terminal"
        onNavigate={() => {}}
        needsInput={undefined}
        header={<PhoneTerminalHeader shell={app} git={git} onSearch={() => {}} />}
      >
        <div />
      </PhoneFrame>,
    );
    const header = view.getByRole("banner");
    await expect.element(header.getByText("main", { exact: true })).toBeVisible();
    notifyGitRefresh("another-project", "commandEnded");
    expect(read).toHaveBeenCalledTimes(1);
    name = "topic/phone";
    notifyGitRefresh("home", "commandEnded");
    await expect.element(header.getByText(name, { exact: true })).toBeVisible();
    let resolveOlder!: (value: typeof snapshot) => void;
    read.mockReturnValueOnce(
      new Promise((resolve) => {
        resolveOlder = resolve;
      }),
    );
    notifyGitRefresh("home", "editorSaved");
    await expect.poll(() => read.mock.calls.length).toBe(3);
    name = "latest";
    notifyGitRefresh("home", "manual", { statusAlreadyRead: true });
    await expect.element(header.getByText(name, { exact: true })).toBeVisible();
    resolveOlder(snapshot);
    await frames(2);
    await expect.element(header.getByText("latest", { exact: true })).toBeVisible();
  });

  it("keeps a covered pane's activity unseen until Terminal is visible again", async () => {
    const { app } = await setup({ tabs: false });
    app.workspace.newTab({ host: null, project: "home", kind: "terminal" });
    try {
      await page.viewport(390, 844);
      const view = await render(<Root shell={app} />);
      const pane = app.workspace.activeTab!.focused;
      const terminal = app.workspace.terminal(pane)!;
      await expect.poll(() => terminal.getStatus().kind).toBe("running");
      const header = view.getByRole("banner");
      await header.getByRole("button", { name: "New tab" }).click();
      await expect.element(view.getByRole("main", { name: "New tab" })).toBeVisible();
      terminal.markAgentActivity("waiting");
      expect(terminal.getActivity()).toBe("waiting");
      const nav = view.getByRole("navigation", { name: "Workspace views" });
      await nav.getByRole("button", { name: "More" }).click();
      await view.getByRole("main", { name: "More" }).getByRole("button", { name: "Start" }).click();
      await expect.element(view.getByRole("main", { name: "Start" })).toBeVisible();
      expect(terminal.getActivity()).toBe("waiting");
      await header.getByRole("button", { name: "Back to More" }).click();
      expect(terminal.getActivity()).toBe("waiting");
      await nav.getByRole("button", { name: "Terminal" }).click();
      await expect.element(view.getByRole("main", { name: "Terminal" })).toBeVisible();
      expect(terminal.getActivity()).toBe("idle");
      app.savedWorkspaces.openStart();
      await expect.element(view.getByRole("main", { name: "Start" })).toBeVisible();
      terminal.markAgentActivity("error");
      expect(terminal.getActivity()).toBe("error");
      await header.getByRole("button", { name: "Back to More" }).click();
      expect(terminal.getActivity()).toBe("error");
      await nav.getByRole("button", { name: "Terminal" }).click();
      await expect.element(view.getByRole("main", { name: "Terminal" })).toBeVisible();
      expect(app.workspace.activeTab?.focused).toBe(pane);
      expect(terminal.getActivity()).toBe("idle");
    } finally {
      await page.viewport(1200, 760);
    }
  });

  it("sends from a local split even when the tab's saved host is disabled", async () => {
    const links = new DrivenLinks();
    const received: { kind: string; text: string }[] = [];
    const { app, api, web } = await setup({
      tabs: false,
      links,
      sessions: (client) => ({
        ...client,
        async open(spec, size, events) {
          const session = await client.open(spec, size, events);
          const write = session.write.bind(session);
          vi.spyOn(session, "write").mockImplementation(async (bytes) => {
            received.push({ kind: spec.kind, text: bytes });
            await write(bytes);
          });
          return session;
        },
      }),
    });
    app.workspace.newTab(
      { host: web.id, project: api.id, kind: "terminal" },
      { kind: "telnet", hostId: web.id, label: web.label },
    );
    const remotePane = app.workspace.activeTab!.focused;
    app.workspace.split("row", { kind: "local", project: "home" });
    const localPane = app.workspace.activeTab!.focused;
    try {
      await page.viewport(390, 844);
      const view = await render(<Root shell={app} />);
      const local = app.workspace.terminal(localPane)!;
      await expect.poll(() => local.getStatus().kind).toBe("running");
      links.emit(linkStatus({ kind: "disabled" }));
      local.terminal.input("echo mixed-receiver\r", true);
      await expect
        .poll(() =>
          received
            .filter((event) => event.kind === "local")
            .map((event) => event.text)
            .join(""),
        )
        .toContain("mixed-receiver");
      expect(
        received
          .filter((event) => event.kind === "telnet")
          .map((event) => event.text)
          .join(""),
      ).not.toContain("mixed-receiver");
      const lock = view.getByRole("textbox", { name: "Input locked: web is not connected" });
      await expect.element(lock).not.toBeInTheDocument();
      app.workspace.focusPane(remotePane);
      const remote = app.workspace.terminal(remotePane)!;
      await expect.poll(() => remote.getStatus().kind).toBe("running");
      await expect.element(lock).not.toBeInTheDocument();
      remote.terminal.input("drop\r", true);
      await expect.poll(() => remote.getStatus().kind).toBe("failed");
      await expect.element(lock).toBeDisabled();
    } finally {
      await page.viewport(1200, 760);
    }
  });

  it("keeps the phone input locked when a restored saved host cannot open", async () => {
    const { app, api, web } = await setup({ tabs: false });
    app.workspace.newTab(
      { host: web.id, project: api.id, kind: "terminal" },
      {
        kind: "unavailable",
        label: web.label,
        message: "The saved host cannot open.",
        saved: { kind: "host", hostId: web.id, transport: "ssh" },
      },
    );
    const pane = app.workspace.terminal(app.workspace.activeTab!.focused)!;
    try {
      await page.viewport(390, 844);
      const view = await render(<Root shell={app} />);
      await expect.poll(() => pane.getStatus().kind).toBe("failed");
      await expect.element(view.getByRole("textbox", { name: /^Input locked:/u })).toBeDisabled();
    } finally {
      await page.viewport(1200, 760);
    }
  });

  it("recovers the phone pane on its original session after a screen gap", async () => {
    const wide = { cols: 120, rows: 40 };
    let phone: SessionEvents | undefined;
    const requested: number[] = [];
    const { app, api, web } = await setup({
      tabs: false,
      sessions: (client) => ({
        ...client,
        async open(spec, size, events) {
          if (spec.kind !== "telnet") return client.open(spec, size, events);
          phone = events;
          return {
            id: 42,
            async write() {},
            async writeBytes() {},
            async acknowledge() {},
            async resize() {},
            async close() {},
            async recoverScreen() {
              requested.push(42);
            },
          };
        },
      }),
    });
    app.workspace.newTab(
      { host: web.id, project: api.id, kind: "terminal" },
      { kind: "telnet", hostId: web.id, label: web.label },
    );
    const pane = app.workspace.terminal(app.workspace.activeTab!.focused)!;
    try {
      await page.viewport(390, 844);
      const view = await render(<Root shell={app} />);
      await expect.poll(() => pane.status.kind).toBe("running");
      phone!.onScreenGap?.();
      await expect.element(view.getByText(/Screen out of sync/)).toBeVisible();
      expect(requested).toEqual([42]);
      phone!.onScreenSnapshot?.(wide, "\x1b[HPRIMARY\x1b[?1049h\x1b[HOLD-ALT\x1b[3;110H", []);
      phone!.onGrid?.({ cols: 80, rows: 40 });
      phone!.onGrid?.(wide);
      phone!.onOutput(new TextEncoder().encode("X"));
      await expect
        .poll(() => pane.terminal.buffer.active.getLine(2)?.getCell(79)?.getChars())
        .toBe("X");
      expect(pane.terminal.buffer.active.getLine(0)?.translateToString(true)).toBe("OLD-ALT");
      expect(pane.terminal.buffer.active.getLine(2)?.getCell(109)?.getChars()).toBe("");
      expect(pane.terminal.buffer.active.type).toBe("alternate");
      expect(pane.sessionId).toBe(42);
      await expect.element(view.getByText(/Screen out of sync/)).not.toBeInTheDocument();
    } finally {
      await page.viewport(1200, 760);
    }
  });

  it("drops phone typing during the first saved-host open and preserves the terminal's startup reply", async () => {
    const writes: string[] = [];
    let startup: SessionEvents | undefined;
    let finishOpen!: () => void;
    const pending = new Promise<void>((resolve) => {
      finishOpen = resolve;
    });
    const { app, api, web } = await setup({
      tabs: false,
      sessions: (client) => ({
        ...client,
        async open(spec, size, events) {
          if (spec.kind !== "telnet") return client.open(spec, size, events);
          startup = events;
          await pending;
          return {
            id: 1,
            async write(data) {
              writes.push(data);
            },
            async writeBytes() {},
            async resize() {},
            async acknowledge() {},
            async close() {},
          };
        },
      }),
    });
    app.workspace.newTab(
      { host: web.id, project: api.id, kind: "terminal" },
      { kind: "telnet", hostId: web.id, label: web.label },
    );
    const pane = app.workspace.terminal(app.workspace.activeTab!.focused)!;
    try {
      await page.viewport(390, 844);
      const view = await render(<Root shell={app} />);
      const lock = view.getByRole("textbox", { name: /^Input locked:/u });
      await expect.element(lock).toBeDisabled();
      await expect.poll(() => Boolean(startup)).toBe(true);
      pane.terminal.focus();
      await userEvent.keyboard("before-open");
      const reply = new Promise<string>((resolve) => {
        const watch = pane.terminal.onData((data) => {
          watch.dispose();
          resolve(data);
        });
      });
      startup!.onOutput(new TextEncoder().encode("\u001b[6n"));
      const cursor = await reply;
      expect(cursor.slice(1)).toMatch(/^\[\d+;\d+R$/u);
      expect(writes).toEqual([]);
      finishOpen();
      await expect.element(lock).not.toBeInTheDocument();
      pane.terminal.focus();
      await userEvent.keyboard("after-open");
      await expect.poll(() => writes.join("")).toBe(cursor + "after-open");
    } finally {
      finishOpen();
      await page.viewport(1200, 760);
    }
  });

  it("keeps phone input locked after reconnect until the focused pane receives its fresh screen", async () => {
    const links = new DrivenLinks();
    const streams: SessionEvents[] = [];
    const writes: string[][] = [];
    const { app, api, web } = await setup({
      tabs: false,
      links,
      sessions: (client) => ({
        ...client,
        async open(spec, size, events) {
          if (spec.kind !== "runtime") return client.open(spec, size, events);
          streams.push(events);
          const received: string[] = [];
          writes.push(received);
          return {
            id: streams.length,
            async write(data) {
              received.push(data);
            },
            async writeBytes() {},
            async resize() {},
            async acknowledge() {},
            async close() {},
          };
        },
      }),
    });
    app.workspace.newTab(
      { host: web.id, project: api.id, kind: "terminal" },
      {
        kind: "runtime",
        hostId: web.id,
        label: web.label,
        key: { instance: "tmux:1:2", runtimeId: "$0" },
        witness: 3,
      },
    );
    const pane = app.workspace.terminal(app.workspace.activeTab!.focused)!;
    try {
      await page.viewport(390, 844);
      const view = await render(<Root shell={app} />);
      await expect.poll(() => pane.getStatus().kind).toBe("running");
      links.emit(linkStatus({ kind: "connected" }));
      pane.terminal.input("before", true);
      await expect.poll(() => writes[0]?.join("")).toBe("before");
      links.emit(linkStatus({ kind: "disabled" }));
      streams[0]!.onExit(null, true);
      await expect
        .element(view.getByRole("textbox", { name: "Input locked: web is not connected" }))
        .toBeDisabled();

      links.emit(linkStatus({ kind: "connected" }));
      await expect.poll(() => pane.sessionId).toBe(2);
      const waiting = view.getByRole("textbox", {
        name: "Input locked: waiting for a fresh screen from web",
      });
      await expect.element(waiting).toBeDisabled();
      streams[1]!.onOutput(new TextEncoder().encode("Restored session"));
      pane.terminal.input("before redraw", true);
      expect(writes).toEqual([["before"], []]);
      await expect.element(waiting).toBeDisabled();
      streams[1]!.onOutput(new Uint8Array(0));
      await expect.element(waiting).not.toBeInTheDocument();
      pane.terminal.input("after redraw", true);
      await expect.poll(() => writes[1]?.join("")).toBe("after redraw");
      expect(writes[0]).toEqual(["before"]);
    } finally {
      await page.viewport(1200, 760);
    }
  });
});

describe("HostsPanel", () => {
  it("opens the chosen local project folder and explains unavailable and remote folders", async () => {
    const { app, api, projects } = await setup();
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    const open = vi.spyOn(app.projects, "openFolder");
    const toast = vi.spyOn(app, "toast");
    await show(app);
    const action = page.getByRole("menuitem", { name: "Open in file manager" });
    const localMenu = page.getByRole("button", { name: "More actions for Notes" });
    await localMenu.click();
    await action.click();
    expect(open).toHaveBeenCalledExactlyOnceWith(added.id);

    projects.removeFolder(null, added.path);
    await localMenu.click();
    await action.click();
    await expect
      .poll(() => toast.mock.calls.map(([message]) => message))
      .toContainEqual(expect.stringContaining("the folder does not exist"));

    await page.getByRole("button", { name: `More actions for ${api.name}` }).click();
    await expect.element(action).toBeDisabled();
    await expect.element(action).toHaveAccessibleDescription("The project folder is on web");
    expect(open).toHaveBeenCalledTimes(2);
  });

  it("draws no line beside the sidebar, and Edit Tag… opens the host's Connections & hosts", async () => {
    const { app, web } = await setup({ prod: true, settings: true });
    await show(app);
    const aside = page.getByRole("complementary", { name: "Hosts" }).element();
    expect(getComputedStyle(aside).borderRightWidth).toBe("0px");
    const tag = () => item("web").element().querySelector<HTMLElement>(".tm-host-tag");
    await expect.poll(() => tag()?.textContent).toBe("prod");
    await item("web").getByRole("button", { name: "More actions for web" }).click();
    const labels = page
      .getByRole("menuitem")
      .elements()
      .map((el) => document.getElementById(el.getAttribute("aria-labelledby") ?? "")?.textContent);
    expect(labels.indexOf("Edit Tag\u2026")).toBe(labels.indexOf("Host settings") - 1);
    await page.getByRole("menuitem", { name: "Edit Tag\u2026" }).click();
    expect(app.settings.controller.request).toMatchObject({ group: "connections", host: web.id });
    // What the dialog saves reaches the row through the hub.
    const client = app.settings.client!;
    app.settings.take(await client.override(web.id, "connections.tag", "live"), web.id);
    app.settings.take(await client.override(web.id, "connections.tagColor", "green"), web.id);
    await expect
      .poll(() => [tag()?.textContent, tag()?.dataset["color"]])
      .toEqual(["live", "green"]);
  });

  it("uses the same host commands for a phone menu button and long press, while allowing accessible reordering", async () => {
    const { app } = await setup({ alpha: true });
    const view = await show(app);
    const desktop = item("web");
    await desktop.getByRole("button", { name: "More actions for web" }).click();
    const rows = page
      .getByRole("menuitem")
      .elements()
      .map((el) => ({
        label: document.getElementById(el.getAttribute("aria-labelledby") ?? "")?.textContent,
        reason: el.getAttribute("data-reason"),
      }));
    expect(rows.length).toBeGreaterThan(8);
    await userEvent.keyboard("{Escape}");
    await view.rerender(<HostsPanel shell={app} phone onConnect={() => {}} />);
    await page.getByRole("button", { name: "More actions for web" }).click();
    const sheet = page.getByRole("dialog", { name: "Actions for web" });
    for (const { label, reason } of rows) {
      const button = sheet.getByRole("button", {
        name: label + (reason ? " " + reason : ""),
        exact: true,
      });
      expect(button.elements()).toHaveLength(1);
      expect(button.element().getAttribute("aria-disabled")).toBe(reason ? "true" : null);
    }
    const order = [...app.hosts.getSnapshot().view.order];
    const last = sheet.getByRole("button", { name: "Move down Already last" });
    const disabledAction = last.element();
    if (!(disabledAction instanceof HTMLButtonElement)) throw new Error("Expected a sheet action");
    disabledAction.focus();
    await expect.element(last).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await expect.element(sheet).toBeVisible();
    expect(app.hosts.getSnapshot().view.order).toEqual(order);
    const labels = sheet
      .getByRole("button")
      .elements()
      .map((el) => el.textContent);
    await sheet.getByRole("button", { name: "Close" }).click();
    const toggle = page.getByRole("button", { name: "Hide projects on web" });
    toggle.element().dispatchEvent(
      new PointerEvent("pointerdown", {
        bubbles: true,
        button: 0,
        pointerType: "touch",
        isPrimary: true,
      }),
    );
    await expect.element(sheet).toBeVisible();
    expect(
      sheet
        .getByRole("button")
        .elements()
        .map((el) => el.textContent),
    ).toEqual(labels);
    await sheet.getByRole("button", { name: "Move up", exact: true }).click();
    await expect
      .poll(() => app.hosts.getSnapshot().view.order[0])
      .toBe(app.hosts.getSnapshot().view.hosts.find((h) => h.label === "web")?.id);
  });

  it("explains a failed phone reorder and dismisses the notice without changing the order", async () => {
    const { app } = await setup({
      alpha: true,
      hostsClient: (client) => ({
        ...client,
        moveHost: async () => {
          throw new Error("Saved hosts are read-only");
        },
      }),
    });
    await render(<HostsPanel phone shell={app} onConnect={() => {}} />);
    const before = [...app.hosts.getSnapshot().view.order];
    await page.getByRole("button", { name: "More actions for web" }).click();
    await page.getByRole("button", { name: "Move up", exact: true }).click();
    const notice = page.getByRole("status").filter({ hasText: "Could not save host order" });
    await expect
      .element(notice)
      .toHaveTextContent("Could not save host order: Saved hosts are read-only");
    expect(app.hosts.getSnapshot().view.order).toEqual(before);
    await notice.getByRole("button", { name: "Dismiss" }).click();
    await expect.element(notice).not.toBeInTheDocument();
    expect(app.hosts.getSnapshot().notice).toBeUndefined();
  });

  it("shows touch-sized host, project and tab rows, and connection actions", async () => {
    const links = new DrivenLinks();
    const { app, web, api } = await setup({ alpha: true, links, prod: true });
    const done = vi.fn<() => void>();
    await render(
      <PhoneFrame
        active="Hosts"
        onNavigate={() => {}}
        needsInput={undefined}
        header={
          <PhoneScreenHeader screen="Hosts" shell={app} onBack={() => {}} onSearch={() => {}} />
        }
      >
        <HostsPanel phone shell={app} onDone={done} onConnect={() => {}} />
      </PhoneFrame>,
    );
    const webToggle = page.getByRole("button", { name: "Hide projects on web" });
    await expect.element(webToggle).toHaveAccessibleDescription(/prod .*web\.test$/u);
    await expect
      .element(page.getByRole("button", { name: "Hide projects on alpha" }))
      .toHaveAccessibleDescription(/alpha\.test$/u);
    expect(webToggle.element().getBoundingClientRect().height).toBeGreaterThanOrEqual(60);
    const pick = page.getByRole("button", { name: "api", exact: true });
    expect(pick.element().getBoundingClientRect().height).toBeGreaterThanOrEqual(48);
    await pick.click();
    expect(app.getState().pickedProject).toBe(api.id);
    expect(done).toHaveBeenCalledOnce();
    await page.getByRole("button", { name: "Show tabs in Home" }).click();
    const tab = document.querySelector<HTMLButtonElement>(".tm-phone-host-tab")!;
    expect(tab.getBoundingClientRect().height).toBeGreaterThanOrEqual(40);
    tab.click();
    expect(app.workspace.activeTab?.id).toBeDefined();
    expect(done).toHaveBeenCalledTimes(2);
    const card = page.getByRole("region", { name: "web", exact: true });
    links.emit(linkStatus({ kind: "connected" }));
    await expect.element(card.getByText("Connected", { exact: true })).toBeInTheDocument();
    links.emit(linkStatus({ kind: "disabled" }));
    await expect.element(card.getByText("Disabled", { exact: true })).toBeVisible();
    links.emit(
      linkStatus({
        kind: "unreachable",
        sinceMs: null,
        reason: "Test link down",
        class: "networkOrDns",
      }),
    );
    await card.getByRole("button", { name: /Reconnect web/ }).click();
    expect(links.reconnected).toEqual([web.id]);
    links.emit(
      linkStatus({
        kind: "needsAttention",
        reason: "changed key",
        class: "hostKey",
        retryAtMs: null,
      }),
    );
    await card.getByRole("button", { name: /Needs attention/ }).click();
    await expect.element(page.getByRole("dialog", { name: "Review host key: web" })).toBeVisible();
    await userEvent.keyboard("{Escape}");
    await expect.element(page.getByText("No projects on alpha", { exact: false })).toBeVisible();
    await page
      .getByRole("region", { name: "alpha", exact: true })
      .getByRole("button", { name: "Add project" })
      .click();
    await expect.element(page.getByRole("dialog", { name: "Add project" })).toBeVisible();
    await userEvent.keyboard("{Escape}");
  });

  it("opens the full-screen Add host form from both phone entry points", async ({
    onTestFinished,
  }) => {
    const { app } = await setup();
    const { innerWidth, innerHeight } = window;
    onTestFinished(() => page.viewport(innerWidth, innerHeight));
    await page.viewport(390, 844);
    await render(<Root shell={app} />);
    await page
      .getByRole("navigation", { name: "Workspace views" })
      .getByRole("button", { name: "Hosts" })
      .click();
    const addButtons = page.getByRole("button", { name: "Add host", exact: true });
    expect(addButtons.elements()).toHaveLength(2);
    for (const add of addButtons.elements()) {
      if (!(add instanceof HTMLButtonElement)) throw new Error("Expected Add host button");
      add.click();
      const form = page.getByRole("dialog", { name: "Add host" });
      // oxlint-disable-next-line no-await-in-loop -- each entry point opens and dismisses the same modal
      await expect.element(form).toBeVisible();
      const element = form.element();
      if (!(element instanceof HTMLElement)) throw new Error("Expected full-screen host form");
      expect(element.offsetWidth).toBe(document.documentElement.clientWidth);
      expect(element.offsetHeight).toBe(document.documentElement.clientHeight);
      // oxlint-disable-next-line no-await-in-loop -- the next entry point needs the modal closed
      await form.getByRole("button", { name: "Back to Hosts" }).click();
    }
  });

  it("opens the selected project's Files and Changes and gives its ID to each data source", async () => {
    const { app, api } = await setup();
    const initialTab = app.workspace.activeTab?.id;
    expect(initialTab).toBeDefined();
    const initialProject = app.getState().pickedProject;
    const editor = new EditorStore();
    const done = vi.fn<() => void>();
    const files = new FakeProjectFilesClient();
    await files.create(api.id, "phone-only.txt", "file");
    const client: InspectorClient = {
      context: vi.fn<InspectorClient["context"]>(async (id) => id),
      list: vi.fn<InspectorClient["list"]>((id, path) => files.list(id, path)),
      read: (id, path) => files.read(id, path),
      readRange: (id, path, offset, length) => files.readRange(id, path, offset, length),
      mutate: (id, scope, action) => files.mutate(id, scope, action),
      write: (id, _scope, path, text, options) => files.save(id, path, text, options.expected),
      status: async () => ({ branch: "main", changes: [], skipped: 0 }),
      diff: async () => new Uint8Array(),
      branches: async () => ({
        paths: [],
        maxCount: 512,
        maxPathBytes: 4096,
        maxPathsBytes: 16000,
      }),
      saveBranches: async () => {},
      linkTarget: async (_id, path) => ({ path, directory: false }),
      reveal: async () => {},
    };
    const git = new FakeGitClient();
    const status = vi.spyOn(git, "status");
    await render(
      <HostsPanel
        phone
        shell={app}
        inspector={new InspectorStore(client, git)}
        editor={editor}
        onDone={done}
        onConnect={() => {}}
      />,
    );
    const open = async (name: "Files" | "Changes") => {
      await page.getByRole("button", { name: `More actions for ${api.name}` }).click();
      await page
        .getByRole("dialog", { name: `Actions for ${api.name}` })
        .getByRole("button", { name, exact: true })
        .click();
      return page.getByRole("dialog", { name, exact: true });
    };
    const listing = await open("Files");
    await expect.element(listing.getByText("phone-only.txt", { exact: true })).toBeVisible();
    expect(client.list).toHaveBeenCalledWith(api.id, "");
    await listing.getByRole("button", { name: "Back to Hosts" }).click();
    status.mockClear();
    const changes = await open("Changes");
    await expect.element(changes.getByRole("tabpanel", { name: "Changes" })).toBeVisible();
    await expect.poll(() => status.mock.calls.some(([id]) => id === api.id)).toBe(true);
    await changes.getByRole("button", { name: "Back to Hosts" }).click();
    expect(app.workspace.activeTab?.id).toBe(initialTab);
    expect(app.getState().pickedProject).toBe(initialProject);
    expect(done).not.toHaveBeenCalled();

    const reopened = await open("Files");
    const file = reopened.getByRole("treeitem").filter({ hasText: "phone-only.txt" });
    await expect.element(file).toBeVisible();
    const fileRow = file.element();
    if (!(fileRow instanceof HTMLElement)) throw new Error("Expected a focusable file row");
    fileRow.focus();
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => editor.getSnapshot().docs.get(api.id)?.path).toBe("phone-only.txt");
    expect(app.getState().pickedProject).toBe(api.id);
    expect(done).toHaveBeenCalledOnce();
    await expect.element(reopened).not.toBeInTheDocument();
  });

  it("updates the phone summary when a saved host's connection changes", async () => {
    const links = new DrivenLinks();
    const { app, web } = await setup({ links, alpha: true });
    await render(
      <PhoneFrame
        active="Hosts"
        onNavigate={() => {}}
        needsInput={undefined}
        header={
          <PhoneScreenHeader screen="Hosts" shell={app} onBack={() => {}} onSearch={() => {}} />
        }
      >
        <HostsPanel shell={app} onConnect={() => {}} />
      </PhoneFrame>,
    );
    const banner = page.getByRole("banner");
    await expect.element(item("This computer")).toBeVisible();
    await expect.element(item("web")).toBeVisible();
    await expect.element(banner.getByText("3 hosts", { exact: true })).toBeVisible();
    links.emit(linkStatus({ kind: "connected" }));
    await expect.element(banner.getByText("3 hosts, 3 connected")).toBeVisible();
    app.tabs.connectHost(web);
    await app.hosts.deleteHost(web.id);
    const deletedHost = page.getByRole("treeitem", { name: "web", exact: true, level: 1 });
    await expect.element(deletedHost).toHaveAccessibleDescription("This saved host was deleted");
    expect(app.getState().hostLinks.has(web.id)).toBe(false);
    await expect.element(banner.getByText("3 hosts, 2 connected")).toBeVisible();
    links.emit(linkStatus({ kind: "connecting", syncing: false }));
    await expect.element(banner.getByText("3 hosts, 1 connected")).toBeVisible();
  });

  it("collapses everything from the header and closes no tab", async () => {
    const { app } = await setup();
    await show(app);
    const before = app.workspace.getSnapshot().tabs.map((t) => t.id);
    await page.getByRole("button", { name: "Show tabs in Home" }).click();
    expect(names()).toEqual(["This computer", "Home", "Terminal", "web", "api"]);
    await page.getByRole("button", { name: "Collapse all hosts and projects" }).click();
    expect(names()).toEqual(["This computer", "web"]);
    expect(app.workspace.getSnapshot().tabs.map((t) => t.id)).toEqual(before);
    expect(app.workspace.activeTab?.id).toBe(before[0]);
  });

  it("opens the EC2 worktree machine inventory from the Hosts menu", async () => {
    const client = {
      providers: vi.fn<CloudMachinesClient["providers"]>(async () => ["ec2"]),
      scopes: vi.fn<CloudMachinesClient["scopes"]>(async () => []),
      forget: vi.fn<CloudMachinesClient["forget"]>(),
      list: vi.fn<CloudMachinesClient["list"]>(async () => ({ machines: [], incomplete: false })),
      create: vi.fn<CloudMachinesClient["create"]>(),
      terminate: vi.fn<CloudMachinesClient["terminate"]>(),
      ssh: vi.fn<CloudMachinesClient["ssh"]>(),
    } satisfies CloudMachinesClient;
    const { app, projects } = await setup({ cloudMachines: client });
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    await projects.createWorktree(added.id, added.path, "alpha");
    await projects.createWorktree(added.id, added.path, "beta");
    await show(app);
    await page.getByRole("button", { name: "More host actions" }).click();
    await page.getByRole("menuitem", { name: "Worktree machines" }).click();
    await expect.element(page.getByRole("dialog", { name: "Worktree machines" })).toBeVisible();
    await page.getByRole("button", { name: "New EC2 machine" }).click();
    await page.getByRole("button", { name: "Local project", exact: true }).click();
    await page.getByRole("option", { name: /Notes/u }).click();
    await page.getByRole("button", { name: "Checkout", exact: true }).click();
    await expect.element(page.getByRole("option", { name: /task\/alpha/u })).toBeVisible();
    await expect.element(page.getByRole("option", { name: /task\/beta/u })).toBeVisible();
    expect(client.create).not.toHaveBeenCalled();
    expect(client.terminate).not.toHaveBeenCalled();
  });

  it("expands everything from the header menu", async () => {
    const { app } = await setup();
    await show(app);
    await page.getByRole("button", { name: "More host actions" }).click();
    await page.getByRole("menuitem", { name: "Expand all" }).click();
    expect(names()).toEqual(["This computer", "Home", "Terminal", "web", "api", "New terminal"]);
  });

  it("reveals exactly the active tab's host and project", async () => {
    const { app, api } = await setup();
    // A project of This computer that stays closed.
    expect(app.tabs.newTerminalIn(api).ok).toBe(true);
    await show(app);
    await page.getByRole("button", { name: "Collapse all hosts and projects" }).click();
    await page.getByRole("button", { name: "More host actions" }).click();
    await page.getByRole("menuitem", { name: "Reveal active tab" }).click();
    expect(names()).toEqual(["This computer", "web", "api", expect.any(String)]);
    await expect.element(item("api")).toHaveAttribute("aria-expanded", "true");
    await expect.element(item("This computer")).toHaveAttribute("aria-expanded", "false");
    const row = page.getByRole("treeitem").last();
    await expect.element(row).toHaveAttribute("aria-current", "page");
  });

  it("opens a collapsed Hosts region to reveal the active tab", async () => {
    const { app, api } = await setup();
    expect(app.tabs.newTerminalIn(api).ok).toBe(true);
    await show(app);
    const head = page.getByRole("button", { name: "Hosts", exact: true });
    await head.click();
    await expect.element(head).toHaveAttribute("aria-expanded", "false");
    // Closed, the tree is hidden from sight and from the accessibility tree.
    expect(page.getByRole("tree").query()).toBeNull();
    await page.getByRole("button", { name: "More host actions" }).click();
    await page.getByRole("menuitem", { name: "Reveal active tab" }).click();
    await expect.element(head).toHaveAttribute("aria-expanded", "true");
    const row = page.getByRole("treeitem").last();
    await expect.element(row).toBeVisible();
    await expect.element(row).toHaveAttribute("aria-current", "page");
  });

  it("says why Reveal active tab is unavailable with no tab open", async () => {
    const { app } = await setup({ tabs: false });
    await show(app);
    await page.getByRole("button", { name: "More host actions" }).click();
    const reveal = page.getByRole("menuitem", { name: /Reveal active tab/u });
    await expect.element(reveal).toHaveAttribute("aria-disabled", "true");
    await expect.element(reveal).toHaveAccessibleDescription(NO_OPEN_TAB);
  });

  it("opens the tree as it was left on this device", async () => {
    const layout = fakeLayout();
    const first = await setup({ layout });
    const view = await show(first.app);
    await item("This computer").click();
    await page.getByRole("button", { name: "Show tabs in api" }).click();
    await first.app.tree.settled();
    await view.unmount();
    const second = await setup({ layout });
    await show(second.app);
    expect(names()).toEqual(["This computer", "web", "api", "New terminal"]);
  });

  it("selects a project: its last tab, else marks it picked", async () => {
    const { app, api } = await setup();
    await show(app);
    const home = app.workspace.activeTab?.id;
    await item("api").click();
    expect(app.getState().pickedProject).toBe(api.id);
    // Its strip is empty: no other project's tab stays shown.
    expect(app.workspace.activeTab).toBeUndefined();
    expect(app.workspace.getSnapshot().tabs.map((t) => t.id)).toContain(home);
    await expect.element(item("api")).toHaveAttribute("aria-selected", "true");
    await expect.element(item("Home")).toHaveAttribute("aria-selected", "false");
    // A New terminal opens in the project, on its host.
    await page.getByRole("button", { name: "Show tabs in api" }).click();
    await item("New terminal").click();
    expect(app.workspace.activeTab).toMatchObject({ host: api.host, project: api.id });
    const apiTab = app.workspace.activeTab?.id;
    // Home again shows its tab; api again shows the tab it showed last.
    await item("Home").click();
    expect(app.workspace.activeTab?.id).toBe(home);
    await item("api").click();
    expect(app.workspace.activeTab?.id).toBe(apiTab);
  });

  it("drops a picked empty project for the project of the tab already shown", async () => {
    const { app, api } = await setup();
    await show(app);
    const home = app.workspace.activeTab?.id;
    await item("api").click();
    expect(app.getState().pickedProject).toBe(api.id);
    // Home holds the active tab; selecting it changes no tab but ends the pick.
    await item("Home").click();
    expect(app.workspace.activeTab?.id).toBe(home);
    expect(app.getState().pickedProject).toBeUndefined();
    await expect.element(item("Home")).toHaveAttribute("aria-selected", "true");
    await expect.element(item("api")).toHaveAttribute("aria-selected", "false");
    // The same holds for a click on the shown tab's own row.
    await item("api").click();
    await page.getByRole("button", { name: "Show tabs in Home" }).click();
    await item("Terminal").click();
    expect(app.getState().pickedProject).toBeUndefined();
    await expect.element(item("Home")).toHaveAttribute("aria-selected", "true");
  });

  it("selects Home over a connection the tree lists under its saved host", async () => {
    const { app, web } = await setup();
    const home = app.workspace.activeTab?.id;
    app.tabs.connectHost(web);
    const ssh = app.workspace.activeTab?.id;
    expect(ssh).not.toBe(home);
    await show(app);
    await item("Home").click();
    expect(app.workspace.activeTab?.id).toBe(home);
    await expect.element(item("Home")).toHaveAttribute("aria-selected", "true");
  });

  it("marks Home picked without showing a connection when Home has no tab of its own", async () => {
    const { app, web } = await setup({ tabs: false });
    app.tabs.connectHost(web);
    const ssh = app.workspace.activeTab?.id;
    expect(app.workspace.activeTab).toMatchObject({ host: null, project: "home" });
    await show(app);
    await item("Home").click();
    expect(app.workspace.activeTab).toBeUndefined();
    expect(app.workspace.getSnapshot().tabs.map((t) => t.id)).toEqual([ssh]);
    expect(app.getState().pickedProject).toBe("home");
    await expect.element(item("Home")).toHaveAttribute("aria-selected", "true");
  });

  it("narrows the hosts by search and connects the best match on Enter", async () => {
    const { app, web } = await setup();
    const connected: HostView[] = [];
    await show(app, connected);
    await page.getByRole("button", { name: "More host actions" }).click();
    await page.getByRole("menuitem", { name: "Search hosts" }).click();
    await userEvent.type(page.getByRole("searchbox", { name: "Search hosts" }), "web");
    await expect.poll(names).toEqual(["web", "api"]);
    await userEvent.keyboard("{Enter}");
    expect(connected.map((h) => h.id)).toEqual([web.id]);
    await userEvent.keyboard("{Escape}");
    await expect.poll(names).toEqual(["This computer", "Home", "web", "api"]);
  });

  it("connects on Enter the match of what the search holds, before the list narrows", async () => {
    const { app, web } = await setup({ alpha: true });
    const connected: HostView[] = [];
    await show(app, connected);
    await page.getByRole("button", { name: "More host actions" }).click();
    await page.getByRole("menuitem", { name: "Search hosts" }).click();
    const search = page.getByRole("searchbox", { name: "Search hosts" }).element();
    if (!(search instanceof HTMLInputElement)) throw new Error("no search box");
    /** Types `text` and presses Enter before the deferred search renders. */
    const typeAndEnter = async (text: string) => {
      search.focus();
      // The prototype's setter, so React sees the change as typing.
      Reflect.set(HTMLInputElement.prototype, "value", text, search);
      search.dispatchEvent(new Event("input", { bubbles: true }));
      // The urgent render runs in a microtask; the deferred one waits for a task.
      await Promise.resolve();
      expect(names()).toContain("alpha");
      search.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true }));
    };
    await typeAndEnter("web");
    expect(connected.map((h) => h.label)).toEqual(["web"]);
    expect(connected[0]?.id).toBe(web.id);
    // Nothing matches: Enter connects nothing, not the first host by name.
    await typeAndEnter("zzz");
    expect(connected.map((h) => h.label)).toEqual(["web"]);
    await expect.element(page.getByText("No host matches.")).toBeVisible();
  });

  it("opens New group and a group that holds no host in Host tools from the sidebar menu", async () => {
    const { app } = await setup();
    await app.hosts.saveGroup({ name: "staging", parent: null, settings: {} });
    const staging = app.hosts.getSnapshot().view.groups[0]!;
    await show(app);
    // The tree has no group heading, and no host leads to the group.
    expect(names()).not.toContain("staging");
    await page.getByRole("button", { name: "More sidebar actions" }).click();
    await page.getByRole("menuitem", { name: "Edit group staging" }).click();
    expect(app.getState().hostTools).toEqual({ host: null, edit: false, group: staging.id });
    // Host tools holds the form; this panel opens no dialog of its own.
    expect(page.getByRole("dialog").elements()).toHaveLength(0);
    app.hostActions.closeHostTools();
    await page.getByRole("button", { name: "More sidebar actions" }).click();
    await page.getByRole("menuitem", { name: "New group" }).click();
    expect(app.getState().hostTools).toEqual({ host: null, edit: false, group: null });

    await app.hosts.deleteGroup(staging.id);
    await page.getByRole("button", { name: "More sidebar actions" }).click();
    await expect.element(page.getByRole("menuitem", { name: "New group" })).toBeVisible();
    await expect
      .element(page.getByRole("menuitem", { name: "Edit group staging" }))
      .not.toBeInTheDocument();
  });

  it("opens a host's group in Host tools from the host's menu", async () => {
    const { app, web } = await setup();
    await app.hosts.saveGroup({ name: "prod", parent: null, settings: {} });
    const prod = app.hosts.getSnapshot().view.groups[0]!;
    await app.hosts.saveHost({ id: web.id, label: "web", address: "web.test", group: prod.id });
    await show(app);
    await page.getByRole("button", { name: "More actions for web" }).click();
    await page.getByRole("menuitem", { name: "Edit group" }).click();
    expect(app.getState().hostTools).toEqual({ host: web.id, edit: false, group: prod.id });
    expect(page.getByRole("dialog").elements()).toHaveLength(0);
  });

  it("copies the address with the port the host connects on, when it is not 22", async () => {
    const copied: string[] = [];
    const clipboard: TextClipboard = {
      readText: () => Promise.resolve(""),
      writeText: (text) => {
        copied.push(text);
        return Promise.resolve();
      },
    };
    const { app, web } = await setup({ clipboard });
    await show(app);
    await copyAddressOfWeb();
    await app.hosts.saveHost({
      id: web.id,
      label: "web",
      address: "web.test",
      settings: { user: "root", port: 1000 },
    });
    await copyAddressOfWeb();
    // A port the host inherits from its group.
    await app.hosts.saveGroup({ name: "lab", parent: null, settings: { port: 2222 } });
    const lab = app.hosts.getSnapshot().view.groups[0]!;
    await app.hosts.saveHost({ id: web.id, label: "web", address: "::1", group: lab.id });
    await copyAddressOfWeb();
    await expect.poll(() => copied).toEqual(["me@web.test", "root@web.test:1000", "me@[::1]:2222"]);
  });

  it("keeps the port in the copied address while an identity has to supply the user", async () => {
    const copied: string[] = [];
    const clipboard: TextClipboard = {
      readText: () => Promise.resolve(""),
      writeText: (text) => {
        copied.push(text);
        return Promise.resolve();
      },
    };
    const { app, web } = await setup({
      clipboard,
      hostsClient: (client) => ({
        ...client,
        list: async () => identityPending(await client.list()),
        saveHost: async (host) => identityPending(await client.saveHost(host)),
        saveGroup: async (group) => identityPending(await client.saveGroup(group)),
      }),
    });
    await show(app);
    await app.hosts.saveHost({
      id: web.id,
      label: "web",
      address: "db.test",
      settings: { identity: "deploy", port: 2222 },
    });
    await expect.poll(() => app.hosts.getSnapshot().view.hosts[0]?.target).toBeNull();
    await copyAddressOfWeb();
    // A port the host inherits from its group.
    await app.hosts.saveGroup({ name: "lab", parent: null, settings: { port: 2200 } });
    const lab = app.hosts.getSnapshot().view.groups[0]!;
    await app.hosts.saveHost({
      id: web.id,
      label: "web",
      address: "db.test",
      group: lab.id,
      settings: { identity: "deploy" },
    });
    await copyAddressOfWeb();
    await expect.poll(() => copied).toEqual(["db.test:2222", "db.test:2200"]);
  });

  it("connects and edits a host from its menu", async () => {
    const { app, web } = await setup();
    const connected: HostView[] = [];
    await show(app, connected);
    await page.getByRole("button", { name: "More actions for web" }).click();
    await page.getByRole("menuitem", { name: "Connect" }).click();
    expect(connected.map((h) => h.id)).toEqual([web.id]);
    await page.getByRole("button", { name: "More actions for web" }).click();
    await page.getByRole("menuitem", { name: "Edit host" }).click();
    expect(app.getState().hostTools).toEqual({ host: web.id, edit: true });
  });
  it("gives focus back to what opened Add host, and to the pane only once that is gone", async () => {
    const { app } = await setup();
    await render(<Root shell={app} />);
    const focusPane = vi.spyOn(app, "focusActivePane");
    const dialog = page.getByRole("dialog", { name: "Add host" });
    // Its shortcut over a focused row of the docked tree: focus comes back to the row.
    const web = item("web");
    web.element().focus();
    await expect.element(web).toHaveFocus();
    app.hostActions.addHost();
    await expect.element(dialog).toBeVisible();
    await userEvent.keyboard("{Escape}");
    await expect.element(dialog).not.toBeInTheDocument();
    await frames(2);
    await expect.element(web).toHaveFocus();
    expect(focusPane).not.toHaveBeenCalled();
    // From the palette, whose input is gone once Add host shows: the pane takes it.
    const palette = document.createElement("input");
    document.body.append(palette);
    palette.focus();
    app.hostActions.addHost();
    await expect.element(dialog).toBeVisible();
    palette.remove();
    await userEvent.keyboard("{Escape}");
    await expect.element(dialog).not.toBeInTheDocument();
    await expect.poll(() => focusPane.mock.calls.length).toBe(1);
  });

  it("checks a saved host's environment in Add host, its imported ProxyCommand read-only", async () => {
    const { app } = await setup();
    const command = "cloudflared access ssh --hostname %h";
    await app.hosts.saveHost({
      label: "edge",
      address: "edge.test",
      tags: [],
      settings: { user: "ops", route: { kind: "proxyCommand", command } },
    });
    await show(app);
    await page.getByRole("button", { name: "More actions for edge" }).click();
    await page.getByRole("menuitem", { name: "Check environment…" }).click();
    const dialog = page.getByRole("dialog", { name: "Check edge" });
    await expect.element(dialog).toBeVisible();
    await expect
      .element(dialog.getByRole("textbox", { name: "Host name or IP" }))
      .toHaveValue("edge.test");
    await expect.element(dialog.getByRole("textbox", { name: "User name" })).toHaveValue("ops");
    // Advanced starts open, as the host has a route of its own.
    await expect
      .element(dialog.getByRole("button", { name: "Advanced" }))
      .toHaveAttribute("aria-expanded", "true");
    const proxy = dialog.getByRole("textbox", { name: "Proxy command" });
    await expect.element(proxy).toHaveValue(command);
    await expect.element(proxy).toHaveAttribute("readonly");
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
  });

  it("keeps the task name fixed while preparing its setup decision", async () => {
    let release!: (value: [string, string[][]]) => void;
    const { app, projects } = await setup({
      worktreeSetup: () =>
        new Promise((resolve) => {
          release = resolve;
        }),
    });
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    await show(app);
    await page.getByRole("button", { name: "More actions for Notes" }).click();
    await page.getByRole("menuitem", { name: "Task worktrees..." }).click();
    const field = page.getByRole("textbox", { name: "Task name" });
    await field.fill("chosen");
    await page.getByRole("button", { name: "Create worktree" }).click();
    await expect.element(field).toBeDisabled();
    release(["source", []]);
    await expect.element(field).not.toBeInTheDocument();
    expect(await projects.taskWorktrees(added.id)).toContainEqual(
      expect.objectContaining({ branch: "task/chosen" }),
    );
  });

  it.each([
    ["Cancel", 0],
    ["Create without setup", 1],
  ] as const)("honors %s without running setup", async (decision, count) => {
    const { review, projects, added, run } = await openSetupReview();
    await review.getByRole("button", { name: decision, exact: true }).click();
    await expect.element(review).not.toBeInTheDocument();
    expect(run).not.toHaveBeenCalled();
    expect(await projects.taskWorktrees(added.id)).toHaveLength(count);
  });

  it("Create and run setup submits the reviewed source and reports failure in the created checkout", async () => {
    const { review, added, run, commands } = await openSetupReview();
    expect(run).not.toHaveBeenCalled();
    await review.getByRole("button", { name: "Create and run setup" }).click();
    await expect
      .element(page.getByRole("alert"))
      .toHaveTextContent(
        "Setup stopped. Setup command 1 exited with status 2. The checkout and any changes remain.",
      );
    expect(run).toHaveBeenCalledWith(added.id, added.path, "docs", ["reviewed-project", commands]);
  });

  it("keeps a CLI-created checkout visible when an older project list arrives last (#851)", async () => {
    const lifecycle = new FakeLifecycle();
    const old = deferred();
    const list = vi
      .fn<ProjectsClient["taskWorktrees"]>()
      .mockReturnValueOnce(old.promise)
      .mockResolvedValue([{ branch: "task/from-cli", path: "/home/me/notes-task-from-cli" }]);
    const { app } = await setup({ lifecycle, taskWorktrees: list });
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    await show(app);
    await page.getByRole("button", { name: "Show tabs in Notes" }).click();
    await expect.poll(() => list.mock.calls).toEqual([[added.id]]);
    lifecycle.worktreeCreated(added.id);
    await expect.element(item("task/from-cli")).toBeVisible();
    old.resolve([]);
    await frames(2);
    expect(list.mock.calls).toEqual([[added.id], [added.id]]);
    await expect.element(item("task/from-cli")).toBeVisible();
  });

  it("ignores collapsed projects and keeps the newest CLI refresh after another registration (#851)", async () => {
    const lifecycle = new FakeLifecycle();
    const first = deferred();
    const list = vi
      .fn<ProjectsClient["taskWorktrees"]>()
      .mockResolvedValueOnce([])
      .mockReturnValueOnce(first.promise)
      .mockResolvedValue([{ branch: "task/latest", path: "/home/me/notes-task-latest" }]);
    const { app } = await setup({ lifecycle, taskWorktrees: list });
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    await show(app);
    lifecycle.worktreeCreated(added.id);
    lifecycle.worktreeCreated("removed");
    expect(list).not.toHaveBeenCalled();
    await page.getByRole("button", { name: "Show tabs in Notes" }).click();
    await expect.poll(() => list.mock.calls).toEqual([[added.id]]);
    lifecycle.worktreeCreated(added.id);
    lifecycle.worktreeCreated(added.id);
    await expect.element(item("task/latest")).toBeVisible();
    first.resolve([]);
    await frames(2);
    await expect.element(item("task/latest")).toBeVisible();
    expect(list.mock.calls).toEqual([[added.id], [added.id], [added.id]]);
  });

  it("defers reads for an expanded project under a collapsed host until it reopens (#851)", async () => {
    const lifecycle = new FakeLifecycle();
    const list = vi
      .fn<ProjectsClient["taskWorktrees"]>()
      .mockResolvedValue([{ branch: "task/cli", path: "/srv/api-task-cli" }]);
    const { app, api } = await setup({ lifecycle, taskWorktrees: list });
    app.tree.setOpen(hostKey(api.host), false);
    app.tree.setOpen(projectKey(api.id), true);
    await show(app);
    lifecycle.worktreeCreated(api.id);
    expect(list).not.toHaveBeenCalled();
    app.tree.setOpen(hostKey(api.host), true);
    await expect.element(item("task/cli")).toBeVisible();
    expect(list.mock.calls).toEqual([[api.id]]);
    app.tree.setOpen(hostKey(api.host), false);
    lifecycle.worktreeCreated(api.id);
    await frames(2);
    expect(list).toHaveBeenCalledTimes(1);
    app.tree.setOpen(hostKey(api.host), true);
    await expect.poll(() => list.mock.calls).toEqual([[api.id], [api.id]]);
  });

  it("shares the CLI refresh with a pending dialog without restoring the old checkout list (#851)", async () => {
    const lifecycle = new FakeLifecycle();
    const old = deferred();
    const list = vi
      .fn<ProjectsClient["taskWorktrees"]>()
      .mockResolvedValueOnce([])
      .mockReturnValueOnce(old.promise)
      .mockResolvedValue([{ branch: "task/latest", path: "/home/me/notes-task-latest" }]);
    const { app } = await setup({ lifecycle, taskWorktrees: list });
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    await show(app);
    await page.getByRole("button", { name: "Show tabs in Notes" }).click();
    await expect.poll(() => list.mock.calls).toHaveLength(1);
    await page.getByRole("button", { name: "More actions for Notes" }).click();
    await page.getByRole("menuitem", { name: "Task worktrees..." }).click();
    await expect.poll(() => list.mock.calls).toHaveLength(2);
    lifecycle.worktreeCreated(added.id);
    const dialog = page.getByRole("dialog", { name: "Task worktrees for Notes" });
    await expect.element(dialog.getByText("task/latest", { exact: true })).toBeVisible();
    old.resolve([]);
    await frames(2);
    expect(list).toHaveBeenCalledTimes(3);
    await expect.element(dialog.getByText("task/latest", { exact: true })).toBeVisible();
    await userEvent.keyboard("{Escape}");
    await expect.element(item("task/latest")).toBeVisible();
  });

  it.each(["resolves", "rejects"])(
    "keeps a CLI registration when the older post-removal read %s (#851)",
    async (outcome) => {
      const { app, gate, lifecycle, list, projects, added, dialog } = await startWorktreeRemoval();
      const old = deferred();
      list.mockReturnValueOnce(old.promise);
      gate.resolve();
      await expect.poll(() => list.mock.calls).toHaveLength(1);
      const task = await projects.createWorktree(added.id, added.path, "cli");
      const published = deferred();
      const unsubscribe = app.projects.onTaskWorktrees((_, rows) => published.resolve([...rows]));
      lifecycle.worktreeCreated(added.id);
      await expect(published.promise).resolves.toEqual([task]);
      unsubscribe();
      if (outcome === "rejects") old.reject(new Error("Obsolete list failure"));
      else old.resolve([]);
      await expect.element(dialog).toBeVisible();
      await expect.element(dialog.getByText(task.branch, { exact: true })).toBeVisible();
      await expect.element(dialog.getByRole("alert")).not.toBeInTheDocument();
      await userEvent.keyboard("{Escape}");
      await expect.element(item(task.branch)).toBeVisible();
      await expect.element(item("task/old")).not.toBeInTheDocument();
    },
  );

  it.each(["before", "after"])(
    "keeps CLI rows arriving %s a failed refresh when removal is refused and creation follows (#851)",
    async (order) => {
      const { gate, list, lifecycle, projects, added, dialog, confirmation } =
        await startWorktreeRemoval();
      const cli = deferred();
      const refresh = deferred();
      const task = await projects.createWorktree(added.id, added.path, "cli");
      const snapshot = await projects.taskWorktrees(added.id);
      list.mockReturnValueOnce(cli.promise).mockReturnValueOnce(refresh.promise);
      lifecycle.worktreeCreated(added.id);
      gate.reject(new Error("Commit your changes first."));
      await expect.poll(() => list.mock.calls.length).toBe(2);
      if (order === "before") cli.resolve(snapshot);
      await frames(2);
      refresh.reject(new Error("Refresh failed"));
      await expect
        .element(
          confirmation.getByRole("alert").getByText("Commit your changes first.", { exact: true }),
        )
        .toBeVisible();
      const cancel = confirmation.getByRole("button", { name: "Cancel" });
      await expect.element(cancel).toBeEnabled();
      await cancel.click();
      if (order === "after") cli.resolve(snapshot);
      await expect.element(dialog.getByText("task/old", { exact: true })).toBeVisible();
      await expect.element(dialog.getByText(task.branch, { exact: true })).toBeVisible();
      await dialog.getByRole("textbox", { name: "Task name" }).fill("other");
      await dialog.getByRole("button", { name: "Create worktree" }).click();
      await expect.element(item("task/other")).toBeVisible();
      await expect.element(item(task.branch)).toBeVisible();
      await expect.element(item("task/old")).toBeVisible();
    },
  );

  it.each([
    { outcome: "resolves", order: "before" },
    { outcome: "resolves", order: "after" },
    { outcome: "rejects", order: "before" },
    { outcome: "rejects", order: "after" },
  ])(
    "keeps a confirmed removal when its refresh $outcome $order a later CLI failure (#851)",
    async ({ outcome, order }) => {
      const { gate, list, lifecycle, projects, added, dialog } = await startWorktreeRemoval();
      const refresh = deferred();
      const cli = deferred();
      list.mockReturnValueOnce(refresh.promise).mockReturnValueOnce(cli.promise);
      gate.resolve();
      await expect.poll(() => list.mock.calls.length).toBe(1);
      const other = await projects.createWorktree(added.id, added.path, "other");
      lifecycle.worktreeCreated(added.id);
      const finishRefresh = () => {
        if (outcome === "resolves") refresh.resolve([other]);
        else refresh.reject(new Error("Removal refresh failed"));
      };
      if (order === "before") finishRefresh();
      await frames(2);
      cli.reject(new Error("CLI refresh failed"));
      await frames(2);
      if (order === "after") finishRefresh();
      await expect.element(dialog).toBeVisible();
      await expect.element(dialog.getByRole("alert")).toHaveTextContent("CLI refresh failed");
      expect(dialog.getByText("task/old", { exact: true }).elements()).toHaveLength(0);
      const expected = outcome === "resolves" ? 1 : 0;
      await expect
        .poll(() => dialog.getByText(other.branch, { exact: true }).elements().length)
        .toBe(expected);
      await userEvent.keyboard("{Escape}");
      await expect.element(item("task/old")).not.toBeInTheDocument();
      expect(item(other.branch).elements()).toHaveLength(expected);
    },
  );

  it.each([
    { order: "before", identity: "same", retained: false },
    { order: "after", identity: "same", retained: false },
    { order: "after", identity: null, retained: false },
    { order: "after", identity: "replacement", retained: true },
  ])(
    "keeps CLI rows arriving $order removal refresh failure with identity $identity (#851)",
    async ({ order, identity, retained }) => {
      const { lifecycle, gate, list, projects, added, dialog } = await startWorktreeRemoval();
      const cli = deferred();
      const task = await projects.createWorktree(added.id, added.path, "cli");
      const snapshot = structuredClone(await projects.taskWorktrees(added.id));
      if (identity !== "same") snapshot[0]!.identity = identity;
      list.mockReturnValueOnce(cli.promise).mockRejectedValueOnce(new Error("Refresh failed"));
      lifecycle.worktreeCreated(added.id);
      if (order === "before") cli.resolve(snapshot);
      await frames(2);
      gate.resolve();
      await expect.poll(() => list.mock.calls.length).toBe(2);
      if (order === "after") cli.resolve(snapshot);
      await expect
        .element(dialog.getByRole("alert"))
        .toHaveTextContent(
          "Worktree removed. Reopen Task worktrees to refresh the list. Refresh failed",
        );
      await expect.element(dialog.getByText(task.branch, { exact: true })).toBeVisible();
      expect(dialog.getByText("task/old", { exact: true }).elements()).toHaveLength(
        retained ? 1 : 0,
      );
      await userEvent.keyboard("{Escape}");
      await expect.element(item(task.branch)).toBeVisible();
      expect(item("task/old").elements()).toHaveLength(retained ? 1 : 0);
    },
  );

  it("keeps CLI rows when the dialog closes before the removal fallback finishes (#851)", async () => {
    const { task, finish, list } = await closeDuringRemovalFallback();
    finish();
    await expect.element(item(task.branch)).toBeVisible();
    await expect.element(item("task/old")).not.toBeInTheDocument();
    expect(list).toHaveBeenCalledTimes(2);
  });

  it("ignores a closed dialog's removal fallback after a newer registration (#851)", async () => {
    const { lifecycle, projects, added, task, finish } = await closeDuringRemovalFallback();
    await projects.removeWorktree(added.id, added.path, task.branch, task.path);
    const latest = await projects.createWorktree(added.id, added.path, "latest");
    lifecycle.worktreeCreated(added.id);
    await expect.element(item(latest.branch)).toBeVisible();
    finish();
    await frames(2);
    await expect.element(item(latest.branch)).toBeVisible();
    await expect.element(item(task.branch)).not.toBeInTheDocument();
    await expect.element(item("task/old")).not.toBeInTheDocument();
  });

  it("discards the closed dialog's removal fallback while the host is collapsed (#851)", async () => {
    const { app, added, list, task, finish } = await closeDuringRemovalFallback();
    app.tree.setOpen(hostKey(added.host), false);
    await frames(2);
    const publish = vi.spyOn(app.projects, "publishTaskWorktrees");
    finish();
    await frames(2);
    expect(publish).not.toHaveBeenCalled();
    expect(list).toHaveBeenCalledTimes(2);
    app.tree.setOpen(hostKey(added.host), true);
    await expect.element(item(task.branch)).toBeVisible();
    await expect.element(item("task/old")).not.toBeInTheDocument();
    expect(list).toHaveBeenCalledTimes(3);
  });

  it("does not publish the closed dialog's removal fallback from an unmounted tree (#851)", async () => {
    const { app, panel, finish } = await closeDuringRemovalFallback();
    await panel.unmount();
    const publish = vi.spyOn(app.projects, "publishTaskWorktrees");
    finish();
    await frames(2);
    expect(publish).not.toHaveBeenCalled();
  });

  it.each(["before", "after"])(
    "recovers a CLI list arriving %s the replacement fails after dialog close (#851)",
    async (order) => {
      const { cli, replacement, task } = await closeDuringCliRefresh();
      if (order === "before") cli.resolve([task]);
      await frames(2);
      replacement.reject(new Error("Replacement failed"));
      await frames(2);
      if (order === "after") cli.resolve([task]);
      await frames(2);
      await expect.element(item("task/dialog")).toBeVisible();
      await expect.element(item(task.branch)).toBeVisible();
    },
  );

  it("keeps one row when the CLI fallback already includes the dialog checkout (#851)", async () => {
    const { projects, added, cli, replacement, task } = await closeDuringCliRefresh();
    cli.resolve(await projects.taskWorktrees(added.id));
    replacement.reject(new Error("Replacement failed"));
    await expect.element(item(task.branch)).toBeVisible();
    expect(item("task/dialog").elements()).toHaveLength(1);
  });

  it("trusts a successful replacement when the CLI checkout was removed (#851)", async () => {
    const { projects, added, cli, replacement, task } = await closeDuringCliRefresh();
    await projects.removeWorktree(added.id, added.path, task.branch, task.path);
    await projects.createWorktree(added.id, added.path, "latest");
    replacement.resolve(await projects.taskWorktrees(added.id));
    await expect.element(item("task/latest")).toBeVisible();
    cli.resolve([task]);
    await frames(2);
    await expect.element(item("task/latest")).toBeVisible();
    await expect.element(item(task.branch)).not.toBeInTheDocument();
  });

  it("ignores the creation fallback after a newer registration (#851)", async () => {
    const { app, added, projects, lifecycle, cli, replacement, task } =
      await closeDuringCliRefresh();
    replacement.reject(new Error("Replacement failed"));
    await frames(2);
    await projects.removeWorktree(added.id, added.path, task.branch, task.path);
    await projects.createWorktree(added.id, added.path, "latest");
    lifecycle.worktreeCreated(added.id);
    await expect.element(item("task/latest")).toBeVisible();
    cli.resolve([task]);
    await frames(2);
    await expect.element(item("task/latest")).toBeVisible();
    await expect.element(item(task.branch)).not.toBeInTheDocument();
    expect(app.tree.isOpen(projectKey(added.id))).toBe(true);
  });

  it("does not publish a creation fallback from an unmounted tree (#851)", async () => {
    const { app, panel, cli, replacement, task } = await closeDuringCliRefresh();
    await panel.unmount();
    const published = vi.spyOn(app.projects, "publishTaskWorktrees");
    replacement.reject(new Error("Replacement failed"));
    cli.resolve([task]);
    await frames(2);
    expect(published).not.toHaveBeenCalled();
  });

  it.each(["before", "after"])(
    "retains both checkouts when a dialog creation finishes %s the CLI list arrives (#851)",
    async (order) => {
      const { gate, cli, task, dialog } = await startConcurrentCreation();
      if (order === "after") {
        cli.resolve([task]);
        await frames(2);
      }
      gate.resolve();
      await expect.element(dialog).not.toBeInTheDocument();
      if (order === "before") cli.resolve([task]);
      await frames(2);
      await expect.element(item("task/dialog")).toBeVisible();
      await expect.element(item(task.branch)).toBeVisible();
    },
  );

  it("invalidates a closed rail dialog's cached list without reading until expansion (#851)", async () => {
    const lifecycle = new FakeLifecycle();
    const list = vi.fn<ProjectsClient["taskWorktrees"]>();
    const { app, projects } = await setup({ lifecycle, taskWorktrees: list });
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    list.mockImplementation((id) => projects.taskWorktrees(id));
    await projects.createWorktree(added.id, added.path, "prior");
    await show(app);
    // The rail opens this dialog without revealInTree.
    const dialog = await render(
      <TaskWorktreesDialog shell={app} project={added} onClose={() => {}} />,
    );
    await expect.element(page.getByText("task/prior", { exact: true })).toBeVisible();
    await dialog.unmount();
    expect(app.tree.isOpen(projectKey(added.id))).toBe(false);
    const task = await projects.createWorktree(added.id, added.path, "cli");
    lifecycle.worktreeCreated(added.id);
    expect(list).toHaveBeenCalledTimes(1);
    await page.getByRole("button", { name: "Show tabs in Notes" }).click();
    await expect.element(item(task.branch)).toBeVisible();
    expect(list).toHaveBeenCalledTimes(2);
  });

  it("enables creation only after SSH review when the CLI list arrives first (#851)", async () => {
    const { review, list, create } = await openPendingSshReview();
    review.resolve(["connection", []]);
    await expect.element(create).toBeEnabled();
    await expect.element(create).toHaveAccessibleDescription("");
    expect(list).toHaveBeenCalledTimes(1);
  });

  it("shows SSH review failure even when a CLI list already arrived (#851)", async () => {
    const { review, list, create } = await openPendingSshReview();
    review.reject(new Error("SSH review failed"));
    await expect.element(page.getByRole("alert")).toHaveTextContent("SSH review failed");
    await expect.element(create).toBeDisabled();
    await expect.element(create).toHaveAccessibleDescription("SSH review failed");
    expect(list).toHaveBeenCalledTimes(1);
  });

  it("creates a worktree from the command palette in the selected local project", async () => {
    const { app, projects } = await setup();
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    const { added: other } = await app.projects.add({ path: "/home/me/archive", name: "Archive" });
    await projects.createWorktree(added.id, added.path, "existing");
    await render(
      <>
        <HostsPanel shell={app} onConnect={() => {}} />
        <Palette shell={app} />
      </>,
    );
    await page.getByRole("button", { name: "Show tabs in Notes" }).click();
    await expect.element(item("task/existing")).toBeVisible();
    await item("Notes").click();
    app.setPaletteOpen(true);
    await page.getByRole("combobox", { name: "Search commands" }).fill("create task worktree");
    await expect.element(page.getByRole("option", { name: /Create task worktree/ })).toBeVisible();
    await userEvent.keyboard("{Enter}");
    const dialog = page.getByRole("dialog", { name: "Task worktrees for Notes" });
    await dialog.getByRole("textbox", { name: "Task name" }).fill("from-palette");
    await dialog.getByRole("button", { name: "Create worktree" }).click();
    await expect.element(item("task/from-palette")).toBeVisible();
    await expect.element(item("task/existing")).toBeVisible();
    expect(await projects.taskWorktrees(added.id)).toContainEqual(
      expect.objectContaining({
        branch: "task/from-palette",
        path: "/home/me/notes-task-from-palette",
      }),
    );
    expect(await projects.taskWorktrees(other.id)).toEqual([]);
  });

  it("updates the worktree command when the picked project changes while searching", async () => {
    const { app, projects } = await setup();
    const { added: notes } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    const { added: archive } = await app.projects.add({
      path: "/home/me/archive",
      name: "Archive",
    });
    app.tabs.selectProject(notes);
    app.setPaletteOpen(true);
    await render(<Palette shell={app} />);
    await page.getByRole("combobox", { name: "Search commands" }).fill("create task worktree");
    await expect
      .element(page.getByRole("option", { name: /Create task worktree.*Notes/ }))
      .toBeVisible();
    const home = app.projects.getSnapshot().projects.find((project) => project.home);
    if (!home) throw new Error("Home project missing");
    // The selection changes before the palette handles the same Enter event.
    page
      .getByRole("combobox", { name: "Search commands" })
      .element()
      .addEventListener("keydown", () => app.tabs.selectProject(home), {
        capture: true,
        once: true,
      });
    await userEvent.keyboard("{Enter}");
    await expect.element(page.getByRole("dialog", { name: "Command palette" })).toBeVisible();
    await expect
      .element(page.getByRole("status"))
      .toHaveTextContent("Select a saved project to create a task worktree.");
    app.tabs.selectProject(home);
    await expect
      .element(page.getByRole("option", { name: /Create task worktree.*Home/ }))
      .toBeVisible();
    await userEvent.keyboard("{Enter}");
    await expect.element(page.getByRole("dialog", { name: "Command palette" })).toBeVisible();
    app.tabs.selectProject(archive);
    await expect
      .element(page.getByRole("option", { name: /Create task worktree.*Archive/ }))
      .toBeVisible();
    expect(page.getByRole("status").element().textContent).toBe("");
    await userEvent.keyboard("{Enter}");
    const dialog = page.getByRole("dialog", { name: "Task worktrees for Archive" });
    await dialog.getByRole("textbox", { name: "Task name" }).fill("current");
    await dialog.getByRole("button", { name: "Create worktree" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(await projects.taskWorktrees(notes.id)).toEqual([]);
    expect(await projects.taskWorktrees(archive.id)).toEqual([
      expect.objectContaining({ branch: "task/current", path: "/home/me/archive-task-current" }),
    ]);
  });

  it("uses the active tab's project when opening its worktree dialog from the palette", async () => {
    const { app } = await setup();
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    const { added: archive } = await app.projects.add({
      path: "/home/me/archive",
      name: "Archive",
    });
    expect(app.tabs.newTerminalIn(archive).ok).toBe(true);
    const archiveTab = app.workspace.activeTab!.id;
    expect(app.tabs.newTerminalIn(added).ok).toBe(true);
    expect(app.getState().pickedProject).toBeUndefined();
    app.setPaletteOpen(true);
    await render(<Palette shell={app} />);
    await page.getByRole("combobox", { name: "Search commands" }).fill("create task worktree");
    await expect
      .element(page.getByRole("option", { name: /Create task worktree.*Notes/ }))
      .toBeVisible();
    app.tabs.showTab(archiveTab);
    await expect
      .element(page.getByRole("option", { name: /Create task worktree.*Archive/ }))
      .toBeVisible();
    await userEvent.keyboard("{Enter}");
    await expect
      .element(page.getByRole("dialog", { name: "Task worktrees for Archive" }))
      .toBeVisible();
  });

  it("opens the saved host from the palette and creates only after the user submits", async () => {
    const create = vi.fn<ProjectsClient["createWorktree"]>().mockResolvedValue({
      branch: "task/remote",
      path: "/srv/api-task-remote",
      identity: null,
    });
    const preview = vi
      .fn<ProjectsClient["worktreeSetup"]>()
      .mockResolvedValue(["connection-and-source", []]);
    const { app, api } = await setup({ createWorktree: create, worktreeSetup: preview });
    const { added: local } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    app.tabs.selectProject(local);
    await render(<Palette shell={app} />);
    const open = async () => {
      app.setPaletteOpen(true);
      await page.getByRole("combobox", { name: "Search commands" }).fill("create task worktree");
      await userEvent.keyboard("{Enter}");
      const initial = page.getByRole("dialog", { name: "Task worktrees for Notes" });
      await initial.getByRole("combobox", { name: "Host and project" }).selectOptions(api.id);
      const dialog = page.getByRole("dialog", { name: `Task worktrees for ${api.name}` });
      await expect
        .element(dialog.getByRole("combobox", { name: "Host and project" }))
        .toHaveValue(api.id);
      await dialog.getByRole("textbox", { name: "Task name" }).fill("remote");
      return dialog;
    };
    const first = await open();
    await userEvent.keyboard("{Escape}");
    await expect.element(first).not.toBeInTheDocument();
    expect(create).not.toHaveBeenCalled();
    const second = await open();
    await second.getByRole("button", { name: "Create worktree" }).click();
    await expect.element(second).not.toBeInTheDocument();
    expect(preview).toHaveBeenCalledWith(api.id, api.path, api.host);
    expect(create.mock.calls).toEqual([
      [api.id, api.path, "remote", "connection-and-source", api.host],
    ]);
  });

  it("reviews remote setup on its selected host and runs it only on explicit confirmation", async () => {
    const commands = [["/bin/sh", "-c", "pwd -P > setup.cwd"]];
    const create = vi.fn<ProjectsClient["createWorktree"]>().mockResolvedValue({
      branch: "task/remote",
      path: "/srv/api-task-remote",
      identity: "remote-id",
    });
    const run = vi
      .fn<ProjectsClient["createWorktreeWithSetup"]>()
      .mockResolvedValue([
        { branch: "task/remote", path: "/srv/api-task-remote", identity: "remote-id" },
        null,
      ]);
    const { app, api, web } = await setup({
      createWorktree: create,
      createWorktreeWithSetup: run,
      worktreeSetup: async () => ["saved-connection", commands],
    });
    const { added: local } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    app.tabs.selectProject(local);
    await render(<Palette shell={app} />);
    const open = async () => {
      app.setPaletteOpen(true);
      await page.getByRole("combobox", { name: "Search commands" }).fill("create task worktree");
      await userEvent.keyboard("{Enter}");
      const initial = page.getByRole("dialog", { name: "Task worktrees for Notes" });
      await initial.getByRole("combobox", { name: "Host and project" }).selectOptions(api.id);
      const dialog = page.getByRole("dialog", { name: `Task worktrees for ${api.name}` });
      await dialog.getByRole("textbox", { name: "Task name" }).fill("remote");
      await dialog.getByRole("button", { name: "Create worktree" }).click();
      return page.getByRole("dialog", { name: "Set up the new worktree?" });
    };
    const first = await open();
    await expect
      .element(first.getByText(JSON.stringify(commands[0]), { exact: true }))
      .toBeVisible();
    await expect.element(first.getByText(web.label, { exact: true })).toBeVisible();
    await first.getByRole("button", { name: "Cancel" }).click();
    expect(create).not.toHaveBeenCalled();
    expect(run).not.toHaveBeenCalled();
    await page
      .getByRole("dialog", { name: `Task worktrees for ${api.name}` })
      .getByRole("button", { name: "Create worktree" })
      .click();
    await page.getByRole("button", { name: "Create without setup" }).click();
    expect(create.mock.calls).toEqual([[api.id, api.path, "remote", "saved-connection", api.host]]);
    expect(run).not.toHaveBeenCalled();
    const last = await open();
    await last.getByRole("button", { name: "Create and run setup" }).click();
    expect(run.mock.calls).toEqual([
      [api.id, api.path, "remote", ["saved-connection", commands], api.host],
    ]);
    await expect
      .element(
        page
          .getByRole("dialog", { name: "Worktree created" })
          .getByText("/srv/api-task-remote", { exact: true }),
      )
      .toBeVisible();
  });

  it("checks the selected task port once per request and replaces the previous conflict result", async () => {
    let resolveLate!: (busy: boolean) => void;
    const check = vi
      .fn<ProjectsClient["taskPortInUse"]>()
      .mockResolvedValueOnce(true)
      .mockResolvedValueOnce(true)
      .mockResolvedValueOnce(false)
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            resolveLate = resolve;
          }),
      );
    const { app, projects } = await setup({ taskPortInUse: check });
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    const task = await projects.createWorktree(added.id, added.path, "service");
    app.tree.setOpen(projectKey(added.id), true);
    await show(app);
    const row = page.getByRole("treeitem", { name: "task/service", exact: true });
    await row.click();
    const dialog = page.getByRole("dialog", { name: "task/service" });
    const form = dialog.getByRole("form", { name: "Task service port" });
    const field = form.getByRole("textbox", { name: "Local TCP port" });
    const button = form.getByRole("button", { name: "Check port" });
    const result = form.getByRole("status");
    // Render normal PTY output while this row is open. Error-looking prose must
    // neither check a port nor copy the command's text into the task dialog.
    expect(app.tabs.newTerminalIn(added).ok).toBe(true);
    const pane = app.workspace.terminal(app.workspace.activeTab!.focused)!;
    await new Promise<void>((done) =>
      pane.terminal.write(
        "Example: EADDRINUSE 127.0.0.1:3000 token=synthetic-private-value\r\n",
        done,
      ),
    );
    await expect.poll(() => result.element().textContent).toBe("");
    expect(dialog.element().textContent).not.toContain("synthetic-private-value");
    await field.fill("3000");
    expect(check).not.toHaveBeenCalled();
    await button.click();
    await expect
      .element(result)
      .toHaveTextContent(
        "127.0.0.1:3000 was in use when checked. Local worktrees share this port. Choose a different port for this task.",
      );
    await button.click();
    await expect
      .element(result)
      .toHaveTextContent(
        "127.0.0.1:3000 was in use when checked. Local worktrees share this port. Choose a different port for this task.",
      );
    expect(form.element().querySelectorAll("output")).toHaveLength(1);
    const selection = { projectId: added.id, projectPath: added.path, ...task };
    expect(check.mock.calls).toEqual([
      [selection, 3000],
      [selection, 3000],
    ]);
    await button.click();
    await expect.element(result).toHaveTextContent("127.0.0.1:3000 was available when checked.");
    await button.click();
    await expect.poll(() => check.mock.calls.length).toBe(4);
    app.projects.publishTaskWorktrees(added, [{ ...task, identity: "replacement" }]);
    await expect.element(dialog).not.toBeInTheDocument();
    await row.click();
    resolveLate(true);
    await expect.poll(() => result.element().textContent).toBe("");
    await expect.element(field).toHaveValue("");
  });

  it("reads the selected task file and discards a delayed diff after the checkout is replaced", async () => {
    const taskStatus = vi
      .fn<ProjectsClient["taskStatus"]>()
      .mockImplementation(async (selection) => ({
        reviewId: "fixture",
        repoRoot: selection.path,
        branch: {
          name: selection.branch,
          oid: "a".repeat(40),
          detached: false,
          upstream: null,
          ahead: 0,
          behind: 0,
        },
        stale: false,
        truncated: false,
        entries: ["tracked.txt", "other.txt"].map((path) => ({
          path,
          origPath: null,
          state: "modified",
          staged: false,
          exactPath: true,
        })),
      }));
    let release!: (diff: Awaited<ReturnType<ProjectsClient["taskDiff"]>>) => void;
    const taskDiff = vi
      .fn<ProjectsClient["taskDiff"]>()
      .mockResolvedValueOnce({
        path: "tracked.txt",
        origPath: null,
        content: {
          kind: "patch",
          stats: { additions: 1, deletions: 1, binary: false },
          hunks: [
            {
              header: "@@ -1 +1 @@",
              oldStart: 1,
              oldCount: 1,
              newStart: 1,
              newCount: 1,
              lines: [
                {
                  kind: "deletion",
                  oldLine: 1,
                  newLine: null,
                  text: "before task edit",
                  noNewline: false,
                },
                {
                  kind: "addition",
                  oldLine: null,
                  newLine: 1,
                  text: "task checkout edit",
                  noNewline: false,
                },
              ],
            },
          ],
        },
      })
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            release = resolve;
          }),
      );
    let finishDraft!: (text: string) => void;
    const taskPullRequestText = vi
      .fn<ProjectsClient["taskPullRequestText"]>()
      .mockResolvedValueOnce("Committed changes on task/release-notes")
      .mockImplementationOnce(
        () =>
          new Promise((resolve) => {
            finishDraft = resolve;
          }),
      );
    const { app, projects } = await setup({ taskStatus, taskDiff, taskPullRequestText });
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    await show(app);
    await page.getByRole("button", { name: "More actions for Notes" }).click();
    await page.getByRole("menuitem", { name: "Task worktrees..." }).click();
    const dialog = page.getByRole("dialog", { name: "Task worktrees for Notes" });
    await dialog.getByRole("textbox", { name: "Task name" }).fill("release-notes");
    await dialog.getByRole("button", { name: "Create worktree" }).click();
    const row = page.getByRole("treeitem", { name: "task/release-notes", exact: true });
    await expect.element(row).toHaveAttribute("aria-level", "3");
    await row.click();
    const details = page.getByRole("dialog", { name: "task/release-notes" });
    await expect
      .element(details.getByText("/home/me/notes-task-release-notes", { exact: true }))
      .toBeVisible();
    await details.getByRole("button", { name: /tracked.txt/ }).click();
    await vi.waitFor(
      () =>
        expect(
          [...details.element().querySelectorAll(".cm-content .cm-line")].some(
            (line) => line.textContent === "task checkout edit",
          ),
        ).toBe(true),
      { timeout: 10000 },
    );
    const [task] = await projects.taskWorktrees(added.id);
    expect(task).toBeDefined();
    const selection = { projectId: added.id, projectPath: added.path, ...task! };
    await details.getByRole("button", { name: "Draft pull request" }).click();
    await details.getByRole("textbox", { name: "Base branch" }).fill("main");
    await details.getByRole("button", { name: "Generate from committed changes" }).click();
    const description = details.getByRole("textbox", { name: "Pull request description" });
    await expect.element(description).toHaveValue("Committed changes on task/release-notes");
    await description.fill("Reviewed changes on the selected task");
    expect(taskPullRequestText.mock.calls).toEqual([[selection, "main"]]);
    await details.getByRole("button", { name: "Discard draft and compare again" }).click();
    await details.getByRole("button", { name: "Generate from committed changes" }).click();
    expect(taskPullRequestText.mock.calls).toEqual([
      [selection, "main"],
      [selection, "main"],
    ]);
    expect(taskStatus).toHaveBeenCalledWith(selection);
    expect(taskDiff).toHaveBeenCalledWith(selection, "tracked.txt", "unstaged");
    await details.getByRole("button", { name: /other.txt/ }).click();
    await vi.waitFor(() =>
      expect(taskDiff).toHaveBeenCalledWith(selection, "other.txt", "unstaged"),
    );
    app.projects.publishTaskWorktrees(added, [{ ...task!, identity: "replacement" }]);
    await expect.element(details).not.toBeInTheDocument();
    release({
      path: "other.txt",
      origPath: null,
      metadata: ["late task result"],
      content: { kind: "empty" },
    });
    await row.click();
    await expect.element(details.getByRole("button", { name: /tracked.txt/ })).toBeVisible();
    await expect.element(page.getByText("late task result")).not.toBeInTheDocument();
    expect(taskStatus).toHaveBeenLastCalledWith({ ...selection, identity: "replacement" });
    await details.getByRole("button", { name: "Draft pull request" }).click();
    finishDraft("draft from previously selected checkout");
    await vi.waitFor(() => {
      expect(details.element().querySelector("textarea")).toBeNull();
      expect(details.element().textContent).not.toContain(
        "draft from previously selected checkout",
      );
    });
    await expect.element(details.getByRole("textbox", { name: "Base branch" })).toHaveValue("");
  });

  it("cancels worktree removal without changing the checkout list", async () => {
    const { app, projects } = await setup();
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    const task = await projects.createWorktree(added.id, added.path, "review");
    await show(app);
    await page.getByRole("button", { name: "More actions for Notes" }).click();
    await page.getByRole("menuitem", { name: "Task worktrees..." }).click();
    const list = page.getByRole("dialog", { name: "Task worktrees for Notes" });
    await list.getByRole("button", { name: "Remove task/review" }).click();
    const confirm = page.getByRole("dialog", { name: "Remove task worktree?" });
    await expect.element(confirm.getByText(task.path, { exact: true })).toBeVisible();
    await expect.element(confirm.getByText(task.branch, { exact: true })).toBeVisible();
    await expect.element(confirm.getByRole("button", { name: "Cancel" })).toHaveFocus();
    await confirm.getByRole("button", { name: "Cancel" }).click();
    await expect.element(list.getByText(task.branch)).toBeVisible();
    expect(await projects.taskWorktrees(added.id)).toEqual([task]);
  });

  it("refreshes the dialog and expanded project after confirmed removal from the palette", async () => {
    const { app, projects } = await setup();
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    await projects.createWorktree(added.id, added.path, "review");
    const remaining = await projects.createWorktree(added.id, added.path, "keep");
    await render(
      <>
        <HostsPanel shell={app} onConnect={() => {}} />
        <Palette shell={app} />
      </>,
    );
    await page.getByRole("button", { name: "Show tabs in Notes" }).click();
    await expect.element(item("task/review")).toBeVisible();
    await item("Notes").click();
    app.setPaletteOpen(true);
    await page.getByRole("combobox", { name: "Search commands" }).fill("create task worktree");
    await userEvent.keyboard("{Enter}");
    const list = page.getByRole("dialog", { name: "Task worktrees for Notes" });
    await list.getByRole("button", { name: "Remove task/review" }).click();
    const confirm = page.getByRole("dialog", { name: "Remove task worktree?" });
    await confirm.getByRole("button", { name: "Remove worktree", exact: true }).click();
    await expect.element(list.getByText("task/keep")).toBeVisible();
    await expect.element(list.getByText("task/review")).not.toBeInTheDocument();
    await expect
      .element(list.getByText("/home/me/notes-task-review-recovery", { exact: true }))
      .toBeVisible();
    await userEvent.keyboard("{Escape}");
    await expect.element(item("task/review")).not.toBeInTheDocument();
    await expect.element(item("task/keep")).toBeVisible();
    expect(await projects.taskWorktrees(added.id)).toEqual([remaining]);
  });

  it("shows an actionable refusal and preserves the worktree when removal fails", async () => {
    const refusal = "Move or commit the worktree changes before removing it.";
    const { app, projects } = await setup({
      removeWorktree: async () => {
        throw new Error(refusal);
      },
    });
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    const task = await projects.createWorktree(added.id, added.path, "review");
    await show(app);
    await page.getByRole("button", { name: "More actions for Notes" }).click();
    await page.getByRole("menuitem", { name: "Task worktrees..." }).click();
    const list = page.getByRole("dialog", { name: "Task worktrees for Notes" });
    await list.getByRole("button", { name: "Remove task/review" }).click();
    const confirm = page.getByRole("dialog", { name: "Remove task worktree?" });
    await confirm.getByRole("button", { name: "Remove worktree", exact: true }).click();
    await expect
      .element(confirm.getByRole("alert").getByText(refusal, { exact: true }))
      .toBeVisible();
    await confirm.getByRole("button", { name: "Cancel" }).click();
    await expect.element(list.getByText(task.branch)).toBeVisible();
    expect(await projects.taskWorktrees(added.id)).toEqual([task]);
  });

  it("refreshes both lists when Git reports a removal error after relocating the checkout", async () => {
    const refusal = "Git could not finish removing the worktree.";
    let relocate!: ProjectsClient["removeWorktree"];
    const { app, projects } = await setup({
      removeWorktree: async (...selection) => {
        await relocate(...selection);
        throw new Error(refusal);
      },
    });
    relocate = (...selection) => projects.removeWorktree(...selection);
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    const task = await projects.createWorktree(added.id, added.path, "review");
    await show(app);
    await page.getByRole("button", { name: "Show tabs in Notes" }).click();
    await expect.element(item(task.branch)).toBeVisible();
    await page.getByRole("button", { name: "More actions for Notes" }).click();
    await page.getByRole("menuitem", { name: "Task worktrees..." }).click();
    const list = page.getByRole("dialog", { name: "Task worktrees for Notes" });
    await list.getByRole("button", { name: "Remove task/review" }).click();
    const confirm = page.getByRole("dialog", { name: "Remove task worktree?" });
    await confirm.getByRole("button", { name: "Remove worktree", exact: true }).click();
    const error = list.getByRole("alert");
    await expect.element(error.getByText(refusal, { exact: true })).toBeVisible();
    await expect.element(error.getByText(task.path, { exact: true })).toBeVisible();
    await expect
      .element(list.getByRole("button", { name: "Remove task/review" }))
      .not.toBeInTheDocument();
    await userEvent.keyboard("{Escape}");
    await expect.element(item(task.branch)).not.toBeInTheDocument();
  });

  it("discovers existing worktrees when the project expands after reopening the panel", async () => {
    const { app, projects } = await setup();
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    await projects.createWorktree(added.id, added.path, "prior");
    await show(app);
    await page.getByRole("button", { name: "Show tabs in Notes" }).click();
    await expect.element(item("task/prior")).toHaveAttribute("aria-level", "3");
    await page.getByRole("button", { name: "Hide tabs in Notes" }).click();
    await projects.createWorktree(added.id, added.path, "later");
    await page.getByRole("button", { name: "Show tabs in Notes" }).click();
    await expect.element(item("task/later")).toHaveAttribute("aria-level", "3");
  });

  it("hides prior worktrees when refreshing an expanded project fails", async () => {
    let reads = 0;
    let rejectRefresh!: (error: Error) => void;
    const { app } = await setup({
      taskWorktrees: async () => {
        reads += 1;
        if (reads === 1) return [{ branch: "task/removed", path: "/home/me/notes-task-removed" }];
        return new Promise((_, reject) => {
          rejectRefresh = reject;
        });
      },
    });
    await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    await show(app);
    await page.getByRole("button", { name: "Show tabs in Notes" }).click();
    await expect.element(item("task/removed")).toBeVisible();
    await page.getByRole("button", { name: "Hide tabs in Notes" }).click();
    await page.getByRole("button", { name: "Show tabs in Notes" }).click();
    await expect.poll(() => reads).toBe(2);
    await expect.element(item("task/removed")).not.toBeInTheDocument();
    rejectRefresh(new Error("Repository unavailable"));
    await frames(2);
    await expect.element(item("task/removed")).not.toBeInTheDocument();
  });

  it("keeps the selected project dialog open until its create completes", async () => {
    let finish!: (entry: { branch: string; path: string }) => void;
    const { app } = await setup({
      createWorktree: () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    });
    await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    await show(app);
    await page.getByRole("button", { name: "More actions for Notes" }).click();
    await page.getByRole("menuitem", { name: "Task worktrees..." }).click();
    const dialog = page.getByRole("dialog", { name: "Task worktrees for Notes" });
    await dialog.getByRole("textbox", { name: "Task name" }).fill("pending");
    await dialog.getByRole("button", { name: "Create worktree" }).click();
    await userEvent.keyboard("{Escape}");
    await expect.element(dialog).toBeVisible();
    finish({ branch: "task/pending", path: "/home/me/notes-task-pending" });
    await expect.element(dialog).not.toBeInTheDocument();
  });

  it("requires reopening Task worktrees when the selected project folder changes", async () => {
    const { app } = await setup();
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    await show(app);
    const open = async () => {
      await page.getByRole("button", { name: `More actions for ${added.name}` }).click();
      await page.getByRole("menuitem", { name: "Task worktrees..." }).click();
    };
    await open();
    const dialog = page.getByRole("dialog", { name: "Task worktrees for Notes" });
    await dialog.getByRole("textbox", { name: "Task name" }).fill("review");
    await app.projects.setPath(added.id, "/home/me/archive");
    await dialog.getByRole("button", { name: "Create worktree" }).click();
    await expect
      .element(dialog.getByRole("alert"))
      .toHaveTextContent(
        "The project folder changed. Reopen Task worktrees to review the new location.",
      );
    expect(await app.projects.taskWorktrees(added.id)).toEqual([]);
    await userEvent.keyboard("{Escape}");
    await expect.element(dialog).not.toBeInTheDocument();
    await open();
    await dialog.getByRole("textbox", { name: "Task name" }).fill("review");
    await expect
      .element(dialog.getByText("/home/me/archive-task-review", { exact: true }))
      .toBeVisible();
    await dialog.getByRole("button", { name: "Create worktree" }).click();
    await expect.element(item("task/review")).toBeVisible();
    expect(await app.projects.taskWorktrees(added.id)).toEqual([
      expect.objectContaining({ branch: "task/review", path: "/home/me/archive-task-review" }),
    ]);
  });

  it("discards an old worktree list after the project is retargeted", async () => {
    const calls: ((rows: { branch: string; path: string }[]) => void)[] = [];
    const { app } = await setup({
      taskWorktrees: () => new Promise((resolve) => calls.push(resolve)),
    });
    const { added } = await app.projects.add({ path: "/home/me/notes", name: "Notes" });
    await show(app);
    await page.getByRole("button", { name: "Show tabs in Notes" }).click();
    await expect.poll(() => calls.length).toBe(1);
    await app.projects.setPath(added.id, "/home/me/archive");
    await expect.poll(() => calls.length).toBe(2);
    calls[1]!([{ branch: "task/current", path: "/home/me/archive-task-current" }]);
    await expect.element(item("task/current")).toBeVisible();
    calls[0]!([{ branch: "task/stale", path: "/home/me/notes-task-stale" }]);
    await frames(2);
    await expect.element(item("task/stale")).not.toBeInTheDocument();
    await expect.element(item("task/current")).toBeVisible();
  });

  it("removes a remote project without running commands on the host", async () => {
    const { app, projects, api } = await setup();
    const home = app.workspace.activeTab?.id;
    expect(app.tabs.newTerminalIn(api).ok).toBe(true);
    const remote = app.workspace.activeTab?.id;
    if (!remote) throw new Error("no remote tab");
    app.workspace.renameTab(remote, "build");
    await show(app);

    const before = projects.commandsRun();
    await page.getByRole("button", { name: "More actions for api" }).click();
    await page.getByRole("menuitem", { name: "Remove from workspace…" }).click();
    const dialog = page.getByRole("dialog", { name: "Remove api from the workspace?" });
    await expect.element(dialog).toHaveAccessibleDescription("/srv/api on web is not deleted.");
    await expect.element(dialog.getByRole("listitem")).toHaveTextContent("build");
    await dialog.getByRole("button", { name: "Remove project" }).click();
    await expect.element(item("api")).not.toBeInTheDocument();
    expect(app.workspace.getSnapshot().tabs.map((tab) => tab.id)).toEqual([home]);
    expect(projects.commandsRun()).toBe(before);
    const { added } = await projects.add({ host: api.host, path: api.path });
    expect(added.path).toBe(api.path);
  });

  it("shows a GitHub project's owner avatar and keeps the row's menu", async () => {
    const { app, projects } = await setup({
      repo: { forge: "github", owner: "octo" },
      avatars: { octo: PNG },
    });
    await show(app);
    const row = item("api");
    await expect.element(row).toBeVisible();
    await expect
      .poll(() => row.element().querySelector("[data-avatar]")?.getAttribute("data-avatar"))
      .toBe("loaded");
    expect(row.element().querySelector("img")?.getAttribute("src")).toBe(PNG);
    expect(projects.avatarRequests()).toEqual(["octo"]);
    await page.getByRole("button", { name: "More actions for api" }).click();
    await expect
      .element(page.getByRole("menuitem", { name: "Remove from workspace…" }))
      .toBeVisible();
  });

  it("drops a removed project's avatar from the store", async () => {
    const { app, api } = await setup({
      repo: { forge: "github", owner: "octo" },
      avatars: { octo: PNG },
    });
    await show(app);
    const row = item("api");
    await expect
      .poll(() => row.element().querySelector("[data-avatar]")?.getAttribute("data-avatar"))
      .toBe("loaded");
    const before = app.avatars.held();
    expect(before.images).toBe(1);
    await app.projects.remove(api.id);
    await expect.poll(() => app.avatars.held().images).toBe(0);
    expect(app.avatars.held().forges).toBe(before.forges - 1);
  });

  it("preserves project tabs when removal fails", async () => {
    const { app, api } = await setup({
      remove: () => Promise.reject(new Error("Workspace could not be saved")),
    });
    expect(app.tabs.newTerminalIn(api).ok).toBe(true);
    const before = app.workspace.getSnapshot().tabs;
    await show(app);

    await page.getByRole("button", { name: "More actions for api" }).click();
    await page.getByRole("menuitem", { name: "Remove from workspace…" }).click();
    const dialog = page.getByRole("dialog", { name: "Remove api from the workspace?" });
    await dialog.getByRole("button", { name: "Remove project" }).click();
    await expect
      .element(dialog.getByRole("alert"))
      .toHaveTextContent("Workspace could not be saved");
    expect(app.workspace.getSnapshot().tabs).toBe(before);
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect.poll(() => document.activeElement).toBe(item("api").element());
  });

  it("keeps long load errors, Retry and notice dismissal independent at minimum width", async () => {
    let failing = false;
    const detail = "unreadable-".repeat(40);
    const projects = fakeProjects({ home: "/home/me" });
    const { app } = await setup({
      hostsClient: (client) => ({
        ...client,
        list: () => (failing ? Promise.reject(new Error(detail)) : client.list()),
      }),
      list: () => (failing ? Promise.reject(new Error("state.db is locked")) : projects.list()),
    });
    failing = true;
    await Promise.all([app.hosts.load(), app.projects.load()]);
    app.hosts.notify("Imported 1 saved workspace: Development");
    await render(
      <div style={{ width: 184, height: 480, display: "flex", flexDirection: "column" }}>
        <HostsPanel shell={app} onConnect={() => {}} />
      </div>,
    );
    const hostError = page.getByRole("alert").filter({ hasText: "Saved hosts are unavailable" });
    const projectError = page.getByRole("alert").filter({ hasText: "Projects are unavailable" });
    expect(hostError.element().textContent).toContain(detail);
    await expect
      .element(projectError)
      .toHaveTextContent("Projects are unavailable: state.db is locked");
    const stack = document.querySelector(".tm-notice-stack");
    if (!stack) throw new Error("Missing notice stack");
    expect(stack.scrollWidth).toBe(stack.clientWidth);
    expect(stack.scrollHeight).toBeGreaterThan(stack.clientHeight);
    const more = page.getByRole("button", { name: "More host actions" }).element();
    if (!(more instanceof HTMLButtonElement)) throw new Error("Expected host actions");
    more.focus();
    await userEvent.keyboard("{Tab}");
    await expect.element(page.getByRole("button", { name: "Dismiss", exact: true })).toHaveFocus();
    await userEvent.keyboard("{PageDown}");
    await expect.poll(() => stack.scrollTop).toBeGreaterThan(0);
    await userEvent.keyboard("{Home}");
    await userEvent.keyboard("{Enter}");
    expect(app.hosts.getSnapshot().notice).toBeUndefined();
    await expect.element(hostError).toBeInTheDocument();
    await expect.element(projectError).toBeInTheDocument();
    failing = false;
    more.focus();
    await userEvent.keyboard("{Tab}");
    await expect.element(page.getByRole("button", { name: "Retry" })).toHaveFocus();
    await userEvent.keyboard("{Enter}");
    await expect.element(projectError).not.toBeInTheDocument();
    await expect.element(hostError).toBeInTheDocument();
    more.focus();
    await userEvent.keyboard("{Tab}");
    await expect.element(page.getByRole("region", { name: "Host notices" })).toHaveFocus();
    await userEvent.keyboard("{Home}");
    await expect.poll(() => stack.scrollTop).toBe(0);
    await userEvent.keyboard("{PageDown}");
    await expect.poll(() => stack.scrollTop).toBeGreaterThan(0);
    await app.hosts.load();
    await expect.element(hostError).not.toBeInTheDocument();
    expect(document.querySelector(".tm-notice-stack")).toBeNull();
  });

  it("says when the projects cannot be read, offers Retry and hides Add project", async () => {
    let fail = true;
    const projects = fakeProjects({ home: "/home/me" });
    const { app, api } = await setup({
      list: () => (fail ? Promise.reject(new Error("state.db is locked")) : projects.list()),
    });
    // A tab in web's project api, which the failed list does not hold.
    expect(app.tabs.newTerminalIn(api).ok).toBe(true);
    await show(app);
    await expect
      .element(page.getByRole("alert"))
      .toHaveTextContent("Projects are unavailable: state.db is locked");
    expect(names()).not.toContain("Add project");
    // No host row offers it either, also with its buttons shown.
    await item("web").first().hover();
    await expect
      .element(page.getByRole("button", { name: "Add project on web" }))
      .not.toBeInTheDocument();
    // The tab stays in reach under its host, with why.
    const missing = item(PLACE_LABEL.missing);
    await expect.element(missing).toHaveAccessibleDescription(/state\.db is locked/u);
    expect(names().slice(names().indexOf("web"))).toEqual([
      "web",
      PLACE_LABEL.missing,
      expect.any(String),
    ]);
    fail = false;
    await page.getByRole("button", { name: "Retry" }).click();
    await expect.element(page.getByRole("alert")).not.toBeInTheDocument();
    expect(app.projects.getSnapshot().status).toBe("ready");
    await expect
      .element(page.getByRole("button", { name: "Add project on web" }))
      .toBeInTheDocument();
  });

  it("shows a connection to a saved host under that host, with its prod tag", async () => {
    const { app, web } = await setup({ prod: true });
    app.tabs.connectHost(web);
    const tab = app.workspace.activeTab;
    // The tab model needs a project; Home keeps it until web has projects.
    expect(tab).toMatchObject({ host: null, project: "home" });
    await show(app);
    await page.getByRole("button", { name: "Show tabs in Home" }).click();
    expect(names()).toEqual([
      "This computer",
      "Home",
      "Terminal",
      "web",
      "api",
      PLACE_LABEL.none,
      expect.any(String),
    ]);
    const row = page.getByRole("treeitem").last();
    await expect.element(row).toHaveAttribute("aria-current", "page");
    await expect.element(item("web").getByText("prod", { exact: true })).toBeVisible();
    // Home is not the selected project: the active tab is not in it.
    await expect.element(item("Home")).toHaveAttribute("aria-selected", "false");

    await page.getByRole("button", { name: "Collapse all hosts and projects" }).click();
    await page.getByRole("button", { name: "More host actions" }).click();
    await page.getByRole("menuitem", { name: "Reveal active tab" }).click();
    expect(names()).toEqual(["This computer", "web", "api", PLACE_LABEL.none, expect.any(String)]);
    await expect.element(item("This computer")).toHaveAttribute("aria-expanded", "false");
  });

  it("clears the search to reveal a tab on a host it hides", async () => {
    const { app } = await setup();
    await show(app);
    await page.getByRole("button", { name: "More host actions" }).click();
    await page.getByRole("menuitem", { name: "Search hosts" }).click();
    const search = page.getByRole("searchbox", { name: "Search hosts" });
    await userEvent.type(search, "web");
    await expect.poll(names).toEqual(["web", "api"]);
    await page.getByRole("button", { name: "More host actions" }).click();
    await page.getByRole("menuitem", { name: "Reveal active tab" }).click();
    await expect.element(search).toHaveValue("");
    expect(names()).toEqual(["This computer", "Home", "Terminal", "web", "api"]);
    await expect.element(item("Terminal")).toBeInViewport();
  });

  it("closes no session when a host, a project or everything collapses", async () => {
    let closes = 0;
    const { app } = await setup({
      sessions: (client) => ({
        async open(spec, size, events) {
          const session = await client.open(spec, size, events);
          const close = session.close.bind(session);
          session.close = async () => {
            closes += 1;
            await close();
          };
          return session;
        },
      }),
    });
    const tab = app.workspace.activeTab;
    if (!tab) throw new Error("no tab");
    const terminal = app.workspace.terminal(paneIds(tab.root)[0] ?? "");
    if (!terminal) throw new Error("no terminal");
    const host = document.createElement("div");
    document.body.append(host);
    terminal.attach(host);
    await expect.poll(() => terminal.getStatus().kind).toBe("running");
    await show(app);
    await page.getByRole("button", { name: "Show tabs in Home" }).click();
    await page.getByRole("button", { name: "Hide tabs in Home" }).click();
    await item("This computer").click();
    await page.getByRole("button", { name: "Collapse all hosts and projects" }).click();
    expect(closes).toBe(0);
    expect(terminal.getStatus().kind).toBe("running");
    expect(app.workspace.getSnapshot().tabs.map((t) => t.id)).toEqual([tab.id]);
    host.remove();
  });

  it("reorders hosts and projects, keeps new hosts after This computer, and disables reorder while searching", async () => {
    const { app } = await setup({ alpha: true });
    await show(app);
    // alpha was added after web, so it sits right after This computer.
    expect(names()).toEqual(["This computer", "Home", "alpha", "Add project", "web", "api"]);

    // Alt+Down moves alpha below web, keeps focus on alpha, and announces the new position.
    item("alpha").element().focus();
    await userEvent.keyboard("{Alt>}{ArrowDown}{/Alt}");
    await expect
      .poll(names)
      .toEqual(["This computer", "Home", "web", "api", "alpha", "Add project"]);
    await expect.element(item("alpha")).toHaveFocus();
    await expect
      .element(
        page
          .getByRole("tree")
          .element()
          .parentElement?.querySelector<HTMLElement>('[aria-live="polite"]') ?? null,
      )
      .toHaveTextContent("Moved alpha to position 3 of 3");

    // Typing in search disables keyboard reorder.
    await page.getByRole("button", { name: "More host actions" }).click();
    await page.getByRole("menuitem", { name: "Search hosts" }).click();
    const search = page.getByRole("searchbox", { name: "Search hosts" });
    await userEvent.type(search, "a");
    await expect.poll(names).toEqual(["alpha", "Add project"]);
    item("alpha").element().focus();
    await userEvent.keyboard("{Alt>}{ArrowUp}{/Alt}");
    await userEvent.clear(search);
    await expect
      .poll(names)
      .toEqual(["This computer", "Home", "web", "api", "alpha", "Add project"]);

    // Saving a new host places it right after This computer.
    await app.hosts.saveHost({ label: "zebra", address: "zebra.test" });
    await expect
      .poll(names)
      .toEqual([
        "This computer",
        "Home",
        "zebra",
        "Add project",
        "web",
        "api",
        "alpha",
        "Add project",
      ]);
  });

  it("removes a waiting synced project only after confirmation", async () => {
    let known = ["peer"];
    const projects = fakeProjects({
      hosts: () => known,
      folders: [{ host: "peer", path: "/srv/notes" }],
    });
    await projects.add({ host: "peer", path: "/srv/notes", name: "notes" });
    known = [];
    const { app } = await setup({
      list: () => projects.list(),
      remove: (id) => projects.remove(id),
    });
    const base = fakeSync();
    const status = await base.status();
    const store = new SyncStore({
      ...base,
      status: async () => ({ ...status, setup: { kind: "on", through: "folder", shown: "/sync" } }),
    });
    await render(<SyncSettings store={store} shell={app} onOpenVault={() => {}} />);
    const remove = page.getByRole("button", { name: "Remove notes" });
    await remove.click();
    const dialog = page.getByRole("dialog", { name: "Remove notes from the workspace?" });
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect.element(remove).toBeVisible();
    await remove.click();
    await dialog.getByRole("button", { name: "Remove project" }).click();
    await expect.element(remove).not.toBeInTheDocument();
    expect((await projects.list()).some((p) => p.name === "notes")).toBe(false);
  });

  it("refreshes the sidebar project order without a restart when sync brings changes", async () => {
    let pushStatus: ((status: SyncStatusView) => void) | undefined;
    const base = fakeSync();
    const initial: SyncStatusView = {
      ...(await base.status()),
      setup: { kind: "on", through: "folder", shown: "/sync" },
    };
    const sync: SyncClient = {
      ...base,
      status: async () => initial,
      listen: async (handler) => {
        pushStatus = handler;
      },
    };

    const { app, projects, web } = await setup({ sync });
    projects.setFolder({ host: web.id, path: "/srv/ui" });
    const { added: ui } = await projects.add({ host: web.id, path: "/srv/ui", name: "ui" });
    await app.projects.load();
    await app.sync?.listen();
    await show(app);
    expect(names()).toEqual(["This computer", "Home", "web", "api", "ui"]);

    // Simulate a peer's project reorder landing in projects.json and sync reporting changed: true.
    await projects.move(ui.id, 0);
    pushStatus?.({
      ...initial,
      last: {
        at: 1000,
        changed: true,
        error: null,
        clashes: [],
        repairs: [],
        notices: [],
      },
    });
    await expect.poll(names).toEqual(["This computer", "Home", "web", "ui", "api"]);
  });

  it("shows a host's connection details from its menu, and follows them while open", async () => {
    const links = new DrivenLinks();
    const { app } = await setup({ links });
    await show(app);
    await page.getByRole("button", { name: "More actions for web" }).click();
    await expect
      .element(page.getByRole("menuitem", { name: "Connection details…" }))
      .toHaveAttribute("aria-disabled", "true");
    await userEvent.keyboard("{Escape}");
    links.emit(
      linkStatus({
        kind: "reconnecting",
        attempt: 3,
        retryAtMs: Date.now() + 60_000,
        reason: "The SSH link stopped answering",
        class: "timeout",
      }),
    );
    await page.getByRole("button", { name: "More actions for web" }).click();
    await page.getByRole("menuitem", { name: "Connection details…" }).click();
    const dialog = page.getByRole("dialog", { name: "Reconnect: web" });
    await expect.element(dialog.getByText(/^Reconnecting, attempt 3, next try /)).toBeVisible();
    await expect.element(dialog.getByText("Runtime not checked yet")).toBeVisible();
    links.emit(linkStatus({ kind: "connected" }, { kind: "running", version: null }));
    const live = page.getByRole("dialog", { name: "Connection: web" });
    await expect.element(live).toBeVisible();
    await expect.element(live.getByText("Live")).toBeVisible();
  });

  it.each(["Connection details…", "Review and connect"])(
    "verifies a changed key from %s, then reconnects the reviewed host",
    async (entry) => {
      const links = new DrivenLinks();
      const { app, web } = await setup({ links, address: "changed.test" });
      await show(app);
      links.emit(
        linkStatus({
          kind: "needsAttention",
          reason: "the host key for changed.test:22 has changed",
          retryAtMs: null,
          class: "hostKey",
        }),
      );
      await page.getByRole("button", { name: "More actions for web" }).click();
      await page.getByRole("menuitem", { name: entry, exact: true }).click();
      if (entry === "Connection details…") {
        const review = page.getByRole("dialog", { name: "Review host key: web" });
        await review.getByRole("button", { name: "Verify identity" }).click();
      }
      await expect
        .element(page.getByTestId("saved-host-key"))
        .toHaveTextContent(`ssh-ed25519 ${FAKE_FINGERPRINT}`);
      await expect
        .element(page.getByTestId("presented-host-key"))
        .toHaveTextContent(`ssh-ed25519 ${FAKE_NEW_FINGERPRINT}`);
      await expect.element(page.getByRole("button", { name: "Cancel" })).toHaveFocus();
      expect(links.reconnected).toEqual([]);
      const replace = page.getByRole("button", { name: "Replace saved key and continue" });
      await expect.element(replace).toHaveClass(/tm-btn-danger/u);
      await replace.click();
      await expect.poll(() => links.reconnected).toEqual([web.id]);
      // The supervised link comes back, and the row says so.
      links.emit(linkStatus({ kind: "connected" }));
      await expect.element(page.getByText("Connected", { exact: true })).toBeInTheDocument();
    },
  );

  it("opens Updates and dependencies for the host from a runtime that needs an update", async () => {
    const links = new DrivenLinks();
    const { app } = await setup({ links, settings: true });
    await show(app);
    // The shape the native link gives a Herdr core outside the supported
    // range: Connected, the issue on the runtime axis only.
    links.emit(
      linkStatus(
        { kind: "connected" },
        {
          kind: "needsUpdate",
          name: "herdr",
          version: "0.1.20",
          reason:
            "Herdr 0.1.20 needs an update. Tauminus supports Herdr core protocol generation 1, version 0.1.22 or later",
        },
      ),
    );
    await page.getByRole("button", { name: "More actions for web" }).click();
    await page.getByRole("menuitem", { name: "Connection details…" }).click();
    const dialog = page.getByRole("dialog", { name: "Update the runtime: web" });
    await dialog.getByRole("button", { name: "Open updates" }).click();
    const web = app.hosts.getSnapshot().view.hosts.find((host) => host.label === "web");
    expect(app.settings.controller.request).toEqual({ group: "updates", host: web?.id });
    await expect.element(dialog).not.toBeInTheDocument();
    expect(links.reconnected).toEqual([]);
  });

  it("edits the host from the platform requirements of an unsupported platform", async () => {
    const links = new DrivenLinks();
    const { app } = await setup({ links });
    await show(app);
    links.emit(
      linkStatus({
        kind: "needsAttention",
        reason: "This host uses a different connection protocol",
        retryAtMs: null,
        class: "unsupportedPlatform",
      }),
    );
    await page.getByRole("button", { name: "More actions for web" }).click();
    await page.getByRole("menuitem", { name: "Connection details…" }).click();
    const dialog = page.getByRole("dialog", { name: "Unsupported platform: web" });
    await dialog.getByRole("button", { name: "Show requirements" }).click();
    const requirements = dialog.getByRole("region", { name: "Platform requirements" });
    await requirements.getByRole("button", { name: "Edit host" }).click();
    // Host tools holds the host form.
    const web = app.hosts.getSnapshot().view.hosts.find((host) => host.label === "web");
    expect(app.getState().hostTools).toEqual({ host: web?.id, edit: true });
    await expect.element(dialog).not.toBeInTheDocument();
    expect(links.reconnected).toEqual([]);
  });

  describe("deleting a host from its menu", () => {
    it("asks what is open on the host and deletes nothing yet", async () => {
      const { app, web } = await setup();
      await show(app);
      expect(app.getState().deletingHost).toBeUndefined();
      await page.getByRole("button", { name: "More actions for web" }).click();
      await deleteItem().click();
      expect(app.getState().deletingHost).toBe(web.id);
      expect(app.hosts.getSnapshot().view.hosts.map((host) => host.label)).toEqual(["web"]);
    });

    it("says why it cannot ask while that host's delete is under way", async () => {
      let release!: () => void;
      const held = new Promise<void>((resolve) => {
        release = resolve;
      });
      const { app, web } = await setup({
        hostsClient: (client) => ({
          ...client,
          deleteHost: async (id) => {
            await held;
            return client.deleteHost(id);
          },
        }),
      });
      await show(app);
      const deleting = app.hosts.deleteHost(web.id);
      await page.getByRole("button", { name: "More actions for web" }).click();
      await expect.element(deleteItem()).toHaveAttribute("aria-disabled", "true");
      await expect.element(deleteItem()).toHaveAccessibleDescription("Deletion in progress");
      release();
      await deleting;
    });
  });

  describe("session scans", () => {
    it("shows Scanning sessions while a scan runs and disables Rescan with its reason", async () => {
      const links = new DrivenLinks();
      const held = new HeldInventory();
      const { app } = await setup({ inventory: held, links });
      await show(app);
      // Not connected: nothing runs and Rescan says why.
      await page.getByRole("button", { name: "More actions for web" }).click();
      await expect.element(rescan()).toHaveAttribute("aria-disabled", "true");
      await expect.element(rescan()).toHaveAccessibleDescription("Connect to this host first");
      await userEvent.keyboard("{Escape}");
      expect(held.calls).toEqual([]);

      // Connecting starts one scan, and the tree says so under the host.
      links.emit(linkStatus({ kind: "connected" }));
      await expect.element(scanning()).toBeVisible();
      expect(held.calls).toHaveLength(1);
      await page.getByRole("button", { name: "More actions for web" }).click();
      await expect.element(rescan()).toHaveAttribute("aria-disabled", "true");
      await expect
        .element(rescan())
        .toHaveAccessibleDescription("A scan of this host is already running");
      await userEvent.keyboard("{Escape}");

      held.end(inventoryAnswer(["build", "logs"]));
      await expect.element(scanning()).not.toBeInTheDocument();
      await page.getByRole("button", { name: "More actions for web" }).click();
      await expect.element(rescan()).not.toHaveAttribute("aria-disabled");
    });

    it("tells a connected host whose Herdr core needs an update from a plain connected one", async () => {
      const links = new DrivenLinks();
      const held = new HeldInventory();
      const { app } = await setup({ inventory: held, links });
      await show(app);
      links.emit(linkStatus({ kind: "connected" }, { kind: "running", version: "0.1.22" }));
      await expect.poll(() => webStatus()?.textContent).toBe("Connected");
      const reason = "Herdr 0.1.20 needs an update. Tauminus supports version 0.1.22 or later";
      links.emit(
        linkStatus(
          { kind: "connected" },
          { kind: "needsUpdate", name: "herdr", version: "0.1.20", reason },
        ),
      );
      // The connection stays Connected; the runtime axis says what to update.
      await expect.poll(() => webStatus()?.textContent).toBe(`${reason}Connected`);
      expect(webStatus()?.querySelector(".bg-warn")).not.toBeNull();
      held.end(inventoryAnswer([]));
    });

    it("explains on a connected host's row that its tmux is too old to create a session", async () => {
      const links = new DrivenLinks();
      const held = new HeldInventory();
      const { app } = await setup({ inventory: held, links });
      await show(app);
      const reason =
        "tmux 3.1c needs an update: new tmux sessions need tmux 3.2 or later. Its running sessions still open.";
      links.emit(
        linkStatus(
          { kind: "connected" },
          { kind: "needsUpdate", name: "tmux", version: "3.1c", reason },
        ),
      );
      // The connection stays Connected beside the runtime issue.
      await expect.poll(() => webStatus()?.textContent).toBe(`${reason}Connected`);
      const dot = webStatus()?.querySelector(".bg-warn");
      expect(dot).not.toBeNull();
      expect(dot?.getBoundingClientRect()).toMatchObject({ width: 6, height: 6 });
      held.end(inventoryAnswer([]));
    });

    it("shows the cause of a failed scan with Retry and keeps the sessions it had", async () => {
      const links = new DrivenLinks();
      const held = new HeldInventory();
      const { app, web } = await setup({ inventory: held, links });
      await show(app);
      links.emit(linkStatus({ kind: "connected" }));
      held.end(inventoryAnswer(["build"]));
      await expect.poll(() => app.inventory?.state(web.id).view?.sessions.length).toBe(1);

      await page.getByRole("button", { name: "More actions for web" }).click();
      await rescan().click();
      held.end(inventoryAnswer(["build"], "The host did not answer within 15 s"));
      const failed = page.getByRole("treeitem", {
        name: "Session scan failed: The host did not answer within 15 s",
      });
      await expect.element(failed).toBeVisible();
      // The sessions of the scan before are still held.
      expect(app.inventory?.state(web.id).view?.sessions.map((s) => s.name)).toEqual(["build"]);

      await failed.getByRole("button", { name: "Retry" }).click();
      await expect.element(scanning()).toBeVisible();
      held.end(inventoryAnswer(["build", "logs"]));
      await expect.element(failed).not.toBeInTheDocument();
      expect(app.inventory?.state(web.id).view?.sessions).toHaveLength(2);
    });

    it("finding sessions adds no project to the tree", async () => {
      const links = new DrivenLinks();
      const held = new HeldInventory();
      const { app } = await setup({ inventory: held, links });
      await show(app);
      const before = names();
      const projectsBefore = app.projects.getSnapshot().projects;
      links.emit(linkStatus({ kind: "connected" }, { kind: "checkFailed", reason: "x" }));
      held.end(inventoryAnswer(["build", "logs", "notes"]));
      await expect.element(scanning()).not.toBeInTheDocument();
      // The sessions wait in the host's Unassigned list, which is no project:
      // apart from it and its rows the tree is as it was.
      await expect.element(item("Unassigned, 3 sessions")).toBeInTheDocument();
      expect(names().filter((name) => !isWaiting(name))).toEqual(before);
      expect(app.projects.getSnapshot().projects).toEqual(projectsBefore);
    });
  });
});

it("renders the verified historical managed lease alongside the retry notice on startup", async () => {
  const { app } = await setup();
  await render(<Root shell={app} />);
  const notice = startupNotices(
    () => app.hosts.getSnapshot().notice,
    (text) => app.hosts.notify(text),
  );
  await scanManagedMachines(notice("managed"), async () => ({
    count: 1,
    incomplete: true,
    selectedCount: 0,
    selectedIncomplete: false,
  }));
  await expect
    .element(
      page.getByText(
        /1 outstanding managed VM lease at a previously selected operator.*Could not verify a previous managed VM operator/,
      ),
    )
    .toBeVisible();
});

it("shows the recorded Droplet on startup and leaves cleanup to the approved team", async () => {
  const scope = { team: "a".repeat(40), region: "nyc3", context: "review" };
  const client = {
    providers: vi.fn<CloudMachinesClient["providers"]>(async () => ["digitalocean"]),
    scopes: vi.fn<CloudMachinesClient["scopes"]>(async () => [scope]),
    list: vi.fn<CloudMachinesClient["list"]>(async () => ({
      incomplete: true,
      machines: [
        {
          scope,
          instanceId: "8001",
          worktree: "docs",
          clientToken: "a".repeat(32),
          expiresAt: 1_800_000_000,
          address: null,
          originalInstanceId: "8001",
          localReceiptOnly: true,
          cleanupReason: "Ownership tags could not be verified.",
        },
      ],
    })),
    forget: vi.fn<CloudMachinesClient["forget"]>(),
    create: vi.fn<CloudMachinesClient["create"]>(),
    terminate: vi.fn<CloudMachinesClient["terminate"]>(),
    ssh: vi.fn<CloudMachinesClient["ssh"]>(),
  } satisfies CloudMachinesClient;
  const { app } = await setup({ cloudMachines: client });
  await render(<Root shell={app} />);
  const notice = startupNotices(
    () => app.hosts.getSnapshot().notice,
    (text) => app.hosts.notify(text),
  );
  await app.cloudMachines!.startup(notice("ec2"));
  await expect.element(page.getByText(/1 recorded Droplet requires manual review/)).toBeVisible();
  await page.getByRole("button", { name: "More host actions" }).click();
  await page.getByRole("menuitem", { name: "Worktree machines" }).click();
  const row = page
    .getByRole("listitem")
    .filter({ hasText: "Ownership tags could not be verified." });
  await expect.element(row.getByText(scope.team, { exact: true })).toBeVisible();
  await expect.element(row.getByText("8001", { exact: true }).first()).toBeVisible();
  expect(row.getByRole("button").query()).toBeNull();
  expect(row.getByRole("textbox").query()).toBeNull();
  expect(client.terminate).not.toHaveBeenCalled();
  expect(client.ssh).not.toHaveBeenCalled();
});

it.each([false, true])(
  "renders one verified alias lease when the selected inventory succeeds or fails (%s)",
  async (failed) => {
    const { app } = await setup();
    await render(<Root shell={app} />);
    const notice = startupNotices(
      () => app.hosts.getSnapshot().notice,
      (text) => app.hosts.notify(text),
    );
    await scanManagedMachines(notice("managed"), async () => ({
      selectedCount: failed ? 0 : 1,
      count: failed ? 1 : 0,
      selectedIncomplete: failed,
      incomplete: false,
    }));
    const message = failed
      ? "1 outstanding managed VM lease at a previously selected operator. Select the owning endpoint in Settings to review or terminate a lease. Could not check managed VM leases. Open Worktree machines in the Hosts menu to retry."
      : "1 outstanding managed VM lease. Open Worktree machines in the Hosts menu to review.";
    await expect.element(page.getByText(message, { exact: true })).toBeVisible();
  },
);
