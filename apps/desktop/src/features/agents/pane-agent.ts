// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import type { PaneId } from "@/features/workspace/layout.ts";
import { agentKeyId } from "@/ipc/agents.ts";
import type { SessionSpec } from "@/ipc/index.ts";
import type { ListedAgent } from "./agents-list.ts";
import type { ObservedRun } from "./live-runs.ts";

/** The managed agent row a pane holds, matched exactly by its session key. */
export function paneAgent(
  shell: Workbench,
  id: PaneId,
  mode: "live" | "last-known" = "live",
  rows: readonly ListedAgent[] | undefined = shell.agentSessions?.getSnapshot().rows,
): ListedAgent | undefined {
  const terminal = shell.workspace.terminal(id);
  if (!terminal || !rows) return undefined;
  if (mode === "live" && terminal.getStatus().kind !== "running") return undefined;
  return specAgent(shell, terminal.spec, rows);
}

/** The managed agent a terminal of `spec` shows, whether or not a pane has it. */
export function specAgent(
  shell: Workbench,
  spec: SessionSpec,
  rows: readonly ListedAgent[] | undefined = shell.agentSessions?.getSnapshot().rows,
): ListedAgent | undefined {
  if (!rows || spec.kind !== "plain-agent" || !spec.key) return undefined;
  const key = agentKeyId(spec.key);
  return rows.find((row) => agentKeyId(row.key) === key);
}

/**
 * The run found in an ordinary terminal pane, through the shared selector:
 * only in a live pane the managed path does not own. It is typed apart from
 * {@link paneAgent}, so no managed action can take it.
 */
export function paneObservedRun(shell: Workbench, id: PaneId): ObservedRun | undefined {
  return shell.observedRuns.getSnapshot().byPane.get(id);
}
