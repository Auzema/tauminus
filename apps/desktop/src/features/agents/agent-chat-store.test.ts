// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import type { AgentChatClient, ChatReceiver } from "@/ipc/agent-chat.ts";
import { SessionCommandError, type SessionSpec } from "@/ipc/sessions.ts";
import { AgentChatStore } from "./agent-chat-store.ts";

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: Error) => void;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}

function fixture() {
  const key = { hostId: null, instance: "plain", runtimeId: "first" };
  const spec: Extract<SessionSpec, { kind: "plain-agent" }> = {
    kind: "plain-agent",
    label: "Agent",
    hostLabel: "This computer",
    hostId: null,
    key,
    project: "project",
    conversation: { cli: "Claude Code", id: "conversation", hostId: null },
  };
  const original = {
    spec,
    rememberConversation(conversation: NonNullable<typeof spec.conversation>) {
      this.spec.conversation = conversation;
    },
    setChatInputLocked: vi.fn<(locked: boolean) => Promise<void>>(async (_locked) => {}),
    resumeFromChat: vi.fn<(receiver: ChatReceiver) => Promise<void>>(async (_receiver) => {
      spec.key = { ...key, runtimeId: "second" };
    }),
  };
  let context: { controller: typeof original; project: string; folder: string } | undefined = {
    controller: original,
    project: "project",
    folder: "/project",
  };
  const client = {
    state: vi.fn<AgentChatClient["state"]>(),
    open: vi.fn<AgentChatClient["open"]>().mockResolvedValue({
      generation: "gen",
      conversation: "conversation",
      cli: "claude-code",
      history: null,
    }),
    send: vi.fn<AgentChatClient["send"]>().mockResolvedValue(undefined),
    close: vi.fn<AgentChatClient["close"]>().mockResolvedValue(undefined),
  };
  let listUnavailable = false;
  const lookup = () => {
    if (!listUnavailable || !context) return context;
    const { controller, project } = context;
    return { controller, project, unavailable: "unknown" as const };
  };
  const store = new AgentChatStore(lookup, vi.fn<(message: string) => void>(), client);
  return {
    store,
    client,
    original,
    key,
    setUnknown: (value: boolean) => {
      listUnavailable = value;
      store.reconcile();
    },
    retire: () => {
      context = undefined;
      store.reconcile();
    },
    replace: () => {
      context = {
        controller: { ...original, spec: { ...spec, key: { ...key, runtimeId: "replacement" } } },
        project: "project",
        folder: "/project",
      };
      store.reconcile();
    },
    move: () => {
      if (context) context.folder = "/replacement";
      store.reconcile();
    },
  };
}

describe("agent chat ownership", () => {
  const pane = "pane";
  it("uses the native availability for a running local agent without a launch conversation", async () => {
    const { store, client, original, key } = fixture();
    delete original.spec.conversation;
    const state = { available: false, reason: "Finish a reply in the CLI.", retryable: true };
    client.state.mockResolvedValue(state);
    expect(await store.availability(original)).toEqual(state);
    expect(client.state).toHaveBeenCalledWith(key);
  });

  it("opens a verified OpenCode route after an ambiguous CLI stays interactive", async () => {
    const { store, client, original, key } = fixture();
    delete original.spec.conversation;
    original.spec.label = "OpenCode";
    client.open.mockRejectedValueOnce(new Error("Open a saved OpenCode conversation."));
    await store.open(pane);
    expect(store.snapshot(pane)).toMatchObject({
      view: "cli",
      error: "Open a saved OpenCode conversation.",
    });
    expect(original.setChatInputLocked).toHaveBeenLastCalledWith(false);
    expect(original.spec.conversation).toBeUndefined();

    const reply = {
      generation: "verified",
      conversation: "ses_selected",
      cli: "opencode",
      history: [
        { user: true, text: "Question" },
        { user: false, text: "Saved answer" },
      ],
    };
    client.open.mockResolvedValue(reply);
    await store.open(pane);
    expect(client.open).toHaveBeenLastCalledWith(key, expect.any(Function));
    expect(original.spec.conversation).toEqual({
      cli: "opencode",
      id: reply.conversation,
      hostId: null,
    });
    expect(store.snapshot(pane)?.events.map(({ kind, text }) => [kind, text])).toEqual([
      ["user", "Question"],
      ["assistant", "Saved answer"],
    ]);
    await store.raw(pane);
    expect(original.resumeFromChat).toHaveBeenCalledWith({ key, generation: "verified" });
    await store.open(pane);
    expect(store.snapshot(pane)?.events).toHaveLength(2);
  });

  const versions = [{ id: "note", revision: 1 }];
  it("attaches the channel before open settles and admits only the negotiated generation", async () => {
    const { store, client } = fixture();
    const opened = deferred<Awaited<ReturnType<AgentChatClient["open"]>>>();
    client.open.mockImplementation(async (_key, receive) => {
      receive({ generation: "other", kind: "assistant", text: "stale" });
      receive({ generation: "gen", kind: "assistant", text: "first" });
      return opened.promise;
    });
    const opening = store.open(pane);
    await store.open(pane);
    expect(client.open).toHaveBeenCalledTimes(1);
    expect(store.snapshot(pane)?.events).toEqual([]);
    opened.resolve({
      generation: "gen",
      conversation: "conversation",
      cli: "claude-code",
      history: null,
    });
    await opening;
    expect(store.snapshot(pane)?.events.map((e) => e.text)).toEqual(["first"]);
  });

  it("reaps an open that arrives after pane retirement", async () => {
    const { store, client, retire, key } = fixture();
    const opened = deferred<Awaited<ReturnType<AgentChatClient["open"]>>>();
    client.open.mockReturnValue(opened.promise);
    const opening = store.open(pane);
    await vi.waitFor(() => expect(client.open).toHaveBeenCalledOnce());
    retire();
    opened.resolve({
      generation: "late",
      conversation: "branch",
      cli: "claude-code",
      history: null,
    });
    await opening;
    expect(client.close).toHaveBeenCalledWith({ key, generation: "late" });
    expect(store.snapshot(pane)).toBeUndefined();
  });

  it("retains edited drafts across acknowledgement, background notes and process handoff", async () => {
    const { store, client, original } = fixture();
    await store.open(pane);
    const token = store.current("project", pane)!.token;
    const accepted = deferred<void>();
    client.send.mockReturnValueOnce(accepted.promise);
    store.draft(pane, "first");
    const sending = store.submit(pane, "first");
    store.draft(pane, "next");
    client.open.mock.calls[0]![1]({ generation: "gen", kind: "assistant", text: "reply" });
    accepted.resolve();
    await sending;
    expect(store.snapshot(pane)?.events.map((e) => e.text)).toEqual(["first", "reply"]);
    expect(await store.send("project", pane, token, "note", versions)).toEqual({ ok: true });
    expect(store.snapshot(pane)?.draft).toBe("next");
    await store.raw(pane);
    expect(original.setChatInputLocked.mock.calls.map(([locked]) => locked)).toEqual([true, false]);
    await store.open(pane);
    expect(client.open.mock.calls[1]?.[0].runtimeId).toBe("second");
    expect((await store.send("project", pane, token, "stale", versions)).ok).toBe(false);
    expect(store.snapshot(pane)?.draft).toBe("next");
    expect(client.send).toHaveBeenCalledTimes(2);
  });

  it("keeps the failed receiver available for raw recovery and preserves its error", async () => {
    const { store, client, original } = fixture();
    client.open.mockImplementation(async (_key, receive) => {
      receive({ generation: "gen", kind: "error", text: "Missing saved conversation" });
      receive({ generation: "gen", kind: "closed", text: "" });
      return { generation: "gen", conversation: "conversation", cli: "claude-code", history: null };
    });
    await store.open(pane);
    expect(store.snapshot(pane)).toMatchObject({
      status: "failed",
      error: "Missing saved conversation",
    });
    original.resumeFromChat.mockRejectedValueOnce(new Error("Folder unavailable"));
    await store.raw(pane);
    expect(store.snapshot(pane)).toMatchObject({
      view: "chat",
      status: "failed",
      error: "Folder unavailable",
    });
    await store.raw(pane);
    expect(store.snapshot(pane)).toMatchObject({
      view: "cli",
      status: "failed",
      error: "Missing saved conversation",
      events: [expect.objectContaining({ kind: "error", text: "Missing saved conversation" })],
    });
    expect(client.open).toHaveBeenCalledTimes(1);
  });

  it("reconciles a restored Raw pane with no Chat store history", async () => {
    const { original, client } = fixture();
    const rawNoteReceipt = vi
      .fn<NonNullable<AgentChatClient["rawNoteReceipt"]>>()
      .mockResolvedValue(versions);
    const restored = new AgentChatStore(
      () => ({ controller: original, project: "project", folder: "/project" }),
      vi.fn<(message: string) => void>(),
      { ...client, rawNoteReceipt },
    );
    const preview = restored.current("project", pane)!;
    expect(preview).toMatchObject({ kind: "cli", rawNoteConversation: "conversation" });
    expect(
      await restored.rawNoteReceipt("project", pane, preview.token, 42, "same text", versions),
    ).toEqual(versions);
    expect(rawNoteReceipt).toHaveBeenCalledExactlyOnceWith(
      { key: original.spec.key, session: 42, project: "project", conversation: "conversation" },
      "same text",
      versions,
    );
    original.spec.conversation = { ...original.spec.conversation!, id: "replacement" };
    await expect(
      restored.rawNoteReceipt("project", pane, preview.token, 42, "same text", versions),
    ).rejects.toThrow("changed");
    expect(rawNoteReceipt).toHaveBeenCalledOnce();
  });

  it("rechecks the project list after locking Raw and before opening Chat", async () => {
    const { store, client, original, setUnknown } = fixture();
    const locked = deferred<void>();
    original.setChatInputLocked.mockReturnValueOnce(locked.promise);
    const opening = store.open(pane);
    store.draft(pane, "still here");
    setUnknown(true);
    locked.resolve();
    await opening;
    await store.open(pane);
    expect(client.open).not.toHaveBeenCalled();
    expect(original.setChatInputLocked.mock.calls.map(([value]) => value)).toEqual([true, false]);
    expect(store.snapshot(pane)).toMatchObject({
      view: "cli",
      pending: false,
      draft: "still here",
    });
    setUnknown(false);
    await store.open(pane);
    expect(client.open).toHaveBeenCalledOnce();
    expect(store.snapshot(pane)).toMatchObject({ view: "chat", draft: "still here" });
  });

  it.each(["key", "controller", "conversation"] as const)(
    "drops the old draft when the %s changes during a failed project list",
    async (change) => {
      const { store, client, original, key, setUnknown, replace } = fixture();
      await store.open(pane);
      store.draft(pane, "private draft");
      const token = store.current("project", pane)!.token;
      setUnknown(true);
      expect((await store.send("project", pane, token, "old", versions)).ok).toBe(false);
      if (change === "controller") replace();
      else if (change === "key") original.spec.key = { ...key, runtimeId: "replacement" };
      else original.rememberConversation({ ...original.spec.conversation!, id: "other" });
      store.reconcile();
      expect(client.close).toHaveBeenCalledExactlyOnceWith({ key, generation: "gen" });
      expect(store.snapshot(pane)).toBeUndefined();
      await store.open(pane);
      expect(client.open).toHaveBeenCalledOnce();
      setUnknown(false);
      await store.open(pane);
      client.open.mock.calls[0]![1]({ generation: "gen", kind: "assistant", text: "late" });
      expect(store.snapshot(pane)).toMatchObject({ view: "chat", draft: "", events: [] });
      expect(client.send).not.toHaveBeenCalled();
    },
  );

  it("retires the receiver when the saved project folder changes", async () => {
    const { store, client, move, replace } = fixture();
    await store.open(pane);
    store.draft(pane, "original draft");
    const token = store.current("project", pane)!.token;
    move();
    store.reconcile();
    expect(store.snapshot(pane)).toMatchObject({
      identity: JSON.stringify(["project", "conversation"]),
      draft: "original draft",
      recovery: { folder: "/project", conversation: "conversation" },
    });
    const fresh = store.current("project", pane)!;
    expect(fresh.token).not.toBe(token);
    await expect(
      store.rawNoteReceipt("project", pane, fresh.token, 42, "old notes", versions),
    ).rejects.toThrow("changed");
    await store.open(pane);
    expect(client.open).toHaveBeenCalledOnce();
    await expect(store.submit(pane, "original draft")).rejects.toThrow("changed");
    expect((await store.send("project", pane, token, "old notes", versions)).ok).toBe(false);
    expect(client.send).not.toHaveBeenCalled();
    expect(client.close).toHaveBeenCalledOnce();
    replace();
    expect(store.snapshot(pane)).toBeUndefined();
    await store.open(pane);
    expect(store.snapshot(pane)?.draft).toBe("");
  });

  it("keeps a pending OpenCode turn usable until its saved reply is confirmed", async () => {
    const { store, client, original } = fixture();
    client.open.mockResolvedValue({
      generation: "gen",
      conversation: "ses_selected",
      cli: "opencode",
      history: [],
    });
    await store.open(pane);
    const ack = deferred<void>();
    client.send.mockReturnValueOnce(ack.promise);
    store.draft(pane, "pending");
    const sending = store.submit(pane, "pending");
    await store.raw(pane);
    expect(original.resumeFromChat).not.toHaveBeenCalled();
    expect(store.snapshot(pane)).toMatchObject({ view: "chat", status: "ready", draft: "pending" });
    ack.resolve();
    await sending;
    expect(store.snapshot(pane)?.draft).toBe("");
    await store.raw(pane);
    expect(original.resumeFromChat).toHaveBeenCalledOnce();
    expect(store.snapshot(pane)).toMatchObject({ view: "cli", status: "ready" });
  });

  it("can send to the same live OpenCode chat after native refuses a Raw switch", async () => {
    const { store, client, original } = fixture();
    client.open.mockResolvedValue({
      generation: "open-gen",
      conversation: "ses_selected",
      cli: "opencode",
      history: [],
    });
    await store.open(pane);
    const token = store.current("project", pane)!.token;
    client.send.mockRejectedValueOnce(new Error("Lost IPC acknowledgement"));
    expect(await store.send("project", pane, token, "reviewed notes", versions)).toMatchObject({
      ok: false,
      uncertain: true,
    });
    client.send.mockRejectedValueOnce(
      new SessionCommandError({ code: "not_allowed", message: "The chat is busy." }),
    );
    expect(await store.send("project", pane, token, "next notes", versions)).toEqual({
      ok: false,
      reason: "The chat is busy.",
    });
    original.resumeFromChat.mockRejectedValueOnce(new Error("The current reply is unfinished."));
    store.draft(pane, "next question");
    await store.raw(pane);
    // A switch attempt retires earlier previews even when native refuses it.
    expect(store.current("project", pane)).toMatchObject({ kind: "chat" });
    expect(store.current("project", pane)?.token).not.toBe(token);
    expect(store.snapshot(pane)).toMatchObject({
      view: "chat",
      status: "ready",
      pending: false,
      draft: "next question",
    });
    await store.submit(pane, "next question");
    expect(client.send).toHaveBeenLastCalledWith(
      { key: original.spec.key, generation: "open-gen" },
      "next question",
      null,
    );
    expect(client.open).toHaveBeenCalledOnce();
    expect(client.close).not.toHaveBeenCalled();
  });

  it.each(["before", "after"])(
    "restores OpenCode Chat %s the refused switch returns",
    async (when) => {
      const { store, client, original, key } = fixture();
      client.open.mockResolvedValueOnce({
        generation: "gen",
        conversation: "same-session",
        cli: "opencode",
        history: [{ user: false, text: "Saved answer" }],
      });
      await store.open(pane);
      store.draft(pane, "Next question");
      const receive = client.open.mock.calls[0]![1];
      const restored = () => receive({ generation: "gen", kind: "restored", text: "" });
      const handoff = deferred<void>();
      original.resumeFromChat.mockReturnValueOnce(handoff.promise);
      const switching = store.raw(pane);
      receive({ generation: "gen", kind: "closed", text: "Previous receiver closed" });
      receive({ generation: "previous", kind: "restored", text: "" });
      expect(store.snapshot(pane)?.status).toBe("failed");
      if (when === "before") restored();
      handoff.reject(new Error("OpenCode CLI output exceeded the handoff limit."));
      await switching;
      if (when === "after") restored();
      expect(store.snapshot(pane)).toMatchObject({
        view: "chat",
        status: "ready",
        pending: false,
        draft: "Next question",
        error: undefined,
      });
      expect(store.snapshot(pane)?.events.map((event) => event.text)).toEqual(["Saved answer"]);
      await store.submit(pane, "Next question");
      expect(client.send).toHaveBeenCalledExactlyOnceWith(
        { key, generation: "gen" },
        "Next question",
        null,
      );
      expect(original.setChatInputLocked).toHaveBeenLastCalledWith(true);
    },
  );

  it("keeps the receiver, answer and draft when Raw refuses an acknowledged unfinished turn", async () => {
    const { store, client, original } = fixture();
    await store.open(pane);
    store.draft(pane, "finish this turn");
    await store.submit(pane, "finish this turn");
    store.draft(pane, "next draft");
    const receive = client.open.mock.calls[0]![1];
    const refusal = deferred<void>();
    original.resumeFromChat.mockReturnValueOnce(refusal.promise);
    const switching = store.raw(pane);
    expect(store.snapshot(pane)?.pending).toBe(true);
    receive({ generation: "gen", kind: "assistant", text: "The answer." });
    refusal.reject(new Error("Wait for the current answer to finish."));
    await switching;
    expect(client.close).not.toHaveBeenCalled();
    expect(store.snapshot(pane)).toMatchObject({
      view: "chat",
      status: "ready",
      pending: false,
      draft: "next draft",
      error: "Wait for the current answer to finish.",
    });
    expect(store.snapshot(pane)?.events.map((event) => event.text)).toEqual([
      "finish this turn",
      "The answer.",
    ]);
    await store.raw(pane);
    expect(store.snapshot(pane)).toMatchObject({ view: "cli", draft: "next draft" });
  });

  it("retains an unacknowledged draft when the receiver refuses a Raw switch and then closes", async () => {
    const { store, client, original } = fixture();
    await store.open(pane);
    store.draft(pane, "keep on refusal");
    const ack = deferred<void>();
    client.send.mockReturnValue(ack.promise);
    const sending = store.submit(pane, "keep on refusal");
    original.resumeFromChat.mockRejectedValueOnce(new Error("A chat turn is pending."));
    await store.raw(pane);
    expect(store.snapshot(pane)).toMatchObject({
      view: "chat",
      status: "ready",
      draft: "keep on refusal",
    });
    client.open.mock.calls[0]![1]({
      generation: "gen",
      kind: "closed",
      text: "The receiver exited.",
    });
    ack.reject(new Error("Delivery could not be verified."));
    await expect(sending).rejects.toThrow("Delivery could not be verified.");
    expect(store.snapshot(pane)).toMatchObject({
      view: "chat",
      status: "failed",
      draft: "keep on refusal",
    });
  });

  it("bounds early history and preserves a complete 64 KiB reply", async () => {
    const { client, store } = fixture();
    client.open.mockImplementation(async (_key, receive) => {
      for (let i = 0; i < 8; ++i) {
        receive({ generation: "gen", kind: "assistant", text: String(i).repeat(64 * 1024) });
      }
      return { generation: "gen", conversation: "conversation", cli: "claude-code", history: null };
    });
    await store.open(pane);
    const messages = store.snapshot(pane)!.events.map((event) => event.text);
    expect(messages.map((text) => text[0])).toEqual(["4", "5", "6", "7"]);
    expect(messages[3]).toHaveLength(64 * 1024);
  });

  it("holds the controller across a folder move until a refused Raw return settles", async () => {
    const { store, client, original, move } = fixture();
    let locked = false;
    original.setChatInputLocked.mockImplementation(async (value) => {
      locked = value;
    });
    await store.open(pane);
    const reply = deferred<void>();
    original.resumeFromChat.mockReturnValueOnce(reply.promise);
    const returning = store.raw(pane);
    move();
    // Without a recovered draft, the same controller can be offered Chat again.
    await store.open(pane);
    expect(store.snapshot(pane)).toBeUndefined();
    expect(locked).toBe(true);
    reply.reject(new Error("Raw resume refused"));
    await returning;
    expect(locked).toBe(false);
    await store.open(pane);
    expect(client.open).toHaveBeenCalledTimes(2);
    expect(store.snapshot(pane)?.view).toBe("chat");
    expect(locked).toBe(true);
  });

  it("keeps a replacement pane untouched when the previous Raw handoff finishes", async () => {
    const { store, client, original, replace } = fixture();
    await store.open(pane);
    const old = deferred<void>();
    original.resumeFromChat.mockReturnValueOnce(old.promise);
    const retry = store.raw(pane);
    replace();
    await store.open(pane);
    await store.raw(pane);
    expect(store.snapshot(pane)?.view).toBe("cli");
    old.resolve();
    await retry;
    expect(client.open).toHaveBeenCalledTimes(2);
    expect(store.snapshot(pane)?.view).toBe("cli");
  });

  it("binds drafts, history and inspector previews to the branch the receiver verified", async () => {
    const { store, client, original } = fixture();
    await store.open(pane);
    store.draft(pane, "original draft");
    client.open.mock.calls[0]![1]({ generation: "gen", kind: "assistant", text: "original reply" });
    const originalTarget = store.current("project", pane)!;
    await store.raw(pane);
    const rawPreview = store.current("project", pane)!;
    original.rememberConversation({ ...original.spec.conversation!, id: "branch" });
    store.reconcile();
    expect(store.current("project", pane)?.token).not.toBe(rawPreview.token);
    const opened = deferred<Awaited<ReturnType<AgentChatClient["open"]>>>();
    client.open.mockImplementationOnce(async (_key, receive) => {
      receive({ generation: "gen", kind: "assistant", text: "stale replay" });
      receive({ generation: "branch-gen", kind: "assistant", text: "branch reply" });
      return opened.promise;
    });
    const opening = store.open(pane);
    const pendingTarget = store.current("project", pane)!;
    opened.resolve({
      generation: "branch-gen",
      conversation: "branch",
      cli: "claude-code",
      history: null,
    });
    await opening;
    const branch = store.snapshot(pane)!;
    expect(branch).toMatchObject({
      identity: JSON.stringify(["project", "branch"]),
      draft: "original draft",
      draftOrigin: "conversation",
    });
    expect(branch.events.map((event) => event.text)).toEqual(["branch reply"]);
    expect(original.spec.conversation?.id).toBe("branch");
    expect(
      await store.send("project", pane, originalTarget.token, "stale notes", versions),
    ).toMatchObject({
      ok: false,
    });
    expect(
      await store.send("project", pane, pendingTarget.token, "unverified notes", versions),
    ).toMatchObject({ ok: false });
    await expect(store.submit(pane, "original draft")).rejects.toThrow("changed");
    store.draft(pane, "replacement text");
    expect(store.snapshot(pane)?.draft).toBe("original draft");
    expect(client.send).not.toHaveBeenCalled();
    const branchTarget = store.current("project", pane)!;
    expect(
      await store.send("project", pane, branchTarget.token, "reviewed branch notes", versions),
    ).toEqual({
      ok: true,
    });
    expect(client.send).toHaveBeenCalledExactlyOnceWith(
      { key: original.spec.key, generation: "branch-gen" },
      "reviewed branch notes",
      versions,
    );
    await store.raw(pane);
    await store.open(pane);
    expect(store.snapshot(pane)).toMatchObject({
      draft: "original draft",
      draftOrigin: undefined,
      events: [],
    });
    await store.submit(pane, "original draft");
    expect(store.snapshot(pane)?.draft).toBe("");
  });
});
