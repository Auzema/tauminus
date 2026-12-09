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

async function fixture(reason?: string) {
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
            conversation: thread,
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
    return { generation: "receiver-a" };
  });
  const send = vi.fn<AgentChatClient["send"]>().mockResolvedValue(undefined);
  const state = vi
    .fn<AgentChatClient["state"]>()
    .mockResolvedValue({ available: !reason, reason: reason ?? null });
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
  return { app, view, chatOpen, send, close, open, finish, rawWrites, key, pane, project, state };
}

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
