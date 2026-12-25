// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { IMarker as Marker } from "@xterm/xterm";

/**
 * What a shell that marks its prompts (OSC 133) says: whether it waits for
 * a command, and where the line being typed starts. Kept by the pane
 * whether or not it records history.
 */
export class ShellMarks {
  readonly #mark: () => Marker | undefined;
  readonly #cursorX: () => number;
  #integrated = false;
  #atPrompt = false;
  /** An A came since the last command started: a B may follow it. */
  #prompted = false;
  #input: { marker: Marker | undefined; x: number } | undefined;

  constructor(mark: () => Marker | undefined, cursorX: () => number) {
    this.#mark = mark;
    this.#cursorX = cursorX;
  }

  /** `A` prompt, `B` input, `C` output, `D;n` done. */
  handle(data: string): void {
    switch (data.charAt(0)) {
      case "A": {
        // A secondary prompt (kitty's `k=s`): the command goes on, and its
        // line is not where the command starts.
        const secondary = /;k=s(?:;|$)/u.test(data);
        this.#atPrompt = secondary;
        this.#prompted = !secondary;
        if (secondary) {
          this.#input?.marker?.dispose();
          this.#input = undefined;
        }
        break;
      }
      case "B":
        // Only after a prompt's A: a B alone in a program's output (a log
        // being followed) does not start a line. Marks are a hint the host
        // writes, never a boundary.
        if (!this.#prompted) break;
        this.#prompted = false;
        this.#integrated = true;
        this.#atPrompt = true;
        this.#input?.marker?.dispose();
        this.#input = { marker: this.#mark(), x: this.#cursorX() };
        break;
      case "C":
        this.#atPrompt = false;
        this.#prompted = false;
        break;
      default:
        break;
    }
  }

  /** A line went to the shell: it runs until the next prompt's marks. */
  submitted(): void {
    this.#atPrompt = false;
    this.#prompted = false;
  }

  /** Whether the shell waits for a command; `undefined` if it marks none. */
  get atPrompt(): boolean | undefined {
    return this.#integrated ? this.#atPrompt : undefined;
  }

  get promptMarker(): Marker | undefined {
    return this.input ? this.#input?.marker : undefined;
  }

  /** Where the line being typed starts, while the shell waits for one. */
  get input(): { line: number; x: number } | undefined {
    const input = this.#input;
    if (!this.#integrated || !this.#atPrompt || !input?.marker || input.marker.line < 0) {
      return undefined;
    }
    return { line: input.marker.line, x: input.x };
  }

  dispose(): void {
    this.#input?.marker?.dispose();
    this.#input = undefined;
  }
}

/** One OSC 133 mark, as `MarkCounter` reads it. */
type Mark =
  | { kind: "prompt"; secondary: boolean }
  | { kind: "input" }
  | { kind: "output" }
  | { kind: "done"; exit: number | undefined };

/** A numbered command whose output starts, or that ended. */
export type MarkSegment =
  | { kind: "begin"; ordinal: number }
  | { kind: "end"; ordinal: number; exit: number | undefined };

/**
 * One OSC 133 payload (after `133;`): the first character says the mark,
 * `;k=s` ending a field makes a prompt secondary, and `D;` then up to nine
 * digits, with an optional `-`, is the exit status, as the recorder reads
 * it. `undefined` for anything else. The backend's `parse_mark` reads the
 * same.
 */
export function parseMark(data: string): Mark | undefined {
  switch (data.charAt(0)) {
    case "A":
      return { kind: "prompt", secondary: /;k=s(?:;|$)/u.test(data) };
    case "B":
      return { kind: "input" };
    case "C":
      return { kind: "output" };
    case "D": {
      const code = /^D;(-?\d{1,9})/u.exec(data)?.[1];
      // `Number("-0")` is -0; the status is 0.
      return { kind: "done", exit: code === undefined ? undefined : Number(code) || 0 };
    }
    default:
      return undefined;
  }
}

/**
 * Numbers commands from their marks, as the backend's `CommandCounter`
 * does, so a recorded command and the output the backend kept for it carry
 * the same number. A prompt (`A`, not secondary) lets a `B` follow; a `B`
 * lets one `C` follow; each `C` so allowed starts the next command, and its
 * `D`, or the next prompt, ends it. Both are tested against
 * `crates/tauminus-domain/tests/shell_marks/vectors.json`. O(1) per mark.
 */
export class MarkCounter {
  #prompted = false;
  #inputOpen = false;
  #capturing = false;
  #ordinal: number;

  /** `ordinal`: the commands numbered before the first mark this will hear. */
  constructor(ordinal = 0) {
    this.#ordinal = ordinal;
  }

  /** The last command numbered; 0 before the first. */
  get ordinal(): number {
    return this.#ordinal;
  }

  /** Whether a numbered command's output is running. */
  get capturing(): boolean {
    return this.#capturing;
  }

  /** One OSC 133 payload. */
  handle(data: string): MarkSegment | undefined {
    const mark = parseMark(data);
    if (!mark) return undefined;
    switch (mark.kind) {
      case "prompt":
        if (mark.secondary) return undefined;
        this.#prompted = true;
        this.#inputOpen = false;
        return this.#end(undefined);
      case "input":
        if (this.#prompted) {
          this.#prompted = false;
          this.#inputOpen = true;
        }
        return undefined;
      case "output":
        if (!this.#inputOpen) return undefined;
        this.#inputOpen = false;
        this.#capturing = true;
        this.#ordinal += 1;
        return { kind: "begin", ordinal: this.#ordinal };
      case "done":
        break;
    }
    this.#inputOpen = false;
    return this.#end(mark.exit);
  }

  #end(exit: number | undefined): MarkSegment | undefined {
    if (!this.#capturing) return undefined;
    this.#capturing = false;
    return { kind: "end", ordinal: this.#ordinal, exit };
  }
}
