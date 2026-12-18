// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type RefObject, useRef, useState } from "react";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { AgentMark, Stop, Trash } from "@/design/icons.tsx";
import { Button, Dialog, Pill } from "@/design/index.ts";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { deleteOrchestraWorker, stopOrchestra, type OrchestraNode } from "@/ipc/orchestra.ts";
import { agentName } from "./plan.ts";
import { WorkerTerminal } from "./WorkerTerminal.tsx";
import "./orchestration.css";

// The terminal can reach EOF before the run list catches up. Until the backend
// reports the outcome, don't claim this turn is still interactive or deletable.
export function useWorkerView(node: OrchestraNode, refresh: () => void, attention: boolean) {
  const [exit, setExit] = useState<{ id: string; startedMs: number }>();
  const terminal = !!node.terminal && node.phase !== "queued";
  const detached = terminal && exit?.id === node.id && exit.startedMs === node.startedMs;
  const phase: OrchestraNode["phase"] | "finishing" | "needsInput" =
    detached && (node.phase === "running" || attention)
      ? "finishing"
      : attention
        ? "needsInput"
        : node.phase;
  const live =
    phase === "running" || phase === "retrying" || phase === "queued" || phase === "needsInput";
  function finish() {
    setExit({ id: node.id, startedMs: node.startedMs });
    refresh();
  }
  return { phase, live, terminal, finish };
}

export function WorkerScreen({
  runId,
  worker,
  view,
}: {
  runId: string;
  worker: OrchestraNode;
  view: ReturnType<typeof useWorkerView>;
}) {
  return (
    <>
      {(worker.branch || worker.path) && (
        <p className="orchestra-path">{[worker.branch, worker.path].filter(Boolean).join("  ")}</p>
      )}
      {view.terminal ? (
        <WorkerTerminal
          key={worker.startedMs}
          runId={runId}
          nodeId={worker.id}
          live={view.live}
          onFinish={view.finish}
        />
      ) : (
        <>
          {worker.task && <p className="whitespace-pre-wrap select-text">{worker.task}</p>}
          {view.phase === "queued" ? (
            <p className="orchestra-hint" aria-live="polite">
              {worker.queueReason?.trim() || "Waiting for a free worker slot."}
            </p>
          ) : worker.output ? (
            <pre className="orchestra-output tm-scroll-page">{worker.output}</pre>
          ) : (
            <p className="orchestra-hint" aria-live="polite">
              {view.live
                ? "No terminal is attached. This view updates if one opens."
                : "No terminal output is available for this worker."}
            </p>
          )}
        </>
      )}
      {worker.error && <p className="orchestra-error select-text">{worker.error}</p>}
    </>
  );
}

export function WorkerAction({
  live,
  settled,
  pending,
  disabled,
  act,
}: {
  live: boolean;
  settled: boolean;
  pending: "stop" | "delete" | "send" | undefined;
  disabled: boolean;
  act: (kind: "stop" | "delete") => void;
}) {
  if (!live && !settled) return null;
  const action = live ? "stop" : "delete";
  return (
    <Button
      key={action}
      variant="danger"
      size="sm"
      icon={live ? <Stop /> : <Trash />}
      busy={pending === action}
      disabled={disabled}
      onClick={() => act(action)}
    >
      {live ? "Stop worker" : "Delete worker"}
    </Button>
  );
}

interface WorkerDialogProps {
  runId: string;
  worker: OrchestraNode;
  attention: boolean;
  settled: boolean;
  host: string;
  parent: RefObject<HTMLButtonElement | null>;
  onClose: () => void;
  onRemoved: () => void;
  onDetails: () => void;
  onFinish: () => void;
}

export function WorkerDialog({
  runId,
  worker,
  attention,
  settled,
  host,
  parent,
  onClose,
  onRemoved,
  onDetails,
  onFinish,
}: WorkerDialogProps) {
  const [pending, setPending] = useState<"stop" | "delete">();
  const [error, setError] = useState("");
  const returnFocus = useRef(() => {
    // Dialog normally restores the worker button. Auto-folding removes it.
    if (parent.current?.getAttribute("aria-expanded") === "false") parent.current.focus();
  });
  const view = useWorkerView(worker, onFinish, attention);
  const cli = agentName(worker);

  async function act(kind: "stop" | "delete") {
    if (pending || (kind === "delete" && !settled)) return;
    setPending(kind);
    setError("");
    try {
      if (kind === "stop") await stopOrchestra(runId, worker.id);
      else await deleteOrchestraWorker(runId, worker.id);
      onFinish();
      if (kind === "delete") onRemoved();
    } catch (reason) {
      setError(messageOf(reason));
    } finally {
      setPending(undefined);
    }
  }

  return (
    <Dialog
      className="worker-dialog"
      size={view.terminal ? "lg" : "md"}
      label={`Worker terminal · ${worker.id}`}
      title={
        <span className="flex flex-wrap items-center gap-2">
          <AgentIcon agent={cli} size={18} fallback={<AgentMark aria-hidden />} />
          {worker.id}
          <span aria-live="polite">
            <Pill
              tone={
                view.phase === "needsInput"
                  ? "warn"
                  : view.phase === "failed"
                    ? "err"
                    : view.phase === "completed"
                      ? "ok"
                      : "neutral"
              }
            >
              {view.phase === "needsInput"
                ? "Needs input"
                : view.phase.charAt(0).toUpperCase() + view.phase.slice(1)}
            </Pill>
          </span>
        </span>
      }
      description={[cli, host, worker.model || "CLI default"].join(" · ")}
      onClose={onClose}
      returnFocusRef={returnFocus}
      footer={
        <>
          <WorkerAction
            live={view.live}
            settled={settled}
            pending={pending}
            disabled={!!pending}
            act={(kind) => void act(kind)}
          />
          <Button className="ml-auto" variant="ghost" onClick={onDetails} disabled={!!pending}>
            Full details
          </Button>
          <Button onClick={onClose}>Hide</Button>
        </>
      }
    >
      {error && (
        <div role="alert" className="mb-2 text-danger">
          {error}
        </div>
      )}
      <WorkerScreen runId={runId} worker={worker} view={view} />
    </Dialog>
  );
}
