// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * How well `search` fits a command: 0 hides it. Every word typed must occur
 * in the label or its keywords. An exact label ranks first, then one that
 * starts with the search, then one that holds it whole. cmdk's own fuzzy
 * match let a keyword pull an unrelated command above the one named.
 * O(w·n) for w words over a label and its keywords of n characters.
 */
export function matchCommand(value: string, search: string, keywords?: string[]): number {
  const words = search.toLowerCase().split(/\s+/u).filter(Boolean);
  if (words.length === 0) return 1;
  const label = value.toLowerCase();
  const rest = (keywords ?? []).join(" ").toLowerCase();
  if (!words.every((word) => label.includes(word) || rest.includes(word))) return 0;
  const whole = words.join(" ");
  if (label === whole) return 1;
  if (label.startsWith(whole)) return 0.8;
  if (label.includes(whole)) return 0.6;
  return words.every((word) => label.includes(word)) ? 0.4 : 0.2;
}
