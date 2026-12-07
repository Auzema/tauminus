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

/** Prompt evidence for explicit snippet runs. OSC 633 also distinguishes a
 * completed command and a new primary prompt from continuation and redraw. */
export class SnippetPromptMarks extends ShellMarks {
  #phase: "idle" | "running" | "ended" | "prompt" = "idle";
  #origin633: "unknown" | "prompt" | "marked" | "unmarked" = "unknown";
  #revision = 0;
  // Once another shell may own the pane, its prompt marks cannot identify
  // the original shell. Only explicit recovery or a new session clears this.
  #ambiguous = false;

  reset(): void {
    this.#ambiguous = false;
    this.#origin633 = "unknown";
    this.submitted();
  }

  /** Capture at dispatch: the receiver may reply before the write is acknowledged. */
  get original633Prompt(): boolean {
    return this.#origin633 === "marked";
  }

  unmarkedSubmission(): void {
    // An early reply may already have supplied another shell's first prompt.
    if (this.original633Prompt) this.submitted();
    this.#origin633 = "unmarked";
  }

  get revision(): number {
    return this.#revision;
  }

  override submitted(): void {
    super.submitted();
    this.#phase = "idle";
  }

  /** Input changes the editable line, even while a foreground command takes it.
   * A key or Enter cannot establish that the foreground command has exited. */
  localInput(): void {
    if (this.#phase === "running") super.submitted();
    else this.submitted();
  }

  override handle(data: string): void {
    if (!/^[ABCD](?:;|$)/u.test(data)) return;
    this.#revision += 1;
    if (this.#ambiguous) return;
    // Some shells report the same command through both protocols. Once
    // OSC 633 starts a command, only its completion can end that command.
    if (this.#phase !== "idle") return;
    super.handle(data);
  }

  handle633(data: string): void {
    if (!/^(?:[ABCFG]|D(?:;-?\d+)?)$/u.test(data)) return;
    if (this.#origin633 === "unmarked") return;
    this.#revision += 1;
    if (this.#ambiguous) return;
    if (!this.original633Prompt) {
      if (data === "B" && this.#origin633 === "prompt") this.#origin633 = "marked";
      else if (data === "C") this.#origin633 = "unmarked";
      else this.#origin633 = data === "A" ? "prompt" : "unknown";
      return;
    }
    // Bash can open a nested shell with A/B alone. A second start or a
    // prompt before the running command ends cannot identify our shell.
    if (this.#phase === "running" && ["A", "B", "C", "D"].includes(data)) {
      this.#ambiguous = true;
      this.submitted();
      return;
    }
    if (data === "C") {
      this.submitted();
      this.#phase = "running";
    } else if (data === "D" || /^D;-?\d+$/u.test(data)) {
      // A shell's first prompt can begin with bare D, including when a
      // foreground process opens another shell on this same terminal.
      const completed = this.#phase === "running" && data !== "D";
      this.submitted();
      if (completed) this.#phase = "ended";
    } else if (data === "A") {
      const completed = this.#phase === "ended";
      this.submitted();
      if (completed) {
        this.#phase = "prompt";
        super.handle("A");
      }
    } else if (data === "B" && this.#phase === "prompt") {
      this.#phase = "idle";
      super.handle("B");
    } else if (data === "B" || data === "F" || data === "G") {
      this.submitted();
    }
  }
}
