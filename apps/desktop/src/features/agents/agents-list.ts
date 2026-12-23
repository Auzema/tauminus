// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Agents list model: the fixed groups of spec 9.2, the words a row's
// status icon carries, and the order inside a group. Pure, with no UI, so
// the sidebar, the rail flyout and the mobile view share it.

import { type AgentRowView, agentKeyId } from "@/ipc/agents.ts";

/** The groups of the Agents list, in the order they show (spec 9.2-R2). */
export type AgentGroupId = "attention" | "progress" | "completed" | "idle" | "unknown";

/** One group's heading and the colour token its heading uses (9.2-R3). */
interface AgentGroup {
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
  { id: "unknown", heading: "Unknown", colourToken: "--tm-status-unknown" },
];

/** A backend row with the requesting device's pending cancel, when present. */
export type ListedAgent = AgentRowView & { readonly cancelling?: true };
type Status = Pick<ListedAgent, "activity" | "result" | "cancelling">;

type Result = AgentRowView["result"];
type ActivityRow = Pick<AgentRowView, "activity">;

/** The group implied by activity alone, before results and the local pending cancel. */
function activityGroup(activity: AgentRowView["activity"]): Exclude<AgentGroupId, "completed"> {
  switch (activity) {
    case "starting":
    case "working":
      return "progress";
    case "needsInput":
      return "attention";
    case "idle":
    case "unknown":
      return activity;
    default: {
      const unreachable: never = activity;
      return unreachable;
    }
  }
}

export function isInProgress(row: ActivityRow): boolean {
  return activityGroup(row.activity) === "progress";
}

/** Matches AgentState::can_cancel while retaining the reason the UI displays. */
export function cancelRefusal(
  row: Pick<AgentRowView, "activity" | "stale">,
): "unknown" | "idle" | "stale" | undefined {
  switch (row.activity) {
    case "starting":
    case "working":
    case "needsInput":
      return row.stale ? "stale" : undefined;
    case "idle":
    case "unknown":
      return row.activity;
    default: {
      const unreachable: never = row.activity;
      return unreachable;
    }
  }
}

/** Every exact word a row's status icon can carry (9.2-R5). */
export type StatusWord =
  | "Needs input"
  | "Starting"
  | "Working"
  | "Cancelling…"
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
export function groupOf(row: Status): AgentGroupId {
  const { result } = row;
  if (row.activity === "needsInput" || result === "failed" || result === "interrupted")
    return "attention";
  if (row.cancelling) return "progress";
  const group = activityGroup(row.activity);
  if (group === "idle" && (result === "completed" || result === "cancelled")) return "completed";
  return group;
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
 * result, or "No result" when there is none. A pending cancel takes precedence.
 */
export function statusWord(row: Status): StatusWord {
  if (row.cancelling) return "Cancelling…";
  if (row.activity === "idle") {
    return row.result === null ? "No result" : IDLE_WORD[row.result];
  }
  return ACTIVITY_WORD[row.activity];
}

/** The exact activity and last result for the row's tooltip and accessible name. */
export function statusLabel(
  row: Pick<ListedAgent, "activity" | "result" | "inputKind" | "cancelling">,
): string {
  const word = statusWord(row);
  if (row.cancelling) return word;
  const input = waitingForInput(row) ? inputKindText(row.inputKind) : null;
  const activity = input === null ? word : `${word}: ${input}`;
  return row.activity !== "idle" && row.result !== null
    ? `${activity}, last result ${IDLE_WORD[row.result]}`
    : activity;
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
  // The other ids the local PTY recognizes (ADR 0051), as its tab mark names them.
  hermes: "Hermes",
  omp: "oh-my-pi",
  pi: "Pi",
  cursor: "Cursor",
};

/** The readable name of the CLI `cli` runs, or the raw id when it is not known. */
export function cliName(cli: string | null): string {
  if (cli === null) return "Agent";
  return CLI_NAME[cli] ?? cli;
}

/** One non-empty group with its rows, sorted by {@link groupRows}. */
export interface AgentGroupRows extends AgentGroup {
  readonly rows: ListedAgent[];
}

/**
 * Unseen first, then the oldest start: the backend's `startOrder`, which it
 * gives a session once and never changes, so the order holds whatever order
 * a snapshot lists the rows in (9.2-R8). Rows of an equal order (the backend
 * can report the same creation order on different hosts) fall back to their key. O(1).
 */
function compareRows(a: AgentRowView, b: AgentRowView): number {
  if (a.unseen !== b.unseen) return a.unseen ? -1 : 1;
  if (a.startOrder !== b.startOrder) return a.startOrder < b.startOrder ? -1 : 1;
  const keyA = agentKeyId(a.key);
  const keyB = agentKeyId(b.key);
  return keyA < keyB ? -1 : keyA > keyB ? 1 : 0;
}

/**
 * The non-empty groups in fixed order, each row sorted unseen first and
 * then by oldest start (9.2-R8). A row reported again without a change of
 * group or unseen mark keeps its place. O(n log n) for n rows.
 */
export function groupRows(rows: readonly ListedAgent[]): AgentGroupRows[] {
  const byGroup: Record<AgentGroupId, ListedAgent[]> = {
    attention: [],
    progress: [],
    completed: [],
    idle: [],
    unknown: [],
  };
  for (const row of rows.toSorted(compareRows)) byGroup[groupOf(row)].push(row);
  return AGENT_GROUPS.flatMap((group) => {
    const members = byGroup[group.id];
    return members.length === 0 ? [] : [{ ...group, rows: members }];
  });
}

/** Host identity survives a rename. Unseen changes reorder rows only inside their host. */
export function groupByHost(rows: readonly ListedAgent[], label: (host: string | null) => string) {
  const hosts = new Map<string | null, ListedAgent[]>();
  for (const row of rows) {
    const id = row.key.hostId;
    const members = hosts.get(id);
    if (members) members.push(row);
    else hosts.set(id, [row]);
  }
  return Array.from(hosts, ([host, members]) => ({
    id: host === null ? "local" : "host-" + encodeURIComponent(host),
    heading: label(host),
    colourToken: "--tm-muted",
    rows: members.toSorted(compareRows),
  }));
}

/** Only sessions whose current status is Needs input enter the shared count and list. */
export function waitingForInput(row: ActivityRow): boolean {
  return activityGroup(row.activity) === "attention";
}

/** The host gave the text its own time; otherwise use the status transition. */
export function questionTime(row: ListedAgent): number | null {
  const time = row.askedMs ?? row.changedMs;
  // Date has a narrower range than a host's integer millisecond counter.
  return time !== null && Number.isFinite(new Date(time).getTime()) ? time : null;
}

/** Missing times sort last. Equal times retain their order in the snapshot. */
export function inputRows(rows: readonly ListedAgent[]): ListedAgent[] {
  return rows
    .filter(waitingForInput)
    .toSorted((a, b) => (questionTime(a) ?? Infinity) - (questionTime(b) ?? Infinity));
}

/** The Needs input count in words, the same wherever it is shown or read out. */
export function inputCountLabel(count: number): string {
  if (count === 0) return "Nothing needs input";
  return `${count} ${count === 1 ? "needs" : "need"} input`;
}

/** The number the rail badge shows: sessions waiting for input (7.4-R6). O(n). */
export function needsInputCount(rows: readonly ListedAgent[]): number {
  return rows.filter(waitingForInput).length;
}
