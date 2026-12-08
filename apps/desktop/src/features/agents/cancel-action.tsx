// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import { Power } from "@/design/icons.tsx";
import type { MenuItem } from "@/design/Menu.tsx";
import { linkIsUp } from "@/features/hosts/inventory-store.ts";
import { agentKeyId } from "@/ipc/agents.ts";
import { cancelRefusal, statusWord, type ListedAgent } from "./agents-list.ts";

export function cancelReason(shell: Workbench, row: ListedAgent | undefined): string | undefined {
  const refusal = row && cancelRefusal(row);
  if (!row || refusal === "unknown") return "Agent status is unknown";
  if (row.cancelling) return "Waiting for confirmation from the agent";
  if (refusal === "idle") return `Nothing to cancel: ${statusWord(row)}`;
  if (row.cli === "custom" || row.cli === null) return "This agent has no known cancel key";
  if (row.key.runtimeId === "pty") {
    const pane = shell.agentActivity.plainAgentPane(row.key)?.pane;
    if (
      !row.attached ||
      refusal === "stale" ||
      pane === undefined ||
      shell.workspace.terminal(pane)?.getStatus().kind !== "running"
    )
      return "The agent's terminal is no longer attached";
    return undefined;
  }
  const hostId = row.key.hostId;
  if (
    refusal === "stale" ||
    (hostId !== null && !linkIsUp(shell.getState().hostLinks.get(hostId)))
  ) {
    const host =
      shell.hosts.getSnapshot().view.hosts.find((h) => h.id === hostId)?.label ??
      hostId ??
      "This computer";
    return host + " is not connected";
  }
  return undefined;
}

/** Both menus send the same request against the selected agent record. */
export function cancelAgentAction(
  shell: Workbench,
  row: ListedAgent | undefined,
  label: string,
  session: string,
  reason = cancelReason(shell, row),
  current?: () => ListedAgent | undefined,
): MenuItem {
  const action = { label, icon: <Power />, danger: true };
  if (reason || !row) return { ...action, reason: reason ?? "Agent status is unknown" };
  return {
    ...action,
    run: () => {
      const id = agentKeyId(row.key);
      const latest = current
        ? current()
        : shell.agentSessions?.getSnapshot().rows.find((item) => agentKeyId(item.key) === id);
      const report = (message: string) => shell.toast(`${label} for ${session}: ${message}`);
      if (!latest || agentKeyId(latest.key) !== id) {
        report("The agent session changed. Open the menu again.");
        return;
      }
      const unavailable = cancelReason(shell, latest);
      if (unavailable) report(unavailable);
      else void shell.agentSessions?.cancel(latest.key, report);
    },
  };
}
