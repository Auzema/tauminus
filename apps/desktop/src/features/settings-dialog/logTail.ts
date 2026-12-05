// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** The log the install dialog keeps, in UTF-8 bytes (ADR 0043: the last 1 MiB). */
export const LOG_BYTES = 1024 * 1024;

/** UTF-8 length of `text`, counted by code point. A lone surrogate counts as the 3 bytes of
 *  its replacement character. */
export function utf8Bytes(text: string): number {
  let bytes = 0;
  for (const char of text) {
    const code = char.codePointAt(0) ?? 0;
    bytes += code < 0x80 ? 1 : code < 0x800 ? 2 : code < 0x10000 ? 3 : 4;
  }
  return bytes;
}

/** `text` cut to its last `limit` bytes of UTF-8, on a code point boundary. */
export function tailBytes(text: string, limit: number): string {
  let bytes = 0;
  const points = Array.from(text);
  let from = points.length;
  while (from > 0) {
    const size = utf8Bytes(points[from - 1] ?? "");
    if (bytes + size > limit) break;
    bytes += size;
    from -= 1;
  }
  return points.slice(from).join("");
}

/**
 * The tail of a log, bounded by bytes. Lines are kept whole, oldest dropped first; a single line
 * longer than the bound keeps its last bytes, cut on a code point. `cut` stays true once anything
 * was dropped, so the view can say so.
 *
 * Complexity: `push` is O(length of the line) for its own byte count, plus O(1) amortised for
 * dropping, because every line enters once and leaves once and the head index moves instead of
 * shifting the array. An evicted line is released at once (its slot becomes `undefined`) and the
 * array is compacted when more than half of it is dead, so the text held is at most the bound plus
 * one line whatever has streamed through, and only the array of references waits for compaction.
 */
export class LogTail {
  readonly #limit: number;
  /** A dropped line leaves `undefined` here at once, so its text can be collected while the array
   *  waits for its next compaction. */
  #lines: (string | undefined)[] = [];
  #sizes: number[] = [];
  #head = 0;
  #bytes = 0;
  #cut = false;

  constructor(limit: number = LOG_BYTES) {
    this.#limit = limit;
  }

  get cut(): boolean {
    return this.#cut;
  }

  /** Bytes of UTF-8 text held, counting a newline between lines. */
  get bytes(): number {
    return this.#bytes;
  }

  get size(): number {
    return this.#lines.length - this.#head;
  }

  /**
   * UTF-8 bytes of the line text the object still references, counting the backing array and not
   * only the kept lines: what is held in memory. O(retained lines); for tests and diagnostics.
   */
  retainedBytes(): number {
    let bytes = 0;
    for (const line of this.#lines) if (line !== undefined) bytes += utf8Bytes(line);
    return bytes;
  }

  /** Marks the log as cut by something upstream (the backend's own tail). */
  markCut(): void {
    this.#cut = true;
  }

  clear(): void {
    this.#lines = [];
    this.#sizes = [];
    this.#head = 0;
    this.#bytes = 0;
    this.#cut = false;
  }

  push(line: string): void {
    let kept = line;
    let size = utf8Bytes(kept);
    if (size > this.#limit) {
      kept = tailBytes(kept, this.#limit);
      size = utf8Bytes(kept);
      this.#cut = true;
    }
    this.#lines.push(kept);
    this.#sizes.push(size);
    // Each line after the first costs a newline in the joined text.
    this.#bytes += size + (this.size > 1 ? 1 : 0);
    while (this.#bytes > this.#limit && this.size > 1) {
      const dropped = this.#sizes[this.#head] ?? 0;
      // Release the text now: a slot before the head is never read again.
      this.#lines[this.#head] = undefined;
      this.#head += 1;
      this.#bytes -= dropped + 1;
      this.#cut = true;
    }
    if (this.#head > 64 && this.#head * 2 > this.#lines.length) {
      this.#lines = this.#lines.slice(this.#head);
      this.#sizes = this.#sizes.slice(this.#head);
      this.#head = 0;
    }
  }

  /** The kept lines, joined as the dialog shows them. */
  text(): string {
    return this.#lines.slice(this.#head).join("\n");
  }
}
