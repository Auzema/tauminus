// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

const PASTE_START = "\u001b[200~";
const PASTE_END = "\u001b[201~";

/** Longest OSC 52 base64 payload accepted before decode, in bytes (1 MiB). */
export const MAX_OSC52_PAYLOAD = 1024 * 1024;

/**
 * A bracketed paste with every ESC and CSI removed from inside it. Pasted
 * text that held `ESC [201~` would end the paste early, and the shell would
 * run what follows as typed keys. Applies to every terminal, guarded or not.
 */
export function defusePaste(data: string): string {
  if (!data.startsWith(PASTE_START) || !data.endsWith(PASTE_END)) return data;
  const inner = data.slice(PASTE_START.length, -PASTE_END.length);
  // Every ESC and CSI goes, not only whole markers: removing a marker once
  // would let `ESC [20 ESC[201~ 1~` close up into a new one.
  if (!inner.includes("\u001b") && !inner.includes("\u009b")) return data;
  return PASTE_START + inner.replaceAll("\u001b", "").replaceAll("\u009b", "") + PASTE_END;
}

/** The text of a bracketed paste, or undefined when `data` is not one. */
export function pastedText(data: string): string | undefined {
  return data.startsWith(PASTE_START) && data.endsWith(PASTE_END)
    ? data.slice(PASTE_START.length, -PASTE_END.length)
    : undefined;
}

/** `text` as a terminal sends a paste: bracketed when the shell asked for it. */
export function asPaste(text: string, bracketed: boolean): string {
  return bracketed ? PASTE_START + text + PASTE_END : text;
}

/**
 * Normalised text of a paste (bracketed or raw) with CRLF and CR collapsed to LF.
 */
export function pasteBody(data: string): string {
  const inner = pastedText(data) ?? data;
  return inner.replaceAll("\r\n", "\n").replaceAll("\r", "\n");
}

/**
 * Number of lines in a pasted chunk. A single trailing newline ends the last
 * line rather than adding an extra empty line; leading blank lines and extra
 * trailing newlines are counted because each newline submits a line to the
 * shell (for example `"\n\necho pasted\n"` counts as 3 lines).
 */
export function pasteLineCount(data: string): number {
  const body = pasteBody(data);
  if (body.length === 0) return 0;
  const trimmed = body.endsWith("\n") ? body.slice(0, -1) : body;
  if (trimmed.length === 0) return body.length;
  return trimmed.split("\n").length;
}

/**
 * Whether `data` is a multi-line paste (two or more lines) that should ask for
 * confirmation before sending when `terminal.paste` is `"ask"`. Single-key
 * Enters, single-line pastes, single-line escape sequences (such as Alt+Enter
 * or terminal replies) and IME compositions return false, while unbracketed
 * multi-line pastes starting with an escape character still return true.
 */
export function isMultiLinePaste(data: string): boolean {
  const bracketed = pastedText(data);
  if (bracketed !== undefined) {
    return pasteLineCount(bracketed) > 1;
  }
  if (data.length <= 1) return false;
  return pasteLineCount(data) > 1;
}

/** Parsed OSC 52 payload (`<selection>;<base64-or-?>`). */
export interface Osc52Sequence {
  readonly selection: string;
  readonly payload: string;
}

/**
 * Splits the body of an OSC 52 sequence (`<Pc>;<Pd>`). Returns undefined when
 * no `;` delimiter is present or the selection parameter holds control chars.
 */
export function parseOsc52(data: string): Osc52Sequence | undefined {
  const sep = data.indexOf(";");
  if (sep < 0) return undefined;
  const selection = data.slice(0, sep);
  // oxlint-disable-next-line no-control-regex -- reject control chars in OSC selection parameter
  if (/[\u0000-\u001f\u007f]/u.test(selection)) return undefined;
  return { selection, payload: data.slice(sep + 1) };
}

/** A pending multi-line paste waiting for the user to confirm its target. */
export interface PasteRequest {
  readonly text: string;
  readonly lines: number;
}
