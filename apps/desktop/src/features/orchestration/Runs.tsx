// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useRef, useState } from "react";
import { uniqueKeys } from "@/design/cx.ts";
import { focusFellBack } from "@/design/focus.ts";
import { Button, Checkbox, Field, Select } from "@/design/index.ts";
import { Textarea } from "@/design/Field.tsx";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { AgentMark, CheckCircle, Failed, Refresh, SendTo, Stop } from "@/design/icons.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import {
  deleteOrchestraWorker,
  sendOrchestra,
  stopOrchestra,
  type OrchestraRun,
  type OrchestraNode,
  type OrchestraPhase,
} from "@/ipc/orchestra.ts";
import { agentName, maxTask, roleName, taskIssue, type Destination } from "./plan.ts";
import { active, needsInput, useRuns } from "./RunTree.tsx";
import { useWorkerView, WorkerAction, WorkerScreen } from "./WorkerDialog.tsx";

export { active, useRuns };

type RunsState = ReturnType<typeof useRuns>;
type Phase = OrchestraPhase | "finishing" | "needsInput";

const status: Record<Phase, string> = {
  running: "Running",
  needsInput: "Needs input",
  queued: "Queued",
  retrying: "Retrying",
  finishing: "Finishing",
  stopped: "Stopped",
  completed: "Completed",
  failed: "Failed",
};

// A parent can submit more than one batch. Keep its task numbers on every view.
function memberLabel(node: OrchestraNode, index: number) {
  const task = /^worker-([1-9][0-9]*)$/u.exec(node.id)?.[1];
  return roleName(index && task ? Number(task) : index);
}

function RunMembers({
  targets,
  hosts,
  index,
  phase,
  select,
}: {
  targets: OrchestraNode[];
  hosts: Destination[];
  index: number;
  phase: Phase;
  select: (id: string) => void;
}) {
  const tree = useRef<HTMLOListElement>(null);
  const selected = targets[index]?.id;
  const previous = useRef(selected);
  useEffect(() => {
    const current = tree.current?.children[index]?.querySelector("button");
    if (selected !== previous.current && focusFellBack()) current?.focus();
    previous.current = selected;
    current?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [selected, index]);
  return (
    <ol ref={tree} className="orchestra-tree" aria-label="Parent and workers">
      {targets.map((target, i) => {
        const name = agentName(target);
        const host = hosts.find((h) => h.id === target.hostId);
        const state =
          i === index ? phase : i > 0 && needsInput(target) ? "needsInput" : target.phase;
        return (
          <li key={target.id}>
            <button
              type="button"
              aria-current={i === index ? "true" : undefined}
              onClick={() => select(target.id)}
            >
              <AgentIcon agent={name} fallback={<AgentMark />} size={18} />
              <span className="flex min-w-0 flex-col">
                <span className="text-[length:var(--tm-fs-xs)] text-muted">
                  {memberLabel(target, i)}
                </span>
                <strong>{name}</strong>
                <span className="truncate text-muted">{host?.name ?? "Missing host"}</span>
              </span>
              <span className="orchestra-state" data-phase={state}>
                {state === "completed" ? <CheckCircle /> : state === "failed" ? <Failed /> : null}
                {status[state]}
              </span>
            </button>
          </li>
        );
      })}
    </ol>
  );
}

function Parent({ run }: { run: OrchestraRun }) {
  const node = run.parent;
  const eventKeys = uniqueKeys(node.events);
  return (
    <>
      <p className="whitespace-pre-wrap select-text">{run.prompt}</p>
      {node.events.length > 0 && (
        <ol className="orchestra-events tm-scroll-page" aria-label="Agent activity">
          {node.events.map((event, i) => (
            <li key={eventKeys[i]}>{event}</li>
          ))}
        </ol>
      )}
      {(node.branch || node.path) && (
        <p className="orchestra-path">{[node.branch, node.path].filter(Boolean).join("  ")}</p>
      )}
      {node.error && <p className="orchestra-error">{node.error}</p>}
      {node.output && <pre className="orchestra-output tm-scroll-page">{node.output}</pre>}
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
  // The deep link carries a position. A deletion can shift that position during a turn.
  const nodes = [run.parent, ...run.workers];
  const [selection, select] = useState(() => nodes[initialNode]?.id ?? run.parent.id);
  const [drafts, setDrafts] = useState<Record<string, string>>({});
  const [contextFor, setContextFor] = useState<{ id: string; startedMs: number }>();
  const [pending, setPending] = useState<{ kind: "send" | "stop" | "delete"; id: string }>();
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const busy = useRef(false);
  const index = Math.max(
    0,
    nodes.findIndex((item) => item.id === selection),
  );
  const node = nodes[index]!;
  const action = pending?.id === node.id ? pending.kind : undefined;
  const view = useWorkerView(node, refresh, index > 0 && needsInput(node));
  const label = memberLabel(node, index);
  const settled = !active(run);
  const message = drafts[node.id] ?? "";
  const wait = !settled ? "Wait for the run to finish before sending a follow-up." : "";
  const issue = wait || taskIssue(message);
  const sendReason = issue || (!message.trim() ? "Enter a message." : "");
  const include = contextFor?.id === node.id && contextFor.startedMs === node.startedMs;

  async function act(kind: "stop" | "send" | "delete", all = false) {
    if (busy.current || (kind === "send" && sendReason)) return;
    if (kind === "delete" && (!settled || !index)) return;
    busy.current = true;
    setPending({ kind, id: all ? run.parent.id : node.id });
    setNotice("");
    setError("");
    try {
      if (kind === "send") {
        await sendOrchestra(run.id, node.id, message.trim(), include);
        setDrafts((previous) => ({ ...previous, [node.id]: "" }));
        setContextFor(undefined);
        setNotice("Message sent to " + label + ".");
      } else if (kind === "delete") {
        await deleteOrchestraWorker(run.id, node.id);
        setNotice(label + " deleted.");
      } else {
        await stopOrchestra(run.id, all ? undefined : node.id);
        setNotice(all ? "Stop requested for this run." : "Stop requested for " + label + ".");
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
          index={index}
          phase={view.phase}
          select={(id) => {
            if (id === selection) return;
            select(id);
            setContextFor(undefined);
            setNotice("");
            setError("");
          }}
        />
        {!settled && (
          <Button
            variant="danger"
            icon={<Stop />}
            busy={pending?.kind === "stop" && pending.id === run.parent.id}
            disabled={!!pending}
            onClick={() => void act("stop", true)}
          >
            Stop run
          </Button>
        )}
      </aside>
      <section className="orchestra-page tm-scroll-page" key={node.id} aria-label="Agent details">
        <div className="flex flex-wrap items-center justify-between gap-2">
          <div>
            <h3>{label + " / " + agentName(node)}</h3>
            <p className="orchestra-hint" aria-live="polite">
              {[
                hosts.find((h) => h.id === node.hostId)?.name ?? "Missing host",
                node.model || "CLI default",
                node.profile,
                status[view.phase],
              ]
                .filter(Boolean)
                .join(" / ")}
            </p>
          </div>
          {index > 0 && (
            <WorkerAction
              live={view.live}
              settled={settled}
              pending={action}
              disabled={!!pending}
              act={(kind) => void act(kind)}
            />
          )}
        </div>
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
        {index > 0 ? (
          <WorkerScreen runId={run.id} worker={node} view={view} />
        ) : (
          <Parent run={run} />
        )}
        <Field
          label={"Message to " + label}
          hint={
            issue ||
            (include
              ? "Sends the previous task and reply with this message."
              : "Starts with fresh context.")
          }
        >
          {(p) => (
            <Textarea
              {...p}
              rows={2}
              maxLength={maxTask}
              value={message}
              readOnly={action === "send"}
              placeholder="Send follow-up instructions"
              onChange={(e) => setDrafts({ ...drafts, [node.id]: e.currentTarget.value })}
            />
          )}
        </Field>
        <div className="flex flex-wrap items-center justify-between gap-2">
          <Checkbox
            label="Include previous task and reply"
            checked={include}
            disabled={!settled || !!pending}
            onChange={(e) =>
              setContextFor(
                e.currentTarget.checked ? { id: node.id, startedMs: node.startedMs } : undefined,
              )
            }
          />
          <Button
            icon={<SendTo />}
            variant="primary"
            busy={action === "send"}
            disabled={!!pending || !!sendReason}
            reason={sendReason}
            onClick={() => void act("send")}
          >
            Send
          </Button>
        </div>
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
  const id = run?.id;
  const refreshButton = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    if (selected !== undefined && id !== selected && focusFellBack())
      refreshButton.current?.focus();
    if (id !== undefined && id !== selected) pick(id);
  }, [id, selected, pick]);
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
        <Button
          ref={refreshButton}
          size="sm"
          icon={<Refresh />}
          busy={state.loading}
          onClick={() => state.refresh()}
        >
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
              Open New tab → Coding agents and ask a local agent to delegate a task. Enabled workers
              start automatically. Select a worker here to view its terminal.
            </p>
          </div>
        )
      )}
    </>
  );
}
