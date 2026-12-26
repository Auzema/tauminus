// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { readFileSync } from "node:fs";
import { createContext, runInContext } from "node:vm";
import { expect, it, vi } from "vitest";
import { copyWithConflicts, restartGroup } from "../features/files/sftp-copy.ts";
import { fakeFiles } from "./fake-files.ts";
import { tauriFiles, withFileAccess, type FilesClient } from "./files.ts";
import { commands } from "./bindings.ts";
import { isCommandError } from "./command-error.ts";

const source = readFileSync(
  new URL("../../src-tauri/src/ipc_bounds/transport.js", import.meta.url),
  "utf8",
);
const key = "receiver-test";
const appUrl = "tauri://localhost/";
const success = () => Response.json(null, { headers: { "Tauri-Response": "ok" } });
const replyTemplate = readFileSync(
  new URL("../../src-tauri/src/ipc_bounds/dispatch-reply.js.in", import.meta.url),
  "utf8",
);
type Send = (options: {
  cmd: string;
  callback: number;
  error: number;
  payload: unknown;
}) => Promise<void>;

function fixture(
  fetch: typeof globalThis.fetch,
  limits?: readonly [count: number, bytes: number, checkpoints: number],
) {
  const runCallback = vi.fn<(id: number, value: unknown) => void>();
  const postMessage = vi.fn<(value: string) => void>();
  const api: {
    convertFileSrc: (cmd: string) => string;
    runCallback: typeof runCallback;
    postMessage?: Send;
  } = {
    convertFileSrc: (cmd) => "ipc://localhost/" + cmd,
    runCallback,
  };
  type Pull = (
    ticket: string | null,
    offset: number,
    permit?: string,
    checkpoint?: boolean,
  ) => string | null;
  const window: {
    __TAURI_INTERNALS__: typeof api;
    ipc: { postMessage: typeof postMessage };
    __TAUMINUS_PULL__?: Pull;
    __TAUMINUS_REPLY__?: { readonly epoch: string };
    __TAUMINUS_TRANSFER_APPROVAL__?: FilesClient["approvalWait"];
    location: { href: string };
  } = {
    __TAURI_INTERNALS__: api,
    ipc: { postMessage },
    location: { href: appUrl },
  };
  const parse = vi.fn<(text: string) => unknown>((text) => JSON.parse(text));
  const decode = vi.fn<typeof atob>(atob);
  const context = createContext({
    window,
    fetch,
    AbortController,
    Event,
    EventTarget,
    Headers,
    TextEncoder,
    crypto,
    Uint8Array,
    ArrayBuffer,
    btoa,
    atob: decode,
    JSON: { stringify: JSON.stringify, parse },
    setTimeout,
    clearTimeout,
  });
  const productionLimits = "})(256, 96 * 1024 * 1024, 64 * 1024 * 1024);";
  if (limits && !source.includes(productionLimits)) throw new Error("Missing transport limits");
  const configured = limits
    ? source.replace(
        "})(256, 96 * 1024 * 1024, 64 * 1024 * 1024);",
        "})(" + limits.join(",") + ");",
      )
    : source;
  runInContext(configured.replace("__INVOKE_KEY__", JSON.stringify(key)), context);
  const {
    __TAUMINUS_PULL__: pull,
    __TAUMINUS_REPLY__: reply,
    __TAUMINUS_TRANSFER_APPROVAL__: approvalWait,
  } = window;
  if (!api.postMessage || !pull || !reply) throw new Error("transport did not initialize");
  return {
    send: api.postMessage,
    pull,
    postMessage,
    runCallback,
    epoch: reply.epoch,
    approvalWait,
    evaluate: (script: string) => runInContext(script, context) as unknown,
    parse,
    decode,
  };
}

function nativeSignal(
  epoch: string,
  ticket: string,
  id: number,
  action: "accepted" | "deliver",
  value = "null",
) {
  return replyTemplate
    .replace("{url}", JSON.stringify(appUrl))
    .replace("{epoch}", JSON.stringify(epoch))
    .replaceAll("{id}", String(id))
    .replace("{ticket}", JSON.stringify(ticket))
    .replace("{action}", action)
    .replace("{value}", () => value);
}

it("decodes delayed replies only in the document that issued the request", async () => {
  const origin = fixture(async () => {
    throw new TypeError("fixture offline");
  });
  await origin.send({ cmd: "hello", callback: 7, error: 17, payload: {} });
  await origin.send({ cmd: "hello", callback: 8, error: 18, payload: {} });
  const reloaded = fixture(fetch);
  expect(reloaded.epoch).not.toBe(origin.epoch);

  const json = JSON.stringify({ message: "ready" });
  const replies = [
    `JSON.parse(${JSON.stringify(json)})`,
    "Uint8Array.from(atob('AQI='), c => c.charCodeAt(0)).buffer",
  ];
  const first = await take(origin);
  const second = await take(origin);
  const tickets = [first.ticket, second.ticket];
  for (const [index, value] of replies.entries()) {
    const script = nativeSignal(origin.epoch, tickets[index]!, 7 + index, "deliver", value);
    origin.evaluate(script);
    reloaded.evaluate(script);
  }
  expect(origin.parse).toHaveBeenCalledOnce();
  expect(origin.decode).toHaveBeenCalledOnce();
  expect(origin.runCallback.mock.calls).toEqual([
    [7, { message: "ready" }],
    [8, new Uint8Array([1, 2]).buffer],
  ]);
  expect(reloaded.parse).not.toHaveBeenCalled();
  expect(reloaded.decode).not.toHaveBeenCalled();
  expect(reloaded.runCallback).not.toHaveBeenCalled();
});

it("a definitive refusal calls the error callback exactly once without retrying", async () => {
  const attempts: string[] = [];
  const receiver = fixture(async (_url, options) => {
    attempts.push(String(options?.method));
    if (options?.method === "HEAD") return new Response(null, { status: 405 });
    return Response.json(
      { code: "invalid_argument" },
      { status: 413, headers: { "Tauri-Response": "error" } },
    );
  });
  await receiver.send({ cmd: "hosts_list", callback: 1, error: 2, payload: {} });
  expect(attempts).toEqual(["HEAD", "POST"]);
  expect(receiver.runCallback.mock.calls).toEqual([[2, { code: "invalid_argument" }]]);
  expect(receiver.postMessage).not.toHaveBeenCalled();
});

it("fallback carries bounded raw frames and keeps checkpoint data out of metadata", async () => {
  const receiver = fixture(async () => {
    throw new TypeError("protocol unavailable");
  });
  const checkpoints = "r".repeat(240 * 1024);
  await receiver.send({
    cmd: "recording_save_checkpoints",
    callback: 1,
    error: 2,
    payload: { id: "a".repeat(32), checkpoints },
  });
  expect(receiver.postMessage.mock.calls).toEqual([[""]]);
  const signed: unknown = JSON.parse(receiver.pull(null, 0, undefined, true) ?? "null");
  if (!Array.isArray(signed) || typeof signed[0] !== "string" || typeof signed[1] !== "string") {
    throw new Error("missing signed descriptor");
  }
  const descriptor: string = signed[0];
  const tag: string = signed[1];
  const meta: unknown = JSON.parse(descriptor);
  if (
    typeof meta !== "object" ||
    meta === null ||
    !("ticket" in meta) ||
    typeof meta.ticket !== "string" ||
    !("size" in meta) ||
    typeof meta.size !== "number" ||
    !("headers" in meta) ||
    typeof meta.headers !== "object" ||
    meta.headers === null ||
    !("content-type" in meta.headers)
  ) {
    throw new Error("missing fallback metadata");
  }
  expect(meta.size).toBe(checkpoints.length);
  expect(meta.headers["content-type"]).toBe("application/octet-stream");
  expect(descriptor).not.toContain(key);
  expect(descriptor).not.toContain(checkpoints.slice(0, 100));
  const signing = await crypto.subtle.importKey(
    "raw",
    new TextEncoder().encode(key),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  async function sign(text: string) {
    return btoa(
      String.fromCharCode(
        ...new Uint8Array(
          await crypto.subtle.sign("HMAC", signing, new TextEncoder().encode(text)),
        ),
      ),
    );
  }
  expect(tag).toBe(await sign(descriptor));
  expect(receiver.pull(meta.ticket, 0, undefined, true)).toBeNull();
  const permit = await sign("pull:" + meta.ticket);
  let copied = "";
  for (let offset = 0; offset < meta.size; offset += 24 * 1024) {
    const chunk = atob(receiver.pull(meta.ticket, offset, permit, true) ?? "");
    expect(chunk.length).toBeLessThanOrEqual(24 * 1024);
    copied += chunk;
  }
  expect(copied).toBe(checkpoints);
  expect(receiver.pull(meta.ticket, -1, permit, true)).toBe(meta.ticket);
  expect(receiver.pull(null, 0, undefined, true)).toBeNull();
});

function commandAt(receiver: ReturnType<typeof fixture>, checkpoints = false) {
  const head = receiver.pull(null, 0, undefined, checkpoints);
  if (!head) return null;
  const signed: unknown = JSON.parse(head);
  if (!Array.isArray(signed) || typeof signed[0] !== "string")
    throw new Error("Missing descriptor");
  const meta: unknown = JSON.parse(signed[0]);
  if (
    typeof meta !== "object" ||
    meta === null ||
    !("cmd" in meta) ||
    typeof meta.cmd !== "string" ||
    !("ticket" in meta) ||
    typeof meta.ticket !== "string" ||
    !("headers" in meta)
  )
    throw new Error("Invalid descriptor");
  return { cmd: meta.cmd, ticket: meta.ticket, headers: meta.headers };
}

async function framePermit(ticket: string) {
  const encoder = new TextEncoder();
  const signing = await crypto.subtle.importKey(
    "raw",
    encoder.encode(key),
    { name: "HMAC", hash: "SHA-256" },
    false,
    ["sign"],
  );
  const tag = await crypto.subtle.sign("HMAC", signing, encoder.encode("pull:" + ticket));
  return btoa(String.fromCharCode(...new Uint8Array(tag)));
}

async function take(receiver: ReturnType<typeof fixture>, checkpoint = false) {
  const head = commandAt(receiver, checkpoint);
  if (!head) throw new Error("Missing fallback request");
  const permit = await framePermit(head.ticket);
  expect(receiver.pull(head.ticket, -1, permit, checkpoint)).toBe(head.ticket);
  return head;
}

it.each(["direct", "fallback"] as const)(
  "reconciles an accepted %s enqueue after its final response is lost",
  async (transport) => {
    vi.useFakeTimers();
    try {
      const issued = new Map<number, number>();
      let submissions = 0;
      let releases = 0;
      const nativeEnqueue = (operation: number) => {
        submissions++;
        issued.set(operation, 42);
      };
      const receiver = fixture(async (_url, options) => {
        if (options?.method === "HEAD") {
          if (transport === "fallback") throw new Error("offline");
          return new Response(null, { status: 405 });
        }
        if (typeof options?.body !== "string") throw new Error("Expected JSON");
        const body: { operation: number } = JSON.parse(options.body);
        nativeEnqueue(body.operation);
        return new Promise<Response>(() => {});
      });
      vi.spyOn(commands, "transferAuthorize").mockImplementation(async (_id, paths) => {
        if (!paths.length) releases++;
        return { status: "ok", data: 17 };
      });
      let sent = 0;
      const submit = vi
        .spyOn(commands, "transferSftpFile")
        .mockImplementation((spec, plan, operation) => {
          sent = operation!;
          return new Promise((resolve) => {
            receiver.runCallback.mockImplementation((id, value) => {
              if (id === 1) resolve({ status: "ok", data: Number(value) });
              else if (id === 2 && isCommandError(value))
                resolve({ status: "error", error: value });
            });
            void receiver.send({
              cmd: "transfer_sftp_file",
              callback: 1,
              error: 2,
              payload: { spec, plan, operation },
            });
          });
        });
      const receipt = vi
        .spyOn(commands, "transferReceipt")
        .mockImplementation(async (plan, operation, acknowledge) => {
          if (plan !== 17) throw new Error("Wrong plan");
          if (acknowledge) issued.delete(operation);
          const id = issued.get(operation);
          return { status: "ok", data: id === undefined ? null : { kind: "file", id } };
        });
      const result = tauriFiles.copyFile({
        from: null,
        path: "/notes",
        to: null,
        into: "/dest",
        name: "notes",
        replace: null,
      });
      if (transport === "fallback") {
        await vi.waitUntil(() => commandAt(receiver) !== null);
        const head = await take(receiver);
        nativeEnqueue(sent);
        receiver.evaluate(nativeSignal(receiver.epoch, head.ticket, 1, "accepted"));
      } else await vi.waitUntil(() => submissions === 1);
      await vi.advanceTimersByTimeAsync(120000);
      await expect(result).resolves.toBe(42);
      expect(submit).toHaveBeenCalledOnce();
      expect(receipt.mock.calls).toEqual([
        [17, 0, true],
        [17, sent, false],
        [17, sent, true],
      ]);
      expect(submissions).toBe(1);
      expect(releases).toBe(1);
      expect(issued.size).toBe(0);
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.restoreAllMocks();
      vi.useRealTimers();
    }
  },
);

it.each(["direct", "fallback"] as const)(
  "returns a transfer result while a lost %s release recovers independently",
  async (transport) => {
    vi.useFakeTimers();
    try {
      const live = new Set([17]);
      let releases = 0;
      const receiver = fixture(async (_url, options) => {
        if (options?.method === "HEAD") {
          if (transport === "fallback") throw new Error("offline");
          return new Response(null, { status: 405 });
        }
        if (typeof options?.body !== "string") throw new Error("Expected a JSON release request");
        const parsed: { plan: number } = JSON.parse(options.body);
        live.delete(parsed.plan);
        releases++;
        return new Promise<Response>((_resolve, reject) => {
          options?.signal?.addEventListener("abort", () => reject(new Error("deadline")), {
            once: true,
          });
        });
      });
      const client = fakeFiles();
      let serial = 0;
      client.authorize = (_session, paths, _access, plan) => {
        if (paths.length) return Promise.resolve(17);
        return new Promise<number>((resolve, reject: (reason: unknown) => void) => {
          const callback = ++serial * 2;
          receiver.runCallback.mockImplementation((id, value) => {
            if (id === callback) resolve(Number(value));
            else if (id === callback + 1) reject(value);
          });
          void receiver.send({
            cmd: "transfer_authorize",
            callback,
            error: callback + 1,
            payload: { id: null, paths: [], access: "read", plan },
          });
        });
      };
      const enqueue = vi.fn<() => Promise<number>>().mockResolvedValue(42);
      await expect(
        withFileAccess(client, [{ session: null, paths: ["/notes"], access: "read" }], enqueue),
      ).resolves.toBe(42);
      if (transport === "fallback") {
        await vi.waitUntil(() => commandAt(receiver) !== null);
        const first = await take(receiver);
        live.delete(17);
        releases++;
        receiver.evaluate(nativeSignal(receiver.epoch, first.ticket, 2, "accepted"));
      } else await vi.waitUntil(() => releases === 1);
      expect(live.has(17)).toBe(false);
      await vi.advanceTimersByTimeAsync(5000);
      expect(receiver.runCallback).toHaveBeenCalledExactlyOnceWith(
        3,
        expect.objectContaining({ code: "unavailable" }),
      );
      await vi.advanceTimersByTimeAsync(1000);
      // The timed-out direct POST also sends its next independent release on fallback.
      await vi.waitFor(() => expect(commandAt(receiver)).not.toBeNull());
      const retry = await take(receiver);
      releases++;
      receiver.evaluate(nativeSignal(receiver.epoch, retry.ticket, 4, "deliver", "17"));
      await vi.advanceTimersByTimeAsync(60_000);
      expect(enqueue).toHaveBeenCalledOnce();
      expect(releases).toBe(2);
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.useRealTimers();
    }
  },
);

it.each([
  ["direct", "local_change", "transferMkdir"],
  ["direct", "sftp_change", "transferMkdir"],
  ["direct", "local_change", "sealDirectory"],
  ["fallback", "local_change", "transferMkdir"],
  ["fallback", "sftp_change", "transferMkdir"],
  ["fallback", "local_change", "sealDirectory"],
] as const)("bounds the %s %s %s completion", async (transport, cmd, kind) => {
  vi.useFakeTimers();
  try {
    const posts = vi.fn<() => void>();
    const receiver = fixture(async (_url, options) => {
      if (options?.method === "HEAD") {
        if (transport === "fallback") throw new Error("offline");
        return new Response(null, { status: 405 });
      }
      posts();
      return new Promise<Response>(() => {});
    });
    const sent = receiver.send({
      cmd,
      callback: 1,
      error: 2,
      payload: { plan: 17, operation: 8, change: { kind } },
    });
    if (transport === "fallback") {
      await sent;
      const head = await take(receiver);
      receiver.evaluate(nativeSignal(receiver.epoch, head.ticket, 1, "accepted"));
    } else await vi.waitUntil(() => posts.mock.calls.length === 1);
    await vi.advanceTimersByTimeAsync(120000);
    await sent;
    expect(receiver.runCallback).toHaveBeenCalledExactlyOnceWith(
      2,
      expect.objectContaining({ code: "unconfirmed" }),
    );
    expect(posts).toHaveBeenCalledTimes(transport === "direct" ? 1 : 0);
  } finally {
    vi.useRealTimers();
  }
});

it.each([
  ["direct", "copy"],
  ["fallback", "copy"],
  ["direct", "restart"],
  ["fallback", "restart"],
] as const)(
  "releases the plan after an accepted %s cancellation loses its reply during %s",
  async (transport, action) => {
    vi.useFakeTimers();
    try {
      const client = fakeFiles();
      const refused = new Error("Seal refused");
      const authorize = vi.fn<NonNullable<typeof client.authorize>>(async () => 17);
      client.authorize = authorize;
      const child = {
        name: "notes.txt",
        kind: "file" as const,
        size: 1,
        modified: null,
        mode: null,
      };
      vi.spyOn(client, "localList")
        .mockResolvedValueOnce({
          path: "/src/folder",
          parent: "/src",
          entries: [child],
        })
        .mockResolvedValue({ path: "/dst", parent: null, entries: [] });
      const origin = { host: "", path: "/src" };
      const dest = { host: "", path: "/dst" };
      const picked = { ...child, name: "folder", kind: "dir" as const };
      vi.spyOn(client, "localEntry").mockResolvedValue(picked);
      const queue = vi.spyOn(client, "copyFile").mockResolvedValue(43);
      const change = vi.spyOn(client, "localChange");
      if (action === "restart") change.mockResolvedValueOnce({ id: 41, workPath: "/dst/wrapper" });
      change
        .mockResolvedValueOnce({ id: 42, workPath: "/dst/private" })
        .mockRejectedValueOnce(refused);
      let cancellations = 0;
      const receiver = fixture(async (_url, options) => {
        if (options?.method === "HEAD") {
          if (transport === "fallback") throw new Error("offline");
          return new Response(null, { status: 405 });
        }
        cancellations++;
        return new Promise<Response>(() => {});
      });
      const cancel = vi.spyOn(client, "cancelGroup").mockImplementation(
        (ids) =>
          new Promise<number>((resolve, reject) => {
            receiver.runCallback.mockImplementation((id, value) => {
              if (id === 1) resolve(Number(value));
              else reject(value);
            });
            void receiver.send({
              cmd: "transfer_cancel_group",
              callback: 1,
              error: 2,
              payload: { ids },
            });
          }),
      );
      const outcome = vi.fn<(value: unknown) => void>();
      const ids: number[] = [];
      const result =
        action === "copy"
          ? copyWithConflicts(
              client,
              [{ source: origin, entry: picked }],
              dest,
              async () => undefined,
              ids,
              () => {},
              () => true,
              () => {},
            )
          : restartGroup(
              client,
              {
                name: "Destination",
                host: "",
                path: "/dst",
                ids: [5],
                roots: [{ host: "", parent: "/src", name: "folder", kind: "dir" }],
              },
              "fresh",
              dest,
              () => origin,
              ids,
              vi.fn(),
            );
      void result.then(outcome, outcome);
      if (transport === "fallback") {
        await vi.waitUntil(() => commandAt(receiver) !== null);
        const head = await take(receiver);
        cancellations++;
        receiver.evaluate(nativeSignal(receiver.epoch, head.ticket, 1, "accepted"));
      } else await vi.waitUntil(() => cancellations === 1);
      await vi.advanceTimersByTimeAsync(5000);
      expect(outcome).toHaveBeenCalledExactlyOnceWith(refused);
      expect(cancel).toHaveBeenCalledExactlyOnceWith(action === "copy" ? [42, 43] : [41, 42, 43]);
      expect(cancellations).toBe(1);
      expect(queue).toHaveBeenCalledOnce();
      expect(change.mock.calls.map(([spec]) => spec.kind)).toEqual(
        action === "copy"
          ? ["transferMkdir", "sealDirectory"]
          : ["transferMkdir", "transferMkdir", "sealDirectory"],
      );
      expect(authorize.mock.calls).toEqual([
        [null, ["/src/folder"], "read", null],
        [null, ["/dst"], "write", 17],
        [null, [], "read", 17],
      ]);
      expect(vi.getTimerCount()).toBe(0);
    } finally {
      vi.restoreAllMocks();
      vi.useRealTimers();
    }
  },
);

it.each(["direct", "fallback"] as const)(
  "keeps an interactive %s transfer approval open",
  async (transport) => {
    vi.useFakeTimers();
    try {
      let finish!: (value: Response) => void;
      const receiver = fixture(async (_url, options) => {
        if (options?.method === "HEAD") {
          if (transport === "fallback") throw new Error("offline");
          return new Response(null, { status: 405 });
        }
        return new Promise<Response>((resolve) => {
          finish = resolve;
        });
      });
      const sent = receiver.send({
        cmd: "transfer_authorize",
        callback: 1,
        error: 2,
        payload: { id: null, paths: ["/notes"], access: "read", plan: 17 },
      });
      let ticket: string | undefined;
      if (transport === "fallback") {
        await sent;
        ({ ticket } = await take(receiver));
        receiver.evaluate(nativeSignal(receiver.epoch, ticket, 1, "accepted"));
      } else await vi.waitUntil(() => typeof finish === "function");
      await vi.advanceTimersByTimeAsync(180_000);
      expect(receiver.runCallback).not.toHaveBeenCalled();
      if (ticket) receiver.evaluate(nativeSignal(receiver.epoch, ticket, 1, "deliver", "17"));
      else finish(Response.json(17, { headers: { "Tauri-Response": "ok" } }));
      await sent;
      expect(receiver.runCallback).toHaveBeenCalledExactlyOnceWith(1, 17);
    } finally {
      vi.useRealTimers();
    }
  },
);

it.each(["direct", "fallback"] as const)(
  "abandons a lost %s consent reply and lets the next selection use the same admission slot",
  async (transport) => {
    const responses: ((value: Response) => void)[] = [];
    const receiver = fixture(
      async (_url, options) => {
        if (options?.method === "HEAD") {
          if (transport === "fallback") throw new Error("offline");
          return new Response(null, { status: 405 });
        }
        return new Promise<Response>((resolve) => responses.push(resolve));
      },
      [1, 256 * 1024, 64 * 1024],
    );
    const client = fakeFiles();
    const action = vi.fn<() => Promise<number>>().mockResolvedValue(42);
    let submitted: Promise<void>;
    const released: number[] = [];
    client.authorize = (id, paths, access, plan) => {
      if (!paths.length) {
        released.push(plan!);
        return Promise.resolve(plan!);
      }
      return new Promise<number>((resolve, reject: (reason: unknown) => void) => {
        receiver.runCallback.mockImplementation((callback, value) => {
          if (callback === 1) resolve(Number(value));
          else reject(value);
        });
        submitted = receiver.send({
          cmd: "transfer_authorize",
          callback: 1,
          error: 2,
          payload: { id, paths, access, plan },
        });
      });
    };
    const start = () =>
      withFileAccess(client, [{ session: null, paths: ["/notes"], access: "read" }], action);
    async function accept(index: number) {
      if (transport === "direct") {
        await vi.waitUntil(() => responses.length > index);
        return (plan: number) =>
          responses[index]!(Response.json(plan, { headers: { "Tauri-Response": "ok" } }));
      }
      await submitted;
      const { ticket } = await take(receiver);
      receiver.evaluate(nativeSignal(receiver.epoch, ticket, 1, "accepted"));
      return (plan: number) =>
        receiver.evaluate(nativeSignal(receiver.epoch, ticket, 1, "deliver", String(plan)));
    }
    const first = start();
    const firstReply = await accept(0);
    const stop = receiver.approvalWait?.getSnapshot();
    expect(stop).toBeTypeOf("function");
    stop!();
    await expect(first).rejects.toMatchObject({ code: "cancelled" });
    await submitted!;
    expect(receiver.approvalWait?.getSnapshot()).toBeUndefined();
    const next = start();
    const nextReply = await accept(1);
    stop!();
    firstReply(17);
    await Promise.resolve();
    expect(action).not.toHaveBeenCalled();
    expect(receiver.runCallback).toHaveBeenCalledTimes(1);
    nextReply(18);
    await expect(next).resolves.toBe(42);
    expect(action).toHaveBeenCalledOnce();
    expect(released).toEqual([18]);
    expect(receiver.approvalWait?.getSnapshot()).toBeUndefined();
  },
);

it.each(["before", "after"])(
  "recovers a lost final receipt %s the fallback dequeue",
  async (phase) => {
    const receiver = fixture(async () => {
      throw new Error("offline");
    });
    const checkpoint = (value: number, callback: number) =>
      receiver.send({
        cmd: "recording_save_checkpoints",
        callback,
        error: callback + 1,
        payload: Uint8Array.of(value),
      });
    await checkpoint(1, 1);
    await checkpoint(2, 3);
    const head = commandAt(receiver, true)!;
    if (phase === "after") await take(receiver, true);
    const failure = nativeSignal(
      receiver.epoch,
      head.ticket,
      2,
      "deliver",
      '{code: "unavailable"}',
    );
    receiver.evaluate(failure);
    expect(receiver.runCallback.mock.calls).toEqual([[2, { code: "unavailable" }]]);
    await vi.waitFor(() => expect(commandAt(receiver, true)?.ticket).toBeTruthy());
    const next = commandAt(receiver, true)!;
    expect(next.ticket).not.toBe(head.ticket);
    const permit = await framePermit(next.ticket);
    expect(atob(receiver.pull(next.ticket, 0, permit, true)!)).toBe(String.fromCharCode(2));
    await take(receiver, true);
    receiver.evaluate(nativeSignal(receiver.epoch, next.ticket, 3, "deliver"));
    await receiver.send({ cmd: "session_acknowledge", callback: 1, error: 2, payload: {} });
    const ack = await take(receiver);
    receiver.evaluate(failure); // The reused callback belongs to a different ticket.
    receiver.evaluate(nativeSignal(receiver.epoch, ack.ticket, 1, "deliver"));
    expect(receiver.runCallback.mock.calls).toEqual([
      [2, { code: "unavailable" }],
      [3, null],
      [1, null],
    ]);
    expect(receiver.postMessage).toHaveBeenCalledTimes(3);
  },
);

it("releases a checkpoint after a lost reply and gives its queued successor a fresh deadline", async () => {
  vi.useFakeTimers();
  try {
    const receiver = fixture(async () => {
      throw new Error("offline");
    });
    const checkpoint = (callback: number) =>
      receiver.send({
        cmd: "recording_save_checkpoints",
        callback,
        error: callback + 1,
        payload: Uint8Array.of(callback),
      });
    await checkpoint(1);
    await checkpoint(3);
    const first = await take(receiver, true);
    await vi.advanceTimersByTimeAsync(120000);
    expect(receiver.runCallback).toHaveBeenCalledExactlyOnceWith(
      2,
      expect.objectContaining({ code: "unavailable" }),
    );
    await vi.waitFor(() => expect(commandAt(receiver, true)).not.toBeNull());
    const second = await take(receiver, true);
    receiver.evaluate(nativeSignal(receiver.epoch, first.ticket, 1, "deliver"));
    receiver.evaluate(nativeSignal(receiver.epoch, second.ticket, 3, "deliver"));
    await receiver.send({ cmd: "session_close", callback: 5, error: 6, payload: {} });
    const interactive = await take(receiver);
    receiver.evaluate(nativeSignal(receiver.epoch, interactive.ticket, 5, "accepted"));
    await vi.advanceTimersByTimeAsync(120000);
    expect(receiver.runCallback).toHaveBeenCalledTimes(2);
    receiver.evaluate(nativeSignal(receiver.epoch, interactive.ticket, 5, "deliver"));
    expect(receiver.runCallback.mock.calls.map(([id]) => id)).toEqual([2, 3, 5]);
  } finally {
    vi.useRealTimers();
  }
});

it("dispatches two ordered acknowledgements while an admitted checkpoint has unread frames", async () => {
  const receiver = fixture(async () => {
    throw new TypeError("offline");
  });
  await receiver.send({
    cmd: "recording_save_checkpoints",
    callback: 1,
    error: 2,
    payload: { id: "a".repeat(32), checkpoints: "a".repeat(25 * 1024) },
  });
  const large = commandAt(receiver, true)!;
  const permit = await framePermit(large.ticket);
  expect(atob(receiver.pull(large.ticket, 0, permit, true)!)).toHaveLength(24 * 1024);
  await Promise.all([
    receiver.send({ cmd: "session_acknowledge", callback: 3, error: 4, payload: { bytes: 7 } }),
    receiver.send({ cmd: "session_acknowledge", callback: 5, error: 6, payload: { bytes: 9 } }),
  ]);
  for (const bytes of [7, 9]) {
    const ack = commandAt(receiver)!;
    expect(ack.cmd).toBe("session_acknowledge");
    // oxlint-disable-next-line no-await-in-loop -- each pull acknowledges its own signed ticket.
    const token = await framePermit(ack.ticket);
    expect(atob(receiver.pull(ack.ticket, 0, token)!)).toBe(JSON.stringify({ bytes }));
    expect(receiver.pull(ack.ticket, -1, token)).toBe(ack.ticket);
  }
  expect(commandAt(receiver)).toBeNull();
  expect(commandAt(receiver, true)?.ticket).toBe(large.ticket);
  expect(atob(receiver.pull(large.ticket, 24 * 1024, permit, true)!)).toHaveLength(1024);
  expect(receiver.pull(large.ticket, -1, permit, true)).toBe(large.ticket);
});

it("reserves slots before the first transport probe settles and releases them on rejection", async () => {
  let finishProbe!: (response: Response) => void;
  const probe = new Promise<Response>((resolve) => {
    finishProbe = resolve;
  });
  const receiver = fixture(
    async (_url, init) => {
      if (init?.method === "HEAD") return probe;
      throw new TypeError("request interrupted");
    },
    [2, 200 * 1024, 40 * 1024],
  );
  const first = receiver.send({ cmd: "a", callback: 1, error: 2, payload: new Uint8Array(4) });
  const second = receiver.send({ cmd: "b", callback: 3, error: 4, payload: {} });
  const read = vi.fn<() => number>(() => 7);
  const rejected = [0];
  Object.defineProperty(rejected, 0, { get: read });
  await receiver.send({ cmd: "c", callback: 5, error: 6, payload: rejected });
  expect(read).not.toHaveBeenCalled();
  expect(receiver.runCallback).toHaveBeenCalledWith(6, expect.objectContaining({ code: "busy" }));
  finishProbe(new Response(null, { status: 405 }));
  await Promise.all([first, second]);
  await receiver.send({ cmd: "session_acknowledge", callback: 7, error: 8, payload: {} });
  expect(commandAt(receiver)?.cmd).toBe("session_acknowledge");
});

it("bounds queued bytes before copying and returns them when fallback expires", async () => {
  vi.useFakeTimers();
  try {
    const receiver = fixture(async () => {
      throw new Error("offline");
    }, [4, 320 * 1024, 12]);
    await receiver.send({
      cmd: "recording_save_checkpoints",
      callback: 1,
      error: 2,
      payload: new Uint8Array(8),
    });
    const read = vi.fn<() => number>(() => 1);
    const bytes = [0, 0, 0, 0, 0];
    Object.defineProperty(bytes, 0, { get: read });
    await receiver.send({
      cmd: "recording_save_checkpoints",
      callback: 3,
      error: 4,
      payload: bytes,
    });
    expect(receiver.runCallback).toHaveBeenCalledWith(4, expect.objectContaining({ code: "busy" }));
    expect(read).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(120000);
    expect(receiver.runCallback).toHaveBeenCalledWith(
      2,
      expect.objectContaining({ code: "unavailable" }),
    );
    await receiver.send({
      cmd: "recording_save_checkpoints",
      callback: 5,
      error: 6,
      payload: new Uint8Array(12),
    });
    expect(commandAt(receiver, true)?.cmd).toBe("recording_save_checkpoints");
  } finally {
    vi.useRealTimers();
  }
});

it("submits checkpoint saves in order and preserves a caller-owned raw buffer", async () => {
  const bodies: number[] = [];
  let finishFirst!: (value: Response) => void;
  const firstReply = new Promise<Response>((resolve) => {
    finishFirst = resolve;
  });
  const receiver = fixture(async (_url, options) => {
    if (options?.method === "HEAD") return new Response(null, { status: 405 });
    const wire = options?.body;
    if (!(wire instanceof Uint8Array)) throw new Error("Expected a bounded raw body");
    bodies.push(wire[0]!);
    return bodies.length === 1 ? firstReply : success();
  });
  const borrowed = Uint8Array.of(12);
  const first = receiver.send({
    cmd: "recording_save_checkpoints",
    callback: 1,
    error: 2,
    payload: borrowed,
  });
  borrowed[0] = 34;
  await receiver.send({
    cmd: "recording_save_checkpoints",
    callback: 3,
    error: 4,
    payload: borrowed,
  });
  await vi.waitFor(() => expect(bodies).toEqual([12]));
  finishFirst(success());
  await first;
  await vi.waitFor(() =>
    expect(receiver.runCallback.mock.calls).toEqual([
      [1, null],
      [3, null],
    ]),
  );
  expect(bodies).toEqual([12, 34]);
});

it.each(["headers", "body"] as const)(
  "settles a lost direct checkpoint %s and sends its successor through fallback",
  async (loss) => {
    vi.useFakeTimers();
    try {
      let complete!: () => void;
      let directOrder: string | null = null;
      let aborted = false;
      let posts = 0;
      const receiver = fixture(async (_url, options) => {
        if (options?.method === "HEAD") return new Response(null, { status: 405 });
        posts++;
        directOrder = new Headers(options?.headers).get("x-tauminus-checkpoint-order");
        options?.signal?.addEventListener("abort", () => {
          aborted = true;
        });
        if (loss === "headers") {
          return new Promise<Response>((resolve) => {
            complete = () => resolve(success());
          });
        }
        const body = new ReadableStream<Uint8Array>({
          start(controller) {
            complete = () => {
              controller.enqueue(new TextEncoder().encode("null"));
              controller.close();
            };
          },
        });
        return new Response(body, {
          headers: { "Content-Type": "application/json", "Tauri-Response": "ok" },
        });
      });
      const save = (callback: number) =>
        receiver.send({
          cmd: "recording_save_checkpoints",
          callback,
          error: callback + 1,
          payload: { id: "a".repeat(32), checkpoints: "[]" },
        });
      const first = save(1);
      await save(3);
      await vi.waitFor(() => expect(posts).toBe(1));
      await vi.advanceTimersByTimeAsync(120000);
      await first;
      expect(aborted).toBe(true);
      expect(receiver.runCallback).toHaveBeenCalledExactlyOnceWith(
        2,
        expect.objectContaining({ code: "unavailable" }),
      );
      expect(directOrder).toMatch(/^\d+-1$/);
      await vi.waitFor(() =>
        expect(commandAt(receiver, true)?.headers).toMatchObject({
          "x-tauminus-checkpoint-order": String(directOrder).replace(/-1$/, "-2"),
        }),
      );
      const second = await take(receiver, true);
      receiver.evaluate(nativeSignal(receiver.epoch, second.ticket, 3, "deliver"));
      complete();
      await vi.advanceTimersByTimeAsync(0);
      expect(posts).toBe(1);
      expect(receiver.runCallback.mock.calls.map(([id]) => id)).toEqual([2, 3]);
    } finally {
      vi.useRealTimers();
    }
  },
);

it.each(["direct", "fallback"] as const)(
  "keeps prompt replies and terminal input available when %s ordinary admission is full",
  async (mode) => {
    const receiver = fixture(
      async (url, options) => {
        if (options?.method === "HEAD") {
          if (mode === "fallback") throw new Error("Use fallback");
          return new Response(null, { status: 405 });
        }
        return typeof url === "string" && url.endsWith("/host_connect")
          ? new Promise<Response>(() => {})
          : success();
      },
      [64, 10 * 1024 * 1024, 1024 * 1024],
    );
    const pending = Array.from({ length: 62 }, (_, index) =>
      receiver.send({
        cmd: "host_connect",
        callback: 2 * index + 1,
        error: 2 * index + 2,
        payload: {},
      }),
    );
    if (mode === "fallback") {
      await Promise.all(pending);
      for (let i = 0; i < pending.length; i++) {
        // oxlint-disable-next-line no-await-in-loop -- the native receiver pulls one signed head at a time.
        const meta = await take(receiver);
        receiver.evaluate(nativeSignal(receiver.epoch, meta.ticket, 2 * i + 1, "accepted"));
      }
    }
    await receiver.send({ cmd: "local_home", callback: 125, error: 126, payload: {} });
    expect(receiver.runCallback).toHaveBeenCalledWith(
      126,
      expect.objectContaining({ code: "busy" }),
    );
    await Promise.all([
      receiver.send({ cmd: "ssh_prompt_reply", callback: 127, error: 128, payload: { id: 1 } }),
      receiver.send({
        cmd: "session_write",
        callback: 129,
        error: 130,
        payload: { id: 1, data: "x" },
      }),
    ]);
    if (mode === "fallback") {
      const reply = await take(receiver);
      receiver.evaluate(nativeSignal(receiver.epoch, reply.ticket, 127, "deliver"));
      const write = await take(receiver);
      receiver.evaluate(nativeSignal(receiver.epoch, write.ticket, 129, "deliver"));
    }
    expect(receiver.runCallback).toHaveBeenCalledWith(127, null);
    expect(receiver.runCallback).toHaveBeenCalledWith(129, null);
  },
);
