// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { commands, type AgentKeyView } from "./bindings.ts";
import { hasNativeWindow } from "./lifecycle.ts";
import { SessionCommandError } from "./sessions.ts";

export interface OrchestraTarget {
  cli: string;
  hostId: string | null;
  projectId: string;
  model: string;
  fallbackModels: string[];
  profile?: string;
  fullAccess?: boolean;
  task?: string;
  worktree?: boolean;
  executable?: string;
}

export interface OrchestraPlan {
  parent: OrchestraTarget;
  workers: OrchestraTarget[];
  prompt: string;
}

export type OrchestraPhase = "queued" | "running" | "completed" | "failed" | "stopped" | "retrying";

export interface OrchestraNode extends OrchestraTarget {
  id: string;
  phase: OrchestraPhase;
  terminal?: boolean;
  needsInput?: boolean;
  queueReason?: string;
  output: string;
  error: string;
  events: string[];
  branch: string;
  path: string;
  diff: string;
  startedMs: number;
  endedMs?: number;
}

export interface OrchestraRun {
  parentKey?: AgentKeyView;
  id: string;
  prompt: string;
  parent: OrchestraNode;
  workers: OrchestraNode[];
}

type Request =
  | { action: "start"; plan: OrchestraPlan }
  | { action: "list"; known?: Record<string, number> }
  | { action: "screen"; runId: string; nodeId: string; offset: number }
  | { action: "keys"; runId: string; nodeId: string; generation: number; text: string }
  | { action: "stop"; runId: string; nodeId?: string }
  | { action: "delete"; runId: string; nodeId: string }
  | { action: "send"; runId: string; nodeId: string; message: string; includePrevious?: boolean };

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function strings(list: unknown): list is string[] {
  return Array.isArray(list) && list.every((item: unknown) => typeof item === "string");
}

function isNode(value: unknown): value is OrchestraNode {
  if (!isRecord(value)) return false;
  return (
    ["id", "cli", "projectId", "model", "output", "error", "path", "branch", "diff"].every(
      (key) => typeof value[key] === "string",
    ) &&
    (value["hostId"] === null || typeof value["hostId"] === "string") &&
    (value["terminal"] === undefined || typeof value["terminal"] === "boolean") &&
    (value["needsInput"] === undefined || typeof value["needsInput"] === "boolean") &&
    (value["queueReason"] === undefined || typeof value["queueReason"] === "string") &&
    typeof value["phase"] === "string" &&
    ["queued", "running", "retrying", "completed", "failed", "stopped"].includes(value["phase"]) &&
    typeof value["startedMs"] === "number" &&
    (value["endedMs"] === undefined || typeof value["endedMs"] === "number") &&
    strings(value["events"]) &&
    strings(value["fallbackModels"]) &&
    ["profile", "executable", "task"].every(
      (key) => value[key] === undefined || typeof value[key] === "string",
    ) &&
    ["fullAccess", "worktree"].every(
      (key) => value[key] === undefined || typeof value[key] === "boolean",
    )
  );
}

function isRun(value: unknown): value is OrchestraRun {
  return (
    isRecord(value) &&
    typeof value["id"] === "string" &&
    typeof value["prompt"] === "string" &&
    (value["parentKey"] === undefined ||
      (isRecord(value["parentKey"]) &&
        (value["parentKey"]["hostId"] === null ||
          typeof value["parentKey"]["hostId"] === "string") &&
        typeof value["parentKey"]["instance"] === "string" &&
        typeof value["parentKey"]["runtimeId"] === "string")) &&
    isNode(value["parent"]) &&
    Array.isArray(value["workers"]) &&
    value["workers"].every(isNode)
  );
}

async function dispatch(request: Request): Promise<unknown> {
  if (import.meta.env.MODE === "e2e" || (import.meta.env.MODE === "test" && !hasNativeWindow())) {
    const { simulate } = await import("./fake-orchestra.ts");
    return simulate(request);
  }
  const response = await commands.orchestra(JSON.stringify(request));
  if (response.status === "error") throw new SessionCommandError(response.error);
  const decoded: unknown = JSON.parse(response.data);
  return decoded;
}

export async function startOrchestra(plan: OrchestraPlan): Promise<OrchestraRun> {
  const run = await dispatch({ action: "start", plan });
  if (!isRun(run))
    throw new Error("Check the run list before trying again. The start reply was incomplete.");
  changed();
  return run;
}

let cache = new Map<string, { rev: number; run: OrchestraRun }>();
let pending: Promise<OrchestraRun[]> | undefined;
let generation = 0;

function changed() {
  generation++;
  pending = undefined;
  window.dispatchEvent(new Event("tauminus-runs-changed"));
}

async function fetchRuns(): Promise<OrchestraRun[]> {
  const ticket = generation;
  const previous = cache;
  const known = Object.fromEntries(Array.from(previous, ([id, entry]) => [id, entry.rev]));
  const response = await dispatch({ action: "list", known });
  const fail = new Error("The run list could not be read.");
  if (!Array.isArray(response)) throw fail;
  if (import.meta.env.MODE === "e2e" || (import.meta.env.MODE === "test" && !hasNativeWindow())) {
    if (!response.every(isRun)) throw fail;
    return response;
  }
  const fresh = new Map<string, { rev: number; run: OrchestraRun }>();
  const runs: OrchestraRun[] = [];
  for (const row of response as unknown[]) {
    if (!Array.isArray(row) || row.length !== 3) throw fail;
    const [id, rev, update] = row as unknown[];
    if (typeof id !== "string" || typeof rev !== "number") throw fail;
    const old = previous.get(id);
    const run = update === null && old?.rev === rev ? old.run : update;
    if (!isRun(run) || run.id !== id) throw fail;
    fresh.set(id, { rev, run });
    runs.push(run);
  }
  if (ticket !== generation) return listOrchestras();
  cache = fresh;
  return runs;
}

export function listOrchestras(): Promise<OrchestraRun[]> {
  if (!pending) {
    const read = fetchRuns().finally(() => {
      if (pending === read) pending = undefined;
    });
    pending = read;
  }
  return pending;
}

export async function stopOrchestra(runId: string, nodeId?: string): Promise<void> {
  await dispatch({ action: "stop", runId, ...(nodeId !== undefined && { nodeId }) });
  changed();
}

export async function deleteOrchestraWorker(runId: string, nodeId: string): Promise<void> {
  await dispatch({ action: "delete", runId, nodeId });
  cache = new Map(cache);
  cache.delete(runId);
  changed();
}

export async function sendOrchestra(
  runId: string,
  nodeId: string,
  message: string,
  includePrevious = false,
): Promise<void> {
  await dispatch({
    action: "send",
    runId,
    nodeId,
    message,
    ...(includePrevious && { includePrevious }),
  });
  changed();
}

export interface WorkerTerminalPage {
  generation: number;
  offset: number;
  reset: boolean;
  truncated?: boolean;
  data: string;
  live: boolean;
  cols: number;
  rows: number;
}

export async function readWorkerTerminal(
  runId: string,
  nodeId: string,
  offset: number,
): Promise<WorkerTerminalPage> {
  const value = await dispatch({ action: "screen", runId, nodeId, offset });
  if (
    !isRecord(value) ||
    typeof value["generation"] !== "number" ||
    !Number.isSafeInteger(value["generation"]) ||
    typeof value["offset"] !== "number" ||
    !Number.isSafeInteger(value["offset"]) ||
    value["offset"] < 0 ||
    typeof value["reset"] !== "boolean" ||
    (value["truncated"] !== undefined && typeof value["truncated"] !== "boolean") ||
    typeof value["data"] !== "string" ||
    value["data"].length > 65536 ||
    typeof value["live"] !== "boolean" ||
    value["cols"] !== 100 ||
    value["rows"] !== 28
  )
    throw new Error("Unexpected worker terminal response.");
  return {
    generation: value["generation"],
    offset: value["offset"],
    reset: value["reset"],
    ...(value["truncated"] === true && { truncated: true }),
    data: value["data"],
    live: value["live"],
    cols: value["cols"],
    rows: value["rows"],
  };
}

export async function sendWorkerKeys(
  runId: string,
  nodeId: string,
  terminalGeneration: number,
  text: string,
): Promise<void> {
  await dispatch({ action: "keys", runId, nodeId, generation: terminalGeneration, text });
}

export type OrchestraRequest = Request;
