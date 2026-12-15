// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * A kept command output's records, as `command_output_read` sends them
 * (ADR 0048): each `tag (1) | length (u32 LE) | payload`. The backend
 * checked them; this reads them as bounded all the same.
 */

/** Most bytes one record may carry, as the backend writes them. */
const MAX_RECORD = 64 * 1024;
/** Most bytes a whole output may take: 64 MiB of output and room for its records. */
const MAX_OUTPUT_FILE = 64 * 1024 * 1024 + 64 * 1024;
const HEADER = 5;

type Omission = "altScreen" | "cap" | "behind";

export type OutputRecord =
  | { kind: "begin"; cols: number; rows: number }
  | { kind: "bytes"; bytes: Uint8Array }
  | { kind: "resize"; cols: number; rows: number }
  | { kind: "omitted"; why: Omission; bytes: number }
  | { kind: "end"; exit: number | null; cut: boolean };

const OMISSIONS: Record<number, Omission> = { 1: "altScreen", 2: "cap", 3: "behind" };

/** Reads records from pieces as they arrive. Holds at most one record. */
export class RecordReader {
  #held = new Uint8Array(0);
  #read = 0;

  /** Appends the records `chunk` completes to `out`; throws on a malformed one. */
  push(chunk: Uint8Array, out: OutputRecord[]): void {
    this.#read += chunk.length;
    if (this.#read > MAX_OUTPUT_FILE) throw new Error("the output is larger than any kept");
    let data = chunk;
    if (this.#held.length > 0) {
      const joined = new Uint8Array(this.#held.length + chunk.length);
      joined.set(this.#held);
      joined.set(chunk, this.#held.length);
      data = joined;
    }
    let at = 0;
    while (data.length - at >= HEADER) {
      const view = new DataView(data.buffer, data.byteOffset + at, HEADER);
      const len = view.getUint32(1, true);
      if (len > MAX_RECORD) throw malformed();
      if (data.length - at < HEADER + len) break;
      out.push(record(data[at] ?? 0, data.subarray(at + HEADER, at + HEADER + len)));
      at += HEADER + len;
    }
    this.#held = data.slice(at);
  }
}

const malformed = () => new Error("a record of the output is malformed");

function record(tag: number, payload: Uint8Array): OutputRecord {
  const view = new DataView(payload.buffer, payload.byteOffset, payload.byteLength);
  switch (tag) {
    case 1:
      if (payload.length !== 13) throw malformed();
      return { kind: "begin", cols: view.getUint16(9, true), rows: view.getUint16(11, true) };
    case 2:
      if (payload.length === 0) throw malformed();
      return { kind: "bytes", bytes: payload };
    case 3:
      if (payload.length !== 4) throw malformed();
      return { kind: "resize", cols: view.getUint16(0, true), rows: view.getUint16(2, true) };
    case 4: {
      const why = OMISSIONS[payload[0] ?? 0];
      if (payload.length !== 9 || !why) throw malformed();
      return { kind: "omitted", why, bytes: Number(view.getBigUint64(1, true)) };
    }
    case 5:
      if (payload.length !== 14) throw malformed();
      return {
        kind: "end",
        exit: payload[8] === 1 ? view.getInt32(9, true) : null,
        cut: payload[13] === 1,
      };
    default:
      throw malformed();
  }
}

/** A size as people read it: `512 B`, `1.5 KiB`, `3.2 MiB`. */
export function sizeText(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KiB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MiB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GiB`;
}

const OMITTED: Record<Omission, string> = {
  altScreen: "of full-screen output not kept",
  cap: "not kept: output past 64 MiB keeps its last 1 MiB",
  behind: "not kept: the disk fell behind",
};

/** What a viewer says where output was left out, as saved text says it. */
export function omissionText(why: Omission, bytes: number): string {
  return `${sizeText(bytes)} ${OMITTED[why]}`;
}
