// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useCallback, useSyncExternalStore } from "react";

import type { Workbench } from "@/app/workbench.ts";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { type ListedAgent, cliName, statusLabel } from "@/features/agents/agents-list.ts";
import type { AgentStatus } from "@/features/agents/AgentStatusIcon.tsx";
import { type RunTarget, needsAttention, refOf } from "@/features/agents/live-runs.ts";
import { paneAgent, paneObservedRun } from "@/features/agents/pane-agent.ts";
import { agentKeyId } from "@/ipc/agents.ts";
import type { ObservedAgentView } from "@/ipc/observed-agents.ts";
import { type PaneId, paneIds } from "./layout.ts";
import type { Tab } from "./workspace.ts";

const STARTING = { kind: "placeholder", word: "Starting" } as const;
const UNKNOWN = { kind: "placeholder", word: "Unknown" } as const;
// TabStrip reads this through useSyncExternalStore, which requires a stable snapshot.
const rowStatuses = new WeakMap<ListedAgent | ObservedAgentView, AgentStatus>();

function cached<R extends ListedAgent | ObservedAgentView>(row: R, make: (row: R) => AgentStatus) {
  let status = rowStatuses.get(row);
  if (!status) {
    status = make(row);
    rowStatuses.set(row, status);
  }
  return status;
}

/**
 * Display the focused agent first, then any agent visible beside it. A pane
 * shows its managed agent, else the run the shared selector found in it.
 */
export function tabAgentStatus(
  shell: Workbench,
  tab: Tab,
  maximized: boolean,
): AgentStatus | undefined {
  const panes = maximized
    ? [tab.focused]
    : [tab.focused, ...paneIds(tab.root).filter((pane) => pane !== tab.focused)];
  for (const pane of panes) {
    const row = paneAgent(shell, pane, "last-known");
    if (row) return cached(row, (listed) => ({ kind: "row", row: listed }));
    const observed = paneObservedRun(shell, pane);
    if (observed) return cached(observed.row, (found) => ({ kind: "observed", row: found }));
    const terminal = shell.workspace.terminal(pane);
    if (terminal?.spec.kind === "plain-agent") {
      return !terminal.spec.key && terminal.getStatus().kind === "starting" ? STARTING : UNKNOWN;
    }
  }
  return undefined;
}

/** The name of the CLI a tab's agent runs, as the agents list shows it; `undefined` without one. */
export function tabAgentName(status: AgentStatus | undefined): string | undefined {
  if (status?.kind === "observed") return cliName(status.row.cliId);
  return status?.kind === "row" && status.row.cli !== null ? cliName(status.row.cli) : undefined;
}

/**
 * The mark a tab shows wherever it is listed: its agent's, else the CLI the
 * legacy foreground watch saw in its focused pane (a pane the observer does
 * not own yet), else `undefined`.
 */
export function tabAgentIconName(
  shell: Workbench,
  tab: Tab,
  maximized: boolean,
): string | undefined {
  return (
    tabAgentName(tabAgentStatus(shell, tab, maximized)) ??
    shell.workspace.terminal(tab.focused)?.foregroundAgent
  );
}

/** One run in another pane of a tab that waits for input, with words to choose it by. */
export interface AttentionTarget {
  readonly id: string;
  readonly target: RunTarget;
  readonly pane: PaneId;
  readonly label: string;
}

/**
 * The runs in the tab's other panes that need input now, managed or
 * observed, in pane order. Stale evidence calls for no one. The focused
 * pane's run is the tab's own icon and is left out. O(p).
 */
export function tabAttention(shell: Workbench, tab: Tab): AttentionTarget[] {
  const panes = paneIds(tab.root);
  const targets: AttentionTarget[] = [];
  panes.forEach((pane, index) => {
    if (pane === tab.focused) return;
    const where = shell.workspace.paneName(pane) ?? `pane ${index + 1}`;
    const row = paneAgent(shell, pane);
    if (row) {
      if (needsAttention(row))
        targets.push({
          id: `m:${agentKeyId(row.key)}`,
          target: { kind: "managed", key: row.key },
          pane,
          label: `${cliName(row.cli)} in ${where}: ${statusLabel(row)}`,
        });
      return;
    }
    const run = paneObservedRun(shell, pane);
    if (run && needsAttention(run.row))
      targets.push({
        id: `o:${run.row.observationId}`,
        target: { kind: "observed", ref: refOf(run.row) },
        pane,
        label: `${cliName(run.row.cliId)} in ${where}: ${statusLabel(run.row)}`,
      });
  });
  return targets;
}

/**
 * A tab's icon outside the tab strip (the tree, the rail's flyout): its
 * agent's mark when one of its panes runs an agent CLI that has one, else
 * `fallback`. Follows the tab's panes, their sessions and the agents list.
 */
export function TabAgentIcon({
  shell,
  tabId,
  fallback,
  size,
  className,
}: {
  shell: Workbench;
  tabId: string;
  fallback: ReactNode;
  size?: number;
  className?: string;
}) {
  const { workspace } = shell;
  const tab = useSyncExternalStore(workspace.subscribe, () => workspace.tab(tabId));
  // A maximized tab shows its focused pane only, as the tab strip reads it.
  const maximized = useSyncExternalStore(
    shell.subscribe,
    () => shell.getState().maximized === tabId,
  );
  const root = tab?.root;
  const subscribe = useCallback(
    (listener: () => void) => {
      const stops = (root ? paneIds(root) : []).flatMap((id) => {
        const terminal = workspace.terminal(id);
        return terminal ? [terminal.subscribeSpec(listener), terminal.subscribe(listener)] : [];
      });
      stops.push(shell.agentSessions?.subscribe(listener) ?? (() => {}));
      stops.push(shell.observedRuns.subscribe(listener));
      return () => {
        for (const stop of stops) stop();
      };
    },
    [shell, workspace, root],
  );
  const agent = useSyncExternalStore(subscribe, () =>
    tab ? tabAgentIconName(shell, tab, maximized) : undefined,
  );
  return <AgentIcon agent={agent} fallback={fallback} size={size} className={className} />;
}
