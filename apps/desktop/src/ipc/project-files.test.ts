// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { mockIPC } from "@tauri-apps/api/mocks";
import { Channel } from "@tauri-apps/api/core";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { commands } from "./bindings.ts";
import { tauriInspector } from "./inspector.ts";
import { FakeProjectFilesClient } from "./fake-project-files.ts";
import { asciiJsonHeader, createByteCollector, tauriProjectFiles } from "./project-files.ts";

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
    const collector = createByteCollector();
    collector.channel.onmessage(chunk(1, 2));
    const pending = collector.collect(3);
    collector.channel.onmessage(chunk(3));
    expect(await pending).toEqual(Uint8Array.of(1, 2, 3));
  });

  it("carries the preview scope and collects raw bytes through both inspector commands", async () => {
    const scope = { host: "saved", root: "/work", context: "effective-target" };
    const files = new FakeProjectFilesClient();
    await files.write("project", "notes", "hello");
    const entry = await files.stat("project", "notes");
    const received: string[] = [];
    mockIPC((command, args) => {
      received.push(command);
      expect(args).toMatchObject({ projectId: "project", scope, path: "notes" });
      if (!args || !("onData" in args) || !(args["onData"] instanceof Channel)) {
        throw new Error("Missing preview output channel");
      }
      const { onData } = args;
      if (command === "inspector_read") {
        onData.onmessage(chunk(10, 11));
        return {
          kind: "text",
          entry,
          byteLength: 2,
          encoding: "utf-8",
          bom: false,
          lineEnding: "lf",
          mixedLineEndings: false,
          sha256: "test",
        };
      }
      expect(command).toBe("inspector_read_range");
      expect(args).toHaveProperty("range", { offset: 1, length: 1 });
      onData.onmessage(chunk(11));
      return { entry, offset: 1, length: 1, eof: true, bom: "utf16Be" };
    });
    await expect(tauriInspector.read("project", "notes", scope)).resolves.toMatchObject({
      bytes: Uint8Array.of(10, 11),
    });
    await expect(tauriInspector.readRange("project", "notes", 1, 1, scope)).resolves.toMatchObject({
      bom: "utf16Be",
      bytes: Uint8Array.of(11),
    });
    expect(received).toEqual(["inspector_read", "inspector_read_range"]);
  });

  it("resolves a zero-byte reply immediately", async () => {
    const collector = createByteCollector();
    await expect(collector.collect(0)).resolves.toEqual(new Uint8Array());
  });

  it("rejects early and late overruns", async () => {
    const early = createByteCollector();
    early.channel.onmessage(chunk(1, 2));
    await expect(early.collect(1)).rejects.toThrow(/overrun/i);
    const late = createByteCollector();
    await Promise.all([
      expect(late.collect(1)).rejects.toThrow(/overrun/i),
      Promise.resolve().then(() => late.channel.onmessage(chunk(1, 2))),
    ]);
  });

  it.each([null, -1, 1.5, Number.MAX_SAFE_INTEGER + 1])(
    "rejects invalid byte count %s",
    async (count) => {
      await expect(createByteCollector().collect(count)).rejects.toThrow(/byte count/i);
    },
  );

  it("rejects an incomplete reply after the timeout", async () => {
    vi.useFakeTimers();
    const collector = createByteCollector();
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
    const invoke = vi.spyOn(commands, "fsRead");
    invoke.mockImplementation((_id, _path, _encoding, channel) => {
      observed = { channel, receiver: channel.onmessage };
      return Promise.resolve({
        status: "error",
        error: { code: "not_found", message: "gone" },
      });
    });
    await expect(tauriProjectFiles.read("project", "missing.txt")).rejects.toThrow("gone");
    expect(observed).toBeDefined();
    expect(observed?.channel.onmessage).not.toBe(observed?.receiver);
  });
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
