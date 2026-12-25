// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { ObservedAgentChangeView, ObservedAgentView } from "./bindings.ts";
import { OBSERVED_AGENT_FIXTURES } from "./observed-agent-fixtures.ts";

/** The only keys an observed row may carry (ADR 0051), as `OBSERVED_AGENT_FIELDS` in Rust. */
const FIELDS = [
  "activity",
  "cliId",
  "generation",
  "inputKind",
  "observationId",
  "result",
  "revision",
  "sessionId",
  "source",
  "stale",
];

const fixture = (name: string) => {
  const found = OBSERVED_AGENT_FIXTURES.find((f) => f.name === name);
  if (!found) throw new Error(`no fixture ${name}`);
  return found;
};

const byId = (a: ObservedAgentView, b: ObservedAgentView) =>
  a.observationId.localeCompare(b.observationId);

const rowsOf = (changes: readonly ObservedAgentChangeView[]) =>
  changes.flatMap((change) => (change.kind === "upsert" ? [change.row] : []));

/**
 * Replays a stream from an empty snapshot by the contract's rules: drop a
 * change at or below the watermark, apply the next, stop at a hole.
 */
function replay(changes: readonly ObservedAgentChangeView[]) {
  let watermark = 0;
  const rows = new Map<string, ObservedAgentView>();
  const badges = new Map<string, string>();
  for (const change of changes) {
    if (change.seq <= watermark) continue;
    if (change.seq !== watermark + 1) throw new Error(`hole before ${change.seq}`);
    watermark = change.seq;
    if (change.kind === "upsert") {
      const old = rows.get(change.row.observationId);
      if (!old || old.revision < change.row.revision)
        rows.set(change.row.observationId, change.row);
    } else if (change.kind === "removed") {
      rows.delete(change.observationId);
    } else if (change.cliId === null) {
      badges.delete(change.sessionId);
    } else {
      badges.set(change.sessionId, change.cliId);
    }
  }
  return {
    watermark,
    rows: [...rows.values()],
    badges: [...badges].map(([sessionId, cliId]) => ({ sessionId, cliId })),
  };
}

describe("observed agent fixtures (#1044)", () => {
  it("cover replacement, stale state, managed takeover, reconnect and a badge", () => {
    expect(OBSERVED_AGENT_FIXTURES.map((f) => f.name)).toEqual([
      "replacement",
      "stale",
      "managed-takeover",
      "reconnect",
      "badge",
    ]);
  });

  it("serialize only the allowed fields, with no process detail", () => {
    for (const f of OBSERVED_AGENT_FIXTURES) {
      for (const row of [...rowsOf(f.changes), ...f.end.rows]) {
        expect(Object.keys(row).toSorted()).toEqual(FIELDS);
        expect(row.observationId).toMatch(/^o\d+$/);
        expect(row.cliId).toMatch(/^[a-z][a-z0-9]*(-[a-z0-9]+)*$/);
        expect(row.sessionId).toMatch(/^[0-9a-f]{32}$/);
        expect(Number.isSafeInteger(row.generation)).toBe(true);
        expect(Number.isSafeInteger(row.revision)).toBe(true);
      }
      // No string anywhere in a stream looks like a path, a command line or text.
      const strings = JSON.stringify(f).match(/"(?:[^"\\]|\\.)*"/g) ?? [];
      for (const s of strings) expect(s).not.toMatch(/[\s/\\=]/);
    }
  });

  it.each(OBSERVED_AGENT_FIXTURES.map((f) => [f.name, f] as const))(
    "%s replays from an empty snapshot to its end",
    (_name, f) => {
      const replayed = replay(f.changes);
      expect(replayed.watermark).toBe(f.end.watermark);
      expect(replayed.rows.toSorted(byId)).toEqual(f.end.rows.toSorted(byId));
      expect(replayed.badges).toEqual(f.end.badges);
    },
  );

  it("show a badge with no run and no observation, and drop it for a verified run", () => {
    const { changes, end } = fixture("badge");
    expect(changes.map((c) => c.kind)).toEqual(["badge", "badge", "upsert", "removed", "badge"]);
    const badges = changes.filter((c) => c.kind === "badge");
    for (const change of badges)
      expect(Object.keys(change).toSorted()).toEqual(["cliId", "kind", "seq", "sessionId"]);
    expect(end).toEqual({
      watermark: 5,
      rows: [],
      badges: [{ sessionId: "6".padStart(32, "0"), cliId: "opencode" }],
    });
  });

  it("replace a run with a new observation under a newer generation, removal first", () => {
    const { changes } = fixture("replacement");
    const [first, removed, second] = changes;
    if (first?.kind !== "upsert" || removed?.kind !== "removed" || second?.kind !== "upsert")
      throw new Error("upsert, removed, upsert");
    expect(removed.observationId).toBe(first.row.observationId);
    expect(second.row.observationId).not.toBe(first.row.observationId);
    expect(second.row.generation).toBeGreaterThan(first.row.generation);
    expect([first.row.cliId, second.row.cliId]).toEqual(["claude-code", "codex"]);
  });

  it("keep a stale run under its id and freshen it", () => {
    const rows = rowsOf(fixture("stale").changes);
    expect(new Set(rows.map((r) => r.observationId)).size).toBe(1);
    expect(rows.map((r) => [r.revision, r.stale])).toEqual([
      [1, false],
      [2, false],
      [3, true],
      [4, false],
    ]);
  });

  it("drop the observed run when a managed agent takes the session", () => {
    const { changes, end } = fixture("managed-takeover");
    expect(changes.map((c) => c.kind)).toEqual(["upsert", "removed"]);
    expect(end.rows).toEqual([]);
  });

  it("keep the run through a reconnect under the new session and generation", () => {
    const rows = rowsOf(fixture("reconnect").changes);
    expect(new Set(rows.map((r) => r.observationId)).size).toBe(1);
    const [before, , after] = rows.map((r) => r.sessionId);
    expect(after).not.toBe(before);
    expect(rows.map((r) => [r.sessionId, r.stale])).toEqual([
      [before, false],
      [before, true],
      [after, true],
      [after, false],
    ]);
    const generations = rows.map((r) => r.generation);
    expect(generations[2]).toBeGreaterThan(generations[1] ?? Infinity);
  });
});
