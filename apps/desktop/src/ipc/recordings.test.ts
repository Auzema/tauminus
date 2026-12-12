// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { Channel } from "@tauri-apps/api/core";
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { commands } from "./bindings.ts";
import { Cast } from "@/features/recording/cast.ts";
import { tauriRecordings } from "./recordings.ts";

beforeEach(() => {
  vi.stubGlobal("window", { crypto: globalThis.crypto });
  vi.useFakeTimers();
});

afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

it.each(["before", "after", "across"] as const)(
  "plays all output when the recording channel delivers %s the command reply",
  async (timing) => {
    const header = '{"version":2,"width":80,"height":24}\n';
    const output = "PowerShell replay " + "x".repeat(1200);
    const event = JSON.stringify([0.25, "o", output]) + "\n";
    mockIPC((command, args) => {
      if (
        command !== "recording_read" ||
        !args ||
        !("onChunk" in args) ||
        !(args["onChunk"] instanceof Channel)
      ) {
        throw new Error("Expected the recording read channel");
      }
      const channel = args["onChunk"];
      const sendHeader = () => channel.onmessage(new TextEncoder().encode(header).buffer);
      if (timing === "across") sendHeader();
      const deliver = () => {
        if (timing !== "across") sendHeader();
        channel.onmessage(new TextEncoder().encode(event).buffer);
        channel.onmessage(new ArrayBuffer(0));
      };
      if (timing === "before") deliver();
      else setTimeout(deliver, 1);
      return { complete: timing !== "across" };
    });

    const chunks: Uint8Array[] = [];
    const replay = tauriRecordings
      .read("recording", (bytes) => chunks.push(bytes))
      .then((complete) => {
        const cast = Cast.parse(Buffer.concat(chunks));
        return { complete, output: cast.data(0, new TextDecoder()) };
      });
    await Promise.all([
      expect(replay).resolves.toEqual({ complete: timing !== "across", output }),
      vi.advanceTimersByTimeAsync(1),
    ]);
  },
);

it("detaches a stalled read and reports a channel error before the caller can use partial data", async () => {
  mockIPC(() => undefined);
  let stale!: Channel<ArrayBuffer>;
  const { __TAURI_INTERNALS__: runtime } = window;
  const callbacks: unknown = Reflect.get(runtime, "callbacks");
  if (!(callbacks instanceof Map)) throw new Error("Missing Tauri test callback registry");
  vi.spyOn(commands, "recordingRead").mockImplementationOnce(async (_id, channel) => {
    stale = channel;
    return { status: "ok", data: { complete: false } };
  });
  const onChunk = vi.fn<(bytes: Uint8Array) => void>();
  await Promise.all([
    expect(tauriRecordings.read("stalled", onChunk)).rejects.toThrow(/timed out/i),
    vi.runAllTimersAsync(),
  ]);
  expect(callbacks.has(stale.id)).toBe(false);
  stale.onmessage(new Uint8Array([65]).buffer);
  expect(onChunk).not.toHaveBeenCalled();
  vi.spyOn(commands, "recordingRead").mockImplementationOnce(async (_id, channel) => {
    expect(channel.id).not.toBe(stale.id);
    channel.onmessage(Uint8Array.of(66).buffer);
    channel.onmessage(new ArrayBuffer(0));
    return { status: "ok", data: { complete: true } };
  });
  await expect(tauriRecordings.read("stalled", onChunk)).resolves.toBe(true);
  expect(onChunk).toHaveBeenCalledExactlyOnceWith(Uint8Array.of(66));
});

it("returns a delayed saved checkpoint and treats an absent checkpoint as an empty result", async () => {
  mockIPC(() => undefined);
  const saved = JSON.stringify({ checkpoints: ["screen".repeat(256)] });
  vi.spyOn(commands, "recordingCheckpoints")
    .mockImplementationOnce(async (_id, channel) => {
      setTimeout(() => channel.onmessage(new TextEncoder().encode(saved).buffer), 1);
      return { status: "ok", data: true };
    })
    .mockResolvedValueOnce({ status: "ok", data: false });
  await Promise.all([
    expect(tauriRecordings.checkpoints("recording")).resolves.toBe(saved),
    vi.advanceTimersByTimeAsync(1),
  ]);
  await expect(tauriRecordings.checkpoints("without-checkpoints")).resolves.toBeNull();
});
