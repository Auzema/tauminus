// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { mostUrgent } from "@/features/terminal/activity.ts";
import { paneIds } from "./layout.ts";
import type { Tab } from "./workspace.ts";

export const TAB_ACTIVITY_LABEL = {
  unread: "New output",
  waiting: "Asks for input",
  error: "Error",
} as const;

/** The same mark for an offscreen session in the strip and the activity popover. */
export function useTabActivity(shell: Workbench, tab: Tab) {
  const { workspace } = shell;
  const subscribePanes = useCallback(
    (listener: () => void) => {
      const stops = paneIds(tab.root).map((id) => workspace.terminal(id)?.subscribe(listener));
      return () => {
        for (const stop of stops) stop?.();
      };
    },
    [workspace, tab.root],
  );
  const fromWindow = useSyncExternalStore(
    shell.subscribe,
    () => shell.getState().unshownWindowActivity.get(tab.id) ?? "idle",
  );
  const fromPanes = useSyncExternalStore(subscribePanes, () =>
    mostUrgent(paneIds(tab.root).map((id) => workspace.terminal(id)?.getActivity() ?? "idle")),
  );
  return mostUrgent([fromWindow, fromPanes]);
}
