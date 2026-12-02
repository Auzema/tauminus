// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type Entry, GROUPS, type GroupId } from "./catalog.ts";

export function groupLabel(id: GroupId): string {
  return GROUPS.find((g) => g.id === id)?.label ?? id;
}

/** Terms the empty result offers. */
export const SUGGESTIONS: readonly string[] = ["font", "theme", "density", "launch"];

/**
 * Entries whose label, description, keywords or group name contain every word
 * of `query`, case-insensitively, in catalog order. O(e * w) for e entries and
 * w words.
 */
export function searchEntries(entries: readonly Entry[], query: string): Entry[] {
  const words = query.toLowerCase().split(/\s+/u).filter(Boolean);
  if (words.length === 0) return [];
  return entries.filter((e) => {
    const hay =
      `${e.label} ${e.description} ${e.keywords ?? ""} ${groupLabel(e.group)}`.toLowerCase();
    return words.every((w) => hay.includes(w));
  });
}
