// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";

import type { AgentListEventView, AgentRowView } from "@/ipc/agents.ts";
import { FakeAgents, fakeStartOrder } from "@/ipc/fake-agents.ts";
import { agentKeyId } from "@/ipc/agents.ts";

import { AgentsStore } from "./agents-store.ts";

/** A client whose `list` waits for {@link resolveList} before it settles. */
class DeferredListAgents extends FakeAgents {
  resolveList: (stop: () => void) => void = () => {};
  override list(): Promise<() => void> {
    return new Promise<() => void>((resolve) => {
      this.resolveList = resolve;
    });
  }
}

/** A client that hands its listener to {@link emit} and keeps it. */
class EmittingAgents extends FakeAgents {
  emit: (event: AgentListEventView) => void = () => {};
  override list(onEvent: (event: AgentListEventView) => void): Promise<() => void> {
    this.emit = onEvent;
    return Promise.resolve(() => {});
  }
}

/** A client whose `list` rejects, so the store records the error. */
class RejectingAgents extends FakeAgents {
  override list(): Promise<() => void> {
    return Promise.reject(new Error("nope"));
  }
}

async function settle(): Promise<void> {
  for (let i = 0; i < 10; i++) {
    // oxlint-disable-next-line no-await-in-loop -- each turn lets the chained promises run
    await Promise.resolve();
  }
}

const ids = (store: AgentsStore): string[] =>
  store.getSnapshot().groups.flatMap((group) => group.rows.map((row) => agentKeyId(row.key)));

it("keeps Antigravity supervised until local consent and on every saved host", async () => {
  const client = new FakeAgents();
  const request = {
    cli: "antigravity",
    hostId: null,
    projectId: null,
    folder: null,
    executable: null,
    args: ["--model", "gemini-pro"],
  };
  client.confirmFullAccess = () => false;
  await expect(client.setHostMode(null, "fullAccess")).rejects.toMatchObject({ code: "cancelled" });
  client.openPlain(request);
  client.confirmFullAccess = () => true;
  await client.setHostMode(null, "fullAccess");
  client.openPlain(request);
  await expect(client.setHostMode("web", "fullAccess")).rejects.toMatchObject({
    code: "not_allowed",
  });
  client.openPlain({ ...request, hostId: "web" });
  expect(client.rows().map((row) => row.launchMode)).toEqual([
    "supervised",
    "fullAccess",
    "supervised",
  ]);
  await expect(client.start({ ...request, cli: "gemini-cli" })).rejects.toMatchObject({
    code: "invalid_argument",
  });
  await expect(client.start({ ...request, args: ["--sandbox=false"] })).rejects.toMatchObject({
    code: "launch_failed",
  });
  expect(client.rows()).toHaveLength(3);
});

/** A working session on `web`, made `startOrder`-th by the backend. */
function session(runtimeId: string, startOrder: number): AgentRowView {
  return {
    key: { hostId: "web", instance: "tmux:1:1", runtimeId },
    cli: "claude-code",
    projectId: null,
    activity: "working",
    inputKind: null,
    question: null,
    askedMs: null,
    result: null,
    source: "hook",
    stale: false,
    changedMs: 1,
    confirmedMs: 1,
    attached: false,
    unseen: false,
    resultSerial: "0",
    cancelReport: 0,
    conversation: null,
    tracked: "hook",
    pane: null,
    startOrder: fakeStartOrder(startOrder),
  };
}

it("treats snapshots as baselines and emits only the attention attached to a row change", () => {
  const client = new EmittingAgents();
  const store = new AgentsStore(client);
  const marks: string[] = [];
  store.onAttention((row, edge) => marks.push(row.key.runtimeId + ":" + edge));
  store.start();
  const failed = {
    ...session("$1", 1),
    activity: "idle",
    result: "failed",
    resultSerial: "8",
    unseen: true,
  } as const;
  client.emit({ kind: "rows", rows: [failed] });
  client.emit({ kind: "row", row: { ...failed, unseen: false } });
  expect(marks).toEqual([]);
  client.emit({ kind: "row", row: { ...failed, resultSerial: "9" }, attention: "failed" });
  client.emit({ kind: "rows", rows: [failed] });
  expect(marks).toEqual(["$1:failed"]);
  store.dispose();
});

it.each(["failed", "completed"] as const)(
  "routes a %s edge to the layout that has not seen it",
  (result) => {
    const client = new EmittingAgents();
    const store = new AgentsStore(client);
    const marked: string[] = [];
    store.onAttention((_row, edge) => marked.push(store.device + ":" + edge));
    store.start();
    const row = { ...session("$1", 1), activity: "idle", result } as const;
    for (const device of ["desktop", "phone"] as const) {
      store.setDevice(device);
      client.emit({
        kind: "row",
        attention: result,
        row: { ...row, resultSerial: "1", unseen: true, phoneUnseen: false },
      });
      client.emit({
        kind: "row",
        attention: result,
        row: { ...row, resultSerial: "2", unseen: false, phoneUnseen: true },
      });
    }
    expect(marked).toEqual(["desktop:" + result, "phone:" + result]);
    store.dispose();
  },
);

describe("AgentsStore", () => {
  it("marks only the result shown in the selected device class", async () => {
    const client = new FakeAgents();
    const store = new AgentsStore(client);
    store.start();
    const { key } = session("$1", 1);
    client.restore(key, "claude-code");
    client.report(key, { activity: "idle", result: "completed", unseen: true });
    const unseen = () => store.getSnapshot().rows[0]!.unseen;
    expect(unseen()).toBe(true);
    store.setDevice("phone");
    expect(unseen()).toBe(true);
    await store.markShown(key, store.backendRows()[0]!.resultSerial);
    expect(unseen()).toBe(false);
    store.setDevice("desktop");
    expect(unseen()).toBe(true);
    store.dispose();
  });

  it("keeps a cancel local until fresh evidence, even before the send returns", async () => {
    const client = new FakeAgents();
    const desktop = new AgentsStore(client);
    const phone = new AgentsStore(client);
    desktop.start();
    phone.start();
    const { key } = session("$1", 1);
    client.restore(key, "claude-code");
    client.report(key, { activity: "needsInput", inputKind: "permission" });
    const id = agentKeyId(key);
    let delivered!: () => void;
    const deliver = client.cancel.bind(client);
    const send = vi.spyOn(client, "cancel").mockImplementation(async (target) => {
      await deliver(target);
      await new Promise<void>((resolve) => {
        delivered = resolve;
      });
    });
    const error = vi.fn<(reason: string) => void>();
    const pending = desktop.cancel(key, error);
    await desktop.cancel(key, error);
    client.attach(key);
    await client.seen(key);
    expect(send).toHaveBeenCalledTimes(1);
    expect(desktop.getSnapshot().groups.map((group) => group.id)).toEqual(["progress"]);
    expect(desktop.isCancelling(id)).toBe(true);
    expect(desktop.getSnapshot().needsInput).toBe(1);
    expect(phone.isCancelling(id)).toBe(false);
    expect(phone.getSnapshot().needsInput).toBe(1);
    // A fresh confirmation can repeat the permission prompt at the same timestamp.
    client.report(key, { activity: "needsInput", inputKind: "permission" });
    expect(desktop.isCancelling(id)).toBe(false);
    delivered();
    await pending;
    expect(desktop.getSnapshot().needsInput).toBe(1);
    expect(error).not.toHaveBeenCalled();
    desktop.dispose();
    phone.dispose();
  });

  it("reports a late send failure without ending a newer cancel", async () => {
    const client = new FakeAgents();
    const store = new AgentsStore(client);
    store.start();
    const { key } = session("$1", 1);
    client.restore(key, "codex");
    client.report(key, { activity: "working" });
    let failSend!: (error: Error) => void;
    const first = new Promise<void>((_resolve, reject) => {
      failSend = reject;
    });
    vi.spyOn(client, "cancel").mockReturnValueOnce(first);
    const error = vi.fn<(reason: string) => void>();
    try {
      const pending = store.cancel(key, error);
      client.report(key, { activity: "needsInput", inputKind: "permission" });
      expect(store.isCancelling(agentKeyId(key))).toBe(false);
      await store.cancel(key, error);
      failSend(new Error("No key was sent"));
      await pending;
      expect(error).toHaveBeenCalledExactlyOnceWith("No key was sent");
      expect(store.isCancelling(agentKeyId(key))).toBe(true);
    } finally {
      store.dispose();
    }
  });

  it("explains a cancel timeout and restores the evidenced status", async () => {
    vi.useFakeTimers();
    const client = new FakeAgents();
    const store = new AgentsStore(client);
    try {
      store.start();
      const { key } = session("$1", 1);
      client.restore(key, "claude-code");
      client.report(key, { activity: "needsInput", inputKind: "permission" });
      const reason = vi.fn<(message: string) => void>();
      await store.cancel(key, reason);
      vi.advanceTimersByTime(9_999);
      expect(store.isCancelling(agentKeyId(key))).toBe(true);
      vi.advanceTimersByTime(1);
      expect(store.isCancelling(agentKeyId(key))).toBe(false);
      expect(store.getSnapshot().rows[0]).toMatchObject({ activity: "needsInput", result: null });
      expect(reason).toHaveBeenCalledWith(
        "Cancel not confirmed: no response from the agent within 10 seconds",
      );
    } finally {
      store.dispose();
      vi.useRealTimers();
    }
  });

  it("takes every row the fake streams and groups them", async () => {
    const fake = new FakeAgents();
    const store = new AgentsStore(fake);
    store.start();
    await settle();
    expect(store.getSnapshot().rows).toEqual([]);

    fake.trackHooks(null);
    const a = await fake.start({
      hostId: null,
      cli: "claude",
      args: [],
      projectId: null,
      folder: null,
      executable: null,
    });
    const b = await fake.start({
      hostId: null,
      cli: "codex",
      args: [],
      projectId: null,
      folder: null,
      executable: null,
    });
    fake.report(a, { activity: "working" });
    fake.report(b, { activity: "needsInput", inputKind: "permission" });
    await settle();

    const snap = store.getSnapshot();
    expect(snap.rows).toHaveLength(2);
    expect(snap.groups.map((group) => group.id)).toEqual(["attention", "progress"]);
    expect(snap.needsInput).toBe(1);
  });

  it("keeps a row's place when it changes only changedMs or stale", async () => {
    const fake = new FakeAgents();
    const store = new AgentsStore(fake);
    store.start();
    await settle();
    fake.trackHooks(null);
    const a = await fake.start({
      hostId: null,
      cli: "claude",
      args: [],
      projectId: null,
      folder: null,
      executable: null,
    });
    const b = await fake.start({
      hostId: null,
      cli: "codex",
      args: [],
      projectId: null,
      folder: null,
      executable: null,
    });
    fake.report(a, { activity: "working" });
    fake.report(b, { activity: "working" });
    await settle();
    const order = ids(store);
    const groupIds = store.getSnapshot().groups.map((group) => group.id);
    const firstRow = store.getSnapshot().groups[0]?.rows[0];

    fake.report(a, { stale: true });
    await settle();
    // The order and the groups are untouched; only the row object is swapped.
    expect(ids(store)).toEqual(order);
    expect(store.getSnapshot().groups.map((group) => group.id)).toEqual(groupIds);
    expect(store.getSnapshot().groups[0]?.rows[0]).not.toBe(firstRow);

    fake.report(a, { stale: false });
    await settle();
    expect(ids(store)).toEqual(order);
  });

  it("moves the input badge with the events", async () => {
    const fake = new FakeAgents();
    const store = new AgentsStore(fake);
    store.start();
    await settle();
    fake.trackHooks(null);
    const a = await fake.start({
      hostId: null,
      cli: "claude",
      args: [],
      projectId: null,
      folder: null,
      executable: null,
    });
    expect(store.getSnapshot().needsInput).toBe(0);
    fake.report(a, { activity: "needsInput", inputKind: "question" });
    await settle();
    expect(store.getSnapshot().needsInput).toBe(1);
    fake.report(a, { activity: "working", inputKind: null });
    await settle();
    expect(store.getSnapshot().needsInput).toBe(0);
  });

  it("stops the listener on dispose", async () => {
    const fake = new FakeAgents();
    const store = new AgentsStore(fake);
    store.start();
    await settle();
    fake.trackHooks(null);
    const a = await fake.start({
      hostId: null,
      cli: "claude",
      args: [],
      projectId: null,
      folder: null,
      executable: null,
    });
    fake.report(a, { activity: "working" });
    await settle();
    expect(store.getSnapshot().rows).toHaveLength(1);

    store.dispose();
    fake.report(a, { activity: "needsInput", inputKind: "permission" });
    await settle();
    // The listener is gone, so the snapshot is unchanged.
    expect(store.getSnapshot().rows[0]?.activity).toBe("working");
  });

  it("is not loaded before the first event", () => {
    const store = new AgentsStore(new FakeAgents());
    expect(store.getSnapshot().loaded).toBe(false);
    expect(store.getSnapshot().error).toBeUndefined();
  });

  it("calls the stop function at once when dispose ran before list resolved", async () => {
    let stops = 0;
    const client = new DeferredListAgents();
    const store = new AgentsStore(client);
    store.start();
    store.dispose();
    client.resolveList(() => {
      stops += 1;
    });
    await settle();
    expect(stops).toBe(1);
  });

  it("ignores events that arrive after dispose, even if the client keeps the listener", async () => {
    const client = new EmittingAgents();
    const store = new AgentsStore(client);
    store.start();
    await settle();
    const row: AgentRowView = {
      key: { hostId: null, instance: "tmux:1:1", runtimeId: "$1" },
      cli: "claude",
      projectId: null,
      activity: "working",
      inputKind: null,
      question: null,
      askedMs: null,
      result: null,
      source: null,
      stale: false,
      changedMs: 1,
      confirmedMs: 1,
      attached: false,
      unseen: false,
      resultSerial: "0",
      cancelReport: 0,
      conversation: null,
      tracked: "hook",
      pane: null,
      startOrder: fakeStartOrder(1),
    };
    client.emit({ kind: "row", row });
    await settle();
    expect(store.getSnapshot().rows[0]?.activity).toBe("working");

    store.dispose();
    client.emit({ kind: "row", row: { ...row, activity: "needsInput", inputKind: "permission" } });
    await settle();
    expect(store.getSnapshot().rows[0]?.activity).toBe("working");
  });

  it("lists the oldest start first when the snapshot sends the newer session first", async () => {
    const client = new EmittingAgents();
    const store = new AgentsStore(client);
    store.start();
    await settle();
    const older = session("$1", 1);
    const newer = session("$2", 2);
    // The native snapshot iterates a map: here it hands out the newer one first.
    client.emit({ kind: "rows", rows: [newer, older] });
    await settle();
    expect(ids(store)).toEqual([agentKeyId(older.key), agentKeyId(newer.key)]);
    // A view that fell behind gets every row again, in another order: the
    // list keeps the oldest start first.
    client.emit({ kind: "rows", rows: [older, newer] });
    client.emit({ kind: "rows", rows: [newer, older] });
    await settle();
    expect(ids(store)).toEqual([agentKeyId(older.key), agentKeyId(newer.key)]);
  });

  it("puts a list rejection in the snapshot instead of throwing", async () => {
    const store = new AgentsStore(new RejectingAgents());
    store.start();
    await settle();
    expect(store.getSnapshot().error).toBe("nope");
    expect(store.getSnapshot().loaded).toBe(true);
  });

  it("opens the stream again on Retry after a rejection, and only then", async () => {
    let fails = true;
    let lists = 0;
    class FlakyAgents extends FakeAgents {
      override list(): Promise<() => void> {
        lists += 1;
        return fails ? Promise.reject(new Error("nope")) : Promise.resolve(() => {});
      }
    }
    const store = new AgentsStore(new FlakyAgents());
    store.retry();
    expect(lists).toBe(0);
    store.start();
    await settle();
    fails = false;
    store.retry();
    expect(store.getSnapshot()).toMatchObject({ loaded: false, error: undefined });
    await settle();
    expect(lists).toBe(2);
    expect(store.getSnapshot().error).toBeUndefined();
    // The stream is open: Retry does nothing more.
    store.retry();
    expect(lists).toBe(2);
    store.dispose();
  });
});
