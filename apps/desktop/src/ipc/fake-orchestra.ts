// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The browser fixture never invokes a provider. All replies identify themselves.
import type {
  OrchestraNode,
  OrchestraRequest,
  OrchestraRun,
  OrchestraTarget,
} from "./orchestra.ts";

const runs: OrchestraRun[] = [];
let counter = 0;

function node(target: OrchestraTarget, id: string): OrchestraNode {
  return {
    ...target,
    id,
    phase: "running",
    output: "",
    error: "",
    startedMs: Date.now(),
    path: "/demo/" + target.projectId,
    branch: target.worktree ? "task/" + id : "main",
    diff: "",
    events: ["Preview only · no CLI or provider was contacted"],
  };
}

export function simulate(request: OrchestraRequest) {
  if (request.action === "list") return structuredClone(runs);
  if (request.action === "start") {
    if (!request.plan.prompt.trim() || !request.plan.workers.length)
      throw new Error("Enter a task and choose at least one worker.");
    const run: OrchestraRun = {
      id: "preview-" + ++counter,
      prompt: request.plan.prompt,
      parent: node(request.plan.parent, "parent"),
      workers: request.plan.workers.map((target, index) => node(target, "worker-" + (index + 1))),
    };
    runs.unshift(run);
    window.setTimeout(() => {
      for (const item of [...run.workers, run.parent]) {
        if (item.phase !== "running") continue;
        item.phase = "completed";
        item.endedMs = Date.now();
        item.output = "Preview only · " + (item.task || run.prompt);
      }
    }, 2000);
    return structuredClone(run);
  }
  const run = runs.find((item) => item.id === request.runId);
  if (!run) throw new Error("Run not found.");
  if (request.action === "screen" || request.action === "keys")
    throw new Error("A worker terminal requires the desktop app.");
  if (request.action === "delete" || request.action === "send") {
    if ([run.parent, ...run.workers].some((item) => item.phase === "running"))
      throw new Error("Wait for the batch to finish.");
    const worker = run.workers.find((item) => item.id === request.nodeId);
    if (request.action === "delete") {
      if (!worker) throw new Error("Choose a worker.");
      run.workers.splice(run.workers.indexOf(worker), 1);
      if (!run.workers.length) runs.splice(runs.indexOf(run), 1);
      return null;
    }
    const item = worker ?? (request.nodeId === run.parent.id ? run.parent : undefined);
    if (!item) throw new Error("Unknown session in this run.");
    const previous = request.includePrevious ? item.output + "\n" : "";
    item.task = request.message;
    item.output = "Preview only · " + previous + request.message;
    item.phase = "completed";
    return null;
  }
  for (const item of [run.parent, ...run.workers]) {
    if (
      request.nodeId &&
      request.nodeId !== item.id &&
      !(request.action === "stop" && request.nodeId === run.parent.id)
    )
      continue;
    if (item.phase === "running") item.phase = "stopped";
  }
  return null;
}
