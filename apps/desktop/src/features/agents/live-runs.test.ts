// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import { FakeObservedAgents } from "@/ipc/fake-observed-agents.ts";
import type { ObservedAgentView } from "@/ipc/observed-agents.ts";

import {
  type PaneBinding,
  needsAttention,
  observedDetail,
  observedGroup,
  observedRuns,
  refOf,
  resolveObserved,
} from "./live-runs.ts";

function row(patch: Partial<ObservedAgentView> = {}): ObservedAgentView {
  return {
    observationId: "o1",
    sessionId: "1",
    generation: 1,
    cliId: "claude-code",
    activity: "unknown",
    inputKind: null,
    result: null,
    source: null,
    stale: false,
    revision: 1,
    ...patch,
  };
}

function pane(patch: Partial<PaneBinding> & Pick<PaneBinding, "pane">): PaneBinding {
  return { tabId: "t1", sessionId: undefined, live: true, managed: false, ...patch };
}

describe("observedRuns", () => {
  it("binds a run to the live pane that holds its session, never by CLI or title", () => {
    const panes = [pane({ pane: "a", sessionId: "1" }), pane({ pane: "b", sessionId: "2" })];
    const runs = observedRuns([row({ observationId: "o2", sessionId: "2" })], panes);
    expect(runs.map((run) => run.pane)).toEqual(["b"]);
  });

  it("keeps two panes with the same CLI apart", () => {
    const panes = [
      pane({ pane: "a", sessionId: "1" }),
      pane({ pane: "b", tabId: "t2", sessionId: "2" }),
    ];
    const runs = observedRuns(
      [row({ observationId: "o1", sessionId: "1" }), row({ observationId: "o2", sessionId: "2" })],
      panes,
    );
    expect(runs.map((run) => [run.row.observationId, run.tabId, run.pane])).toEqual([
      ["o1", "t1", "a"],
      ["o2", "t2", "b"],
    ]);
  });

  it("leaves a pane the managed path owns to its managed row", () => {
    const panes = [pane({ pane: "a", sessionId: "1", managed: true })];
    expect(observedRuns([row()], panes)).toEqual([]);
  });

  it("drops a row whose session no live pane holds", () => {
    expect(observedRuns([row()], [pane({ pane: "a", sessionId: "1", live: false })])).toEqual([]);
    expect(observedRuns([row()], [pane({ pane: "a", sessionId: "9" })])).toEqual([]);
    expect(observedRuns([row()], [])).toEqual([]);
  });

  it("shows one run per pane: the newer generation, then the newer revision", () => {
    const panes = [pane({ pane: "a", sessionId: "1" })];
    const old = row({ observationId: "o1", generation: 1, revision: 5 });
    const replacement = row({ observationId: "o2", generation: 2, revision: 1 });
    expect(observedRuns([replacement, old], panes).map((run) => run.row)).toEqual([replacement]);
    expect(observedRuns([old, replacement], panes).map((run) => run.row)).toEqual([replacement]);
    const later = row({ observationId: "o3", generation: 1, revision: 6 });
    expect(observedRuns([old, later], panes).map((run) => run.row)).toEqual([later]);
  });

  it("lists runs in pane order whatever order the rows come in", () => {
    const panes = [pane({ pane: "a", sessionId: "1" }), pane({ pane: "b", sessionId: "2" })];
    const runs = observedRuns(
      [row({ observationId: "o2", sessionId: "2" }), row({ observationId: "o1", sessionId: "1" })],
      panes,
    );
    expect(runs.map((run) => run.pane)).toEqual(["a", "b"]);
  });
});

describe("resolveObserved", () => {
  const panes = [pane({ pane: "a", sessionId: "1" }), pane({ pane: "b", sessionId: "2" })];

  it("finds the run where its session is now", () => {
    const ref = refOf(row());
    const moved = observedRuns([row({ sessionId: "2" })], panes);
    expect(resolveObserved(ref, moved)?.pane).toBe("b");
  });

  it("follows a rebind to a later generation under the same id", () => {
    const ref = refOf(row());
    const runs = observedRuns([row({ sessionId: "2", generation: 2, revision: 3 })], panes);
    expect(resolveObserved(ref, runs)?.pane).toBe("b");
  });

  it("never routes to a replacement run in the same pane", () => {
    const ref = refOf(row());
    const runs = observedRuns([row({ observationId: "o2", generation: 2 })], panes);
    expect(resolveObserved(ref, runs)).toBeUndefined();
  });

  it("refuses a run under an older generation than the one shown", () => {
    const ref = { observationId: "o1", generation: 3 };
    expect(resolveObserved(ref, observedRuns([row()], panes))).toBeUndefined();
  });

  it("finds nothing once the run ended or its pane closed", () => {
    const ref = refOf(row());
    expect(resolveObserved(ref, observedRuns([], panes))).toBeUndefined();
    expect(resolveObserved(ref, observedRuns([row()], []))).toBeUndefined();
  });
});

describe("attention", () => {
  it("calls for input only on current evidence", () => {
    expect(needsAttention({ activity: "needsInput", stale: false })).toBe(true);
    expect(needsAttention({ activity: "needsInput", stale: true })).toBe(false);
    expect(needsAttention({ activity: "working", stale: false })).toBe(false);
    expect(needsAttention({ activity: "unknown", stale: false })).toBe(false);
  });

  it("silences a stale run's attention group", () => {
    expect(observedGroup(row({ activity: "needsInput" }))).toBe("attention");
    expect(observedGroup(row({ activity: "needsInput", stale: true }))).toBe("unknown");
    expect(observedGroup(row({ activity: "working", stale: true }))).toBe("progress");
    expect(observedGroup(row())).toBe("unknown");
  });
});

describe("observedDetail", () => {
  it("says where the run comes from and that its activity is unknown", () => {
    expect(observedDetail(row())).toBe(
      "Found running in this terminal. Tauminus did not start it, so it can only show and focus it. No status report: activity is unknown.",
    );
  });

  it("names the evidence source and a stale state", () => {
    const text = observedDetail(row({ activity: "working", source: "osc7501", stale: true }));
    expect(text).toContain("Activity from OSC 7501.");
    expect(text).toContain("Last known: the terminal could not be checked, so it may have ended.");
  });
});

describe("the recorded observer streams", () => {
  const panes = [1, 2, 3, 4, 5].map((id) =>
    pane({ pane: `p${id}`, sessionId: String(id).padStart(32, "0") }),
  );

  it("replacement: the old run's indicator goes, the new run shows", () => {
    const source = new FakeObservedAgents();
    source.replay("replacement", {}, 1);
    expect(observedRuns(source.getRows(), panes).map((run) => run.row.cliId)).toEqual([
      "claude-code",
    ]);
    const ref = refOf(source.getRows()[0]!);
    source.replay("replacement");
    const runs = observedRuns(source.getRows(), panes);
    expect(runs.map((run) => [run.row.cliId, run.pane])).toEqual([["codex", "p1"]]);
    expect(resolveObserved(ref, runs)).toBeUndefined();
  });

  it("managed takeover: the observed run is gone", () => {
    const source = new FakeObservedAgents();
    source.replay("managed-takeover");
    expect(observedRuns(source.getRows(), panes)).toEqual([]);
  });

  it("reconnect: one run follows its new session", () => {
    const source = new FakeObservedAgents();
    source.replay("reconnect", {}, 1);
    const ref = refOf(source.getRows()[0]!);
    source.replay("reconnect");
    const runs = observedRuns(source.getRows(), panes);
    expect(runs).toHaveLength(1);
    expect(resolveObserved(ref, runs)?.pane).toBe("p5");
  });

  it("stale: a stale run stays, then recovers", () => {
    const source = new FakeObservedAgents();
    source.replay("stale", {}, 3);
    expect(observedRuns(source.getRows(), panes)[0]?.row.stale).toBe(true);
    source.replay("stale");
    expect(observedRuns(source.getRows(), panes)[0]?.row).toMatchObject({
      stale: false,
      activity: "working",
      revision: 4,
    });
  });

  it("ignores an upsert that is not newer than the row held", () => {
    const source = new FakeObservedAgents();
    source.replay("stale");
    const held = source.getRows();
    source.apply({ kind: "upsert", seq: 9, row: row({ sessionId: "2", revision: 2 }) });
    expect(source.getRows()).toBe(held);
  });
});
