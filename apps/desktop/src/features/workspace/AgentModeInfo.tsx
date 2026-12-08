// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useId, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { paneAgent } from "@/features/agents/pane-agent.ts";
import type { PaneId } from "./layout.ts";

export function AgentModeInfo({ shell, paneId }: { shell: Workbench; paneId: PaneId }) {
  const id = useId();
  const terminal = shell.workspace.terminal(paneId);
  const subscribe = useCallback(
    (listener: () => void) => {
      const stops = [
        shell.agentSessions?.subscribe(listener),
        shell.runtimeTabs.subscribe(listener),
        terminal?.subscribeSpec(listener),
        terminal?.subscribe(listener),
      ];
      return () => {
        for (const stop of stops) stop?.();
      };
    },
    [shell, terminal],
  );
  const row = useSyncExternalStore(subscribe, () => {
    const candidate = paneAgent(shell, paneId, "last-known");
    if (!candidate || terminal?.spec.kind === "plain-agent") return candidate;
    // A PTY can show any window in its session. Only a bound control pane
    // identifies which process the launch settings belong to.
    const boundPane =
      terminal?.getStatus().kind === "cached" ? terminal.lastAttachedTmuxPane : terminal?.tmuxPane;
    return boundPane !== undefined && candidate.pane === boundPane ? candidate : undefined;
  });
  const hosts = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  if (!row) return null;
  const showCodexPolicy = row.cli === "codex" && row.launchMode === "supervised";
  const hostId = row.key.hostId;
  const host = hosts.view.hosts.find((entry) => entry.id === hostId);
  const supervised = row.launchMode === "supervised";
  const fullAccess = row.launchMode === "fullAccess";
  const confirmed = supervised && row.guardRegistrationConfirmed && !row.stale;
  const reason = host?.guarded
    ? `${host.label} is guarded. Agents can only run supervised here.`
    : hostId !== null && !host
      ? "The host's guard setting is unknown."
      : hostId !== null
        ? "This host adapter cannot enforce guard changes on a running full-access agent."
        : "Full access skips approval prompts. Codex also disables its sandbox.";
  return (
    <fieldset
      aria-label="Agent mode"
      aria-describedby={showCodexPolicy ? `${id}-codex-policy` : undefined}
      className="mt-4 grid gap-2 text-[13px]"
    >
      <legend className="mb-1.5 text-[12px] font-semibold tracking-wide text-muted uppercase">
        Launch mode
      </legend>
      {showCodexPolicy && (
        <p id={`${id}-codex-policy`} className="text-muted">
          Tauminus requested supervised mode at launch.
          {row.attached && " Use /status in this Codex session to check its permissions."}
        </p>
      )}
      <label className="flex items-start gap-2">
        <input
          type="radio"
          name={id}
          disabled
          checked={supervised}
          aria-label="Supervised"
          aria-describedby={`${id}-supervised`}
        />
        <span>
          Supervised
          <small className="block text-muted" id={`${id}-supervised`}>
            Actions the agent holds for approval wait for you.
          </small>
        </span>
      </label>
      <label className="flex items-start gap-2">
        <input
          type="radio"
          name={id}
          disabled
          checked={fullAccess}
          aria-label="Full access"
          aria-describedby={`${id}-full`}
        />
        <span>
          Full access
          <small className="block text-muted" id={`${id}-full`}>
            {reason}
          </small>
        </span>
      </label>
      {host?.guarded && confirmed && !row.guardedFullAccess && (
        <p className="text-muted">The guard acknowledged this process at launch.</p>
      )}
      {(row.guardedFullAccess || (host?.guarded && !confirmed)) && (
        <p role="alert" className="text-error">
          The guard for this running process is unverified. End the process before continuing on
          this guarded host.
        </p>
      )}
      {row.launchMode == null && (
        <p className="text-muted">Launch mode unknown for this session.</p>
      )}
      {row.attached && <p className="text-muted">Launch mode is fixed when the process starts.</p>}
      {!row.attached && (
        <p className="text-muted">The mode is locked while the session is detached.</p>
      )}
    </fieldset>
  );
}
