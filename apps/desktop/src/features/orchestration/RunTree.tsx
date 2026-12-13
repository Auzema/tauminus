// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type RefObject, useEffect, useLayoutEffect, useRef, useState } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { AgentIcon } from "@/design/BrandMark.tsx";
import { AgentMark } from "@/design/icons.tsx";
import { agentKeyId } from "@/ipc/agents.ts";
import { listOrchestras, type OrchestraNode, type OrchestraRun } from "@/ipc/orchestra.ts";
import { hasNativeWindow } from "@/ipc/lifecycle.ts";
import { agentName } from "./plan.ts";

function live(n: OrchestraNode) {
  return n.phase === "queued" || n.phase === "running" || n.phase === "retrying";
}

interface Child {
  runId: string;
  /** Position in the run's details, where zero is the parent. */
  node: number;
  worker: OrchestraNode;
}

export interface WorkerTree {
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
    for (const [index, worker] of run.workers.entries()) {
      if (tree.workers.has(worker.id)) continue;
      tree.workers.set(worker.id, { runId: run.id, node: index + 1, worker });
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

/** One read-only subscription for the whole Agents list, including all batches. */
export function useWorkerTrees() {
  const [trees, setTrees] = useState(() => new Map<string, WorkerTree>());
  useEffect(() => {
    let previous: OrchestraRun[] = [];
    let current = 0;
    let timer: number | undefined;
    function refresh() {
      window.clearTimeout(timer);
      const ticket = ++current;
      if (document.hidden) return;
      void listOrchestras()
        .then((items) => {
          if (current !== ticket) return;
          if (previous.length !== items.length || items.some((run, i) => run !== previous[i])) {
            previous = items;
            setTrees((last) => groupWorkers(items, last));
          }
          const active = items.some((item) => live(item.parent) || item.workers.some(live));
          if (active || hasNativeWindow()) timer = window.setTimeout(refresh, active ? 1500 : 3500);
        })
        .catch(() => {
          if (current === ticket && hasNativeWindow()) timer = window.setTimeout(refresh, 10000);
        });
    }
    refresh();
    window.addEventListener("tauminus-runs-changed", refresh);
    document.addEventListener("visibilitychange", refresh);
    return () => {
      current++;
      window.clearTimeout(timer);
      window.removeEventListener("tauminus-runs-changed", refresh);
      document.removeEventListener("visibilitychange", refresh);
    };
  }, []);
  function toggle(key: string) {
    setTrees((last) => {
      const tree = last.get(key);
      return tree ? new Map(last).set(key, { ...tree, expanded: !tree.expanded }) : last;
    });
  }
  return { trees, toggle };
}

/** A parent's children, each opening its original run and one-based worker position. */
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
      {Array.from(tree.workers.values(), ({ runId, node, worker }) => {
        const cli = agentName(worker);
        const details = [
          cli,
          host(worker.hostId),
          worker.branch || worker.path,
          worker.model,
          worker.phase,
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
              onClick={() =>
                shell.setState({
                  ...shell.getState(),
                  navSheet: false,
                  orchestrationOpen: { runId, node },
                })
              }
            >
              <AgentIcon agent={cli} className="shrink-0" fallback={<AgentMark aria-hidden />} />
              <span className="truncate">{worker.id}</span>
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
