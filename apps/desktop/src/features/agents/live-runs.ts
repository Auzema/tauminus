// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The shared display selector for agent runs (#1048): which pane each
// observed run belongs to, which managed or observed run a pane shows, and
// which runs call for attention. Pure, with no UI, so the Agents list, the
// tab strip, the tree and the flyout read the same answer.
//
// A managed agent (a New Agent launch) keeps its own row, controls and
// precedence: a pane the managed path owns never shows an observed run. An
// observed run is matched to a pane by its session alone, never by CLI,
// title or folder, so two panes running the same CLI in the same folder are
// two runs.

import type { ObservedAgentView } from "@/ipc/observed-agents.ts";
import type { AgentKeyView } from "@/ipc/agents.ts";
import type { PaneId } from "@/features/workspace/layout.ts";
import { type AgentGroupId, groupOf } from "./agents-list.ts";

/** What the selector needs to know of one pane, in tab order then pane order. */
export interface PaneBinding {
  readonly tabId: string;
  readonly pane: PaneId;
  /** The backend's id of the session the pane runs now, if it runs one. */
  readonly sessionId: string | undefined;
  /** The session is running: only a running session is a target. */
  readonly live: boolean;
  /** The same session goes on, out of reach for now. */
  readonly away?: boolean;
  /**
   * While the pane reconnects, the session it ran last: a stale run there
   * stays on screen, last known, until the observer rebinds it.
   */
  readonly lastSessionId?: string | undefined;
  /** The managed agent path owns the pane (`plain-agent`): no observed run shows in it. */
  readonly managed: boolean;
}

/** One observed run with the pane that holds it now. */
export interface ObservedRun {
  readonly row: ObservedAgentView;
  readonly tabId: string;
  readonly pane: PaneId;
  /** Its pane runs its session now; `false` while the pane reconnects. */
  readonly live: boolean;
}

/**
 * Which observed run a click was for: its observation id, and the
 * generation it was shown under. A replacement run has another id.
 */
export interface ObservedRunRef {
  readonly observationId: string;
  readonly generation: number;
}

/** The run a focus is for: a managed agent by its key, or an observed run. */
export type RunTarget =
  | { readonly kind: "managed"; readonly key: AgentKeyView }
  | { readonly kind: "observed"; readonly ref: ObservedRunRef };

export function refOf(row: ObservedAgentView): ObservedRunRef {
  return { observationId: row.observationId, generation: row.generation };
}

/**
 * The observed runs that belong to a pane of this window, one per pane, in
 * pane order: a live pane that runs the row's session, or a reconnecting
 * pane that ran it last when the row is stale. A row for a session no pane
 * holds, or for a pane the managed path owns, is left out. Should two rows
 * name one pane, the newer generation wins, then the newer revision. O(p + r).
 */
export function observedRuns(
  rows: readonly ObservedAgentView[],
  panes: readonly PaneBinding[],
): ObservedRun[] {
  const bySession = new Map<string, PaneBinding>();
  const reconnecting = new Map<string, PaneBinding>();
  for (const pane of panes) {
    if ((pane.live || pane.away) && pane.sessionId !== undefined)
      bySession.set(pane.sessionId, pane);
    else if (!pane.live && pane.lastSessionId !== undefined)
      reconnecting.set(pane.lastSessionId, pane);
  }
  const byPane = new Map<PaneId, ObservedAgentView>();
  for (const row of rows) {
    const pane =
      bySession.get(row.sessionId) ?? (row.stale ? reconnecting.get(row.sessionId) : undefined);
    if (!pane || pane.managed) continue;
    const held = byPane.get(pane.pane);
    if (held && !newer(row, held)) continue;
    byPane.set(pane.pane, row);
  }
  return panes.flatMap((pane) => {
    const row = byPane.get(pane.pane);
    return row ? [{ row, tabId: pane.tabId, pane: pane.pane, live: pane.live }] : [];
  });
}

function newer(a: ObservedAgentView, b: ObservedAgentView): boolean {
  if (a.generation !== b.generation) return a.generation > b.generation;
  return a.revision > b.revision;
}

/**
 * Revalidates `ref` against the current runs: the same run, under its
 * generation or a later one (a reconnect rebinds it), in the pane that
 * holds it now. `undefined` when it ended, was replaced, or its pane closed
 * or moved to the managed path. Only a `live` run is a target to focus. O(r).
 */
export function resolveObserved(
  ref: ObservedRunRef,
  runs: readonly ObservedRun[],
): ObservedRun | undefined {
  const run = runs.find((item) => item.row.observationId === ref.observationId);
  return run && run.row.generation >= ref.generation ? run : undefined;
}

/**
 * The run calls for the user: it waits for input and its evidence is
 * current. Stale attention is silenced, for managed and observed rows alike.
 */
export function needsAttention(row: Pick<ObservedAgentView, "activity" | "stale">): boolean {
  return row.activity === "needsInput" && !row.stale;
}

/**
 * The Agents group of an observed run. A stale run that last asked for
 * input is silenced into Unknown; otherwise as a managed row.
 */
export function observedGroup(row: ObservedAgentView): AgentGroupId {
  const group = groupOf(row);
  return group === "attention" && row.stale ? "unknown" : group;
}

/** The readable name of an evidence source, as Session info shows it. */
export const EVIDENCE_SOURCE_NAME: Record<NonNullable<ObservedAgentView["source"]>, string> = {
  hook: "Agent hook",
  osc7501: "OSC 7501",
  screen: "Screen rules",
  process: "Process only",
  weak: "Terminal notification",
};

/**
 * Where an observed run comes from and how sure its status is, in
 * sentences: for its tooltip, its accessible description and Session info.
 */
export function observedDetail(row: ObservedAgentView): string {
  const parts = [
    "Found running in this terminal. Tauminus did not start it, so it can only show and focus it.",
    row.source === null
      ? "No status report: activity is unknown."
      : `Activity from ${EVIDENCE_SOURCE_NAME[row.source]}.`,
  ];
  if (row.stale) parts.push("Last known: the terminal could not be checked, so it may have ended.");
  return parts.join(" ");
}
