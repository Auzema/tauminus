// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** One row of the screen, as xterm.js's `IBufferLine` provides it. */
export interface ScreenLine {
  readonly isWrapped: boolean;
  translateToString(trimRight?: boolean, startColumn?: number, endColumn?: number): string;
}

/** The active buffer, as xterm.js's `IBuffer` provides it. */
export interface Screen {
  readonly type: "normal" | "alternate";
  readonly cursorX: number;
  readonly cursorY: number;
  readonly baseY: number;
  /** Rows in the buffer, scrollback included. */
  readonly length: number;
  getLine(y: number): ScreenLine | undefined;
}

/** A row that follows scrolling, as xterm.js's `IMarker`; -1 once trimmed. */
export interface Marker {
  readonly line: number;
  dispose(): void;
}

/**
 * Keys that make a shell run the line: Enter, keypad Enter, Ctrl+J,
 * Alt+Enter, and bash's Ctrl+O (operate-and-get-next).
 */
export const SUBMIT = new Set(["\r", "\u001bOM", "\n", "\u001b\r", "\u000f"]);

/**
 * A prompt for a secret: the keys typed after it never echo, or echo as
 * `*` (sudo's pwfeedback), and they are not a command. What follows the
 * keyword may hold `:` itself, as git's `Password for 'https://…': ` does,
 * and a hint in parentheses may follow, as sudo-rs's does. A keyword right
 * after `/` or `\` is a path, as in a shell prompt `~/k8s/secrets> ` or
 * `PS C:\tokens> `, not a question. The backend refuses automatic input
 * with the same rule (`tauminus_domain::secret_prompt`); both are tested on
 * `crates/tauminus-domain/tests/secret_prompt/lines.txt`.
 */
export const SECRET_PROMPT =
  /(?:(?<![/\\])\b(?:password|passphrase|pass phrase|passcode|passwort|pin|token|secret|otp|one-time code|verification code|authenticator code|mfa code|2fa code|unseal key|api key|access key|secret key|private key|credential)s?\b|mot de passe|contraseña|senha|mật khẩu|パスワード|密码).{0,120}[:>?](?:\s*\([^)]{0,80}\))?[\s*•●]*$/iu;
/**
 * sudo's prompt and its translations, and OpenSSH's two: the prompts that
 * say whose login they ask for, the only ones the vault fills. The
 * backend decides with the same rules and checks the user and machine
 * against the session's login (`tauminus_domain::password_prompt`); this
 * keeps the pane from asking about every line. A bare `Password:` says
 * nothing of whose password it wants, so it gets nothing.
 */
const SUDO_PROMPT =
  /^\[sudo\] (?:password|passwort|kennwort|mot de passe|contraseña|senha|mật khẩu|パスワード|密码) ?(?:for|für|de|para|pour|cho|の|，)? ?[A-Za-z0-9._][A-Za-z0-9._-]*\s?[:：]\s*$/iu;
const SSH_PROMPT =
  /^(?:[A-Za-z0-9._][A-Za-z0-9._-]*@[A-Za-z0-9.\-:[\]%]+'s password|\([A-Za-z0-9._][A-Za-z0-9._-]*@[A-Za-z0-9.\-:[\]%]+\) password)\s?:\s*$/iu;

/**
 * How the last row of every line `SECRET_PROMPT` takes ends: as the prompt
 * does, or with nothing but `*` echoes that wrapped past the prompt's row.
 */
const PROMPT_END = /(?:[:>?)]|^)[\s*•●]*$/u;

/** Whether `line`, the end of the cursor's line, asks for a login password. */
export function isPasswordPrompt(line: string): boolean {
  const text = line.trimStart();
  return SUDO_PROMPT.test(text) || SSH_PROMPT.test(text);
}

/** Whether the cursor's line asks for a secret, whose keys are not a command. */
export function atSecretPrompt(screen: Screen): boolean {
  // The pattern ends the line and spans at most about 140 characters, so
  // the tail decides it, however long the wrapped line.
  return SECRET_PROMPT.test(readLine(screen, undefined).whole.slice(-256));
}

/**
 * Whether the line that ends on the row above the cursor asked for a
 * secret. Read on a line feed, it is the line the feed just left: a prompt
 * answered by keys typed ahead of it can be drawn and left in one chunk of
 * output, and the cursor's line then shows only what came after. O(r·c)
 * for the r ≤ `MAX_ROWS` rows of that line.
 */
export function leftSecretPrompt(screen: Screen): boolean {
  const row = screen.baseY + screen.cursorY - 1;
  if (row < 0) return false;
  // Called on every line feed while keys are held, in floods too: a row
  // that cannot end a prompt is let go before its line is read whole.
  if (!PROMPT_END.test(screen.getLine(row)?.translateToString(true) ?? "")) return false;
  // The line as the feed left it: the rows below it are not part of it.
  return atSecretPrompt({
    type: screen.type,
    cursorX: 0,
    cursorY: screen.cursorY - 1,
    baseY: screen.baseY,
    length: row + 1,
    getLine: (y) => (y <= row ? screen.getLine(y) : undefined),
  });
}

/** Most rows read for one line. */
const MAX_ROWS = 512;

/**
 * The cursor's line, unwrapped: from `anchor` when it lies on that line and
 * before the cursor (`anchored`), and whole (`whole`). `below` runs from the
 * same start through the rows with text right after the line, one line per
 * unwrapped line: a recalled multi-line command shows there.
 * O(r·c) for r ≤ `MAX_ROWS` rows of c columns.
 */
export function readLine(
  screen: Screen,
  anchor: { line: number; x: number } | undefined,
): { anchored: string; whole: string; below: string } {
  const row = screen.baseY + screen.cursorY;
  let start = row;
  while (start > 0 && row - start < MAX_ROWS && screen.getLine(start)?.isWrapped) start -= 1;
  let end = row;
  while (end - start < MAX_ROWS && screen.getLine(end + 1)?.isWrapped) end += 1;
  let last = end;
  while (
    last + 1 < screen.length &&
    last - start < MAX_ROWS &&
    (screen.getLine(last + 1)?.translateToString(true) ?? "") !== ""
  ) {
    last += 1;
  }
  const read = (fromRow: number, fromX: number, toRow: number) => {
    let text = "";
    for (let y = fromRow; y <= toRow; y += 1) {
      const line = screen.getLine(y);
      if (!line) continue;
      if (y > fromRow && !line.isWrapped) text = `${text.trimEnd()}\n`;
      // Wrapped rows keep their trailing spaces: the text runs on.
      const next = screen.getLine(y + 1);
      text += line.translateToString(!next?.isWrapped, y === fromRow ? fromX : 0);
    }
    return text.trimEnd();
  };
  const whole = read(start, 0, end);
  const usable =
    anchor !== undefined &&
    anchor.line >= start &&
    anchor.line <= end &&
    (anchor.line < row || (anchor.line === row && anchor.x <= screen.cursorX));
  const from = usable ? { row: anchor.line, x: anchor.x } : { row: start, x: 0 };
  return {
    anchored: usable ? read(anchor.line, anchor.x, end) : whole,
    whole,
    // Full-screen programs fill the rows below with their own text.
    below: last > end && screen.type === "normal" ? read(from.row, from.x, last) : "",
  };
}

/** Endings of common prompts: `# ` for root, `$ `, `% ` for zsh, `> `. */
const PROMPT_ENDS = ["# ", "$ ", "% ", "> "];
/** Most prompt endings read on one line. */
const MAX_PROMPT_ENDS = 4;

/**
 * What follows each prompt-like ending on the line, for when the start of
 * typing is lost: read whole, `/ # rm -rf /srv` is a comment and
 * `prod> rm -rf /srv` a redirect, while the shell runs `rm -rf /srv`.
 */
export function afterPrompts(line: string): string[] {
  const found: string[] = [];
  // From the right: the prompt's own ending is the last one before the
  // command, however many come earlier.
  for (let at = line.length - 1; at >= 0 && found.length < MAX_PROMPT_ENDS; at -= 1) {
    const end = PROMPT_ENDS.find((p) => line.startsWith(p, at));
    if (end) found.push(line.slice(at + end.length));
  }
  return found;
}
