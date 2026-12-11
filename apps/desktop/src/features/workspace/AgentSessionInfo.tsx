// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  useCallback,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { agentKeyId, type AgentKeyView } from "@/ipc/agents.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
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

type AccessState =
  | { kind: "reading" | "retrying" | "inactive" | "active" | "revoking" | "revoked" }
  | { kind: "read-error" | "revoke-error"; message: string };

const accessStatusText: Partial<Record<AccessState["kind"], string>> = {
  retrying: "Checking worktree and worker access…",
  inactive: "Worktree and worker access is inactive.",
  revoked: "Worktree and worker access revoked.",
};

function OrchestrationAccess({ shell, session }: { shell: Workbench; session: AgentKeyView }) {
  const { hostId, instance, runtimeId } = session;
  const [state, setState] = useState<AccessState>({ kind: "reading" });
  const reading = state.kind === "reading" || state.kind === "retrying";
  const action = useRef<HTMLButtonElement>(null);
  const status = useRef<HTMLOutputElement>(null);
  const statusText = accessStatusText[state.kind];
  useEffect(() => {
    if (!reading) return undefined;
    let current = true;
    void shell
      .agents()
      .then((client) => client.orchestrationActive({ hostId, instance, runtimeId }))
      .then(
        (active) => {
          if (current) setState({ kind: active ? "active" : "inactive" });
        },
        (error: unknown) => {
          if (current) setState({ kind: "read-error", message: messageOf(error) });
        },
      );
    return () => {
      current = false;
    };
  }, [shell, hostId, instance, runtimeId, reading]);
  useLayoutEffect(() => {
    if (state.kind === "retrying") status.current?.focus();
    else if (document.activeElement === status.current) action.current?.focus();
  }, [state.kind]);
  const revoke = async () => {
    setState({ kind: "revoking" });
    try {
      await (await shell.agents()).revokeOrchestration(session);
      if (document.activeElement === action.current) status.current?.focus();
      setState({ kind: "revoked" });
    } catch (error) {
      setState({ kind: "revoke-error", message: messageOf(error) });
    }
  };
  return (
    <>
      {(state.kind === "read-error" || state.kind === "revoke-error") && (
        <p role="alert" className="mt-3 text-error">
          {state.kind === "read-error"
            ? "Could not check worktree and worker access."
            : "Could not revoke worktree and worker access."}{" "}
          {state.message}
        </p>
      )}
      {state.kind === "read-error" ? (
        <button
          type="button"
          ref={action}
          className="tm-btn mt-3"
          onClick={() => setState({ kind: "retrying" })}
        >
          Retry checking access
        </button>
      ) : (
        (state.kind === "active" || state.kind === "revoking" || state.kind === "revoke-error") && (
          <button
            type="button"
            ref={action}
            className="tm-btn mt-3"
            aria-disabled={state.kind === "revoking"}
            onClick={() => {
              if (state.kind !== "revoking") void revoke();
            }}
          >
            {state.kind === "revoke-error"
              ? "Retry revoking access"
              : "Revoke worktree and worker access"}
          </button>
        )
      )}
      <output tabIndex={-1} ref={status} className={statusText ? "mt-3 text-[13px]" : "sr-only"}>
        {statusText}
      </output>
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
      {row && row.key.hostId !== null && row.projectId && (
        <OrchestrationAccess key={agentKeyId(row.key)} shell={shell} session={row.key} />
      )}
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
