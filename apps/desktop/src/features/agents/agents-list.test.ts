// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { fakeStartOrder } from "@/ipc/fake-agents.ts";
import type { AgentRowView } from "@/ipc/agents.ts";

import {
  AGENT_GROUPS,
  type AgentGroupId,
  cancelRefusal,
  groupOf,
  groupByHost,
  groupRows,
  inputCountLabel,
  inputKindText,
  isInProgress,
  needsInputCount,
  statusLabel,
  statusWord,
  waitingForInput,
} from "./agents-list.ts";

const BASE_KEY = { hostId: null, instance: "tmux:1:0" };

function row(runtimeId: string, patch: Partial<AgentRowView> = {}): AgentRowView {
  return {
    key: { ...BASE_KEY, runtimeId },
    cli: "claude-code",
    projectId: null,
    activity: "idle",
    inputKind: null,
    question: null,
    askedMs: null,
    result: null,
    source: null,
    stale: false,
    changedMs: 0,
    confirmedMs: 0,
    attached: false,
    unseen: false,
    resultSerial: "0",
    cancelReport: 0,
    conversation: null,
    tracked: "test",
    pane: null,
    startOrder: fakeStartOrder(0),
    ...patch,
  };
}

function ids(rows: readonly AgentRowView[]): string[] {
  return rows.map((each) => each.key.runtimeId);
}

const PAIRS: readonly [AgentRowView["activity"], AgentRowView["result"], AgentGroupId][] = [
  ["starting", null, "progress"],
  ["starting", "completed", "progress"],
  ["starting", "failed", "attention"],
  ["starting", "cancelled", "progress"],
  ["starting", "interrupted", "attention"],
  ["starting", "unconfirmed", "progress"],
  ["working", null, "progress"],
  ["working", "completed", "progress"],
  ["working", "failed", "attention"],
  ["working", "cancelled", "progress"],
  ["working", "interrupted", "attention"],
  ["working", "unconfirmed", "progress"],
  ["needsInput", null, "attention"],
  ["needsInput", "completed", "attention"],
  ["needsInput", "failed", "attention"],
  ["needsInput", "cancelled", "attention"],
  ["needsInput", "interrupted", "attention"],
  ["needsInput", "unconfirmed", "attention"],
  ["idle", null, "idle"],
  ["idle", "completed", "completed"],
  ["idle", "failed", "attention"],
  ["idle", "cancelled", "completed"],
  ["idle", "interrupted", "attention"],
  ["idle", "unconfirmed", "idle"],
  ["unknown", null, "unknown"],
  ["unknown", "completed", "unknown"],
  ["unknown", "failed", "attention"],
  ["unknown", "cancelled", "unknown"],
  ["unknown", "interrupted", "attention"],
  ["unknown", "unconfirmed", "unknown"],
];

it("classifies current and stale activities for cancellation and the attention panel", () => {
  for (const [activity, progress, waiting, freshRefusal, staleRefusal] of [
    ["starting", true, false, undefined, "stale"],
    ["working", true, false, undefined, "stale"],
    ["needsInput", false, true, undefined, "stale"],
    ["idle", false, false, "idle", "idle"],
    ["unknown", false, false, "unknown", "unknown"],
  ] as const) {
    expect(isInProgress({ activity })).toBe(progress);
    expect(waitingForInput({ activity })).toBe(waiting);
    expect(cancelRefusal({ activity, stale: false })).toBe(freshRefusal);
    expect(cancelRefusal({ activity, stale: true })).toBe(staleRefusal);
  }
});

describe("groupOf", () => {
  it("puts every activity and result pair in the first matching group", () => {
    for (const [activity, result, expected] of PAIRS) {
      expect(groupOf(row("x", { activity, result })), `${activity} with ${result}`).toBe(expected);
    }
  });

  it("never shows an Unknown row under Idle", () => {
    for (const [, result] of PAIRS.filter(([activity]) => activity === "unknown")) {
      expect(groupOf(row("x", { activity: "unknown", result }))).not.toBe("idle");
    }
  });
});

describe("AGENT_GROUPS", () => {
  it("lists the groups in order with their heading and colour token", () => {
    expect(AGENT_GROUPS.map((group) => [group.id, group.heading, group.colourToken])).toEqual([
      ["attention", "Need attention", "--tm-status-attention"],
      ["progress", "In progress", "--tm-status-progress"],
      ["completed", "Completed", "--tm-status-completed"],
      ["idle", "Idle", "--tm-status-idle"],
      ["unknown", "Unknown", "--tm-status-unknown"],
    ]);
  });
});

describe("statusWord", () => {
  it("explains an attention row whose process exited", () => {
    const ended = row("x", { activity: "unknown", result: "interrupted" });
    expect(groupOf(ended)).toBe("attention");
    expect(statusLabel(ended)).toBe("Unknown, last result Interrupted");
  });

  it("names the current activity", () => {
    expect(statusWord(row("x", { activity: "needsInput" }))).toBe("Needs input");
    expect(statusWord(row("x", { activity: "starting" }))).toBe("Starting");
    expect(statusWord(row("x", { activity: "working" }))).toBe("Working");
    expect(statusWord(row("x", { activity: "unknown" }))).toBe("Unknown");
    // A finished result of an earlier turn does not rename the current one.
    expect(statusWord(row("x", { activity: "working", result: "failed" }))).toBe("Working");
  });

  it("names an Idle row by its last result, or No result", () => {
    const words: readonly [AgentRowView["result"], string][] = [
      [null, "No result"],
      ["completed", "Completed"],
      ["failed", "Failed"],
      ["cancelled", "Cancelled"],
      ["interrupted", "Interrupted"],
      ["unconfirmed", "Unconfirmed"],
    ];
    for (const [result, expected] of words) {
      expect(statusWord(row("x", { result })), `${result}`).toBe(expected);
    }
  });
});

describe("inputKindText", () => {
  it("reads each Needs input kind, and nothing without one", () => {
    expect(inputKindText("permission")).toBe("permission");
    expect(inputKindText("question")).toBe("question");
    expect(inputKindText("signIn")).toBe("sign-in");
    expect(inputKindText(null)).toBeNull();
  });
});

describe("groupRows", () => {
  it("retains attention when cancellation is still pending", () => {
    for (const patch of [
      { activity: "needsInput" },
      { result: "interrupted" },
      { result: "failed" },
    ] as const)
      expect(groupOf({ ...row("a", patch), cancelling: true })).toBe("attention");
    expect(groupOf({ ...row("a"), cancelling: true })).toBe("progress");
  });

  it("regroups 15 sessions without changing identity or acknowledging unseen results", () => {
    const rows = [null, "web", "db"].flatMap((hostId) =>
      (["needsInput", "working", "idle", "idle", "unknown"] as const).map((activity, i) =>
        row(String(i), {
          activity,
          key: { ...BASE_KEY, hostId, runtimeId: String(i) },
          result: i === 2 ? "completed" : null,
          unseen: i === 2,
        }),
      ),
    );
    const before = groupRows(rows);
    const hosts = groupByHost(rows, () => "same label");
    expect(before.map((g) => g.rows.length)).toEqual([3, 3, 3, 3, 3]);
    expect(hosts.map((g) => g.rows.length)).toEqual([5, 5, 5]);
    expect(new Set(hosts.flatMap((g) => g.rows))).toEqual(new Set(rows));
    expect(hosts.every((g) => g.rows[0]?.unseen)).toBe(true);
    expect(groupRows(rows)).toEqual(before);
  });
  it("keeps the order inside a group when a row is reported without a status change", () => {
    const a = row("a", { activity: "working", startOrder: fakeStartOrder(1) });
    const b = row("b", { activity: "working", startOrder: fakeStartOrder(2) });
    const c = row("c", { activity: "working", startOrder: fakeStartOrder(3) });
    expect(groupRows([a, b, c]).map((group) => ids(group.rows))).toEqual([["a", "b", "c"]]);

    const changed = { ...b, changedMs: 99, stale: true };
    expect(groupRows([changed, c, a]).map((group) => ids(group.rows))).toEqual([["a", "b", "c"]]);
  });

  it("hides empty groups and puts unseen rows first, then the oldest start", () => {
    const a = row("a", { startOrder: fakeStartOrder(1) });
    const b = row("b", { result: "completed", unseen: true, startOrder: fakeStartOrder(4) });
    const c = row("c", { result: "completed", startOrder: fakeStartOrder(2) });
    const d = row("d", { activity: "unknown", startOrder: fakeStartOrder(3) });

    const groups = groupRows([d, c, b, a]);
    expect(groups.map((group) => group.id)).toEqual(["completed", "idle", "unknown"]);
    expect(ids(groups[0]!.rows)).toEqual(["b", "c"]);
    expect(ids(groups[1]!.rows)).toEqual(["a"]);
    expect(ids(groups[2]!.rows)).toEqual(["d"]);
  });

  it("sorts by the backend's start order, whatever order the rows arrive in", () => {
    // The newer session first, as a snapshot read from a map may list them.
    const newer = row("$9", { activity: "working", startOrder: fakeStartOrder(7) });
    const older = row("$2", { activity: "working", startOrder: fakeStartOrder(3) });
    expect(groupRows([newer, older]).map((group) => ids(group.rows))).toEqual([["$2", "$9"]]);
    expect(groupRows([older, newer]).map((group) => ids(group.rows))).toEqual([["$2", "$9"]]);
  });

  it("orders rows of an equal start order by their key, the same way every time", () => {
    const b = row("b", { startOrder: fakeStartOrder(5) });
    const a = row("a", { startOrder: fakeStartOrder(5) });
    expect(groupRows([b, a]).map((group) => ids(group.rows))).toEqual([["a", "b"]]);
    expect(groupRows([a, b]).map((group) => ids(group.rows))).toEqual([["a", "b"]]);
  });

  it("shows no group when there are no rows", () => {
    expect(groupRows([])).toEqual([]);
  });
});

describe("inputCountLabel", () => {
  it("agrees the verb with the count", () => {
    expect(inputCountLabel(0)).toBe("Nothing needs input");
    expect(inputCountLabel(1)).toBe("1 needs input");
    expect(inputCountLabel(2)).toBe("2 need input");
  });
});

describe("needsInputCount", () => {
  it("counts the sessions waiting for input", () => {
    const rows = [
      row("a", { activity: "needsInput" }),
      row("b", { activity: "needsInput", inputKind: "permission" }),
      row("c", { activity: "working" }),
      row("d"),
    ];
    expect(needsInputCount(rows)).toBe(2);
  });
});
