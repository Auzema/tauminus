// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The Session info modal for a tab (spec 6.4, 10, 25.3): host, project and
// its origin, runtime and version, session and window ids, attach state,
// each pane's working directory and status, and the survival table rows.

import { Fragment, useCallback, useSyncExternalStore } from "react";

import "./workspace-dialogs.css";

import type { RuntimeBars } from "@/app/runtime-tabs.ts";
import type { Workbench } from "@/app/workbench.ts";
import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import { RemoveSessionMapping } from "@/features/hosts/AssignSessionDialog.tsx";
import {
  type InventorySnapshot,
  type InventoryStore,
  sessionKey,
} from "@/features/hosts/inventory-store.ts";

import { AgentModeInfo } from "./AgentModeInfo.tsx";
import { type PaneId, paneIds } from "./layout.ts";
import {
  type RuntimeSessionState,
  type SessionPaneInput,
  buildSessionInfo,
} from "./session-info.ts";
import type { Tab } from "./workspace.ts";
import { AgentSessionInfo } from "./AgentSessionInfo.tsx";

const noop = () => {};
const NO_INVENTORY: InventorySnapshot = new Map();
const noSubscribe = () => noop;
const noSnapshot = () => NO_INVENTORY;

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
      return `${id}:${terminal.title}:${terminal.spec.kind}:${status.kind}:${extra}`;
    })
    .join("\u0000");
}

function readPanes(
  workspace: Workbench["workspace"],
  ids: readonly PaneId[],
  snapshotKey: string,
): SessionPaneInput[] {
  void snapshotKey;
  return ids.map((id) => {
    const terminal = workspace.terminal(id);
    return {
      id,
      label: terminal ? terminal.title || terminal.defaultTitle : "Terminal",
      spec: terminal?.spec,
      status: terminal?.getStatus(),
    };
  });
}

function readRuntime(
  runtimeTabs: Workbench["runtimeTabs"],
  ids: readonly PaneId[],
  snapshotKey: string,
  bars: RuntimeBars,
): RuntimeSessionState | undefined {
  void snapshotKey;
  void bars;
  for (const id of ids) {
    const info = runtimeTabs.runtimeInfo(id);
    if (info) return info;
  }
  return undefined;
}

interface SessionInfoDialogProps {
  shell: Workbench;
  tab: Tab;
  /** Optional runtime snapshot override for standalone testing. */
  runtime?: RuntimeSessionState | undefined;
  onClose?: (() => void) | undefined;
}

export function SessionInfoDialog({ shell, tab, runtime, onClose }: SessionInfoDialogProps) {
  const names = useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getSnapshot);
  const hostsSnapshot = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot);
  const projectsSnapshot = useSyncExternalStore(
    shell.projects.subscribe,
    shell.projects.getSnapshot,
  );
  const inventorySnapshot = useSyncExternalStore(
    shell.inventory?.subscribe ?? noSubscribe,
    shell.inventory?.getSnapshot ?? noSnapshot,
  );
  const bars = useSyncExternalStore(shell.runtimeTabs.subscribe, shell.runtimeTabs.getBars);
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

  const resolvedRuntime = runtime ?? readRuntime(shell.runtimeTabs, ids, paneKey, bars);

  const info = buildSessionInfo({
    tabName: names.get(tab.id) || "Terminal",
    hostId: place.host,
    hostLabel,
    project,
    projectId: place.project,
    panes,
    focusedPaneId: tab.focused,
    runtime: resolvedRuntime,
    inventory: place.host === null ? undefined : inventorySnapshot.get(place.host)?.view,
  });

  const handleClose = onClose ?? (() => shell.tabs.showSessionInfo(undefined));

  return (
    <Dialog
      size="sm"
      className="tm-workspace-dialog"
      title={info.sessionName ?? info.title}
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
        {info.runtimeVersion !== undefined && (
          <>
            <dt className="text-muted">Runtime version</dt>
            <dd className="min-w-0 break-words">{info.runtimeVersion}</dd>
          </>
        )}
        {info.sessionId !== undefined && (
          <>
            <dt className="text-muted">Session ID</dt>
            <dd className="min-w-0 break-words font-mono">{info.sessionId}</dd>
          </>
        )}
        {info.runtimeInstance !== undefined && (
          <>
            <dt className="text-muted">Runtime instance</dt>
            <dd className="min-w-0 break-words font-mono">{info.runtimeInstance}</dd>
          </>
        )}
        {info.attachState !== undefined && (
          <>
            <dt className="text-muted">Attach state</dt>
            <dd className="min-w-0 break-words">{info.attachState}</dd>
          </>
        )}
        {info.lifecycle !== undefined && (
          <>
            <dt className="text-muted">Lifecycle</dt>
            <dd className="min-w-0 break-words">{info.lifecycle}</dd>
          </>
        )}
      </dl>

      <AgentSessionInfo shell={shell} tab={tab} />

      {info.isPersistent && (
        <>
          <h3 className="mt-4 mb-1.5 text-[12px] font-semibold tracking-wide text-muted uppercase">
            Windows
          </h3>
          {info.windows.length > 0 ? (
            <>
              <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-[13px]">
                {info.windows.map((win) => (
                  <Fragment key={win.id}>
                    <dt className="font-mono text-muted">Window {win.id}</dt>
                    <dd className="min-w-0 break-words">
                      <div>
                        {win.name}
                        {win.active ? " (active)" : ""}
                      </div>
                      {win.cwd !== undefined && (
                        <div className="text-muted">Working directory: {win.cwd}</div>
                      )}
                    </dd>
                  </Fragment>
                ))}
              </dl>
              {info.totalWindows > info.windows.length && (
                <p className="mt-1.5 text-xs text-muted">
                  Showing {info.windows.length} of {info.totalWindows} windows
                </p>
              )}
            </>
          ) : (
            <p className="text-[13px] text-muted">Not reported</p>
          )}
        </>
      )}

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
              {pane.windowId !== undefined && (
                <div className="text-muted">
                  Window {pane.windowId}
                  {pane.windowName !== undefined ? `: ${pane.windowName}` : ""}
                </div>
              )}
              <div className="text-muted">Working directory: {pane.cwd}</div>
              {pane.startDir !== undefined && (
                <div className="text-muted">Starting directory: {pane.startDir}</div>
              )}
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
      {shell.inventory && <TabMapping shell={shell} tabId={tab.id} inventory={shell.inventory} />}
    </Dialog>
  );
}

function TabMapping({
  shell,
  tabId,
  inventory,
}: {
  shell: Workbench;
  tabId: string;
  inventory: InventoryStore;
}) {
  const keys = useSyncExternalStore(shell.runtimeTabs.subscribe, shell.runtimeTabs.getTabSessions);
  const views = useSyncExternalStore(inventory.subscribe, inventory.getSnapshot);
  const key = keys.get(tabId);
  if (!key) return null;
  const host = key.slice(0, key.indexOf("\u0000"));
  const session = views
    .get(host)
    ?.view?.sessions.find((s) => sessionKey(host, s.instance, s.id) === key);
  return <RemoveSessionMapping inventory={inventory} host={host} session={session} />;
}
