// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { readFileSync } from "node:fs";
import { join } from "node:path";

import { Terminal } from "@xterm/headless";
import { describe, expect, it } from "vitest";

import { MarkCounter, type MarkSegment, parseMark } from "./shell-marks.ts";

/** `["begin", n]` or `["end", n, exit]`, with `null` for no exit. */
type Expected = ["begin", number] | ["end", number, number | null];

interface Vectors {
  counter: { name: string; marks: string[]; segments: Expected[] }[];
  scanner: {
    name: string;
    chunks: string[];
    marks: string[];
    alt: boolean;
    segments: Expected[];
  }[];
}

function isVectors(value: unknown): value is Vectors {
  return (
    typeof value === "object" &&
    value !== null &&
    "counter" in value &&
    Array.isArray(value.counter) &&
    "scanner" in value &&
    Array.isArray(value.scanner)
  );
}

// The cases the domain's `shell_marks` is tested on too, so the backend's
// count and this one cannot drift apart.
const parsed: unknown = JSON.parse(
  readFileSync(
    join(
      import.meta.dirname,
      "../../../../../crates/tauminus-domain/tests/shell_marks/vectors.json",
    ),
    "utf8",
  ),
);
if (!isVectors(parsed)) throw new Error("vectors.json has no counter and scanner cases");
const vectors = parsed;

function count(marks: readonly string[]): Expected[] {
  const counter = new MarkCounter();
  return marks
    .map((mark) => counter.handle(mark))
    .filter((segment): segment is MarkSegment => segment !== undefined)
    .map((segment) =>
      segment.kind === "begin"
        ? ["begin", segment.ordinal]
        : ["end", segment.ordinal, segment.exit ?? null],
    );
}

/** Each character's code point is one byte. */
function bytes(chunk: string): Uint8Array {
  return Uint8Array.from(chunk, (c) => c.charCodeAt(0));
}

/** What xterm.js itself makes of `chunks`: the OSC 133 payloads, and the screen shown. */
async function play(chunks: readonly string[]): Promise<{ marks: string[]; alt: boolean }> {
  const term = new Terminal({ cols: 80, rows: 24, allowProposedApi: true });
  const marks: string[] = [];
  term.parser.registerOscHandler(133, (data) => {
    marks.push(data);
    return false;
  });
  // Writes are parsed in order; the last one's callback runs after all.
  for (const chunk of chunks) term.write(bytes(chunk));
  await new Promise<void>((resolve) => term.write("", resolve));
  const alt = term.buffer.active.type === "alternate";
  term.dispose();
  return { marks, alt };
}

describe("MarkCounter", () => {
  it("reads the shared cases", () => {
    expect(vectors.counter.length).toBeGreaterThanOrEqual(10);
    expect(vectors.scanner.length).toBeGreaterThanOrEqual(20);
  });

  it.each(vectors.counter.map((c) => [c.name, c] as const))(
    "numbers commands as the domain does: %s",
    (_name, { marks, segments }) => expect(count(marks)).toEqual(segments),
  );

  it.each(vectors.scanner.map((c) => [c.name, c] as const))(
    "reads output as xterm.js does: %s",
    async (_name, { chunks, marks, alt, segments }) => {
      const played = await play(chunks);
      expect(played.marks).toEqual(marks);
      expect(played.alt).toBe(alt);
      expect(count(played.marks)).toEqual(segments);
    },
  );

  it("parses exit statuses as the recorder does", () => {
    expect(parseMark("D;-0")).toEqual({ kind: "done", exit: 0 });
    expect(parseMark("D;42;aid=7")).toEqual({ kind: "done", exit: 42 });
    expect(parseMark("D")).toEqual({ kind: "done", exit: undefined });
    expect(parseMark("Z")).toBeUndefined();
  });

  it("starts over when made anew, as each open of a pane does", () => {
    const first = new MarkCounter();
    for (const mark of ["A", "B", "C", "D;0"]) first.handle(mark);
    expect(first.ordinal).toBe(1);
    expect(new MarkCounter().ordinal).toBe(0);
  });
});
