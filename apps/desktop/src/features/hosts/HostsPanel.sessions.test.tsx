// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The discovered sessions in the host tree (spec 6.3, 6.4, issue #141): a
// session a project takes is a proposed row under it, the others wait in the
// host's Unassigned list with their reason, and Attach opens either by the
// session's verified key. The shell, the tree, the runtime tabs and the
// inventory store are the real ones; the host, its sessions and the scans are
// fakes.

import "@/app/styles.css";

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";

import { Root } from "@/app/Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import type { WorkbenchOptions } from "@/app/window-state.ts";
import { MAX_ROUTE_SHOWN, MAX_SHOWN } from "@/features/terminal/visible-text.ts";
import { HOME_TERMINAL } from "@/features/workspace/workspace.ts";
import { fakeSessions } from "@/ipc/fake.ts";
import { FakeAgents } from "@/ipc/fake-agents.ts";
import { fakeFiles } from "@/ipc/fake-files.ts";
import { FakeSessionMappings } from "@/ipc/fake-inventory.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeRuntimeClient, fakeRuntimeControls } from "@/ipc/fake-runtime.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import type {
  HostView,
  SessionInventoryClient,
  SessionInventoryView,
  SessionKeyView,
} from "@/ipc/index.ts";

type Listed = SessionInventoryView["sessions"][number];

const OUTSIDE = "Window 0 is outside every project";
const SPAN = "Windows span 2 projects";

/** A host whose scans answer what the test last set; every scan is counted. */
class ScriptedInventory implements SessionInventoryClient {
  readonly mappings = new FakeSessionMappings();
  async setMapping(host: string, key: SessionKeyView, project: string | null): Promise<void> {
    this.mappings.set(host, key, project);
  }
  scans = 0;
  sessions: Listed[] = [];
  spaces: SessionInventoryView["spaces"] = [];
  failure: string | null = null;
  #view(): SessionInventoryView {
    return {
      scanning: false,
      scannedMs: 1,
      runtimes: [{ kind: "tmux", state: "running", version: "3.4", reason: null }],
      sessions: this.sessions,
      skipped: 0,
      unassigned: null,
      new: 0,
      spaces: this.spaces,
      failure: this.failure === null ? null : { message: this.failure, atMs: 2 },
    };
  }
  get(host: string): Promise<SessionInventoryView> {
    return Promise.resolve(this.mappings.place(host, this.#view()));
  }
  scan(host: string): Promise<SessionInventoryView> {
    this.scans += 1;
    return this.get(host);
  }
}

const shells: Workbench[] = [];
beforeEach(() => fakeRuntimeControls.reset());
afterEach(async () => {
  // An attach the fake host is still answering would log into the next test:
  // let every one finish before the shell goes.
  await new Promise((resolve) => setTimeout(resolve, 60));
  for (const made of shells.splice(0)) made.dispose();
});

/** The fake host's own session, as the inventory lists it for `placement`. */
function listed(hostId: string, id: string, placement: Listed["placement"]): Listed {
  const found = fakeRuntimeControls.sessions(hostId).find((s) => s.id === id);
  if (!found) throw new Error(`no session ${id}`);
  return {
    runtime: "tmux",
    instance: fakeRuntimeControls.instance(hostId),
    id,
    witness: found.witness,
    name: found.name,
    attached: 0,
    space: null,
    metadataUnavailable: false,
    windows: found.windows.map((w) => ({
      index: w.index,
      id: w.index,
      name: w.name,
      panes: w.panes,
      startDir: null,
      currentDir: null,
    })),
    paneDirectories: [],
    placement,
  };
}

/** Host dev with the project ops; the fake host holds sessions build, logs and ops. */
async function setup(clients: Partial<Pick<WorkbenchOptions, "agentSessions" | "files">> = {}) {
  const hosts = fakeHosts();
  await hosts.saveHost({ label: "dev", address: "dev.test", tags: [] });
  const [dev] = await hosts.list().then((list) => list.hosts);
  if (!dev) throw new Error("no host");
  const projects = fakeProjects({
    home: "/home/me",
    folders: [
      { host: null, path: "/home/me" },
      { host: dev.id, path: "/srv/ops" },
      { host: dev.id, path: "/srv/ops " },
      { host: dev.id, path: "/srv/work" },
      { host: "foreign", path: "/srv/ops" },
      { host: dev.id, path: "/srv/train" },
    ],
    hosts: () => [dev.id, "foreign"],
  });
  const { added: ops } = await projects.add({ host: dev.id, path: "/srv/ops", name: "ops" });
  await projects.add({ host: "foreign", path: "/srv/ops", name: "Foreign project" });
  const inventory = new ScriptedInventory();
  const app = new Workbench({
    sessions: fakeSessions,
    ...clients,
    runtime: fakeRuntimeClient,
    projects,
    hosts,
    vault: fakeVault(),
    inventory,
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  shells.push(app);
  await app.hosts.load();
  await app.savedWorkspaces.restoreWorkspace(fakeWorkspace());
  await Promise.all([app.projects.load(), app.tree.load()]);
  const host = app.hosts.getSnapshot().view.hosts.find((h) => h.id === dev.id);
  if (!host) throw new Error("host not listed");
  inventory.sessions = [
    listed(dev.id, "$2", { kind: "project", projectId: ops.id, confirmed: false }),
    listed(dev.id, "$1", { kind: "unassigned", reason: OUTSIDE }),
    listed(dev.id, "$0", { kind: "unassigned", reason: SPAN }),
  ];
  return { app, inventory, host, ops };
}

async function show(app: Workbench, host: HostView) {
  const screen = await render(
    <div style={{ width: 1200, height: 700 }}>
      <Root shell={app} />
    </div>,
  );
  await app.inventory?.scan(host.id);
  return screen;
}

const reasons = () =>
  page
    .getByTestId("session-reason")
    .elements()
    .map((el) => el.textContent);

/** Gives a row the keyboard focus, as a Tab into the tree would. */
function focus(row: { element(): Element }): void {
  const el = row.element();
  if (el instanceof HTMLElement) el.focus();
}
/** Sessions the host does not have, listed with `placement`, for what a page holds. */
function fillers(
  hostId: string,
  count: number,
  placement: Listed["placement"],
  from = 0,
): Listed[] {
  const base = listed(hostId, "$2", placement);
  return Array.from({ length: count }, (_, i) => ({
    ...base,
    id: `$f${from + i}`,
    name: `filler ${from + i}`,
  }));
}
const rowNames = (prefix: string) =>
  page
    .getByRole("treeitem")
    .elements()
    .map((el) => el.getAttribute("aria-label") ?? "")
    .filter((label) => label.startsWith(prefix));
const proposedRows = () => rowNames("tmux session").filter((l) => l.includes(", proposed for"));
const waitingRows = () => rowNames("tmux session").filter((l) => l.includes(", waiting: "));
const entry = (name: string) => page.getByRole("menuitem", { name });
const item = (name: string | RegExp) => page.getByRole("treeitem", { name });
const sessionRows = (session: string) =>
  page.getByRole("treeitem", { name: `${session},`, exact: false });

async function clickAttach(session: string, row = sessionRows(session)) {
  await row.hover();
  await row.getByRole("button", { name: `Attach ${session}`, exact: true }).click();
}

const receivedWrites = () => window.tauminusSentToHost ?? [];
const tabs = (app: Workbench) => app.workspace.getSnapshot().tabs;
const herdrCommands = () => fakeRuntimeControls.commands().filter((c) => c.startsWith("herdr"));
const labels = () =>
  page
    .getByRole("treeitem")
    .elements()
    .map((el) => el.getAttribute("aria-label"));

it("displays host text with control and direction marks without writing to the terminal", async () => {
  const agents = new FakeAgents();
  const files = fakeFiles();
  const { app, host, inventory } = await setup({ agentSessions: agents, files });
  app.workspace.newTab(HOME_TERMINAL);
  await show(app, host);
  const tab = app.workspace.activeTab!;
  const terminal = app.workspace.terminal(tab.focused)!;
  await vi.waitFor(() => expect(terminal.getStatus().kind).toBe("running"));
  const before = [...receivedWrites()];

  const sessionName = `Café & Thé — 早番\u0007\u200e${"x".repeat(64)}`;
  const shownName = `Café & Thé — 早番^G<U+200E>${"x".repeat(47)}… 17 more characters`;
  inventory.sessions = [
    { ...listed(host.id, "$1", { kind: "unassigned", reason: OUTSIDE }), name: sessionName },
  ];
  await app.inventory!.scan(host.id);
  const row = item(`tmux session ${shownName}, 1 window, waiting: ${OUTSIDE}`);
  await expect.element(row.getByText(shownName, { exact: true })).toBeVisible();
  await clickAttach(`tmux session ${shownName}`, row);
  await expect.poll(() => fakeRuntimeControls.commands()).toContain("attach $1");
  await expect.poll(() => app.workspace.activeTab?.id).not.toBe(tab.id);
  const sessionTab = app.workspace.activeTab!;
  app.tabs.showTab(tab.id);
  expect(app.workspace.activeTab?.id).toBe(tab.id);

  const prefix = "Choisir « Été\u0007\u200e & 秋 » ?";
  const padding = "📝".repeat(4000 - prefix.length);
  const shownQuestion = "Choisir « Été^G<U+200E> & 秋 » ?" + padding + "… 9 more characters";
  agents.trackHooks(host.id);
  const agent = {
    hostId: host.id,
    instance: fakeRuntimeControls.instance(host.id),
    runtimeId: "$1",
  };
  const other = { ...agent, runtimeId: "$0" };
  for (const [key, suffix] of [
    [other, "version A"],
    [agent, "version B"],
  ] as const) {
    agents.restore(key, "codex");
    agents.report(key, {
      activity: "needsInput",
      inputKind: "question",
      question: prefix + padding + suffix,
    });
  }
  await page.getByRole("button", { name: "2 need input", exact: true }).click();
  const attention = page.getByRole("dialog", { name: "Needs input" });
  const questionLabel = attention.getByText(
    `${shownQuestion} · Café & Thé — 早番^G<U+200E>${"x".repeat(64)}`,
    { exact: true },
  );
  await expect.element(questionLabel).toBeVisible();
  await expect.element(questionLabel).toHaveAttribute("title", shownQuestion);
  const selectedQuestion = attention.getByRole("button", { name: /… 9 more characters · Café/ });
  await expect.element(selectedQuestion).not.toHaveAccessibleName(/version [AB]/u);
  await selectedQuestion.click();
  await expect.poll(() => app.workspace.activeTab?.id).toBe(sessionTab.id);
  expect(app.runtimeTabs.openTab(host.id, other)).toBeUndefined();

  const file = "résumé 研究\u0007\u200e & notes.txt";
  const shownFile = "résumé 研究^G<U+200E> & notes.txt";
  const source = `/home/ops/${file}`;
  const sftp = await files.open(host.id, async () => {
    throw new Error("unexpected SFTP prompt");
  });
  await files.change(sftp.id, { kind: "rename", from: "/home/ops/app.log", to: source });
  await files.download(sftp.id, source, "/home/me", false);
  await files.close(sftp.id);
  app.hostActions.openTransferQueue();
  const queue = page.getByRole("list", { name: "Transfers" });
  await expect.element(queue.getByText(shownFile, { exact: true })).toBeVisible();
  const route = `dev: /home/ops/${shownFile} → This computer: /home/me/${shownFile}`;
  const routeLabel = queue.getByText(route, { exact: true });
  await expect.element(routeLabel).toBeVisible();
  await expect.element(routeLabel).toHaveAttribute("title", route);
  await expect
    .element(queue.getByRole("progressbar", { name: `${shownFile} progress` }))
    .toBeVisible();
  await queue
    .getByRole("button", { name: `Reveal ${shownFile} in destination`, exact: true })
    .click();
  const destination = page.getByRole("region", { name: "Destination", exact: true });
  // The fake directory contains the original filename, including its two raw marks.
  await expect
    .element(destination.getByRole("row", { selected: true }).filter({ hasText: "résumé 研究" }))
    .toBeVisible();
  expect(receivedWrites()).toEqual(before);

  terminal.type("display check");
  await expect.poll(() => receivedWrites().slice(before.length).join("")).toBe("display check");
});

it("bounds and escapes oversized questions, transfer paths, and status explanations in the workbench", async () => {
  const agents = new FakeAgents();
  const failFile = "<img src=x>\u0007\u202ebad.log";
  const shownFailFile = "<img src=x>^G<U+202E>bad.log";
  const failReasonPrefix = "<b>\u0007\u202edisk</b>";
  const failureReason = failReasonPrefix + "r".repeat(MAX_SHOWN + 50);
  const files = fakeFiles({
    failAlways: [failFile],
    failureReason,
    tickMs: 5,
    steps: 2,
  });
  const { app, host, inventory } = await setup({ agentSessions: agents, files });
  app.workspace.newTab(HOME_TERMINAL);
  await show(app, host);
  const tab = app.workspace.activeTab!;
  const terminal = app.workspace.terminal(tab.focused)!;
  await vi.waitFor(() => expect(terminal.getStatus().kind).toBe("running"));
  const before = [...receivedWrites()];

  const sessionName = "ops\u0007\u200e";
  const shownSession = "ops^G<U+200E>";
  inventory.sessions = [
    { ...listed(host.id, "$1", { kind: "unassigned", reason: OUTSIDE }), name: sessionName },
  ];
  await app.inventory!.scan(host.id);
  await clickAttach(`tmux session ${shownSession}`);
  await expect.poll(() => app.workspace.activeTab?.id).not.toBe(tab.id);
  const sessionTab = app.workspace.activeTab!;
  app.tabs.showTab(tab.id);
  expect(app.workspace.activeTab?.id).toBe(tab.id);

  // 1. Oversized agent question with control, bidi, and HTML in Needs input.
  const qPrefix = "<b>\u0007\u200e\u202equestion</b>";
  const question = qPrefix + "q".repeat(MAX_SHOWN + 20);
  const shownQuestion = `<b>^G<U+200E><U+202E>question</b>${"q".repeat(MAX_SHOWN - qPrefix.length)}… ${20 + qPrefix.length} more characters`;
  agents.trackHooks(host.id);
  const agent = {
    hostId: host.id,
    instance: fakeRuntimeControls.instance(host.id),
    runtimeId: "$1",
  };
  agents.restore(agent, "codex");
  agents.report(agent, { activity: "needsInput", inputKind: "question", question });
  await page.getByRole("button", { name: "1 needs input", exact: true }).click();
  const attention = page.getByRole("dialog", { name: "Needs input" });
  const questionLabel = attention.getByText(`${shownQuestion} · ${shownSession}`, { exact: true });
  await expect.element(questionLabel).toBeVisible();
  await expect.element(questionLabel).toHaveAttribute("title", shownQuestion);
  // The one image is the agent's vendor mark; the question adds no markup.
  expect(attention.element().querySelectorAll("img[data-mark]")).toHaveLength(1);
  expect(attention.element().querySelectorAll("b, img:not([data-mark]), script")).toHaveLength(0);
  expect(receivedWrites()).toEqual(before);
  await questionLabel.click();
  await expect.poll(() => app.workspace.activeTab?.id).toBe(sessionTab.id);

  // 2. Status-explanation dialog (Session info -> Agent status / Explain status) from the workbench.
  const at = 1_700_000_000_000;
  agents.report(agent, {
    source: "screen",
    activity: "working",
    changedMs: at,
    confirmedMs: at,
    explanation: {
      confirmed: {
        source: "screen",
        text: "<b>\u0007\u200e\u202eready</b>" + "e".repeat(600),
        observedMs: at,
        rule: "<img src=x>\u0007\u202erule" + "r".repeat(260),
        version: 7,
      },
      cause: "<script>alert(1)</script>\u0007\u200ecause" + "c".repeat(260),
      disagreement: {
        source: "weak",
        text: "<i>\u0007\u202ebell</i>" + "d".repeat(600),
        observedMs: at + 100,
        rule: "<b>\u200edisagree</b>",
        version: 2,
      },
    },
  });
  await page
    .getByRole("tablist")
    .getByRole("button", { name: /^More actions/ })
    .click();
  await page.getByRole("menuitem", { name: "Session", exact: true }).click();
  await page.getByRole("menuitem", { name: "Session Info", exact: true }).click();
  const dialog = page.getByRole("dialog");
  const status = dialog.getByRole("region", { name: "Agent status", exact: true });
  await expect
    .element(status.getByRole("heading", { name: "Explain status", exact: true }))
    .toBeVisible();
  await expect.poll(() => status.element().querySelectorAll("pre").length).toBe(2);
  expect(status.element().querySelectorAll("b, i, img, script")).toHaveLength(0);
  expect([...status.element().querySelectorAll("pre")].map((el) => el.textContent)).toEqual([
    ("<b>ready</b>" + "e".repeat(600)).slice(0, 512),
    ("<i>bell</i>" + "d".repeat(600)).slice(0, 512),
  ]);
  const rules = [...status.element().querySelectorAll("dt")]
    .filter((dt) => dt.textContent === "Matched rule")
    .map((dt) => dt.nextElementSibling?.textContent);
  expect(rules).toEqual([
    `<img src=x>^G<U+202E>rule${"r".repeat(239)}… 21 more characters`,
    "<b><U+200E>disagree</b>",
  ]);
  const causeText = [...status.element().querySelectorAll("dt")].find(
    (dt) => dt.textContent === "Cause",
  )?.nextElementSibling?.textContent;
  expect(causeText).toBe(
    `<script>alert(1)</script>^G<U+200E>cause${"c".repeat(224)}… 36 more characters`,
  );
  await userEvent.keyboard("{Escape}");
  await expect.element(dialog).not.toBeInTheDocument();
  expect(receivedWrites()).toEqual(before);

  // 3. Oversized transfer path and hostile filename/reason in Transfers and Failed transfers.
  const dirPrefix = "/home/ops/" + ("d".repeat(199) + "/").repeat(40) + "d".repeat(164) + "/";
  const hostileFile = "<img src=x>\u0007\u200e\u202enotes.txt";
  const shownFile = "<img src=x>^G<U+200E><U+202E>notes.txt";
  const longDir = dirPrefix.slice(0, -1);
  const longSource = `${dirPrefix}${hostileFile}`;
  const overflow = longSource.length - MAX_ROUTE_SHOWN;
  const shownSource = `${dirPrefix}<img src=x>^G<U+200E><U+202E>not… ${overflow} more characters`;
  const sftp = await files.open(host.id, async () => {
    throw new Error("unexpected SFTP prompt");
  });
  await files.change(sftp.id, { kind: "mkdir", path: longDir });
  await files.change(sftp.id, { kind: "rename", from: "/home/ops/app.log", to: longSource });
  await files.download(sftp.id, longSource, "/home/me", false);
  await files.change(sftp.id, {
    kind: "rename",
    from: "/home/ops/deploy/run.sh",
    to: `/home/ops/${failFile}`,
  });
  await files.download(sftp.id, `/home/ops/${failFile}`, "/home/me", true);
  await files.close(sftp.id);

  app.hostActions.openTransferQueue();
  const queue = page.getByRole("list", { name: "Transfers" });
  await expect.element(queue.getByText(shownFile, { exact: true })).toBeVisible();
  const route = `dev: ${shownSource} → This computer: /home/me/${shownFile}`;
  const routeLabel = queue.getByText(route, { exact: true });
  await expect.element(routeLabel).toBeVisible();
  await expect.element(routeLabel).toHaveAttribute("title", route);
  const expectedFailReason = `Failed: <b>^G<U+202E>disk</b>${"r".repeat(MAX_SHOWN - 8 - failReasonPrefix.length)}… ${50 + 8 + failReasonPrefix.length + ", resumes from 150 B".length} more characters`;
  await expect.element(queue.getByText(expectedFailReason, { exact: true })).toBeVisible();
  expect(queue.element().querySelectorAll("b, img, script")).toHaveLength(0);

  await queue
    .getByRole("button", { name: `Reveal ${shownFile} in destination`, exact: true })
    .click();
  const destination = page.getByRole("region", { name: "Destination", exact: true });
  await expect
    .element(destination.getByRole("row", { selected: true }).filter({ hasText: "notes" }))
    .toBeVisible();

  await page
    .getByRole("dialog", { name: "Host tools" })
    .getByRole("button", { name: "Close" })
    .click();
  await expect.element(page.getByRole("dialog", { name: "Host tools" })).not.toBeInTheDocument();

  await page.getByRole("button", { name: "Nothing needs input", exact: true }).click();
  const flyout = page.getByRole("dialog", { name: "Needs input" });
  const failedSection = flyout.getByRole("region", { name: "Failed transfers" });
  await expect.element(failedSection).toBeVisible();
  expect(failedSection.element().querySelectorAll("b, img, script")).toHaveLength(0);
  expect(failedSection.element().textContent).toContain(
    `${shownFailFile} · <b>^G<U+202E>disk</b>${"r".repeat(MAX_SHOWN - failReasonPrefix.length)}… ${50 + failReasonPrefix.length} more characters`,
  );
  expect(receivedWrites()).toEqual(before);
});

describe("a session a project takes", () => {
  it("shows under its project as proposed and becomes a tab on Attach", async () => {
    const { app, host, ops } = await setup();
    await show(app, host);
    // Under the project's tabs, once the project is open.
    await expect.element(item(/tmux session ops/u)).not.toBeInTheDocument();
    await page.getByRole("button", { name: "Show tabs in ops" }).click();
    const row = item("tmux session ops, 6 windows, proposed for ops");
    await expect.element(row).toBeInTheDocument();
    await expect.element(row).toHaveAttribute("aria-level", "3");
    const before = tabs(app).length;
    await clickAttach("tmux session ops", row);
    // A tab of the session, in the project, and no second client for it.
    await expect.poll(() => tabs(app).length).toBe(before + 1);
    const tab = app.workspace.activeTab;
    expect(tab).toMatchObject({ host: host.id, project: ops.id });
    await expect.element(item(/tmux session ops/u)).not.toBeInTheDocument();
    await expect
      .poll(() => fakeRuntimeControls.commands().filter((c) => c.startsWith("attach")))
      .toEqual(["attach $2"]);
  });

  it("opens one tab however often it is attached", async () => {
    const { app, host } = await setup();
    await show(app, host);
    await page.getByRole("button", { name: "Show tabs in ops" }).click();
    const before = tabs(app).length;
    const row = sessionRows("tmux session ops");
    await clickAttach("tmux session ops", row);
    // The row left with the open key: nothing is left to attach a second time.
    await expect.element(row).not.toBeInTheDocument();
    await expect.poll(() => tabs(app).length).toBe(before + 1);
    // The tab's key selects when it is attached again from elsewhere.
    app.tabs.attachRuntimeSession(
      host.id,
      { instance: fakeRuntimeControls.instance(host.id), runtimeId: "$2" },
      fakeRuntimeControls.sessions(host.id).find((s) => s.id === "$2")?.witness ?? 0,
    );
    expect(tabs(app).length).toBe(before + 1);
  });
});

describe("the Unassigned list", () => {
  it("shows each waiting session with its reason", async () => {
    const { app, host } = await setup();
    await show(app, host);
    await expect.element(item("Unassigned, 2 sessions")).toBeInTheDocument();
    // Each reason is on its row, as text.
    await expect.poll(reasons).toEqual([OUTSIDE, SPAN]);
    const row = item(`tmux session logs, 1 window, waiting: ${OUTSIDE}`);
    await expect.element(row).toHaveAttribute("aria-level", "3");
    // The reason is also its description.
    await expect.element(row).toHaveAccessibleDescription(OUTSIDE);
  });

  it("is hidden when nothing waits, and is never a project", async () => {
    const { app, host, inventory } = await setup();
    inventory.sessions = inventory.sessions.slice(0, 1);
    await show(app, host);
    await expect.element(item(/^Unassigned/u)).not.toBeInTheDocument();
    inventory.sessions = [listed(host.id, "$1", { kind: "unassigned", reason: OUTSIDE })];
    await app.inventory?.scan(host.id);
    const group = item("Unassigned, 1 session");
    await expect.element(group).toBeInTheDocument();
    // A click, Enter and Space select nothing: it is not a project, and it opens no tab.
    const tabsBefore = tabs(app).length;
    await group.click();
    expect(app.getState().pickedProject).toBeUndefined();
    await expect.element(group).not.toHaveAttribute("aria-selected", "true");
    focus(group);
    await userEvent.keyboard("{Enter}");
    await userEvent.keyboard(" ");
    expect(app.getState().pickedProject).toBeUndefined();
    expect(tabs(app)).toHaveLength(tabsBefore);
    // No project of the list carries its name.
    expect(app.projects.getSnapshot().projects.map((p) => p.name)).not.toContain("Unassigned");
  });

  it("attaches a waiting session in the host's own tabs and stores no mapping", async () => {
    const { app, host, inventory } = await setup();
    await show(app, host);
    const projectsBefore = app.projects.getSnapshot().projects.map((p) => p.id);
    const before = tabs(app).length;
    await clickAttach("tmux session logs");
    await expect.poll(() => tabs(app).length).toBe(before + 1);
    const tab = app.workspace.activeTab;
    if (!tab) throw new Error("no tab");
    // It lists under the host with no project there (the host's place row).
    expect(app.tabs.tabPlace(tab)).toMatchObject({ host: host.id, project: null });
    // Nothing about it was stored: the projects are as they were, and the only
    // calls were the scan and the attach.
    expect(app.projects.getSnapshot().projects.map((p) => p.id)).toEqual(projectsBefore);
    expect(inventory.scans).toBe(1);
    expect(
      fakeRuntimeControls.commands().filter((c) => !c.startsWith("attach")),
    ).not.toContainEqual(expect.stringMatching(/assign|map|store/u));
    // The session left the rows: its tab is its place now.
    await expect.element(item(/tmux session logs/u)).not.toBeInTheDocument();
    await expect.element(item("Unassigned, 1 session")).toBeInTheDocument();
  });

  it("shows the group, its reason and a working Attach when 300 sessions match a project", async () => {
    const { app, host, inventory, ops } = await setup();
    // 300 sessions a project takes come first; the one that waits is the 301st.
    inventory.sessions = [
      ...fillers(host.id, 300, { kind: "project", projectId: ops.id, confirmed: false }),
      listed(host.id, "$1", { kind: "unassigned", reason: OUTSIDE }),
    ];
    await show(app, host);
    // The group is there with its true count, and its row has the reason.
    await expect.element(item("Unassigned, 1 session")).toBeInTheDocument();
    const row = item(`tmux session logs, 1 window, waiting: ${OUTSIDE}`);
    await expect.element(row).toBeInTheDocument();
    await expect.poll(reasons).toEqual([OUTSIDE]);
    // The proposed rows are paged: the first 256 show, the rest are one row away.
    await page.getByRole("button", { name: "Show tabs in ops" }).click();
    expect(proposedRows()).toHaveLength(256);
    await item("Show 44 more proposed sessions").click();
    await expect.poll(() => proposedRows().length).toBe(300);
    await expect.element(item(/^Show \d+ more/u)).not.toBeInTheDocument();
    // Attach on the waiting row works.
    const before = tabs(app).length;
    await clickAttach("tmux session logs", row);
    await expect.poll(() => tabs(app).length).toBe(before + 1);
    await expect
      .poll(() => fakeRuntimeControls.commands().filter((c) => c.startsWith("attach")))
      .toEqual(["attach $1"]);
  });

  it("shows more than a page of waiting sessions a page at a time and attaches one beyond the first", async () => {
    const { app, host, inventory } = await setup();
    inventory.sessions = [
      ...fillers(host.id, 300, { kind: "unassigned", reason: SPAN }),
      listed(host.id, "$1", { kind: "unassigned", reason: OUTSIDE }),
    ];
    await show(app, host);
    // The count is the true one, the first page shows and logs is on the next.
    await expect.element(item("Unassigned, 301 sessions")).toBeInTheDocument();
    expect(waitingRows()).toHaveLength(256);
    await expect.element(item(/tmux session logs/u)).not.toBeInTheDocument();
    const more = item("Show 45 more unassigned sessions");
    await expect.element(more).toHaveAttribute("aria-level", "3");
    // It is the last child of the group, and Enter on it shows the next page.
    focus(more);
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => waitingRows().length).toBe(301);
    await expect.element(more).not.toBeInTheDocument();
    const before = tabs(app).length;
    await clickAttach("tmux session logs");
    await expect.poll(() => tabs(app).length).toBe(before + 1);
    await expect
      .poll(() => fakeRuntimeControls.commands().filter((c) => c.startsWith("attach")))
      .toEqual(["attach $1"]);
  });

  it("shows the next page of waiting sessions on a click, and pages each list apart", async () => {
    const { app, host, inventory, ops } = await setup();
    inventory.sessions = [
      ...fillers(host.id, 260, { kind: "project", projectId: ops.id, confirmed: false }),
      ...fillers(host.id, 260, { kind: "unassigned", reason: SPAN }, 1000),
    ];
    await show(app, host);
    await expect.element(item("Show 4 more proposed sessions")).toBeInTheDocument();
    await expect.element(item("Show 4 more unassigned sessions")).toBeInTheDocument();
    // The second list's page does not move the first.
    await item("Show 4 more unassigned sessions").click();
    await expect.poll(() => waitingRows().length).toBe(260);
    await expect.element(item("Show 4 more proposed sessions")).toBeInTheDocument();
  });
});

describe("a session row", () => {
  it("is a tree item with its own menu: Attach, Assign, Session info and End session", async () => {
    const { app, host } = await setup();
    await show(app, host);
    const row = item(`tmux session logs, 1 window, waiting: ${OUTSIDE}`);
    await row.click({ button: "right" });
    const menu = page.getByRole("menu", { name: /Actions for/u });
    await expect.element(menu).toBeInTheDocument();
    await expect.element(entry("Attach")).toBeEnabled();
    await expect.element(entry("Assign…")).not.toHaveAttribute("aria-disabled", "true");
    await expect.element(entry("Session info")).not.toHaveAttribute("aria-disabled", "true");
    await expect.element(entry("End session")).toHaveAttribute("aria-disabled", "true");
    await expect
      .element(entry("End session"))
      .toHaveAccessibleDescription("Ending a discovered session is unavailable");
    // The menu's Attach does what the row's button does.
    const before = tabs(app).length;
    await entry("Attach").click();
    await expect.poll(() => tabs(app).length).toBe(before + 1);
  });

  it("attaches with Enter and opens its menu from the keyboard", async () => {
    const { app, host } = await setup();
    await show(app, host);
    const row = item(`tmux session logs, 1 window, waiting: ${OUTSIDE}`);
    focus(row);
    await userEvent.keyboard("{ContextMenu}");
    await expect.element(page.getByRole("menu", { name: /Actions for/u })).toBeInTheDocument();
    await userEvent.keyboard("{Escape}");
    const before = tabs(app).length;
    focus(row);
    await userEvent.keyboard("{Enter}");
    await expect.poll(() => tabs(app).length).toBe(before + 1);
  });

  it("keeps the focus where it is when a rescan lists the same sessions again", async () => {
    const { app, host } = await setup();
    await show(app, host);
    const row = item(`tmux session logs, 1 window, waiting: ${OUTSIDE}`);
    focus(row);
    await app.inventory?.scan(host.id);
    await app.inventory?.scan(host.id);
    expect(document.activeElement?.getAttribute("data-key")).toContain("%241");
  });
});

async function openAssignment(currentDir = "/srv/other") {
  const { app, host, inventory, ops } = await setup();
  const session = inventory.sessions.find((s) => s.id === "$0")!;
  session.windows = [
    { index: 2, id: 2, name: "editor", panes: 1, startDir: "/srv/work", currentDir: null },
    { index: 9, id: 9, name: "build", panes: 2, startDir: null, currentDir },
  ];
  const writes = vi.spyOn(inventory, "setMapping");
  await show(app, host);
  const row = item(/tmux session build,.*waiting/u);
  const opener = row.getByRole("button", { name: "Assign", exact: true });
  await row.hover();
  await opener.click();
  const dialog = page.getByRole("dialog", { name: "Assign session" });
  const picker = dialog.getByRole("button", { name: "Project", exact: true });
  return { app, host, ops, dialog, picker, opener, writes, inventory };
}

describe("Assign session", () => {
  it("lists every window and its directories, restricts projects to this host, and Cancel writes nothing", async () => {
    const { app, dialog, picker, opener, writes } = await openAssignment();
    const rows = dialog
      .getByRole("row")
      .elements()
      .map((row) => [...row.children].map((c) => c.textContent));
    expect(rows).toEqual([
      ["Window", "Start directory", "Current directory"],
      ["2 · editor", "/srv/work", "unknown"],
      ["9 · build", "unknown", "/srv/other"],
    ]);
    const before = app.projects.getSnapshot().projects;
    await picker.click();
    expect(
      page
        .getByRole("option")
        .elements()
        .map((o) => o.textContent),
    ).toEqual([
      "ops (/srv/ops)",
      "Create project from /srv/work",
      "Create project from /srv/other",
    ]);
    await page.getByRole("option", { name: "Create project from /srv/work" }).click();
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    await expect.element(opener).toHaveFocus();
    expect(writes).not.toHaveBeenCalled();
    expect(app.projects.getSnapshot().projects).toEqual(before);
  });

  it("offers a listed POSIX folder that differs from an existing project by a trailing space", async () => {
    const { app, picker, dialog } = await openAssignment("/srv/ops ");
    await picker.click();
    await page.getByRole("option", { name: /Create project from \/srv\/ops/u }).click();
    await dialog.getByRole("button", { name: "Assign", exact: true }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(
      app.projects.getSnapshot().projects.find((p) => p.path === "/srv/ops ")?.origin.kind,
    ).toBe("assignSession");
  });

  it("confirms a same-host project and restores automatic placement from Session info", async () => {
    const { host, ops, dialog, picker, writes } = await openAssignment();
    await picker.click();
    await page.getByRole("option", { name: "ops (/srv/ops)" }).click();
    await dialog.getByRole("button", { name: "Assign", exact: true }).click();
    const key = { instance: fakeRuntimeControls.instance(host.id), runtimeId: "$0" };
    await expect.poll(() => writes.mock.calls).toEqual([[host.id, key, ops.id]]);
    await page.getByRole("button", { name: "Show tabs in ops" }).click();
    await item(/tmux session build,.*assigned to ops/u).click({ button: "right" });
    await entry("Session info").click();
    const info = page.getByRole("dialog", { name: "Session info" });
    await info.getByRole("button", { name: "Remove mapping" }).click();
    await expect.element(info.getByText("Unassigned", { exact: true })).toBeInTheDocument();
    await info.getByRole("button", { name: "Close" }).click();
    await expect.element(item(/tmux session build,.*waiting/u)).toBeInTheDocument();
    expect(writes.mock.calls).toEqual([
      [host.id, key, ops.id],
      [host.id, key, null],
    ]);
  });

  it("removes the mapping from an attached tab's Session info without closing the tab", async () => {
    const { app, host, ops, dialog, picker, writes } = await openAssignment();
    await picker.click();
    await page.getByRole("option", { name: "ops (/srv/ops)" }).click();
    await dialog.getByRole("button", { name: "Assign", exact: true }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    app.setPaletteOpen(true);
    const palette = page.getByRole("dialog", { name: "Command palette" });
    await palette.getByRole("combobox").fill("Attach tmux session build");
    await palette.getByRole("option", { name: /Attach tmux session build/u }).click();
    expect(app.workspace.activeTab?.project).toBe(ops.id);
    const tab = app.workspace.activeTab;
    if (!tab) throw new Error("the attached session has no tab");
    app.tabs.showSessionInfo(tab.id);
    const info = page.getByRole("dialog", { name: "build", exact: true });
    await info.getByRole("button", { name: "Remove mapping" }).click();
    await expect
      .element(info.getByRole("button", { name: "Remove mapping" }))
      .not.toBeInTheDocument();
    expect(writes).toHaveBeenLastCalledWith(
      host.id,
      { instance: fakeRuntimeControls.instance(host.id), runtimeId: "$0" },
      null,
    );
    expect(app.workspace.activeTab?.id).toBe(tab.id);
  });

  it("attaches on the host when a confirmed project disappears while the palette is open", async () => {
    const { app, host, ops, inventory, dialog, picker } = await openAssignment();
    await picker.click();
    await page.getByRole("option", { name: "ops (/srv/ops)" }).click();
    await dialog.getByRole("button", { name: "Assign", exact: true }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    app.setPaletteOpen(true);
    const palette = page.getByRole("dialog", { name: "Command palette" });
    await palette.getByRole("combobox").fill("Attach tmux session build");
    const command = palette.getByRole("option", { name: /Attach tmux session build/u });
    await expect.element(command).toBeVisible();
    await app.projects.remove(ops.id);
    const listedBuild = () =>
      app.inventory?.state(host.id).view?.sessions.find((s) => s.id === "$0");
    expect(listedBuild()?.placement).toEqual({
      kind: "project",
      projectId: ops.id,
      confirmed: true,
    });
    await command.click();
    const tab = app.workspace.activeTab!;
    expect(app.tabs.tabPlace(tab)).toMatchObject({ host: host.id, project: null });
    const key = { instance: fakeRuntimeControls.instance(host.id), runtimeId: "$0" };
    // The real placement source ignores mappings whose project has been deleted.
    inventory.mappings.set(host.id, key, null);
    await app.inventory!.scan(host.id);
    expect(listedBuild()?.placement.kind).toBe("unassigned");
    expect(app.workspace.activeTab?.id).toBe(tab.id);
    expect(app.tabs.tabPlace(tab)).toMatchObject({ host: host.id, project: null });
  });

  it("removes a mapping from Session info when the attached tab lives in Home", async () => {
    const { app, host, inventory, ops } = await setup();
    await show(app, host);
    const session = inventory.sessions.find((s) => s.id === "$0")!;
    const key = { instance: session.instance, runtimeId: session.id };
    app.tabs.attachRuntimeSession(host.id, key, session.witness ?? 0);
    const tab = app.workspace.activeTab!;
    expect(tab.host).toBeNull();
    await app.inventory!.setMapping(host.id, key, ops.id);
    app.tabs.showSessionInfo(tab.id);
    const info = page.getByRole("dialog", { name: "build", exact: true });
    await info.getByRole("button", { name: "Remove mapping" }).click();
    await expect
      .element(info.getByRole("button", { name: "Remove mapping" }))
      .not.toBeInTheDocument();
    expect(app.workspace.activeTab?.id).toBe(tab.id);
  });

  it("keeps the draft on Escape and discards it only on confirmation", async () => {
    const { dialog, picker, opener, writes } = await openAssignment();
    await picker.click();
    await page.getByRole("option", { name: "ops (/srv/ops)" }).click();
    await userEvent.keyboard("{Escape}");
    await expect.element(dialog.getByRole("button", { name: "Keep editing" })).toHaveFocus();
    await dialog.getByRole("button", { name: "Discard" }).click();
    await expect.element(opener).toHaveFocus();
    expect(writes).not.toHaveBeenCalled();
  });

  it("retries a failed assignment without creating a second project", async () => {
    const { app, dialog, picker, writes } = await openAssignment();
    writes.mockRejectedValueOnce(new Error("disk full"));
    await picker.click();
    await page.getByRole("option", { name: "Create project from /srv/work" }).click();
    const assign = dialog.getByRole("button", { name: "Assign", exact: true });
    await assign.click();
    await expect.element(dialog.getByRole("alert")).toHaveTextContent("Project created. disk full");
    await assign.click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(app.projects.getSnapshot().projects.filter((p) => p.path === "/srv/work")).toHaveLength(
      1,
    );
    expect(writes.mock.calls[1]).toEqual(writes.mock.calls[0]);
  });

  it("creates a project from the listed folder only on confirmation and records its origin", async () => {
    const { app, host, dialog, picker, writes } = await openAssignment();
    await picker.click();
    await page.getByRole("option", { name: "Create project from /srv/work" }).click();
    await expect.element(dialog.getByRole("textbox", { name: "Name" })).toHaveValue("work");
    await dialog.getByRole("button", { name: "Assign", exact: true }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    const made = app.projects.getSnapshot().projects.find((p) => p.path === "/srv/work");
    expect(made).toMatchObject({ host: host.id, name: "work", origin: { kind: "assignSession" } });
    expect(writes).toHaveBeenCalledWith(
      host.id,
      { instance: fakeRuntimeControls.instance(host.id), runtimeId: "$0" },
      made?.id,
    );
  });
});

describe("a session that is stale or gone", () => {
  it("fails with the host's answer when it ended before Attach, and attaches nothing else", async () => {
    const { app, host } = await setup();
    await show(app, host);
    // The row is still there; the host ended the session since the scan.
    fakeRuntimeControls.endSession(host.id, "$1");
    await clickAttach("tmux session logs");
    await expect
      .poll(() => app.workspace.terminal(app.workspace.activeTab?.focused ?? "")?.getStatus())
      .toMatchObject({ kind: "failed", code: "session_gone" });
    // Only the key of the row was asked for.
    expect(fakeRuntimeControls.commands().filter((c) => c.startsWith("attach"))).toEqual([
      "attach $1",
    ]);
  });

  it("leaves the tree on a rescan, and an attached tab keeps its place, marked lost", async () => {
    const { app, host, inventory } = await setup();
    await show(app, host);
    await clickAttach("tmux session logs");
    await expect.poll(() => app.workspace.activeTab).toBeDefined();
    const tab = app.workspace.activeTab;
    if (!tab) throw new Error("no tab");
    await expect.element(item(/, session lost$/u)).not.toBeInTheDocument();
    // The host ends logs and build; the next scan does not list them.
    fakeRuntimeControls.endSession(host.id, "$1");
    inventory.sessions = inventory.sessions.filter((s) => s.id === "$2");
    await app.inventory?.scan(host.id);
    // Build was only a row: it is gone. Logs has a tab: it stays, and says lost.
    await expect.element(item(/tmux session build/u)).not.toBeInTheDocument();
    await expect.element(item("Unassigned, 1 session")).not.toBeInTheDocument();
    expect(tabs(app).map((t) => t.id)).toContain(tab.id);
    await expect.element(item(/, session lost$/u)).toBeInTheDocument();
  });

  it("keeps a tab marked lost through later scans that list more than a thousand other sessions", async () => {
    const { app, host, inventory } = await setup();
    await show(app, host);
    await clickAttach("tmux session logs");
    await expect.poll(() => app.workspace.activeTab).toBeDefined();
    fakeRuntimeControls.endSession(host.id, "$1");
    inventory.sessions = inventory.sessions.filter((s) => s.id === "$2");
    await app.inventory?.scan(host.id);
    await expect.element(item(/, session lost$/u)).toBeInTheDocument();
    // Twelve scans, each with a hundred sessions none of the earlier ones had:
    // more distinct keys than the history holds. The tab is still lost.
    for (let round = 0; round < 12; round++) {
      inventory.sessions = fillers(host.id, 100, { kind: "unassigned", reason: SPAN }, round * 100);
      // oxlint-disable-next-line no-await-in-loop -- one scan after another
      await app.inventory?.scan(host.id);
    }
    // The history is full, so keys were forgotten; the tab's was not.
    expect(app.inventory?.state(host.id).seen.size).toBeGreaterThanOrEqual(1024);
    await expect.element(item(/, session lost$/u)).toBeInTheDocument();
  });

  it("keeps the rows as they were while the last scan failed, and calls no tab lost", async () => {
    const { app, host, inventory } = await setup();
    await show(app, host);
    await clickAttach("tmux session logs");
    await expect.poll(() => app.workspace.activeTab).toBeDefined();
    // The next scan fails: the sessions are the last known, with the cause beside them.
    inventory.failure = "The host did not answer within 15 s";
    inventory.sessions = [];
    await app.inventory?.scan(host.id);
    await expect.element(item(/Session scan failed/u)).toBeInTheDocument();
    await expect.element(item(/, session lost$/u)).not.toBeInTheDocument();
  });

  it("shows nothing for a host that holds no session", async () => {
    const { app, host, inventory } = await setup();
    inventory.sessions = [];
    await show(app, host);
    expect(labels().some((l) => l?.startsWith("tmux session"))).toBe(false);
    await expect.element(item(/^Unassigned/u)).not.toBeInTheDocument();
  });
});

describe("a Herdr space", () => {
  const SPACE_ID = "herdr:core#s1";
  const terminal = (
    id: string,
    space: string | null,
    placement: Listed["placement"],
    name = id,
  ): Listed => ({
    runtime: "herdr",
    instance: "herdr:core",
    id,
    witness: 1_700_000_000,
    name,
    attached: 0,
    space,
    metadataUnavailable: false,
    windows: [{ index: 0, id: null, name: id, panes: 1, startDir: "/srv/train", currentDir: null }],
    placement,
    paneDirectories: [],
  });
  const inSpace: Listed["placement"] = { kind: "space", spaceId: SPACE_ID };

  async function withSpace(displayName?: string) {
    const made = await setup();
    made.inventory.spaces = [{ id: SPACE_ID, space: "s1", folder: "/srv/train", name: "train" }];
    made.inventory.sessions = ["t1", "t2"].map((id) => terminal(id, "s1", inSpace, displayName));
    await show(made.app, made.host);
    return made;
  }

  it("shows as a project of its host with its terminals, stored only when kept", async () => {
    const { app } = await withSpace();
    const project = item("train");
    await expect.element(project).toBeInTheDocument();
    await expect.element(project).toHaveAccessibleDescription(/From Herdr on dev/u);
    await page.getByRole("button", { name: "Show tabs in train" }).click();
    await expect
      .element(item("herdr session t1, space s1, proposed for train"))
      .toBeInTheDocument();
    await expect
      .element(item("herdr session t2, space s1, proposed for train"))
      .toBeInTheDocument();
    // Nothing is stored for it.
    expect(app.projects.getSnapshot().projects.some((p) => p.origin.kind === "herdr")).toBe(false);
    await project.click({ button: "right" });
    await expect
      .element(entry("New terminal"))
      .toHaveAccessibleDescription("Keep this Herdr space as a project to open tabs in it");
    await entry("Keep as project").click();
    await expect
      .poll(() => app.projects.getSnapshot().projects.find((p) => p.origin.kind === "herdr"))
      .toMatchObject({ path: "/srv/train", name: "train", origin: { kind: "herdr", space: "s1" } });
  });

  it("attaches only the confirmed Herdr terminal when two rows have the same name", async () => {
    const name = "Build notes";
    const { app, host } = await withSpace(name);
    fakeRuntimeControls.herdr(
      host.id,
      ["t1", "t2"].map((id) => ({ id, name, space: "s1", witness: 1_700_000_000 })),
    );
    await page.getByRole("button", { name: "Show tabs in train" }).click();
    const before = tabs(app).length;
    const session = `herdr session ${name}`;
    const rows = sessionRows(session);
    await expect.poll(() => rows.elements().length).toBe(2);
    await clickAttach(session, rows.nth(0));
    const dialog = page.getByRole("dialog", { name: `Attach Herdr terminal ${name}?` });
    await expect.element(dialog.getByText("t1 on dev, space s1.", { exact: true })).toBeVisible();
    await expect
      .element(dialog.getByText(/The Herdr command starts the Herdr core when it is stopped/u))
      .toBeVisible();
    expect(getComputedStyle(dialog.element()).width).toBe("464px");
    // Nothing ran on the host and nothing opened while it asks.
    await dialog.getByRole("button", { name: "Cancel" }).click();
    await expect.element(dialog).not.toBeInTheDocument();
    expect(tabs(app)).toHaveLength(before);
    expect(herdrCommands()).toEqual([]);

    await clickAttach(session, rows.nth(1));
    await expect.element(dialog.getByText("t2 on dev, space s1.", { exact: true })).toBeVisible();
    await dialog.getByRole("button", { name: "Attach" }).click();
    await expect.poll(() => tabs(app).length).toBe(before + 1);
    await expect.poll(herdrCommands).toEqual(["herdr attach t2"]);
    // In Home, as a session no project takes (a space that is not kept holds
    // no tabs), marked with the terminal and space it came from.
    const tab = app.workspace.activeTab;
    expect(tab).toMatchObject({ host: null, project: "home" });
    const pane = tab?.root.kind === "pane" ? tab.root.id : undefined;
    const attached = pane === undefined ? undefined : app.workspace.terminal(pane);
    await expect.poll(() => attached?.getStatus().kind).toBe("running");
    expect(attached?.spec).toMatchObject({
      kind: "runtime",
      hostId: host.id,
      key: { instance: "herdr:core", runtimeId: "t2" },
      session: name,
      space: "s1",
    });
    expect(fakeRuntimeControls.herdrAttached(host.id, "t1")).toBe(false);
    expect(fakeRuntimeControls.herdrAttached(host.id, "t2")).toBe(true);
  });

  it("offers Attach from the row menu, and copies its attach command for either client", async () => {
    const { host } = await withSpace();
    fakeRuntimeControls.herdr(host.id, [{ id: "t1", name: "t1", witness: 1_700_000_000 }]);
    await page.getByRole("button", { name: "Show tabs in train" }).click();
    const row = item("herdr session t1, space s1, proposed for train");
    await row.click({ button: "right" });
    // Which name the host has the Herdr client under is not known: both are offered.
    await expect.element(entry("Copy herdr-core attach command")).toBeEnabled();
    await expect.element(entry("Copy hc attach command")).toBeEnabled();
    await entry("Attach…").click();
    await expect
      .element(page.getByRole("dialog", { name: "Attach Herdr terminal t1?" }))
      .toBeVisible();
    expect(herdrCommands()).toEqual([]);
  });

  it("keeps the row of a terminal whose tab waits, and its Attach rescans that tab", async () => {
    const { app, host } = await withSpace();
    fakeRuntimeControls.herdr(host.id, [{ id: "t1", name: "t1", witness: 1_700_000_000 }]);
    // A restored tab of t1 waits for the person: nothing is attached.
    app.workspace.newTab(
      { host: null, project: "home", kind: "terminal" },
      {
        kind: "runtime",
        hostId: host.id,
        label: host.label,
        key: { instance: "herdr:core", runtimeId: "t1" },
        witness: 1_700_000_000,
        waiting: true,
      },
    );
    const pane = app.workspace.activeTab!.focused;
    await expect
      .poll(() => app.workspace.terminal(pane)?.getStatus())
      .toMatchObject({ kind: "failed", waiting: true });
    const before = tabs(app).length;
    await page.getByRole("button", { name: "Show tabs in train" }).click();
    const row = sessionRows("herdr session t1");
    await expect.element(row).toBeInTheDocument();
    await clickAttach("herdr session t1", row);
    await page
      .getByRole("dialog", { name: "Attach Herdr terminal t1?" })
      .getByRole("button", { name: "Attach" })
      .click();
    // The waiting tab attaches: no second tab, and the row leaves with it.
    await expect.poll(() => app.workspace.terminal(pane)?.getStatus().kind).toBe("running");
    expect(tabs(app)).toHaveLength(before);
    expect(herdrCommands()).toEqual(["herdr attach t1"]);
    await expect.element(row).not.toBeInTheDocument();
  });

  it("attaches by hand only a terminal whose metadata could not be read", async () => {
    const made = await setup();
    made.inventory.spaces = [{ id: SPACE_ID, space: "s1", folder: "/srv/train", name: "train" }];
    made.inventory.sessions = [
      { ...terminal("t1", "s1", inSpace), witness: 0, metadataUnavailable: true },
    ];
    await show(made.app, made.host);
    await page.getByRole("button", { name: "Show tabs in train" }).click();
    const button = page.getByRole("button", { name: "Attach herdr session t1", exact: true });
    await expect.element(button).toHaveAttribute("aria-disabled", "true");
    const row = item("herdr session t1, metadata unavailable, proposed for train");
    const before = tabs(made.app).length;
    focus(row);
    await userEvent.keyboard("{Enter}");
    await expect
      .element(page.getByRole("dialog", { name: "Attach Herdr terminal t1?" }))
      .not.toBeInTheDocument();
    expect(tabs(made.app)).toHaveLength(before);
    await row.click({ button: "right" });
    await expect.element(entry("Attach…")).toHaveAttribute("aria-disabled", "true");
    await expect.element(entry("Copy hc attach command")).toBeEnabled();
  });
});
