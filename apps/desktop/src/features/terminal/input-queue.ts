// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

type InputChunk =
  | { kind: "text"; data: string; isolated?: boolean }
  | { kind: "reply"; data: string; epoch: number }
  | { kind: "automatic"; write: () => Promise<boolean>; finish: (sent: boolean) => void }
  | { kind: "bytes"; data: Uint8Array }
  /**
   * The saved host's password, which the backend types: in turn with the
   * keys around it, never merged. `done` hears how it went.
   */
  | { kind: "secret"; seen: number; done: (error?: unknown) => void };

export interface InputSink {
  writeText(data: string): Promise<void>;
  writeReply(data: string, epoch: number): Promise<void>;
  writeBytes(data: Uint8Array): Promise<void>;
  fillPassword(seen: number): Promise<void>;
}

/**
 * Maximum UTF-8 bytes sent in a single `writeText` sink call. Kept well under
 * the 1 MiB backend IPC string cap while amortizing round trips for large
 * pastes.
 */
export const MAX_CHUNK_BYTES = 256 * 1024;

/**
 * Maximum raw bytes sent in a single `writeBytes` sink call, matching the
 * backend IPC JSON array element cap (`MAX_ARRAY_ITEMS = 65_536`) since
 * `session_write_bytes` serializes bytes as `number[]`.
 */
export const MAX_BYTE_CHUNK = 65_536;

/**
 * Finds the longest UTF-16 prefix of `text` whose UTF-8 encoding fits within
 * `maxBytes`, without splitting a UTF-16 surrogate pair.
 */
function utf8Prefix(text: string, maxBytes: number): { index: number; bytes: number } {
  let bytes = 0;
  let i = 0;
  while (i < text.length) {
    const code = text.charCodeAt(i);
    if (code < 0x80) {
      if (bytes + 1 > maxBytes) break;
      bytes += 1;
      i += 1;
      continue;
    }
    if (code < 0x800) {
      if (bytes + 2 > maxBytes) break;
      bytes += 2;
      i += 1;
      continue;
    }
    if (code >= 0xd800 && code <= 0xdbff && i + 1 < text.length) {
      const next = text.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        if (bytes + 4 > maxBytes) break;
        bytes += 4;
        i += 2;
        continue;
      }
    }
    if (bytes + 3 > maxBytes) break;
    bytes += 3;
    i += 1;
  }
  return { index: i, bytes };
}

/**
 * Sends terminal input in order, with at most one IPC call in flight.
 *
 * Each `session_write` runs as its own task on the backend, so two calls in
 * flight can reach the shell in either order. This queue sends one call at a
 * time and merges everything typed meanwhile into the next call, splitting
 * bursts larger than `MAX_CHUNK_BYTES` so every call stays under the backend
 * IPC size limit without breaking UTF-16 surrogate pairs.
 *
 * Only adjacent ordinary text or byte chunks merge. An isolated paste may
 * span several writes, but never shares one with its neighbors. Each emulator
 * reply gets its own write. The queue is an array with a head index,
 * compacted once the consumed prefix is at least half the array, so `push` and
 * taking a chunk are O(1) amortized.
 */
export class InputQueue {
  readonly #sink: InputSink;
  readonly #onError: (error: unknown) => void;
  #pending: InputChunk[] = [];
  #head = 0;
  #inFlight = false;
  #closed = false;

  constructor(sink: InputSink, onError: (error: unknown) => void) {
    this.#sink = sink;
    this.#onError = onError;
  }

  push(chunk: InputChunk): void {
    if (this.#closed) {
      if (chunk.kind === "secret") chunk.done(new Error("the pane is closed"));
      if (chunk.kind === "automatic") chunk.finish(false);
      return;
    }
    if ((chunk.kind === "text" || chunk.kind === "bytes") && chunk.data.length === 0) {
      return;
    }
    this.#pending.push(chunk);
    if (!this.#inFlight) {
      void this.#drain();
    }
  }

  /** Drops queued input; later pushes still go out. */
  clear(): void {
    this.#drop();
  }

  /** Drops queued input; later pushes are ignored. */
  close(): void {
    this.#closed = true;
    this.#drop();
  }

  #drop(): void {
    for (const chunk of this.#pending.slice(this.#head)) {
      if (chunk.kind === "secret") chunk.done(new Error("dropped"));
      if (chunk.kind === "automatic") chunk.finish(false);
    }
    this.#pending = [];
    this.#head = 0;
  }

  get idle(): boolean {
    return !this.#inFlight && this.#head === this.#pending.length;
  }

  async #drain(): Promise<void> {
    this.#inFlight = true;
    try {
      for (let next = this.#takeMerged(); next; next = this.#takeMerged()) {
        if (next.kind === "automatic") {
          let sent = false;
          try {
            // oxlint-disable-next-line no-await-in-loop -- terminal writes are serialized
            sent = await next.write();
          } catch (error) {
            this.#onError(error);
          } finally {
            next.finish(sent);
          }
          continue;
        }
        if (next.kind === "secret") {
          try {
            // oxlint-disable-next-line no-await-in-loop -- sequential by design: order matters
            await this.#sink.fillPassword(next.seen);
            next.done();
          } catch (error) {
            next.done(error);
          }
          continue;
        }
        try {
          if (next.kind === "reply") {
            // oxlint-disable-next-line no-await-in-loop -- each reply is one ordered frame
            await this.#sink.writeReply(next.data, next.epoch);
          } else {
            // oxlint-disable-next-line no-await-in-loop -- sequential by design: order matters
            await (next.kind === "text"
              ? this.#sink.writeText(next.data)
              : this.#sink.writeBytes(next.data));
          }
        } catch (error) {
          this.#onError(error);
        }
      }
    } finally {
      this.#inFlight = false;
    }
  }

  #compact(): void {
    if (this.#head === this.#pending.length) {
      this.#pending = [];
      this.#head = 0;
    } else if (this.#head * 2 >= this.#pending.length) {
      // Each element moves at most once per halving: O(1) amortized.
      this.#pending = this.#pending.slice(this.#head);
      this.#head = 0;
    }
  }

  /**
   * Removes the leading run of same-kind chunks, bounded by `MAX_CHUNK_BYTES`,
   * and returns it as one chunk. Any overflow remains at the head of the queue.
   */
  #takeMerged(): InputChunk | undefined {
    const first = this.#pending[this.#head];
    if (!first) {
      return undefined;
    }
    if (first.kind !== "text" && first.kind !== "bytes") {
      this.#head += 1;
      this.#compact();
      return first;
    }
    if (first.kind === "text") {
      let text = "";
      let remaining = MAX_CHUNK_BYTES;
      while (this.#head < this.#pending.length && remaining > 0) {
        const chunk = this.#pending[this.#head];
        if (chunk?.kind !== "text" || (text.length > 0 && (first.isolated || chunk.isolated))) {
          break;
        }
        const { index, bytes } = utf8Prefix(chunk.data, remaining);
        if (index === 0) {
          break;
        }
        if (index === chunk.data.length) {
          text += chunk.data;
          remaining -= bytes;
          this.#head += 1;
        } else {
          text += chunk.data.slice(0, index);
          this.#pending[this.#head] = { ...chunk, data: chunk.data.slice(index) };
          break;
        }
      }
      this.#compact();
      return { kind: "text", data: text };
    }
    const parts: Uint8Array[] = [];
    let total = 0;
    while (this.#head < this.#pending.length && total < MAX_BYTE_CHUNK) {
      const chunk = this.#pending[this.#head];
      if (chunk?.kind !== "bytes") {
        break;
      }
      const remaining = MAX_BYTE_CHUNK - total;
      if (chunk.data.length <= remaining) {
        parts.push(chunk.data);
        total += chunk.data.length;
        this.#head += 1;
      } else {
        parts.push(chunk.data.subarray(0, remaining));
        total += remaining;
        this.#pending[this.#head] = { kind: "bytes", data: chunk.data.subarray(remaining) };
        break;
      }
    }
    this.#compact();
    if (parts.length === 1 && parts[0]) {
      return { kind: "bytes", data: parts[0] };
    }
    const bytes = new Uint8Array(total);
    let offset = 0;
    for (const part of parts) {
      bytes.set(part, offset);
      offset += part.length;
    }
    return { kind: "bytes", data: bytes };
  }
}

/**
 * xterm.js reports legacy mouse input through `onBinary` as a string whose
 * code units are bytes (0-255). Encoding it as UTF-8 would corrupt values
 * above 127, so map code units to bytes directly. O(n).
 */
export function binaryStringToBytes(data: string): Uint8Array {
  const bytes = new Uint8Array(data.length);
  for (let i = 0; i < data.length; i += 1) {
    bytes[i] = data.charCodeAt(i) & 0xff;
  }
  return bytes;
}
