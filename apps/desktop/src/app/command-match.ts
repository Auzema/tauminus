// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Command, CommandGroup } from "./commands.ts";

const GROUP_ORDER: readonly CommandGroup[] = [
  "Navigate",
  "Terminal & agents",
  "Project & sessions",
  "Host tools",
  "Settings",
];

interface RankedCommand {
  command: Command;
  score: number;
  reason: string | undefined;
}

interface Section {
  group: CommandGroup | "Recent";
  rows: RankedCommand[];
}

function searchText(text: string): string {
  return text.normalize("NFD").replace(/\p{M}/gu, "").trim().replace(/\s+/gu, " ").toLowerCase();
}

type Searchable = Pick<Command, "label" | "keywords" | "target">;

function indexText(label: string, keywords: readonly string[], target: string) {
  const normalized = searchText(label);
  return {
    label,
    keywords: [...keywords],
    target,
    normalized,
    words: normalized.split(/[\s:/()-]+/u),
    terms: keywords.map((keyword) => ` ${searchText(keyword)} `),
    destination: searchText(target),
  };
}

const index = new WeakMap<Searchable, ReturnType<typeof indexText>>();

// Commands can expose live labels. Cache only text that still matches its source.
function indexed(command: Searchable) {
  const { label, keywords, target = "" } = command;
  const cached = index.get(command);
  if (
    cached?.label === label &&
    cached.target === target &&
    cached.keywords.length === keywords.length &&
    keywords.every((keyword, i) => keyword === cached.keywords[i])
  )
    return cached;
  const entry = indexText(label, keywords, target);
  index.set(command, entry);
  return entry;
}

/** Scores against a normalized query. Zero means no match. */
export function scoreCommand(command: Searchable, query: string): number {
  const {
    normalized: label,
    words: labelWords,
    terms: keywords,
    destination: target,
  } = indexed(command);
  if (label.startsWith(query)) return 100;
  if (labelWords.some((word) => word.startsWith(query))) return 60;

  if (keywords.some((keyword) => keyword.includes(` ${query} `))) return 50;
  if (label.includes(query)) return 40;
  if (keywords.some((keyword) => keyword.includes(` ${query}`))) return 30;
  if (target.includes(query)) return 20;
  if (keywords.some((keyword) => keyword.includes(query))) return 10;

  const words = query.split(/[\s()]+/u).filter(Boolean);
  return words.length > 1 &&
    words.every(
      (word) =>
        word.length >= 2 &&
        (label.includes(word) ||
          target.includes(word) ||
          keywords.some((keyword) => keyword.includes(word))),
    )
    ? 10
    : 0;
}

export function groupCommands(
  commands: readonly Command[],
  search: string,
  recent: readonly string[],
): Section[] {
  const query = searchText(search);
  const byScore = new Map<number, RankedCommand[]>();
  const byId = new Map<string, RankedCommand>();
  const byGroup = new Map(GROUP_ORDER.map((group) => [group, [] as RankedCommand[]]));

  for (const command of commands) {
    if (!query && command.id === "updates.auto") continue;
    const match = query ? scoreCommand(command, query) : 1;
    if (match === 0) continue;
    const reason = command.available?.();
    const score = match - (query && reason !== undefined ? 15 : 0);
    const row = { command, reason, score };
    if (query) {
      const bucket = byScore.get(score);
      if (bucket) bucket.push(row);
      else byScore.set(score, [row]);
    } else {
      byGroup.get(command.group)?.push(row);
      if (reason === undefined) byId.set(command.id, row);
    }
  }

  // Only distinct scores are sorted. Their count is bounded by the score ladder.
  for (const score of [...byScore.keys()].toSorted((a, b) => b - a)) {
    for (const row of byScore.get(score) ?? []) byGroup.get(row.command.group)?.push(row);
  }
  const groups: Section[] = [...byGroup]
    .filter(([, rows]) => rows.length > 0)
    .map(([group, rows]) => ({ group, rows }));
  if (query) return groups.toSorted((a, b) => (b.rows[0]?.score ?? 0) - (a.rows[0]?.score ?? 0));

  const rows = recent.flatMap((id) => byId.get(id) ?? []);
  if (rows.length > 0) groups.unshift({ group: "Recent", rows });
  return groups;
}
