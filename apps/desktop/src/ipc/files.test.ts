// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { tauriFiles, withFileAccess, type FilesClient } from "./files.ts";
import { fakeFiles } from "./fake-files.ts";
import { commands, type ChangeSpec } from "./bindings.ts";

import { copyWithConflicts } from "../features/files/sftp-copy.ts";
import { SessionCommandError } from "./sessions.ts";

const requests = [{ session: null, paths: ["/notes"], access: "read" as const }];

describe("native transfer group cancellation", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it.each([2_000, 2_001, 65_536, 65_537, 100_001])(
    "reaches the first and last retained rows of a %i-ID history",
    async (size) => {
      const ids = Array.from({ length: size }, (_, index) => index + 1);
      const retained = new Set([1, size, size + 1]);
      const cancel = vi.spyOn(commands, "transferCancelGroup").mockImplementation(async (batch) => {
        if (batch.length > 65_536) throw new Error("IPC array limit exceeded");
        return batch.slice(0, 2_000).filter((id) => retained.delete(id)).length;
      });
      expect(await tauriFiles.cancelGroup(ids)).toBe(2);
      expect([...retained]).toEqual([size + 1]);
      expect(cancel.mock.calls.flatMap(([batch]) => batch)).toEqual(ids);
      expect(Math.max(...cancel.mock.calls.map(([batch]) => batch.length))).toBeLessThanOrEqual(
        2_000,
      );
    },
  );

  it.each(["before", "after"] as const)(
    "confirms every batch when a reply is lost %s cancellation",
    async (loss) => {
      const ids = Array.from({ length: 4_001 }, (_, index) => index + 1);
      const retained = new Set([1, 2_001, 4_001, 4_002]);
      let lost = false;
      const cancel = vi.spyOn(commands, "transferCancelGroup").mockImplementation(async (batch) => {
        const drop = batch[0] === 2_001 && !lost;
        if (drop) lost = true;
        if (drop && loss === "before") throw new Error("Request lost");
        const count = batch.filter((id) => retained.delete(id)).length;
        if (drop) throw new Error("Reply lost");
        return count;
      });
      await expect(tauriFiles.cancelGroup(ids)).resolves.toBeUndefined();
      expect([...retained]).toEqual([4_002]);
      expect(cancel.mock.calls.map(([batch]) => batch[0])).toEqual([1, 2_001, 4_001, 2_001]);
    },
  );

  it("reports a missing batch and lets a second cancellation finish only the remaining work", async () => {
    const ids = Array.from({ length: 4_001 }, (_, index) => index + 1);
    const retained = new Set([1, 2_001, 4_001, 4_002]);
    let reachable = false;
    vi.spyOn(commands, "transferCancelGroup").mockImplementation(async (batch) => {
      if (!reachable && batch[0] === 2_001) throw new Error("Receiver unavailable");
      return batch.filter((id) => retained.delete(id)).length;
    });
    await expect(tauriFiles.cancelGroup(ids)).rejects.toMatchObject({ code: "unconfirmed" });
    expect([...retained]).toEqual([2_001, 4_002]);
    reachable = true;
    await expect(tauriFiles.cancelGroup(ids)).resolves.toBe(1);
    expect([...retained]).toEqual([4_002]);
  });

  it("releases the selection five seconds after cleanup starts even if a later batch stalls", async () => {
    vi.useFakeTimers();
    vi.spyOn(commands, "transferReceipt").mockResolvedValue({ status: "ok", data: null });
    const ids = Array.from({ length: 4_001 }, (_, index) => index + 1);
    const authorize = vi
      .spyOn(commands, "transferAuthorize")
      .mockResolvedValue({ status: "ok", data: 17 });
    const cancel = vi
      .spyOn(commands, "transferCancelGroup")
      .mockImplementationOnce(() => new Promise((resolve) => setTimeout(() => resolve(0), 3_000)))
      .mockImplementation(() => new Promise(() => {}));
    const outcome = vi.fn<(result: unknown) => void>();
    const result = withFileAccess(tauriFiles, requests, (client) =>
      client.cancelIncompleteGroup!(ids),
    );
    void result.then(outcome, outcome);
    await vi.advanceTimersByTimeAsync(4_999);
    expect(outcome).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(1);
    expect(outcome).toHaveBeenCalledWith(expect.objectContaining({ code: "unconfirmed" }));
    expect(authorize).toHaveBeenLastCalledWith(null, [], "read", 17);
    const attempts = cancel.mock.calls.length;
    await vi.advanceTimersByTimeAsync(5_000);
    expect(cancel).toHaveBeenCalledTimes(attempts);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("cancels the last paused row after several healthy user-requested batches take over five seconds", async () => {
    vi.useFakeTimers();
    const ids = Array.from({ length: 4_001 }, (_, index) => index + 1);
    const paused = new Set([4_001, 4_002]);
    const cancel = vi.spyOn(commands, "transferCancelGroup").mockImplementation(
      (batch) =>
        new Promise<number>((resolve) => {
          setTimeout(() => resolve(batch.filter((id) => paused.delete(id)).length), 2_600);
        }),
    );
    const result = tauriFiles.cancelGroup(ids);
    await vi.advanceTimersByTimeAsync(7_800);
    await expect(result).resolves.toBe(1);
    expect(cancel.mock.calls.map(([batch]) => batch.length)).toEqual([2_000, 2_000, 1]);
    expect([...paused]).toEqual([4_002]);
    expect(vi.getTimerCount()).toBe(0);
  });
});

describe("transfer plan release", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it.each(["before", "after"] as const)(
    "preserves the queued job when release loses its reply %s application",
    async (when) => {
      const client = fakeFiles();
      let active = false;
      let releases = 0;
      client.authorize = vi.fn<NonNullable<FilesClient["authorize"]>>(async (_session, paths) => {
        if (paths.length) active = true;
        else {
          releases++;
          if (releases === 1 && when === "before") throw new Error("release unavailable");
          active = false;
          if (releases === 1) throw new Error("release reply lost");
        }
        return 17;
      });
      const enqueue = vi.fn<() => Promise<number>>().mockResolvedValue(42);
      await expect(withFileAccess(client, requests, enqueue)).resolves.toBe(42);
      expect(enqueue).toHaveBeenCalledOnce();
      await vi.advanceTimersByTimeAsync(1000);
      expect(releases).toBe(2);
      expect(active).toBe(false);
    },
  );

  it.each(["success", "error"])(
    "retires the plan after two pre-dispatch failures and preserves the original %s",
    async (outcome) => {
      const client = fakeFiles();
      const live = new Set<number>();
      const lookup = (id: number) => {
        if (!live.has(id)) throw new Error("This transfer selection has ended");
        return id;
      };
      let releases = 0;
      const authorize = vi.fn<NonNullable<FilesClient["authorize"]>>(
        async (_session, paths, _access, plan) => {
          if (paths.length) {
            live.add(17);
            return 17;
          }
          if (++releases <= 2) throw new Error("release unavailable");
          live.delete(plan!);
          return plan!;
        },
      );
      client.authorize = authorize;
      const failure = new Error("destination unavailable");
      const enqueue = vi.fn<() => Promise<number>>();
      if (outcome === "success") enqueue.mockResolvedValue(42);
      else enqueue.mockRejectedValue(failure);
      const action = withFileAccess(client, requests, enqueue);
      const result = await action.catch((error: unknown) => error);
      expect(result).toBe(outcome === "success" ? 42 : failure);
      expect(lookup(17)).toBe(17);
      await vi.advanceTimersByTimeAsync(1000);
      expect(releases).toBe(2);
      expect(live.has(17)).toBe(true);
      await vi.advanceTimersByTimeAsync(2000);
      expect(() => lookup(17)).toThrow("This transfer selection has ended");
      expect(enqueue).toHaveBeenCalledOnce();
      expect(releases).toBe(3);
      expect(vi.getTimerCount()).toBe(0);
    },
  );

  it("bounds pending releases and admits fresh work once their replies arrive", async () => {
    const client = fakeFiles();
    let next = 0;
    const releases: (() => void)[] = [];
    client.authorize = async (_session, paths, _access, plan) => {
      if (paths.length) return ++next;
      return new Promise<number>((resolve) => releases.push(() => resolve(plan!)));
    };
    const enqueue = vi.fn<() => Promise<number>>().mockResolvedValue(42);
    await Promise.all(Array.from({ length: 64 }, () => withFileAccess(client, requests, enqueue)));
    await expect(withFileAccess(client, requests, enqueue)).rejects.toMatchObject({
      code: "limit_reached",
    });
    expect(next).toBe(64);
    expect(enqueue).toHaveBeenCalledTimes(64);
    for (const release of releases.splice(0)) release();
    await vi.advanceTimersByTimeAsync(0);
    await expect(withFileAccess(client, requests, enqueue)).resolves.toBe(42);
    releases[0]!();
  });

  it("releases the known approval when its delivery acknowledgement is lost", async () => {
    const client = fakeFiles();
    const approval = vi.fn<NonNullable<FilesClient["authorize"]>>().mockResolvedValue(17);
    client.authorize = approval;
    client.claimPlan = vi
      .fn<NonNullable<FilesClient["claimPlan"]>>()
      .mockRejectedValue(new Error("Claim reply lost"));
    const enqueue = vi.fn<() => Promise<number>>().mockResolvedValue(42);
    await expect(withFileAccess(client, requests, enqueue)).rejects.toThrow("Claim reply lost");
    expect(approval.mock.calls).toEqual([
      [null, ["/notes"], "read", null],
      [null, [], "read", 17],
    ]);
    expect(enqueue).not.toHaveBeenCalled();
  });
});

it("retires a plan and reports an unconfirmed transfer when its receipt stays unavailable", async () => {
  vi.useFakeTimers();
  try {
    const authorize = vi
      .spyOn(commands, "transferAuthorize")
      .mockResolvedValue({ status: "ok", data: 17 });
    const queued = vi.spyOn(commands, "transferSftpFile").mockResolvedValue({
      status: "error",
      error: { code: "unconfirmed", message: "Lost native response" },
    });
    const receipt = vi
      .spyOn(commands, "transferReceipt")
      .mockResolvedValueOnce({ status: "ok", data: null })
      .mockResolvedValue({ status: "error", error: { code: "unavailable", message: "offline" } });
    const outcome = tauriFiles
      .copyFile({
        from: null,
        path: "/notes",
        to: null,
        into: "/dest",
        name: "notes",
        replace: null,
      })
      .catch((cause: unknown) => cause);
    await vi.advanceTimersByTimeAsync(1500);
    expect(await outcome).toMatchObject({
      code: "unconfirmed",
      message: expect.stringContaining("transfer queue"),
    });
    expect(queued).toHaveBeenCalledOnce();
    expect(receipt.mock.calls.map((call) => call[2])).toEqual([true, false, false, false, true]);
    expect(authorize.mock.calls.at(-1)).toEqual([null, [], "read", 17]);
  } finally {
    vi.restoreAllMocks();
    vi.useRealTimers();
  }
});

describe("transfer operation receipts", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.restoreAllMocks();
    vi.useRealTimers();
  });

  it("seals nested desktop folders without copying or transmitting descendant IDs", async () => {
    vi.spyOn(commands, "transferAuthorize").mockResolvedValue({ status: "ok", data: 17 });
    vi.spyOn(commands, "localList")
      .mockResolvedValueOnce({
        status: "ok",
        data: {
          path: "/src/folder",
          parent: "/src",
          entries: [{ name: "nested", kind: "dir", size: 0, modified: null, mode: null }],
        },
      })
      .mockResolvedValueOnce({
        status: "ok",
        data: {
          path: "/src/folder/nested",
          parent: "/src/folder",
          entries: [{ name: "notes", kind: "file", size: 1, modified: null, mode: null }],
        },
      })
      .mockResolvedValue({ status: "ok", data: { path: "/dst", parent: null, entries: [] } });
    const change = vi
      .spyOn(commands, "localChange")
      .mockResolvedValueOnce({ status: "ok", data: { id: 41, workPath: "/dst/.outer" } })
      .mockResolvedValueOnce({ status: "ok", data: { id: 42, workPath: "/dst/.inner" } })
      .mockResolvedValue({ status: "ok", data: null });
    vi.spyOn(commands, "transferSftpFile").mockResolvedValue({ status: "ok", data: 43 });
    vi.spyOn(commands, "transferReceipt").mockResolvedValue({ status: "ok", data: null });
    const ids: number[] = [];
    const slice = vi.spyOn(ids, "slice");

    await copyWithConflicts(
      tauriFiles,
      [{ source: { host: "", path: "/src" }, entry: { kind: "dir", name: "folder" } }],
      { host: "", path: "/dst" },
      async () => undefined,
      ids,
      () => {},
      () => true,
      () => {},
    );

    expect([...ids]).toEqual([41, 42, 43]);
    expect(change.mock.calls.slice(2)).toEqual([
      [{ kind: "sealDirectory", id: 42, children: [] }, 17, expect.any(Number)],
      [{ kind: "sealDirectory", id: 41, children: [] }, 17, expect.any(Number)],
    ]);
    expect(slice).not.toHaveBeenCalled();
  });

  it.each(["file", "failed"] as const)(
    "retries a busy lookup and recovers the recorded %s outcome",
    async (kind) => {
      const client = tauriFiles.forPlan!(17);
      const mutation = vi.spyOn(commands, "transferSftpFile").mockResolvedValue({
        status: "error",
        error: { code: "unconfirmed", message: "lost reply" },
      });
      const receipt = vi
        .spyOn(commands, "transferReceipt")
        .mockResolvedValueOnce({ status: "error", error: { code: "busy", message: "lookup busy" } })
        .mockResolvedValueOnce({
          status: "ok",
          data:
            kind === "file"
              ? { kind, id: 42 }
              : { kind, error: { code: "busy", message: "transfer queue was full" } },
        })
        .mockResolvedValue({ status: "ok", data: null });
      const result = client
        .copyFile({
          from: null,
          path: "/notes",
          to: null,
          into: "/dest",
          name: "notes",
          replace: null,
        })
        .catch((error: unknown) => error);
      await vi.advanceTimersByTimeAsync(1500);
      const recordedError = expect.objectContaining({
        code: "busy",
        message: "transfer queue was full",
      });
      expect(await result).toEqual(kind === "file" ? 42 : recordedError);
      expect(mutation).toHaveBeenCalledOnce();
      expect(receipt.mock.calls.map((call) => call[2])).toEqual([false, false, true]);
    },
  );

  it.each(["local", "remote"] as const)(
    "recovers the %s private directory and its seal without repeating either",
    async (destination) => {
      const lost = {
        status: "error",
        error: { code: "unconfirmed", message: "lost reply" },
      } as const;
      const local = vi.spyOn(commands, "localChange").mockResolvedValue(lost);
      const remote = vi.spyOn(commands, "sftpChange").mockResolvedValue(lost);
      const work = { id: 44, workPath: "/chosen/.staging" };
      const receipt = vi
        .spyOn(commands, "transferReceipt")
        .mockResolvedValueOnce({ status: "ok", data: null })
        .mockResolvedValueOnce({
          status: "error",
          error: { code: "unavailable", message: "lookup unavailable" },
        })
        .mockResolvedValueOnce({ status: "ok", data: { kind: "directory", work } })
        .mockResolvedValueOnce({ status: "ok", data: null })
        .mockResolvedValueOnce({ status: "ok", data: { kind: "sealed" } })
        .mockResolvedValue({ status: "ok", data: null });
      const authorize = vi
        .spyOn(commands, "transferAuthorize")
        .mockResolvedValue({ status: "ok", data: 17 });
      const prepare: ChangeSpec = {
        kind: "transferMkdir",
        parent: "/chosen",
        name: "folder",
        local_source: true,
        mode: null,
      };
      const transfer = withFileAccess(tauriFiles, requests, async (client) => {
        const result = await (destination === "remote"
          ? client.change(4, prepare)
          : client.localChange(prepare));
        expect(result).toEqual(work);
        await expect(
          client.localChange({ kind: "sealDirectory", id: work.id, children: [42, 43] }),
        ).resolves.toBeUndefined();
      });
      await vi.advanceTimersByTimeAsync(1500);
      await transfer;
      expect(local).toHaveBeenCalledTimes(destination === "local" ? 2 : 1);
      expect(remote).toHaveBeenCalledTimes(destination === "remote" ? 1 : 0);
      const operation =
        destination === "local" ? local.mock.calls[0]![2] : remote.mock.calls[0]![3];
      expect(local.mock.calls.at(-1)![0]).toEqual({
        kind: "sealDirectory",
        id: work.id,
        children: [],
      });
      const seal = local.mock.calls.at(-1)![2];
      expect(operation).toBeTypeOf("number");
      expect(seal).not.toBe(operation);
      expect(receipt.mock.calls).toEqual([
        [17, 0, true],
        [17, operation, false],
        [17, operation, false],
        [17, operation, true],
        [17, seal, false],
        [17, seal, true],
      ]);
      expect(authorize.mock.calls.at(-1)).toEqual([null, [], "read", 17]);
    },
  );
});

it.each([
  { name: "confirmed seal", accepted: true, confirm: true, refuse: false, reads: 1 },
  {
    name: "accepted seal with exhausted reads",
    accepted: true,
    confirm: false,
    refuse: false,
    reads: 3,
  },
  {
    name: "unaccepted seal with exhausted reads",
    accepted: false,
    confirm: false,
    refuse: false,
    reads: 3,
  },
  {
    name: "refused seal with unavailable cleanup",
    accepted: false,
    confirm: false,
    refuse: true,
    reads: 0,
  },
])(
  "preserves the native outcome of a $name with a running child",
  async ({ accepted, confirm, refuse, reads }) => {
    vi.useFakeTimers();
    try {
      let child = "waiting";
      let sealed = false;
      let retired = false;
      let sealOperation: number | null = null;
      const authorize = vi
        .spyOn(commands, "transferAuthorize")
        .mockImplementation(async (_id, paths) => {
          if (!paths.length) {
            retired = true;
            if (!sealed) child = "cancelled";
          }
          return { status: "ok", data: 17 };
        });
      vi.spyOn(commands, "localList")
        .mockResolvedValueOnce({
          status: "ok",
          data: {
            path: "/src/folder",
            parent: "/src",
            entries: [{ name: "child", kind: "file", size: 1, modified: null, mode: null }],
          },
        })
        .mockResolvedValue({ status: "ok", data: { path: "/dst", parent: null, entries: [] } });
      const enqueue = vi.spyOn(commands, "transferSftpFile").mockImplementation(async () => {
        child = "running";
        return { status: "ok", data: 43 };
      });
      const change = vi
        .spyOn(commands, "localChange")
        .mockImplementation(async (spec, _plan, operation) => {
          if (spec.kind === "transferMkdir")
            return { status: "ok", data: { id: 42, workPath: "/dst/.stage" } };
          if (spec.kind !== "sealDirectory") throw new Error("Unexpected file change");
          sealOperation = operation;
          sealed = accepted;
          return {
            status: "error",
            error: refuse
              ? { code: "not_allowed", message: "Seal refused" }
              : { code: "unconfirmed", message: "Seal response lost" },
          };
        });
      const lookup = vi
        .spyOn(commands, "transferReceipt")
        .mockImplementation(async (_plan, operation, acknowledge) => {
          if (acknowledge || operation !== sealOperation) return { status: "ok", data: null };
          if (confirm) return { status: "ok", data: { kind: "sealed" } };
          return { status: "error", error: { code: "unavailable", message: "Lookup unavailable" } };
        });
      const cancel = vi
        .spyOn(commands, "transferCancelGroup")
        .mockRejectedValue(new Error("Cleanup unavailable"));
      const ids: number[] = [];
      const outcome = copyWithConflicts(
        tauriFiles,
        [{ source: { host: "", path: "/src" }, entry: { kind: "dir", name: "folder" } }],
        { host: "", path: "/dst" },
        async () => undefined,
        ids,
        () => {},
        () => true,
        () => {},
      ).then(
        () => "confirmed",
        (error: unknown) => (error instanceof SessionCommandError ? error.message : String(error)),
      );
      await vi.advanceTimersByTimeAsync(1500);
      const expected = confirm
        ? "confirmed"
        : refuse
          ? "Seal refused"
          : "Transfer submission could not be confirmed. Check the transfer queue.";
      expect(await outcome).toBe(expected);
      expect(ids).toEqual([42, 43]);
      expect(enqueue).toHaveBeenCalledOnce();
      expect(change.mock.calls.map(([spec]) => spec.kind)).toEqual([
        "transferMkdir",
        "sealDirectory",
      ]);
      expect(
        lookup.mock.calls.filter(([, operation, ack]) => operation === sealOperation && !ack),
      ).toHaveLength(reads);
      expect(cancel.mock.calls).toEqual(refuse ? [[[42, 43]], [[42, 43]]] : []);
      expect(authorize.mock.calls.at(-1)).toEqual([null, [], "read", 17]);
      expect(retired).toBe(true);
      expect(child).toBe(accepted ? "running" : "cancelled");
    } finally {
      vi.restoreAllMocks();
      vi.useRealTimers();
    }
  },
);
