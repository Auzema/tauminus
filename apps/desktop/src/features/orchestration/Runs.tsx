// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type ReactNode, useEffect, useRef, useState } from "react";
import { uniqueKeys } from "@/design/cx.ts";
import { Button, Field, Select } from "@/design/index.ts";
import { Textarea } from "@/design/Field.tsx";
import { AgentIcon } from "@/design/BrandMark.tsx";
import {
  AgentMark,
  CheckCircle,
  Failed,
  Refresh,
  SendTo,
  ShowDiff,
  Stop,
} from "@/design/icons.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import {
  listOrchestras,
  sendOrchestra,
  stopOrchestra,
  type OrchestraRun,
  type OrchestraNode,
  type OrchestraPhase,
} from "@/ipc/orchestra.ts";
import { hasNativeWindow } from "@/ipc/lifecycle.ts";
import { agentName, maxTask, roleName, taskIssue, type Destination } from "./plan.ts";
import { WorkerTerminal } from "./WorkerTerminal.tsx";

function live(node: OrchestraNode) {
  return node.phase === "running" || node.phase === "queued" || node.phase === "retrying";
}

export function active(run: OrchestraRun) {
  return live(run.parent) || run.workers.some(live);
}

const status: Record<OrchestraPhase, string> = {
  running: "Running",
  queued: "Queued",
  retrying: "Retrying",
  stopped: "Stopped",
  completed: "Completed",
  failed: "Failed",
};

export function useRuns() {
  const [runs, setRuns] = useState<OrchestraRun[]>([]);
  const [error, setError] = useState("");
  const [list, setList] = useState(() => listOrchestras);
  const [loading, setLoading] = useState(true);

  // At most one poll at a time. A fresh action invalidates the old response.
  useEffect(() => {
    let disposed = false;
    let timer: number | undefined;
    async function poll() {
      try {
        const response = await list();
        if (disposed) return;
        setRuns(response);
        setLoading(false);
        setError("");
        const busy = response.some(active);
        if (busy || hasNativeWindow())
          timer = window.setTimeout(() => void poll(), busy ? 1000 : 3500);
      } catch (reason) {
        if (disposed) return;
        setError(messageOf(reason));
        setLoading(false);
      }
    }
    void poll();
    return () => {
      disposed = true;
      window.clearTimeout(timer);
    };
  }, [list]);

  return {
    runs,
    error,
    loading,
    refresh: () => {
      setLoading(true);
      setList(() => () => listOrchestras());
    },
  };
}

type RunsState = ReturnType<typeof useRuns>;

function Diff({ patch }: { patch: string }) {
  if (!patch) return <p className="orchestra-hint">No diff reported.</p>;
  const lines = patch.split("\n");
  const keys = uniqueKeys(lines);
  return (
    <pre className="orchestra-output tm-scroll-page">
      {lines.map((line, i) => (
        <span
          key={keys[i]}
          data-change={line.startsWith("+") ? "add" : line.startsWith("-") ? "delete" : undefined}
        >
          {line}
          {"\n"}
        </span>
      ))}
    </pre>
  );
}

function Location({ node }: { node: OrchestraNode }) {
  return <p className="orchestra-path">{[node.branch, node.path].filter(Boolean).join("  ")}</p>;
}

function Result({ node, diff }: { node: OrchestraNode; diff: boolean }) {
  return (
    <>
      <Location node={node} />
      {node.endedMs !== undefined && (
        <p className="orchestra-hint">
          Duration {Math.max(0, (node.endedMs - node.startedMs) / 1000).toFixed(1)}s
        </p>
      )}
      {node.error && <p className="orchestra-error">{node.error}</p>}
      {diff ? (
        <Diff patch={node.diff} />
      ) : node.output ? (
        <pre className="orchestra-output tm-scroll-page">{node.output}</pre>
      ) : (
        <p className="orchestra-hint">
          {live(node) ? "Waiting for a result…" : "No output reported."}
        </p>
      )}
    </>
  );
}

// A parent can submit more than one batch. Keep its task numbers on every view.
function memberLabel(node: OrchestraNode, index: number) {
  const task = /^worker-([1-9][0-9]*)$/u.exec(node.id)?.[1];
  return roleName(index && task ? Number(task) : index);
}

function RunMembers({
  targets,
  hosts,
  index,
  select,
  extra,
}: {
  targets: OrchestraNode[];
  hosts: Destination[];
  index: number;
  select: (index: number) => void;
  extra: ReactNode[];
}) {
  const tree = useRef<HTMLOListElement>(null);
  useEffect(() => {
    const current = tree.current?.querySelector<HTMLElement>("[aria-current]");
    if (current && index >= 0) current.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [index]);
  return (
    <ol ref={tree} className="orchestra-tree" aria-label="Parent and workers">
      {targets.map((target, i) => {
        const name = agentName(target);
        const host = hosts.find((h) => h.id === target.hostId);
        return (
          <li key={target.id}>
            <button
              type="button"
              aria-current={i === index ? "true" : undefined}
              onClick={() => select(i)}
            >
              <AgentIcon agent={name} fallback={<AgentMark />} size={18} />
              <span className="flex min-w-0 flex-col">
                <span className="text-[length:var(--tm-fs-xs)] text-muted">
                  {memberLabel(target, i)}
                </span>
                <strong>{name}</strong>
                <span className="truncate text-muted">{host?.name ?? "Missing host"}</span>
              </span>
              {extra[i]}
            </button>
          </li>
        );
      })}
    </ol>
  );
}

function RunDetails({
  run,
  hosts,
  refresh,
  initialNode,
}: {
  initialNode: number;
  run: OrchestraRun;
  hosts: Destination[];
  refresh: () => void;
}) {
  const [selection, setIndex] = useState(initialNode);
  const [compare, setCompare] = useState(false);
  const [view, setView] = useState<"auto" | "result" | "diff" | "history">("auto");
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [pending, setPending] = useState<"send" | "stop">();
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const busy = useRef(false);
  const nodes = [run.parent, ...run.workers];
  const node = nodes[selection] ?? run.parent;
  const index = node === run.parent ? 0 : selection;
  const worker = index > 0;
  const hasTerminal = !compare && worker && node.terminal;
  const terminal = hasTerminal && (live(node) ? view === "auto" : view === "history");
  const diff = view === "diff";
  const message = drafts[node.id] ?? "";
  const sendReason = active(run)
    ? "Wait for the run to finish before sending a follow-up."
    : taskIssue(message) || (!message.trim() ? "Enter a message." : "");
  const eventKeys = uniqueKeys(node.events);

  async function act(kind: "stop" | "send", all = false) {
    if (busy.current || (kind === "send" && sendReason)) return;
    busy.current = true;
    setPending(kind);
    setNotice("");
    setError("");
    try {
      if (kind === "send") {
        await sendOrchestra(run.id, node.id, message.trim());
        setDrafts((previous) => ({ ...previous, [node.id]: "" }));
        setNotice("Message sent to " + memberLabel(node, index) + ".");
      } else {
        await stopOrchestra(run.id, all ? undefined : node.id);
        setNotice(
          all
            ? "Stop requested for this run."
            : "Stop requested for " + memberLabel(node, index) + ".",
        );
      }
      refresh();
    } catch (reason) {
      setError(messageOf(reason));
    } finally {
      busy.current = false;
      setPending(undefined);
    }
  }
  return (
    <div
      className="orchestra-layout"
      data-terminals={run.workers.some((w) => w.terminal) || undefined}
    >
      <aside className="orchestra-sidebar tm-scroll-page">
        <RunMembers
          targets={nodes}
          hosts={hosts}
          index={compare ? -1 : index}
          select={(i) => {
            setIndex(i);
            setCompare(false);
            setView("auto");
          }}
          extra={nodes.map((item) => {
            return (
              <span key={item.id} className="orchestra-state" data-phase={item.phase}>
                {item.phase === "completed" ? (
                  <CheckCircle />
                ) : item.phase === "failed" ? (
                  <Failed />
                ) : null}
                {status[item.phase]}
              </span>
            );
          })}
        />
        <Button aria-pressed={compare} onClick={() => setCompare(!compare)} icon={<ShowDiff />}>
          {compare ? "Back to agent" : "Compare results"}
        </Button>
        {active(run) && (
          <Button
            variant="danger"
            icon={<Stop />}
            disabled={!!pending}
            onClick={() => void act("stop", true)}
          >
            Stop run
          </Button>
        )}
      </aside>
      <section
        className="orchestra-page tm-scroll-page"
        key={compare ? "compare" : node.id}
        aria-label={compare ? "Compare results" : "Agent results"}
      >
        <div className="flex flex-wrap items-center justify-between gap-2">
          <h3>
            {compare ? "Compare results" : memberLabel(node, index) + " / " + agentName(node)}
          </h3>
          <div className="flex flex-wrap items-center gap-2">
            <div className="orchestra-toggle">
              {hasTerminal && (
                <Button
                  variant="ghost"
                  size="sm"
                  aria-pressed={terminal}
                  onClick={() => setView(live(node) ? "auto" : "history")}
                >
                  {live(node) ? "Terminal" : "History"}
                </Button>
              )}
              <Button
                variant="ghost"
                size="sm"
                aria-pressed={!terminal && !diff}
                onClick={() => setView("result")}
              >
                Result
              </Button>
              <Button variant="ghost" size="sm" aria-pressed={diff} onClick={() => setView("diff")}>
                Diff
              </Button>
            </div>
            {!compare && worker && live(node) && (
              <Button
                variant="danger"
                size="sm"
                icon={<Stop />}
                disabled={!!pending}
                onClick={() => void act("stop")}
              >
                Stop worker
              </Button>
            )}
          </div>
        </div>
        {!terminal && <p className="whitespace-pre-wrap">{run.prompt}</p>}
        {error && (
          <p role="alert" className="orchestra-error">
            {error}
          </p>
        )}
        {notice && (
          <p aria-live="polite" className="orchestra-hint">
            {notice}
          </p>
        )}
        {compare ? (
          <div className="orchestra-comparison">
            {nodes.map((item, i) => (
              <section
                key={item.id}
                aria-label={memberLabel(item, i) + " comparison"}
                className="min-w-0 space-y-2"
              >
                <strong>
                  {memberLabel(item, i)} / {agentName(item)}
                </strong>
                <p className="orchestra-hint">
                  {hosts.find((h) => h.id === item.hostId)?.name} / {item.model || "CLI default"} /{" "}
                  {status[item.phase]}
                </p>
                <Result node={item} diff={diff} />
              </section>
            ))}
          </div>
        ) : (
          <>
            <p className="orchestra-hint">
              {[
                hosts.find((h) => h.id === node.hostId)?.name ?? "Missing host",
                node.model || "CLI default",
                node.profile,
                status[node.phase],
              ]
                .filter(Boolean)
                .join(" / ")}
            </p>
            {terminal ? (
              <>
                <Location node={node} />
                <WorkerTerminal
                  runId={run.id}
                  nodeId={node.id}
                  live={live(node)}
                  onFinish={() => {
                    setView("result");
                    refresh();
                  }}
                />
              </>
            ) : (
              <>
                {node.task && <p className="whitespace-pre-wrap">{node.task}</p>}
                {node.events.length > 0 && (
                  <ol className="orchestra-events tm-scroll-page" aria-label="Agent activity">
                    {node.events.map((event, i) => (
                      <li key={eventKeys[i]}>{event}</li>
                    ))}
                  </ol>
                )}
                <Result node={node} diff={diff} />
                <Field
                  label={"Message to " + memberLabel(node, index)}
                  hint={
                    active(run) || taskIssue(message)
                      ? sendReason
                      : "Review the native prompt to send your message and the previous reply to this agent."
                  }
                >
                  {(p) => (
                    <Textarea
                      {...p}
                      rows={2}
                      maxLength={maxTask}
                      value={message}
                      readOnly={pending === "send"}
                      placeholder="Send follow-up instructions"
                      onChange={(e) => setDrafts({ ...drafts, [node.id]: e.currentTarget.value })}
                    />
                  )}
                </Field>
                <div className="flex flex-wrap justify-end gap-2">
                  <Button
                    icon={<SendTo />}
                    variant="primary"
                    busy={pending === "send"}
                    disabled={!!pending || !!sendReason}
                    reason={sendReason}
                    onClick={() => void act("send")}
                  >
                    Send
                  </Button>
                </div>
              </>
            )}
          </>
        )}
      </section>
    </div>
  );
}

export function Runs({
  state,
  selected,
  pick,
  hosts,
  initialNode,
}: {
  initialNode: number;
  state: RunsState;
  selected: string | undefined;
  pick: (id: string) => void;
  hosts: Destination[];
}) {
  const run = state.runs.find((r) => r.id === selected) ?? state.runs[0];
  const start = selected !== undefined && selected !== run?.id ? 0 : initialNode;
  return (
    <>
      <div className="orchestra-run-picker">
        <Select
          aria-label="Run"
          describeValue
          placeholder="No runs"
          value={run?.id}
          onChange={pick}
          options={state.runs.map((r) => ({
            value: r.id,
            label:
              new Date(r.parent.startedMs).toLocaleTimeString() + " / " + r.prompt.slice(0, 90),
          }))}
        />
        <Button size="sm" icon={<Refresh />} busy={state.loading} onClick={() => state.refresh()}>
          Refresh
        </Button>
      </div>
      {state.error && (
        <p className="orchestra-error" role="alert">
          {state.error}
        </p>
      )}
      {run ? (
        <RunDetails
          initialNode={start}
          key={JSON.stringify([run.id, start])}
          run={run}
          hosts={hosts}
          refresh={state.refresh}
        />
      ) : (
        !state.loading &&
        !state.error && (
          <div className="orchestra-page tm-scroll-page">
            <h3>No runs yet</h3>
            <p>
              Open New tab → Coding agents and ask your agent to delegate a task using Tauminus.
              Once you approve the request, you can track workers and compare their replies here.
            </p>
          </div>
        )
      )}
    </>
  );
}
