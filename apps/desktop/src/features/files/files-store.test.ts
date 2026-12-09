// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";

import { fakeFiles } from "@/ipc/fake-files.ts";
import { SessionCommandError } from "@/ipc/sessions.ts";
import type { TransferAck, TransferView } from "@/ipc/index.ts";

import { FilesStore, joinPath, modeText, parseMode, sorted } from "./files-store.ts";

async function opened(): Promise<FilesStore> {
  const store = new FilesStore(fakeFiles(), "db", () => {});
  await store.open();
  return store;
}

describe("FilesStore", () => {
  it("slows idle status reads, discovers external work, and resumes fast reads after a queue action", async () => {
    vi.useFakeTimers();
    try {
      const client = fakeFiles({ historyKeep: 0, steps: 5, tickMs: 1000 });
      const reads = vi.spyOn(client, "transfers");
      const ack = vi.spyOn(client, "ackTransfers");
      const queue = new FilesStore(client, "", () => {});
      const stop = queue.watchQueue(false);
      await vi.advanceTimersByTimeAsync(9000);
      expect(reads).toHaveBeenCalledTimes(1);

      const session = await client.open("db", async () => ({ kind: "cancel" }));
      const id = await client.upload(session.id, "/home/me/notes.txt", "/home/ops", false);
      await vi.advanceTimersByTimeAsync(1000);
      expect(kinds(queue)).toEqual(["transferring"]);
      await vi.advanceTimersByTimeAsync(1000);
      expect(reads).toHaveBeenCalledTimes(3);

      await queue.pause(id);
      const paused = reads.mock.calls.length;
      await vi.advanceTimersByTimeAsync(5000);
      expect(reads).toHaveBeenCalledTimes(paused);
      await queue.resume(id);
      await vi.advanceTimersByTimeAsync(5000);
      expect(kinds(queue)).toEqual(["completed"]);
      const finished = reads.mock.calls.length;
      await vi.advanceTimersByTimeAsync(5000);
      expect(reads).toHaveBeenCalledTimes(finished);
      expect(ack).not.toHaveBeenCalled();

      stop();
      await vi.advanceTimersByTimeAsync(15000);
      expect(reads).toHaveBeenCalledTimes(finished);
      await client.close(session.id);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps an unseen completion for the queue at zero history and delivers changed snapshots once", async () => {
    vi.useFakeTimers();
    try {
      const client = fakeFiles({ historyKeep: 0, steps: 2, tickMs: 25 });
      const queue = new FilesStore(client, "", () => {});
      const stop = queue.watchQueue(false);
      await vi.advanceTimersByTimeAsync(0);
      const session = await client.open("db", async () => ({
        kind: "trustHostKey",
        remember: false,
      }));
      const id = await client.upload(session.id, "/home/me/notes.txt", "/home/ops", false);
      await vi.advanceTimersByTimeAsync(10_000);
      expect(queue.getSnapshot().transfers.map((row) => row.status.kind)).toEqual(["completed"]);
      const unchanged = queue.getSnapshot().transfers;
      await queue.refreshQueue();
      expect(queue.getSnapshot().transfers).toBe(unchanged);
      expect((await client.transfers()).map((row) => row.id)).toEqual([id]);
      const hide = queue.watchQueue(true);
      await vi.advanceTimersByTimeAsync(0);
      expect(await client.transfers()).toEqual([]);
      hide();
      stop();
      await client.close(session.id);
    } finally {
      vi.useRealTimers();
    }
  });
  it("coalesces progress within 100 ms per job and publishes a failure immediately", async () => {
    vi.useFakeTimers();
    try {
      const client = fakeFiles({ tickMs: 30000 });
      const session = await client.open("db", async () => ({ kind: "cancel" }));
      const id = await client.upload(session.id, "/home/me/notes.txt", "/home/ops", false);
      const [initial] = await client.transfers();
      if (!initial) throw new Error("Upload was not queued");
      let current: TransferView = { ...initial, status: { kind: "transferring" }, done: 1 };
      vi.spyOn(client, "transfers").mockImplementation(async () => [current]);
      const queue = new FilesStore(client, "", () => {});
      const stop = queue.watchQueue(false);
      await vi.advanceTimersByTimeAsync(0);
      const first = queue.getSnapshot().transfers[0];
      current = { ...current, done: 2, revision: current.revision + 1 };
      await vi.advanceTimersByTimeAsync(99);
      await queue.refreshQueue();
      expect(queue.getSnapshot().transfers[0]).toBe(first);
      await vi.advanceTimersByTimeAsync(1);
      await queue.refreshQueue();
      expect(queue.getSnapshot().transfers[0]?.done).toBe(2);
      current = {
        ...current,
        status: { kind: "failed", reason: "host disconnected" },
        revision: current.revision + 1,
      };
      await queue.refreshQueue();
      expect(queue.getSnapshot().transfers[0]?.status).toEqual(current.status);
      stop();
      await client.cancel(id);
      await client.close(session.id);
    } finally {
      vi.useRealTimers();
    }
  });
  it("reports a failed queue read and recovers when the status bar reads again", async () => {
    vi.useFakeTimers();
    try {
      const client = fakeFiles();
      vi.spyOn(client, "transfers").mockRejectedValueOnce(new Error("service unavailable"));
      const queue = new FilesStore(client, "", () => {});
      const stop = queue.watchQueue(false);
      await vi.advanceTimersByTimeAsync(0);
      expect(queue.getSnapshot().queueRead).toEqual({ error: "service unavailable" });
      await vi.advanceTimersByTimeAsync(1000);
      expect(queue.getSnapshot().queueRead).toBe("ready");
      stop();
    } finally {
      vi.useRealTimers();
    }
  });
  it("keeps the remote session usable when this computer has no home folder", async () => {
    const client = fakeFiles();
    vi.spyOn(client, "localHome").mockRejectedValue(new Error("no home folder"));
    const close = vi.spyOn(client, "close");
    const store = new FilesStore(client, "db", () => {});
    try {
      await store.open();
      expect(store.getSnapshot()).toMatchObject({
        status: "open",
        remote: { path: "/home/ops" },
        local: { error: "no home folder" },
      });
      expect(store.session).toBeDefined();
    } finally {
      store.close();
    }
    expect(close).toHaveBeenCalledOnce();
  });

  it("closes a detached session after its last copy releases it, even after reopening", async () => {
    const client = fakeFiles();
    const close = vi.spyOn(client, "close");
    const store = new FilesStore(client, "db", () => {});
    await store.open();
    const original = store.session;
    const first = store.retainSession(original);
    const second = store.retainSession(original);
    store.close();
    expect(store.session).toBeUndefined();
    expect(store.getSnapshot().status).toBe("closed");
    await store.open();
    const replacement = store.session;
    expect(replacement).not.toBe(original);
    expect(() => store.retainSession(original)).toThrow("Connect to browse");
    first();
    expect(close).not.toHaveBeenCalled();
    second();
    expect(close.mock.calls).toEqual([[original]]);
    expect(store.session).toBe(replacement);
    store.close();
    expect(close.mock.calls).toEqual([[original], [replacement]]);
  });

  it("ignores a deferred vault unlock after the user leaves the pane", async () => {
    const client = fakeFiles();
    const open = vi
      .spyOn(client, "open")
      .mockRejectedValueOnce(
        new SessionCommandError({ code: "vault_locked", message: "Vault locked" }),
      );
    const unlock = vi.fn<(retry: () => void) => void>();
    const store = new FilesStore(client, "db", unlock);
    await store.open();
    expect(unlock).toHaveBeenCalledOnce();
    store.close();
    unlock.mock.calls[0]![0]();
    expect(open).toHaveBeenCalledTimes(1);
  });

  it("keeps simultaneous MFA retries independent, including withdrawal and closing", async () => {
    const client = fakeFiles({ tickMs: 10, steps: 2, failOnce: ["app.log", "notes.txt"] });
    const session = await client.open("db", async () => ({ kind: "cancel" }));
    const ids = [
      await client.download(session.id, "/home/ops/app.log", "/home/me", true),
      await client.upload(session.id, "/home/me/notes.txt", "/home/ops", true),
    ];
    await vi.waitFor(async () =>
      expect((await client.transfers()).map((r) => r.status.kind)).toEqual(["failed", "failed"]),
    );
    const queue = new FilesStore(client, "", () => {});
    await queue.openQueue();
    const requeue = client.retry.bind(client);
    const seen: number[] = [];
    const signals = new Map<number, AbortController>();
    vi.spyOn(client, "retry").mockImplementation(async (id, ask) => {
      const withdrawn = new AbortController();
      signals.set(id, withdrawn);
      const answer = await ask({ kind: "password", endpoint: String(id) }, withdrawn.signal);
      if (answer.kind === "cancel") return;
      expect(answer).toEqual({ kind: "secret", value: String(id) });
      seen.push(id);
      await requeue(id, ask);
    });
    const first = ids[0]!,
      second = ids[1]!;
    const retryBoth = () => [queue.retry(first), queue.retry(second)];
    const cancelled = retryBoth();
    signals.get(second)!.abort();
    expect(queue.getSnapshot().prompt?.prompt).toEqual({
      kind: "password",
      endpoint: String(first),
    });
    queue.close();
    await Promise.all(cancelled);
    expect(seen).toEqual([]);
    await queue.openQueue();
    const running = retryBoth();
    for (const id of ids) {
      const shown = queue.getSnapshot().prompt;
      expect(shown?.prompt).toEqual({ kind: "password", endpoint: String(id) });
      shown?.answer({ kind: "secret", value: String(id) });
    }
    await Promise.all(running);
    expect(seen).toEqual(ids);
    await vi.waitFor(async () =>
      expect((await client.transfers()).every((r) => r.status.kind === "completed")).toBe(true),
    );
    queue.close();
  });

  it("opens on both home folders, folders first", async () => {
    const store = await opened();
    const { local, remote, status } = store.getSnapshot();
    expect(status).toBe("open");
    expect(local.path).toBe("/home/me");
    expect(local.entries.map((e) => e.name)).toEqual(["photos", "notes.txt"]);
    expect(remote.path).toBe("/home/ops");
    expect(remote.parent).toBe("/home");
  });

  it("downloads the selected file and refreshes the local folder", async () => {
    vi.useFakeTimers();
    try {
      const store = await opened();
      store.select("remote", "app.log");
      await store.download();
      expect(store.getSnapshot().transfers[0]?.name).toBe("app.log");
      await vi.advanceTimersByTimeAsync(2000);
      const { transfers, local } = store.getSnapshot();
      expect(transfers[0]?.status.kind).toBe("completed");
      expect(local.entries.map((e) => e.name)).toContain("app.log");
    } finally {
      vi.useRealTimers();
    }
  });

  it("says why a file could not be queued", async () => {
    const store = await opened();
    store.select("local", "notes.txt");
    await store.upload();
    // The fake lands the file after a few 100 ms ticks.
    await new Promise((resolve) => setTimeout(resolve, 600));
    await store.upload();
    expect(store.getSnapshot().notice).toMatch(/notes\.txt: .*already exists/);
    store.setOverwrite(true);
    await store.upload();
    expect(store.getSnapshot().transfers).toHaveLength(2);
  });

  it("changes files on the server and lists the folder again", async () => {
    const store = await opened();
    expect(await store.change({ kind: "mkdir", path: "/home/ops/new" })).toBe(true);
    expect(store.getSnapshot().remote.entries.map((e) => e.name)).toContain("new");
    expect(await store.change({ kind: "mkdir", path: "/home/ops/new" })).toBe(false);
    expect(store.getSnapshot().remote.error).toMatch(/exists/);
  });

  it("selects one entry, or toggles with a modifier", async () => {
    const store = await opened();
    store.select("local", "photos");
    store.select("local", "notes.txt", true);
    expect([...store.getSnapshot().local.selected]).toEqual(["photos", "notes.txt"]);
    store.select("local", "photos", true);
    expect([...store.getSnapshot().local.selected]).toEqual(["notes.txt"]);
    store.select("local", "photos");
    expect([...store.getSnapshot().local.selected]).toEqual(["photos"]);
  });

  it("a failed open says why", async () => {
    const store = new FilesStore(fakeFiles(), "", () => {});
    await store.open();
    expect(store.getSnapshot()).toMatchObject({ status: "failed", error: "no host" });
  });
});

function entry(name: string, kind: "dir" | "file") {
  return { name, kind, size: 0, modified: null, mode: null };
}

describe("watching transfers", () => {
  it("a transfer queued while a read is under way still shows", async () => {
    vi.useFakeTimers();
    try {
      const inner = fakeFiles();
      let hold: (() => void) | undefined;
      const client = {
        ...inner,
        // Holds the first read that finds everything finished.
        transfers: async () => {
          const now = await inner.transfers();
          if (
            hold === undefined &&
            now.length > 0 &&
            now.every((t) => t.status.kind === "completed")
          ) {
            await new Promise<void>((resolve) => {
              hold = resolve;
            });
          }
          return now;
        },
      };
      const store = new FilesStore(client, "db", () => {});
      await store.open();
      store.select("remote", "app.log");
      await store.download();
      await vi.waitFor(async () => {
        await vi.advanceTimersByTimeAsync(100);
        if (hold === undefined) throw new Error("not held yet");
      });
      await store.goRemote("/home/ops/deploy");
      store.select("remote", "run.sh");
      await store.download();
      hold?.();
      await vi.advanceTimersByTimeAsync(5000);
      const names = store.getSnapshot().transfers.map((t) => [t.name, t.status.kind]);
      expect(names).toEqual([
        ["app.log", "completed"],
        ["run.sh", "completed"],
      ]);
    } finally {
      vi.useRealTimers();
    }
  });
});

async function queued(options: Parameters<typeof fakeFiles>[0]) {
  const store = new FilesStore(fakeFiles(options), "db", () => {});
  await store.open();
  store.select("remote", "app.log");
  await store.download();
  return store;
}

const kinds = (store: FilesStore) => store.getSnapshot().transfers.map((t) => t.status.kind);

describe("the queue from the store", () => {
  it("pauses, resumes and clears, and the transfers outlive the view", async () => {
    vi.useFakeTimers();
    try {
      const store = await queued({ steps: 4 });
      await vi.advanceTimersByTimeAsync(200);
      const id = store.getSnapshot().transfers[0]?.id ?? 0;
      await store.pause(id);
      expect(kinds(store)).toEqual(["paused"]);
      expect(store.getSnapshot().transfers[0]?.resume).toEqual({ kind: "from", offset: 2_500_000 });
      await store.resume(id);
      await vi.advanceTimersByTimeAsync(2000);
      expect(kinds(store)).toEqual(["completed"]);
      await store.clearHistory();
      expect(store.getSnapshot().transfers).toEqual([]);
      // The file stays in the local folder.
      expect(store.getSnapshot().local.entries.map((e) => e.name)).toContain("app.log");
    } finally {
      vi.useRealTimers();
    }
  });

  it("retries a failure and says why a move was refused", async () => {
    vi.useFakeTimers();
    try {
      const store = await queued({ failOnce: ["app.log"] });
      await vi.advanceTimersByTimeAsync(1500);
      const [failed] = store.getSnapshot().transfers;
      expect(failed?.status).toEqual({ kind: "failed", reason: "the connection closed" });
      await store.resume(failed?.id ?? 0);
      expect(store.getSnapshot().notice).toMatch(/cannot resume/);
      await store.retry(failed?.id ?? 0);
      expect(store.getSnapshot().notice).toBeUndefined();
      await vi.advanceTimersByTimeAsync(2000);
      expect(kinds(store)).toEqual(["completed"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("cancelling an idle paused row shows Cancelled with no polling tick", async () => {
    vi.useFakeTimers();
    try {
      const store = await queued({ steps: 4 });
      await vi.advanceTimersByTimeAsync(200);
      const id = store.getSnapshot().transfers[0]?.id ?? 0;
      await store.pause(id);
      // Nothing is active now: polling has stopped. No tick is advanced from here.
      expect(kinds(store)).toEqual(["paused"]);
      expect(await store.cancel(id)).toBe(true);
      expect(kinds(store)).toEqual(["cancelled"]);
      expect(await store.cancel(id)).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it("cancelling an idle failed row shows Cancelled with no polling tick", async () => {
    vi.useFakeTimers();
    try {
      const store = await queued({ failOnce: ["app.log"] });
      await vi.advanceTimersByTimeAsync(1500);
      expect(kinds(store)).toEqual(["failed"]);
      const id = store.getSnapshot().transfers[0]?.id ?? 0;
      await store.cancel(id);
      expect(kinds(store)).toEqual(["cancelled"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps reading while a cancelled row is cleaned, shows the warning, then stops", async () => {
    vi.useFakeTimers();
    try {
      const left =
        "The part file was left on this computer; it is removed or resumed the next time this file is transferred";
      const inner = fakeFiles({ steps: 4, leftoverOnCancel: left });
      let reads = 0;
      const client = {
        ...inner,
        transfers: () => {
          reads += 1;
          return inner.transfers();
        },
      };
      const store = new FilesStore(client, "db", () => {});
      await store.open();
      store.select("remote", "app.log");
      await store.download();
      await vi.advanceTimersByTimeAsync(200);
      const id = store.getSnapshot().transfers[0]?.id ?? 0;
      await store.pause(id);
      await store.cancel(id);
      // The first read after the cancel: Cancelled, cleaning, no warning yet.
      const first = store.getSnapshot().transfers[0];
      expect(first?.status.kind).toBe("cancelled");
      expect([first?.cleaning, first?.leftover]).toEqual([true, null]);
      // No other transfer is active, and the cleanup ends later.
      await vi.advanceTimersByTimeAsync(1500);
      const done = store.getSnapshot().transfers[0];
      expect([done?.cleaning, done?.leftover]).toEqual([false, left]);
      // Reading stopped once none was active and none cleaning.
      const after = reads;
      await vi.advanceTimersByTimeAsync(10_000);
      expect(reads).toBe(after);
      expect(store.getSnapshot().transfers[0]?.leftover).toBe(left);
    } finally {
      vi.useRealTimers();
    }
  });

  it("stops reading for a cleanup that never ends after a bound", async () => {
    vi.useFakeTimers();
    try {
      const inner = fakeFiles({ steps: 4 });
      let reads = 0;
      const client = {
        ...inner,
        transfers: async () => {
          reads += 1;
          const rows = await inner.transfers();
          for (const row of rows) row.cleaning = row.status.kind === "cancelled";
          return rows;
        },
      };
      const store = new FilesStore(client, "db", () => {});
      await store.open();
      store.select("remote", "app.log");
      await store.download();
      await vi.advanceTimersByTimeAsync(200);
      const id = store.getSnapshot().transfers[0]?.id ?? 0;
      await store.cancel(id);
      await vi.advanceTimersByTimeAsync(130_000);
      const stopped = reads;
      await vi.advanceTimersByTimeAsync(10_000);
      expect(reads).toBe(stopped);
      expect(stopped).toBeLessThan(140);
    } finally {
      vi.useRealTimers();
    }
  });

  it("every queue action reads the queue when nothing else is polling", async () => {
    vi.useFakeTimers();
    try {
      const store = await queued({ steps: 4, failOnce: ["app.log"] });
      await vi.advanceTimersByTimeAsync(1500);
      const id = store.getSnapshot().transfers[0]?.id ?? 0;
      expect(kinds(store)).toEqual(["failed"]);
      await store.retry(id);
      expect(["queued", "transferring"]).toContain(kinds(store)[0]);
      await store.pause(id);
      expect(kinds(store)).toEqual(["paused"]);
      await store.resume(id);
      expect(["queued", "transferring"]).toContain(kinds(store)[0]);
      await store.cancelGroup([id]);
      expect(kinds(store)).toEqual(["cancelled"]);
      await store.clearHistory();
      expect(store.getSnapshot().transfers).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("with no history kept a completed transfer still refreshes the destination, then its row goes", async () => {
    vi.useFakeTimers();
    try {
      const store = await queued({ steps: 4, historyKeep: 0 });
      store.watchQueue(true);
      // The transfer finishes between two reads; the next read delivers it.
      await vi.advanceTimersByTimeAsync(1200);
      expect(store.getSnapshot().local.entries.map((e) => e.name)).toContain("app.log");
      // The view was given the Completed row, and that is what it refreshed on.
      expect(kinds(store)).toEqual(["completed"]);
      // The setting applies from the next read on.
      await vi.advanceTimersByTimeAsync(3000);
      expect(store.getSnapshot().transfers).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("with no history kept a failed row keeps its cause and Retry through many polls", async () => {
    vi.useFakeTimers();
    try {
      const client = fakeFiles({ failOnce: ["app.log"], historyKeep: 0 });
      const store = new FilesStore(client, "db", () => {});
      await store.open();
      store.watchQueue(true);
      store.select("remote", "app.log");
      await store.download();
      await vi.advanceTimersByTimeAsync(1500);
      const id = store.getSnapshot().transfers[0]?.id ?? 0;
      expect(kinds(store)).toEqual(["failed"]);
      // Every read the queue gets from now on is a delivery.
      for (let i = 0; i < 5; i += 1) {
        // oxlint-disable-next-line no-await-in-loop -- reads follow one another
        const rows = await client.transfers();
        expect(rows.map((r) => r.status)).toEqual([
          { kind: "failed", reason: "the connection closed" },
        ]);
      }
      await store.retry(id);
      await vi.advanceTimersByTimeAsync(3000);
      expect(store.getSnapshot().local.entries.map((e) => e.name)).toContain("app.log");
      expect(kinds(store).length).toBeLessThanOrEqual(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("a store closed while a read is in flight acknowledges nothing, and a reopened one sees the outcome", async () => {
    vi.useFakeTimers();
    try {
      const inner = fakeFiles({ steps: 4, historyKeep: 0 });
      let release: (() => void) | undefined;
      let hold = false;
      const acked: number[][] = [];
      const client = {
        ...inner,
        transfers: async () => {
          const rows = await inner.transfers();
          if (hold) {
            await new Promise<void>((resolve) => {
              release = resolve;
            });
          }
          return rows;
        },
        ackTransfers: (acks: readonly TransferAck[]) => {
          acked.push(acks.map((a) => a.id));
          return inner.ackTransfers(acks);
        },
      };
      const first = new FilesStore(client, "db", () => {});
      await first.open();
      const hide = first.watchQueue(true);
      first.select("remote", "app.log");
      await first.download();
      // The transfer completes. The next poll is held while the view closes.
      hold = true;
      await vi.advanceTimersByTimeAsync(1100);
      expect(release).toBeDefined();
      hide();
      hold = false;
      release?.();
      await vi.advanceTimersByTimeAsync(100);
      expect(acked).toEqual([]);
      // A reopened view reads the same row and refreshes the destination.
      const second = new FilesStore(client, "db", () => {});
      await second.open();
      second.watchQueue(true);
      await vi.advanceTimersByTimeAsync(100);
      expect(kinds(second)).toEqual(["completed"]);
      expect(second.getSnapshot().local.entries.map((e) => e.name)).toContain("app.log");
      expect(acked).toHaveLength(1);
      // Handled, so the setting applies: a later read finds nothing.
      expect(await inner.transfers()).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("the live store acknowledges a finished outcome once, after applying it", async () => {
    vi.useFakeTimers();
    try {
      const inner = fakeFiles({ steps: 4 });
      const seen: { ids: number[]; shown: string[] }[] = [];
      let store: FilesStore | undefined;
      const client = {
        ...inner,
        ackTransfers: (acks: readonly TransferAck[]) => {
          seen.push({
            ids: acks.map((a) => a.id),
            shown: store?.getSnapshot().transfers.map((t) => t.status.kind) ?? [],
          });
          return inner.ackTransfers(acks);
        },
      };
      store = new FilesStore(client, "db", () => {});
      await store.open();
      store.watchQueue(true);
      store.select("remote", "app.log");
      await store.download();
      await vi.advanceTimersByTimeAsync(5000);
      // Acknowledged once, with the state already showing the outcome.
      expect(seen).toEqual([{ ids: [expect.any(Number)], shown: ["completed"] }]);
      expect(store.getSnapshot().local.entries.map((e) => e.name)).toContain("app.log");
    } finally {
      vi.useRealTimers();
    }
  });

  it("acknowledges a cancelled row only once its cleanup has ended, and the warning is read before the prune", async () => {
    vi.useFakeTimers();
    try {
      const left = "The part file was left on this computer";
      const inner = fakeFiles({ steps: 4, historyKeep: 0, leftoverOnCancel: left });
      const acks: { id: number; revision: number; cleaning: boolean; leftover: string | null }[] =
        [];
      let store: FilesStore | undefined;
      const client = {
        ...inner,
        ackTransfers: (sent: readonly TransferAck[]) => {
          for (const a of sent) {
            const row = store?.getSnapshot().transfers.find((t) => t.id === a.id);
            acks.push({
              ...a,
              cleaning: row?.cleaning ?? false,
              leftover: row?.leftover ?? null,
            });
          }
          return inner.ackTransfers(sent);
        },
      };
      store = new FilesStore(client, "db", () => {});
      await store.open();
      store.watchQueue(true);
      store.select("remote", "app.log");
      await store.download();
      await vi.advanceTimersByTimeAsync(200);
      const id = store.getSnapshot().transfers[0]?.id ?? 0;
      await store.pause(id);
      await store.cancel(id);
      // Cancelled and cleaning: applied, and not acknowledged.
      expect(store.getSnapshot().transfers[0]).toMatchObject({ cleaning: true, leftover: null });
      expect(acks).toEqual([]);
      // The cleanup publishes the warning; the next read applies the final row
      // and acknowledges it once, with the warning already on screen.
      await vi.advanceTimersByTimeAsync(1500);
      expect(store.getSnapshot().transfers[0]).toMatchObject({ cleaning: false, leftover: left });
      const settled = acks.filter((a) => a.id === id);
      expect(settled).toHaveLength(1);
      expect(settled[0]).toMatchObject({ cleaning: false, leftover: left });
      // Handled: the setting applies, and the warning was visible before it.
      expect(await inner.transfers()).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("a stale acknowledgement for the cleaning revision does not prune the warning", async () => {
    vi.useFakeTimers();
    try {
      const left = "The part file was left on this computer";
      const client = fakeFiles({ steps: 4, historyKeep: 0, leftoverOnCancel: left });
      const { id: session } = await client.open("db", () => Promise.resolve({ kind: "cancel" }));
      const id = await client.download(session, "/home/ops/app.log", "/home/me", true);
      await vi.advanceTimersByTimeAsync(200);
      await client.pause(id);
      await client.cancel(id);
      const cleaning = (await client.transfers())[0];
      expect(cleaning?.cleaning).toBe(true);
      // Acknowledged while cleaning: nothing happens.
      await client.ackTransfers([{ id, revision: cleaning?.revision ?? -1 }]);
      await vi.advanceTimersByTimeAsync(1500);
      // The same acknowledgement arrives late, after the warning.
      await client.ackTransfers([{ id, revision: cleaning?.revision ?? -1 }]);
      const rows = await client.transfers();
      expect(rows).toHaveLength(1);
      expect(rows[0]?.leftover).toBe(left);
      // The final revision's acknowledgement prunes it.
      await client.ackTransfers([{ id, revision: rows[0]?.revision ?? -1 }]);
      expect(await client.transfers()).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("keeps one acknowledged revision per transfer, however often a retry fails again", async () => {
    vi.useFakeTimers();
    try {
      const store = await queued({ failAlways: ["app.log"], steps: 4 });
      store.watchQueue(true);
      await vi.advanceTimersByTimeAsync(1500);
      const id = store.getSnapshot().transfers[0]?.id ?? 0;
      expect(kinds(store)).toEqual(["failed"]);
      let last = store.acknowledgedTransfers().get(id) ?? -1;
      expect(last).toBeGreaterThanOrEqual(0);
      for (let n = 0; n < 6; n += 1) {
        // oxlint-disable-next-line no-await-in-loop -- each retry fails before the next
        await store.retry(id);
        // oxlint-disable-next-line no-await-in-loop -- as above
        await vi.advanceTimersByTimeAsync(1500);
        expect(kinds(store)).toEqual(["failed"]);
        const acked = store.acknowledgedTransfers();
        expect([...acked.keys()]).toEqual([id]);
        expect(acked.get(id) ?? -1).toBeGreaterThan(last);
        last = acked.get(id) ?? -1;
      }
      // Clearing the row drops the entry.
      await store.clearHistory();
      expect(store.getSnapshot().transfers).toEqual([]);
      expect(store.acknowledgedTransfers().size).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("a late snapshot with an older revision is not acknowledged again", async () => {
    vi.useFakeTimers();
    try {
      const inner = fakeFiles({ steps: 4 });
      const sent: number[][] = [];
      let stale = false;
      let old: TransferView[] = [];
      const client = {
        ...inner,
        transfers: async () => {
          const rows = await inner.transfers();
          if (!stale) {
            old = rows.map((r) => ({ ...r, revision: r.revision - 1 }));
            return rows;
          }
          return old;
        },
        ackTransfers: (acks: readonly TransferAck[]) => {
          sent.push(acks.map((a) => a.revision));
          return inner.ackTransfers(acks);
        },
      };
      const store = new FilesStore(client, "db", () => {});
      await store.open();
      store.watchQueue(true);
      store.select("remote", "app.log");
      await store.download();
      await vi.advanceTimersByTimeAsync(1500);
      expect(sent).toHaveLength(1);
      const id = store.getSnapshot().transfers[0]?.id ?? 0;
      expect(store.acknowledgedTransfers().get(id)).toBe(sent[0]?.[0]);
      // A read answered late with an older snapshot of the same row.
      stale = true;
      await store.cancelGroup([]);
      expect(sent).toHaveLength(1);
      expect(store.acknowledgedTransfers().get(id)).toBe(sent[0]?.[0]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("cancels a group", async () => {
    vi.useFakeTimers();
    try {
      const store = await queued({ concurrent: 1 });
      await store.goRemote("/home/ops/deploy");
      store.select("remote", "run.sh");
      await store.download();
      const ids = store.getSnapshot().transfers.map((t) => t.id);
      await store.cancelGroup(ids);
      expect(kinds(store)).toEqual(["cancelled", "cancelled"]);
    } finally {
      vi.useRealTimers();
    }
  });

  it("shares a pending cancellation only with the same group and allows another try after it settles", async () => {
    const client = fakeFiles();
    const store = new FilesStore(client, "", () => {});
    let fail!: () => void;
    const cancel = vi
      .spyOn(client, "cancelGroup")
      .mockResolvedValue(1)
      .mockImplementationOnce(
        () =>
          new Promise<number>((_, reject) => {
            fail = () => reject(new Error("First reply lost"));
          }),
      );
    const first = store.cancelGroup([2, 3, 4]);
    const repeated = store.cancelGroup([2, 3, 4]);
    await store.cancelGroup([2, 3, 5]);
    fail();
    await Promise.all([first, repeated]);
    expect(cancel.mock.calls).toEqual([[[2, 3, 4]], [[2, 3, 5]]]);
    expect(store.getSnapshot().notice).toContain("First reply lost");

    await store.cancelGroup([2, 3, 4]);
    expect(cancel.mock.calls).toEqual([[[2, 3, 4]], [[2, 3, 5]], [[2, 3, 4]]]);
    expect(store.getSnapshot().notice).toBeUndefined();
  });

  it("lists the queue of an earlier session too", async () => {
    vi.useFakeTimers();
    try {
      const client = fakeFiles({ steps: 8 });
      const first = new FilesStore(client, "db", () => {});
      await first.open();
      first.select("remote", "app.log");
      await first.download();
      first.close();
      const second = new FilesStore(client, "db", () => {});
      await second.open();
      await second.refresh();
      await second.pause(first.getSnapshot().transfers[0]?.id ?? 0);
      expect(second.getSnapshot().transfers.map((t) => t.name)).toEqual(["app.log"]);
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("helpers", () => {
  it("joins paths with the separator in use", () => {
    expect(joinPath("/srv", "a")).toBe("/srv/a");
    expect(joinPath("/", "a")).toBe("/a");
    expect(joinPath("C:\\Users\\me", "a")).toBe("C:\\Users\\me\\a");
  });

  it("reads and writes modes as chmod does", () => {
    expect(parseMode("644")).toBe(0o644);
    expect(parseMode("0755")).toBe(0o755);
    expect(parseMode("4755")).toBe(0o4755);
    for (const bad of ["", "9", "abc", "77777", "-1"]) expect(parseMode(bad)).toBeUndefined();
    expect(modeText(0o754)).toBe("rwxr-xr--");
    expect(modeText(undefined)).toBe("");
  });

  it("lists folders before files", () => {
    expect(
      sorted([entry("b", "file"), entry("z", "dir"), entry("a", "file")]).map((e) => e.name),
    ).toEqual(["z", "a", "b"]);
  });
});

it("does not restart polling when an enqueue finishes after the pane closes", async () => {
  vi.useFakeTimers();
  try {
    const client = fakeFiles();
    const store = new FilesStore(client, "db", () => {});
    await store.open();
    let finish!: (id: number) => void;
    vi.spyOn(client, "upload").mockImplementation(
      () =>
        new Promise((resolve) => {
          finish = resolve;
        }),
    );
    store.select("local", "notes.txt");
    const enqueue = store.upload();
    store.close();
    finish(3);
    await enqueue;
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    vi.useRealTimers();
  }
});
