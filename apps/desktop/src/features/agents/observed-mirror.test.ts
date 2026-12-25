// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { describe, expect, it } from "vitest";

import type { ObservedAgentChangeView, ObservedAgentView } from "@/ipc/index.ts";
import { OBSERVED_AGENT_FIXTURES } from "@/ipc/observed-agent-fixtures.ts";

import { ObservedMirror } from "./observed-mirror.ts";

const EMPTY = { watermark: 0, rows: [], badges: [] };

function row(
  observationId: string,
  sessionId: string,
  generation: number,
  revision: number,
  cliId = "codex",
): ObservedAgentView {
  return {
    observationId,
    sessionId,
    generation,
    cliId,
    activity: "unknown",
    inputKind: null,
    result: null,
    source: null,
    stale: false,
    revision,
  };
}

const upsert = (seq: number, r: ObservedAgentView): ObservedAgentChangeView => ({
  kind: "upsert",
  seq,
  row: r,
});

describe("ObservedMirror (#1047)", () => {
  it.each(OBSERVED_AGENT_FIXTURES.map((f) => [f.name, f] as const))(
    "replays %s from an empty snapshot to its end",
    (_name, fixture) => {
      const mirror = new ObservedMirror();
      mirror.load(EMPTY);
      for (const change of fixture.changes) expect(mirror.apply(change)).toBe("applied");
      expect(mirror.watermark).toBe(fixture.end.watermark);
      expect(mirror.rows()).toEqual(fixture.end.rows);
      expect(mirror.badges()).toEqual(fixture.end.badges);
    },
  );

  it("applies nothing before a snapshot and asks for one on a hole", () => {
    const mirror = new ObservedMirror();
    expect(mirror.apply(upsert(1, row("o1", "1", 1, 1)))).toBe("needsSnapshot");
    mirror.load(EMPTY);
    expect(mirror.apply(upsert(1, row("o1", "1", 1, 1)))).toBe("applied");
    expect(mirror.apply(upsert(1, row("o1", "1", 1, 1)))).toBe("ignored");
    expect(mirror.apply(upsert(3, row("o1", "1", 1, 2)))).toBe("needsSnapshot");
    expect(mirror.watermark).toBeUndefined();
  });

  it("ignores an older revision and a generation its pane has left, also after removal", () => {
    const mirror = new ObservedMirror();
    mirror.load(EMPTY);
    mirror.apply(upsert(1, row("o1", "1", 1, 1, "claude-code")));
    mirror.apply(upsert(2, row("o1", "1", 1, 2, "claude-code")));
    expect(mirror.apply(upsert(3, row("o1", "1", 1, 1, "claude-code")))).toBe("ignored");
    mirror.apply({ kind: "removed", seq: 4, observationId: "o1" });
    mirror.apply(upsert(5, row("o2", "1", 2, 1, "codex")));
    // A late upsert of the exited run, numbered after everything else.
    expect(mirror.apply(upsert(6, row("o1", "1", 1, 9, "claude-code")))).toBe("ignored");
    expect(mirror.rows().map((r) => r.cliId)).toEqual(["codex"]);
    expect(mirror.run("1")?.observationId).toBe("o2");
  });

  it("keeps one run per pane", () => {
    const mirror = new ObservedMirror();
    mirror.load(EMPTY);
    mirror.apply(upsert(1, row("o1", "1", 1, 1)));
    mirror.apply(upsert(2, row("o2", "1", 2, 1)));
    expect(mirror.rows().map((r) => r.observationId)).toEqual(["o2"]);
  });

  it("orders ids by number", () => {
    const mirror = new ObservedMirror();
    mirror.load({ watermark: 0, rows: [row("o10", "2", 1, 1), row("o9", "1", 1, 1)], badges: [] });
    expect(mirror.rows().map((r) => r.observationId)).toEqual(["o9", "o10"]);
  });

  it("follows badges and clears everything", () => {
    const mirror = new ObservedMirror();
    mirror.load({ watermark: 4, rows: [], badges: [{ sessionId: "2", cliId: "cursor" }] });
    expect(mirror.badge("2")).toBe("cursor");
    mirror.apply({ kind: "badge", seq: 5, sessionId: "2", cliId: null });
    expect(mirror.badge("2")).toBeUndefined();
    mirror.apply({ kind: "badge", seq: 6, sessionId: "3", cliId: "hermes" });
    mirror.clear();
    expect([mirror.rows(), mirror.badges(), mirror.watermark]).toEqual([[], [], undefined]);
  });
});
