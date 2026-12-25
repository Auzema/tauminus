// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/* oxlint-disable no-await-in-loop -- each step of these tests settles before the next */

import { afterEach, describe, expect, it, vi } from "vitest";

import type {
  ObservedAgentChangeView,
  ObservedAgentEventView,
  ObservedAgentView,
} from "@/ipc/index.ts";
import { FakeObservedSessions } from "@/ipc/fake-observed-sessions.ts";
import { OBSERVED_AGENT_FIXTURES } from "@/ipc/observed-agent-fixtures.ts";

import { MAX_BUFFERED, ObservedAgentsStore } from "./observed-store.ts";

function row(
  observationId: string,
  sessionId: string,
  generation: number,
  revision: number,
  cliId = "codex",
): ObservedAgentView {
  return {
    observationId,
    sessionId,
    generation,
    cliId,
    activity: "unknown",
    inputKind: null,
    result: null,
    source: null,
    stale: false,
    revision,
  };
}

const upsert = (seq: number, r: ObservedAgentView): ObservedAgentChangeView => ({
  kind: "upsert",
  seq,
  row: r,
});
const removed = (seq: number, observationId: string): ObservedAgentChangeView => ({
  kind: "removed",
  seq,
  observationId,
});

const fixture = (name: string) => {
  const found = OBSERVED_AGENT_FIXTURES.find((f) => f.name === name);
  if (!found) throw new Error(`no fixture ${name}`);
  return found;
};

/** Lets the store's awaited calls settle. */
const settle = () => new Promise((resolve) => setTimeout(resolve, 0));

async function started(fake = new FakeObservedSessions().passive()) {
  const store = new ObservedAgentsStore(fake);
  await store.start();
  return { fake, store };
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("ObservedAgentsStore (#1047)", () => {
  it("subscribes before it takes the snapshot", async () => {
    const fake = new FakeObservedSessions().passive();
    const order: string[] = [];
    const watch = fake.watch.bind(fake);
    const snapshot = fake.snapshot.bind(fake);
    vi.spyOn(fake, "watch").mockImplementation((onEvent) => {
      order.push("watch");
      return watch(onEvent);
    });
    vi.spyOn(fake, "snapshot").mockImplementation(() => {
      order.push("snapshot");
      return snapshot();
    });
    const store = new ObservedAgentsStore(fake);
    await store.start();
    await store.start();
    expect(order).toEqual(["watch", "snapshot"]);
  });

  it.each(OBSERVED_AGENT_FIXTURES.map((f) => [f.name, f] as const))(
    "follows %s to the snapshot's end, with no duplicate rows",
    async (_name, f) => {
      const { fake, store } = await started();
      for (const change of f.changes) fake.send(change);
      expect(store.rows()).toEqual(f.end.rows);
      for (const badge of f.end.badges)
        expect(store.pane(badge.sessionId)).toEqual({ kind: "badge", cliId: badge.cliId });
      // Replaying the whole stream again changes nothing.
      for (const change of f.changes) fake.send(change);
      expect(store.rows()).toEqual(f.end.rows);
    },
  );

  it("gives the views the same rows until a change, then the new ones (#1048)", async () => {
    const { fake, store } = await started();
    const before = store.getRows();
    expect(before).toEqual([]);
    expect(store.getRows()).toBe(before);
    fake.send(upsert(1, row("1", "7", 1, 1)));
    const after = store.getRows();
    expect(after).not.toBe(before);
    expect(after).toEqual([row("1", "7", 1, 1)]);
    expect(Object.isFrozen(after)).toBe(true);
    expect(store.getRows()).toBe(after);
    store.stop();
    expect(store.getRows()).toEqual([]);
  });

  it("reconciles changes buffered during the snapshot against its watermark", async () => {
    const fake = new FakeObservedSessions().passive();
    fake.holdSnapshots = true;
    const store = new ObservedAgentsStore(fake);
    const starting = store.start();
    await settle();
    // Sent while the snapshot loads: 1 and 2 are in it, 3 is not.
    fake.send(upsert(1, row("o1", "1", 1, 1)), upsert(2, row("o1", "1", 1, 2)));
    fake.current = { watermark: 2, rows: [row("o1", "1", 1, 2)], badges: [] };
    fake.send(upsert(3, row("o1", "1", 1, 3)));
    expect(store.rows()).toEqual([]);
    fake.releaseSnapshot();
    await starting;
    expect(store.rows()).toEqual([row("o1", "1", 1, 3)]);
    expect(fake.calls.snapshot).toBe(1);
  });

  it("drops a run removed during the snapshot, whichever side of the watermark", async () => {
    for (const watermark of [1, 2]) {
      const fake = new FakeObservedSessions().passive();
      fake.holdSnapshots = true;
      const store = new ObservedAgentsStore(fake);
      const starting = store.start();
      await settle();
      fake.send(upsert(1, row("o1", "1", 1, 1)));
      fake.send(removed(2, "o1"));
      fake.current =
        watermark === 1
          ? { watermark: 1, rows: [row("o1", "1", 1, 1)], badges: [] }
          : { watermark: 2, rows: [], badges: [] };
      fake.releaseSnapshot();
      await starting;
      expect(store.rows(), `watermark ${watermark}`).toEqual([]);
      expect(store.pane("1")).toBeUndefined();
    }
  });

  it("never brings back a run after a late upsert", async () => {
    const { fake, store } = await started();
    fake.send(upsert(1, row("o1", "1", 1, 1, "claude-code")));
    fake.send(removed(2, "o1"));
    fake.send(upsert(3, row("o2", "1", 2, 1, "codex")));
    fake.send(upsert(4, row("o1", "1", 1, 5, "claude-code")));
    expect(store.rows().map((r) => r.cliId)).toEqual(["codex"]);
    // A duplicate and an older revision change nothing either.
    fake.send(upsert(3, row("o2", "1", 2, 1, "codex")));
    fake.send(upsert(5, row("o2", "1", 2, 1, "claude-code")));
    expect(store.pane("1")).toEqual({ kind: "run", row: row("o2", "1", 2, 1, "codex") });
  });

  it("loads one snapshot again for any number of gaps while one loads", async () => {
    const { fake, store } = await started();
    fake.holdSnapshots = true;
    fake.emit({ kind: "gap" });
    fake.emit({ kind: "gap" });
    fake.emit({ kind: "gap" });
    await settle();
    expect(fake.calls.snapshot).toBe(2);
    fake.current = { watermark: 7, rows: [row("o3", "2", 4, 1)], badges: [] };
    fake.releaseSnapshot();
    await settle();
    // The gaps during the first reload ask for exactly one more.
    expect(fake.calls.snapshot).toBe(3);
    fake.releaseSnapshot();
    await settle();
    expect(fake.calls.snapshot).toBe(3);
    expect(store.rows()).toEqual([row("o3", "2", 4, 1)]);
  });

  it("loads a snapshot again on a hole in the numbers", async () => {
    const { fake, store } = await started();
    fake.send(upsert(1, row("o1", "1", 1, 1)));
    fake.current = { watermark: 3, rows: [row("o1", "1", 1, 3)], badges: [] };
    fake.send(upsert(3, row("o1", "1", 1, 3)));
    await settle();
    expect(fake.calls.snapshot).toBe(2);
    expect(store.rows()).toEqual([row("o1", "1", 1, 3)]);
  });

  it("reconnects with a new subscription and ignores the old one", async () => {
    const fake = new FakeObservedSessions().passive();
    const listeners: ((event: ObservedAgentEventView) => void)[] = [];
    const watch = fake.watch.bind(fake);
    vi.spyOn(fake, "watch").mockImplementation((onEvent) => {
      listeners.push(onEvent);
      return watch(onEvent);
    });
    const store = new ObservedAgentsStore(fake);
    await store.start();
    fake.send(upsert(1, row("o1", "1", 1, 1)));
    fake.current = { watermark: 4, rows: [row("o2", "2", 3, 1)], badges: [] };
    await store.reconnect();
    expect(fake.calls.watch).toBe(2);
    expect(fake.calls.release).toEqual([0]);
    expect(fake.subscribers).toBe(1);
    expect(store.rows()).toEqual([row("o2", "2", 3, 1)]);
    // What the old subscription had in flight arrives late and changes nothing.
    listeners[0]?.({ kind: "changes", changes: [upsert(5, row("o9", "9", 1, 1))] });
    listeners[0]?.({ kind: "gap" });
    await settle();
    expect(store.rows()).toEqual([row("o2", "2", 3, 1)]);
    expect(fake.calls.snapshot).toBe(2);
  });

  it("drops every row and its subscription on stop, and ignores what follows", async () => {
    const { fake, store } = await started();
    const changed = vi.fn<() => void>();
    store.subscribe(changed);
    fake.send(upsert(1, row("o1", "1", 1, 1)), {
      kind: "badge",
      seq: 2,
      sessionId: "2",
      cliId: "pi",
    });
    store.stop();
    await settle();
    expect(fake.subscribers).toBe(0);
    expect(fake.calls.release).toEqual([0]);
    expect(store.rows()).toEqual([]);
    expect(store.pane("1")).toBeUndefined();
    expect(store.pane("2")).toBeUndefined();
    fake.send(upsert(3, row("o1", "1", 1, 2)));
    expect(store.rows()).toEqual([]);
    expect(changed).toHaveBeenCalledTimes(2);
    // Started again, it subscribes once more and loads a new snapshot.
    await store.start();
    expect([fake.subscribers, fake.calls.snapshot]).toEqual([1, 2]);
  });

  it("shows a badge only where no run is, and never as a row", async () => {
    const { fake, store } = await started();
    fake.send({ kind: "badge", seq: 1, sessionId: "6", cliId: "gemini-cli" });
    expect(store.pane("6")).toEqual({ kind: "badge", cliId: "gemini-cli" });
    expect(store.rows()).toEqual([]);
    fake.send(
      { kind: "badge", seq: 2, sessionId: "6", cliId: null },
      upsert(3, row("o1", "6", 1, 1, "claude-code")),
    );
    expect(store.pane("6")?.kind).toBe("run");
  });

  it("loads again when it falls far behind during a snapshot", async () => {
    const fake = new FakeObservedSessions().passive();
    fake.holdSnapshots = true;
    const store = new ObservedAgentsStore(fake);
    const starting = store.start();
    await settle();
    for (let seq = 1; seq <= MAX_BUFFERED + 1; seq += 1)
      fake.send(upsert(seq, row("o1", "1", 1, seq)));
    const last = MAX_BUFFERED + 1;
    fake.current = { watermark: last, rows: [row("o1", "1", 1, last)], badges: [] };
    fake.releaseSnapshot();
    await settle();
    fake.releaseSnapshot();
    await starting;
    await settle();
    expect(fake.calls.snapshot).toBe(2);
    expect(store.rows()).toEqual([row("o1", "1", 1, last)]);
  });

  it("tells a failed read from no runs, and reads again on the next change", async () => {
    const fake = new FakeObservedSessions().passive();
    fake.failSnapshot = true;
    const { store } = await started(fake);
    expect(store.readState).toBe("failed");
    expect(store.rows()).toEqual([]);
    // The backend sends again: the store reads again, with no gap and no timer.
    fake.failSnapshot = false;
    fake.current = { watermark: 1, rows: [row("o1", "1", 1, 1)], badges: [] };
    fake.send(upsert(2, row("o2", "2", 1, 1)));
    await settle();
    expect(store.readState).toBe("live");
    expect(store.rows()).toEqual([row("o1", "1", 1, 1), row("o2", "2", 1, 1)]);
    expect(fake.calls.snapshot).toBe(2);
  });

  it("keeps the last rows through a failed read and loads again at a gap", async () => {
    const { fake, store } = await started();
    fake.send(upsert(1, row("o1", "1", 1, 1)));
    fake.failSnapshot = true;
    fake.emit({ kind: "gap" });
    await settle();
    expect(store.readState).toBe("failed");
    expect(store.rows()).toEqual([row("o1", "1", 1, 1)]);
    fake.failSnapshot = false;
    fake.current = { watermark: 3, rows: [], badges: [] };
    fake.emit({ kind: "gap" });
    await settle();
    expect([store.readState, store.rows()]).toEqual(["live", []]);
  });

  it("says a subscription that failed is not loading, and claims no pane", async () => {
    const fake = new FakeObservedSessions().passive();
    fake.detectors.set("1", { detector: "observer" });
    vi.spyOn(fake, "watch").mockRejectedValueOnce(new Error("limit"));
    const store = new ObservedAgentsStore(fake);
    expect(store.readState).toBe("off");
    await store.start();
    expect(store.readState).toBe("failed");
    // No stream would mark the pane: it keeps the legacy path.
    expect(await store.detector("1")).toEqual({ detector: "legacy", reason: "disabled" });
    await store.reconnect();
    expect(store.readState).toBe("live");
    expect(await store.detector("1")).toEqual({ detector: "observer" });
    store.stop();
    expect(store.readState).toBe("off");
  });

  it("sets no timer and writes no storage", async () => {
    vi.useFakeTimers();
    // The Node project has no Web Storage: a stub records any write.
    const setItem = vi.fn<(key: string, value: string) => void>();
    const storage = {
      setItem,
      getItem: () => null,
      removeItem: vi.fn<(key: string) => void>(),
      clear: vi.fn<() => void>(),
    };
    vi.stubGlobal("localStorage", storage);
    vi.stubGlobal("sessionStorage", storage);
    const fake = new FakeObservedSessions().passive();
    const store = new ObservedAgentsStore(fake);
    await store.start();
    fake.send(upsert(1, row("o1", "1", 1, 1)));
    fake.emit({ kind: "gap" });
    await vi.runAllTimersAsync();
    expect(vi.getTimerCount()).toBe(0);
    expect(setItem).not.toHaveBeenCalled();
    store.stop();
    vi.unstubAllGlobals();
  });

  it.each([
    ["a reconnect", (store: ObservedAgentsStore) => store.reconnect()],
    [
      "a stop and a start",
      (store: ObservedAgentsStore) => {
        store.stop();
        return store.start();
      },
    ],
  ])("loads again after %s while a snapshot loads", async (_, again) => {
    const fake = new FakeObservedSessions().passive();
    fake.holdSnapshots = true;
    const store = new ObservedAgentsStore(fake);
    void store.start();
    await settle();
    expect(fake.calls.snapshot).toBe(1);
    void again(store);
    await settle();
    fake.holdSnapshots = false;
    fake.releaseSnapshot();
    await settle();
    fake.send(upsert(1, row("o1", "1", 1, 1)));
    await settle();
    expect(store.readState).toBe("live");
    expect(fake.calls.snapshot).toBe(2);
    expect(store.rows()).toHaveLength(1);
    store.stop();
  });

  it("reads again for a gap that came while a failing snapshot loaded", async () => {
    const fake = new FakeObservedSessions().passive();
    fake.holdSnapshots = true;
    const store = new ObservedAgentsStore(fake);
    void store.start();
    await settle();
    fake.emit({ kind: "gap" });
    fake.failSnapshot = true;
    fake.releaseSnapshot();
    await settle();
    // The failed read gave way to the one the gap queued.
    expect(fake.calls.snapshot).toBe(2);
    fake.failSnapshot = false;
    fake.current = { watermark: 4, rows: [row("o1", "1", 1, 1)], badges: [] };
    fake.releaseSnapshot();
    await settle();
    expect(store.readState).toBe("live");
    expect(store.rows().map((r) => r.observationId)).toEqual(["o1"]);
    store.stop();
  });

  it("drops a load queued for a subscription a failed reconnect replaced", async () => {
    const fake = new FakeObservedSessions().passive();
    fake.holdSnapshots = true;
    const store = new ObservedAgentsStore(fake);
    void store.start();
    await settle();
    fake.emit({ kind: "gap" });
    vi.spyOn(fake, "watch").mockRejectedValueOnce(new Error("limit"));
    await store.reconnect();
    fake.holdSnapshots = false;
    fake.releaseSnapshot();
    await settle();
    expect(fake.calls.snapshot).toBe(1);
    expect(store.readState).toBe("failed");
    store.stop();
  });

  it("asks no detector while the observer's switch is off", async () => {
    const fake = new FakeObservedSessions();
    const store = new ObservedAgentsStore(fake);
    await store.start();
    for (const session of ["1", "2", "3"])
      expect(await store.detector(session)).toEqual({ detector: "legacy", reason: "disabled" });
    expect([fake.calls.detector, fake.calls.capability]).toEqual([0, 1]);

    const passive = new FakeObservedSessions().passive();
    passive.detectors.set("1", { detector: "observer" });
    const on = new ObservedAgentsStore(passive);
    await on.start();
    expect(await on.detector("1")).toEqual({ detector: "observer" });
    expect(await on.detector("2")).toBeNull();
    on.stop();
    expect(await on.detector("1")).toEqual({ detector: "legacy", reason: "disabled" });
  });

  it("reads the capability again after a failed read", async () => {
    const fake = new FakeObservedSessions().passive();
    const store = new ObservedAgentsStore(fake);
    const read = vi.spyOn(fake, "capability").mockRejectedValueOnce(new Error("lost"));
    expect(await store.capability()).toBeUndefined();
    expect(await store.capability()).toEqual({ status: "supported" });
    expect(await store.capability()).toEqual({ status: "supported" });
    expect(read).toHaveBeenCalledTimes(2);
  });

  it("follows a managed takeover and a rebind exactly", async () => {
    const { fake, store } = await started();
    for (const change of fixture("managed-takeover").changes) fake.send(change);
    expect(store.pane("3".padStart(32, "0"))).toBeUndefined();
    const rebind = fixture("reconnect");
    const next = await started();
    for (const change of rebind.changes) next.fake.send(change);
    expect(next.store.pane("4".padStart(32, "0"))).toBeUndefined();
    expect(next.store.pane("5".padStart(32, "0"))?.kind).toBe("run");
    expect(next.store.rows()).toHaveLength(1);
  });
});
