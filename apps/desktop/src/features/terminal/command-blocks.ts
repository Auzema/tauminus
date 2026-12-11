// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Commands and their output as blocks, from the shell's own marks (OSC 133:
 * `A` prompt, `B` command typed from here, `C` output starts, `D;n` done).
 * A block's edges are markers on terminal lines, so they move with the
 * scrollback and go when it drops them. Without marks there are no blocks:
 * a terminal's output alone never says where a command starts.
 *
 * Holds positions and a few strings only; the terminal keeps every byte.
 */

/** A line in the terminal's buffer that follows scrolling. */
export interface LineMarker {
  readonly line: number;
  readonly isDisposed: boolean;
  dispose(): void;
}

interface CommandBlock {
  readonly id: number;
  /** Where the typed command starts: its line and column. */
  readonly command: LineMarker;
  readonly commandX: number;
  /** Where the output starts (C), or the line after the command without one. */
  readonly output: LineMarker | undefined;
  /** The line the shell was on when it said the command ended (D). */
  readonly end: LineMarker;
  readonly endX: number;
  /** The folder the prompt was in, as the shell reported it (OSC 7). */
  readonly folder: string | undefined;
  /** Milliseconds from C to D; `undefined` without a C. */
  readonly ms: number | undefined;
  /** The exit status D carried; `undefined` when it carried none. */
  readonly exit: number | undefined;
  /** The command as the input sent it; otherwise read from the screen. */
  readonly sent: string | undefined;
}

interface Open {
  command: LineMarker;
  commandX: number;
  folder: string | undefined;
  output?: LineMarker | undefined;
  startedAt?: number | undefined;
  sent?: string | undefined;
}

interface BlockDeps {
  /** A marker on the cursor's line. */
  mark(): LineMarker | undefined;
  cursorX(): number;
  now(): number;
  /** The typed command between the B mark and the output, for an empty Enter. */
  commandText(command: LineMarker, x: number, until: LineMarker | undefined): string;
}

/** Blocks kept per pane; older ones drop, as the scrollback does. */
const MAX_BLOCKS = 500;

export class BlockTracker {
  readonly #deps: BlockDeps;
  readonly #max: number;
  #open: Open | undefined;
  #prompted = false;
  #blocks: CommandBlock[] = [];
  #next = 1;

  constructor(deps: BlockDeps, max = MAX_BLOCKS) {
    this.#deps = deps;
    this.#max = max;
  }

  /** Finished commands, oldest first, whose lines are still in the buffer. */
  get blocks(): readonly CommandBlock[] {
    this.#prune();
    return this.#blocks;
  }

  /** Whether a command was typed after the last B and has not ended. */
  get running(): boolean {
    return this.#open?.output !== undefined;
  }

  /**
   * One OSC 133 mark, with the folder the prompt reported. `true` when the
   * blocks changed. A B only counts after its prompt's A, as ShellMarks
   * reads them: a B in a program's output starts nothing.
   */
  handle(data: string, folder: string | undefined): boolean {
    switch (data.charAt(0)) {
      case "A":
        // A secondary prompt (kitty's `k=s`) continues the same command.
        if (/;k=s(?:;|$)/u.test(data)) return false;
        this.#prompted = true;
        // A shell that sends no D ends its command with the next prompt.
        return this.#open?.output ? this.#finish(undefined) : false;
      case "B": {
        if (!this.#prompted) return false;
        this.#prompted = false;
        this.#drop(this.#open);
        const command = this.#deps.mark();
        this.#open = command ? { command, commandX: this.#deps.cursorX(), folder } : undefined;
        return false;
      }
      case "C": {
        const open = this.#open;
        if (!open || open.output) return false;
        open.output = this.#deps.mark();
        open.startedAt = this.#deps.now();
        return false;
      }
      case "D":
        return this.#finish(/^D;(-?\d+)/u.exec(data)?.[1]);
      default:
        return false;
    }
  }

  /** The input sent `text` as the command of the prompt waiting now. */
  submitted(text: string): void {
    if (this.#open && !this.#open.output) this.#open.sent = text;
  }

  /** The block holding buffer line `line`, newest first. O(b). */
  at(line: number): CommandBlock | undefined {
    for (let i = this.blocks.length - 1; i >= 0; i -= 1) {
      const block = this.#blocks[i];
      if (block && block.command.line <= line && line <= lastLine(block)) return block;
    }
    return undefined;
  }

  dispose(): void {
    this.#drop(this.#open);
    this.#open = undefined;
    for (const block of this.#blocks) dispose(block);
    this.#blocks = [];
  }

  #finish(code: string | undefined): boolean {
    const open = this.#open;
    this.#open = undefined;
    if (!open) return false;
    const end = this.#deps.mark();
    const typed = open.sent ?? this.#deps.commandText(open.command, open.commandX, open.output);
    if (!end || !typed.trim()) {
      this.#drop(open);
      end?.dispose();
      return false;
    }
    this.#blocks.push({
      id: this.#next,
      command: open.command,
      commandX: open.commandX,
      output: open.output,
      end,
      endX: this.#deps.cursorX(),
      folder: open.folder,
      ms: open.startedAt === undefined ? undefined : Math.max(0, this.#deps.now() - open.startedAt),
      exit: code === undefined ? undefined : Number(code),
      sent: open.sent,
    });
    this.#next += 1;
    while (this.#blocks.length > this.#max) {
      const old = this.#blocks.shift();
      if (old) dispose(old);
    }
    return true;
  }

  #drop(open: Open | undefined): void {
    open?.command.dispose();
    open?.output?.dispose();
  }

  #prune(): void {
    if (!this.#blocks.some((block) => block.command.isDisposed || block.command.line < 0)) return;
    this.#blocks = this.#blocks.filter((block) => {
      const gone = block.command.isDisposed || block.command.line < 0;
      if (gone) dispose(block);
      return !gone;
    });
  }
}

/** The block's last line: the one before the next prompt, or the end line when output ran onto it. */
export function lastLine(block: CommandBlock): number {
  return block.endX > 0 ? block.end.line : Math.max(block.command.line, block.end.line - 1);
}

function dispose(block: CommandBlock): void {
  block.command.dispose();
  block.output?.dispose();
  block.end.dispose();
}
