// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useCallback, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { inputKindText, type ListedAgent } from "@/features/agents/agents-list.ts";
import { isHiddenCodePoint, visibleText } from "@/features/terminal/visible-text.ts";
import { tabAgentStatus } from "./AgentTabStatus.tsx";
import { paneIds } from "./layout.ts";
import type { Tab } from "./workspace.ts";

const sources = {
  hook: "Agent hook",
  osc7501: "OSC 7501",
  screen: "Screen rules",
  process: "Process only",
  weak: "Terminal notification",
} as const;

function time(ms: number | null | undefined) {
  if (ms == null || !Number.isFinite(ms)) return "Not recorded";
  const date = new Date(ms);
  return Number.isNaN(date.valueOf()) ? (
    "Not recorded"
  ) : (
    <time dateTime={date.toISOString()}>{date.toISOString()}</time>
  );
}

function fields(label: string, value: React.ReactNode) {
  return (
    <>
      <dt className="text-muted">{label}</dt>
      <dd className="min-w-0 break-words">{value}</dd>
    </>
  );
}

const MAX_FIELD_SHOWN = 256;
const MAX_EVIDENCE_SHOWN = 512;

function evidenceText(text: string): string {
  let shown = "";
  let count = 0;
  for (const char of text) {
    const code = char.codePointAt(0) ?? 0;
    if (/[\p{Cc}\p{Cf}]/u.test(char) || isHiddenCodePoint(code)) continue;
    shown += char;
    count += 1;
    if (count >= MAX_EVIDENCE_SHOWN) break;
  }
  return shown;
}

type Report = NonNullable<ListedAgent["explanation"]>["confirmed"];

function Evidence({ report }: { report: Report }) {
  return (
    <>
      <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-[13px]">
        {fields("Source", sources[report.source])}
        {fields(
          "Matched rule",
          report.rule === null ? "None" : visibleText(report.rule, MAX_FIELD_SHOWN),
        )}
        {fields("Rule set version", report.version ?? "None")}
        {fields("Observed", time(report.observedMs))}
      </dl>
      <pre aria-label="Evidence" className="my-2 whitespace-pre-wrap break-words text-[13px]">
        {evidenceText(report.text)}
      </pre>
    </>
  );
}

export function AgentSessionInfo({ shell, tab }: { shell: Workbench; tab: Tab }) {
  const subscribe = useCallback(
    (listener: () => void) => {
      const stops = [
        shell.runtimeTabs.subscribe(listener),
        shell.agentSessions?.subscribe(listener),
      ];
      for (const id of paneIds(tab.root)) {
        const pane = shell.workspace.terminal(id);
        stops.push(pane?.subscribe(listener), pane?.subscribeSpec(listener));
      }
      return () => {
        for (const stop of stops) stop?.();
      };
    },
    [shell, tab.root],
  );
  const status = useSyncExternalStore(subscribe, () =>
    tabAgentStatus(shell, tab, shell.getState().maximized === tab.id),
  );
  if (!status) return null;
  const row = status.kind === "row" ? status.row : undefined;
  const evidence = row?.explanation;
  const kind = inputKindText(row?.inputKind ?? null);
  const activity =
    status.kind === "placeholder"
      ? status.word
      : status.row.activity === "needsInput"
        ? kind
          ? `Needs input (${kind})`
          : "Needs input"
        : status.row.activity[0]!.toUpperCase() + status.row.activity.slice(1);
  const result = row?.result;
  return (
    <section aria-label="Agent status" className="mt-3">
      <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1 text-[13px]">
        {fields("Activity", activity)}
        {fields(
          "Last result",
          result
            ? result[0]!.toUpperCase() + result.slice(1) + (row?.unseen ? ", not opened yet" : "")
            : "None",
        )}
        {evidence?.cause && fields("Cause", visibleText(evidence.cause, MAX_FIELD_SHOWN))}
        {fields("Changed", time(row?.changedMs))}
        {fields("Last confirmed", time(row?.source ? row.confirmedMs : null))}
        {row?.stale && fields("Freshness", "Cached")}
      </dl>
      <h3 className="mt-4 mb-1.5 text-[12px] font-semibold tracking-wide text-muted uppercase">
        Explain status
      </h3>
      {evidence ? (
        <Evidence report={evidence.confirmed} />
      ) : (
        <p className="text-[13px] text-muted">
          No status source recorded for this session. Status shows Unknown until one reports.
        </p>
      )}
      {evidence?.disagreement && (
        <>
          <h4 className="my-2 text-[13px] font-semibold">Newer report from a lower source</h4>
          <Evidence report={evidence.disagreement} />
        </>
      )}
    </section>
  );
}
