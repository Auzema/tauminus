// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// Agent sleep (spec 10-R10): which agent panes may be stopped after a quiet
// period. Pure, so each exclusion is tested on its own.

import { groupOf, type ListedAgent } from "./agents-list.ts";

/** What the rule reads about one pane. */
export interface SleepCandidate {
  /** A plain agent: its process belongs to this device, on its own PTY. */
  readonly plainAgent: boolean;
  readonly running: boolean;
  /** Resume conversation can start the same conversation again. */
  readonly resumable: boolean;
  /** On screen in this window. */
  readonly visible: boolean;
  /** Another device holds this session's input and size (10-R4). */
  readonly controlledElsewhere: boolean;
  /** The pane asks the person something: a sign-in prompt or a paste. */
  readonly asking: boolean;
  /** The agent's row in the Agents list, when it has one. */
  readonly row: Pick<ListedAgent, "activity" | "result" | "stale" | "cancelling"> | undefined;
  /** Milliseconds since the last output, input or status change. */
  readonly quietMs: number;
}

/** Why a pane stays awake. */
export type SleepRefusal =
  | "notPlainAgent"
  | "notRunning"
  | "notResumable"
  | "visible"
  | "controlledElsewhere"
  | "needsInput"
  | "notFinished"
  | "recent";

/**
 * Why `pane` stays awake with sleep after `afterMs`, or `undefined` when it
 * may sleep now. Only a finished agent sleeps: idle with a Completed or
 * Cancelled result, on fresh evidence. O(1).
 */
export function sleepRefusal(pane: SleepCandidate, afterMs: number): SleepRefusal | undefined {
  if (!pane.plainAgent) return "notPlainAgent";
  if (!pane.running) return "notRunning";
  if (!pane.resumable) return "notResumable";
  if (pane.visible) return "visible";
  if (pane.controlledElsewhere) return "controlledElsewhere";
  if (pane.asking || pane.row?.activity === "needsInput") return "needsInput";
  if (!pane.row || pane.row.stale || groupOf(pane.row) !== "completed") return "notFinished";
  if (pane.quietMs < afterMs) return "recent";
  return undefined;
}
