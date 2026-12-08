// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import type { SnippetTarget } from "@/app/window-state.ts";
import { hostAxes } from "@/features/hosts/host-axes.ts";
import { useHostSessions } from "@/features/hosts/use-host-sessions.ts";
import type { HostView, LinkView } from "@/ipc/index.ts";

function SessionOption({
  shell,
  target,
  selected,
  full,
  onToggle,
}: {
  shell: Workbench;
  target: SnippetTarget;
  selected: SnippetTarget | undefined;
  full: boolean;
  onToggle: (target: SnippetTarget, checked: boolean) => void;
}) {
  const pane = shell.workspace.terminal(target.pane)!;
  const session = useSyncExternalStore(pane.subscribe, () => pane.sessionId);
  const status = useSyncExternalStore(pane.subscribe, pane.getStatus);
  return (
    <label className="block">
      <input
        type="checkbox"
        checked={!!selected}
        disabled={!selected && full}
        onChange={(event) => onToggle({ ...target, session }, event.target.checked)}
      />{" "}
      {target.label} ({target.project && <>{target.project}, </>}pane {target.pane})
      {selected && selected.session !== session
        ? " — Selected session ended. Deselect to choose the current session."
        : status.kind !== "running" && " — Session unavailable"}
    </label>
  );
}

export function SnippetHostTargets({
  shell,
  hostId,
  host,
  link,
  targets,
  selected,
  onChange,
}: {
  shell: Workbench;
  hostId: string | null;
  host: HostView | undefined;
  link: LinkView | undefined;
  targets: SnippetTarget[];
  selected: SnippetTarget[];
  onChange: (targets: SnippetTarget[]) => void;
}) {
  const sessions = useHostSessions(shell, host);
  const [nowMs] = useState(Date.now);
  const connection =
    hostId !== null && !host
      ? "Saved host unavailable"
      : hostAxes({ protocol: host?.protocol ?? null, link, sessions, nowMs }).connection;
  return (
    <fieldset>
      <legend>
        {host?.label ?? hostId ?? "This computer"} · {connection}
      </legend>
      {targets.map((target) => (
        <SessionOption
          key={target.pane}
          shell={shell}
          target={target}
          selected={selected.find((item) => item.pane === target.pane)}
          full={selected.length >= 16}
          onToggle={(item, checked) =>
            onChange(checked ? [...selected, item] : selected.filter((s) => s.pane !== item.pane))
          }
        />
      ))}
    </fieldset>
  );
}
