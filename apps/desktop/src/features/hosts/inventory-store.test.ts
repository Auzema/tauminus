// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { FAKE_SESSIONS, FakeSessionInventory } from "@/ipc/fake-inventory.ts";
import type {
  HostLinkClient,
  LinkView,
  SessionInventoryClient,
  SessionInventoryView,
} from "@/ipc/index.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";

import { InventoryStore, linkIsUp, rescanReason, scanSummary } from "./inventory-store.ts";

/** A link client the test drives: `emit` sends a status to every watcher of a host. */
class Links implements HostLinkClient {
  readonly watchers = new Map<string, Set<(link: LinkView) => void>>();
  readonly current = new Map<string, LinkView>();

  subscribe(id: string, status: (link: LinkView) => void): () => void {
    const set = this.watchers.get(id) ?? new Set();
    this.watchers.set(id, set);
    set.add(status);
    const now = this.current.get(id);
    if (now) status(now);
    return () => set.delete(status);
  }

  emit(id: string, link: LinkView): void {
    this.current.set(id, link);
    for (const watcher of this.watchers.get(id) ?? []) watcher(link);
  }

  reconnect = () => Promise.resolve();
  cancel = () => Promise.resolve();
  disable = () => Promise.resolve();
}

function fake(fail: (string | null)[] = []): FakeSessionInventory {
  const client = new FakeSessionInventory();
  client.script = () => ({ fail, delayMs: 0 });
  return client;
}

async function settle(): Promise<void> {
  for (let i = 0; i < 10; i++) {
    // oxlint-disable-next-line no-await-in-loop -- each turn lets the chained promises run
    await Promise.resolve();
  }
  await new Promise((resolve) => setTimeout(resolve, 0));
}

function view(scannedMs: number, names: string[] = []): SessionInventoryView {
  return {
    scanning: false,
    scannedMs,
    runtimes: [{ kind: "tmux", state: "running", version: "3.4" }],
    sessions: names.map((name, i) => ({
      runtime: "tmux",
      instance: "tmux:1:2",
      id: `$${i}`,
      witness: 1_700_000_000 + i,
      name,
      attached: 0,
      windows: [],
    })),
    skipped: 0,
    unassigned: null,
    new: 0,
    failure: null,
  };
}

describe("a failed scan keeps the last sessions", () => {
  it("shows the cause beside the sessions of the scan before, and clears it on success", async () => {
    const client = fake([null, "The host did not answer within 15 s"]);
    const store = new InventoryStore(client);
    await store.scan("web");
    expect(store.state("web").view?.sessions.map((s) => s.name)).toEqual(["build", "logs", "ops"]);
    expect(store.discovery("web")).toBeUndefined();

    await store.scan("web");
    expect(store.discovery("web")).toEqual({
      kind: "failed",
      message: "The host did not answer within 15 s",
    });
    expect(store.state("web").view?.sessions.map((s) => s.name)).toEqual(["build", "logs", "ops"]);
    expect(store.state("web").view?.scannedMs).not.toBeNull();

    // Retry runs the same scan and a good answer clears the cause.
    await store.scan("web");
    expect(store.discovery("web")).toBeUndefined();
  });

  it("keeps the last answer when the scan call itself does not answer", async () => {
    let calls = 0;
    const client: SessionInventoryClient = {
      get: () => Promise.resolve(view(0)),
      scan: () => {
        calls += 1;
        return calls === 2
          ? Promise.reject(new SessionCommandError({ code: "store_failed", message: "disk full" }))
          : Promise.resolve(view(5, ["build"]));
      },
    };
    const store = new InventoryStore(client);
    await store.scan("web");
    await store.scan("web");
    expect(store.state("web").view?.sessions.map((s) => s.name)).toEqual(["build"]);
    expect(store.discovery("web")).toEqual({ kind: "failed", message: "disk full" });
    await store.scan("web");
    expect(store.state("web").error).toBeUndefined();
  });

  it("asks the backend again when a scan was busy or the saved host changed under it", async () => {
    for (const code of ["busy", "cancelled"] as const) {
      let reads = 0;
      const client: SessionInventoryClient = {
        get: () => {
          reads += 1;
          return Promise.resolve(view(7, ["kept"]));
        },
        scan: () => Promise.reject(new SessionCommandError({ code, message: "x" })),
      };
      const store = new InventoryStore(client);
      // oxlint-disable-next-line no-await-in-loop -- one case settles before the next
      await store.scan("web");
      // oxlint-disable-next-line no-await-in-loop -- one case settles before the next
      await settle();
      expect(store.discovery("web")).toBeUndefined();
      expect(store.state("web").view?.sessions.map((s) => s.name)).toEqual(["kept"]);
      expect(reads).toBe(1);
    }
  });
});

describe("one scan per host", () => {
  it("joins a scan asked while one runs and shows Scanning meanwhile", async () => {
    let release: ((value: SessionInventoryView) => void) | undefined;
    let calls = 0;
    const client: SessionInventoryClient = {
      get: () => Promise.resolve(view(0)),
      scan: () => {
        calls += 1;
        return new Promise((resolve) => {
          release = resolve;
        });
      },
    };
    const store = new InventoryStore(client);
    const first = store.scan("web");
    const second = store.scan("web");
    expect(second).toBe(first);
    expect(calls).toBe(1);
    expect(store.discovery("web")).toEqual({ kind: "scanning" });
    release?.(view(9, ["a"]));
    await first;
    expect(store.discovery("web")).toBeUndefined();
    expect(store.state("web").scanning).toBe(false);
  });
});

describe("a scan runs after each connect", () => {
  it("scans when the link becomes usable, not while it stays usable, and again after a loss", async () => {
    const client = fake();
    const links = new Links();
    const store = new InventoryStore(client, links);
    store.sync(["web"]);
    for (const kind of ["idle", "connecting", "syncing"] as const) links.emit("web", { kind });
    await settle();
    expect(client.scans).toEqual([]);

    links.emit("web", { kind: "connected" });
    await settle();
    expect(client.scans).toEqual(["web"]);
    // Staying usable, or moving between the two usable states, scans nothing.
    links.emit("web", { kind: "stateUnavailable", reason: "x" });
    links.emit("web", { kind: "connected" });
    await settle();
    expect(client.scans).toEqual(["web"]);

    links.emit("web", { kind: "reconnecting", attempt: 1, retryAtMs: 5 });
    links.emit("web", { kind: "connected" });
    await settle();
    expect(client.scans).toEqual(["web", "web"]);
    links.emit("web", { kind: "disabled" });
    links.emit("web", { kind: "removed" });
    await settle();
    expect(client.scans).toHaveLength(2);
  });

  it("scans a host whose link is already usable when the tree first lists it", async () => {
    const client = fake();
    const links = new Links();
    links.emit("web", { kind: "connected" });
    const store = new InventoryStore(client, links);
    store.sync(["web"]);
    await settle();
    expect(client.scans).toEqual(["web"]);
    // Listing it again changes nothing.
    store.sync(["web"]);
    await settle();
    expect(client.scans).toEqual(["web"]);
  });

  it("stops following a host the tree drops and ignores what was still on its way", async () => {
    let release: ((value: SessionInventoryView) => void) | undefined;
    const client: SessionInventoryClient = {
      get: () => Promise.resolve(view(0)),
      scan: () =>
        new Promise((resolve) => {
          release = resolve;
        }),
    };
    const links = new Links();
    const store = new InventoryStore(client, links);
    store.sync(["web"]);
    links.emit("web", { kind: "connected" });
    await settle();
    expect(store.state("web").scanning).toBe(true);
    store.sync([]);
    expect(links.watchers.get("web")?.size).toBe(0);
    expect(store.state("web").view).toBeUndefined();
    release?.(view(5, ["late"]));
    await settle();
    expect(store.state("web").view).toBeUndefined();
    expect(store.getSnapshot().size).toBe(0);
  });

  it("notes the summary of a Rescan and not of a scan after connect", async () => {
    const notes: string[] = [];
    const store = new InventoryStore(fake(), undefined, (message) => notes.push(message));
    await store.scan("web");
    expect(notes).toEqual([]);
    await store.scan("web", { label: "web-1" });
    expect(notes).toEqual(["web-1: tmux 3.4, 3 sessions; 0 new, 3 unassigned"]);
  });
});

/** A client whose reads and scans are answered when the test says. */
class Gated implements SessionInventoryClient {
  readonly reads: ((v: SessionInventoryView) => void)[] = [];
  readonly scans: ((v: SessionInventoryView) => void)[] = [];
  get(): Promise<SessionInventoryView> {
    return new Promise((resolve) => this.reads.push(resolve));
  }
  scan(): Promise<SessionInventoryView> {
    return new Promise((resolve) => this.scans.push(resolve));
  }
}

type Step = "readStart" | "readEnd" | "scanStart" | "scanEnd";
const STEPS: readonly Step[] = ["readStart", "readEnd", "scanStart", "scanEnd"];

function orders(length: number): Step[][] {
  let all: Step[][] = [[]];
  let frontier: Step[][] = [[]];
  for (let i = 0; i < length; i++) {
    frontier = frontier.flatMap((order) => STEPS.map((step) => order.concat(step)));
    all = all.concat(frontier);
  }
  return all;
}

/** Lets every promise the store chained run, without a timer. */
async function flush(): Promise<void> {
  for (let i = 0; i < 20; i++) {
    // oxlint-disable-next-line no-await-in-loop -- each turn lets the chained promises run
    await Promise.resolve();
  }
}

interface PendingRead {
  readonly release: (v: SessionInventoryView) => void;
  /** The backend's number when the read started: what a late answer carries. */
  readonly started: number;
  /** A scan started or ended while the read was out. */
  overlapped: boolean;
}

describe("every order of reads and scans over one host", () => {
  it("never shows sessions older than a scan that ended", async () => {
    // The backend's truth is a number that grows when a scan ends. A read
    // answers with the number it had at its start (a stale answer that arrives
    // late); a scan answers with the new number. The tree must show the
    // largest number that any scan answered or any read that overlapped no scan
    // answered.
    let count = 0;
    for (const order of orders(6)) {
      count += 1;
      const client = new Gated();
      const store = new InventoryStore(client);
      const label = order.join(" > ");
      let truth = 0;
      let scanning = false;
      let expected = 0;
      const reads: PendingRead[] = [];
      for (const step of order) {
        if (step === "readStart") {
          void store.read("web");
          reads.push({
            release: client.reads[client.reads.length - 1]!,
            started: truth,
            // A read that starts inside a scan carries what the last scan left.
            overlapped: false,
          });
        } else if (step === "readEnd") {
          const next = reads.shift();
          if (!next) continue;
          next.release(view(next.started));
          // oxlint-disable-next-line no-await-in-loop -- the next step follows the settled one
          await flush();
          if (!next.overlapped) expected = Math.max(expected, next.started);
        } else if (step === "scanStart") {
          if (scanning) continue;
          scanning = true;
          for (const read of reads) read.overlapped = true;
          void store.scan("web");
        } else {
          if (!scanning) continue;
          scanning = false;
          truth += 1;
          for (const read of reads) read.overlapped = true;
          client.scans[client.scans.length - 1]!(view(truth));
          // oxlint-disable-next-line no-await-in-loop -- the next step follows the settled one
          await flush();
          expected = Math.max(expected, truth);
        }
        expect({
          order: label,
          shown: store.state("web").view?.scannedMs ?? 0,
          scanning: store.state("web").scanning,
        }).toEqual({ order: label, shown: expected, scanning });
      }
    }
    expect(count).toBe(1 + 4 + 16 + 64 + 256 + 1024 + 4096);
  }, 60_000);
});

describe("what the tree says", () => {
  it("names a usable link", () => {
    expect(linkIsUp({ kind: "connected" })).toBe(true);
    expect(linkIsUp({ kind: "stateUnavailable", reason: "x" })).toBe(true);
    expect(linkIsUp({ kind: "idle" })).toBe(false);
    expect(linkIsUp(undefined)).toBe(false);
  });

  it("gives Rescan sessions a reason for every state it cannot run in", () => {
    const states: LinkView[] = [
      { kind: "idle" },
      { kind: "connecting" },
      { kind: "syncing" },
      { kind: "reconnecting", attempt: 1, retryAtMs: null },
      { kind: "needsAttention", reason: "x", retryAtMs: null },
      { kind: "unreachable", sinceMs: null, reason: "x" },
      { kind: "disabled" },
      { kind: "removed" },
    ];
    const reasons = states.map((link) => rescanReason(link, false));
    expect(reasons.every((reason) => typeof reason === "string" && reason.length > 0)).toBe(true);
    expect(new Set(reasons).size).toBeGreaterThan(5);
    expect(rescanReason(undefined, false)).toBe("Connect to this host first");
    expect(rescanReason({ kind: "connected" }, false)).toBeUndefined();
    expect(rescanReason({ kind: "stateUnavailable", reason: "x" }, false)).toBeUndefined();
    // A running scan wins over a usable link.
    expect(rescanReason({ kind: "connected" }, true)).toBe(
      "A scan of this host is already running",
    );
  });

  it("writes the summary the way the reference does", () => {
    const base = view(1, ["a", "b"]);
    expect(scanSummary("web-1", { ...base, new: 1, unassigned: 2 })).toBe(
      "web-1: tmux 3.4, 2 sessions; 1 new, 2 unassigned",
    );
    expect(scanSummary("web-1", { ...base, sessions: [], runtimes: [] })).toBe(
      "web-1: no tmux, 0 sessions; 0 new",
    );
    expect(
      scanSummary("web-1", {
        ...base,
        sessions: base.sessions.slice(0, 1),
        runtimes: [{ kind: "tmux", state: "notRunning", version: "3.4" }],
        unassigned: 0,
      }),
    ).toBe("web-1: tmux 3.4 (no server), 1 session; 0 new, 0 unassigned");
    expect(FAKE_SESSIONS).toHaveLength(3);
  });
});
