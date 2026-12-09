// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { mockIPC } from "@tauri-apps/api/mocks";
import { Channel, type invoke } from "@tauri-apps/api/core";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { commands } from "./bindings.ts";
import { tauriInspector } from "./inspector.ts";
import { onGitRefresh } from "./git-refresh.ts";
import { FakeProjectFilesClient } from "./fake-project-files.ts";
import { asciiJsonHeader, createByteCollector } from "./project-files.ts";

const chunk = (...bytes: number[]) => Uint8Array.from(bytes).buffer;

beforeEach(() => {
  vi.stubGlobal("window", { crypto: globalThis.crypto });
  mockIPC(() => undefined);
});

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
  vi.restoreAllMocks();
});

describe("project file byte channel", () => {
  it("collects chunks on both sides of the metadata reply", async () => {
    const collector = createByteCollector(8);
    collector.channel.onmessage(chunk(1, 2));
    const pending = collector.collect(3);
    collector.channel.onmessage(chunk(3));
    expect(await pending).toEqual(Uint8Array.of(1, 2, 3));
  });

  it("carries the preview scope and collects raw bytes through both inspector commands", async () => {
    const scope = { host: "saved", root: "/work", context: "effective-target" };
    const files = new FakeProjectFilesClient();
    await files.write("project", "note.txt", "hi");
    const note = await files.read("project", "note.txt");
    if (note.kind !== "text") throw new Error("Expected a text fixture");
    const { bytes, ...metadata } = note;
    const received: string[] = [];
    mockIPC((command, args) => {
      received.push(command);
      expect(args).toMatchObject({ projectId: "project", scope, path: "note.txt" });
      if (!args || !("onData" in args) || !(args["onData"] instanceof Channel)) {
        throw new Error("Missing preview output channel");
      }
      const { onData } = args;
      if (command === "inspector_read") {
        onData.onmessage(bytes.slice().buffer);
        return metadata;
      }
      expect(command).toBe("inspector_read_range");
      expect(args).toHaveProperty("range", { offset: 1, length: 1 });
      onData.onmessage(bytes.slice(1, 2).buffer);
      return { entry: note.entry, offset: 1, length: 1, eof: true, bom: "utf16Be" };
    });
    await expect(tauriInspector.read("project", "note.txt", scope)).resolves.toMatchObject({
      bytes: new TextEncoder().encode("hi"),
    });
    await expect(
      tauriInspector.readRange("project", "note.txt", 1, 1, scope),
    ).resolves.toMatchObject({
      bom: "utf16Be",
      bytes: new TextEncoder().encode("i"),
    });
    expect(received).toEqual(["inspector_read", "inspector_read_range"]);
  });

  it("drops the channel when early chunks cross the limit before metadata arrives", async () => {
    const collector = createByteCollector(3);
    const receive = collector.channel.onmessage;
    collector.channel.onmessage(chunk(1, 2));
    collector.channel.onmessage(chunk(3, 4));
    expect(collector.channel.onmessage).not.toBe(receive);
    await expect(collector.collect(3)).rejects.toThrow(/overrun/i);
  });

  it("rejects a declared size above the limit without waiting for bytes", async () => {
    await expect(createByteCollector(2).collect(3)).rejects.toThrow(/byte count/i);
  });

  it("rejects a nonnumeric range limit before attaching the IPC channel", async () => {
    const invokeRange = vi.spyOn(commands, "inspectorReadRange");
    const scope = { host: "saved", root: "/work", context: "effective-target" };
    await expect(tauriInspector.readRange("p", "a.txt", 0, NaN, scope)).rejects.toThrow(/limit/i);
    expect(invokeRange).not.toHaveBeenCalled();
  });

  it("bounds early range bytes by the caller's requested length", async () => {
    const scope = { host: "saved", root: "/work", context: "effective-target" };
    mockIPC((_command, args) => {
      if (!args || !("onData" in args) || !(args["onData"] instanceof Channel)) {
        throw new Error("Missing range channel");
      }
      args["onData"].onmessage(chunk(1, 2));
      return { offset: 0, length: 1 };
    });
    await expect(tauriInspector.readRange("p", "a.txt", 0, 1, scope)).rejects.toThrow(/overrun/i);
  });

  it("resolves a zero-byte reply immediately", async () => {
    const collector = createByteCollector(8);
    await expect(collector.collect(0)).resolves.toEqual(new Uint8Array());
  });

  it("rejects early and late overruns", async () => {
    const early = createByteCollector(8);
    early.channel.onmessage(chunk(1, 2));
    await expect(early.collect(1)).rejects.toThrow(/overrun/i);
    const late = createByteCollector(8);
    await Promise.all([
      expect(late.collect(1)).rejects.toThrow(/overrun/i),
      Promise.resolve().then(() => late.channel.onmessage(chunk(1, 2))),
    ]);
  });

  it.each([null, -1, 1.5, Number.MAX_SAFE_INTEGER + 1])(
    "rejects invalid byte count %s",
    async (count) => {
      await expect(createByteCollector(8).collect(count)).rejects.toThrow(/byte count/i);
    },
  );

  it("rejects an incomplete reply after the timeout", async () => {
    vi.useFakeTimers();
    const collector = createByteCollector(8);
    collector.channel.onmessage(chunk(1));
    await Promise.all([
      expect(collector.collect(2)).rejects.toThrow(/timed out/i),
      vi.runAllTimersAsync(),
    ]);
  });

  it("detaches the channel when the command fails", async () => {
    let observed:
      | { channel: Channel<ArrayBuffer>; receiver: (bytes: ArrayBuffer) => void }
      | undefined;
    const invoke = vi.spyOn(commands, "inspectorRead");
    invoke.mockImplementation((_id, _scope, _path, channel) => {
      observed = { channel, receiver: channel.onmessage };
      return Promise.resolve({
        status: "error",
        error: { code: "not_found", message: "gone" },
      });
    });
    const scope = { host: "saved", root: "/work", context: "effective-target" };
    await expect(tauriInspector.read("project", "missing.txt", scope)).rejects.toThrow("gone");
    expect(observed).toBeDefined();
    expect(observed?.channel.onmessage).not.toBe(observed?.receiver);
  });
});

it("saves note.txt through Inspector with the scoped header and UTF-8 body", async () => {
  const project = "project";
  const path = "note.txt";
  const text = "café\n";
  const scope = { host: "saved", root: "/work", context: "effective-target" };
  const options = {
    encoding: "utf-8",
    bom: false,
    lineEnding: "lf",
    auto: false,
    expected: { kind: "missing" },
  } as const;
  const files = new FakeProjectFilesClient();
  const saved = { kind: "saved", ...(await files.write(project, path, text)) } as const;
  const receive = vi.fn<typeof invoke>().mockResolvedValue(saved);
  vi.stubGlobal("window", { __TAURI_INTERNALS__: { invoke: receive } });
  const refreshed = vi.fn<Parameters<typeof onGitRefresh>[0]>();
  const stop = onGitRefresh(refreshed);
  try {
    await expect(tauriInspector.write(project, scope, path, text, options)).resolves.toEqual(saved);
    expect(receive).toHaveBeenCalledExactlyOnceWith(
      "inspector_write",
      new TextEncoder().encode(text),
      {
        headers: {
          "x-tauminus-fs-write": JSON.stringify({ projectId: project, scope, path, ...options }),
        },
      },
    );
    expect(refreshed).toHaveBeenCalledWith(project, "editorSaved", undefined);
  } finally {
    stop();
  }
});

it("escapes supplementary Unicode, Vietnamese, and controls in the ASCII header", () => {
  const value = { path: "🌿 Tiếng Việt café\t\n\u0001" };
  const header = asciiJsonHeader(value);
  expect(header).toMatch(/^[\x20-\x7e]*$/);
  expect(header).toContain("\\ud83c\\udf3f");
  expect(JSON.parse(header)).toEqual(value);
});

describe("fake project files", () => {
  it("requires destination parents and moves the entire directory tree", async () => {
    const files = new FakeProjectFilesClient();
    const project = "project";
    await expect(files.write(project, "missing/file", "text")).rejects.toMatchObject({
      code: "not_found",
    });
    await expect(files.create(project, "missing/folder", "dir")).rejects.toMatchObject({
      code: "not_found",
    });
    await files.create(project, "docs", "dir");
    await files.create(project, "docs/child", "dir");
    await files.write(project, "docs/child/file", "text");
    await expect(files.copy(project, "docs", "copy", false)).rejects.toMatchObject({
      code: "invalid_argument",
    });
    await expect(files.rename(project, "docs", "missing/docs", false)).rejects.toMatchObject({
      code: "not_found",
    });
    await files.rename(project, "docs", "archive", false);
    await expect(files.stat(project, "archive/child/file")).resolves.toMatchObject({
      kind: "file",
    });
    await expect(files.stat(project, "docs/child/file")).rejects.toMatchObject({
      code: "not_found",
    });
    await expect(files.write(project, "archive", "text")).rejects.toMatchObject({
      code: "invalid_argument",
    });
  });

  it("enforces private key, binary, and range policies", async () => {
    const files = new FakeProjectFilesClient();
    const project = "project";
    await files.write(project, "identity.txt", "# comment\nAGE-SECRET-KEY-1TEST\n");
    await files.write(project, "bytes", "binary\0");
    await expect(files.read(project, "identity.txt")).resolves.toMatchObject({
      reason: "privateKey",
    });
    await expect(files.readRange(project, "bytes", 0, 1)).rejects.toMatchObject({
      code: "not_allowed",
    });
    await files.write(project, "large", "x".repeat(10 * 1024 * 1024 + 1));
    await expect(files.read(project, "large")).resolves.toMatchObject({ kind: "readOnlyRange" });
    await expect(files.readRange(project, "large", 1, 0)).resolves.toMatchObject({
      length: 0,
      eof: false,
    });
  });
});
