// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import type { ListedAgent } from "@/features/agents/agents-list.ts";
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
