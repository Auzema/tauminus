// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useMemo, useState, useSyncExternalStore } from "react";

import type { Workbench } from "@/app/workbench.ts";
import { IconButton } from "@/design/Button.tsx";
import { AsksInput, TerminalMark } from "@/design/icons.tsx";
import { type MenuEntry, Menu, useMenu } from "@/design/Menu.tsx";
import { activateRun } from "@/features/agents/run-activation.ts";
import { type AttentionTarget, tabAttention } from "./AgentTabStatus.tsx";
import { paneIds } from "./layout.ts";
import type { Tab } from "./workspace.ts";

const NO_ATTENTION = "No agent in another pane needs input now";

/** The words of the button for `count` runs in other panes that need input. */
export function attentionLabel(count: number, only: string | undefined): string {
  return count === 1 && only ? `Go to ${only}` : `${count} agents in other panes need input`;
}

/** What a tab's description says of the runs in its other panes that need input. */
export function attentionDescription(targets: readonly AttentionTarget[]): string | undefined {
  if (targets.length === 0) return undefined;
  return targets.length === 1 ? targets[0]!.label : attentionLabel(targets.length, undefined);
}

/**
 * The runs in the tab's other panes that need input, kept current as the
 * panes, their sessions, the agents list and the observed runs change.
 */
export function useTabAttention(shell: Workbench, tab: Tab): AttentionTarget[] {
  const subscribe = useCallback(
    (listener: () => void) => {
      const stops = paneIds(tab.root).flatMap((id) => {
        const terminal = shell.workspace.terminal(id);
        return terminal ? [terminal.subscribe(listener), terminal.subscribeSpec(listener)] : [];
      });
      stops.push(shell.agentSessions?.subscribe(listener) ?? (() => {}));
      stops.push(shell.observedRuns.subscribe(listener));
      stops.push(shell.workspace.subscribe(listener));
      return () => {
        for (const stop of stops) stop();
      };
    },
    [shell, tab.root],
  );
  // A plain text, so React sees a change of the targets or their words.
  const key = useSyncExternalStore(subscribe, () =>
    tabAttention(shell, tab)
      .map((target) => `${target.id}\u0000${target.label}`)
      .join("\u0001"),
  );
  return useMemo(() => (key === "" ? [] : tabAttention(shell, tab)), [key, shell, tab]);
}

/**
 * A tab's way to the runs in its other panes that need input: one goes
 * straight to its pane; several open a chooser. Each pick checks its run
 * again, so a run that ended or was replaced while the chooser was open
 * moves no focus. Shown while there is one, while its chooser is open, and
 * while it holds focus.
 */
export function TabAttention({
  shell,
  tab,
  targets,
  tabName,
  tabIndex,
  className,
}: {
  shell: Workbench;
  tab: Tab;
  /** {@link useTabAttention} for this tab. */
  targets: readonly AttentionTarget[];
  tabName: string;
  tabIndex: number;
  className?: string;
}) {
  const menu = useMenu();
  const [focused, setFocused] = useState(false);
  // Kept while it holds focus, so focus never drops to the page when the last run stops waiting.
  if (targets.length === 0 && !menu.at && !focused) return null;
  const label =
    targets.length === 0 ? NO_ATTENTION : attentionLabel(targets.length, targets[0]?.label);
  const items: MenuEntry[] =
    targets.length === 0
      ? [{ label: "Go to agent", icon: <TerminalMark />, reason: NO_ATTENTION }]
      : targets.map((target) => ({
          label: target.label,
          icon: <TerminalMark />,
          run: () => activateRun(shell, target.target),
        }));
  return (
    <>
      <IconButton
        size="sm"
        tabIndex={tabIndex}
        className={className}
        label={label}
        icon={
          <AsksInput
            weight="fill"
            className={targets.length > 0 ? "text-status-attention" : "text-faint"}
          />
        }
        data-tab-attention={targets.length}
        disabled={targets.length === 0 && !menu.at}
        onFocus={() => setFocused(true)}
        onBlur={() => setFocused(false)}
        aria-haspopup={targets.length > 1 || menu.at ? "menu" : undefined}
        aria-expanded={targets.length > 1 || menu.at ? menu.at !== null : undefined}
        onClick={(event) => {
          // Read again at the click: the list may have changed since the render.
          const now = tabAttention(shell, tab);
          if (now.length === 1 && !menu.at) activateRun(shell, now[0]!.target);
          else if (now.length > 1 || menu.at) menu.openAt(event.currentTarget);
        }}
      />
      {menu.at && (
        <Menu
          x={menu.at.x}
          y={menu.at.y}
          compact
          label={`Agents that need input in ${tabName}`}
          items={items}
          onClose={menu.close}
          opener={menu.at.opener}
        />
      )}
    </>
  );
}
