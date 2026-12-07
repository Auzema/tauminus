// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { AgentRowView } from "@/ipc/agents.ts";

import {
  AGENT_GROUPS,
  type AgentGroupId,
  AgentOrder,
  groupOf,
  groupRows,
  inputKindText,
  needsInputCount,
  statusWord,
} from "./agents-list.ts";

const BASE_KEY = { hostId: null, instance: "tmux:1:0" };

function row(runtimeId: string, patch: Partial<AgentRowView> = {}): AgentRowView {
  return {
    key: { ...BASE_KEY, runtimeId },
    cli: "claude-code",
    projectId: null,
    activity: "idle",
    inputKind: null,
    result: null,
    source: null,
    stale: false,
    changedMs: 0,
    attached: false,
    unseen: false,
    conversation: null,
    tracked: "test",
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
      ["unknown", "Unknown", "--tm-status-idle"],
    ]);
  });
});

describe("statusWord", () => {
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

describe("AgentOrder and groupRows", () => {
  it("keeps the order inside a group when a row is reported without a status change", () => {
    const order = new AgentOrder();
    const a = row("a", { activity: "working" });
    const b = row("b", { activity: "working" });
    const c = row("c", { activity: "working" });
    order.observe({ kind: "rows", rows: [a, b, c] });
    expect(groupRows([a, b, c], order).map((group) => ids(group.rows))).toEqual([["a", "b", "c"]]);

    const changed = { ...b, changedMs: 99, stale: true };
    order.observe({ kind: "row", row: changed });
    expect(groupRows([a, changed, c], order).map((group) => ids(group.rows))).toEqual([
      ["a", "b", "c"],
    ]);
  });

  it("hides empty groups and puts unseen rows first, then by first-seen order", () => {
    const order = new AgentOrder();
    const a = row("a");
    const b = row("b", { result: "completed", unseen: true });
    const c = row("c", { result: "completed" });
    const d = row("d", { activity: "unknown" });
    order.observe({ kind: "rows", rows: [a, b, c, d] });

    const groups = groupRows([d, c, b, a], order);
    expect(groups.map((group) => group.id)).toEqual(["completed", "idle", "unknown"]);
    expect(ids(groups[0]!.rows)).toEqual(["b", "c"]);
    expect(ids(groups[1]!.rows)).toEqual(["a"]);
    expect(ids(groups[2]!.rows)).toEqual(["d"]);
  });

  it("counts a row that is removed and comes back as new", () => {
    const order = new AgentOrder();
    const a = row("a");
    const b = row("b");
    order.observe({ kind: "rows", rows: [a, b] });
    order.observe({ kind: "removed", key: a.key });
    order.observe({ kind: "row", row: a });

    expect(groupRows([a, b], order).map((group) => ids(group.rows))).toEqual([["b", "a"]]);
  });

  it("shows no group when there are no rows", () => {
    expect(groupRows([], new AgentOrder())).toEqual([]);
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
