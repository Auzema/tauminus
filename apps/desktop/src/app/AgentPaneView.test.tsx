// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { afterEach, expect, it, vi } from "vitest";
import { page } from "vitest/browser";
import { render } from "vitest-browser-react";
import { fakeSessionsOver } from "@/ipc/fake.ts";
import { fakeProjects } from "@/ipc/fake-projects.ts";
import { fakeHosts } from "@/ipc/fake-hosts.ts";
import { fakeVault } from "@/ipc/fake-vault.ts";
import { fakeAgents } from "@/ipc/fake-agents.ts";
import type { SessionClient, TerminalSession } from "@/ipc/sessions.ts";
import type { AgentChatClient } from "@/ipc/agent-chat.ts";
import { plainAgentSpec } from "./agent-conversation.ts";
import { workspaceSpecOf } from "@/features/workspace/persist.ts";
import { Workbench } from "./workbench.ts";
import { Root } from "./Root.tsx";

const thread = {
  cli: "claude-code" as const,
  id: "6f88d1da-30fc-498d-a6c1-0854d6fb0d05",
  hostId: null,
};
const path = "/work/chat-project";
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
  const projects = fakeProjects({ home: "/home/owner", folders: [{ host: null, path }] });
  const { added: project } = await projects.add({ host: null, name: "Conversation project", path });
  const base = fakeSessionsOver(projects);
  const rawWrites: string[] = [];
  let rawSession: TerminalSession | undefined;
  const open = vi.fn<SessionClient["open"]>(async (spec, size, events) => {
    const result =
      spec.kind === "plain-agent" && spec.fromChat
        ? Object.assign(await base.open({ kind: "local", project: project.id }, size, events), {
            agentKey: spec.fromChat.key,
            conversation: spec.conversation ?? thread,
          })
        : await base.open(spec, size, events);
    if (spec.kind === "plain-agent" && !spec.fromChat) rawSession = result;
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
      [{ key: f.key, generation: "receiver-a" }, "first"],
      [{ key: f.key, generation: "receiver-a" }, "second"],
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
  expect(f.send).toHaveBeenCalledExactlyOnceWith(receiver, "first turn");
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
  const tabMenu = page.getByRole("tablist").getByRole("button", { name: /More actions for/ });
  const closePane = async () => {
    await tabMenu.click();
    await page.getByRole("menuitem", { name: /Close pane/ }).click();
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

it("protects the unsent chat draft after the resumed raw CLI exits", async () => {
  const f = await fixture();
  f.finish();
  await page.getByRole("button", { name: "Chat", exact: true }).click();
  await page.getByRole("textbox", { name: "Message" }).fill("unfinished after resume");
  await page.getByRole("button", { name: "Raw CLI", exact: true }).click();
  await vi.waitFor(() => expect(f.app.chat.snapshot(f.pane)?.view).toBe("cli"));
  const resumed = f.open.mock.calls.find(([spec]) => spec.kind === "plain-agent" && spec.fromChat)!;
  resumed[2].onExit(0, false);
  expect(f.app.workspace.terminal(f.pane)?.getStatus().kind).toBe("exited");
  const tab = page.getByRole("tab", { selected: true });
  const dialog = page.getByRole("dialog");
  await tab.click({ button: "middle" });
  await expect
    .element(dialog.getByText("Closing this tab discards unsent chat drafts."))
    .toBeVisible();
  await dialog.getByRole("button", { name: "Cancel" }).click();
  expect(f.app.chat.snapshot(f.pane)?.draft).toBe("unfinished after resume");
  await tab.click({ button: "middle" });
  await dialog.getByRole("button", { name: "Close tab" }).click();
  expect(f.app.workspace.terminal(f.pane)).toBeUndefined();
  expect(f.app.chat.snapshot(f.pane)).toBeUndefined();
  expect(f.close).not.toHaveBeenCalled();
});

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
