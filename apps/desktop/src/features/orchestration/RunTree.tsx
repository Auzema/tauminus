// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useState, useSyncExternalStore } from "react";
import type { Workbench } from "@/app/workbench.ts";
import { listOrchestras, type OrchestraNode, type OrchestraRun } from "@/ipc/orchestra.ts";
import { hasNativeWindow } from "@/ipc/lifecycle.ts";
import { agentName } from "./plan.ts";

function live(n: OrchestraNode) {
  return n.phase === "queued" || n.phase === "running" || n.phase === "retrying";
}

/** Read only the run log. Never invoke a CLI while displaying the sidebar. */
export function RunTree({ shell }: { shell: Workbench }) {
  const [runs, setRuns] = useState<OrchestraRun[]>([]);
  const hosts = useSyncExternalStore(shell.hosts.subscribe, shell.hosts.getSnapshot).view.hosts;
  useEffect(() => {
    let current = 0;
    let timer: number | undefined;
    function refresh() {
      window.clearTimeout(timer);
      const ticket = ++current;
      if (document.hidden) return;
      void listOrchestras()
        .then((items) => {
          if (current !== ticket) return;
          setRuns((last) =>
            last.length === items.length && last.every((row, i) => row === items[i]) ? last : items,
          );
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
  if (!runs.length) return null;
  const shown = runs.filter((r, i) => i === 0 || live(r.parent) || r.workers.some(live));
  return (
    <section className="mx-1 text-[length:var(--tm-fs-sm)]" aria-label="Orchestration runs">
      {shown.map((run) => {
        function open(node: number) {
          shell.setState({
            ...shell.getState(),
            navSheet: false,
            orchestrationOpen: { runId: run.id, node },
          });
        }
        return (
          <details className="py-0.5" key={run.id}>
            <summary
              className="cursor-pointer truncate rounded-sm px-2 py-1 hover:bg-hover"
              data-tip={run.prompt}
            >
              {agentName(run.parent)} · {run.workers.length}{" "}
              {run.workers.length === 1 ? "worker" : "workers"} · {run.parent.phase}
            </summary>
            {[run.parent, ...run.workers].map((node, index) => {
              const host =
                node.hostId === null
                  ? "This computer"
                  : (hosts.find((h) => h.id === node.hostId)?.label ?? "SSH");
              return (
                <button
                  type="button"
                  key={node.id}
                  data-tip={[node.path, node.model, node.error].filter(Boolean).join("\n")}
                  onClick={() => open(index)}
                  className="block w-full truncate rounded-sm px-2 py-1 text-left hover:bg-hover"
                >
                  <span className="block truncate">
                    {index === 0 ? "Review" : agentName(node)} · {node.phase}
                  </span>
                  <span className="block truncate text-muted">
                    {[host, node.branch || node.path, node.model].filter(Boolean).join(" / ")}
                  </span>
                </button>
              );
            })}
          </details>
        );
      })}
    </section>
  );
}
