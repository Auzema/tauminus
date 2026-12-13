// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";

import {
  InputQueue,
  type InputSink,
  MAX_BYTE_CHUNK,
  MAX_CHUNK_BYTES,
  binaryStringToBytes,
} from "./input-queue.ts";

/** A sink whose calls resolve only when the test says so. */
class ManualSink implements InputSink {
  calls: (
    | { kind: "text"; data: string }
    | { kind: "reply"; data: string; epoch: number }
    | { kind: "bytes"; data: number[] }
    | { kind: "secret"; data: string }
  )[] = [];
  #resolvers: (() => void)[] = [];
  failNext = false;
  inFlight = 0;
  maxInFlight = 0;

  writeText(data: string): Promise<void> {
    return this.#record({ kind: "text", data });
  }

  writeReply(data: string, epoch: number): Promise<void> {
    return this.#record({ kind: "reply", data, epoch });
  }

  writeBytes(data: Uint8Array): Promise<void> {
    return this.#record({ kind: "bytes", data: [...data] });
  }

  fillPassword(seen: number): Promise<void> {
    return this.#record({ kind: "secret", data: String(seen) });
  }

  #record(call: (typeof this.calls)[number]): Promise<void> {
    this.calls.push(call);
    this.inFlight += 1;
    this.maxInFlight = Math.max(this.maxInFlight, this.inFlight);
    const fail = this.failNext;
    this.failNext = false;
    return new Promise((resolve, reject) => {
      this.#resolvers.push(() => {
        this.inFlight -= 1;
        if (fail) {
          reject(new Error("write failed"));
        } else {
          resolve();
        }
      });
    });
  }

  get pendingCount(): number {
    return this.#resolvers.length;
  }

  async complete(): Promise<void> {
    this.#resolvers.shift()?.();
    await Promise.resolve();
    await Promise.resolve();
  }
}

function hasLoneSurrogate(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = i + 1 < value.length ? value.charCodeAt(i + 1) : 0;
      if (next < 0xdc00 || next > 0xdfff) return true;
      i += 1;
    } else if (code >= 0xdc00 && code <= 0xdfff) {
      return true;
    }
  }
  return false;
}

const text = (data: string) => ({ kind: "text", data }) as const;
const bytes = (...values: number[]) => ({ kind: "bytes", data: new Uint8Array(values) }) as const;

describe("InputQueue", () => {
  it("preserves each reply's epoch and frame between other kinds of input", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    const first = { kind: "reply", data: "\x1b[1;2R", epoch: 4 } as const;
    const second = { ...first, epoch: 5 };
    queue.push(text("key"));
    queue.push(first);
    queue.push(second);
    queue.push(bytes(255));
    await sink.complete();
    await sink.complete();
    await sink.complete();
    expect(sink.calls).toEqual([text("key"), first, second, { kind: "bytes", data: [255] }]);
    expect(sink.maxInFlight).toBe(1);
    await sink.complete();
    expect(queue.idle).toBe(true);
  });

  it("holds an automatic write between manual writes and reports its admission result", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    const write = vi.fn<() => Promise<boolean>>(async () => {
      await sink.writeText("automatic");
      return false;
    });
    const finish = vi.fn<(sent: boolean) => void>();
    queue.push(text("before"));
    queue.push({ kind: "automatic", write, finish });
    queue.push(text("after"));
    expect(write).not.toHaveBeenCalled();
    await sink.complete();
    expect(sink.calls).toEqual([text("before"), text("automatic")]);
    expect(finish).not.toHaveBeenCalled();
    await sink.complete();
    expect(finish.mock.calls).toEqual([[false]]);
    expect(sink.calls.at(-1)).toEqual(text("after"));
    await sink.complete();
    expect(queue.idle).toBe(true);
  });

  it("settles automatic writes dropped by clear, close, and pushes after close", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    const write = vi.fn<() => Promise<boolean>>(async () => true);
    const finishes = [
      vi.fn<(sent: boolean) => void>(),
      vi.fn<(sent: boolean) => void>(),
      vi.fn<(sent: boolean) => void>(),
    ] as const;
    queue.push(text("pending"));
    queue.push({ kind: "automatic", write, finish: finishes[0] });
    queue.clear();
    queue.push({ kind: "automatic", write, finish: finishes[1] });
    queue.close();
    queue.push({ kind: "automatic", write, finish: finishes[2] });
    await sink.complete();
    for (const finish of finishes) expect(finish.mock.calls).toEqual([[false]]);
    expect(write).not.toHaveBeenCalled();
  });

  it("keeps one write in flight and merges what arrives meanwhile", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    queue.push(text("l"));
    queue.push(text("s"));
    queue.push(text("\r"));
    expect(sink.calls).toEqual([{ kind: "text", data: "l" }]);

    await sink.complete();
    expect(sink.calls).toEqual([
      { kind: "text", data: "l" },
      { kind: "text", data: "s\r" },
    ]);
    await sink.complete();
    expect(queue.idle).toBe(true);
  });

  it("keeps consecutive manual pastes apart from queued keys on both sides", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    const first = text("\x1b[200~ra\x1b[201~");
    const second = text("\x1b[200~tch\x1b[201~");
    queue.push(text("s"));
    queue.push(text("c"));
    queue.push({ ...first, isolated: true });
    queue.push({ ...second, isolated: true });
    queue.push(text("\x15"));
    queue.push(text("\r"));
    expect(sink.calls).toEqual([text("s")]);

    while (sink.pendingCount > 0) {
      // oxlint-disable-next-line no-await-in-loop -- release one write at a time
      await sink.complete();
    }
    expect(sink.calls).toEqual([text("s"), text("c"), first, second, text("\x15\r")]);
    expect(sink.maxInFlight).toBe(1);
    expect(queue.idle).toBe(true);
  });

  it("splits an oversized paste at a UTF-8 boundary and keeps its tail separate", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    const start = "\x1b[200~";
    const head = `${start}${"x".repeat(MAX_CHUNK_BYTES - start.length - 1)}`;
    const tail = "😀\x1b[201~";
    queue.push(text("busy"));
    queue.push(text("a"));
    queue.push({ ...text(head + tail), isolated: true });
    queue.push(text("b"));

    while (sink.pendingCount > 0) {
      // oxlint-disable-next-line no-await-in-loop -- release one write at a time
      await sink.complete();
    }
    expect(sink.calls).toEqual([text("busy"), text("a"), text(head), text(tail), text("b")]);
    expect(sink.maxInFlight).toBe(1);
    expect(queue.idle).toBe(true);
  });

  it("preserves order between text and bytes", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    queue.push(text("a"));
    queue.push(bytes(0x1b, 0xff));
    queue.push(bytes(0x80));
    queue.push(text("b"));
    for (let i = 0; i < 3; i += 1) {
      // oxlint-disable-next-line no-await-in-loop -- each write completes in order
      await sink.complete();
    }
    expect(sink.calls).toEqual([
      { kind: "text", data: "a" },
      { kind: "bytes", data: [0x1b, 0xff, 0x80] },
      { kind: "text", data: "b" },
    ]);
  });

  it("reports a failed write and keeps sending later input", async () => {
    const sink = new ManualSink();
    const onError = vi.fn<(error: unknown) => void>();
    const queue = new InputQueue(sink, onError);
    sink.failNext = true;
    queue.push(text("x"));
    queue.push(text("y"));
    await sink.complete();
    expect(onError).toHaveBeenCalledOnce();
    expect(sink.calls.at(-1)).toEqual({ kind: "text", data: "y" });
  });

  it("ignores empty chunks and input after close", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    queue.push(text(""));
    expect(sink.calls).toEqual([]);
    queue.push(text("a"));
    queue.push(text("b"));
    queue.close();
    queue.push(text("c"));
    await sink.complete();
    expect(sink.calls).toEqual([{ kind: "text", data: "a" }]);
  });

  it("splits a 2 MiB ASCII paste into chunks under 1 MiB with one write in flight", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    const encoder = new TextEncoder();
    const twoMiB = 2 * 1024 * 1024;
    const payload = "A".repeat(twoMiB);

    queue.push(text(payload));
    expect(sink.calls).toHaveLength(1);
    expect(sink.inFlight).toBe(1);

    while (sink.pendingCount > 0) {
      // oxlint-disable-next-line no-await-in-loop -- draining serialized writes one at a time
      await sink.complete();
    }

    expect(queue.idle).toBe(true);
    expect(sink.maxInFlight).toBe(1);
    expect(sink.calls.length).toBeGreaterThan(1);

    let reassembled = "";
    for (const call of sink.calls) {
      expect(call.kind).toBe("text");
      if (call.kind !== "text") continue;
      const utf8Bytes = encoder.encode(call.data).byteLength;
      expect(utf8Bytes).toBeGreaterThan(0);
      expect(utf8Bytes).toBeLessThanOrEqual(MAX_CHUNK_BYTES);
      expect(utf8Bytes).toBeLessThan(1024 * 1024);
      reassembled += call.data;
    }
    expect(reassembled).toBe(payload);
  });

  it("caps coalesced bursts pushed while a write is in flight under 1 MiB", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    const encoder = new TextEncoder();
    const part = "B".repeat(200 * 1024);

    queue.push(text("head"));
    // Queue 7 * 200 KiB = 1.4 MiB while "head" is in flight.
    for (let i = 0; i < 7; i += 1) {
      queue.push(text(part));
    }

    while (sink.pendingCount > 0) {
      // oxlint-disable-next-line no-await-in-loop -- draining serialized writes one at a time
      await sink.complete();
    }

    expect(queue.idle).toBe(true);
    expect(sink.maxInFlight).toBe(1);
    let reassembled = "";
    for (const call of sink.calls) {
      expect(call.kind).toBe("text");
      if (call.kind !== "text") continue;
      const utf8Bytes = encoder.encode(call.data).byteLength;
      expect(utf8Bytes).toBeLessThanOrEqual(MAX_CHUNK_BYTES);
      expect(utf8Bytes).toBeLessThan(1024 * 1024);
      reassembled += call.data;
    }
    expect(reassembled).toBe(`head${part.repeat(7)}`);
  });

  it("never splits UTF-16 surrogate pairs or corrupts multi-byte UTF-8 across chunk boundaries", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    const encoder = new TextEncoder();
    // Misalign by 1 ASCII byte so 4-byte emoji and 3-byte CJK code points
    // straddle MAX_CHUNK_BYTES boundaries.
    const emojiBlock = "🚀".repeat(Math.ceil(MAX_CHUNK_BYTES / 4) + 5);
    const cjkBlock = "漢".repeat(Math.ceil(MAX_CHUNK_BYTES / 3) + 5);
    const twoByteBlock = "é".repeat(Math.ceil(MAX_CHUNK_BYTES / 2) + 5);
    const payload = `x${emojiBlock}y${cjkBlock}z${twoByteBlock}`;

    queue.push(text(payload));
    while (sink.pendingCount > 0) {
      // oxlint-disable-next-line no-await-in-loop -- draining serialized writes one at a time
      await sink.complete();
    }

    expect(queue.idle).toBe(true);
    expect(sink.maxInFlight).toBe(1);
    expect(sink.calls.length).toBeGreaterThanOrEqual(4);

    let reassembled = "";
    for (const call of sink.calls) {
      expect(call.kind).toBe("text");
      if (call.kind !== "text") continue;
      expect(hasLoneSurrogate(call.data)).toBe(false);
      const utf8Bytes = encoder.encode(call.data).byteLength;
      expect(utf8Bytes).toBeGreaterThan(0);
      expect(utf8Bytes).toBeLessThanOrEqual(MAX_CHUNK_BYTES);
      expect(utf8Bytes).toBeLessThan(1024 * 1024);
      reassembled += call.data;
    }
    expect(reassembled).toBe(payload);
  });

  it("splits large byte writes under MAX_BYTE_CHUNK with one write in flight", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    const payload = new Uint8Array(MAX_BYTE_CHUNK * 2 + 123);
    for (let i = 0; i < payload.length; i += 1) {
      payload[i] = i & 0xff;
    }

    queue.push({ kind: "bytes", data: payload });
    expect(sink.calls).toHaveLength(1);
    await sink.complete();
    await sink.complete();
    await sink.complete();
    expect(queue.idle).toBe(true);

    expect(sink.maxInFlight).toBe(1);
    expect(sink.calls).toHaveLength(3);
    const reassembled = new Uint8Array(payload.length);
    let offset = 0;
    for (const call of sink.calls) {
      expect(call.kind).toBe("bytes");
      if (call.kind !== "bytes") continue;
      expect(call.data.length).toBeLessThanOrEqual(MAX_BYTE_CHUNK);
      reassembled.set(call.data, offset);
      offset += call.data.length;
    }
    expect(reassembled).toEqual(payload);
  });

  it("drops remaining pieces of a large paste when clear is called mid-flight", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    queue.push(text("Z".repeat(MAX_CHUNK_BYTES * 3)));
    expect(sink.calls).toHaveLength(1);
    queue.clear();
    await sink.complete();
    expect(queue.idle).toBe(true);
    expect(sink.calls).toHaveLength(1);
  });
});

describe("binaryStringToBytes", () => {
  it("maps code units to bytes without UTF-8 encoding", () => {
    expect([...binaryStringToBytes("\x1b[M\xff\x80")]).toEqual([0x1b, 0x5b, 0x4d, 0xff, 0x80]);
  });

  it("returns an empty array for an empty string", () => {
    expect(binaryStringToBytes("")).toHaveLength(0);
  });

  it("sends a fill in turn with the keys around it, never merged, and says how it went", async () => {
    const sink = new ManualSink();
    const queue = new InputQueue(sink, vi.fn<(error: unknown) => void>());
    const outcomes: string[] = [];
    queue.push(text("a"));
    queue.push({ kind: "secret", seen: 7, done: (e) => outcomes.push(e ? "failed" : "ok") });
    queue.push(text("b"));
    queue.push(text("c"));
    await sink.complete();
    await sink.complete();
    await sink.complete();
    expect(sink.calls).toEqual([text("a"), { kind: "secret", data: "7" }, text("bc")]);
    expect(outcomes).toEqual(["ok"]);
    // Dropped before it went: it hears that too.
    sink.failNext = false;
    queue.push(text("x"));
    queue.push({ kind: "secret", seen: 9, done: (e) => outcomes.push(e ? "dropped" : "ok") });
    queue.clear();
    await sink.complete();
    expect(outcomes).toEqual(["ok", "dropped"]);
  });
});
