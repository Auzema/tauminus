// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import type { Workbench } from "@/app/workbench.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { polling, type PollProvider } from "@/ipc/polling.ts";

export const providerNames = { github: "GitHub", linear: "Linear" } as const;

/** Each provider waits a minute after its previous read, including failed reads. */
export function watchIssues(shell: Workbench): () => void {
  let live = true;
  const timers = new Map<PollProvider, ReturnType<typeof setTimeout>>();
  async function watch(provider: PollProvider, lastTicket?: string, lastError?: string) {
    try {
      const issue = await polling.next(provider);
      if (!live) return;
      if (issue && issue.ticket.id !== lastTicket) {
        const opened = shell.tabs.openPlainAgent(
          {
            hostId: null,
            projectId: issue.projectId,
            folder: issue.folder,
            cli: "claude-code",
            args: [],
            executable: null,
            pollTicket: issue.ticket,
          },
          `${providerNames[provider]} · ${issue.label}`,
          "This computer",
        );
        if (opened.ok) lastTicket = issue.ticket.id;
      }
      if (!issue) lastTicket = undefined;
      lastError = undefined;
    } catch (error) {
      const message = messageOf(error);
      if (live && message !== lastError)
        shell.hosts.notify(`${providerNames[provider]} polling: ${message}`);
      lastError = message;
    }
    if (live)
      timers.set(
        provider,
        setTimeout(() => void watch(provider, lastTicket, lastError), 60_000),
      );
  }
  void watch("github");
  void watch("linear");
  return () => {
    live = false;
    for (const timer of timers.values()) clearTimeout(timer);
  };
}
