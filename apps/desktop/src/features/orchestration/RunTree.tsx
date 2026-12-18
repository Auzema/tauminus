// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  lazy,
  type RefObject,
  Suspense,
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  useSyncExternalStore,
} from "react";
import { createRoot } from "react-dom/client";
import type { Workbench } from "@/app/workbench.ts";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { AgentMark, AsksInput } from "@/design/icons.tsx";
import { messageOf } from "@/features/hosts/hosts-store.ts";
import { agentKeyId } from "@/ipc/agents.ts";
import { listOrchestras, type OrchestraNode, type OrchestraRun } from "@/ipc/orchestra.ts";
import { hasNativeWindow } from "@/ipc/lifecycle.ts";
import { agentName } from "./plan.ts";

const LazyWorkerDialog = lazy(() =>
  import("./WorkerDialog.tsx").then(({ WorkerDialog }) => ({ default: WorkerDialog })),
);
const openDialogs = new WeakSet<Workbench>();

function live(n: OrchestraNode) {
  return n.phase === "queued" || n.phase === "running" || n.phase === "retrying";
}

export function needsInput(node: OrchestraNode) {
  return !!node.needsInput && (node.phase === "running" || node.phase === "retrying");
}

export function active(run: OrchestraRun) {
  return live(run.parent) || run.workers.some(live);
}

interface Child {
  runId: string;
  worker: OrchestraNode;
}

interface WorkerTree {
  workers: Map<string, Child>;
  active: boolean;
  expanded: boolean;
}

/** Keep a manual toggle across polls and moves between agent status groups. */
function groupWorkers(runs: OrchestraRun[], previous: Map<string, WorkerTree>) {
  const trees = new Map<string, WorkerTree>();
  for (const run of runs) {
    if (!run.parentKey || !run.workers.length) continue;
    const key = agentKeyId(run.parentKey);
    const before = previous.get(key);
    const tree = trees.get(key) ?? {
      workers: new Map<string, Child>(),
      active: false,
      expanded: before?.expanded ?? false,
    };
    for (const worker of run.workers) {
      if (tree.workers.has(worker.id)) continue;
      tree.workers.set(worker.id, { runId: run.id, worker });
      if (live(worker)) {
        tree.active = true;
        const old = before?.workers.get(worker.id);
        if (!old || old.runId !== run.id || !live(old.worker)) tree.expanded = true;
      }
    }
    trees.set(key, tree);
  }
  // Only the last worker finishing folds the tree. The parent can still be busy.
  for (const [key, tree] of trees) {
    if (!tree.active && previous.get(key)?.active) tree.expanded = false;
  }
  return trees;
}

// Runs, the sidebar, the flyout and an open worker share one visibility-aware poll.
// Native tabs can add or delete runs even when the last snapshot was idle.
const listeners = new Set<() => void>();
const initial = { runs: [] as OrchestraRun[], loading: true, error: "" };
let snapshot = initial;
let current = 0;
let timer: number | undefined;

function publish(next: typeof snapshot) {
  snapshot = next;
  for (const listener of listeners) listener();
}

function poll() {
  window.clearTimeout(timer);
  const ticket = ++current;
  if (document.hidden || !listeners.size) return;
  void listOrchestras().then(
    (items) => {
      if (current !== ticket) return;
      const last = snapshot.runs;
      const changed = last.length !== items.length || items.some((run, i) => run !== last[i]);
      if (changed || snapshot.loading || snapshot.error) {
        publish({ runs: changed ? items : last, loading: false, error: "" });
      }
      if (current !== ticket) return;
      const busy = items.some(active);
      if (busy || hasNativeWindow()) timer = window.setTimeout(poll, busy ? 1500 : 3500);
    },
    (reason: unknown) => {
      if (current !== ticket) return;
      publish({ ...snapshot, loading: false, error: messageOf(reason) });
      if (hasNativeWindow()) timer = window.setTimeout(poll, 10000);
    },
  );
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  if (listeners.size === 1) {
    poll();
    window.addEventListener("tauminus-runs-changed", poll);
    document.addEventListener("visibilitychange", poll);
  }
  return () => {
    listeners.delete(listener);
    if (listeners.size) return;
    current++;
    snapshot = initial;
    window.clearTimeout(timer);
    window.removeEventListener("tauminus-runs-changed", poll);
    document.removeEventListener("visibilitychange", poll);
  };
}

function refresh() {
  if (!listeners.size) return;
  publish({ ...snapshot, loading: true });
  poll();
}

export function useRuns() {
  const state = useSyncExternalStore(subscribe, () => snapshot);
  return { ...state, refresh };
}

function watchRuns(listener: (runs: OrchestraRun[]) => void) {
  let previous: OrchestraRun[] | undefined;
  function update() {
    // A flyout may unmount its last list before the viewer takes over. Only a
    // successful read can tell us that the worker has actually disappeared.
    if (snapshot.loading || snapshot.error || snapshot.runs === previous) return;
    previous = snapshot.runs;
    listener(previous);
  }
  const unsubscribe = subscribe(update);
  update();
  return unsubscribe;
}

export function useWorkerTrees() {
  const [trees, setTrees] = useState(() => new Map<string, WorkerTree>());
  useEffect(() => watchRuns((items) => setTrees((last) => groupWorkers(items, last))), []);
  function toggle(key: string) {
    setTrees((last) => {
      const tree = last.get(key);
      return tree ? new Map(last).set(key, { ...tree, expanded: !tree.expanded }) : last;
    });
  }
  return { trees, toggle };
}

// The flyout unmounts on focus loss and the tree folds when its last worker finishes.
// Give the portalled Dialog its own lifetime so neither can dispose the terminal.
function openWorker(
  shell: Workbench,
  { runId, worker }: Child,
  host: string,
  parent: RefObject<HTMLButtonElement | null>,
) {
  // A second click can arrive before the lazy dialog has taken focus.
  if (openDialogs.has(shell)) return;
  openDialogs.add(shell);
  if (shell.getState().navSheet) shell.setState({ ...shell.getState(), navSheet: false });
  const root = createRoot(document.createDocumentFragment(), {
    onUncaughtError(reason) {
      queueMicrotask(close);
      shell.toast(reason instanceof Error ? reason.message : "Could not open the worker terminal.");
    },
  });
  let closed = false;
  function close() {
    if (closed) return;
    closed = true;
    openDialogs.delete(shell);
    unwatch();
    root.unmount();
  }
  function removed() {
    if (closed) return;
    close();
    parent.current?.focus();
  }
  const unwatch = watchRuns((runs) => {
    const run = runs.find((item) => item.id === runId);
    const index = run?.workers.findIndex((item) => item.id === worker.id) ?? -1;
    const target = run?.workers[index];
    if (!run || !target) {
      // watchRuns can deliver its cached list before returning the unsubscribe function.
      queueMicrotask(removed);
      return;
    }
    root.render(
      <Suspense fallback={null}>
        <LazyWorkerDialog
          runId={runId}
          worker={target}
          attention={needsInput(target)}
          settled={!active(run)}
          host={host}
          parent={parent}
          onClose={close}
          onRemoved={removed}
          onFinish={poll}
          onDetails={() => {
            close();
            // Run details uses a one-based worker position. Position zero is the parent.
            shell.setState({ ...shell.getState(), orchestrationOpen: { runId, node: index + 1 } });
          }}
        />
      </Suspense>,
    );
  });
}

/** A parent's children, each opening the terminal belonging to its original batch. */
export function RunTree({
  id,
  parent,
  session,
  tree,
  shell,
  host,
}: {
  id: string;
  parent: RefObject<HTMLButtonElement | null>;
  session: string;
  tree: WorkerTree;
  shell: Workbench;
  host: (id: string | null) => string;
}) {
  const list = useRef<HTMLUListElement>(null);
  useLayoutEffect(() => {
    const children = list.current;
    const button = parent.current;
    return () => {
      // Auto-folding while a child has focus should not drop focus onto the page.
      if (children?.contains(document.activeElement)) button?.focus();
    };
  }, [parent]);
  return (
    <ul
      ref={list}
      id={id}
      aria-label={`Workers for ${session}`}
      className="mb-1 ml-4 list-none border-l border-line pl-2 text-[length:var(--tm-fs-sm)]"
    >
      {Array.from(tree.workers.values(), (child) => {
        const { worker } = child;
        const cli = agentName(worker);
        const location = host(worker.hostId);
        const attention = needsInput(worker);
        const details = [
          cli,
          location,
          worker.branch || worker.path,
          worker.model,
          attention ? "Needs input" : worker.phase,
        ]
          .filter(Boolean)
          .join(" · ");
        return (
          <li key={worker.id}>
            <button
              type="button"
              data-flyout-row
              data-tip={details}
              aria-describedby={`${id}-${worker.id}-details`}
              aria-haspopup="dialog"
              className="flex min-h-7 w-full items-center gap-2 rounded-sm px-2 text-left text-foreground hover:bg-hover focus-visible:-outline-offset-1 pointer-coarse:min-h-11"
              onKeyDown={(event) => {
                if (event.key === "ArrowLeft") {
                  event.preventDefault();
                  parent.current?.focus();
                }
              }}
              onClick={() => openWorker(shell, child, location, parent)}
            >
              <AgentIcon agent={cli} className="shrink-0" fallback={<AgentMark aria-hidden />} />
              <span className="truncate">{worker.id}</span>
              {attention && (
                <AsksInput
                  aria-hidden
                  className="ml-auto size-3.5 shrink-0 text-status-attention"
                />
              )}
            </button>
            <span hidden id={`${id}-${worker.id}-details`}>
              {details}
            </span>
          </li>
        );
      })}
    </ul>
  );
}
