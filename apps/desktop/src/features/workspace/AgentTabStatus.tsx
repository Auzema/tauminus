// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useCallback, useSyncExternalStore } from "react";

import type { Workbench } from "@/app/workbench.ts";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { type ListedAgent, cliName } from "@/features/agents/agents-list.ts";
import type { AgentStatus } from "@/features/agents/AgentStatusIcon.tsx";
import { paneAgent } from "@/features/agents/pane-agent.ts";
import { paneIds } from "./layout.ts";
import type { Tab } from "./workspace.ts";

const STARTING = { kind: "placeholder", word: "Starting" } as const;
const UNKNOWN = { kind: "placeholder", word: "Unknown" } as const;
// TabStrip reads this through useSyncExternalStore, which requires a stable snapshot.
const rowStatuses = new WeakMap<ListedAgent, AgentStatus>();

/** Display the focused agent first, then any agent visible beside it. */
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
    if (row) {
      const cached = rowStatuses.get(row);
      if (cached) return cached;
      const status = { kind: "row", row } as const;
      rowStatuses.set(row, status);
      return status;
    }
    const terminal = shell.workspace.terminal(pane);
    if (terminal?.spec.kind === "plain-agent") {
      return !terminal.spec.key && terminal.getStatus().kind === "starting" ? STARTING : UNKNOWN;
    }
  }
  return undefined;
}

/** The name of the CLI a tab's agent runs, as the agents list shows it; `undefined` without one. */
export function tabAgentName(status: AgentStatus | undefined): string | undefined {
  return status?.kind === "row" && status.row.cli !== null ? cliName(status.row.cli) : undefined;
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
      stops.push(shell.runtimeTabs.subscribe(listener));
      return () => {
        for (const stop of stops) stop();
      };
    },
    [shell, workspace, root],
  );
  const agent = useSyncExternalStore(subscribe, () =>
    tab ? tabAgentName(tabAgentStatus(shell, tab, maximized)) : undefined,
  );
  return <AgentIcon agent={agent} fallback={fallback} size={size} className={className} />;
}
