// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The dialogs a tab opens: the question before closing it or one of its
// panes, and its Session info. Both follow the shell's state, so a key, the
// menu, the strip's buttons and a middle click open the same ones.

import { useSyncExternalStore } from "react";

import { Button } from "@/design/Button.tsx";
import { Dialog } from "@/design/Dialog.tsx";
import type { TerminalController, TerminalStatus } from "@/features/terminal/controller.ts";
import type { AppShell } from "@/app/shell.ts";

import { RemoveSessionMapping } from "@/features/hosts/AssignSessionDialog.tsx";
import { sessionKey, type InventoryStore } from "@/features/hosts/inventory-store.ts";

import { paneIds } from "./layout.ts";

export function TabDialogs({ shell }: { shell: AppShell }) {
  const { closing, sessionInfo } = useSyncExternalStore(shell.subscribe, shell.getState);
  const names = useSyncExternalStore(shell.tabNames.subscribe, shell.tabNames.getSnapshot);
  const { tabs } = useSyncExternalStore(shell.workspace.subscribe, shell.workspace.getSnapshot);
  const closingTab = closing && tabs.find((t) => t.id === closing.tabId);
  const closingPane =
    closing?.paneId === undefined ? undefined : shell.workspace.terminal(closing.paneId);
  const infoTab = sessionInfo === undefined ? undefined : tabs.find((t) => t.id === sessionInfo);
  return (
    <>
      {closing && closingTab && (
        <Dialog
          size="sm"
          destructive
          title={
            closing.paneId === undefined
              ? `Close ${names.get(closingTab.id) || "Terminal"}?`
              : `Close the ${paneLabel(closingPane)} pane?`
          }
          description={shell.placeLabel(closingTab)}
          onClose={() => shell.answerCloseTab(false)}
          footer={
            <>
              <Button onClick={() => shell.answerCloseTab(false)}>Cancel</Button>
              <Button
                variant={closing.impact.ends || closing.impact.closesPort ? "danger" : "primary"}
                onClick={() => shell.answerCloseTab(true)}
              >
                {closing.impact.ends
                  ? "End process"
                  : closing.impact.closesPort
                    ? "Close port"
                    : closing.paneId === undefined
                      ? "Close tab"
                      : "Close pane"}
              </Button>
            </>
          }
        >
          {closing.impact.lines.map((line) => (
            <p key={line}>{line}</p>
          ))}
        </Dialog>
      )}
      {infoTab && (
        <Dialog
          size="sm"
          title="Session info"
          description={names.get(infoTab.id) || "Terminal"}
          onClose={() => shell.showSessionInfo(undefined)}
          footer={
            <Button variant="primary" onClick={() => shell.showSessionInfo(undefined)}>
              Done
            </Button>
          }
        >
          <dl className="grid grid-cols-[auto_1fr] gap-x-4 gap-y-1.5 text-[13px]">
            <dt className="text-muted">Runs on</dt>
            <dd className="min-w-0 break-words">{shell.placeLabel(infoTab)}</dd>
            {paneIds(infoTab.root).map((id, index) => {
              const terminal = shell.workspace.terminal(id);
              return <PaneInfo key={id} terminal={terminal} number={index + 1} />;
            })}
          </dl>
          {shell.inventory && (
            <TabMapping shell={shell} tabId={infoTab.id} inventory={shell.inventory} />
          )}
        </Dialog>
      )}
    </>
  );
}

function TabMapping({
  shell,
  tabId,
  inventory,
}: {
  shell: AppShell;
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

function PaneInfo({
  terminal,
  number,
}: {
  terminal: TerminalController | undefined;
  number: number;
}) {
  const status = useSyncExternalStore(
    (listener) => terminal?.subscribe(listener) ?? (() => {}),
    () => terminal?.getStatus(),
  );
  const label = paneLabel(terminal);
  return (
    <>
      <dt className="text-muted">Pane {number}</dt>
      <dd className="min-w-0 break-words">
        {label}: {status ? statusText(status) : "Closed"}
      </dd>
    </>
  );
}

/** What a pane is called: its title, else what runs in it. O(1). */
function paneLabel(terminal: TerminalController | undefined): string {
  return terminal ? terminal.title || terminal.defaultTitle : "Terminal";
}

/** A pane's state in words. O(1). */
export function statusText(status: TerminalStatus): string {
  switch (status.kind) {
    case "starting":
      return "Starting";
    case "running":
      return "Running";
    case "exited":
      return status.code === null ? "Ended" : `Ended with code ${status.code}`;
    case "cached":
      return "Cached";
    case "failed":
    default:
      return `Failed: ${status.message}`;
  }
}
