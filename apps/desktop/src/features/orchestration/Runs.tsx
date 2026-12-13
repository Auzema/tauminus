// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState } from "react";
import { uniqueKeys } from "@/design/cx.ts";
import { Button, Field, Select } from "@/design/index.ts";
import { Textarea } from "@/design/Field.tsx";
import { CheckCircle, Failed, Refresh, SendTo, ShowDiff, Stop } from "@/design/icons.tsx";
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
import { TeamTree } from "./Team.tsx";
import { agentName, maxTask, roleName, taskIssue, type Destination } from "./plan.ts";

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
    refresh: (started?: OrchestraRun) => {
      if (started)
        setRuns((previous) => [started, ...previous.filter((run) => run.id !== started.id)]);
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

function Result({ node, diff }: { node: OrchestraNode; diff: boolean }) {
  return (
    <>
      <p className="orchestra-path">{[node.branch, node.path].filter(Boolean).join("  ")}</p>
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
  const [index, setIndex] = useState(initialNode);
  const [compare, setCompare] = useState(false);
  const [diff, setDiff] = useState(false);
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [pending, setPending] = useState<"send" | "stop">();
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const busy = useRef(false);
  const nodes = [run.parent, ...run.workers];
  const node = nodes[index] ?? run.parent;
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
        setNotice("Message sent to " + roleName(index) + ".");
      } else {
        await stopOrchestra(run.id, all ? undefined : node.id);
        setNotice(
          all ? "Stop requested for this run." : "Stop requested for " + roleName(index) + ".",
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
    <div className="orchestra-layout">
      <aside className="orchestra-sidebar tm-scroll-page">
        <TeamTree
          targets={nodes}
          hosts={hosts}
          index={compare ? -1 : index}
          select={(i) => {
            setIndex(i);
            setCompare(false);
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
          <h3>{compare ? "Compare results" : roleName(index) + " / " + agentName(node)}</h3>
          <div className="orchestra-toggle">
            <Button variant="ghost" size="sm" aria-pressed={!diff} onClick={() => setDiff(false)}>
              Result
            </Button>
            <Button variant="ghost" size="sm" aria-pressed={diff} onClick={() => setDiff(true)}>
              Diff
            </Button>
          </div>
        </div>
        <p className="whitespace-pre-wrap">{run.prompt}</p>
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
                aria-label={roleName(i) + " comparison"}
                className="min-w-0 space-y-2"
              >
                <strong>
                  {roleName(i)} / {agentName(item)}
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
                hosts.find((h) => h.id === node.hostId)?.name,
                node.model || "CLI default",
                node.profile,
                status[node.phase],
              ]
                .filter(Boolean)
                .join(" / ")}
            </p>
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
              label={"Message to " + roleName(index)}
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
              {index > 0 && live(node) && (
                <Button
                  variant="danger"
                  icon={<Stop />}
                  disabled={!!pending}
                  onClick={() => void act("stop")}
                >
                  Stop worker
                </Button>
              )}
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
      </section>
    </div>
  );
}

export function Runs({
  state,
  selected,
  pick,
  hosts,
  compose,
  initialNode,
}: {
  initialNode: number;
  state: RunsState;
  selected: string | undefined;
  pick: (id: string) => void;
  hosts: Destination[];
  compose: () => void;
}) {
  const run = state.runs.find((r) => r.id === selected) ?? state.runs[0];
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
          initialNode={initialNode}
          key={run.id}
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
              Choose a parent and workers in Team. Return here to check progress, send instructions
              and compare results.
            </p>
            <Button onClick={compose} className="self-start">
              Set up team
            </Button>
          </div>
        )
      )}
    </>
  );
}
