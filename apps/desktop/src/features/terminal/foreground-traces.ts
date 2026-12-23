// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { ForegroundView } from "@/ipc/sessions.ts";

/**
 * Timed foreground scenarios and the marks the passive observer must show
 * for them (issue #1044, ADR 0051). Each scenario is a script for a fake
 * clock: what a probe of the pane's shell would find at each moment, the
 * pane events, and checkpoints. The legacy `ForegroundWatch` characterization
 * in `foreground.test.ts` runs these scripts today; the observer (#1046) and
 * the desktop store (#1047) replay the same scripts and must meet every
 * checkpoint.
 *
 * Times are milliseconds from the start of the scenario. A checkpoint names
 * the agent the pane must show at that instant by its catalog id (`null`:
 * no mark) and, when it says, whether the mark is stale (an identity kept
 * through a transient read failure or a disconnect). Checkpoints sit between events,
 * never on one, so a schedule within the contract's bounds meets them: a
 * start that appears within 2 s of a submit or an attach shows within 3 s,
 * and a mark goes within 3 s of a verified exit.
 *
 * The two late-read scenarios slow the read that would confirm the agent
 * under the epic's schedule (probes 150, 550, 1300 and 2000 ms after a
 * submit; a confirming read about 350 ms after the first sample), and the
 * legacy read 800 ms after a submit. That read is still in flight at the
 * reset or replacement, and a checkpoint just after it resolves expects no
 * mark, so an observer that applies its stale result fails. A change to
 * that schedule moves the slow windows with its reason (ADR 0051, Limits).
 */
export interface ForegroundScenario {
  readonly name: string;
  readonly summary: string;
  /** What a read of each session finds, by time. A gap reads as idle. */
  readonly world: readonly WorldSegment[];
  readonly events: readonly PaneEvent[];
  /** Reads that start inside a window take longer; others take `READ_MS`. */
  readonly slowReads?: readonly SlowRead[];
  readonly expected: readonly Checkpoint[];
}

interface WorldSegment {
  /** The pane's session handle; a reconnect attaches a new one to the same shell. */
  readonly session: number;
  readonly from: number;
  readonly to?: number;
  /** `"fail"`: the read rejects, as a transient probe failure does. */
  readonly read: ForegroundView | "fail";
}

/**
 * - `attach`: a session attaches to the pane; a shell may already run an agent.
 * - `submit`: the user sends a line (CR) to the shell.
 * - `exit`: the session ended.
 * - `lost`: the connection dropped; the shell may still run.
 * - `replace`: a new session with a new shell replaces the pane's session.
 */
type PaneEvent =
  | { readonly at: number; readonly kind: "attach"; readonly session: number }
  | { readonly at: number; readonly kind: "submit" }
  | { readonly at: number; readonly kind: "exit" }
  | { readonly at: number; readonly kind: "lost" }
  | { readonly at: number; readonly kind: "replace"; readonly session: number };

interface SlowRead {
  readonly from: number;
  readonly to: number;
  readonly ms: number;
}

interface Checkpoint {
  readonly at: number;
  /** Catalog id of the mark shown; `null` for none. */
  readonly agent: string | null;
  /** Whether the mark is stale; not checked when absent. */
  readonly stale?: boolean;
}

/** How long an ordinary read takes in these scripts. */
export const READ_MS = 10;

const IDLE: ForegroundView = { running: false, agent: null };
const CLAUDE: ForegroundView = { running: true, agent: "claude-code" };
const CODEX: ForegroundView = { running: true, agent: "codex" };

export const FOREGROUND_SCENARIOS: readonly ForegroundScenario[] = [
  {
    name: "slow start",
    summary: "The first read after Enter is idle; the agent appears 1.2 s after the submit.",
    world: [
      { session: 1, from: 0, to: 1200, read: IDLE },
      { session: 1, from: 1200, read: CLAUDE },
    ],
    events: [
      { at: 0, kind: "attach", session: 1 },
      { at: 100, kind: "submit" },
    ],
    expected: [
      { at: 1000, agent: null },
      { at: 4000, agent: "claude-code" },
      { at: 9000, agent: "claude-code", stale: false },
    ],
  },
  {
    name: "read failure",
    summary: "A read fails while the agent runs; the mark must stay and come back fresh.",
    world: [
      { session: 1, from: 0, to: 200, read: IDLE },
      { session: 1, from: 200, to: 3500, read: CLAUDE },
      { session: 1, from: 3500, to: 4500, read: "fail" },
      { session: 1, from: 4500, read: CLAUDE },
    ],
    events: [
      { at: 0, kind: "attach", session: 1 },
      { at: 100, kind: "submit" },
      { at: 3400, kind: "submit" },
    ],
    expected: [
      { at: 3000, agent: "claude-code" },
      { at: 4300, agent: "claude-code", stale: true },
      { at: 9000, agent: "claude-code", stale: false },
    ],
  },
  {
    name: "late read after reset",
    summary: "A read that started before the session ended resolves after it.",
    world: [
      { session: 1, from: 0, to: 300, read: IDLE },
      { session: 1, from: 300, read: CODEX },
    ],
    events: [
      { at: 0, kind: "attach", session: 1 },
      { at: 100, kind: "submit" },
      { at: 1500, kind: "exit" },
    ],
    // The confirming read at about 1000 ms, and the legacy read at 900 ms,
    // resolve at about 2000 and 1900 ms: after the exit.
    slowReads: [{ from: 850, to: 1050, ms: 1000 }],
    expected: [
      { at: 1550, agent: null },
      { at: 2050, agent: null },
      { at: 6000, agent: null },
    ],
  },
  {
    name: "attach",
    summary:
      "A restored pane attaches to a shell that already runs an agent; nobody presses Enter.",
    world: [{ session: 1, from: 0, read: CLAUDE }],
    events: [{ at: 0, kind: "attach", session: 1 }],
    expected: [
      { at: 3000, agent: "claude-code" },
      { at: 9000, agent: "claude-code", stale: false },
    ],
  },
  {
    name: "run replacement",
    summary: "Claude exits at the prompt; later Codex starts slowly in the same shell.",
    world: [
      { session: 1, from: 0, to: 200, read: IDLE },
      { session: 1, from: 200, to: 5000, read: CLAUDE },
      { session: 1, from: 5000, to: 10300, read: IDLE },
      { session: 1, from: 10300, read: CODEX },
    ],
    events: [
      { at: 0, kind: "attach", session: 1 },
      { at: 100, kind: "submit" },
      { at: 9000, kind: "submit" },
    ],
    expected: [
      { at: 4000, agent: "claude-code" },
      { at: 8100, agent: null },
      { at: 12100, agent: "codex" },
    ],
  },
  {
    name: "reconnect",
    summary:
      "The connection drops while Claude runs; within the reconnect window a new session reattaches to the same stable pane.",
    world: [
      { session: 1, from: 0, to: 200, read: IDLE },
      { session: 1, from: 200, read: CLAUDE },
      { session: 2, from: 0, read: CLAUDE },
    ],
    events: [
      { at: 0, kind: "attach", session: 1 },
      { at: 100, kind: "submit" },
      { at: 2000, kind: "lost" },
      { at: 4000, kind: "attach", session: 2 },
    ],
    expected: [
      { at: 1900, agent: "claude-code" },
      { at: 3000, agent: "claude-code", stale: true },
      { at: 7100, agent: "claude-code", stale: false },
    ],
  },
  {
    name: "out-of-order read",
    summary:
      "A slow read of the old session resolves after a new session with a new shell replaced it.",
    world: [
      { session: 1, from: 0, to: 200, read: IDLE },
      { session: 1, from: 200, read: CLAUDE },
      { session: 2, from: 0, to: 2800, read: IDLE },
      { session: 2, from: 2800, read: CODEX },
    ],
    events: [
      { at: 0, kind: "attach", session: 1 },
      { at: 100, kind: "submit" },
      { at: 1000, kind: "replace", session: 2 },
      { at: 1200, kind: "submit" },
    ],
    // The confirming read at about 600 ms, the probe at 650 ms and the
    // legacy read at 900 ms resolve at 2200, 2250 and 2500 ms: after the
    // replacement, while the new shell is still idle (checkpoints 2300 and
    // 2600).
    slowReads: [{ from: 550, to: 950, ms: 1600 }],
    expected: [
      { at: 1100, agent: null },
      { at: 2300, agent: null },
      { at: 2600, agent: null },
      // Codex starts 1.6 s after the submit at 1200 ms and shows within 3 s of it.
      { at: 4300, agent: "codex" },
      { at: 6000, agent: "codex" },
    ],
  },
];
