// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import type { PaneId } from "@/features/workspace/layout.ts";
import { agentKeyId } from "@/ipc/agents.ts";
import type { ListedAgent } from "./agents-list.ts";

export function paneAgent(
  shell: Workbench,
  id: PaneId,
  mode: "live" | "last-known" = "live",
  rows: readonly ListedAgent[] | undefined = shell.agentSessions?.getSnapshot().rows,
): ListedAgent | undefined {
  const terminal = shell.workspace.terminal(id);
  if (!terminal || !rows) return undefined;
  if (mode === "live" && terminal.getStatus().kind !== "running") return undefined;
  const spec = terminal.spec;
  if (spec.kind !== "plain-agent" || !spec.key) return undefined;
  const key = agentKeyId(spec.key);
  return rows.find((row) => agentKeyId(row.key) === key);
}
