// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { paneAgent } from "@/features/agents/pane-agent.ts";
import type { PaneId } from "./layout.ts";

export function AgentModeInfo({ shell, paneId }: { shell: Workbench; paneId: PaneId }) {
  const terminal = shell.workspace.terminal(paneId);
  const subscribe = useCallback(
    (listener: () => void) => {
      const stops = [
        shell.agentSessions?.subscribe(listener),
        terminal?.subscribeSpec(listener),
        terminal?.subscribe(listener),
      ];
      return () => {
        for (const stop of stops) stop?.();
      };
    },
    [shell, terminal],
  );
  const row = useSyncExternalStore(subscribe, () => paneAgent(shell, paneId, "last-known"));
  if (!row) return null;
  return (
    <fieldset aria-label="Agent mode" className="mt-4 grid gap-2 text-[13px]">
      <legend className="text-muted">Launch mode</legend>
      <span>
        {row.launchMode === "yolo" ? "YOLO" : row.launchMode === "normal" ? "Normal" : "Unknown"}
      </span>
    </fieldset>
  );
}
