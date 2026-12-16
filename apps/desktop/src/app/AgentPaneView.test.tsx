// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { afterEach, expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";
import { fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeWorkspace } from "@/ipc/fake-workspace.ts";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import { SessionCommandError, type SessionClient, type TerminalSession } from "@/ipc/sessions.ts";
import type { AgentChatClient } from "@/ipc/agent-chat.ts";
import { plainAgentSpec } from "./agent-conversation.ts";
import { ProjectDialog } from "@/features/hosts/ProjectDialog.tsx";
import { workspaceSpecOf } from "@/features/workspace/persist.ts";
import { Workbench } from "./workbench.ts";
import { Root } from "./Root.tsx";

const thread = {
  cli: "claude-code" as const,
  id: "6f88d1da-30fc-498d-a6c1-0854d6fb0d05",
  hostId: null,
};
const path = "/work/chat-project";
const moved = "/work/other-project";
let workbench: Workbench | undefined;
afterEach(async () => {
  workbench?.dispose();
  workbench = undefined;
  await vi.waitFor(() => {
    if (fakeAgents.rows().length) throw new Error("The fixture's raw session is still closing.");
  });
  fakeAgents.reset();
  await page.viewport(1280, 720);
});

async function fixture(reason?: string, retryable = false) {
  const projects = fakeProjects({
    home: "/home/owner",
    folders: [
      { host: null, path },
      { host: null, path: moved },
    ],
  });
  const { added: project } = await projects.add({ host: null, name: "Conversation project", path });
  const base = fakeSessionsOver(projects);
  const rawWrites: string[] = [];
  const writeReply = vi.fn<(data: string) => Promise<void>>(async () => {});
  let rawSession: TerminalSession | undefined;
  let resumes = 0;
  const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
    const result =
      spec.kind === "plain-agent" && spec.fromChat
        ? Object.assign(await base.open({ kind: "local", project: project.id }, size, events), {
            agentKey: { ...spec.fromChat.key, instance: `plain:resumed-${++resumes}` },
            conversation: spec.conversation ?? thread,
          })
        : await base.open(spec, size, events);
    if (spec.kind === "plain-agent" && !spec.fromChat) {
      rawSession = result;
      rawSession.writeReply = writeReply;
    }
    const write = result.write.bind(result);
    result.write = (text) => {
      rawWrites.push(text);
      return write(text);
    };
    return result;
  });
  let finish!: () => void;
  const opening = new Promise<void>((resolve) => {
    finish = resolve;
  });
  const chatOpen = vi.fn<AgentChatClient["open"]>(async (_key, receive) => {
    await opening;
    await rawSession?.close();
    receive({
      generation: "receiver-a",
      kind: "assistant",
      text: "Reply from the structured process.",
    });
    return { generation: "receiver-a", conversation: thread.id, cli: "claude-code", history: null };
  });
  const send = vi.fn<AgentChatClient["send"]>().mockResolvedValue(undefined);
  const state = vi
    .fn<AgentChatClient["state"]>()
    .mockResolvedValue({ available: !reason, reason: reason ?? null, retryable });
  const close = vi.fn<AgentChatClient["close"]>().mockResolvedValue(undefined);
  const app = new Workbench({
    sessions: { ...base, open },
    projects,
    hosts: fakeHosts(),
    vault: fakeVault(),
    agentSessions: fakeAgents,
    chat: {
      open: chatOpen,
      state,
      send,
      close,
    },
    userAgent: "test",
    storage: localStorage,
    root: document.documentElement,
    clipboard: undefined,
  });
  workbench = app;
  await app.projects.load();
  const spec = plainAgentSpec(
    {
      cli: thread.cli,
      args: [],
      folder: path,
      hostId: null,
      projectId: project.id,
      executable: null,
    },
    "Claude Code",
    "This computer",
    thread,
  );
  app.workspace.newTab({ host: null, project: project.id, kind: "agent" }, spec);
  const view = await render(<Root shell={app} />);
  const pane = app.workspace.activeTab!.focused;
  await vi.waitFor(() => expect(app.workspace.terminal(pane)?.getStatus().kind).toBe("running"));
  const controller = app.workspace.terminal(pane)!;
  const agent = controller.spec;
  if (agent.kind !== "plain-agent" || !agent.key) throw new Error("Missing opened agent session");
  const key = agent.key;
  return {
    app,
    view,
    chatOpen,
    send,
    close,
    open,
    finish,
    rawWrites,
    writeReply,
    projects,
    key,
    pane,
    project,
    state,
    exitOriginal: () => rawSession!.close(),
  };
}

it("opens an ordinary project shell beside a plain agent without replaying its launch", async () => {
  await page.viewport(1440, 900);
  const f = await fixture();
  expect(f.app.tabs.splitPane("row").ok).toBe(true);
  const sibling = f.app.workspace.terminal(f.app.workspace.activeTab!.focused)!;
  expect(sibling.spec).toMatchObject({ kind: "local", project: f.project.id, folder: path });
  await vi.waitFor(() => expect(sibling.getStatus().kind).toBe("running"));
  expect(f.open.mock.calls.filter(([spec]) => spec.kind === "plain-agent")).toHaveLength(1);
  await expect.element(page.getByRole("button", { name: "Chat", exact: true })).toBeEnabled();
});

it("opens Chat on the first pointer click from a sibling on first launch", async () => {
  await page.viewport(1440, 900);
  const f = await fixture();
  f.finish();
  expect(f.app.workspace.split("row", { kind: "local", project: f.project.id }).ok).toBe(true);
  const sibling = f.app.workspace.terminal(f.app.workspace.activeTab!.focused)!;
  await vi.waitFor(() => expect(sibling.getStatus().kind).toBe("running"));
  f.app.start.setFirstLaunch(true);
  const choice = page.getByRole("button", { name: "Chat", exact: true });
  await expect.element(choice).toBeEnabled();
  await choice.click();
  await vi.waitFor(() => expect(f.chatOpen).toHaveBeenCalledOnce());
  await expect.element(page.getByRole("textbox", { name: "Message" })).toBeEnabled();
  expect(f.app.workspace.activeTab!.focused).toBe(f.pane);
  expect(sibling.getStatus().kind).toBe("running");
});

it.each([
  ["error", "before"],
  ["error", "after"],
  ["turnError", "before"],
  ["turnError", "after"],
] as const)("retains the receiver's %s arriving %s Raw opens", async (kind, ordering) => {
  const f = await fixture();
  f.finish();
  await f.view.getByRole("button", { name: "Chat", exact: true }).click();
  await expect.element(f.view.getByText("Reply from the structured process.")).toBeVisible();
  const controller = f.app.workspace.terminal(f.pane)!;
  const resume = controller.resumeFromChat.bind(controller);
  let release!: () => void;
  const waiting = new Promise<void>((r) => {
    release = r;
  });
  const handoff = vi.spyOn(controller, "resumeFromChat").mockImplementationOnce(async (...args) => {
    await waiting;
    return resume(...args);
  });
  const receive = f.chatOpen.mock.calls[0]![1];
  f.app.chat.draft(f.pane, "accepted");
  await f.app.chat.submit(f.pane, "accepted");
  await f.view.getByRole("button", { name: "Raw CLI", exact: true }).click();
  await vi.waitFor(() => expect(handoff).toHaveBeenCalledOnce());
  const failure = "Claude Code did not finish the turn before the deadline.";
  if (ordering === "after") {
    release();
    await vi.waitUntil(() => f.app.chat.snapshot(f.pane)?.view === "cli");
  }
  receive({ generation: "receiver-a", kind, text: failure });
  receive({ generation: "receiver-a", kind: "closed", text: "" });
  if (ordering === "before") release();
  await vi.waitFor(() => expect(f.app.chat.snapshot(f.pane)?.view).toBe("cli"));
  await expect.element(f.view.getByRole("alert")).toHaveTextContent(failure);
  await f.view.getByRole("button", { name: "Chat", exact: true }).click();
  await expect.element(f.view.getByText(failure, { exact: true })).toBeVisible();
  expect(
    f.app.chat.snapshot(f.pane)?.events.filter((event) => event.text === failure),
  ).toHaveLength(1);
  receive({ generation: "receiver-a", kind, text: "late from the old receiver" });
  expect(
    f.app.chat.snapshot(f.pane)?.events.some((e) => e.text === "late from the old receiver"),
  ).toBe(false);
});

it("keeps Find in terminal out of a pane while it shows Chat", async () => {
  const f = await fixture();
  f.finish();
  await f.view.getByRole("button", { name: "Chat", exact: true }).click();
  await expect.element(f.view.getByText("Reply from the structured process.")).toBeVisible();
  const controller = f.app.workspace.terminal(f.pane)!;
  expect(f.app.workspace.activeTab?.focused).toBe(f.pane);
  expect(f.app.commands.run("terminal.find")).toEqual({
    status: "unavailable",
    reason: "This pane shows Chat",
  });
  expect(controller.find.state.open).toBe(false);
  await f.view.getByRole("button", { name: "Raw CLI", exact: true }).click();
  await vi.waitUntil(
    () => f.app.chat.snapshot(f.pane)?.view === "cli" && controller.terminal.textarea?.isConnected,
  );
  // The returned terminal opens without a find bar to take its keys.
  expect(controller.find.state.open).toBe(false);
  expect(f.app.commands.unavailableReason("terminal.find")).toBeUndefined();
});

async function refuseRawDuringReply(kind: "turnError" | "error", ordering: "before" | "after") {
  const f = await fixture();
  f.finish();
  await f.view.getByRole("button", { name: "Chat", exact: true }).click();
  const chat = f.view.getByRole("region", { name: "Agent chat" });
  const message = chat.getByRole("textbox", { name: "Message" });
  const send = chat.getByRole("button", { name: "Send", exact: true });
  await message.fill("first");
  await send.click();
  await expect.element(message).toHaveValue("");

  const receiver = { key: f.key, generation: "receiver-a" };
  const receive = f.chatOpen.mock.calls[0]![1];
  const failure =
    kind === "error"
      ? "Claude Code did not finish the turn before the deadline."
      : "Claude Code accepted the message but could not complete its reply.";
  const capacity = new SessionCommandError({
    code: "limit_reached",
    message: "cannot open more than 64 sessions",
    class: null,
  });
  let refuse!: () => void;
  f.open.mockReturnValueOnce(
    new Promise((_resolve, reject) => {
      refuse = () => reject(capacity);
    }),
  );
  const raw = f.view.getByRole("button", { name: "Raw CLI", exact: true });
  await raw.click();
  await vi.waitFor(() => expect(f.open.mock.lastCall?.[0]).toMatchObject({ fromChat: receiver }));
  if (ordering === "before") receive({ generation: receiver.generation, kind, text: failure });
  refuse();
  await expect.element(chat.getByRole("alert")).toHaveTextContent(capacity.message);
  if (ordering === "after") receive({ generation: receiver.generation, kind, text: failure });
  await expect.element(chat.getByRole("log").getByText(failure, { exact: true })).toBeVisible();

  await message.fill("second");
  return { f, receiver, chat, send, raw, message, failure };
}

it.each(["before", "after"] as const)(
  "sends again when a turn fails %s Raw refuses a full terminal table",
  async (ordering) => {
    const { f, receiver, chat, send, raw, message } = await refuseRawDuringReply(
      "turnError",
      ordering,
    );
    await expect.element(send).not.toHaveAttribute("aria-disabled", "true");
    await send.click();
    await expect.element(message).toHaveValue("");
    expect(f.send.mock.calls).toEqual([
      [receiver, "first", null],
      [receiver, "second", null],
    ]);
    expect(f.chatOpen).toHaveBeenCalledOnce();
    expect(f.close).not.toHaveBeenCalled();
    await raw.click();
    await expect.element(chat).not.toBeInTheDocument();
    await expect.element(f.view.getByRole("alert")).not.toBeInTheDocument();
  },
);

it("keeps a genuinely failed receiver disabled when Raw refuses a full terminal table", async () => {
  const { f, receiver, chat, send, failure } = await refuseRawDuringReply("error", "before");
  await expect.element(send).toHaveAttribute("aria-disabled", "true");
  expect(f.send).toHaveBeenCalledExactlyOnceWith(receiver, "first", null);
  await chat.getByRole("button", { name: "Return to raw CLI" }).click();
  await expect.element(chat).not.toBeInTheDocument();
  await expect.element(f.view.getByRole("alert")).toHaveTextContent(failure);
});

it("recovers a failed receiver into Raw without trying Chat before the replacement has a completed turn", async () => {
  const f = await fixture();
  f.finish();
  await f.view.getByRole("button", { name: "Chat", exact: true }).click();
  await expect.element(f.view.getByText("Reply from the structured process.")).toBeVisible();
  const receive = f.chatOpen.mock.calls[0]![1];
  receive({ generation: "receiver-a", kind: "closed", text: "The receiver stopped." });
  f.chatOpen.mockRejectedValue(new Error("Complete a turn in the raw CLI before opening Chat."));
  const recovery = f.view.getByRole("button", { name: "Return to raw CLI" });
  await expect.element(f.view.getByText(/complete a turn before opening Chat again/)).toBeVisible();
  await recovery.click();
  await vi.waitFor(() =>
    expect(f.app.chat.snapshot(f.pane)).toMatchObject({ view: "cli", status: "ready" }),
  );
  expect(f.chatOpen).toHaveBeenCalledTimes(1);
  expect(
    f.open.mock.calls.filter(([spec]) => spec.kind === "plain-agent" && spec.fromChat),
  ).toHaveLength(1);
});

it("routes the phone composer to chat only after choosing it and restores raw input for the same agent", async () => {
  await page.viewport(390, 844);
  const f = await fixture();
  const raw = page.getByRole("textbox", { name: "Command", exact: true });
  const chooseChat = page.getByRole("button", { name: "Chat", exact: true });
  await expect.element(raw).toBeVisible();
  await expect.element(chooseChat).toBeEnabled();
  expect(f.chatOpen).not.toHaveBeenCalled();
  await chooseChat.click();
  await vi.waitFor(() => expect(f.chatOpen).toHaveBeenCalledOnce());
  await expect.element(raw).not.toBeInTheDocument();
  await expect.element(page.getByText("Waiting for the agent…")).toBeVisible();
  f.finish();
  await expect.element(page.getByText("Reply from the structured process.")).toBeVisible();
  const chat = page.getByRole("region", { name: "Agent chat" });
  await chat.getByRole("textbox", { name: "Message" }).fill("private chat reply");
  await chat.getByRole("button", { name: "Send", exact: true }).click();
  await vi.waitFor(() =>
    expect(f.send).toHaveBeenCalledExactlyOnceWith(
      { key: f.key, generation: "receiver-a" },
      "private chat reply",
      null,
    ),
  );
  await expect.element(chat.getByRole("textbox", { name: "Message" })).toHaveValue("");
  expect(f.rawWrites.join("")).not.toContain("private chat reply");
  await page.getByRole("button", { name: "Raw CLI", exact: true }).click();
  await expect.element(raw).toBeVisible();
  await expect.element(chat).not.toBeInTheDocument();
  expect(
    f.open.mock.calls
      .filter(([spec]) => spec.kind === "plain-agent" && spec.fromChat)
      .map(([spec]) => spec.kind === "plain-agent" && spec.fromChat),
  ).toEqual([{ key: f.key, generation: "receiver-a" }]);
});

it("keeps the recovered Claude CLI usable and explains when to choose Chat again", async () => {
  await page.viewport(390, 844);
  const f = await fixture();
  f.finish();
  const chat = page.getByRole("button", { name: "Chat", exact: true });
  await chat.click();
  await expect.element(page.getByText("Reply from the structured process.")).toBeVisible();
  f.chatOpen.mock.calls[0]![1]({ generation: "receiver-a", kind: "closed", text: "" });
  await page.getByRole("button", { name: "Retry connection" }).click();

  const raw = page.getByRole("textbox", { name: "Command", exact: true });
  await expect.element(raw).toBeEnabled();
  await expect
    .element(
      page.getByText("Send a message in the raw CLI. When Claude finishes its reply, choose Chat."),
    )
    .toBeVisible();
  await raw.fill("Continue the review");
  await page.getByRole("button", { name: "Send", exact: true }).click();
  await vi.waitFor(() => expect(f.rawWrites.join("")).toContain("Continue the review"));
  expect(f.chatOpen).toHaveBeenCalledOnce();
  await expect.element(chat).toBeEnabled();
});

it("rechecks a saved route without replacing the raw pane", async () => {
  const f = await fixture("Open a saved OpenCode conversation.", true);
  const original = f.app.workspace.terminal(f.pane);
  const retry = page.getByRole("button", { name: "Check chat availability" });
  await expect.element(retry).toBeVisible();
  f.state.mockResolvedValue({ available: true, reason: null });
  await retry.click();
  await expect.element(retry).not.toBeInTheDocument();
  await expect.element(page.getByRole("button", { name: "Chat", exact: true })).toBeEnabled();
  expect(f.app.workspace.terminal(f.pane)).toBe(original);
  expect(f.chatOpen).not.toHaveBeenCalled();
});

it("shows the adapter's CLI-only reason without starting structured mode or affecting ordinary shells", async () => {
  const f = await fixture("This agent cannot resume structured conversations.");
  await expect
    .element(page.getByText("CLI only. This agent cannot resume structured conversations."))
    .toBeVisible();
  expect(f.chatOpen).not.toHaveBeenCalled();
  f.app.workspace.newTab(
    { host: null, project: f.project.id, kind: "terminal" },
    { kind: "local", project: f.project.id },
  );
  await expect.element(page.getByRole("group", { name: "Agent view" })).not.toBeInTheDocument();
  expect(f.chatOpen).not.toHaveBeenCalled();
});

it("offers a specific CLI-only reason for the known runtime agent and leaves other runtime panes alone", async () => {
  const f = await fixture();
  const key = { hostId: "remote-fixture", instance: "tmux:fixture", runtimeId: "$17" };
  f.app.workspace.newTab(
    { host: key.hostId, project: f.project.id, kind: "terminal" },
    {
      kind: "runtime",
      hostId: key.hostId,
      label: "Build server",
      key: { instance: key.instance, runtimeId: key.runtimeId },
      witness: 123,
      detached: true,
    },
  );
  const group = page.getByRole("group", { name: "Agent view" });
  await expect.element(group).not.toBeInTheDocument();
  try {
    fakeAgents.restore(key, "codex");
    await expect.element(group.getByText(/CLI only.*previous agent process stopped/)).toBeVisible();
    await expect
      .element(group.getByRole("button", { name: "Chat", exact: true }))
      .toHaveAttribute("aria-disabled", "true");
    expect(f.chatOpen).not.toHaveBeenCalled();
  } finally {
    fakeAgents.remove(key);
  }
});

it("keeps the chat receiver and draft when switching named workspaces, then closes it with its pane", async () => {
  const f = await fixture();
  f.finish();
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  const composer = page.getByRole("textbox", { name: "Message", exact: true });
  await composer.fill("unfinished reply");
  const workspace = f.app.workspace;
  workspace.leaveLayout((controller) => controller.keepsProcessOnSwitch);
  const original = f.open.mock.calls.find(
    ([spec]) => spec.kind === "plain-agent" && !spec.fromChat,
  );
  expect(original).toBeDefined();
  original![2].onExit(0, false);
  expect(workspace.getRetainedTerminals().map((entry) => entry.paneId)).toContain(f.pane);
  expect(f.close).not.toHaveBeenCalled();
  workspace.returnRetained(f.pane);
  await expect.element(composer).toHaveValue("unfinished reply");
  expect(f.chatOpen).toHaveBeenCalledOnce();
  workspace.closeTab(workspace.activeTab!.id);
  await vi.waitFor(() =>
    expect(f.close).toHaveBeenCalledExactlyOnceWith({ key: f.key, generation: "receiver-a" }),
  );
});

it("shows an acknowledged turn failure and sends the next message on the same receiver", async () => {
  const f = await fixture();
  f.finish();
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  const chat = page.getByRole("region", { name: "Agent chat" });
  const message = chat.getByRole("textbox", { name: "Message" });
  await message.fill("first");
  await chat.getByRole("button", { name: "Send", exact: true }).click();
  await expect.element(message).toHaveValue("");
  f.chatOpen.mock.calls[0]![1]({
    generation: "receiver-a",
    kind: "turnError",
    text: "The request was received but the reply failed.",
  });
  await expect
    .element(chat.getByText("The request was received but the reply failed."))
    .toBeVisible();
  await message.fill("second");
  await chat.getByRole("button", { name: "Send", exact: true }).click();
  await vi.waitFor(() =>
    expect(f.send.mock.calls).toEqual([
      [{ key: f.key, generation: "receiver-a" }, "first", null],
      [{ key: f.key, generation: "receiver-a" }, "second", null],
    ]),
  );
  expect(f.chatOpen).toHaveBeenCalledOnce();
  expect(f.close).not.toHaveBeenCalled();
});

it("confirms tab closure during handoff and cancels without losing the draft or the live reply", async () => {
  const f = await fixture();
  const tab = page.getByRole("tab", { selected: true });
  const dialog = page.getByRole("dialog");
  const cancel = dialog.getByRole("button", { name: "Cancel" });
  const controller = f.app.workspace.terminal(f.pane)!;
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  await vi.waitFor(() => expect(f.chatOpen).toHaveBeenCalledOnce());
  await tab.click({ button: "middle" });
  await expect.element(cancel).toHaveFocus();
  await cancel.click();
  const raw = f.open.mock.calls.find(([spec]) => spec.kind === "plain-agent")!;
  raw[2].onExit(0, false);
  expect(controller.getStatus().kind).toBe("exited");
  await tab.click({ button: "middle" });
  await expect.element(cancel).toHaveFocus();
  await cancel.click();
  f.finish();
  const chat = page.getByRole("region", { name: "Agent chat" });
  const message = chat.getByRole("textbox", { name: "Message" });
  await expect.element(chat.getByText("Reply from the structured process.")).toBeVisible();
  let acknowledge!: () => void;
  f.send.mockReturnValueOnce(
    new Promise<void>((resolve) => {
      acknowledge = resolve;
    }),
  );
  await message.fill("first turn");
  await chat.getByRole("button", { name: "Send", exact: true }).click();
  await message.fill("unsent next turn");
  await tab.click({ button: "middle" });
  await cancel.click();
  expect(f.close).not.toHaveBeenCalled();
  expect(f.app.workspace.terminal(f.pane)).toBe(controller);
  const receiver = { key: f.key, generation: "receiver-a" };
  expect(f.send).toHaveBeenCalledExactlyOnceWith(receiver, "first turn", null);
  f.chatOpen.mock.calls[0]![1]({
    generation: receiver.generation,
    kind: "assistant",
    text: "Still here.",
  });
  acknowledge();
  await expect.element(chat.getByText("Still here.")).toBeVisible();
  await expect.element(chat.getByText("first turn")).toBeVisible();
  await expect.element(message).toHaveValue("unsent next turn");
  await tab.click({ button: "middle" });
  await dialog.getByRole("button", { name: "End process" }).click();
  await vi.waitFor(() => expect(f.close).toHaveBeenCalledExactlyOnceWith(receiver));
  expect(f.app.workspace.terminal(f.pane)).toBeUndefined();
});

it("asks before closing a chat split and ends only its receiver when focus changes", async () => {
  const f = await fixture();
  const workspace = f.app.workspace;
  workspace.split("row", { kind: "local", project: f.project.id });
  const sibling = workspace.activeTab!.focused;
  const other = workspace.terminal(sibling)!;
  await vi.waitFor(() => expect(other.getStatus().kind).toBe("running"));
  workspace.focusPane(f.pane);
  f.finish();
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  const message = page.getByRole("textbox", { name: "Message" });
  await message.fill("unfinished split draft");
  const raw = f.open.mock.calls.find(([spec]) => spec.kind === "plain-agent")!;
  raw[2].onExit(0, false);
  expect(workspace.terminal(f.pane)?.getStatus().kind).toBe("exited");
  const chatPane = page.elementLocator(document.querySelector(`[data-pane-id="${f.pane}"]`)!);
  const closePane = async () => {
    await chatPane.hover();
    await chatPane.getByRole("button", { name: "Close pane" }).click();
  };
  const dialog = page.getByRole("dialog");
  await closePane();
  await expect.element(dialog.getByRole("button", { name: "Cancel" })).toHaveFocus();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  await expect.element(message).toHaveValue("unfinished split draft");
  expect(f.close).not.toHaveBeenCalled();
  await closePane();
  workspace.focusPane(sibling);
  await dialog.getByRole("button", { name: "End process" }).click();
  await vi.waitFor(() =>
    expect(f.close).toHaveBeenCalledExactlyOnceWith({ key: f.key, generation: "receiver-a" }),
  );
  expect(workspace.terminal(f.pane)).toBeUndefined();
  expect(workspace.terminal(sibling)).toBe(other);
  expect(other.getStatus().kind).toBe("running");
});

async function rawWithDraft() {
  const f = await fixture();
  f.finish();
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  await page.getByRole("textbox", { name: "Message" }).fill("unfinished after resume");
  await page.getByRole("button", { name: "Raw CLI", exact: true }).click();
  await vi.waitFor(() => expect(f.app.chat.snapshot(f.pane)?.view).toBe("cli"));
  const resumed = f.open.mock.calls.find(([spec]) => spec.kind === "plain-agent" && spec.fromChat)!;
  const controller = f.app.workspace.terminal(f.pane)!;
  return { ...f, controller, exitRaw: () => resumed[2].onExit(0, false) };
}

async function changePath(f: Awaited<ReturnType<typeof fixture>>) {
  const close = vi.fn<() => void>();
  const view = await render(
    <ProjectDialog shell={f.app} mode={{ kind: "path", project: f.project }} onClose={close} />,
  );
  const dialog = page.getByRole("dialog", { name: "Change path of Conversation project" });
  await dialog.getByRole("textbox", { name: "Folder" }).fill(moved);
  const save = dialog.getByRole("button", { name: "Save" });
  await expect.element(save).not.toHaveAttribute("aria-disabled");
  await save.click();
  return { view, dialog, close };
}

async function refusePathChange(f: Awaited<ReturnType<typeof fixture>>) {
  const savePath = vi.spyOn(f.projects, "setPath");
  const { view, dialog, close } = await changePath(f);
  await expect
    .element(dialog.getByRole("alert"))
    .toHaveTextContent(
      "Clear unsent drafts and switch to Raw CLI, or close this project's agent panes.",
    );
  expect(close).not.toHaveBeenCalled();
  expect(savePath).not.toHaveBeenCalled();
  expect(f.app.diffNotes.resolveTargetProject(f.project.id)?.path).toBe(path);
  await view.unmount();
  savePath.mockRestore();
}

it("refuses Change path during Chat handoff and while the receiver owns the pane", async () => {
  const f = await fixture();
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  await vi.waitFor(() => expect(f.chatOpen).toHaveBeenCalledOnce());
  await refusePathChange(f);
  f.finish();
  await expect.element(page.getByText("Reply from the structured process.")).toBeVisible();
  await refusePathChange(f);
  expect(f.close).not.toHaveBeenCalled();
  expect(f.send).not.toHaveBeenCalled();
  expect(f.app.chat.snapshot(f.pane)).toMatchObject({ view: "chat", pending: false });
});

it("keeps a live Raw draft on refused Change path and allows a change once cleared", async () => {
  const f = await rawWithDraft();
  await refusePathChange(f);
  expect(f.app.workspace.terminal(f.pane)).toBe(f.controller);
  expect(f.app.chat.snapshot(f.pane)?.draft).toBe("unfinished after resume");
  f.app.chat.draft(f.pane, "");
  const { close } = await changePath(f);
  await vi.waitFor(() => expect(close).toHaveBeenCalledOnce());
  expect(f.app.diffNotes.resolveTargetProject(f.project.id)?.path).toBe(moved);
  expect(f.app.chat.current(f.project.id, f.pane)).toBeUndefined();
  expect(f.controller.getStatus().kind).toBe("running");
  expect(f.send).not.toHaveBeenCalled();
  expect(f.rawWrites).toEqual([]);
});

async function failProjectList(f: Awaited<ReturnType<typeof fixture>>) {
  const list = vi.spyOn(f.projects, "list").mockRejectedValueOnce(new Error("List unavailable"));
  expect(await f.app.projects.load()).toBe(false);
  list.mockRestore();
  expect(f.app.projects.getSnapshot().status).toBe("failed");
}

it("keeps a live reply across a failed project list, tab switch and retry", async () => {
  const f = await fixture();
  const { workspace, chat, diffNotes, projects } = f.app;
  const original = workspace.activeTab!.id;
  workspace.newTab(
    { host: null, project: f.project.id, kind: "terminal" },
    { kind: "local", project: f.project.id },
  );
  const other = workspace.activeTab!.id;
  workspace.activateTab(original);
  f.finish();
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  await expect.element(page.getByText("Reply from the structured process.")).toBeVisible();
  const target = diffNotes.noteTargets(f.project.id)[0]!;
  expect(target.receiver?.kind).toBe("chat");
  const receiver = { key: f.key, generation: "receiver-a" };
  let acknowledge!: () => void;
  f.send.mockReturnValueOnce(
    new Promise<void>((resolve) => {
      acknowledge = resolve;
    }),
  );
  chat.draft(f.pane, "first turn");
  const accepted = chat.submit(f.pane, "first turn");
  const draft = "next draft";
  chat.draft(f.pane, draft);
  await failProjectList(f);
  workspace.activateTab(other);
  f.chatOpen.mock.calls[0]![1]({
    generation: receiver.generation,
    kind: "assistant",
    text: "Reply while the list is unavailable.",
  });
  acknowledge();
  await accepted;
  workspace.activateTab(original);
  const message = page.getByRole("textbox", { name: "Message" });
  const send = page.getByRole("button", { name: "Send", exact: true });
  await expect.element(message).toHaveValue(draft);
  await expect.element(send).toHaveAttribute("aria-disabled", "true");
  await expect.element(page.getByText("Reply while the list is unavailable.")).toBeVisible();
  expect(chat.current(f.project.id, f.pane)).toBeUndefined();
  expect(diffNotes.noteTargets(f.project.id)).toEqual([]);
  const versions = [{ id: "old", revision: 1 }];
  expect((await diffNotes.sendNotes(f.project.id, target, "notes", versions)).ok).toBe(false);
  await expect(chat.submit(f.pane, draft)).rejects.toThrow("unavailable");
  await chat.raw(f.pane);
  expect(f.send).toHaveBeenCalledExactlyOnceWith(receiver, "first turn", null);
  expect(f.close).not.toHaveBeenCalled();
  const retry = projects.load();
  expect(projects.getSnapshot().status).toBe("loading");
  expect(chat.current(f.project.id, f.pane)).toBeUndefined();
  expect(await retry).toBe(true);
  expect(chat.current(f.project.id, f.pane)).toEqual(target.receiver);
  await expect.element(message).toHaveValue(draft);
  await expect.element(page.getByText("first turn", { exact: true })).toBeVisible();
  await expect.element(send).not.toHaveAttribute("aria-disabled");
  await send.click();
  await expect.element(message).toHaveValue("");
  expect(f.send.mock.calls).toEqual([
    [receiver, "first turn", null],
    [receiver, draft, null],
  ]);
  expect(f.chatOpen).toHaveBeenCalledOnce();
  expect(f.close).not.toHaveBeenCalled();
  expect(f.rawWrites).toEqual([]);
});

it.each(["move", "removal"] as const)(
  "retires a retained receiver only when a retry confirms project %s",
  async (change) => {
    const f = await fixture();
    const { workspace, chat, projects } = f.app;
    f.finish();
    await page.getByRole("button", { name: "Chat", exact: true }).click();
    await expect.element(page.getByText("Reply from the structured process.")).toBeVisible();
    const draft = "  text for the original folder\nsecond line  ";
    chat.draft(f.pane, draft);
    await failProjectList(f);
    workspace.leaveLayout((controller) => controller.keepsProcessOnSwitch);
    expect(chat.snapshot(f.pane)).toMatchObject({ view: "chat", draft });
    expect(f.close).not.toHaveBeenCalled();
    if (change === "move") await f.projects.setPath(f.project.id, moved);
    else await f.projects.remove(f.project.id);
    expect(await projects.load()).toBe(true);
    expect(f.close).toHaveBeenCalledExactlyOnceWith({ key: f.key, generation: "receiver-a" });
    workspace.returnRetained(f.pane);
    const copy = page.getByRole("textbox", { name: "Unsent chat draft" });
    await expect.element(copy).toHaveValue(draft);
    await expect.element(copy).toHaveAttribute("readonly");
    expect(chat.current(f.project.id, f.pane)).toBeUndefined();
    expect(f.app.diffNotes.noteTargets(f.project.id)).toEqual([]);
    await chat.open(f.pane);
    await expect(chat.submit(f.pane, draft)).rejects.toThrow("changed");
    expect(f.chatOpen).toHaveBeenCalledOnce();
    expect(f.send).not.toHaveBeenCalled();
    expect(f.rawWrites).toEqual([]);
  },
);

it("keeps a copy-only draft after another window moves the project", async () => {
  const f = await fixture();
  f.finish();
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  await expect.element(page.getByText("Reply from the structured process.")).toBeVisible();
  const draft = "unsent text for the original folder";
  await page.getByRole("textbox", { name: "Message" }).fill(draft);
  const token = f.app.chat.current(f.project.id, f.pane)!.token;
  const [preview] = f.app.diffNotes.noteTargets(f.project.id);
  expect(preview?.receiver?.token).toBe(token);
  await f.projects.setPath(f.project.id, moved);
  await f.app.projects.load();
  expect(f.app.diffNotes.resolveTargetProject(f.project.id)?.path).toBe(moved);
  const copy = page.getByRole("textbox", { name: "Unsent chat draft" });
  await expect.element(copy).toHaveValue(draft);
  await expect.element(copy).toHaveAttribute("readonly");
  expect(f.close).toHaveBeenCalledExactlyOnceWith({ key: f.key, generation: "receiver-a" });
  expect(f.app.chat.current(f.project.id, f.pane)).toBeUndefined();
  expect(f.app.diffNotes.noteTargets(f.project.id)).toEqual([]);
  const notes = [{ id: "old", revision: 1 }];
  const result = await f.app.diffNotes.sendNotes(f.project.id, preview!, "old notes", notes);
  expect(result.ok).toBe(false);
  await expect(f.app.chat.submit(f.pane, draft)).rejects.toThrow("changed");
  await f.app.chat.open(f.pane);
  expect(f.chatOpen).toHaveBeenCalledOnce();
  expect(f.send).not.toHaveBeenCalled();
  expect(f.rawWrites).toEqual([]);
});

function watchSessionWrites(session: TerminalSession) {
  const write = vi.spyOn(session, "write");
  return () => write.mock.calls.map(([text]) => text);
}

function terminalHost(pane: string) {
  return page
    .elementLocator(document.querySelector(`[data-pane-id="${pane}"]`)!)
    .getByTestId("terminal-host");
}

const rawKeyboardScenarios = [
  "same pane",
  "second click",
  "sibling",
  "moved folder",
  "repeat Raw",
  "repeat Raw then sibling",
] as const;

it.each(rawKeyboardScenarios)(
  "Raw keyboard receiver follows the selected pane across a delayed Chat return (%s)",
  async (scenario) => {
    const repeat = scenario === "repeat Raw" || scenario === "repeat Raw then sibling";
    const chooseSibling = scenario === "sibling" || scenario === "repeat Raw then sibling";
    const f = await fixture();
    f.finish();
    const { workspace, chat } = f.app;
    const raw = workspace.terminal(f.pane)!;
    const originalWrites = watchSessionWrites(await f.open.mock.results[0]!.value);
    workspace.split("row", { kind: "local", project: f.project.id });
    const sibling = workspace.activeTab!.focused;
    const other = workspace.terminal(sibling)!;
    await vi.waitFor(() => expect(other.getStatus().kind).toBe("running"));
    const siblingWrites = watchSessionWrites(await f.open.mock.results[1]!.value);
    await page.getByRole("button", { name: "Chat", exact: true }).click();
    await expect.element(page.getByText("Reply from the structured process.")).toBeVisible();
    const draft = "  original folder\nunsent text  ";
    await page.getByRole("textbox", { name: "Message" }).fill(draft);
    expect(workspace.activeTab!.focused).toBe(f.pane);

    // Hold the reply after B exists so even a write before the handoff is observable.
    const open = f.open.getMockImplementation()!;
    let release!: () => void;
    const hold = new Promise<void>((resolve) => {
      release = resolve;
    });
    let resumedWrites!: () => string[];
    f.open.mockImplementationOnce(async (...args) => {
      const session = await open(...args);
      resumedWrites = watchSessionWrites(session);
      await hold;
      return session;
    });
    const handoff = vi.spyOn(chat, "raw");
    const copy = page.getByRole("textbox", { name: "Unsent chat draft" });
    const checkDraft = () => {
      const field = copy.query();
      expect.soft(field).toBeVisible();
      expect.soft(field).toHaveAttribute("readonly");
      expect.soft(field).toHaveValue(draft);
    };

    type Target = "raw" | "sibling";
    const targetOf = (element: EventTarget | null) => {
      if (element === raw.terminal.textarea) return "raw";
      if (element === other.terminal.textarea) return "sibling";
      return element instanceof Element ? element.tagName : "none";
    };
    let pending = true;
    const expected = { raw: [] as string[], sibling: [] as string[] };
    const outsideTerminals = expect.not.stringMatching(/^(raw|sibling)$/u);
    const anyFocus = expect.any(String);
    const check = (step: string, target?: Target) => {
      const observed = {
        focus: targetOf(document.activeElement),
        selected: workspace.activeTab?.focused,
        status: raw.getStatus().kind,
        locked: raw.inputLocked,
        A: originalWrites(),
        B: resumedWrites(),
        sibling: siblingWrites(),
        chat: f.send.mock.calls.map(([, text]) => text),
        draft: chat.snapshot(f.pane)?.draft,
      };
      expect.soft(observed, step).toEqual({
        focus: target ?? (pending ? outsideTerminals : anyFocus),
        selected: target === "sibling" ? sibling : f.pane,
        status: pending ? "starting" : "running",
        locked: pending,
        A: [],
        B: [...expected.raw],
        sibling: [...expected.sibling],
        chat: [],
        draft,
      });
    };
    const command = async (letter: string, target?: Target) => {
      const key = async (value: string) => {
        const active = targetOf(document.activeElement);
        const events: [string, string, boolean][] = [];
        const capture = (event: KeyboardEvent) => {
          events.push([event.key, targetOf(event.target), event.isTrusted]);
        };
        document.addEventListener("keydown", capture, true);
        try {
          await userEvent.keyboard(value === "Enter" ? "{Enter}" : value);
        } finally {
          document.removeEventListener("keydown", capture, true);
        }
        const step = `${pending ? "pending" : "resumed"} ${letter} / ${value}`;
        expect.soft(events, step).toEqual([[value, target ?? active, true]]);
        if (target && (!pending || target === "sibling"))
          expected[target].push(value === "Enter" ? "\r" : value);
        check(step, target);
      };
      await key(letter);
      await key("Enter");
    };

    const rawButton = page.getByRole("button", { name: "Raw CLI", exact: true });
    const trigger = rawButton.element();
    const pressRawAgain = async () => {
      // A real pointer can still press the aria-disabled button during the handoff.
      expect(rawButton.element()).toBe(trigger);
      expect(trigger).toHaveAttribute("aria-disabled", "true");
      const press = vi.fn<(event: Event) => boolean>((event) => event.isTrusted);
      trigger.addEventListener("pointerdown", press, { once: true });
      await rawButton.click({ force: true });
      expect(press).toHaveReturnedWith(true);
      check("same Raw button pressed again while B is pending");
    };
    const previousOpens = f.open.mock.calls.length;
    try {
      await rawButton.click();
      await vi.waitUntil(() => !!resumedWrites);
      expect(f.open.mock.lastCall?.[0]).toMatchObject({
        kind: "plain-agent",
        fromChat: { key: f.key, generation: "receiver-a" },
      });
      check("waiting for B");
      await command("q");
      if (repeat) await pressRawAgain();
      if (chooseSibling) {
        await terminalHost(sibling).click();
        await command("s", "sibling");
      } else if (scenario === "moved folder") {
        await f.projects.setPath(f.project.id, moved);
        await f.app.projects.load();
        await vi.waitUntil(() => raw.terminal.textarea?.isConnected);
        checkDraft();
        await terminalHost(f.pane).click();
        check("retired while B is pending", "raw");
        await command("w", "raw");
      }
    } finally {
      release();
      await handoff.mock.results[0]?.value;
    }
    pending = false;
    await vi.waitUntil(() => raw.terminal.textarea?.isConnected);
    expect.soft(raw.spec).toMatchObject({ key: { ...f.key, instance: "plain:resumed-1" } });
    if (chooseSibling) {
      check("B must leave the sibling focused", "sibling");
      await command("t", "sibling");
      await terminalHost(f.pane).click();
    } else if (scenario === "second click" || scenario === "moved folder") {
      check("B replied before the explicit click");
      await terminalHost(f.pane).click();
    }
    check("before the first intended input to B", "raw");
    await command("x", "raw");
    await command("y", "raw");
    expect(handoff).toHaveBeenCalledOnce();
    expect(f.open).toHaveBeenCalledTimes(previousOpens + 1);
    if (scenario === "moved folder") checkDraft();
  },
);

async function refreshDuringRawResume(
  outcome: "moved" | "moved with early reconcile" | "unchanged" | "refused",
) {
  const f = await fixture();
  const { workspace, chat, diffNotes } = f.app;
  const original = workspace.activeTab!.id;
  const controller = workspace.terminal(f.pane)!;
  workspace.split("row", { kind: "local", project: f.project.id });
  const sibling = workspace.activeTab!.focused;
  const other = workspace.terminal(sibling)!;
  await vi.waitFor(() => expect(other.getStatus().kind).toBe("running"));
  workspace.focusPane(f.pane);
  f.finish();
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  await expect.element(page.getByText("Reply from the structured process.")).toBeVisible();
  const draft = "  original folder\nunsent text  ";
  await page.getByRole("textbox", { name: "Message" }).fill(draft);
  const [preview] = diffNotes.noteTargets(f.project.id);
  expect(preview?.receiver?.kind).toBe("chat");
  expect(preview?.receiver).toEqual(chat.current(f.project.id, f.pane));

  // On success the new instance has launched, but the controller hasn't received its key yet.
  const open = f.open.getMockImplementation()!;
  let reply!: () => void;
  f.open.mockImplementationOnce(async (...args) => {
    const session = outcome === "refused" ? undefined : await open(...args);
    return new Promise<TerminalSession>((resolve, reject) => {
      reply = () => (session ? resolve(session) : reject(new Error("Raw resume refused")));
    });
  });
  const stop = controller.subscribeSpec(() => {
    if (outcome === "moved with early reconcile") chat.reconcile();
  });
  const handoff = vi.spyOn(chat, "raw");
  await page.getByRole("button", { name: "Raw CLI", exact: true }).click();
  await vi.waitUntil(() => !!reply);
  if (outcome !== "unchanged") await f.projects.setPath(f.project.id, moved);
  expect(await f.app.projects.load()).toBe(true);
  const beforeReply = outcome === "unchanged" ? { draft } : { draft, recovery: { folder: path } };
  expect(chat.snapshot(f.pane)).toMatchObject(beforeReply);
  reply();
  await handoff.mock.results[0]!.value;
  stop();
  const key = outcome === "refused" ? f.key : { ...f.key, instance: "plain:resumed-1" };
  expect(controller.spec).toMatchObject({ key, conversation: thread });
  expect(controller.getStatus().kind).toBe(outcome === "refused" ? "failed" : "running");
  workspace.newTab(
    { host: null, project: f.project.id, kind: "terminal" },
    { kind: "local", project: f.project.id },
  );
  workspace.activateTab(original);
  expect(workspace.terminal(f.pane)).toBe(controller);
  expect(chat.snapshot(f.pane)?.draft).toBe(draft);

  const sendStaleNotes = () =>
    diffNotes.sendNotes(f.project.id, preview!, "old notes", [{ id: "old", revision: 1 }]);
  const copy = page.getByRole("textbox", { name: "Unsent chat draft" });
  const expectCopyOnly = async () => {
    await expect.element(copy).toHaveValue(draft);
    await expect.element(copy).toHaveAttribute("readonly");
    expect(chat.current(f.project.id, f.pane)).toBeUndefined();
    expect(f.close).toHaveBeenCalledExactlyOnceWith({ key: f.key, generation: "receiver-a" });
    await expect(chat.submit(f.pane, draft)).rejects.toThrow("changed");
    await chat.open(f.pane);
    expect(f.chatOpen).toHaveBeenCalledOnce();
  };
  const replacePane = async () => {
    const fresh = workspace.replacePane(f.pane, { kind: "local", project: f.project.id })!;
    expect(chat.snapshot(f.pane)).toBeUndefined();
    expect(chat.snapshot(fresh)).toBeUndefined();
    await expect.element(copy).not.toBeInTheDocument();
    expect(workspace.terminal(sibling)).toBe(other);
    expect(other.getStatus().kind).toBe("running");
    expect(f.send).not.toHaveBeenCalled();
    expect(f.rawWrites).toEqual([]);
  };
  return { f, controller, expectCopyOnly, sendStaleNotes, replacePane };
}

it.each(["moved", "moved with early reconcile"] as const)(
  "keeps the unsent draft with its pane across a project refresh during Raw resume (%s)",
  async (outcome) => {
    const { expectCopyOnly, sendStaleNotes, replacePane } = await refreshDuringRawResume(outcome);
    await expectCopyOnly();
    expect((await sendStaleNotes()).ok).toBe(false);
    await replacePane();
  },
);

it("keeps the unsent draft with its pane across a project refresh during Raw resume (unchanged)", async () => {
  const { f, sendStaleNotes, replacePane } = await refreshDuringRawResume("unchanged");
  const { chat } = f.app;
  expect(chat.snapshot(f.pane)?.recovery).toBeUndefined();
  expect(chat.current(f.project.id, f.pane)?.kind).toBe("cli");
  expect(f.close).not.toHaveBeenCalled();
  expect((await sendStaleNotes()).ok).toBe(false);
  await replacePane();
});

it("keeps the unsent draft with its pane across a project refresh during Raw resume (refused)", async () => {
  const { f, controller, expectCopyOnly, sendStaleNotes, replacePane } =
    await refreshDuringRawResume("refused");
  await expectCopyOnly();
  expect((await sendStaleNotes()).ok).toBe(false);
  const { chat } = f.app;
  // A later launch on this controller cannot complete the refused handoff.
  await controller.resumeFromChat({ key: f.key, generation: "another-receiver" });
  chat.reconcile();
  expect(chat.snapshot(f.pane)).toBeUndefined();
  await replacePane();
});

it("returns expected replies to Raw on cancelled trust, then opens Chat on retry", async () => {
  const f = await fixture();
  let cancel!: () => void;
  f.chatOpen.mockReturnValueOnce(
    new Promise((_resolve, reject) => {
      cancel = () => reject(new SessionCommandError({ code: "cancelled", message: "Cancelled" }));
    }),
  );
  const controller = f.app.workspace.terminal(f.pane)!;
  const original = f.open.mock.calls.find(([spec]) => spec.kind === "plain-agent")![2];
  const output = (data: string) => original.onOutput(new TextEncoder().encode(data));
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  await vi.waitFor(() => expect(f.chatOpen).toHaveBeenCalledOnce());
  expect(controller.inputLocked).toBe(true);
  output("\x1b[>");
  output("c\x1b[5n");
  await vi.waitFor(() => expect(controller.outputSettled).toBe(true));
  controller.terminal.input("ordinary key", true);
  controller.terminal.input("\x1b[>0;276;0c", true);
  controller.terminal.input("\x1b[3;5R", false);
  expect(f.writeReply).not.toHaveBeenCalled();
  expect(f.rawWrites).toEqual([]);
  cancel();
  await expect.element(page.getByRole("button", { name: "Retry chat" })).toBeVisible();
  expect(controller.inputLocked).toBe(false);
  await vi.waitFor(() => expect(f.writeReply.mock.calls).toEqual([["\x1b[>0;276;0c"]]));
  output("\x1b[3;5H\x1b[6n");
  await vi.waitFor(() =>
    expect(f.writeReply.mock.calls).toEqual([["\x1b[>0;276;0c"], ["\x1b[3;5R"]]),
  );
  expect(f.rawWrites).toEqual([]);
  f.finish();
  await page.getByRole("button", { name: "Retry chat" }).click();
  await expect.element(page.getByText("Reply from the structured process.")).toBeVisible();
  expect(f.chatOpen.mock.calls.map(([key]) => key)).toEqual([f.key, f.key]);
  expect(f.send).not.toHaveBeenCalled();
});

it("protects the unsent chat draft after the resumed raw CLI exits", async () => {
  const f = await rawWithDraft();
  f.exitRaw();
  expect(f.app.workspace.terminal(f.pane)?.getStatus().kind).toBe("exited");
  const tab = page.getByRole("tab", { selected: true });
  const dialog = page.getByRole("dialog");
  await tab.click({ button: "middle" });
  await expect
    .element(dialog.getByText("Closing this tab discards unsent chat drafts."))
    .toBeVisible();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  expect(f.app.chat.snapshot(f.pane)?.draft).toBe("unfinished after resume");
  expect(f.app.workspace.terminal(f.pane)).toBe(f.controller);
  await tab.click({ button: "middle" });
  await dialog.getByRole("button", { name: "Close tab" }).click();
  expect(f.app.workspace.terminal(f.pane)).toBeUndefined();
  expect(f.app.chat.snapshot(f.pane)).toBeUndefined();
  expect(f.close).not.toHaveBeenCalled();
  expect(f.send).not.toHaveBeenCalled();
  expect(f.rawWrites).toEqual([]);
});

it.each(["same", "different"])(
  "asks before replacing an exited Raw pane with a draft (%s conversation resume)",
  async (outcome) => {
    const f = await rawWithDraft();
    const workspace = f.app.workspace;
    const id = outcome === "different" ? "5bfe6164-6610-4fd5-86ff-9b4d4ec0f0ad" : thread.id;
    f.controller.rememberConversation({ ...thread, id });
    f.exitRaw();
    const resume = page.getByRole("button", { name: "Resume conversation", exact: true });
    const dialog = page.getByRole("dialog", { name: "Discard unsent chat draft?" });
    const copy = page.getByRole("textbox", { name: "Unsent chat draft" });
    await expect.element(copy).toHaveValue("unfinished after resume");
    await expect.element(copy).toHaveAttribute("readonly");
    const opens = f.open.mock.calls.length;
    await resume.click();
    const cancel = dialog.getByRole("button", { name: "Cancel" });
    await expect.element(cancel).toHaveFocus();
    await cancel.click();
    await expect.element(copy).toHaveValue("unfinished after resume");
    expect(workspace.terminal(f.pane)).toBe(f.controller);
    expect(f.app.chat.snapshot(f.pane)?.draft).toBe("unfinished after resume");
    expect(f.open).toHaveBeenCalledTimes(opens);
    expect(f.send).not.toHaveBeenCalled();
    await resume.click();
    await dialog.getByRole("button", { name: "Discard and resume" }).click();
    await vi.waitFor(() => expect(f.app.activeController()?.getStatus().kind).toBe("running"));
    const replacement = f.app.activeController()!;
    expect(replacement).not.toBe(f.controller);
    expect(workspace.terminal(f.pane)).toBeUndefined();
    expect(f.app.chat.snapshot(f.pane)).toBeUndefined();
    expect(f.app.chat.snapshot(workspace.activeTab!.focused)).toBeUndefined();
    await expect.element(copy).not.toBeInTheDocument();
    expect(replacement.spec).toMatchObject({ kind: "plain-agent", conversation: { id } });
    expect(fakeAgents.starts.at(-1)?.args).toEqual(["--resume", id]);
    f.chatOpen.mockImplementationOnce(async () => {
      await f.exitOriginal();
      return { generation: "receiver-b", conversation: id };
    });
    await page.getByRole("button", { name: "Chat", exact: true }).click();
    await vi.waitFor(() =>
      expect(f.app.chat.snapshot(workspace.activeTab!.focused)).toMatchObject({
        view: "chat",
        identity: JSON.stringify([f.project.id, id]),
        pending: false,
        draft: "",
      }),
    );
    expect(f.chatOpen.mock.calls.at(-1)?.[0]).not.toEqual(f.key);
    await expect.element(page.getByRole("textbox", { name: "Message" })).toHaveValue("");
    expect(f.close).not.toHaveBeenCalled();
    expect(f.send).not.toHaveBeenCalled();
    expect(f.rawWrites).toEqual([]);
  },
);

it("requires consent even when Resume falls back to a shell and never writes the draft there", async () => {
  const f = await rawWithDraft();
  f.exitRaw();
  f.open.mockRejectedValueOnce(new Error("Agent unavailable"));
  await page.getByRole("button", { name: "Resume conversation" }).click();
  const dialog = page.getByRole("dialog", { name: "Discard unsent chat draft?" });
  await expect.element(dialog.getByText(/even if the agent fails to start/)).toBeVisible();
  expect(f.app.workspace.terminal(f.pane)).toBe(f.controller);
  expect(f.app.chat.snapshot(f.pane)?.draft).toBe("unfinished after resume");
  await dialog.getByRole("button", { name: "Discard and resume" }).click();
  await vi.waitFor(() => expect(f.app.activeController()?.getStatus().kind).toBe("running"));
  expect(f.app.activeController()?.spec.kind).toBe("local");
  expect(f.app.workspace.terminal(f.pane)).toBeUndefined();
  expect(f.app.chat.snapshot(f.pane)).toBeUndefined();
  expect(f.app.chat.snapshot(f.app.workspace.activeTab!.focused)).toBeUndefined();
  expect(f.send).not.toHaveBeenCalled();
  expect(f.rawWrites).toEqual([]);
});

it("does not apply a stale discard decision to a changed conversation or draft", async () => {
  const f = await rawWithDraft();
  f.exitRaw();
  const resume = page.getByRole("button", { name: "Resume conversation", exact: true });
  const confirm = page.getByRole("button", { name: "Discard and resume" });
  const opens = f.open.mock.calls.length;
  await resume.click();
  f.controller.rememberConversation({ ...thread, id: "5bfe6164-6610-4fd5-86ff-9b4d4ec0f0ad" });
  await confirm.click();
  expect(f.app.workspace.terminal(f.pane)).toBe(f.controller);
  await resume.click();
  f.app.chat.draft(f.pane, "newer draft");
  await confirm.click();
  expect(f.app.workspace.terminal(f.pane)).toBe(f.controller);
  expect(f.app.chat.snapshot(f.pane)?.draft).toBe("newer draft");
  const copy = page.getByRole("textbox", { name: "Unsent chat draft" });
  await expect.element(copy).toHaveValue("newer draft");
  await expect.element(copy).toHaveAttribute("readonly");
  expect(f.open).toHaveBeenCalledTimes(opens);
  expect(f.send).not.toHaveBeenCalled();
  expect(f.rawWrites).toEqual([]);
});

async function switchWithSplitDraft(when: "before" | "after") {
  const f = await rawWithDraft();
  const workspace = f.app.workspace;
  workspace.split("row", { kind: "local", project: f.project.id });
  const sibling = workspace.activeTab!.focused;
  const other = workspace.terminal(sibling)!;
  await vi.waitFor(() => expect(other.getStatus().kind).toBe("running"));
  const store = fakeWorkspace();
  await f.app.savedWorkspaces.restoreWorkspace(store);
  await store.saveNamed("Empty", { tabs: [], activeTab: null });
  const [named] = await store.listNamed();
  if (when === "before") f.exitRaw();
  f.app.savedWorkspaces.setWorkspaceAction("open");
  expect(await f.app.savedWorkspaces.openNamedWorkspace(named!.id)).toBe(true);
  f.app.savedWorkspaces.setWorkspaceAction(undefined);
  const retained = (id: string) =>
    workspace.getRetainedTerminals().find((entry) => entry.paneId === id)?.terminal;
  const returnToDraft = () => {
    if (when === "after") f.exitRaw();
    expect(retained(f.pane)).toBe(f.controller);
    expect(retained(sibling)).toBe(other);
    expect(f.app.chat.snapshot(f.pane)?.draft).toBe("unfinished after resume");
    workspace.returnRetained(f.pane);
    expect(f.app.activeController()).toBe(f.controller);
  };
  const cancelResume = async () => {
    await page.getByRole("button", { name: "Resume conversation" }).click();
    await page.getByRole("dialog").getByRole("button", { name: "Cancel" }).click();
    expect(f.app.chat.snapshot(f.pane)?.draft).toBe("unfinished after resume");
    const copy = page.getByRole("textbox", { name: "Unsent chat draft" });
    await expect.element(copy).toHaveValue("unfinished after resume");
    await expect.element(copy).toHaveAttribute("readonly");
    expect(retained(sibling)).toBe(other);
    expect(f.send).not.toHaveBeenCalled();
    expect(f.rawWrites).toEqual([]);
  };
  const discardAndResume = async () => {
    await page.getByRole("button", { name: "Resume conversation" }).click();
    await page.getByRole("button", { name: "Discard and resume" }).click();
    await vi.waitFor(() => expect(f.app.activeController()?.getStatus().kind).toBe("running"));
    expect(f.app.activeController()).not.toBe(f.controller);
    expect(f.app.activeController()?.spec).toMatchObject({
      kind: "plain-agent",
      conversation: thread,
    });
    expect(workspace.terminal(f.pane)).toBeUndefined();
    expect(f.app.chat.snapshot(f.pane)).toBeUndefined();
    expect(f.app.chat.snapshot(workspace.activeTab!.focused)).toBeUndefined();
    expect(retained(sibling)).toBe(other);
    expect(other.getStatus().kind).toBe("running");
    expect(f.send).not.toHaveBeenCalled();
    expect(f.rawWrites).toEqual([]);
  };
  return { f, returnToDraft, cancelResume, discardAndResume };
}

it.each(["before", "after"] as const)(
  "retains a split draft when Raw exits %s a named switch (folder change false)",
  async (when) => {
    const { returnToDraft, cancelResume, discardAndResume } = await switchWithSplitDraft(when);
    returnToDraft();
    const copy = page.getByRole("textbox", { name: "Unsent chat draft" });
    await expect.element(copy).toHaveValue("unfinished after resume");
    await expect.element(copy).toHaveAttribute("readonly");
    await cancelResume();
    await discardAndResume();
    await expect.element(copy).not.toBeInTheDocument();
  },
);

it.each(["before", "after"] as const)(
  "retains a split draft when Raw exits %s a named switch (folder change true)",
  async (when) => {
    const { f, returnToDraft, cancelResume } = await switchWithSplitDraft(when);
    await refusePathChange(f);
    // An independent update bypasses the dialog and triggers the project subscription.
    await f.projects.setPath(f.project.id, moved);
    await f.app.projects.load();
    expect(f.app.chat.current(f.project.id, f.pane)).toBeUndefined();
    returnToDraft();
    const copy = page.getByRole("textbox", { name: "Unsent chat draft" });
    await expect.element(copy).toHaveValue("unfinished after resume");
    await expect.element(copy).toHaveAttribute("readonly");
    await cancelResume();
  },
);

it("saves the verified branch and requires a choice before using an older draft there", async () => {
  const f = await fixture();
  const branch = "5bfe6164-6610-4fd5-86ff-9b4d4ec0f0ad";
  let confirmBranch!: () => void;
  const confirmed = new Promise<void>((resolve) => {
    confirmBranch = resolve;
  });
  f.chatOpen.mockImplementationOnce(async () => {
    await confirmed;
    return {
      generation: "branch-generation",
      conversation: branch,
      cli: "claude-code",
      history: null,
    };
  });
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  await vi.waitFor(() => expect(f.chatOpen).toHaveBeenCalledOnce());
  await page.getByRole("textbox", { name: "Message" }).fill("draft for the original conversation");
  confirmBranch();
  const previous = page.getByRole("textbox", { name: "Draft from the previous conversation" });
  await expect.element(previous).toHaveValue("draft for the original conversation");
  await expect.element(previous).toHaveAttribute("readonly");
  const send = page.getByRole("button", { name: "Send", exact: true });
  await expect.element(send).toBeDisabled();
  expect(f.send).not.toHaveBeenCalled();
  // The inventory can still publish the launch row before the old PTY's exit arrives.
  fakeAgents.report(f.key, {
    cli: thread.cli,
    conversation: thread.id,
    source: "hook",
    activity: "idle",
  });
  const workspace = f.app.workspace;
  const saved = () =>
    workspaceSpecOf(workspace.getSharedSnapshot(), (pane) => workspace.terminal(pane)?.spec);
  expect(saved().tabs[0]).toMatchObject({ tree: { launch: { conversation: { id: branch } } } });
  await f.exitOriginal();
  await page.getByRole("button", { name: "Use draft here" }).click();
  expect(f.send).not.toHaveBeenCalled();
  await send.click();
  await vi.waitFor(() =>
    expect(f.send).toHaveBeenCalledExactlyOnceWith(
      { key: f.key, generation: "branch-generation" },
      "draft for the original conversation",
      null,
    ),
  );
  await page.getByRole("button", { name: "Raw CLI", exact: true }).click();
  await vi.waitFor(() => expect(f.app.chat.snapshot(f.pane)?.view).toBe("cli"));
  const raw = f.open.mock.calls.find(([spec]) => spec.kind === "plain-agent" && spec.fromChat);
  expect(raw?.[0]).toMatchObject({
    conversation: { id: branch },
    fromChat: { key: f.key, generation: "branch-generation" },
  });
  expect(saved().tabs[0]).toMatchObject({ tree: { launch: { conversation: { id: branch } } } });
});
