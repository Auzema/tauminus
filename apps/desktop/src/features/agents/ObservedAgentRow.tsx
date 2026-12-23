// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// One run found in an ordinary terminal, as the Agents list shows it beside
// the managed rows (ADR 0051). It focuses its pane and explains where it
// comes from; it has no menu, so it offers no send, cancel, restart,
// resume, notification or read mark.

import { memo, useCallback, useId, useSyncExternalStore } from "react";

import type { Workbench } from "@/app/workbench.ts";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { cx } from "@/design/cx.ts";
import { AgentMark, Offline } from "@/design/icons.tsx";
import { paneIds } from "@/features/workspace/layout.ts";
import { cliName, statusLabel } from "./agents-list.ts";
import { AgentStatusIcon } from "./AgentStatusIcon.tsx";
import { type ObservedRun, type RunTarget, observedDetail, refOf } from "./live-runs.ts";
import { activateRun } from "./run-activation.ts";

/**
 * The name the list gives an observed run: its tab's shown name, which keeps
 * a name the user gave the tab, and the pane's own name or number when the
 * tab has more than one pane, so two panes of one tab read apart.
 */
export function observedRunName(shell: Workbench, run: ObservedRun): string {
  const tabName = shell.tabNames.nameOf(run.tabId) || "Terminal";
  const tab = shell.workspace.tab(run.tabId);
  const panes = tab ? paneIds(tab.root) : [];
  if (panes.length < 2) return tabName;
  const where = shell.workspace.paneName(run.pane) ?? `pane ${panes.indexOf(run.pane) + 1}`;
  return `${tabName}, ${where}`;
}

export const ObservedAgentRow = memo(function ObservedAgentRow({
  run,
  rowId,
  shell,
  phone,
  openRun,
}: {
  run: ObservedRun;
  rowId: string;
  shell: Workbench;
  phone: boolean;
  /** Focuses the run's pane and puts the surface away; a plain focus by default. */
  openRun?: (target: RunTarget) => void;
}) {
  const descriptionId = useId();
  const subscribeNames = useCallback(
    (listener: () => void) => {
      const stopNames = shell.tabNames.subscribe(listener);
      const stopWorkspace = shell.workspace.subscribe(listener);
      return () => {
        stopNames();
        stopWorkspace();
      };
    },
    [shell],
  );
  const session = useSyncExternalStore(subscribeNames, () => observedRunName(shell, run));
  const { row } = run;
  const cli = cliName(row.cliId);
  const detail = observedDetail(row);
  const nameParts = [session, `${cli}, found in terminal`, statusLabel(row)];
  if (row.stale) nameParts.push("Last known");
  const button = (
    <button
      type="button"
      data-flyout-row
      data-observed-row={row.observationId}
      data-tip-side={phone ? undefined : "right"}
      data-tip={phone ? undefined : detail}
      aria-label={nameParts.join(". ")}
      aria-describedby={descriptionId}
      onClick={() => {
        const target: RunTarget = { kind: "observed", ref: refOf(row) };
        if (openRun) openRun(target);
        else activateRun(shell, target);
      }}
      className={cx(
        "flex min-w-0 flex-1 gap-2 text-left outline-none focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-focus-border",
        !phone && "min-h-[42px] items-center rounded-(--tm-row-radius) px-2 leading-[15px]",
        phone && "items-center",
      )}
    >
      <span className={cx("inline-flex shrink-0 text-muted", !phone && "mt-0.5")} aria-hidden>
        <AgentIcon agent={cli} fallback={<AgentMark className="size-4" aria-hidden />} />
      </span>
      <span className={cx("flex min-w-0 flex-1 flex-col", !phone && "gap-px")}>
        <span className={cx("truncate font-medium", !phone && "text-[13px] text-foreground")}>
          {session}
        </span>
        <span className={cx("truncate text-muted", !phone && "text-[11px]")}>
          {cli}, found in terminal
        </span>
      </span>
      {phone && row.stale && (
        <span className="shrink-0 text-[length:var(--tm-fs-sm)] text-muted">last known</span>
      )}
      <span className="inline-flex shrink-0 items-center gap-1">
        {!phone && row.stale && <Offline className="size-[11px]" aria-hidden />}
        <AgentStatusIcon status={{ kind: "observed", row }} />
      </span>
      <span id={descriptionId} className="sr-only">
        {detail}
      </span>
    </button>
  );
  if (phone)
    return (
      <li id={rowId} className="tm-phone-agent-row">
        <div className="tm-agent-row-front">
          <div className="tm-agent-row-touch">{button}</div>
        </div>
      </li>
    );
  return (
    <li
      id={rowId}
      className="group relative mx-1 flex items-center rounded-(--tm-row-radius) hover:bg-hover"
    >
      {button}
    </li>
  );
});
