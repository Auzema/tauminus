// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Agents list model: the fixed groups of spec 9.2, the words a row's
// status icon carries, and the order inside a group. Pure, with no UI, so
// the sidebar, the rail flyout and the mobile view share it.

import { type AgentListEventView, type AgentRowView, agentKeyId } from "@/ipc/agents.ts";

/** The groups of the Agents list, in the order they show (spec 9.2-R2). */
export type AgentGroupId = "attention" | "progress" | "completed" | "idle" | "unknown";

/** One group's heading and the colour token its heading uses (9.2-R3). */
export interface AgentGroup {
  readonly id: AgentGroupId;
  readonly heading: string;
  /** A design token name; the view resolves it, so no colour is chosen here. */
  readonly colourToken: string;
}

/**
 * Every group, in the order they show. A session sits in the first one it
 * matches (9.2-R2); empty groups are hidden by {@link groupRows}.
 */
export const AGENT_GROUPS: readonly AgentGroup[] = [
  { id: "attention", heading: "Need attention", colourToken: "--tm-status-attention" },
  { id: "progress", heading: "In progress", colourToken: "--tm-status-progress" },
  { id: "completed", heading: "Completed", colourToken: "--tm-status-completed" },
  { id: "idle", heading: "Idle", colourToken: "--tm-status-idle" },
  { id: "unknown", heading: "Unknown", colourToken: "--tm-status-idle" },
];

type Result = AgentRowView["result"];

/** Every exact word a row's status icon can carry (9.2-R5). */
export type StatusWord =
  | "Needs input"
  | "Starting"
  | "Working"
  | "Unknown"
  | "Completed"
  | "Failed"
  | "Cancelled"
  | "Interrupted"
  | "Unconfirmed"
  | "No result";

/**
 * The group `row` shows in: the first of {@link AGENT_GROUPS} it matches.
 * Needs input, or a last result of Failed or Interrupted, comes first;
 * then Starting or Working; then an Idle row by its result. Unknown never
 * falls under Idle. O(1).
 */
export function groupOf(row: Pick<AgentRowView, "activity" | "result">): AgentGroupId {
  const { activity, result } = row;
  if (activity === "needsInput" || result === "failed" || result === "interrupted") {
    return "attention";
  }
  if (activity === "starting" || activity === "working") return "progress";
  if (activity === "unknown") return "unknown";
  if (result === "completed" || result === "cancelled") return "completed";
  return "idle";
}

/** The exact word a row shows for its current activity (9.2-R5). */
const ACTIVITY_WORD: Record<Exclude<AgentRowView["activity"], "idle">, StatusWord> = {
  needsInput: "Needs input",
  starting: "Starting",
  working: "Working",
  unknown: "Unknown",
};

/** The exact word an Idle row shows for its last result (9.2-R5). */
const IDLE_WORD: Record<NonNullable<Result>, StatusWord> = {
  completed: "Completed",
  failed: "Failed",
  cancelled: "Cancelled",
  interrupted: "Interrupted",
  unconfirmed: "Unconfirmed",
};

/**
 * The exact status word of `row`, for its icon's accessible name and
 * tooltip (9.2-R5). The current activity wins; an Idle row shows its last
 * result, or "No result" when there is none. There is no Cancelling…
 * activity in the backend yet, so this never says it.
 */
export function statusWord(row: Pick<AgentRowView, "activity" | "result">): StatusWord {
  if (row.activity === "idle") {
    return row.result === null ? "No result" : IDLE_WORD[row.result];
  }
  return ACTIVITY_WORD[row.activity];
}

const INPUT_KIND_TEXT: Record<NonNullable<AgentRowView["inputKind"]>, string> = {
  permission: "permission",
  question: "question",
  signIn: "sign-in",
};

/** The readable form of a Needs input kind, or `null` without one (9.2-R6). */
export function inputKindText(kind: AgentRowView["inputKind"]): string | null {
  return kind === null ? null : INPUT_KIND_TEXT[kind];
}

/** The readable name of an agent CLI, as the launcher lists it; "Agent" when none. */
const CLI_NAME: Record<string, string> = {
  "claude-code": "Claude Code",
  codex: "Codex",
  opencode: "OpenCode",
  "gemini-cli": "Gemini CLI",
  custom: "Custom",
};

/** The readable name of the CLI `cli` runs, or the raw id when it is not known. */
export function cliName(cli: string | null): string {
  if (cli === null) return "Agent";
  return CLI_NAME[cli] ?? cli;
}

/**
 * The order rows were first seen in. This stands in for the start time
 * until the backend reports one: sequence numbers rise as rows appear, a
 * row seen again keeps its number, and a row that is removed and comes
 * back counts as new. O(1) per event, O(r) for the r rows of a snapshot.
 */
export class AgentOrder {
  readonly #seen = new Map<string, number>();
  #next = 0;

  /** Takes `event` into account, forgetting rows a snapshot no longer holds. */
  observe(event: AgentListEventView): void {
    if (event.kind === "rows") {
      const present = new Set(event.rows.map((row) => agentKeyId(row.key)));
      for (const key of this.#seen.keys()) {
        if (!present.has(key)) this.#seen.delete(key);
      }
      for (const row of event.rows) this.#sequence(agentKeyId(row.key));
    } else if (event.kind === "removed") {
      this.#seen.delete(agentKeyId(event.key));
    } else {
      this.#sequence(agentKeyId(event.row.key));
    }
  }

  /**
   * `row`'s first-seen number, which stands in for its start time. A row
   * no event has mentioned yet counts as first seen now. O(1).
   */
  sequenceOf(row: Pick<AgentRowView, "key">): number {
    return this.#sequence(agentKeyId(row.key));
  }

  #sequence(id: string): number {
    const known = this.#seen.get(id);
    if (known !== undefined) return known;
    this.#next += 1;
    this.#seen.set(id, this.#next);
    return this.#next;
  }
}

/** One non-empty group with its rows, sorted by {@link groupRows}. */
export interface AgentGroupRows extends AgentGroup {
  readonly rows: AgentRowView[];
}

/**
 * The non-empty groups in fixed order, each row sorted unseen first and
 * then by first-seen order (9.2-R8). Stable: a row reported again without
 * a status change keeps its place. O(n log n) for n rows.
 */
export function groupRows(rows: readonly AgentRowView[], order: AgentOrder): AgentGroupRows[] {
  const byGroup: Record<AgentGroupId, AgentRowView[]> = {
    attention: [],
    progress: [],
    completed: [],
    idle: [],
    unknown: [],
  };
  const keyed = rows.map((row) => ({ row, sequence: order.sequenceOf(row) }));
  keyed.sort((a, b) => Number(b.row.unseen) - Number(a.row.unseen) || a.sequence - b.sequence);
  for (const { row } of keyed) byGroup[groupOf(row)].push(row);
  return AGENT_GROUPS.flatMap((group) => {
    const members = byGroup[group.id];
    return members.length === 0 ? [] : [{ ...group, rows: members }];
  });
}

/** The number the rail badge shows: sessions waiting for input (7.4-R6). O(n). */
export function needsInputCount(rows: readonly AgentRowView[]): number {
  return rows.filter((row) => row.activity === "needsInput").length;
}
