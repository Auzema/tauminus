// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { Root } from "./Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import { FakeInventory } from "@/ipc/fake-preflight.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeSettings } from "@/ipc/fake-settings.ts";
import { fakeRuntimeClient, fakeRuntimeControls } from "@/ipc/fake-runtime.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import type { AgentChatClient } from "@/ipc/agent-chat.ts";
import type { TaskWorktreeView } from "@/ipc/projects.ts";
import { SessionCommandError, type SessionClient } from "@/ipc/sessions.ts";

const ID = "00112233-4455-4677-8899-aabbccddeeff";
const FOLDER = "/work/resume project";
const MISSING_CLI = "The agent executable could not be found.";
let app: Workbench;

beforeEach(() => {
  fakeAgents.reset();
  fakeRuntimeControls.reset();
});
afterEach(() => app?.dispose());

const terminal = () => app.workspace.terminal(app.workspace.activeTab!.focused)!;
/** Advances the fake clock by `n` minutes. */
const minutes = (n: number) => vi.advanceTimersByTimeAsync(n * 60_000);

function screenText() {
  const buffer = terminal().terminal.buffer.active;
  return Array.from({ length: buffer.length }, (_, i) => {
    const line = buffer.getLine(i)!;
    return (line.isWrapped ? "" : "\n") + line.translateToString(true);
  }).join("");
}

async function restored({
  local = false,
  windows = false,
  savedFolder,
  cli = "claude-code",
  reject = false,
  transient = false,
  retained = true,
  earlyExit = false,
  launchGate,
  plainRemote,
  chat,
  sleepAfter,
  id: conversationId = ID,
}: {
  local?: boolean;
  windows?: boolean;
  savedFolder?: string;
  cli?: "claude-code" | "codex" | "opencode";
  reject?: boolean;
  transient?: boolean;
  retained?: boolean;
  earlyExit?: boolean;
  launchGate?: Promise<void>;
  plainRemote?: "plainAgent" | "plainAgentExited";
  chat?: AgentChatClient;
  /** Turns agent sleep on (spec 10-R10). */
  sleepAfter?: "15" | "30" | "60";
  id?: string;
} = {}) {
  const hosts = fakeHosts();
  const { id } = (await hosts.saveHost({ label: "Work", address: "reconnect.test" })).hosts[0]!;
  const host = local ? null : id;
  const folder = windows ? "C:\\work\\reports" : FOLDER;
  const projects = fakeProjects({
    home: windows ? "C:\\Users\\test" : "/home/me",
    localWindows: windows,
    folders: [{ host, path: folder }, ...(savedFolder ? [{ host, path: savedFolder }] : [])],
    hosts: () => [id],
  });
  const { added: project } = await projects.add({ host, name: "Reports", path: folder });
  const sessions = fakeSessionsOver(projects);
  let finishAgent: ((code: number) => void) | undefined;
  let agentOutput: ((text: string) => void) | undefined;
  const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
    if (spec.kind === "plain-agent") {
      finishAgent = (code) => events.onExit(code, false);
      agentOutput = (text) => events.onOutput(new TextEncoder().encode(text));
    }
    if (spec.kind === "plain-agent" && launchGate) await launchGate;
    if (reject && spec.kind === "plain-agent") {
      throw new SessionCommandError({ code: "not_found", message: MISSING_CLI });
    }
    if (earlyExit && spec.kind === "plain-agent") {
      const opened = await sessions.open(spec, size, events);
      events.onExit(0, false);
      return Object.assign(opened, { conversation: { cli: "claude-code", hostId: host, id: ID } });
    }
    return sessions.open(spec, size, events);
  });
  const settings = sleepAfter ? fakeSettings() : undefined;
  if (settings && sleepAfter) await settings.set("agents.sleepAfter", sleepAfter);
  const options = {
    ...(windows ? { preflight: new FakeInventory() } : {}),
    ...(settings ? { settings } : {}),
    sessions: { ...sessions, open },
    ...(chat ? { chat } : {}),
    agentSessions: fakeAgents,
    hosts,
    projects,
    runtime: fakeRuntimeClient,
    defaultRuntime: () => "tmux" as const,
    vault: fakeVault(),
    userAgent: windows ? "Windows" : "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  };
  const store = fakeWorkspace();
  const conversation = retained ? { conversation: { cli, id: conversationId, hostId: host } } : {};
  await store.save({
    activeTab: "work",
    tabs: [
      {
        id: "work",
        title: "Report agent",
        hostId: host,
        projectId: project.id,
        ...(windows ? { folder: savedFolder ?? folder } : {}),
        kind: "agent",
        tree: {
          kind: "pane",
          launch:
            host === null || plainRemote
              ? {
                  kind: "unavailable",
                  label: "Codex",
                  reason: plainRemote ?? (retained ? "plainAgent" : "notRestorable"),
                  ...conversation,
                }
              : {
                  kind: "session",
                  hostId: host,
                  instance: fakeRuntimeControls.instance(host),
                  runtimeId: "$999",
                  witness: 123,
                  ...conversation,
                },
        },
      },
    ],
  });
  if (transient) fakeRuntimeControls.failNextCheck("The host is temporarily unreachable.");
  const mount = async () => {
    app = new Workbench(options);
    if (settings) await app.settings.load();
    await app.hosts.load();
    await app.projects.load();
    await app.savedWorkspaces.restoreWorkspace(store);
    const view = await render(<Root shell={app} />);
    await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("failed"));
    return view;
  };
  const view = await mount();
  const tab = app.workspace.activeTab!.id;
  return {
    open,
    view,
    reopen: async () => {
      await view.unmount();
      app.dispose();
      return mount();
    },
    resume: view.getByRole("button", { name: "Resume conversation" }),
    opened: () => open.mock.calls.map(([spec]) => spec.kind),
    host,
    project,
    tab,
    store,
    printAgent: (text: string) => {
      if (!agentOutput) throw new Error("Expected an opened agent PTY");
      agentOutput(text);
    },
    exitAgent: (code: number) => {
      if (!finishAgent) throw new Error("Expected an opened agent PTY");
      finishAgent(code);
    },
  };
}

it("resumes the saved local OpenCode session by its exact ID", async () => {
  const id = "ses_00000000000000000000000002";
  const { resume, project } = await restored({ local: true, cli: "opencode", id });
  expect(fakeAgents.starts).toEqual([]);
  await resume.click();
  await vi.waitFor(() =>
    expect(fakeAgents.starts).toContainEqual({
      cli: "opencode",
      args: ["--session", id],
      hostId: null,
      projectId: project.id,
      folder: FOLDER,
      executable: null,
    }),
  );
});

const RESCAN = "Settings > Agents & sessions > Agent CLIs > Rescan";
const ADVICE = /Some Codex builds cannot start in supervised mode on Windows\..*Rescan/u;
const REFUSAL = "Tauminus could not verify supervised approvals for this Codex build on Windows.";
const PRIVATE_DETAIL = "private diagnostic from the CLI";

function refuseOnce(open: Awaited<ReturnType<typeof restored>>["open"]) {
  const requests: unknown[] = [];
  open.mockImplementationOnce(async (spec) => {
    if (spec.kind === "plain-agent") requests.push(spec.takeRequest?.());
    throw new SessionCommandError({ code: "unsupported_codex_approval", message: PRIVATE_DETAIL });
  });
  return requests;
}

async function expectCodexRefusal(view: Awaited<ReturnType<typeof restored>>["view"]) {
  const alert = view.getByRole("alert");
  await expect.element(alert.getByText("Codex did not start")).toBeVisible();
  await expect.element(alert.getByText(REFUSAL, { exact: false })).toBeVisible();
  await expect.element(alert.getByText(RESCAN, { exact: false })).toBeVisible();
  expect(view.getByText(/Could not start the shell/u).query()).toBeNull();
  expect(view.getByText(PRIVATE_DETAIL, { exact: false }).query()).toBeNull();
  return alert;
}

async function openNewTabMenu(page: Awaited<ReturnType<typeof restored>>["view"]) {
  const menu = page.getByRole("menu", { name: "New tab on This computer" });
  await page.getByRole("button", { name: "New tab", exact: true }).click();
  return menu;
}

async function expectFreshCodexRetry(
  { view, project, open, opened, store, tab, reopen }: Awaited<ReturnType<typeof restored>>,
  openMenu: typeof openNewTabMenu,
  task?: TaskWorktreeView,
) {
  const folder = task?.path ?? project.path;
  const request = {
    cli: "codex",
    args: [],
    projectId: project.id,
    folder,
    hostId: null,
    executable: null,
    ...(task && { taskCheckout: { projectId: project.id, projectPath: project.path, ...task } }),
  };
  const requests = refuseOnce(open);
  const showChoices = async (page: typeof view) => {
    const preview = vi.spyOn(app.workspace, "openPreview");
    const menu = await openMenu(page);
    const codex = menu.getByRole("menuitem", { name: "Codex", exact: true });
    await expect.element(menu.getByText(folder, { exact: true })).toBeVisible();
    await expect.element(menu).toHaveAccessibleDescription(ADVICE);
    await expect.element(codex).toHaveAccessibleDescription(ADVICE);
    await expect.element(menu.getByText(RESCAN, { exact: false })).toBeVisible();
    expect(preview).not.toHaveBeenCalled();
    expect(fakeAgents.starts).toEqual([]);
    return codex;
  };
  const first = await showChoices(view);
  expect(opened()).toEqual(["unavailable"]);
  const saves = store.saves;
  await first.click();
  const alert = await expectCodexRefusal(view);
  const guidance = task
    ? /Task worktrees.*Choose agent/u
    : /Check the project and working folder, then choose Codex again/u;
  await expect.element(alert.getByText(guidance)).toBeVisible();
  expect(terminal().spec).toMatchObject({ project: project.id, folder });
  expect(requests).toEqual([request]);
  const refusedTab = app.workspace.activeTab!.id;
  expect(refusedTab).not.toBe(tab);
  app.workspace.renameTab(refusedTab, "After launch refusal");
  await store.close();
  expect(store.saves).toBeGreaterThan(saves);
  expect(store.saved?.activeTab).toBe(refusedTab);
  const saved = store.saved?.tabs.find((item) => item.id === refusedTab);
  expect(saved?.title).toBe("After launch refusal");
  expect(saved).toMatchObject({ hostId: null, projectId: project.id, folder, kind: "agent" });
  expect(saved?.tree).toEqual({
    kind: "pane",
    launch: { kind: "unavailable", label: "Codex", reason: "notRestorable" },
  });
  expect(opened()).toEqual(["unavailable", "plain-agent"]);
  expect(fakeAgents.starts).toEqual([]);

  const restoredView = await reopen();
  expect(app.workspace.activeTab).toMatchObject({ id: refusedTab, project: project.id, folder });
  expect(restoredView.getByRole("button", { name: "Resume conversation" }).query()).toBeNull();
  const retry = await showChoices(restoredView);
  expect(opened()).toEqual(["unavailable", "plain-agent", "unavailable"]);
  await retry.click();
  await vi.waitFor(() => expect(fakeAgents.starts).toEqual([request]));
  expect(opened()).toEqual(["unavailable", "plain-agent", "unavailable", "plain-agent"]);
}

it("waits for explicit Codex reselection in the same project folder after restore", async () => {
  const state = await restored({ local: true, windows: true, retained: false });
  expect(state.opened()).toEqual(["unavailable"]);
  await expectFreshCodexRetry(state, openNewTabMenu);
});

it("waits for explicit Codex reselection in the same task worktree after restore", async () => {
  const state = await restored({ local: true, windows: true, retained: false });
  const { project } = state;
  const task = await app.projects.createWorktree(project.id, project.path, "summary");
  expect(task.path).not.toBe(project.path);
  expect(task.identity).toBeTruthy();

  const openTaskMenu = async (page: typeof state.view) => {
    const menu = await openNewTabMenu(page);
    const worktrees = menu.getByRole("menuitem", { name: "Create task worktree…" });
    await expect.element(worktrees).toBeVisible();
    await expect.element(worktrees).not.toHaveAttribute("aria-disabled", "true");
    await worktrees.click();
    const dialog = page.getByRole("dialog", { name: "Task worktrees for Reports" });
    await dialog.getByRole("button", { name: `Choose agent for ${task.branch}` }).click();
    return menu;
  };
  await expectFreshCodexRetry(state, openTaskMenu, task);
});

it("keeps the saved project, folder and thread through refusal and explicit restore", async () => {
  const savedFolder = "C:\\work\\reports\\archive";
  const { view, resume, opened, open, project, store, tab, reopen } = await restored({
    local: true,
    windows: true,
    savedFolder,
    cli: "codex",
    plainRemote: "plainAgentExited",
  });
  expect(savedFolder).not.toBe(project.path);
  expect(store.saved?.tabs[0]?.tree).toMatchObject({ launch: { reason: "plainAgentExited" } });
  const saves = store.saves;
  const requests = refuseOnce(open);
  await expect.element(resume).toHaveAccessibleDescription(ADVICE);
  await expect.element(view.getByText(ID)).toBeVisible();
  expect(opened()).toEqual(["unavailable"]);
  await resume.click();
  const alert = await expectCodexRefusal(view);
  await expect.element(alert.getByText(ID)).toBeVisible();
  expect(requests).toEqual([
    {
      hostId: null,
      cli: "codex",
      args: ["resume", ID],
      projectId: project.id,
      folder: savedFolder,
      executable: null,
    },
  ]);
  expect(app.workspace.activeTab?.id).toBe(tab);
  expect(app.workspace.paneCount).toBe(1);
  app.workspace.renameTab(tab, "After resume refusal");
  await store.close();
  expect(store.saves).toBeGreaterThan(saves);
  expect(store.saved).toMatchObject({
    activeTab: tab,
    tabs: [
      {
        id: tab,
        title: "After resume refusal",
        hostId: null,
        kind: "agent",
        projectId: project.id,
        folder: savedFolder,
        tree: {
          launch: {
            kind: "unavailable",
            reason: "plainAgent",
            conversation: { cli: "codex", hostId: null, id: ID },
          },
        },
      },
    ],
  });
  expect(opened()).toEqual(["unavailable", "plain-agent"]);
  expect(fakeAgents.starts).toEqual([]);

  const restoredView = await reopen();
  expect(app.workspace.activeTab).toMatchObject({
    id: tab,
    project: project.id,
    folder: savedFolder,
  });
  expect(terminal().lostConversation).toEqual({ cli: "codex", hostId: null, id: ID });
  const action = restoredView.getByRole("button", { name: "Resume conversation" });
  await expect.element(action).toHaveAccessibleDescription(ADVICE);
  await expect.element(restoredView.getByText(ID)).toBeVisible();
  expect(opened()).toEqual(["unavailable", "plain-agent", "unavailable"]);
  expect(fakeAgents.starts).toEqual([]);
  await action.click();
  await vi.waitFor(() => expect(fakeAgents.starts).toEqual(requests));
  expect(opened()).toEqual(["unavailable", "plain-agent", "unavailable", "plain-agent"]);
});

it("leaves an ordinary refusal with similar text on the existing shell path", async () => {
  const { view, resume, open, opened } = await restored({
    local: true,
    windows: true,
    cli: "codex",
  });
  const message = "No verified supervised approval policy for Codex";
  open.mockRejectedValueOnce(new SessionCommandError({ code: "launch_failed", message }));
  await resume.click();
  await vi.waitFor(() => expect(screenText()).toContain(message));
  expect(view.getByText(REFUSAL, { exact: false }).query()).toBeNull();
  expect(opened()).toEqual(["unavailable", "plain-agent", "local"]);
});

it("does not display arbitrary saved text as a thread ID", async () => {
  const { view, resume, opened } = await restored({
    local: true,
    windows: true,
    cli: "codex",
    id: PRIVATE_DETAIL,
  });
  await expect.element(resume).toHaveAccessibleDescription(ADVICE);
  expect(view.getByText(PRIVATE_DETAIL, { exact: false }).query()).toBeNull();
  expect(opened()).toEqual(["unavailable"]);
  expect(fakeAgents.starts).toEqual([]);
});

it("explains a non-restorable local Codex pane without offering a connection retry", async () => {
  const { view, resume, opened } = await restored({ local: true, cli: "codex", retained: false });
  await expect
    .element(view.getByText("This pane cannot be restored. Choose New tab to start a new session."))
    .toBeVisible();
  expect(view.getByText("Could not connect to Codex").query()).toBeNull();
  expect(view.getByText(/server or a proxy/i).query()).toBeNull();
  expect(view.getByRole("button", { name: "Try again" }).query()).toBeNull();
  expect(resume.query()).toBeNull();
  await expect.element(view.getByRole("button", { name: "New tab", exact: true })).toBeEnabled();
  expect(opened()).toEqual(["unavailable"]);
  expect(fakeAgents.starts).toEqual([]);
});

it("reattaches only the saved runtime on restore, then sends Claude's argv to a plain agent on click", async () => {
  const { resume, opened, host, project, tab } = await restored();
  await expect.element(resume).toBeEnabled();
  expect(opened()).toEqual(["runtime"]);
  expect(fakeAgents.starts).toEqual([]);
  // A newly discovered row sharing the old runtime key cannot supply the
  // reference for a pane whose saved attachment already failed.
  const saved = terminal().spec;
  if (saved.kind !== "runtime") throw new Error("Expected the saved runtime");
  const replacement = { hostId: saved.hostId, ...saved.key };
  fakeAgents.restore(replacement, "codex");
  fakeAgents.report(replacement, { conversation: "replacement-conversation" });
  await resume.click();
  await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("running"));
  expect(fakeAgents.starts).toEqual([
    {
      cli: "claude-code",
      args: ["--resume", ID],
      projectId: project.id,
      hostId: host,
      folder: FOLDER,
      executable: null,
    },
  ]);
  expect(opened()).toEqual(["runtime", "plain-agent"]);
  expect(app.workspace.activeTab!.id).toBe(tab);
  expect(app.workspace.paneCount).toBe(1);
});

it("keeps the resumed CLI usable when chat cannot verify its conversation and retries in the same pane", async () => {
  const generation = "resumed-chat";
  const chat = {
    state: vi.fn<AgentChatClient["state"]>().mockResolvedValue({ available: true, reason: null }),
    open: vi
      .fn<AgentChatClient["open"]>()
      .mockRejectedValueOnce(new Error("No resumable transcript.")),
    send: vi.fn<AgentChatClient["send"]>().mockResolvedValue(undefined),
    close: vi.fn<AgentChatClient["close"]>().mockResolvedValue(undefined),
  };
  const { view, resume, project, exitAgent } = await restored({ local: true, chat });
  await resume.click();
  await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("running"));
  const original = terminal();
  const spec = original.spec;
  if (spec.kind !== "plain-agent" || !spec.key) throw new Error("Expected a resumed local agent");
  expect(fakeAgents.starts).toEqual([
    {
      cli: "claude-code",
      args: ["--resume", ID],
      projectId: project.id,
      hostId: null,
      folder: FOLDER,
      executable: null,
    },
  ]);
  await view.getByRole("button", { name: "Chat", exact: true }).click();
  await expect.element(view.getByText("No resumable transcript.")).toBeVisible();
  expect(terminal()).toBe(original);
  original.terminal.input("echo raw-still-usable\r", true);
  await vi.waitFor(() => expect(screenText()).toMatch(/(?:^|\n)raw-still-usable(?:\n|$)/u));

  chat.open.mockImplementationOnce(async (_key, receive) => {
    exitAgent(0);
    receive({ generation, kind: "assistant", text: "Resumed conversation ready." });
    return { generation, conversation: ID, cli: "claude-code", history: null };
  });
  await view.getByRole("button", { name: "Retry chat" }).click();
  const region = view.getByRole("region", { name: "Agent chat" });
  await expect.element(region.getByText("Resumed conversation ready.")).toBeVisible();
  await region.getByRole("textbox", { name: "Message" }).fill("continue");
  await region.getByRole("button", { name: "Send", exact: true }).click();
  await vi.waitFor(() =>
    expect(chat.send).toHaveBeenCalledExactlyOnceWith(
      { key: spec.key, generation },
      "continue",
      null,
    ),
  );
  expect(chat.open.mock.calls.map(([key]) => key)).toEqual([spec.key, spec.key]);
  expect(fakeAgents.starts).toHaveLength(1);
});

it("retains the conversation from a live plain SSH pane after the row disappears and saves the confirmed exit", async () => {
  const { resume, store, host, project } = await restored({ retained: false });
  expect(
    app.tabs.openPlainAgent(
      {
        cli: "claude-code",
        hostId: host,
        projectId: project.id,
        folder: FOLDER,
        executable: null,
        args: [],
      },
      "Claude Code",
      "Work",
    ).ok,
  ).toBe(true);
  await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("running"));
  const spec = terminal().spec;
  if (spec.kind !== "plain-agent" || !spec.key)
    throw new Error("Expected the opened plain agent key");
  fakeAgents.report(spec.key, { conversation: ID });
  await expect.element(resume).not.toBeInTheDocument();
  terminal().terminal.input("exit 0\r", true);
  await expect.element(resume).toBeEnabled();
  expect(fakeAgents.rows().some((row) => row.key.instance === spec.key?.instance)).toBe(false);
  await store.close();
  const tree = store.saved?.tabs.find((tab) => tab.id === app.workspace.activeTab?.id)?.tree;
  expect(tree).toMatchObject({
    kind: "pane",
    launch: {
      kind: "unavailable",
      reason: "plainAgentExited",
      conversation: { cli: "claude-code", id: ID, hostId: host },
    },
  });
});

it.each(["plainAgent", "plainAgentExited"] as const)(
  "restores a remote plain agent with its recorded exit evidence (%s)",
  async (plainRemote) => {
    const { resume } = await restored({ plainRemote });
    await vi.waitFor(() =>
      expect(resume.query() !== null).toBe(plainRemote === "plainAgentExited"),
    );
    expect(fakeAgents.starts).toEqual([]);
  },
);

it("retains the native conversation when a plain agent exits before its open reply", async () => {
  const { resume, host, project } = await restored({ retained: false, earlyExit: true });
  app.tabs.openPlainAgent(
    {
      cli: "claude-code",
      hostId: host,
      projectId: project.id,
      folder: FOLDER,
      executable: null,
      args: [],
    },
    "Claude Code",
    "Work",
  );
  await expect.element(resume).toBeEnabled();
  expect(terminal().lostConversation).toEqual({ cli: "claude-code", hostId: host, id: ID });
  expect(fakeAgents.starts).toHaveLength(1);
});

it("keeps an invalid Claude reference inert until clicked, then displays the cause in the project shell", async () => {
  const { resume, project } = await restored({ local: true, id: "old-conversation" });
  await resume.click();
  await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("running"));
  expect(terminal().spec).toMatchObject({ kind: "local", project: project.id, folder: FOLDER });
  await vi.waitFor(() => expect(screenText()).toContain("not a UUID"));
  expect(fakeAgents.starts).toEqual([]);
});

it("restores a local Codex conversation inertly and opens its project shell when the resume command fails during startup", async () => {
  const { resume, opened, project, tab, exitAgent } = await restored({ local: true, cli: "codex" });
  await expect.element(resume).not.toHaveAccessibleDescription(ADVICE);
  await expect.element(resume).toBeEnabled();
  expect(fakeAgents.starts).toEqual([]);
  await resume.click();
  await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("running"));
  expect(fakeAgents.starts).toEqual([
    {
      cli: "codex",
      args: ["resume", ID],
      projectId: project.id,
      hostId: null,
      folder: FOLDER,
      executable: null,
    },
  ]);
  exitAgent(23);
  await vi.waitFor(() =>
    expect(terminal().spec).toMatchObject({ kind: "local", project: project.id }),
  );
  await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("running"));
  await vi.waitFor(() => expect(screenText()).toMatch(/resume conversation failed[\s\S]*23/iu));
  expect(app.workspace.activeTab!.id).toBe(tab);
  expect(app.workspace.paneCount).toBe(1);
  expect(opened().slice(-2)).toEqual(["plain-agent", "local"]);
});

it.each(["typed input", "agent prompt"] as const)(
  "keeps the transcript and resume action after an established agent crashes (%s)",
  async (ready) => {
    const { resume, opened, store, exitAgent } = await restored({ local: true, cli: "codex" });
    await resume.click();
    await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("running"));
    const original = terminal();
    const spec = original.spec;
    if (spec.kind !== "plain-agent" || !spec.key) throw new Error("Expected the resumed agent key");
    if (ready === "typed input") {
      fakeAgents.report(spec.key, { source: "process", activity: "unknown" });
      await vi.waitUntil(() => original.outputSeen > 0);
      original.terminal.input("ask Continue?\r", true);
      await vi.waitUntil(() => screenText().includes("Continue?"));
      original.terminal.input("retained-transcript\r", true);
      await vi.waitUntil(() => screenText().includes("answer: retained-transcript"));
    } else {
      fakeAgents.report(spec.key, { source: "screen", activity: "idle" });
    }
    const beforeExit = screenText();
    exitAgent(23);
    await expect.element(resume).toBeEnabled();
    expect(terminal()).toBe(original);
    expect(screenText()).toBe(beforeExit);
    expect(opened().at(-1)).toBe("plain-agent");
    await store.close();
    expect(store.saved?.tabs[0]?.tree).toMatchObject({
      launch: { reason: "plainAgentExited", conversation: { cli: "codex", id: ID, hostId: null } },
    });
  },
);

it("sleeps a finished agent off screen and resumes its conversation when shown", async () => {
  const { resume, tab, opened } = await restored({ local: true, cli: "codex", sleepAfter: "15" });
  await resume.click();
  await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("running"));
  const agent = terminal();
  const spec = agent.spec;
  if (spec.kind !== "plain-agent" || !spec.key) throw new Error("Expected the resumed agent key");
  const key = spec.key;
  fakeAgents.report(key, { source: "hook", activity: "idle", result: "completed" });
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
  try {
    // On screen it stays awake, however long it is quiet.
    await minutes(16);
    expect(agent.getStatus().kind).toBe("running");
    // Off screen while it waits for input, it stays awake.
    fakeAgents.report(key, { activity: "needsInput", result: null });
    app.workspace.deactivate();
    await minutes(16);
    expect(agent.watched).toBe(false);
    expect(agent.getStatus().kind).toBe("running");
    // Finished and off screen: the interval counts from the last change.
    fakeAgents.report(key, { activity: "idle", result: "completed" });
    await minutes(14);
    expect(agent.getStatus().kind).toBe("running");
    await minutes(2);
    await vi.waitFor(() => expect(agent.getStatus().kind).toBe("exited"));
    expect(agent.sleeping).toBe(true);
    expect(agent.lostConversation).toEqual({ cli: "codex", id: ID, hostId: null });
  } finally {
    vi.useRealTimers();
  }
  expect(opened()).toEqual(["unavailable", "plain-agent"]);
  // Opening the tab resumes the same conversation in the same place.
  app.workspace.activateTab(tab);
  await vi.waitFor(() => expect(terminal()).not.toBe(agent));
  await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("running"));
  expect(terminal().spec).toMatchObject({
    kind: "plain-agent",
    conversation: { cli: "codex", id: ID, hostId: null },
  });
  expect(opened()).toEqual(["unavailable", "plain-agent", "plain-agent"]);
  expect(fakeAgents.starts.map((start) => start.args)).toEqual([
    ["resume", ID],
    ["resume", ID],
  ]);
  expect(app.workspace.activeTab?.id).toBe(tab);
  expect(app.workspace.paneCount).toBe(1);
});

it("keeps every agent awake while agent sleep is off", async () => {
  const { resume } = await restored({ local: true, cli: "codex" });
  await resume.click();
  await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("running"));
  const agent = terminal();
  const spec = agent.spec;
  if (spec.kind !== "plain-agent" || !spec.key) throw new Error("Expected the resumed agent key");
  fakeAgents.report(spec.key, { source: "hook", activity: "idle", result: "completed" });
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout", "Date"] });
  try {
    app.workspace.deactivate();
    await vi.advanceTimersByTimeAsync(61 * 60_000);
    expect(agent.watched).toBe(false);
    expect(agent.getStatus().kind).toBe("running");
    expect(agent.sleeping).toBe(false);
  } finally {
    vi.useRealTimers();
  }
});

it.each(["codex", "claude-code"] as const)(
  "retains an explicit %s rejection that arrives after a banner and typed input",
  async (cli) => {
    const { resume, opened, project, printAgent, exitAgent } = await restored({ cli });
    await resume.click();
    await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("running"));
    printAgent("\r\nWelcome to the project host\r\n");
    await vi.waitFor(() => expect(screenText()).toContain("Welcome to the project host"));
    terminal().terminal.input("hello", true);
    const prefix =
      cli === "codex"
        ? "No saved session found with ID "
        : "No conversation found with session ID: ";
    printAgent("\r\n" + prefix.slice(0, 7));
    printAgent(prefix.slice(7) + ID + "\r\n");
    exitAgent(1);
    await vi.waitFor(() =>
      expect(terminal().spec).toMatchObject({ kind: "host", project: project.id, folder: FOLDER }),
    );
    await vi.waitFor(() => expect(screenText()).toContain(prefix + ID));
    expect(opened()).toEqual(["runtime", "plain-agent", "host"]);
    terminal().terminal.input("echo usable-again\r", true);
    await vi.waitFor(() => expect(screenText()).toMatch(/(?:^|\n)usable-again(?:\n|$)/u));
  },
);

it("shows the rejected launch reason in a usable plain shell in the same remote project", async () => {
  let release!: () => void;
  const launchGate = new Promise<void>((resolve) => {
    release = resolve;
  });
  const { resume, opened, host, project, tab } = await restored({ reject: true, launchGate });
  await resume.click();
  await vi.waitFor(() => expect(opened()).toEqual(["runtime", "plain-agent"]));
  expect(terminal().getStatus().kind).toBe("starting");
  terminal().terminal.input("typed-before-start\r", true);
  release();
  await vi.waitFor(() =>
    expect(terminal().spec).toMatchObject({
      kind: "host",
      hostId: host,
      project: project.id,
      folder: FOLDER,
    }),
  );
  await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("running"));
  await vi.waitFor(() => expect(screenText()).toContain(MISSING_CLI));
  expect(screenText()).not.toContain("typed-before-start");
  terminal().terminal.input("echo fallback-usable\r", true);
  await vi.waitFor(() => expect(screenText()).toMatch(/(?:^|\n)fallback-usable(?:\n|$)/u));
  expect(opened()).toEqual(["runtime", "plain-agent", "host"]);
  expect(app.workspace.activeTab!.id).toBe(tab);
  expect(app.workspace.paneCount).toBe(1);
});

it.each([
  { transient: true, retained: true },
  { transient: false, retained: false },
])(
  "keeps resume unavailable when the read failed or there is no conversation ($transient, $retained)",
  async (options) => {
    const { resume, opened } = await restored(options);
    await expect.element(resume).not.toBeInTheDocument();
    expect(opened()).toEqual(["runtime"]);
    expect(fakeAgents.starts).toEqual([]);
  },
);
