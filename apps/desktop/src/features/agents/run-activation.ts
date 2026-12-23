// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import type { PaneId } from "@/features/workspace/layout.ts";
import type { RunTarget } from "./live-runs.ts";

/** What a focus says when its run is gone by the time the user picks it. */
export const RUN_GONE = "This agent is no longer running in that terminal.";
/** What a focus says when its run's terminal is reconnecting. */
export const RUN_RECONNECTING = "This agent's terminal is reconnecting.";

/**
 * Where `target` runs now, revalidated at the moment of the call: a managed
 * agent through its exact key while its pane runs it; an observed run
 * through its observation id and generation, in whichever pane holds its
 * session now, `live` only while that pane runs it. `undefined` when it
 * ended, was replaced or lost its pane.
 */
export function runPlace(
  shell: Workbench,
  target: RunTarget,
): { tabId: string; pane: PaneId; live: boolean } | undefined {
  if (target.kind === "managed") {
    const held = shell.agentActivity.plainAgentPane(target.key);
    return held && { tabId: held.tab.id, pane: held.pane, live: true };
  }
  const run = shell.observedRuns.resolve(target.ref);
  return run && { tabId: run.tabId, pane: run.pane, live: run.live };
}

/**
 * Focuses the pane of `target` after the user asked for it. A run that is
 * gone moves nothing and says so; nothing else ever moves focus here, and a
 * replacement run in the same pane is never taken for the one picked.
 */
export function activateRun(shell: Workbench, target: RunTarget): boolean {
  const place = runPlace(shell, target);
  if (!place?.live) {
    shell.toast(place ? RUN_RECONNECTING : RUN_GONE);
    return false;
  }
  shell.tabs.showTab(place.tabId);
  shell.workspace.focusPane(place.pane);
  return true;
}
