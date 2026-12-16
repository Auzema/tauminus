// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import "@/app/styles.css";
import { useState } from "react";
import { expect, it, vi } from "vitest";
import { page, userEvent } from "vitest/browser";
import { render } from "vitest-browser-react";
import { AgentChat, AgentViewChoice, type AgentChatProps } from "./AgentChat.tsx";

function baseProps(): AgentChatProps {
  return {
    draft: "",
    onDraftChange: vi.fn<(value: string) => void>(),
    conversationKey: "host-a/project-a/conversation-a",
    status: "ready",
    events: [],
    onRecoverRaw: vi.fn<() => void>(),
    onSend: vi.fn<(text: string) => Promise<void>>().mockResolvedValue(undefined),
    onOpenLink: vi.fn<(url: string) => void>(),
  };
}

function Editable(props: AgentChatProps) {
  const [draft, setDraft] = useState(props.draft);
  return (
    <AgentChat
      {...props}
      draft={draft}
      onDraftChange={(value) => {
        setDraft(value);
        props.onDraftChange(value);
      }}
    />
  );
}

const message = () => page.getByRole("textbox", { name: "Message" });

it("scopes empty history to Chat and keeps Raw refusal separate from a receiver failure", async () => {
  const p = baseProps();
  await render(<AgentChat {...p} draft="unsent" error="Wait for the current answer." />);
  await expect
    .element(page.getByRole("log").getByText(/Messages sent from this Chat view/))
    .toBeVisible();
  await expect.element(page.getByRole("alert")).toHaveTextContent("Wait for the current answer.");
  await expect
    .element(page.getByRole("button", { name: "Return to raw CLI" }))
    .not.toBeInTheDocument();
  await expect.element(page.getByRole("button", { name: "Send", exact: true })).toBeEnabled();
});

it("renders untrusted events without loading images, HTML or non-web destinations", async () => {
  const p = baseProps();
  const url = "https://example.invalid/view?line=4#notes";
  const body =
    '![private diagram](https://image.invalid/track.png)\n\n<img src="https://image.invalid/two.png" onerror="throw 1">\n\n[Local](file:///etc/hosts) [Script](javascript:alert(1)) [Credential link](https://name:secret@example.invalid/private) [Open review](' +
    url +
    ")";
  await render(
    <AgentChat
      {...p}
      events={[
        { id: 1, kind: "assistant", text: body },
        { id: 2, kind: "tool", text: "<script>sample</script>\u202etool" },
      ]}
    />,
  );
  const history = page.getByRole("log", { name: "Conversation" });
  expect(
    history.element().querySelector("a,img,script,iframe,object,embed,video,source"),
  ).toBeNull();
  await expect.element(history.getByText("private diagram")).toBeVisible();
  await expect.element(history.getByText("<script>sample</script>\ufffdtool")).toBeVisible();
  expect(history.element().querySelectorAll("button")).toHaveLength(1);
  const link = history.getByRole("button", { name: "Open review" });
  link.element().focus();
  await userEvent.keyboard("{Enter}");
  const dialog = page.getByRole("dialog", { name: "Open this link?" });
  await expect.element(dialog.getByText(url, { exact: true })).toBeVisible();
  expect(p.onOpenLink).not.toHaveBeenCalled();
  await userEvent.keyboard("{Escape}");
  await expect.element(dialog).not.toBeInTheDocument();
  expect(p.onOpenLink).not.toHaveBeenCalled();
  await link.click();
  await dialog.getByRole("button", { name: "Open link" }).click();
  expect(p.onOpenLink).toHaveBeenCalledExactlyOnceWith(url);
});

it("keeps a failed draft and sends its exact text on an explicit retry", async () => {
  const p = baseProps();
  const send = vi
    .fn<(text: string) => Promise<void>>()
    .mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValue(undefined);
  await render(<Editable {...p} onSend={send} />);
  const draft = "  first line\nsecond line  ";
  await message().fill(draft);
  await userEvent.keyboard("{Control>}{Enter}{/Control}");
  await expect.element(page.getByRole("alert")).toHaveTextContent("The message could not be sent.");
  await expect.element(message()).toHaveValue(draft);
  expect(send).toHaveBeenCalledExactlyOnceWith(draft);
  await page.getByRole("button", { name: "Retry send" }).click();
  await expect.element(message()).toHaveValue(draft);
  expect(send.mock.calls).toEqual([[draft], [draft]]);
});

it("prevents a duplicate send and preserves edits made before acknowledgement", async () => {
  const p = baseProps();
  let finish!: () => void;
  const send = vi.fn<(text: string) => Promise<void>>(
    () =>
      new Promise<void>((resolve) => {
        finish = resolve;
      }),
  );
  await render(<Editable {...p} onSend={send} />);
  await message().fill("first");
  await userEvent.keyboard("{Control>}{Enter}{/Control}{Control>}{Enter}{/Control}");
  expect(send).toHaveBeenCalledExactlyOnceWith("first");
  await message().fill("next");
  finish();
  await expect.element(page.getByRole("button", { name: "Send", exact: true })).toBeEnabled();
  await expect.element(message()).toHaveValue("next");
});

it("keeps a draft out of a replacement conversation and cancels its open confirmation", async () => {
  const p = baseProps();
  const ui = await render(
    <AgentChat
      {...p}
      events={[{ id: 1, kind: "assistant", text: "https://example.invalid/old" }]}
    />,
  );
  await message().fill("private draft for host A");
  expect(p.onDraftChange).toHaveBeenCalledWith("private draft for host A");
  await page.getByRole("button", { name: "https://example.invalid/old" }).click();
  await ui.rerender(
    <AgentChat
      {...p}
      conversationKey="host-b/project-b/thread-b"
      status="failed"
      error="Disconnected"
    />,
  );
  await expect.element(page.getByRole("dialog")).not.toBeInTheDocument();
  await expect.element(message()).toHaveValue("");
  expect(p.onOpenLink).not.toHaveBeenCalled();
  await expect.element(page.getByRole("alert")).toHaveTextContent("Disconnected");
  await expect.element(page.getByText(/complete a turn before opening Chat again/)).toBeVisible();
  await page.getByRole("button", { name: "Return to raw CLI" }).click();
  expect(p.onRecoverRaw).toHaveBeenCalledOnce();
  await ui.rerender(
    <AgentChat {...p} conversationKey="host-b/project-b/thread-b" status="pending" />,
  );
  await message().fill("after reconnect");
  await userEvent.keyboard("{Control>}{Enter}{/Control}");
  expect(p.onSend).not.toHaveBeenCalled();
  expect(p.onDraftChange).toHaveBeenCalledWith("after reconnect");
});

it("explains a CLI-only agent and keeps view switching keyboard accessible", async () => {
  const change = vi.fn<(view: "cli" | "chat") => void>();
  const ui = await render(
    <AgentViewChoice
      view="cli"
      cliOnlyReason="This agent cannot resume a structured conversation."
      onChange={change}
    />,
  );
  const chat = page.getByRole("button", { name: "Chat", exact: true });
  await expect.element(chat).toHaveAttribute("aria-disabled", "true");
  await expect.element(page.getByText(/CLI only.*cannot resume/)).toBeVisible();
  chat.element().focus();
  await userEvent.keyboard("{Enter}");
  expect(change).not.toHaveBeenCalled();
  await ui.rerender(<AgentViewChoice view="cli" onChange={change} />);
  chat.element().focus();
  await userEvent.keyboard("{Enter}");
  expect(change).toHaveBeenCalledExactlyOnceWith("chat");
});

it("leaves the externally owned draft untouched when a prior send finishes after a diff visit", async () => {
  const p = baseProps();
  let finish!: () => void;
  const send = vi.fn<(text: string) => Promise<void>>(
    () =>
      new Promise<void>((resolve) => {
        finish = resolve;
      }),
  );
  const ui = await render(<AgentChat {...p} draft="first draft" onSend={send} />);
  await page.getByRole("button", { name: "Send", exact: true }).click();
  await ui.rerender(<div>File diff</div>);
  await ui.rerender(
    <AgentChat {...p} draft="draft edited after returning to chat" onSend={send} />,
  );
  finish();
  await expect.element(message()).toHaveValue("draft edited after returning to chat");
  expect(p.onDraftChange).not.toHaveBeenCalled();
  expect(send).toHaveBeenCalledExactlyOnceWith("first draft");
});
