// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, describe, expect, it, vi } from "vitest";

import { plainSshSpec, specFor } from "@/features/workspace/session-place.ts";
import type {
  AnswerSpec,
  AttachedSessionView,
  CommandError,
  PromptRequest,
  commands as wireCommands,
} from "./bindings.ts";
import { isCommandError } from "./command-error.ts";
import type { SessionEvents, SessionSpec } from "./sessions.ts";

const replies = vi.hoisted(() => [] as [number, AnswerSpec][]);
const commands = vi.hoisted(() => ({
  agentOpenPlain: vi.fn<typeof wireCommands.agentOpenPlain>(),
  sessionWatchControl: vi.fn<typeof wireCommands.sessionWatchControl>(),
  sessionTakeControl: vi.fn<typeof wireCommands.sessionTakeControl>(),
  hostOpenBegin: vi.fn<typeof wireCommands.hostOpenBegin>(),
  hostOpenCancel: vi.fn<typeof wireCommands.hostOpenCancel>().mockResolvedValue(true),
  hostConnect: vi
    .fn<typeof wireCommands.hostConnect>()
    .mockResolvedValue({ status: "ok", data: "44" }),
  sessionAttach: vi.fn<typeof wireCommands.sessionAttach>(),
  sessionAcknowledge: vi
    .fn<typeof wireCommands.sessionAcknowledge>()
    .mockResolvedValue({ status: "ok", data: null }),
  sessionClose: vi
    .fn<typeof wireCommands.sessionClose>()
    .mockResolvedValue({ status: "ok", data: null }),
}));
const shells = vi.hoisted(() => [] as [string, string | null][]);
const localFrames = vi.hoisted(() => [] as Parameters<typeof wireCommands.sessionOpen>[4][]);

const markClock = vi.hoisted(() => vi.fn<() => Promise<void>>());

vi.mock("@tauri-apps/api/core", () => ({
  invoke: markClock,
  Channel: class {
    onmessage: (message: unknown) => void = () => {};
  },
}));

vi.mock("./bindings.ts", () => ({
  commands: {
    ...commands,
    sshPromptReply: (id: number, answer: AnswerSpec) => {
      replies.push([id, answer]);
      return Promise.resolve(true);
    },
    sessionOpen: (
      project: string,
      _size: unknown,
      shell: string | null,
      _folder: unknown,
      channel: Parameters<typeof wireCommands.sessionOpen>[4],
    ) => {
      localFrames.push(channel);
      shells.push([project, shell]);
      return Promise.resolve({ status: "ok", data: "1" });
    },
  },
}));

/** One output frame as the backend sends it: the offset, then the bytes. */
function outputFrame(at: number, text: string): ArrayBuffer {
  const bytes = new TextEncoder().encode(text);
  const frame = new ArrayBuffer(8 + bytes.length);
  new DataView(frame).setBigUint64(0, BigInt(at), true);
  new Uint8Array(frame, 8).set(bytes);
  return frame;
}

const { calibrateBenchmarkEcho, promptChannel, SessionCommandError, sessionKind, tauriSessions } =
  await import("./sessions.ts");

it("delivers committed grids on the same channel as the surrounding terminal bytes", async () => {
  const frames: unknown[] = [];
  const size = { cols: 120, rows: 40 };
  await tauriSessions.open({ kind: "local", project: "home" }, size, {
    onOutput: (data) => frames.push(new TextDecoder().decode(data)),
    onExit: () => {},
    onGrid: (grid) => frames.push(grid),
    onScreenGap: () => frames.push("gap"),
    onScreenSnapshot: (grid, contents, prefix) => frames.push([grid, contents, prefix]),
  });
  const channel = localFrames.at(-1)!;
  channel.onmessage(outputFrame(0, "A"));
  channel.onmessage({ cols: 80, rows: 40 });
  channel.onmessage(outputFrame(0, "B"));
  channel.onmessage(size);
  channel.onmessage(outputFrame(0, "C"));
  channel.onmessage({ screenGap: true });
  channel.onmessage({ screenSnapshot: "checkpoint", at: 3, size, utf8Prefix: [0xe2], above: null });
  expect(frames).toEqual([
    size,
    "A",
    { cols: 80, rows: 40 },
    "B",
    size,
    "C",
    "gap",
    [size, "checkpoint", [0xe2]],
  ]);
});

function listener() {
  const heard: unknown[] = [];
  const events: SessionEvents = {
    onAttached: ({ at, inputEpoch, shell }) =>
      heard.push(["attached", at, inputEpoch, shell.title]),
    onOutput: (data, _index, at) => heard.push([at, new TextDecoder().decode(data)]),
    onExit: (code, lost, bytes) => heard.push(["exit", code, lost, bytes]),
    onGrid: (grid) => heard.push(grid),
    onScreenSnapshot: (grid, contents, prefix, at) => heard.push([grid, contents, prefix, at]),
  };
  return { heard, events };
}

describe("a session that runs already", () => {
  const size = { cols: 100, rows: 30 };
  const ID = "0123456789abcdef0123456789abcdef";
  const attached: AttachedSessionView = {
    view: 4,
    kind: "local",
    size,
    at: 2 ** 32 + 5,
    end: null,
    shell: {
      title: "vim",
      folder: null,
      program: null,
      firstFolder: null,
      prompted: false,
      numbered: 0,
      marks: [],
    },
    inputEpoch: 7,
    agent: null,
  };

  it("hears its state first, although the checkpoint, the output and the exit came before the reply", async () => {
    let answer: (() => void) | undefined;
    commands.sessionAttach.mockImplementationOnce((id, kind, output, exit) => {
      expect([id, kind]).toEqual([ID, "local"]);
      output.onmessage({
        screenSnapshot: "$ ",
        at: attached.at,
        size,
        utf8Prefix: [],
        above: null,
      });
      output.onmessage(outputFrame(attached.at, "ls"));
      exit.onmessage({ exitCode: 3, lost: false, outputBytes: 2, checkpoints: 1 });
      return new Promise((resolve) => {
        answer = () => resolve({ status: "ok", data: attached });
      });
    });
    const { heard, events } = listener();
    const attaching = tauriSessions.attach!(ID, events, "local");
    await Promise.resolve();
    expect(heard).toEqual([]);
    answer!();
    const session = await attaching;
    expect(heard).toEqual([
      size,
      ["attached", attached.at, 7, "vim"],
      [size, "$ ", [], attached.at],
      [attached.at, "ls"],
      ["exit", 3, false, 2],
    ]);
    expect(session.id).toBe(ID);
    // A shell of This computer has no saved password.
    expect("fillPassword" in session).toBe(false);
  });

  it("hears of the exit after a large checkpoint that comes later on the other channel", async () => {
    let output: Parameters<typeof wireCommands.sessionAttach>[2]["onmessage"] | undefined;
    commands.sessionAttach.mockImplementationOnce(async (_id, _kind, frames, exit) => {
      output = frames.onmessage;
      exit.onmessage({ exitCode: 1, lost: false, outputBytes: 0, checkpoints: 1 });
      return { status: "ok", data: attached };
    });
    const { heard, events } = listener();
    await tauriSessions.attach!(ID, events, "local");
    expect(heard).toEqual([size, ["attached", attached.at, 7, "vim"]]);
    output!({ screenSnapshot: "last", at: attached.at, size, utf8Prefix: [], above: null });
    expect(heard.slice(2)).toEqual([
      [size, "last", [], attached.at],
      ["exit", 1, false, 0],
    ]);
  });

  it("acknowledges what this view read, not what the view before did", async () => {
    commands.sessionAttach.mockResolvedValueOnce({ status: "ok", data: attached });
    const session = await tauriSessions.attach!(ID, listener().events, "ssh");
    await session.acknowledge(12);
    expect(commands.sessionAcknowledge).toHaveBeenLastCalledWith(ID, 4, 12);
    const first = await tauriSessions.open(
      { kind: "local", project: "home" },
      size,
      listener().events,
    );
    await first.acknowledge(3);
    expect(commands.sessionAcknowledge).toHaveBeenLastCalledWith("1", 1, 3);
  });

  it("names the agent it runs", async () => {
    const key = { hostId: "web", instance: "i", runtimeId: "r" };
    commands.sessionAttach.mockResolvedValueOnce({
      status: "ok",
      data: {
        ...attached,
        kind: "ssh",
        agent: { key, cli: "codex", project: null, conversation: "c1" },
      },
    });
    const session = await tauriSessions.attach!(ID, listener().events, "ssh");
    expect(session.agentKey).toEqual(key);
    expect(session.conversation).toEqual({ id: "c1", cli: "codex", hostId: "web" });
    expect("fillPassword" in session).toBe(true);
  });

  it("is not found once it ended, and starts nothing in its place", async () => {
    commands.sessionAttach.mockImplementationOnce(async (_id, _kind, output) => {
      output.onmessage({ screenSnapshot: "$ ", at: 0, size, utf8Prefix: [], above: null });
      return { status: "error", error: { code: "not_found", message: "no such session" } };
    });
    const opens = shells.length;
    const { heard, events } = listener();
    await expect(tauriSessions.attach!(ID, events, "local")).rejects.toMatchObject({
      code: "not_found",
    });
    expect(heard).toEqual([]);
    expect(shells.length).toBe(opens);
  });
});

it("says what kind of session a pane is for", () => {
  const agent = { kind: "plain-agent", label: "Codex", hostLabel: "" } as const;
  expect(sessionKind({ kind: "local", project: "home" })).toBe("local");
  expect(sessionKind({ kind: "telnet", hostId: "sw", label: "sw" })).toBe("telnet");
  expect(sessionKind({ ...agent, hostId: null })).toBe("local");
  expect(sessionKind({ ...agent, hostId: "web" })).toBe("ssh");
});

it("watches and claims only the opened handle at the revision the user saw", async () => {
  const onControl = vi.fn<NonNullable<SessionEvents["onControl"]>>();
  commands.sessionWatchControl.mockImplementationOnce(async (id, changes) => {
    expect(id).toBe("1");
    changes.onmessage([false, 1, { cols: 120, rows: 40 }]);
    return { status: "ok", data: [true, 0, { cols: 80, rows: 24 }] };
  });
  commands.sessionTakeControl.mockResolvedValueOnce({ status: "ok", data: null });
  const session = await tauriSessions.open(
    { kind: "local", project: "home" },
    { cols: 80, rows: 24 },
    {
      onOutput: () => {},
      onExit: () => {},
      onControl,
    },
  );
  expect(onControl.mock.calls).toEqual([[false, 1, { cols: 120, rows: 40 }]]);
  await session.takeControl?.(1);
  expect(commands.sessionTakeControl).toHaveBeenCalledWith("1", 1);
});

it("brackets the native echo sample and leaves a failed calibration unknown", async () => {
  markClock.mockResolvedValueOnce(undefined);
  const sample = await calibrateBenchmarkEcho("12", 34, 1);
  expect(markClock).toHaveBeenCalledWith(
    "session_acknowledge",
    { id: "12", view: 1, bytes: 0 },
    {
      headers: { "x-tauminus-bench-output": "34/1" },
    },
  );
  expect(sample).toMatchObject({ channel: 34, sequence: 1 });
  expect(sample!.after).toBeGreaterThanOrEqual(sample!.before);
  markClock.mockRejectedValueOnce(new Error("quiet session closed"));
  expect(await calibrateBenchmarkEcho("12", 34, 2)).toBeNull();
});

const SAVED: Extract<SessionSpec, { kind: "host" }> = {
  kind: "host",
  hostId: "db",
  label: "DB",
  target: { destination: { user: "u", host: "db", port: 22 }, route: { kind: "direct" } },
};
const SIZE = { cols: 80, rows: 24 };

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((settle) => {
    resolve = settle;
  });
  return { promise, resolve };
}

type Reply<T> = { status: "ok"; data: T } | { status: "error"; error: CommandError };

function ok<T>(data: T): Reply<T> {
  return { status: "ok", data };
}

function savedOpen(spec: SessionSpec) {
  const abort = new AbortController();
  const opened = tauriSessions.open(spec, SIZE, {
    onOutput: vi.fn<SessionEvents["onOutput"]>(),
    onExit: vi.fn<SessionEvents["onExit"]>(),
    signal: abort.signal,
  });
  return { abort, opened };
}

it("opens a foreground agent on its own PTY and returns its agent key", async () => {
  const request = {
    hostId: null,
    projectId: null,
    folder: "/work",
    cli: "codex",
    args: [],
    executable: null,
  };
  const key = { hostId: null, instance: "plain:1", runtimeId: "pty" };
  commands.agentOpenPlain.mockResolvedValueOnce({
    status: "ok",
    data: { session: "70", key, conversation: "thread-id" },
  });
  const { opened } = savedOpen({
    kind: "plain-agent",
    hostId: null,
    hostLabel: "This computer",
    label: "Codex",
    takeRequest: () => request,
  });
  await expect(opened).resolves.toMatchObject({
    id: "70",
    agentKey: key,
    conversation: { cli: "codex", id: "thread-id", hostId: null },
  });
  expect(commands.agentOpenPlain).toHaveBeenCalledExactlyOnceWith(
    request,
    SIZE,
    expect.anything(),
    expect.anything(),
  );
});

it("preserves an agent policy refusal as a typed session command error", async () => {
  const error: CommandError = { code: "agent_policy_rejected", message: "Cannot start Codex" };
  expect(isCommandError(error)).toBe(true);
  commands.agentOpenPlain.mockResolvedValueOnce({ status: "error", error });
  const { opened } = savedOpen({
    kind: "plain-agent",
    hostId: null,
    hostLabel: "This computer",
    label: "Codex",
    takeRequest: () => ({
      hostId: null,
      projectId: null,
      folder: null,
      cli: "codex",
      args: [],
      executable: null,
    }),
  });
  await expect(opened).rejects.toBeInstanceOf(SessionCommandError);
  await expect(opened).rejects.toMatchObject(error);
});

describe("opening a saved host", () => {
  afterEach(() => vi.clearAllMocks());

  it("cancels a ticket received after the owner aborts without starting a dial", async () => {
    const ticket = deferred<Reply<number>>();
    commands.hostOpenBegin.mockReturnValueOnce(ticket.promise);
    const { abort, opened } = savedOpen(SAVED);
    expect(commands.hostOpenBegin).toHaveBeenCalledWith("db");
    abort.abort();
    ticket.resolve(ok(10));

    await expect(opened).rejects.toMatchObject({ code: "cancelled" });
    expect(commands.hostOpenCancel).toHaveBeenCalledWith(10);
    expect(commands.hostConnect).not.toHaveBeenCalled();
  });

  it("cancels an in-flight dial and closes a shell when success beats the cancellation", async () => {
    const reply = deferred<Reply<string>>();
    commands.hostOpenBegin.mockResolvedValueOnce(ok(11));
    commands.hostConnect.mockReturnValueOnce(reply.promise);
    const { abort, opened } = savedOpen(SAVED);
    await vi.waitFor(() => expect(commands.hostConnect).toHaveBeenCalledOnce());
    abort.abort();
    expect(commands.hostOpenCancel).toHaveBeenCalledWith(11);
    reply.resolve(ok("45"));

    await expect(opened).rejects.toMatchObject({ code: "cancelled" });
    expect(commands.sessionClose).toHaveBeenCalledWith("45");
  });

  it("stops listening for cancellation after handing over a session", async () => {
    commands.hostOpenBegin.mockResolvedValueOnce(ok(12));
    commands.hostConnect.mockResolvedValueOnce(ok("46"));
    const { abort, opened } = savedOpen(SAVED);
    await expect(opened).resolves.toMatchObject({ id: "46" });
    abort.abort();
    expect(commands.hostOpenCancel).not.toHaveBeenCalled();
    expect(commands.sessionClose).not.toHaveBeenCalled();
  });

  it("passes the full output byte count through the exit channel", async () => {
    const onExit = vi.fn<SessionEvents["onExit"]>();
    commands.hostOpenBegin.mockResolvedValueOnce(ok(12));
    await tauriSessions.open(SAVED, SIZE, { onOutput: () => {}, onExit });
    const exit = commands.hostConnect.mock.calls[0]?.[7];
    const outputBytes = 2 ** 32 + 7;
    exit?.onmessage({ exitCode: null, lost: true, outputBytes, checkpoints: 0 });
    expect(onExit).toHaveBeenCalledExactlyOnceWith(null, true, outputBytes);
  });

  it("uses the normal saved-host ticket for an explicit plain shell", async () => {
    commands.hostOpenBegin.mockResolvedValueOnce(ok(19));
    commands.hostConnect.mockResolvedValueOnce(ok("51"));
    const { opened } = savedOpen({ ...SAVED, plain: true });
    await expect(opened).resolves.toMatchObject({ id: "51" });
    expect(commands.hostOpenBegin).toHaveBeenCalledWith("db");
    expect(commands.hostConnect.mock.calls[0]?.slice(0, 4)).toEqual(["db", 19, true, SIZE]);
  });

  it("opens an identity-backed host by ID when its display username is pending", async () => {
    const host = {
      id: "db",
      label: "DB",
      address: "fixture.invalid",
      protocol: "ssh" as const,
      settings: { identity: "reader" },
      group: null,
      target: null,
      sshPort: 22,
      problem: null,
      notes: "",
      favourite: false,
      tags: [],
      forwardsAgent: false,
      forwards: [],
      startup: [],
    };
    const spec = specFor(host);
    if (typeof spec === "string") throw new Error(spec);
    expect(spec).toMatchObject({ kind: "host", hostId: "db", target: null });
    expect(plainSshSpec(host)).toMatchObject({ hostId: "db", plain: true });
    commands.hostOpenBegin.mockResolvedValueOnce(ok(19));
    commands.hostConnect.mockResolvedValueOnce(ok("51"));
    await expect(savedOpen(spec).opened).resolves.toMatchObject({ id: "51" });
    expect(commands.hostOpenBegin).toHaveBeenCalledWith("db");
    expect(commands.hostConnect.mock.calls[0]?.slice(0, 2)).toEqual(["db", 19]);
    const invalid = { ...host, problem: "No username for the jump host" };
    expect(specFor(invalid)).toBe(invalid.problem);
    expect(plainSshSpec(invalid)).toBeUndefined();
  });
});

const TOUCH: PromptRequest = {
  id: 7,
  prompt: { kind: "securityKeyTouch", keyPath: "~/.ssh/id_ed25519_sk" },
};

describe("promptChannel", () => {
  it("aborts a withdrawn question and sends no answer for it", async () => {
    replies.length = 0;
    let seen: AbortSignal | undefined;
    const channel = promptChannel(
      (_, withdrawn) =>
        new Promise<AnswerSpec>((resolve) => {
          seen = withdrawn;
          withdrawn?.addEventListener("abort", () => resolve({ kind: "cancel" }));
        }),
    );
    channel.onmessage(TOUCH);
    expect(seen?.aborted).toBe(false);
    channel.onmessage({ id: 7, prompt: { kind: "withdrawn" } });
    expect(seen?.aborted).toBe(true);
    await vi.waitFor(() => expect(seen?.aborted).toBe(true));
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(replies).toEqual([]);

    // A withdrawal for a question it never had changes nothing.
    channel.onmessage({ id: 99, prompt: { kind: "withdrawn" } });
    expect(replies).toEqual([]);
  });

  it("sends an answered question's answer, and a cancel when asking fails", async () => {
    replies.length = 0;
    const channel = promptChannel(async (prompt) =>
      prompt.kind === "password" ? { kind: "secret", value: "pw" } : Promise.reject(new Error()),
    );
    channel.onmessage({ id: 1, prompt: { kind: "password", endpoint: "a@db" } });
    channel.onmessage(TOUCH);
    await vi.waitFor(() => expect(replies).toHaveLength(2));
    expect(replies).toContainEqual([1, { kind: "secret", value: "pw" }]);
    expect(replies).toContainEqual([7, { kind: "cancel" }]);
    // Withdrawn after it was answered: nothing more is sent.
    channel.onmessage({ id: 1, prompt: { kind: "withdrawn" } });
    await new Promise((resolve) => setTimeout(resolve, 10));
    expect(replies).toHaveLength(2);
  });
});

describe("tauriSessions", () => {
  it("passes the saved host and project ids when opening an SSH shell", async () => {
    commands.hostConnect.mockClear();
    commands.hostOpenBegin
      .mockResolvedValueOnce(ok(23))
      .mockResolvedValueOnce(ok(24))
      .mockResolvedValueOnce(ok(25))
      .mockResolvedValueOnce(ok(26));
    const events = { onOutput: () => {}, onExit: () => {} };
    const size = { cols: 80, rows: 24 };
    const host: SessionSpec = {
      kind: "host",
      hostId: "web",
      label: "Web",
      target: {
        destination: { host: "web.test", port: 22, user: "me" },
        route: { kind: "direct" },
      },
    };
    await tauriSessions.open({ ...host, project: "api" }, size, events);
    await tauriSessions.open(host, size, events);
    await tauriSessions.open({ ...host, project: "api", restoreProjectFolder: true }, size, events);
    await tauriSessions.open({ ...host, project: "api", folder: "/fixed" }, size, events);
    expect(commands.hostConnect.mock.calls.map((args) => args.slice(0, 6))).toEqual([
      ["web", 23, null, size, "api", null],
      ["web", 24, null, size, null, null],
      ["web", 25, null, size, "api", { kind: "project" }],
      ["web", 26, null, size, "api", { kind: "path", path: "/fixed" }],
    ]);
  });

  it("opens a shell of This computer in its project's folder", async () => {
    shells.length = 0;
    const events = { onOutput: () => {}, onExit: () => {} };
    const size = { cols: 80, rows: 24 };
    const local = await tauriSessions.open({ kind: "local", project: "api" }, size, events);
    expect(Object.hasOwn(local, "fillOffer")).toBe(false);
    expect(Object.hasOwn(local, "fillPassword")).toBe(false);
    await tauriSessions.open({ kind: "local", project: "home" }, size, events);
    expect(shells).toEqual([
      ["api", null],
      ["home", null],
    ]);
  });

  it("passes a shell picked for one session to the backend", async () => {
    shells.length = 0;
    const events = { onOutput: () => {}, onExit: () => {} };
    const size = { cols: 80, rows: 24 };
    await tauriSessions.open({ kind: "local", project: "api", shell: "/bin/zsh" }, size, events);
    expect(shells).toEqual([["api", "/bin/zsh"]]);
  });
});
