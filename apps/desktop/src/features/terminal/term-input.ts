// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * Rules of the command input under a shell pane (the reference's
 * `term-input.ts`): multi-line paste, continuation lines, history keys,
 * shell colours, and how a command's block reads its place and run time.
 * Pure: no DOM, no terminal.
 */

/** Rows the input shows: one per line, capped; longer input scrolls inside. */
export const inputRows = (value: string, max = 12): number =>
  Math.min(max, Math.max(1, value.split("\n").length));

/** Up browses history only from the first line, so it moves the caret inside a multi-line command. */
export const onFirstLine = (value: string, caret: number): boolean =>
  !value.slice(0, caret).includes("\n");

/** Down browses history only from the last line. */
export const onLastLine = (value: string, caret: number): boolean =>
  !value.slice(caret).includes("\n");

/** Enter after a trailing backslash continues the command on a new line, as a shell does. */
export const continues = (value: string, caret: number): boolean =>
  caret === value.length && /\\[ \t]*$/u.test(value);

/** Pasted text keeps its lines: CRLF and lone CR become LF; tabs stay. */
export const normalizePaste = (text: string): string => text.replaceAll(/\r\n?/gu, "\n");

/** Lines in a command. */
export const lineCount = (command: string): number => command.split("\n").length;

interface Token {
  text: string;
  kind?: "kw" | "cmd" | "str" | "var" | "op" | "num" | "com" | "flag";
}

const KEYWORDS = new Set([
  "for",
  "in",
  "do",
  "done",
  "if",
  "then",
  "else",
  "elif",
  "fi",
  "while",
  "until",
  "case",
  "esac",
  "function",
  "select",
  "time",
]);
/** Keywords after which the next word is a command. */
const COMMAND_AFTER = new Set(["do", "then", "else", "elif", "while", "until", "if", "time"]);
/** Keywords that keep their colour wherever they stand. */
const ALWAYS_KEYWORD = new Set(["in", "do", "done", "fi", "then"]);

/**
 * Shell syntax colours for the input and for commands that ran. One pass,
 * O(n) in the text's length. A word is a command at the start of a line,
 * after `;`, `&&`, `||`, `|`, `(` or `$(`, or after a keyword that starts a
 * body. Concatenating the tokens' text gives `source` back.
 */
export function highlightShell(source: string): Token[] {
  const out: Token[] = [];
  let i = 0;
  let commandNext = true;
  const push = (text: string, kind?: Token["kind"]) => {
    if (!text) return;
    const last = out.at(-1);
    if (last && last.kind === kind) last.text += text;
    else out.push(kind ? { text, kind } : { text });
  };
  while (i < source.length) {
    const ch = source.charAt(i);
    const rest = source.slice(i);
    if (ch === "\n") {
      push("\n");
      i += 1;
      commandNext = true;
      continue;
    }
    if (ch === " " || ch === "\t") {
      const space = /^[ \t]+/u.exec(rest)?.[0] ?? ch;
      push(space);
      i += space.length;
      continue;
    }
    if (ch === "#" && (i === 0 || /\s/u.test(source.charAt(i - 1)))) {
      const comment = /^#[^\n]*/u.exec(rest)?.[0] ?? ch;
      push(comment, "com");
      i += comment.length;
      continue;
    }
    if (ch === '"' || ch === "'") {
      let j = i + 1;
      while (j < source.length && source.charAt(j) !== ch) {
        if (source.charAt(j) === "\\" && ch === '"') j += 1;
        j += 1;
      }
      push(source.slice(i, j + 1), "str");
      i = Math.min(source.length, j + 1);
      commandNext = false;
      continue;
    }
    const op = /^(?:\$\(\(|\$\(|&&|\|\||[|;()&]|\d?>>?|<|\\(?=\n|$))/u.exec(rest)?.[0];
    if (op) {
      push(op, "op");
      i += op.length;
      if (/^(?:\$\(\(?|&&|\|\||[|;(&])$/u.test(op)) commandNext = true;
      continue;
    }
    if (ch === "$") {
      const variable =
        /^\$(?:\{[^}]*\}|[A-Za-z_][A-Za-z0-9_]*|[0-9@#?*!$-])?/u.exec(rest)?.[0] ?? ch;
      push(variable, "var");
      i += variable.length;
      commandNext = false;
      continue;
    }
    const word = /^[^\s"'$|;&()<>#\\]+|^\\./u.exec(rest)?.[0] ?? ch;
    if (KEYWORDS.has(word) && (commandNext || ALWAYS_KEYWORD.has(word))) {
      push(word, "kw");
      commandNext = COMMAND_AFTER.has(word);
    } else if (commandNext && !word.includes("=")) {
      push(word, "cmd");
      commandNext = false;
    } else if (word.startsWith("-")) push(word, "flag");
    else if (/^\d+(?:\.\d+)?$/u.test(word)) push(word, "num");
    else push(word);
    i += word.length;
  }
  return out;
}

/** Run time as a block's header shows it: `0.07s`, `1.4s`, `2m 05s`. */
export function runTime(ms: number): string {
  if (ms < 1000) return `${(ms / 1000).toFixed(2)}s`;
  if (ms < 60_000) return `${(ms / 1000).toFixed(1)}s`;
  const minutes = Math.floor(ms / 60_000);
  const seconds = Math.round((ms % 60_000) / 1000);
  return `${minutes}m ${String(seconds).padStart(2, "0")}s`;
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

/** Newest last, each command once, at most `max`. */
export function remember(history: readonly string[], command: string, max = 200): string[] {
  const text = command.trim() ? command : "";
  if (!text) return [...history];
  return [...history.filter((item) => item !== text), text].slice(-max);
}

/**
 * The next history entry from `at` in `step` (-1 older, 1 newer) that starts
 * with `prefix`; `at === history.length` is the draft. `undefined` when
 * there is none that way. O(h).
 */
export function browse(
  history: readonly string[],
  prefix: string,
  at: number,
  step: -1 | 1,
): { at: number; command: string } | undefined {
  for (let i = at + step; i >= 0 && i <= history.length; i += step) {
    if (i === history.length) return { at: i, command: prefix };
    const command = history[i];
    if (command?.startsWith(prefix)) return { at: i, command };
  }
  return undefined;
}
