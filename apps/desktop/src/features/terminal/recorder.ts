// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type Marker,
  type Screen,
  SECRET_PROMPT,
  SUBMIT,
  afterPrompts,
  isPasswordPrompt,
  readLine,
} from "./screen-line.ts";
import type { MarkSegment } from "./shell-marks.ts";

/** One command as it ran, for the history. */
export interface RecordedCommand {
  command: string;
  output: string;
  exit: number | null;
  /** When it was run, in milliseconds since the Unix epoch. */
  startedMs: number;
  /**
   * The command's number from the shell's marks, and the status its end
   * carried, when both are known: its full output is claimed by them.
   */
  mark?: { ordinal: number; exit: number | null };
}

interface RecorderHost {
  screen(): Screen;
  /** Marks the cursor's row, or a row relative to it. */
  mark(offset?: number): Marker | undefined;
  /** Captures the destination before a session can exit or a pane can be removed. */
  beginRecord(): ((entry: RecordedCommand) => void) | undefined;
  now(): number;
}

/** Most output rows kept per command. */
const MAX_OUTPUT_ROWS = 2000;
/**
 * Most output characters sent per command: the backend keeps 64 KiB, and
 * reads 4 KiB past it to hide a secret the cut would end short.
 */
const MAX_OUTPUT_CHARS = 68 * 1024;
/** Printable keys kept to tell whether they echoed: the last word's worth. */
const MAX_TYPED = 256;
/** Bound the work per output line even in a long interactive session. */
const MAX_ANSWERS = 8;

const PASTE_START = "\u001b[200~";
const PASTE_END = "\u001b[201~";
const INTERRUPT = "\u0003";
const KILL_LINE = "\u0015";
const KILL_WORD = "\u0017";
const ERASE = new Set(["\u007f", "\b"]);
/** bash and readline's incremental search, as it shows on the line. */
const SEARCH = /\((?:reverse|bck|fwd)-i-search\)`[^']*': ?(.*)$/u;
/** zsh's right prompt, or any text far to the right of the command. */
const RIGHT_PROMPT = /\s{4,}\S(?:.*\S)?$/u;
/** The last character of a shell's prompt: `$`, `#`, `%`, `>`, and common themes. */
const PROMPT_END = /[$#%>❯➜λ»]\s*$/u;
/** A working directory as a prompt shows it: `~`, `~/src` or `/tmp`. */
const PROMPT_PATHS = /(?:~|\/)[^\s\])$#%>❯➜λ»]*/gu;
const PROMPT_PATH = /^(?:~|\/)[^\s\])$#%>❯➜λ»]*$/u;
/**
 * Prompts of programs that are not shells: Python, IPython, irb, pry, SQL
 * clients, Redis, Mongo, Scala, GHCi, Node. Lines typed there are not
 * commands.
 */
const REPL_PROMPT =
  /^(?:>>>|\.\.\.|In \[\d+\]:|irb[\w.:()-]*[>*]|\[\d+\] pry\(|mysql>|MariaDB \[|sqlite>|\w+[=-][#>]|redis[\w.:-]*>|mongo\w*>|test>|scala>|ghci>|s?ftp>|[\w.-]+:\d+>|λ)$/u;
/**
 * Replies the terminal sends on the program's behalf: OSC and DCS answers
 * (colours, clipboard), focus in and out, cursor position, device
 * attributes. They are not keys, and they mark no prompt.
 */
const REPLY =
  // oxlint-disable-next-line no-control-regex -- terminal replies are control sequences
  /^(?:\u001b\][^\u0007\u001b]*(?:\u0007|\u001b\\)|\u001bP[^\u001b]*\u001b\\|\u001b\[[IO]|\u001b\[\d+;\d+R|\u001b\[[?>]?[\d;]*c)$/u;
/** A snapshot taken before input, never a copy of the answer. */
interface Answer {
  /** Complete lines before the question, and its prompt up to the cursor. */
  before: string;
  prompt: string;
  /** Rows still available after the question, even if earlier rows scroll away. */
  remaining: number;
  marker: Marker | undefined;
  /** Number of wrapped rows of the question above the input marker. */
  promptRows: number;
  /** A verified wrapped echo can outlive its first row in scrollback. */
  end?: Marker;
  x: number;
  state: "pending" | "submitted" | "interrupted" | "closed";
  /** Cursor after the last pending print, relative to the question's marker. */
  pendingEnd?: { rows: number; x: number };
  /** Once input was edited, neither the draft nor the submitted line is known. */
  edited?: boolean;
  /** Compare without retaining the submitted text. */
  echo?: ReturnType<typeof echoMatcher>;
  echoed: boolean;
}

interface Excerpt {
  text: string;
  /** Tab close still excludes the unfinished cursor line, even after D. */
  beforeCursor: number | undefined;
  /** A repeated answer ends the safe excerpt, even across a checkpoint. */
  stopped?: boolean;
}

interface Running {
  record: (entry: RecordedCommand) => void;
  command: string;
  /** The command's last row: output starts on the row after it. */
  marker: Marker | undefined;
  rowsAfter: number;
  exit: number | null;
  startedMs: number;
  /** Where the shell said the output starts (OSC 133;C), when it says. */
  outputMarker: Marker | undefined;
  /** A long logical line can be split across scrollback. Its first part is
   * still unfinished until the next line or a real completion. */
  saved?: { text: string; rows: number; continued: boolean };
  /** The first D fixes the excerpt before a prompt or more output can redraw it. */
  completed?: Excerpt;
  /** At most one answer is open. Earlier cuts are part of the safe snapshot. */
  answer?: Answer;
  /** Late copies of any answer can still arrive until the command ends. */
  echoes: ReturnType<typeof echoMatcher>[];
  /** Checked, complete output lines above the editable viewport in this parser batch. */
  redraw?: { from: number; to: number; text: string; size: number };
  /** Safe prefix if a short reply at the print boundary is not extended. */
  tail?: {
    text: string;
    row: number;
    x: number;
    echo: ReturnType<typeof echoMatcher>;
    /** The match needs old cells. Recheck the original print after a possible erase. */
    staleSuffix?: {
      marker: Marker;
      rowsBack: number;
      matches: (line: string) => boolean;
      /** Units of the choice already printed to the left of the original cursor. */
      overlap: number;
      /** An unfinished replacement can still repeat the choice in the erased field. */
      partial?: { rows: number; x: number };
    };
  };
  /**
   * The first command the marks numbered after this one started, and how
   * it ended; `null` when two were numbered, so which ran is unclear.
   */
  numbered?: { ordinal: number; ended: boolean; exit: number | null } | null;
}

/**
 * Records the commands a shell runs, read from the screen as the guard
 * reads them: on Enter, the line from where the user started typing at the
 * prompt. A command's output is the text between its line and the next
 * prompt, so it is recorded when the next command starts, or when the
 * session ends. With shell integration (OSC 133) the shell marks the
 * prompt, the command, and the output, and only its marks start a command.
 *
 * Feed it what reaches the shell.
 *
 * A line is a command only after a shell's prompt. Anything typed into a
 * running program (an answer, a password, stdin) is not, and is cut from
 * that program's output, which keeps its prompt only. Nothing is recorded
 * when the line starts with a space (bash's `ignorespace`), in a
 * full-screen program, or at a REPL's prompt.
 */
export class CommandRecorder {
  readonly #host: RecorderHost;
  /** Where the line editor starts at this prompt. */
  #anchor: { marker: Marker | undefined; x: number } | undefined;
  /** The last printable keys typed since then, to tell whether they echoed. */
  #typed = "";
  /** Text pasted since then, which is the command when it has lines. */
  #pasted = "";
  #running: Running | undefined;
  /** The shell marks prompts (OSC 133): only its marks start commands. */
  #integrated = false;
  /** Between the shell's B and C marks: the line being typed is a command. */
  #atPrompt = false;
  /** The prompt the last command was typed at, which the shell shows again. */
  #lastPrompt: string | undefined;
  #disposed = false;
  #tracksEcho = true;

  constructor(host: RecorderHost) {
    this.#host = host;
  }

  /** What was sent to the shell, chunk by chunk, in order. */
  input(data: string): void {
    if (this.#disposed || REPLY.test(data)) return;
    const current = this.#running;
    if (current?.redraw) delete current.redraw;
    if (current?.tail) this.#save(current, current.tail.text, MAX_OUTPUT_ROWS, 0);
    const screen = this.#host.screen();
    if (screen.type === "alternate") {
      // A key in the alternate screen must not uncover a pending normal-buffer echo.
      const running = this.#running;
      if (running && !running.completed) {
        if (running.answer?.state === "submitted") running.answer.state = "closed";
        else running.answer ??= pendingAnswer("", "", undefined, 0);
      }
      this.#forget();
      return;
    }
    if (data === INTERRUPT) {
      if (this.#running && this.#atShellPrompt(screen)) this.#finish(screen);
      else if (this.#anchor) this.#cut(screen, this.#typed, "interrupted");
      this.#forget();
      return;
    }
    if (!this.#anchor) this.#beforeInput(screen);
    if (SUBMIT.has(data)) {
      this.#submit(screen);
      return;
    }
    if (!this.#anchor) {
      // The first key at a prompt, whatever it is (a letter, Up, Ctrl+R):
      // the line editor starts where the cursor is now.
      this.#anchor = { marker: this.#host.mark(), x: screen.cursorX };
    }
    const paste = data.startsWith(PASTE_START) && data.endsWith(PASTE_END);
    const text = paste ? data.slice(PASTE_START.length, -PASTE_END.length) : data;
    const answer = this.#running?.answer;
    // The local command editor can approximate keys like Left and Ctrl+U.
    // Never use that approximation to authorize reading after an answer.
    if (answer?.state === "pending" && !plainInput(text)) answer.edited = true;
    if (data === KILL_LINE) {
      this.#typed = "";
    } else if (ERASE.has(data)) {
      this.#typed = dropLast(this.#typed);
    } else if (data === KILL_WORD) {
      this.#typed = dropWord(this.#typed);
    } else if (paste) {
      this.#pasted = (this.#pasted + text).slice(-MAX_OUTPUT_CHARS);
      this.#type(text.split(/\r\n?|\n/u).at(-1) ?? "");
    } else if (/[\r\n]/u.test(data) && data.length > 1) {
      this.#unbracketed(data, screen);
    } else if (!data.startsWith("\u001b")) {
      this.#type(data);
    }
  }

  /**
   * Whether the shell waits for a command, as its marks (OSC 133) say;
   * `undefined` for a shell that does not mark its prompts.
   */
  get atPrompt(): boolean | undefined {
    return this.#integrated ? this.#atPrompt : undefined;
  }

  /**
   * Shell integration, OSC 133: `A` prompt, `B` input, `C` output, `D;n`
   * done; with what the mark did to the commands' numbering.
   */
  shellMark(data: string, segment?: MarkSegment): void {
    if (this.#disposed) return;
    this.#numbered(segment);
    const screen = this.#host.screen();
    switch (data.charAt(0)) {
      case "A":
        // A alone marks no input: the screen is read as without marks
        // until a B says where input starts.
        // A secondary prompt (kitty's `k=s`): the command goes on.
        if (/;k=s(?:;|$)/u.test(data)) {
          this.#atPrompt = true;
          this.#forget();
          break;
        }
        this.#atPrompt = false;
        // A new prompt: what ran before has finished printing.
        if (screen.type === "normal") this.#finish(screen);
        this.#forget();
        break;
      case "B":
        this.#integrated = true;
        this.#atPrompt = true;
        this.#forget();
        this.#anchor = { marker: this.#host.mark(), x: screen.cursorX };
        break;
      case "C":
        this.#atPrompt = false;
        if (this.#running && !this.#running.outputMarker && !this.#running.saved) {
          this.#running.outputMarker = this.#host.mark();
          if (this.#running.outputMarker) {
            this.#running.marker?.dispose();
            this.#running.marker = undefined;
          }
        }
        break;
      case "D": {
        // C and D alone prove no prompt marks: only A and B switch over.
        const running = this.#running;
        if (!running || running.completed || !/^D(?:;|$)/u.test(data)) break;
        const code = /^D;(-?\d{1,9})/u.exec(data)?.[1];
        if (code !== undefined) running.exit = Number(code);
        if (screen.type === "normal") {
          running.completed = this.#lastOutput(running, screen, true);
          clearAnswers(running);
          // An unanswered question belongs to this command, not the next prompt.
          this.#forget();
        }
        break;
      }
      default:
        break;
    }
  }

  /**
   * The shell marked its prompts before this pane showed the session: input
   * starts at `input` now, or a command runs. That command is not recorded:
   * where it was typed is not known here.
   */
  resume(input: { marker: Marker | undefined; x: number } | undefined): void {
    if (this.#disposed) return;
    this.#integrated = true;
    this.#atPrompt = input !== undefined;
    this.#forget();
    this.#anchor = input;
  }

  /** Notes the command the marks numbered while one runs. */
  #numbered(segment: MarkSegment | undefined): void {
    const running = this.#running;
    if (!running || !segment || running.numbered === null) return;
    if (segment.kind === "begin") {
      running.numbered =
        running.numbered === undefined
          ? { ordinal: segment.ordinal, ended: false, exit: null }
          : null;
    } else if (running.numbered?.ordinal === segment.ordinal) {
      running.numbered = { ...running.numbered, ended: true, exit: segment.exit ?? null };
    }
  }

  /** A full scrollback can advance on a soft wrap as well as a line feed.
   * Save only complete logical lines while their origin is still provable.
   * The new marker stays with the first unsaved line, out of the frozen text. */
  scroll(scrollback: number): void {
    const running = this.#running;
    if (running?.redraw) delete running.redraw;
    if (!running || running.completed || this.#anchor || this.#atPrompt) return;
    const answer = running.answer;
    if (answer && answer.state !== "submitted") return;
    const marker = answer?.marker ?? running.outputMarker ?? running.marker;
    if (marker?.line !== (answer?.promptRows ?? 0)) return;
    const screen = this.#host.screen();
    if (screen.type !== "normal" || screen.baseY !== scrollback) return;
    if (answer && !hasEcho(answer, screen) && !hiddenLogin(answer, screen)) return;
    const from = answer ? afterAnswer(answer) : outputStart(running);
    const row = screen.baseY + screen.cursorY;
    if (from === undefined) return;
    let boundary = lineStart(screen, screen.baseY);
    // One line fills the entire scrollback. Never split a potential echo
    // across snapshots. Ordinary output can carry its wrapped prefix.
    const continued = boundary <= from;
    if (continued) {
      if (running.echoes.length || screen.baseY <= from) return;
      boundary = screen.baseY;
    }
    const rows = MAX_OUTPUT_ROWS - outputLimit(running) + boundary;
    const { text, stopped } = this.#output(running, screen, boundary);
    this.#save(running, text, stopped ? MAX_OUTPUT_ROWS : rows, boundary - row, continued);
  }

  /** Without the per-print hook a whole echo can disappear in one batch. */
  disableEchoTracking(): void {
    this.#tracksEcho = false;
  }

  /** Only allow continuation at the intact end of the same field. */
  beforePrint(): void {
    const running = this.#running;
    const answer = running?.answer;
    if (answer?.state === "pending" && !answer.edited) {
      // A print that starts on a new line can itself wrap. Its last row
      // cannot tell us where the echo began.
      const screen = this.#host.screen();
      const at = answer.marker?.line ?? -1;
      const end = answer.pendingEnd;
      if (
        screen.type !== "normal" ||
        at < 0 ||
        screen.baseY + screen.cursorY !== at + (end?.rows ?? 0) ||
        screen.cursorX !== (end?.x ?? answer.x)
      )
        answer.edited = true;
      return;
    }
    // A short reply can still grow across prints ("no" + "thing", "1/" + "10").
    const tail = running?.tail;
    if (!running || !tail) return;
    const screen = this.#host.screen();
    const stale = tail.staleSuffix;
    const row = stale?.marker.line ?? tail.row;
    const cursor = screen.baseY + screen.cursorY;
    const { x, rows } = stale?.partial ?? { x: tail.x, rows: 0 };
    if (screen.type === "normal" && row >= 0 && row + rows === cursor && x === screen.cursorX) {
      const { printed, full } = printedText(screen, row - (stale?.rowsBack ?? 0), cursor);
      if (stale) {
        // An erase can leave unrelated cells to the right of the cursor.
        // Verify the print itself and keep the cut while the field is refilled.
        if (
          !stale.matches(printed) ||
          running.echoes.some((other) => other !== tail.echo && other.contains(full))
        )
          return this.#save(running, tail.text, MAX_OUTPUT_ROWS, 0);
        if (stale.partial || !tail.echo.contains(full)) return;
      }
      if (tail.echo.canContinue(printed, full)) return clearTail(running);
    }
    if (cursor > row && erasedSuffix(running, screen)) clearTail(running);
    else this.#save(running, tail.text, MAX_OUTPUT_ROWS, 0);
  }

  /** A print is one logical line, even when it wraps. Observe a repeated
   * answer while it is intact. Later operations can erase, split or move
   * any subset of its cells, including the wrap flags themselves. */
  printed(count: number, cols: number): void {
    const running = this.#running;
    if (!running || running.completed) return;
    const answer = running.answer;
    if (answer?.state === "pending" && !answer.edited) {
      const screen = this.#host.screen();
      const at = answer.marker?.line ?? -1;
      const row = screen.baseY + screen.cursorY;
      // Follow only the answer back to its marker, never the whole prompt.
      // A lost marker or broken wrap ends capture at the pre-input snapshot.
      if (at < 0 || row < at || row - at >= MAX_TYPED) answer.edited = true;
      for (let y = row; y > at && !answer.edited; y -= 1) {
        if (!screen.getLine(y)?.isWrapped) answer.edited = true;
      }
      if (!answer.edited) answer.pendingEnd = { rows: row - at, x: screen.cursorX };
      return;
    }
    if (!running.echoes.length || (answer && answer.state !== "submitted")) return;
    const from = answer ? afterAnswer(answer) : outputStart(running);
    if (from === undefined) return;
    const screen = this.#host.screen();
    const row = screen.baseY + screen.cursorY;
    if (screen.type !== "normal" || row < from) return;
    // At most two cells per code point and one unused cell per wrap.
    // Inspect only changed rows plus an answer of context, never the whole
    // scrollback on each redraw. Rows above the viewport cannot be edited.
    const first = Math.max(
      from,
      screen.baseY,
      row - Math.ceil((2 * count) / Math.max(1, cols - 1)),
    );
    if (first >= outputLimit(running) + MAX_TYPED) return;
    // A redraw can leave old cells past the cursor. Check both views for
    // replies, but only the text up to the cursor can grow on the next print.
    const { full, printed } = printedText(screen, first, row);
    const redraw = printed !== full;
    // Only a short reply at the cursor can be hidden by the old suffix.
    const matches = (candidate: ReturnType<typeof echoMatcher>) =>
      candidate.contains(full, false) ||
      (redraw && candidate.canContinue(printed) && candidate.contains(printed, false));
    const echo = running.echoes.find(matches);
    const tail = running.tail;
    if (tail?.staleSuffix) {
      const stale = tail.staleSuffix;
      const at = stale.marker.line;
      const line = at >= 0 && at <= row ? screen.getLine(at) : undefined;
      if (!line) return this.#save(running, tail.text, MAX_OUTPUT_ROWS, 0);
      let field = line.translateToString(true, tail.x, at === row ? screen.cursorX : undefined);
      if (stale.overlap) {
        // Include the fresh part of a crossing match. Only a wrapped prefix
        // can start on a different row from the marked cursor.
        const prefix = line.isWrapped
          ? printedText(screen, at - stale.rowsBack, at, tail.x).printed
          : line.translateToString(true, 0, tail.x);
        field = prefix.slice(-stale.overlap) + field;
      }
      const replacement = tail.echo.replacement(withContinuation(screen, field, at + 1, row));
      if (
        replacement === "partial" &&
        !running.echoes.some((other) =>
          other === tail.echo ? other.contains(printed) : matches(other),
        )
      ) {
        stale.partial = { rows: row - at, x: screen.cursorX };
        stale.matches = tail.echo.compareLater(
          printedText(screen, at - stale.rowsBack, row).printed,
        );
        return;
      }
      if (replacement !== "different") return this.#save(running, tail.text, MAX_OUTPUT_ROWS, 0);
      clearTail(running);
    }
    if (!echo) return;
    const start = lineStart(screen);
    if (start < from) return; // Still on the original, masked question.
    // A choice at the cursor cannot authorize overwriting another answer.
    const pending =
      echo.canContinue(printed, full) &&
      (!redraw ||
        (echo.choice && !running.echoes.some((other) => other !== echo && matches(other))));
    const prefix = this.#output(
      running,
      screen,
      start,
      undefined,
      pending ? "redraw" : undefined,
    ).text;
    if (!pending) {
      this.#save(running, prefix, MAX_OUTPUT_ROWS, 0);
      return;
    }
    running.tail = { text: prefix, row, x: screen.cursorX, echo };
    if (!redraw) return;
    const suffix = echo.beforeSuffix(printed, full);
    if (!suffix || running.echoes.some((other) => other.contains(printed))) return;
    // A line feed can move the print up in a full scrollback before the
    // next print. Follow its row, never a replacement at the old index.
    const marker = this.#host.mark();
    if (marker) running.tail.staleSuffix = { marker, rowsBack: row - first, ...suffix };
  }

  #save(running: Running, text: string, rows: number, offset: number, continued = false): void {
    clearTail(running);
    delete running.redraw;
    running.saved = { text, rows, continued };
    running.marker?.dispose();
    running.marker = undefined;
    running.outputMarker?.dispose();
    running.answer?.marker?.dispose();
    running.answer?.end?.dispose();
    delete running.answer;
    // Keep checking for delayed copies of earlier answers after a scroll.
    running.outputMarker =
      rows < MAX_OUTPUT_ROWS && text.length < MAX_OUTPUT_CHARS
        ? this.#host.mark(offset)
        : undefined;
  }

  /**
   * Only a real exit, not a disconnect or tab close, finishes an unmarked
   * line. `parsed: false` when the session's output was left unread: a
   * command whose end was not seen claims no full output, as its status
   * may be unread.
   */
  flush(reason: "exit" | "disconnect" | "dispose" = "dispose", parsed = true): void {
    if (this.#disposed) return;
    const running = this.#running;
    // The backend ends a command the session ended in with no status.
    if (running?.numbered && !running.numbered.ended)
      running.numbered = parsed ? { ...running.numbered, ended: true } : null;
    const screen = this.#host.screen();
    if (screen.type === "normal") {
      const completed = this.#running?.completed;
      if (reason === "dispose" && completed) {
        this.#record(completed.text.slice(0, completed.beforeCursor).trimEnd());
      } else if (reason === "exit" && this.#running && !completed) {
        this.#record(this.#lastOutput(this.#running, screen, false).text);
      } else this.#finish(screen);
    } else {
      this.#drop(this.#running);
    }
    this.#running = undefined;
    // A retry can open a shell without integration or a different prompt.
    this.#forget();
    this.#integrated = false;
    this.#atPrompt = false;
    this.#lastPrompt = undefined;
  }

  dispose(): void {
    this.#disposed = true;
    this.discard();
  }

  /** Forget unsubmitted input and pending output as soon as capture is disabled. */
  discard(): void {
    this.#forget();
    this.#drop(this.#running);
    this.#running = undefined;
  }

  /** For tests: whether the shell's own marks are in use. */
  get integrated(): boolean {
    return this.#integrated;
  }

  #type(text: string): void {
    // Only the tail is kept: a long paste is not walked whole. O(MAX_TYPED).
    this.#typed = (this.#typed + printable(text.slice(-2 * MAX_TYPED))).slice(-MAX_TYPED);
  }

  /** The anchor, when it lies on the cursor's line before the cursor. */
  #usableAnchor(screen: Screen): { line: number; x: number } | undefined {
    const anchor = this.#anchor;
    const line = anchor?.marker?.line ?? -1;
    if (!anchor || line < 0) return undefined;
    const row = screen.baseY + screen.cursorY;
    const usable =
      line >= lineStart(screen) &&
      line <= lineEnd(screen) &&
      (line < row || (line === row && anchor.x <= screen.cursorX));
    return usable ? { line, x: anchor.x } : undefined;
  }

  /** Whether the cursor's line is a shell's prompt waiting for a command. */
  #atShellPrompt(screen: Screen): boolean {
    if (this.#integrated) return this.#atPrompt;
    const at = this.#usableAnchor(screen);
    const prompt = promptOf(readLine(screen, at), at !== undefined);
    return !SECRET_PROMPT.test(prompt) && isShellPrompt(prompt) && this.#samePrompt(prompt);
  }

  #submit(screen: Screen): void {
    const at = this.#usableAnchor(screen);
    const line = readLine(screen, at);
    const typed = this.#typed;
    const pasted = this.#pasted;
    const anchor = this.#anchor;
    this.#anchor = undefined;
    this.#typed = "";
    this.#pasted = "";
    // A paste with lines ends on the shell's PS2: its prompt is on the row
    // the paste started at.
    const pastedRow =
      /[\r\n]/u.test(pasted.trim()) && anchor?.marker && anchor.marker.line >= 0
        ? screen.getLine(anchor.marker.line)?.translateToString(true, 0, anchor.x)
        : undefined;
    const prompt = pastedRow ?? promptOf(line, at !== undefined);
    const promptRow = lineStart(screen);
    const running = this.#running;
    // A line that goes on with the command just typed: the shell's PS2
    // (`> `) with nothing printed since, or with shell marks, a line typed
    // before the command's output started.
    // With shell marks, the shell says so with a B (or kitty's `A;k=s`)
    // since the Enter; a REPL's prompt never goes on with a command.
    const continuation =
      running !== undefined &&
      !running.completed &&
      !running.outputMarker &&
      !REPL_PROMPT.test(prompt.trim()) &&
      ((this.#integrated && this.#atPrompt) ||
        (prompt.trim() === ">" && outputStart(running) === promptRow));
    // bash's reverse search shows its own text in place of the prompt.
    const searching = SEARCH.test(line.whole);
    const promptLike =
      continuation ||
      (this.#integrated
        ? this.#atPrompt
        : searching || (isShellPrompt(prompt) && this.#samePrompt(prompt)));
    this.#atPrompt = false;
    const secret = SECRET_PROMPT.test(prompt) || SECRET_PROMPT.test(line.whole);
    const unechoed = typed.trim() !== "" && !echoed(typed, line.whole);
    if (!promptLike || secret || unechoed) {
      // Typed into a running program, or a secret: not a command, and the
      // program keeps running. What was typed is cut from its output.
      // A bare Enter has no answer to hide. An edited line with no known
      // printable keys may still have an outstanding echo.
      const uncertain = /[\r\n]/u.test(pasted) || (anchor && !typed);
      this.#cut(screen, typed, uncertain ? "closed" : "submitted");
      anchor?.marker?.dispose();
      return;
    }
    const read = this.#command(line, at !== undefined, pasted);
    if (continuation && running && read !== undefined) {
      clearAnswers(running);
      running.command += `\n${read}`;
      running.marker?.dispose();
      running.marker = this.#host.mark();
      running.rowsAfter = lineEnd(screen) - (screen.baseY + screen.cursorY);
      anchor?.marker?.dispose();
      return;
    }
    anchor?.marker?.dispose();
    this.#finish(screen, promptRow);
    if (read === undefined || REPL_PROMPT.test(prompt.trim())) return;
    this.#lastPrompt = prompt;
    this.#start(read, screen);
  }

  /**
   * Whether `prompt` may be the shell's own, while a command runs: it ends
   * as the last command's prompt did. A program's prompt (`Enter key:`,
   * `Continue?`) ends differently. `>` ends REPLs' prompts and fish's
   * alike, so there the start must match too; fish 4 marks its prompts
   * (OSC 133), which settles it.
   */
  #samePrompt(prompt: string): boolean {
    const last = this.#lastPrompt?.trim();
    if (this.#running === undefined || last === undefined) return true;
    const now = prompt.trim();
    if (now.slice(-1) !== last.slice(-1)) return false;
    return now.slice(-1) !== ">" || now.slice(0, 4) === last.slice(0, 4);
  }

  /**
   * Whether a final unmarked line is the shell's prompt redrawn after a cd.
   * The known prompt must show a directory with fixed text on both sides,
   * and the line must keep that text around another directory
   * (`user@box:~$`, then `user@box:/tmp$`). Dropping the line drops output,
   * so shared letters are not enough: `device 100% ` at a `dev% ` prompt is
   * output, and a prompt without a directory can only repeat exactly.
   */
  #changedPrompt(line: string): boolean {
    const last = this.#lastPrompt?.trim() ?? "";
    const now = line.trim();
    const path = [...last.matchAll(PROMPT_PATHS)].at(-1);
    // No directory, or nothing before it that identifies this prompt.
    if (!path?.index) return false;
    const before = last.slice(0, path.index);
    const after = last.slice(path.index + path[0].length);
    return (
      now.length > before.length + after.length &&
      now.startsWith(before) &&
      now.endsWith(after) &&
      PROMPT_PATH.test(now.slice(before.length, now.length - after.length))
    );
  }

  /** Freeze the safe prefix before the terminal can echo, wrap or move an answer. */
  #beforeInput(screen: Screen): void {
    const running = this.#running;
    if (!running || running.completed || this.#atPrompt) return;
    const previous = running.answer;
    if (previous && previous.state !== "submitted") return;
    const row = screen.baseY + screen.cursorY;
    const start = lineStart(screen);
    const remaining = outputLimit(running) - row - 1;
    const first = previous ? afterAnswer(previous) : outputStart(running);
    if (first === undefined || start < first) {
      if (previous) previous.state = "closed";
      else running.answer = pendingAnswer(running.saved?.text ?? "", "", undefined, 0);
      return;
    }
    const prompt = remaining < 0 ? "" : promptText(screen, start, row, screen.cursorX);
    if (
      running.echoes.length &&
      remaining >= 0 &&
      containsAnswer(running, screen, promptText(screen, start, row), row + 1, prompt)
    ) {
      if (previous) previous.state = "closed";
      else
        running.answer = pendingAnswer(this.#output(running, screen, start).text, "", undefined, 0);
      return;
    }
    if (previous) {
      // Don't turn a late echo into the next question. A known hidden password
      // prompt can also advance without an echo, to another distinct question
      // or, without shell marks, back to a prompt that ends as the shell's does.
      // Its verified rows then stay in the snapshot taken before this input.
      const shellPrompt = !this.#integrated && isShellPrompt(prompt) && this.#samePrompt(prompt);
      const nextQuestion =
        (SECRET_PROMPT.test(prompt) || shellPrompt) && hiddenAnswerEnded(previous, screen);
      if (!hasEcho(previous, screen) && !nextQuestion) {
        previous.state = "closed";
        return;
      }
    }
    const excerpt = this.#output(running, screen, start, undefined, "input");
    const before = excerpt.text.trimEnd();
    previous?.marker?.dispose();
    previous?.end?.dispose();
    if (excerpt.stopped || remaining < 0 || before.length >= MAX_OUTPUT_CHARS) {
      running.answer = pendingAnswer(before, "", undefined, 0);
      return;
    }
    running.answer = pendingAnswer(
      before,
      prompt,
      this.#host.mark(),
      screen.cursorX,
      remaining,
      row - start,
    );
  }

  #cut(screen: Screen, typed: string, state: "submitted" | "interrupted" | "closed"): void {
    const running = this.#running;
    const answer = running?.answer;
    if (!running || !answer || answer.state !== "pending") return;
    answer.state =
      !this.#tracksEcho || answer.edited || typed.length >= MAX_TYPED ? "closed" : state;
    const at = answer.marker?.line ?? -1;
    if (at < 0 || answer.state === "closed") return;
    const choice = !SECRET_PROMPT.test(answer.prompt);
    const known = running.echoes.find((echo) => (choice || !echo.choice) && echo.matches(typed));
    // Never evict an earlier answer to admit a new one. Once the set fills,
    // keep the safe snapshot and stop reading this command's screen.
    if (!known && typed && running.echoes.length >= MAX_ANSWERS) {
      answer.state = "closed";
      return;
    }
    answer.echo = known ?? echoMatcher(typed, choice);
    if (!known && typed) running.echoes.push(answer.echo);
    answer.echoed = hasEcho(answer, screen);
    const row = screen.baseY + screen.cursorY;
    if (answer.echoed && row > at && lineStart(screen) <= at) {
      const end = this.#host.mark();
      if (end) answer.end = end;
    }
  }

  /**
   * The command on the line: the paste when it had lines, else the text
   * from the anchor, else what follows the last prompt-like ending. A line
   * that starts with a space, or holds none of these, is not recorded.
   */
  #command(
    line: ReturnType<typeof readLine>,
    anchored: boolean,
    pasted: string,
  ): string | undefined {
    if (/[\r\n]/u.test(pasted.trim())) return pasted.trim();
    const searched = SEARCH.exec(line.whole)?.[1];
    if (searched !== undefined) return clean(searched) || undefined;
    let text: string;
    if (anchored) {
      text = line.anchored;
    } else {
      const [last] = afterPrompts(line.whole);
      if (last === undefined) return undefined;
      text = last;
    }
    if (text.startsWith(" ")) return undefined;
    const command = clean(text);
    return command === "" ? undefined : command;
  }

  #start(command: string, screen: Screen): void {
    const record = this.#host.beginRecord();
    if (!record) return;
    this.#running = {
      record,
      command,
      marker: this.#host.mark(),
      rowsAfter: lineEnd(screen) - (screen.baseY + screen.cursorY),
      exit: null,
      startedMs: this.#host.now(),
      outputMarker: undefined,
      echoes: [],
    };
  }

  /**
   * A chunk with line endings and no paste brackets: a paste into a shell
   * without bracketed paste, which runs each line. Each line after a shell
   * prompt is a command; the last one's output holds what the earlier ones
   * printed too. A line after a prompt for a secret, or in a program, is
   * not.
   */
  #unbracketed(data: string, screen: Screen): void {
    const at = this.#usableAnchor(screen);
    const line = readLine(screen, at);
    const prompt = promptOf(line, at !== undefined);
    const anchor = this.#anchor;
    const typed = this.#typed;
    this.#anchor = undefined;
    this.#typed = "";
    this.#pasted = "";
    const promptLike = this.#integrated
      ? this.#atPrompt
      : isShellPrompt(prompt) && this.#samePrompt(prompt);
    if (!promptLike || SECRET_PROMPT.test(prompt) || SECRET_PROMPT.test(line.whole)) {
      // A paste with another line or a pending tail has no single echo boundary.
      const single = data.length <= MAX_TYPED && /^[^\r\n]*(?:\r\n?|\n)$/u.test(data);
      this.#cut(
        screen,
        single ? typed + data.replace(/[\r\n]+$/u, "") : "",
        single ? "submitted" : "closed",
      );
      anchor?.marker?.dispose();
      return;
    }
    anchor?.marker?.dispose();
    this.#atPrompt = false;
    this.#lastPrompt = prompt;
    const lines = data.split(/\r\n?|\n/u);
    const rest = lines.pop() ?? "";
    const before = at ? line.anchored : "";
    this.#finish(screen);
    lines.forEach((text, n) => {
      const raw = n === 0 ? before + text : text;
      const command = clean(raw);
      if (command === "" || raw.startsWith(" ")) return;
      this.#record("");
      this.#start(command, screen);
    });
    if (rest !== "") {
      this.#beforeInput(screen);
      this.#anchor = { marker: this.#host.mark(), x: screen.cursorX };
      this.#type(rest);
    }
  }

  #record(output: string): void {
    const running = this.#running;
    if (!running) return;
    this.#running = undefined;
    this.#drop(running);
    running.record({
      command: running.command,
      output: output.trimEnd(),
      exit: running.exit,
      startedMs: running.startedMs,
      ...markOf(running),
    });
  }

  /** Without D, the next prompt or the cursor line bounds the output. */
  #finish(screen: Screen, untilRow?: number): void {
    const running = this.#running;
    if (!running) return;
    const excerpt =
      running.completed ?? this.#output(running, screen, untilRow ?? lineStart(screen));
    this.#record(excerpt.text);
  }

  /** A real exit can follow the final printable cell without a D or a newline. */
  #lastOutput(running: Running, screen: Screen, done: boolean): Excerpt {
    const row = screen.baseY + screen.cursorY;
    const start = lineStart(screen);
    const raw =
      promptText(screen, start, row - 1) +
      (screen.getLine(row)?.translateToString(false, 0, screen.cursorX) ?? "");
    const line = raw.trimEnd();
    const prompt = done
      ? !running.outputMarker && !this.#integrated && line === this.#lastPrompt?.trimEnd()
      : this.#atPrompt ||
        SECRET_PROMPT.test(line) ||
        REPL_PROMPT.test(line) ||
        line === this.#lastPrompt?.trimEnd() ||
        // A sigil alone is also ordinary output, e.g. "progress 100% " at a
        // `$ ` or `dev% ` prompt. With marks, A says where the shell's prompt
        // is, and it records the command first.
        (!this.#integrated && raw !== line && isShellPrompt(line) && this.#changedPrompt(line));
    return screen.cursorX > 0 && !this.#anchor && !prompt
      ? this.#output(running, screen, row + 1, screen.cursorX)
      : this.#output(running, screen, done ? row : start);
  }

  #output(
    running: Running,
    screen: Screen,
    untilRow: number,
    endX?: number,
    purpose?: "input" | "redraw",
  ): Excerpt {
    if (running.tail && !erasedSuffix(running, screen))
      return { text: running.tail.text, beforeCursor: undefined, stopped: true };
    let from = outputStart(running);
    const rows: string[] = [];
    const answer = running.answer;
    if (answer) {
      const { before, prompt, marker, x, state } = answer;
      if (state === "pending") return { text: before, beforeCursor: undefined };
      const at = marker?.line ?? -1;
      if (before) rows.push(before);
      // After a complete echo, a short overwrite ending at D can leave the
      // whole original answer to its right. Accept only distinct replacement
      // text while the original suffix and the rest of the prompt remain.
      if (
        state === "interrupted" &&
        answer.echoed &&
        at === untilRow - 1 &&
        endX !== undefined &&
        endX < x
      ) {
        const row = screen.getLine(at);
        const original = row?.translateToString(true, x) ?? "";
        const replacement = row?.translateToString(true, 0, endX) ?? "";
        if (
          answer.echo?.matches(original) &&
          !containsAnswer(
            running,
            screen,
            row?.translateToString(true, 0, x) ?? "",
            undefined,
            replacement,
          ) &&
          !original.includes(replacement) &&
          !replacement.includes(original) &&
          row?.translateToString(true, endX, x) === prompt.slice(endX)
        ) {
          rows.push(replacement);
          return { text: rows.join("\n").slice(0, MAX_OUTPUT_CHARS), beforeCursor: before.length };
        }
      }
      if (marker && (at >= 0 || !answer.echoed)) rows.push((prompt.trimEnd() + " •••").trimStart());
      if (
        state !== "submitted" ||
        (purpose !== "input" && !hasEcho(answer, screen) && !hiddenLogin(answer, screen))
      ) {
        return { text: rows.join("\n").slice(0, MAX_OUTPUT_CHARS), beforeCursor: undefined };
      }
      from = afterAnswer(answer);
    } else if (running.saved) {
      rows.push(running.saved.text);
    }
    const continued = !answer && running.saved?.continued;
    const cursorStart = purpose === "redraw" ? untilRow : lineStart(screen);
    // The saved line may have filled the character budget before the cursor
    // reached its end. Closing the pane keeps only the preceding lines.
    const savedCut =
      continued && cursorStart <= (from ?? 0) ? rows[0]!.lastIndexOf("\n") + 1 : undefined;
    if (savedCut !== undefined && endX === undefined && untilRow <= cursorStart)
      return { text: rows[0]!.slice(0, savedCut), beforeCursor: undefined };
    if (from === undefined) return { text: rows.join("\n"), beforeCursor: savedCut };
    const to = Math.min(untilRow, outputLimit(running), screen.length);
    let beforeCursor = savedCut;
    let size = rows.reduce((sum, line) => sum + line.length, 0);
    // A soft wrap after the answer (or above the scrollback) is still part of it.
    let skipping = answer !== undefined || (from === 0 && !continued);
    let clipped: string | undefined;
    let y = from;
    // A control sequence can edit any visible row between prints. Reuse only
    // whole lines in scrollback, after rechecking the answer and its markers.
    const boundary =
      purpose === "redraw" && from < screen.baseY
        ? Math.min(to, lineStart(screen, screen.baseY))
        : -1;
    const cached = running.redraw;
    if (cached && cached.from === from && cached.to === boundary) {
      rows.push(cached.text);
      size = cached.size;
      y = boundary;
      skipping = false;
    }
    const firstOutput = rows.length;
    let split: { index: number; size: number } | undefined;
    for (; y < to && size < MAX_OUTPUT_CHARS; y += 1) {
      if (endX !== undefined && y === Math.max(from, cursorStart))
        beforeCursor ??= size + rows.length;
      const row = screen.getLine(y);
      if (!row || (skipping && row.isWrapped)) continue;
      skipping = false;
      if (y === boundary && !row.isWrapped && rows.length > firstOutput) {
        split = { index: rows.length, size };
      }
      // A cursor move can leave the rest of a repeated answer to its right.
      // Match the entire logical line before applying the cursor cut.
      const text = row.translateToString(true);
      size += text.length;
      const prefix = row.isWrapped && (rows.length > firstOutput || continued) ? rows.pop()! : "";
      if (y === untilRow - 1 && endX !== undefined) {
        clipped = prefix + row.translateToString(true, 0, endX);
      }
      rows.push(prefix + text);
    }
    // A second copy of the answer can follow a normal echo (for example,
    // a line editor reprinting it on interruption). Stop at that line.
    if (running.echoes.length) {
      for (let index = firstOutput; index < rows.length; index += 1) {
        const last = index === rows.length - 1;
        if (
          containsAnswer(
            running,
            screen,
            rows[index]!,
            last ? y : undefined,
            last ? clipped : undefined,
          )
        ) {
          rows.length = index;
          return { text: rows.join("\n").slice(0, MAX_OUTPUT_CHARS), beforeCursor, stopped: true };
        }
      }
    }
    // If a budget ended the scan inside scrollback, the entire excerpt is stable.
    if (y <= boundary && rows.length > firstOutput) split = { index: rows.length, size };
    if (split) {
      // Store only verified output, never the reply or the editable line.
      // A resize between writes can bring old rows back into the viewport.
      const text = rows.slice(firstOutput, split.index).join("\n").slice(0, MAX_OUTPUT_CHARS);
      running.redraw = { from, to: boundary, text, size: split.size };
      queueMicrotask(() => {
        delete running.redraw;
      });
    }
    if (clipped !== undefined) rows[rows.length - 1] = clipped;
    return { text: rows.join("\n").slice(0, MAX_OUTPUT_CHARS), beforeCursor };
  }

  /** Frees a command's markers. */
  #drop(running: Running | undefined): void {
    if (!running) return;
    running.marker?.dispose();
    running.outputMarker?.dispose();
    clearAnswers(running);
  }

  #forget(): void {
    this.#anchor?.marker?.dispose();
    this.#anchor = undefined;
    this.#typed = "";
    this.#pasted = "";
  }
}

function clearTail(running: Running): void {
  running.tail?.staleSuffix?.marker.dispose();
  delete running.tail;
}

function clearAnswers(running: Running): void {
  delete running.redraw;
  clearTail(running);
  running.answer?.marker?.dispose();
  running.answer?.end?.dispose();
  delete running.answer;
  running.echoes.length = 0;
}

/** The prompt may start several physical rows before the answer. */
function promptText(screen: Screen, start: number, row: number, endX?: number): string {
  let text = "";
  for (let y = start; y <= row && text.length < MAX_OUTPUT_CHARS + MAX_TYPED; y += 1) {
    text += screen.getLine(y)?.translateToString(true, 0, y === row ? endX : undefined) ?? "";
  }
  return text;
}

/** Bounded overlap on both sides catches echoes spanning print calls and
 * soft wraps. Keep only a transient comparison window, never the answer. */
function printedText(screen: Screen, first: number, row: number, x = screen.cursorX) {
  let context = "";
  let overlap = 0;
  for (let y = row; y > 0 && screen.getLine(y)?.isWrapped; y -= 1) {
    if (y <= first && (overlap >= MAX_TYPED || first - y >= MAX_TYPED)) break;
    const previous = screen.getLine(y - 1)?.translateToString(true) ?? "";
    if (y <= first) overlap += previous.length;
    context = previous + context;
  }
  const line = screen.getLine(row);
  return {
    printed: context + (line?.translateToString(true, 0, x) ?? ""),
    full: withContinuation(screen, context + (line?.translateToString(true) ?? ""), row + 1),
  };
}

/** The cursor can leave the row after an erase without printing again.
 * Recheck the original prefix at its column and the whole line for replies. */
function erasedSuffix(running: Running, screen: Screen): boolean {
  const tail = running.tail;
  if (!tail?.staleSuffix || screen.type !== "normal") return false;
  const { marker, rowsBack, matches, overlap, partial } = tail.staleSuffix;
  // An erase alone cannot disprove a reply that was already partly printed.
  if (overlap || partial) return false;
  const at = marker.line;
  const row = screen.baseY + screen.cursorY;
  if (at < 0 || row < at || (row === at && screen.cursorX !== tail.x)) return false;
  const { printed, full } = printedText(screen, at - rowsBack, at, tail.x);
  return matches(printed) && !containsAnswer(running, screen, full);
}

/** Only an answer's worth of continuation can be part of an echo that starts before the cut. */
function withContinuation(
  screen: Screen,
  text: string,
  next: number,
  cursorRow = Infinity,
): string {
  const limit = text.length + MAX_TYPED;
  // xterm's full ring can return its first row for getLine(length).
  const end = Math.min(screen.length, next + MAX_TYPED, cursorRow + 1);
  for (let y = next; y < end && text.length < limit; y += 1) {
    const row = screen.getLine(y);
    if (!row?.isWrapped) break;
    text += row
      .translateToString(true, 0, y === cursorRow ? screen.cursorX : undefined)
      .slice(0, limit - text.length);
  }
  return text;
}

/** Check across a cursor, row or character cut. */
function containsAnswer(
  running: Running,
  screen: Screen,
  text: string,
  next?: number,
  clipped?: string,
): boolean {
  if (next !== undefined) text = withContinuation(screen, text, next);
  // A short answer can also end at the cursor, before stale word characters.
  return running.echoes.some(
    (echo) =>
      echo.contains(text) || (clipped !== undefined && clipped !== text && echo.contains(clipped)),
  );
}

function pendingAnswer(
  before: string,
  prompt: string,
  marker: Marker | undefined,
  x: number,
  remaining = 0,
  promptRows = 0,
): Answer {
  return { before, prompt, marker, x, remaining, promptRows, state: "pending", echoed: false };
}

/** A decimal, grouping or fraction separator joins digits only on the same line. */
const NUMBER_SEPARATOR = /[.,/]/u;

function partOfNumber(text: string, start: number, end: number): boolean {
  return (
    text.charAt(end) === "%" ||
    (NUMBER_SEPARATOR.test(text.charAt(end)) && /\p{N}/u.test(text.charAt(end + 1))) ||
    (NUMBER_SEPARATOR.test(text.charAt(start - 1)) && /\p{N}/u.test(text.charAt(start - 2)))
  );
}

/**
 * Compare a late echo without keeping the answer after Enter. Each comparison
 * has its own random multipliers and lives only until the command ends.
 */
function echoMatcher(input: string, choice: boolean) {
  const [a, b] = crypto.getRandomValues(new Uint32Array(2));
  const length = input.length;
  const shortWord = length <= 3 && /^\p{L}+$/u.test(input);
  const shortNumber = length <= 3 && /^\p{N}+$/u.test(input);
  const left = a! | 1;
  const right = b! | 1;
  const first = echoKey(input, left);
  const compareLater = (text: string, hash = echoKey(text, left)) => {
    const size = text.length;
    const second = echoKey(text, right);
    return (line: string) =>
      line.length === size && echoKey(line, left) === hash && echoKey(line, right) === second;
  };
  const matches = compareLater(input, first);
  // Erasing the end of a repeated answer leaves only a prefix on screen.
  // Compare suffixes from the right in one pass, bounded by MAX_TYPED.
  const prefixes = new Int32Array(length);
  for (let i = 1; i < length; i += 1) {
    prefixes[i] = (Math.imul(prefixes[i - 1]!, left) + input.charCodeAt(i - 1)) | 0;
  }
  const erased = (text: string) => {
    const end = text.trimEnd().replace(/\^C$/u, "").length;
    let hash = 0;
    let factor = 1;
    for (let i = 1; i < length && i <= end; i += 1) {
      hash = (hash + Math.imul(text.charCodeAt(end - i), factor)) | 0;
      // A short prefix by itself is indistinguishable from ordinary output
      // such as "exit code 4". Actual terminal erasures are checked before editing.
      if (i >= 4 && hash === prefixes[i]) return true;
      factor = Math.imul(factor, left);
    }
    return false;
  };
  // Scan a candidate line in one pass, even when it is much longer than the answer.
  let power = 1;
  for (let i = 1; i < length; i += 1) power = Math.imul(power, left);
  const firstMatchEnd = (text: string) => {
    if (!length || text.length < length) return 0;
    // A short choice can also be a word or count in a result ("no changes",
    // "updated 1 file", "1%"). A standalone or labelled reply still ends the line.
    // Keep the stricter comparison for a password or other secret prompt.
    const inStatus = choice && (shortWord || shortNumber);
    const end = inStatus ? text.trimEnd().length : 0;
    let value = echoKey(text.slice(0, length), left);
    for (let i = length; ; i += 1) {
      if (value === first && matches(text.slice(i - length, i))) {
        // Short replies like "no" and "1" can occur inside "nothing" and "12".
        const adjacent = text.charAt(i - length - 1) + text.charAt(i);
        if (
          !(i < end && /\s/u.test(text.charAt(i))) &&
          !(choice && shortNumber && partOfNumber(text, i - length, i)) &&
          !(shortWord && /[\p{L}\p{N}_]/u.test(adjacent)) &&
          !(shortNumber && /\p{N}/u.test(adjacent))
        )
          return i;
      }
      if (i === text.length) return 0;
      value =
        (Math.imul(value - Math.imul(power, text.charCodeAt(i - length)), left) +
          text.charCodeAt(i)) |
        0;
    }
  };
  const contains = (text: string, checkPrefix = true) =>
    (checkPrefix && length > 1 && erased(text)) || firstMatchEnd(text) > 0;
  const canContinue = (printed: string, full = printed) => {
    if (!shortWord && !shortNumber) return false;
    if (matches(printed.trimEnd().slice(-length))) return true;
    if (!choice) return false;
    if (
      shortNumber &&
      NUMBER_SEPARATOR.test(printed.slice(-1)) &&
      matches(printed.slice(-length - 1, -1))
    )
      return true;
    // Compare offsets in the same translated line, even across wide cells and wraps.
    // If the first match needs old cells past the cursor, keep the cut pending
    // until an uninterrupted print replaces them. A later match cannot excuse an earlier reply.
    return printed.length < full.length && firstMatchEnd(full) > printed.length;
  };
  // Measure in translated text, not terminal columns. Only a match that
  // extends beyond the cursor can be resolved by replacing old cells.
  const beforeSuffix = (printed: string, full: string) => {
    if (!choice || !printed.length) return undefined;
    const end = firstMatchEnd(full);
    if (end <= printed.length) return undefined;
    return {
      matches: compareLater(printed),
      overlap: Math.max(0, printed.length - (end - length)),
    };
  };
  // The original choice at the start of the cleared field is still ambiguous,
  // even when the rest of this print would make it look like a count or word.
  const replacement = (field: string) => {
    if (field.length < length)
      return echoKey(field, left) === prefixes[field.length] ? "partial" : "different";
    return matches(field.slice(0, length)) ? "same" : "different";
  };
  return { matches, contains, choice, canContinue, beforeSuffix, replacement, compareLater };
}

function echoKey(text: string, factor: number): number {
  let value = 0;
  for (let i = 0; i < text.length; i += 1) {
    value = (Math.imul(value, factor) + text.charCodeAt(i)) | 0;
  }
  return value;
}

/** Only a live boundary can authorize reading past a frozen snapshot. */
function afterAnswer(answer: Answer): number | undefined {
  const row = Math.max(answer.marker?.line ?? -1, answer.end?.line ?? -1);
  return row < 0 ? undefined : row + 1;
}

/** A submitted answer must occupy its original line before later rows are safe. */
function hasEcho(answer: Answer, screen: Screen): boolean {
  const { marker, x, prompt } = answer;
  const at = marker?.line ?? -1;
  if (at < 0) return afterAnswer(answer) !== undefined;
  const row = screen.getLine(at);
  if (!answer.echo || !row || promptText(screen, lineStart(screen, at), at, x) !== prompt)
    return false;
  let echo = row.translateToString(true, x);
  const end = Math.min(screen.length, at + MAX_TYPED);
  for (let y = at + 1; y < end && echo.length < MAX_TYPED; y += 1) {
    const next = screen.getLine(y);
    if (!next?.isWrapped) break;
    echo += next.translateToString(true);
  }
  return answer.echo.matches(echo);
}

/** An unchanged login prompt can be followed by output without a visible echo.
 * All later lines still pass through the same check for delayed replies. */
function hiddenLogin(answer: Answer, screen: Screen): boolean {
  const at = answer.marker?.line ?? -1;
  return (
    at >= 0 &&
    !!answer.echo &&
    !answer.pendingEnd &&
    !answer.echoed &&
    isPasswordPrompt(answer.prompt) &&
    promptText(screen, lineStart(screen, at), at).trimEnd() === answer.prompt.trimEnd()
  );
}

/** A hidden login can print a result before asking the next question. */
function hiddenAnswerEnded(answer: Answer, screen: Screen): boolean {
  const at = answer.marker?.line ?? -1;
  const end = lineStart(screen);
  const echo = answer.echo;
  if (!echo || !hiddenLogin(answer, screen) || end - at > MAX_OUTPUT_ROWS) return false;
  // A row that continues the question's line is where the answer would echo.
  if (screen.getLine(at + 1)?.isWrapped) return false;
  // A result can wrap, and a delayed copy of the answer can span the wrap.
  // Check each complete logical line, including the cursor's.
  let text = "";
  for (let row = at + 1; row <= end; row += 1) {
    const line = screen.getLine(row);
    if (!line) return false;
    if (!line.isWrapped) {
      if (echo.contains(text)) return false;
      text = "";
    }
    text += line.translateToString(true);
  }
  return !echo.contains(withContinuation(screen, text, end + 1));
}

/**
 * The number a recorded command claims its full output by: only one that
 * the marks ended, so its status is the one the backend read.
 */
function markOf(running: Running): Pick<RecordedCommand, "mark"> {
  const numbered = running.numbered;
  return numbered?.ended ? { mark: { ordinal: numbered.ordinal, exit: numbered.exit } } : {};
}

/**
 * The row the running command's output starts on: where the shell said
 * (OSC 133;C), or the row after the command's line. A deleted marker is
 * not proof of scrollback trim: earlier, opted-out rows may still be visible.
 */
function outputStart(running: Running): number | undefined {
  const marker = running.outputMarker ?? running.marker;
  if (!marker || marker.line < 0) return undefined;
  return running.outputMarker ? marker.line : marker.line + running.rowsAfter + 1;
}

/** The first row beyond the excerpt, relative to the most recent snapshot. */
function outputLimit(running: Running): number {
  const answer = running.answer;
  if (!answer) {
    const start = outputStart(running);
    return start === undefined ? 0 : start + MAX_OUTPUT_ROWS - (running.saved?.rows ?? 0);
  }
  return (answer.marker?.line ?? -1) + 1 + answer.remaining;
}

/** Whether `prompt` ends as a shell's does, and is no REPL's. */
function isShellPrompt(prompt: string): boolean {
  const trimmed = prompt.trim();
  // A bare `>` is the shell's PS2, or a REPL's (Node, Deno, R): never a new command.
  if (trimmed === ">") return false;
  const last = trimmed.split(/\s+/u).at(-1) ?? "";
  return PROMPT_END.test(trimmed) && !REPL_PROMPT.test(last);
}

/** The text before the command on the line: the prompt. */
function promptOf(line: ReturnType<typeof readLine>, anchored: boolean): string {
  if (anchored) return line.whole.slice(0, Math.max(0, line.whole.length - line.anchored.length));
  const [last] = afterPrompts(line.whole);
  return last === undefined ? line.whole : line.whole.slice(0, line.whole.length - last.length);
}

/** Whether the last word typed shows on the line, as the echo would show it. */
function echoed(typed: string, line: string): boolean {
  const words = typed.trim().split(/\s+/u);
  const last = (words[words.length - 1] ?? "").toLowerCase();
  // Completion may change case or finish the word: compare its start.
  return line.toLowerCase().includes(last.slice(0, Math.max(1, Math.min(last.length, 3))));
}

/** The command without a right prompt or surrounding space. */
function clean(text: string): string {
  return text.replace(RIGHT_PROMPT, "").trim();
}

/** Plain appended text and an optional submit, including a single-line paste. */
function plainInput(text: string): boolean {
  // oxlint-disable-next-line no-control-regex -- exclude cursor movement and editing controls
  return text.length <= MAX_TYPED && /^[^\x00-\x1f\x7f-\x9f]*(?:\r\n?|\n)?$/u.test(text);
}

function printable(text: string): string {
  let out = "";
  for (const c of text) {
    const code = c.codePointAt(0) ?? 0;
    if (code >= 0x20 && code !== 0x7f) out += c;
  }
  return out;
}

/** Without its last character, a surrogate pair counted as one. */
function dropLast(text: string): string {
  if (text === "") return text;
  const code = text.charCodeAt(text.length - 1);
  return text.slice(0, code >= 0xdc00 && code <= 0xdfff ? -2 : -1);
}

/** Without its last word and the spaces after it, as Ctrl+W does. O(word). */
function dropWord(text: string): string {
  let end = text.length;
  while (end > 0 && /\s/u.test(text.charAt(end - 1))) end -= 1;
  while (end > 0 && !/\s/u.test(text.charAt(end - 1))) end -= 1;
  return text.slice(0, end);
}

/** The first row of a wrapped line within the excerpt's budget. */
function lineStart(screen: Screen, at = screen.baseY + screen.cursorY): number {
  let row = at;
  while (row > 0 && at - row < MAX_OUTPUT_ROWS && screen.getLine(row)?.isWrapped) row -= 1;
  return row;
}

/** The last row of the cursor's wrapped line. */
function lineEnd(screen: Screen): number {
  let row = screen.baseY + screen.cursorY;
  while (row + 1 < screen.length && screen.getLine(row + 1)?.isWrapped) row += 1;
  return row;
}
