// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * How well `search` fits a command: 0 hides it. Every word typed must occur
 * in the label or its keywords. An exact label ranks first, then one that
 * starts with the search, then one that holds it whole. Letters in order
 * rank below any word match, so a keyword never pulls an unrelated command
 * above the one named.
 * O(w·n) for w words, or O(n) for the letters over a label and its keywords of n characters.
 */
export function matchCommand(value: string, search: string, keywords?: string[]): number {
  const words = search.toLowerCase().split(/\s+/u).filter(Boolean);
  if (words.length === 0) return 1;
  // An item may carry a unique id after a NUL so two of one name stay apart; it is not text to match.
  const label = value.split("\u0000")[0]?.toLowerCase() ?? "";
  const rest = (keywords ?? []).join(" ").toLowerCase();
  if (!words.every((word) => label.includes(word) || rest.includes(word))) {
    return fuzzy(label, words.join(""));
  }
  const whole = words.join(" ");
  if (label === whole) return 1;
  if (label.startsWith(whole)) return 0.8;
  if (label.includes(whole)) return 0.6;
  return words.every((word) => label.includes(word)) ? 0.4 : 0.2;
}

/**
 * The letters of `typed` in order inside `label`, as `nwtb` finds "new tab":
 * 0 when they are not, else under 0.2 so any word match ranks above it. A
 * letter that starts a word or follows the one before it counts more. O(n).
 */
function fuzzy(label: string, typed: string): number {
  let at = 0;
  let bonus = 0;
  let last = -2;
  for (const letter of typed) {
    const found = label.indexOf(letter, at);
    if (found < 0) return 0;
    const start = found === 0 || label[found - 1] === " ";
    if (start || found === last + 1) bonus += 1;
    last = found;
    at = found + 1;
  }
  return 0.1 * (0.5 + (0.5 * bonus) / typed.length);
}
