// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import type { ListedAgent } from "@/features/agents/agents-list.ts";
import { agentKeyId } from "@/ipc/agents.ts";
import { paneIds, type PaneId } from "./layout.ts";
import type { Tab } from "./workspace.ts";

/** A control-mode window can change owners. Match the pane the attach actually opened. */
export function paneAgent(
  shell: Workbench,
  paneId: PaneId,
  includeLastKnown = false,
): ListedAgent | undefined {
  const terminal = shell.workspace.terminal(paneId);
  if (!terminal || (!includeLastKnown && terminal.getStatus().kind !== "running")) return undefined;
  const spec = terminal.spec;
  const rows = shell.agentSessions?.getSnapshot().rows;
  if (!rows) return undefined;
  if (spec.kind === "plain-agent") {
    const key = spec.key && agentKeyId(spec.key);
    return rows.find((row) => agentKeyId(row.key) === key);
  }
  if (spec.kind !== "runtime") return undefined;
  const runtime = shell.runtimeTabs.runtimeInfo(paneId);
  if (!runtime) return undefined;
  const { hostId, key } = runtime;
  const sameServer = rows.filter(
    (row) => row.key.hostId === hostId && row.key.instance === key.instance,
  );
  const cached = includeLastKnown && terminal.getStatus().kind === "cached";
  if (runtime.path === "control" || (cached && terminal.lastAttachedTmuxPane !== undefined)) {
    const attached = cached ? terminal.lastAttachedTmuxPane : terminal.tmuxPane;
    if (attached === undefined) return undefined;
    return (
      sameServer.find((row) => row.pane === attached) ??
      sameServer.find((row) => row.pane === null && row.key.runtimeId === key.runtimeId)
    );
  }
  if (runtime.path !== "pty") return undefined;
  return sameServer.find((row) => row.key.runtimeId === key.runtimeId);
}

/** Display the focused agent first, then any agent visible beside it. */
export function tabAgentStatus(
  shell: Workbench,
  tab: Tab,
  maximized: boolean,
): ListedAgent | "Starting" | "Unknown" | undefined {
  const panes = maximized
    ? [tab.focused]
    : [tab.focused, ...paneIds(tab.root).filter((pane) => pane !== tab.focused)];
  for (const pane of panes) {
    const row = paneAgent(shell, pane, true);
    if (row) return row;
    const terminal = shell.workspace.terminal(pane);
    if (terminal?.spec.kind === "plain-agent") {
      return !terminal.spec.key && terminal.getStatus().kind === "starting"
        ? "Starting"
        : "Unknown";
    }
  }
  return undefined;
}
