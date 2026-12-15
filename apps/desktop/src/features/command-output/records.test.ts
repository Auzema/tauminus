// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { type OutputRecord, RecordReader, omissionText, sizeText } from "./records.ts";

function frame(tag: number, payload: number[]): number[] {
  const len = payload.length;
  return [tag, len & 0xff, (len >> 8) & 0xff, (len >> 16) & 0xff, len >>> 24, ...payload];
}

// What the backend's `encode_record` writes for a begin at 80x24, "hi",
// a resize to 100x30, 2 MiB cut, and an end with status -1, cut.
const ENCODED = [
  ...frame(1, [1, 0, 0, 0, 0, 0, 0, 0, 0, 80, 0, 24, 0]),
  ...frame(2, [0x68, 0x69]),
  ...frame(3, [100, 0, 30, 0]),
  ...frame(4, [2, 0, 0, 0x20, 0, 0, 0, 0, 0]),
  ...frame(5, [0, 0, 0, 0, 0, 0, 0, 0, 1, 0xff, 0xff, 0xff, 0xff, 1]),
];

const EXPECTED: OutputRecord[] = [
  { kind: "begin", cols: 80, rows: 24 },
  { kind: "bytes", bytes: new Uint8Array([0x68, 0x69]) },
  { kind: "resize", cols: 100, rows: 30 },
  { kind: "omitted", why: "cap", bytes: 2 * 1024 * 1024 },
  { kind: "end", exit: -1, cut: true },
];

const read = (bytes: number[]) => () => new RecordReader().push(Uint8Array.from(bytes), []);

describe("RecordReader", () => {
  it("reads records whole and split across pieces", () => {
    const whole: OutputRecord[] = [];
    new RecordReader().push(Uint8Array.from(ENCODED), whole);
    expect(whole).toEqual(EXPECTED);
    // Every split point gives the same records.
    for (let cut = 1; cut < ENCODED.length; cut += 1) {
      const reader = new RecordReader();
      const out: OutputRecord[] = [];
      reader.push(Uint8Array.from(ENCODED.slice(0, cut)), out);
      reader.push(Uint8Array.from(ENCODED.slice(cut)), out);
      expect(out).toEqual(EXPECTED);
    }
  });

  it("refuses records it cannot read", () => {
    expect(read(frame(9, [1]))).toThrow("malformed");
    expect(read(frame(2, []))).toThrow("malformed");
    expect(read(frame(4, [7, 0, 0, 0, 0, 0, 0, 0, 0]))).toThrow("malformed");
    // A length past the record bound, before its payload arrives.
    expect(read([2, 0, 0, 2, 0])).toThrow("malformed");
  });

  it("says sizes and omissions plainly", () => {
    expect(sizeText(512)).toBe("512 B");
    expect(sizeText(1536)).toBe("1.5 KiB");
    expect(sizeText(3 * 1024 * 1024)).toBe("3.0 MiB");
    // As the backend's text and raw reads say them, without the brackets.
    expect(omissionText("altScreen", 2048)).toBe("2.0 KiB of full-screen output not kept");
    expect(omissionText("cap", 3 * 1024 * 1024)).toBe(
      "3.0 MiB not kept: output past 64 MiB keeps its last 1 MiB",
    );
    expect(omissionText("behind", 512)).toBe("512 B not kept: the disk fell behind");
  });
});
