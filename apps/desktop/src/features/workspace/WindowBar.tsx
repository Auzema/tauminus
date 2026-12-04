// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useSyncExternalStore } from "react";

import type { AppShell } from "@/app/shell.ts";
import { cx } from "@/design/cx.ts";

/**
 * The window switcher of a tmux session with more windows than fit as panes:
 * it picks the window the tab shows. Output per window is kept by tmux, so a
 * window that is shown again draws what it showed before.
 */
export function WindowBar({ shell, tabId }: { shell: AppShell; tabId: string }) {
  const bars = useSyncExternalStore(shell.runtimeTabs.subscribe, shell.runtimeTabs.getBars);
  const bar = bars.get(tabId);
  if (!bar) return null;
  return (
    <div
      role="tablist"
      aria-label={`tmux windows in ${bar.label}`}
      data-testid="window-bar"
      className="mb-1 flex min-w-0 shrink-0 items-center gap-1 overflow-x-auto rounded-[var(--tm-radius)] border border-line bg-surface-1 px-2 py-1 text-xs"
    >
      <span className="shrink-0 pr-1 text-muted">{bar.windows.length} windows</span>
      {bar.windows.map((w) => (
        <button
          key={w.window}
          type="button"
          role="tab"
          aria-selected={bar.active === w.window}
          data-window={w.window}
          className={cx(
            "shrink-0 rounded px-2 py-0.5 outline-none focus-visible:ring-2 focus-visible:ring-focus-border",
            bar.active === w.window
              ? "bg-terminal text-foreground"
              : "text-muted hover:bg-hover hover:text-foreground",
          )}
          onClick={() => {
            shell.runtimeTabs.switchWindow(tabId, w.window);
            shell.focusActivePane();
          }}
        >
          <span className="font-mono">{w.window}</span> {w.name}
        </button>
      ))}
    </div>
  );
}
