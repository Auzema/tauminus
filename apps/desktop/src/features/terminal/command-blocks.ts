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
  /** The marked cell's column after a resize reflows its logical line. */
  readonly column?: number;
  /** Keep the row marker on this cell before any more rows can trim. */
  reflow?(): void;
  readonly isDisposed: boolean;
  dispose(): void;
}

export interface CommandBlock {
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
  /** Names the command's full output, when the backend numbered it (ADR 0048). */
  readonly outputKey?: string | undefined;
}

interface Open {
  command: LineMarker;
  commandX: number;
  folder: string | undefined;
  output?: LineMarker | undefined;
  startedAt?: number | undefined;
  outputKey?: string | undefined;
}

interface BlockDeps {
  /** Starts follow the next glyph. The end is exclusive of anything printed later. */
  mark(edge: "start" | "end"): LineMarker | undefined;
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

  /** A resize can move every mark. A trim can split only the first remaining line. */
  reflow(change: "resize" | "scroll"): void {
    this.#open?.command.reflow?.();
    this.#open?.output?.reflow?.();
    for (const block of change === "scroll" ? this.blocks : this.#blocks) {
      block.command.reflow?.();
      block.output?.reflow?.();
      block.end.reflow?.();
      if (change === "scroll") break;
    }
  }

  /**
   * One OSC 133 mark, with the folder the prompt reported, and for a C
   * that numbered a command, the key of its full output. `true` when the
   * blocks changed. A B only counts after its prompt's A, as ShellMarks
   * reads them: a B in a program's output starts nothing.
   */
  handle(data: string, folder: string | undefined, outputKey?: string): boolean {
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
        const command = this.#deps.mark("start");
        this.#open = command ? { command, commandX: this.#deps.cursorX(), folder } : undefined;
        return false;
      }
      case "C": {
        const open = this.#open;
        if (!open || open.output) return false;
        open.output = this.#deps.mark("start");
        open.startedAt = this.#deps.now();
        open.outputKey = outputKey;
        return false;
      }
      case "D":
        return this.#finish(/^D;(-?\d+)/u.exec(data)?.[1]);
      default:
        return false;
    }
  }

  /** The block holding buffer line `line`, newest first. O(b). */
  at(line: number): CommandBlock | undefined {
    for (let i = this.blocks.length - 1; i >= 0; i -= 1) {
      const block = this.#blocks[i];
      if (block && block.command.line <= line && line <= lastLine(block)) return block;
    }
    return undefined;
  }

  /**
   * The terminal blanked lines in place: a blanked line keeps its markers,
   * and a block there would frame what replaced it. `gone(first, last)`
   * says, from a block's first and last lines, whether it went; a command
   * still running ends, so far, at `openEnd`, the cursor's line. Says
   * whether blocks went. O(b).
   */
  erased(gone: (first: number, last: number) => boolean, openEnd: number): boolean {
    let changed = false;
    const open = this.#open;
    if (open && gone(open.command.line, Math.max(open.command.line, openEnd))) {
      this.#drop(open);
      this.#open = undefined;
      changed = true;
    }
    this.#blocks = this.#blocks.filter((block) => {
      const went = gone(block.command.line, lastLine(block));
      if (went) {
        dispose(block);
        changed = true;
      }
      return !went;
    });
    return changed;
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
    const end = this.#deps.mark("end");
    const typed = this.#deps.commandText(
      open.command,
      open.command.column ?? open.commandX,
      open.output,
    );
    if (!end || !typed.trim()) {
      this.#drop(open);
      end?.dispose();
      return false;
    }
    const endX = this.#deps.cursorX();
    this.#blocks.push({
      id: this.#next,
      command: open.command,
      get commandX() {
        return open.command.column ?? open.commandX;
      },
      output: open.output,
      end,
      get endX() {
        return end.column ?? endX;
      },
      folder: open.folder,
      ms: open.startedAt === undefined ? undefined : Math.max(0, this.#deps.now() - open.startedAt),
      exit: code === undefined ? undefined : Number(code),
      ...(open.outputKey === undefined ? {} : { outputKey: open.outputKey }),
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

/**
 * Run time as a block's header shows it: `0.07s`, `1.4s`, `2m 05s`. Each form
 * rounds first and is used only while its rounded value fits, so a time that
 * rounds up carries into the next form (`1.0s`, `1m 00s`, `2m 00s`).
 */
export function runTime(ms: number): string {
  const hundredths = Math.round(ms / 10);
  if (hundredths < 100) return `${(hundredths / 100).toFixed(2)}s`;
  const tenths = Math.round(ms / 100);
  if (tenths < 600) return `${(tenths / 10).toFixed(1)}s`;
  const seconds = Math.round(ms / 1000);
  return `${Math.floor(seconds / 60)}m ${String(seconds % 60).padStart(2, "0")}s`;
}

/** The folder a block names: the last part of a long path keeps its `~` or drive. */
export function placeOf(folder: string | undefined, home?: string): string {
  if (!folder) return "";
  // OSC 7 writes a Windows folder as a URL path: `/C:/work`.
  if (/^\/[A-Za-z]:\//u.test(folder)) return folder.slice(1).replaceAll("/", "\\");
  if (home && (folder === home || folder.startsWith(`${home}/`) || folder.startsWith(`${home}\\`)))
    return `~${folder.slice(home.length)}`;
  return folder;
}
