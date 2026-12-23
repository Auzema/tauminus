// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { AgentsList, AgentGrouping } from "@/features/agents/AgentsRegion.tsx";
import type { AgentRowView } from "@/ipc/agents.ts";
import type { RunTarget } from "@/features/agents/live-runs.ts";
import { inputCountLabel } from "@/features/agents/agents-list.ts";
import type { AgentsStore } from "@/features/agents/agents-store.ts";

import { Flyout } from "./Flyout.tsx";

interface AgentsFlyoutProps {
  store: AgentsStore;
  shell: Workbench;
  /** The rail button that opened it: the flyout sits beside it and gives it focus back. */
  opener: HTMLElement;
  /** Opens a row; a successful open closes the flyout through the owner's dismiss. */
  open: (row: AgentRowView) => void;
  /** Focuses an observed run's pane; a successful focus closes the flyout too. */
  openRun?: (target: RunTarget) => void;
  /** How many sessions are waiting for input, shown in the head when above 0. */
  needsInput: number;
  /** Shows the full sidebar with the Agents region expanded, then closes. */
  onPin: () => void;
  /** `refocus` is true when focus should go back to the opener. */
  onClose: (refocus: boolean) => void;
  /** Called when the flyout goes away while it holds focus and nothing took it. */
  onFocusLost?: () => void;
}

/**
 * The Agents sessions of every host beside the rail button (spec 7.4-R6). It
 * shows no search and no filter (9.2); a row opens its session, and a row's
 * menu is a portal outside the dialog, so using it keeps the flyout open.
 */
export function AgentsFlyout({
  store,
  shell,
  opener,
  open,
  openRun,
  needsInput,
  onPin,
  onClose,
  onFocusLost,
}: AgentsFlyoutProps) {
  const { byHost } = useSyncExternalStore(store.subscribeChrome, store.getChrome);
  const canPin = useSyncExternalStore(
    shell.settings.subscribeApp,
    () => shell.settings.agentsRegion,
  );

  return (
    <Flyout
      label="Agent sessions on all hosts"
      opener={opener}
      onClose={onClose}
      onFocusLost={onFocusLost}
      onPin={canPin ? onPin : undefined}
      heading={
        <>
          <strong className="min-w-0 flex-1 truncate font-mono text-sm font-semibold tracking-[0.06em] text-faint uppercase">
            Agents
          </strong>
          {needsInput > 0 && (
            <span className="shrink-0 text-xs text-status-attention">
              {inputCountLabel(needsInput)}
            </span>
          )}

          <AgentGrouping store={store} byHost={byHost} />
        </>
      }
    >
      {(menuId) => (
        <AgentsList
          byHost={byHost}
          store={store}
          shell={shell}
          open={open}
          {...(openRun ? { openRun } : {})}
          menuId={menuId}
        />
      )}
    </Flyout>
  );
}
