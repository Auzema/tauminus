// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { render } from "vitest-browser-react";
import { Root } from "./Root.tsx";
import { Workbench } from "@/app/workbench.ts";
import { fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeRuntimeClient, fakeRuntimeControls } from "@/ipc/fake-runtime.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import type { AgentChatClient } from "@/ipc/agent-chat.ts";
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

function screenText() {
  const buffer = terminal().terminal.buffer.active;
  return Array.from({ length: buffer.length }, (_, i) => {
    const line = buffer.getLine(i)!;
    return (line.isWrapped ? "" : "\n") + line.translateToString(true);
  }).join("");
}

async function restored({
  local = false,
  cli = "claude-code",
  reject = false,
  transient = false,
  retained = true,
  earlyExit = false,
  launchGate,
  plainRemote,
  chat,
  id: conversationId = ID,
}: {
  local?: boolean;
  cli?: "claude-code" | "codex";
  reject?: boolean;
  transient?: boolean;
  retained?: boolean;
  earlyExit?: boolean;
  launchGate?: Promise<void>;
  plainRemote?: "plainAgent" | "plainAgentExited";
  chat?: AgentChatClient;
  id?: string;
} = {}) {
  const hosts = fakeHosts();
  const { id } = (await hosts.saveHost({ label: "Work", address: "reconnect.test" })).hosts[0]!;
  const host = local ? null : id;
  const projects = fakeProjects({
    home: "/home/me",
    folders: [{ host, path: FOLDER }],
    hosts: () => [id],
  });
  const { added: project } = await projects.add({ host, name: "Reports", path: FOLDER });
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
  app = new Workbench({
    sessions: { ...sessions, open },
    ...(chat ? { chat } : {}),
    agentSessions: fakeAgents,
    hosts,
    projects,
    runtime: fakeRuntimeClient,
    defaultRuntime: () => "tmux",
    vault: fakeVault(),
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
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
  await app.hosts.load();
  await app.projects.load();
  await app.savedWorkspaces.restoreWorkspace(store);
  const view = await render(<Root shell={app} />);
  await vi.waitFor(() => expect(terminal().getStatus().kind).toBe("failed"));
  const tab = app.workspace.activeTab!.id;
  return {
    view,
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
    return { generation, conversation: ID };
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
