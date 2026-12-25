// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Session info modal for a tab (spec 6.4, 10, 25.3): host, project and
// its origin, the kind of session, each pane's working directory and status,
// and the survival table rows.

import { Fragment, useCallback, useSyncExternalStore } from "react";

import "./workspace-dialogs.css";

import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";

import { AgentModeInfo } from "./AgentModeInfo.tsx";
import { type PaneId, paneIds } from "./layout.ts";
import { type SessionPaneInput, buildSessionInfo } from "./session-info.ts";
import type { Tab } from "./workspace.ts";
import { AgentSessionInfo } from "./AgentSessionInfo.tsx";

const noop = () => {};

function paneSnapshotKey(workspace: Workbench["workspace"], ids: readonly PaneId[]): string {
  return ids
    .map((id) => {
      const terminal = workspace.terminal(id);
      if (!terminal) return `${id}:closed`;
      const status = terminal.getStatus();
      const extra =
        status.kind === "exited"
          ? String(status.code)
          : status.kind === "failed"
            ? status.message
            : "";
      return `${id}:${terminal.title}:${terminal.spec.kind}:${status.kind}:${extra}:${String(terminal.outlivesApp)}`;
    })
    .join("\u0000");
}

function readPanes(
  workspace: Workbench["workspace"],
  ids: readonly PaneId[],
  _snapshotKey: string,
): SessionPaneInput[] {
  return ids.map((id) => {
    const terminal = workspace.terminal(id);
    return {
      id,
      label: terminal ? terminal.title || terminal.defaultTitle : "Terminal",
      spec: terminal?.spec,
      status: terminal?.getStatus(),
      outlivesApp: terminal?.outlivesApp,
    };
  });
}

interface SessionInfoDialogProps {
  shell: Workbench;
  tab: Tab;
  onClose?: (() => void) | undefined;
}

export function SessionInfoDialog({ shell, tab, onClose }: SessionInfoDialogProps) {
  const names = useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getSnapshot);
  const hostsSnapshot = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const projectsSnapshot = useSyncExternalStore(
    shell.projects.subscribe,
    shell.projects.getSnapshot,
  );
  useSyncExternalStore(shell.workspace.subscribe, shell.workspace.getSnapshot);

  const ids = paneIds(tab.root);
  const subscribePanes = useCallback(
    (listener: () => void) => {
      const stops = paneIds(tab.root).map(
        (id) => shell.workspace.terminal(id)?.subscribe(listener) ?? noop,
      );
      return () => {
        for (const stop of stops) stop();
      };
    },
    [shell.workspace, tab.root],
  );
  const paneKey = useSyncExternalStore(subscribePanes, () => paneSnapshotKey(shell.workspace, ids));
  const panes = readPanes(shell.workspace, ids, paneKey);

  const place = shell.tabs.tabPlace(tab);
  const hostLabel =
    place.host === null
      ? "This computer"
      : (hostsSnapshot.view.hosts.find((h) => h.id === place.host)?.label ??
        place.hostLabel ??
        "Saved host");
  const project =
    place.project === null
      ? undefined
      : projectsSnapshot.projects.find((p) => p.id === place.project && p.host === place.host);

  const info = buildSessionInfo({
    tabName: names.get(tab.id) || "Terminal",
    hostId: place.host,
    hostLabel,
    project,
    projectId: place.project,
    panes,
    focusedPaneId: tab.focused,
  });

  const handleClose = onClose ?? (() => shell.tabs.showSessionInfo(undefined));

  return (
    <Dialog
      size="sm"
      className="tm-workspace-dialog"
      title={info.title}
      description={`${info.runtime}, ${project ? `${project.name} on ` : ""}${info.host}`}
      onClose={handleClose}
      footer={
        <Button data-autofocus onClick={handleClose}>
          Close
        </Button>
      }
    >
      <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-[13px]">
        <dt className="text-muted">Host</dt>
        <dd className="min-w-0 break-words">{info.host}</dd>
        <dt className="text-muted">Project</dt>
        <dd className="min-w-0 break-words">{info.project}</dd>
        {info.projectOrigin !== undefined && (
          <>
            <dt className="text-muted">Project origin</dt>
            <dd className="min-w-0 break-words">{info.projectOrigin}</dd>
          </>
        )}
        {info.tabOrigin !== undefined && (
          <>
            <dt className="text-muted">Origin</dt>
            <dd className="min-w-0 break-words">{info.tabOrigin}</dd>
          </>
        )}
        <dt className="text-muted">Runtime</dt>
        <dd className="min-w-0 break-words">{info.runtime}</dd>
        {info.lifecycle !== undefined && (
          <>
            <dt className="text-muted">Lifecycle</dt>
            <dd className="min-w-0 break-words">{info.lifecycle}</dd>
          </>
        )}
      </dl>

      <AgentSessionInfo shell={shell} tab={tab} />

      <h3 className="mt-4 mb-1.5 text-[12px] font-semibold tracking-wide text-muted uppercase">
        Panes
      </h3>
      <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-[13px]">
        {info.panes.map((pane) => (
          <Fragment key={pane.id}>
            <dt className="text-muted">Pane {pane.number}</dt>
            <dd className="min-w-0 break-words">
              <div>
                {pane.label}: {pane.status}
              </div>
              <div className="text-muted">Working directory: {pane.cwd}</div>
            </dd>
          </Fragment>
        ))}
      </dl>

      <AgentModeInfo shell={shell} paneId={tab.focused} />

      {info.survival.length > 0 && (
        <>
          <h3 className="mt-4 mb-1.5 text-[12px] font-semibold tracking-wide text-muted uppercase">
            Survival
          </h3>
          <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-[13px]">
            {info.survival.map((row) => (
              <Fragment key={row.event}>
                <dt className="text-muted">{row.event}</dt>
                <dd className="min-w-0 break-words">{row.outcome}</dd>
              </Fragment>
            ))}
          </dl>
        </>
      )}
    </Dialog>
  );
}
