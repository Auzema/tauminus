// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { approvalId } from "@/ipc/guard.ts";
import { cliName } from "./agents-list.ts";
import { HeldCallButton } from "./HeldCallButton.tsx";
import { HeldCallDialog } from "./HeldCallDialog.tsx";

const noSubscribe = () => () => {};
export function HeldCallNotice({ shell }: { shell: Workbench }) {
  const calls = useSyncExternalStore(shell.heldCalls.subscribe, shell.heldCalls.getSnapshot);
  const hosts = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const projects = useSyncExternalStore(shell.projects.subscribe, shell.projects.getSnapshot);
  const agents = useSyncExternalStore(shell.agentSessions?.subscribe ?? noSubscribe, () =>
    shell.agentSessions?.getSnapshot(),
  );
  const call = shell.heldCalls.active();
  if (!calls.length) return null;
  const items = calls.map((item) => {
    const row = agents?.rows.find(
      (agent) => agent.key.hostId === item.hostId && agent.agent === item.agent,
    );
    const host = hosts.view.hosts.find((saved) => saved.id === item.hostId);
    const project = projects.projects.find(
      (p) => p.id === row?.projectId && p.host === item.hostId,
    );
    return {
      call: item,
      name: row ? cliName(row.cli) : item.agent,
      host: host?.label ?? item.hostId,
      hostName: host?.label,
      project: project?.name,
    };
  });
  const active = items.find((item) => item.call === call);
  return (
    <>
      <HeldCallButton items={items} open={(item) => shell.heldCalls.open(item)} />
      {call && active && (
        <HeldCallDialog
          key={approvalId(call)}
          call={call}
          count={calls.length}
          agentName={active.name}
          hostName={active.hostName}
          project={active.project}
          onClose={() => shell.heldCalls.close()}
          onReply={(decision, typed) => shell.heldCalls.answer(call, decision, typed)}
        />
      )}
    </>
  );
}
