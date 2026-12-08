// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

/**
 * What happened in a pane while no one looked at it, most urgent last:
 * output arrived, the shell asked for input (a new prompt or a bell), or
 * a command or the session failed.
 */
export type PaneAttention = "idle" | "unread" | "waiting" | "error";

export const ACTIVITY_RANK: Record<PaneAttention, number> = {
  idle: 0,
  unread: 1,
  waiting: 2,
  error: 3,
};

/** The most urgent of `activities`. */
export function mostUrgent(activities: Iterable<PaneAttention>): PaneAttention {
  let most: PaneAttention = "idle";
  for (const activity of activities) {
    if (ACTIVITY_RANK[activity] > ACTIVITY_RANK[most]) most = activity;
  }
  return most;
}
