// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/** Characters of a confirmation shown before the rest is summarized. */
export const MAX_SHOWN = 4000;

/** Characters of a transfer route component shown before the rest is summarized. */
export const MAX_ROUTE_SHOWN = 8192;

function boundedMap(
  text: string,
  limit: number,
  mapChar: (char: string, index: number) => string,
): string {
  let shown = "";
  let count = 0;
  let units = 0;
  for (const char of text) {
    if (count >= limit) break;
    count += 1;
    shown += mapChar(char, units);
    units += char.length;
  }
  // Counted in UTF-16 units past here: exact for most text, a little high
  // for emoji, and never short.
  const rest = text.length - units;
  return rest > 0 ? `${shown}… ${rest} more characters` : shown;
}

/**
 * Text to confirm, with nothing hidden: controls other than newline and tab
 * appear as `^X` or `<U+XXXX>`, and so do bidirectional controls, which
 * could make a command read differently than it runs (CVE-2021-42574).
 * Past `limit` characters, `MAX_SHOWN` unless given, the rest is counted,
 * not read: a 1 MiB paste costs as much as 4000 characters. The prod
 * guard's question passes no limit, since it shows every line it would
 * run. O(min(n, limit)).
 */
export function visibleText(text: string, limit = MAX_SHOWN): string {
  return boundedMap(text, limit, (char) => visible(char));
}

/** Display a complete transfer route component. Reserve the escape introducers
 * and route separators so literal path text cannot impersonate their output. */
export function visibleRouteText(text: string, limit = MAX_ROUTE_SHOWN): string {
  return boundedMap(text, limit, (char, index) => {
    // Browsers collapse runs and trim edges when computing accessible names.
    const ambiguousSpace =
      char === " "
        ? index === 0 ||
          index === text.length - 1 ||
          text[index - 1] === " " ||
          text[index + 1] === " "
        : /\p{Zs}/u.test(char);
    if (
      ambiguousSpace ||
      char === "^" ||
      char === "→" ||
      text.startsWith("<U+", index) ||
      text.startsWith(": ", index)
    ) {
      return codePointLabel(char.codePointAt(0)!);
    }
    if (char === "\n" || char === "\t") {
      return char === "\n" ? "^J" : "^I";
    }
    return visible(char);
  });
}

function codePointLabel(code: number): string {
  return `<U+${code.toString(16).toUpperCase().padStart(4, "0")}>`;
}

function visible(char: string): string {
  const code = char.codePointAt(0) ?? 0;
  if (char === "\n" || char === "\t") return char;
  if (code < 0x20) return `^${String.fromCodePoint(code + 0x40)}`;
  if (code === 0x7f) return "^?";
  return isHiddenCodePoint(code) || /\p{Cf}/u.test(char) ? codePointLabel(code) : char;
}

/**
 * C1 controls, bidirectional controls, and characters that render as
 * nothing: zero-width and format characters, fillers, variation selectors,
 * and tags.
 */
export function isHiddenCodePoint(code: number): boolean {
  return (
    (code >= 0x80 && code <= 0x9f) ||
    code === 0xad ||
    code === 0x34f ||
    code === 0x61c ||
    code === 0x115f ||
    code === 0x1160 ||
    code === 0x180e ||
    (code >= 0x200b && code <= 0x200f) ||
    (code >= 0x2028 && code <= 0x202e) ||
    (code >= 0x2060 && code <= 0x2069) ||
    code === 0x3164 ||
    (code >= 0xfe00 && code <= 0xfe0f) ||
    code === 0xfeff ||
    (code >= 0xfff9 && code <= 0xfffb) ||
    (code >= 0xe0000 && code <= 0xe007f)
  );
}
