// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import { HOME_PROJECT } from "@/features/workspace/workspace.ts";
import type { PaneId } from "@/features/workspace/layout.ts";
import type { RuntimeSessionState } from "@/features/workspace/session-info.ts";
import type { TerminalController } from "@/features/terminal/controller.ts";
import { agentKeyId } from "@/ipc/agents.ts";
import type { ListedAgent } from "./agents-list.ts";

/** A tmux pane keeps its id when it moves to another session on the same server. */
export function controlPaneAgent(
  rows: readonly ListedAgent[],
  runtime: Pick<RuntimeSessionState, "hostId" | "key">,
  pane: number | undefined,
): ListedAgent | undefined {
  if (pane === undefined) return undefined;
  let unbound: ListedAgent | undefined;
  for (const row of rows) {
    if (row.key.hostId !== runtime.hostId || row.key.instance !== runtime.key.instance) continue;
    if (row.pane === pane) return row;
    if (row.pane === null && row.key.runtimeId === runtime.key.runtimeId) unbound = row;
  }
  return unbound;
}

/** Moving a pane or reassigning its session leaves its agent in the original project. */
export function isRelocatedAgentPane(
  controller: TerminalController | undefined,
  row: ListedAgent | undefined,
  tabProject: string | undefined,
): row is ListedAgent & { pane: number } {
  const spec = controller?.spec;
  return (
    spec?.kind === "runtime" &&
    row?.pane != null &&
    row.pane === controller?.tmuxPane &&
    row.key.hostId === spec.hostId &&
    row.key.instance === spec.key.instance &&
    (row.key.runtimeId !== spec.key.runtimeId || (row.projectId ?? HOME_PROJECT) !== tabProject)
  );
}

export function paneAgent(
  shell: Workbench,
  id: PaneId,
  mode: "live" | "last-known" | "target" = "live",
  rows: readonly ListedAgent[] | undefined = shell.agentSessions?.getSnapshot().rows,
): ListedAgent | undefined {
  const terminal = shell.workspace.terminal(id);
  if (!terminal || !rows) return undefined;
  const status = terminal.getStatus().kind;
  if (mode === "live" && status !== "running") return undefined;
  const spec = terminal.spec;
  if (spec.kind === "plain-agent") {
    const key = spec.key && agentKeyId(spec.key);
    return rows.find((row) => agentKeyId(row.key) === key);
  }
  if (spec.kind !== "runtime") return undefined;
  const runtime = shell.runtimeTabs.runtimeInfo(id);
  const cachedPane = status === "cached" ? terminal.lastAttachedTmuxPane : undefined;
  if (runtime && (runtime.path === "control" || cachedPane !== undefined)) {
    return controlPaneAgent(rows, runtime, cachedPane ?? terminal.tmuxPane);
  }
  // Send notes can list a known session while it attaches. Sending rechecks the live target.
  if (runtime?.path !== "pty" && mode !== "target") return undefined;
  const { hostId, key } = runtime ?? spec;
  return rows.find(
    (row) =>
      row.key.hostId === hostId &&
      row.key.instance === key.instance &&
      row.key.runtimeId === key.runtimeId,
  );
}
