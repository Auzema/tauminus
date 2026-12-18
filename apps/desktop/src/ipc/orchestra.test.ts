// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { commands } from "./bindings.ts";
import * as lifecycle from "./lifecycle.ts";
import {
  deleteOrchestraWorker,
  listOrchestras,
  sendOrchestra,
  startOrchestra,
  stopOrchestra,
  type OrchestraNode,
} from "./orchestra.ts";

beforeEach(() => {
  vi.stubGlobal("window", Object.assign(new EventTarget(), { setTimeout: globalThis.setTimeout }));
});

afterEach(() => {
  vi.unstubAllGlobals();
});

const parent: OrchestraNode = {
  id: "parent",
  cli: "claude-code",
  projectId: "project",
  hostId: null,
  model: "",
  fallbackModels: [],
  phase: "running",
  events: [],
  output: "planning",
  error: "",
  diff: "",
  path: "/work",
  branch: "main",
  startedMs: 1,
};

it("coalesces readers, reuses unchanged native results, and drops evicted runs", async () => {
  using native = vi.spyOn(lifecycle, "hasNativeWindow").mockReturnValue(true);
  const run = {
    id: "run-test",
    prompt: "review",
    parent,
    workers: [{ ...parent, id: "worker-1" }],
  };
  using ipc = vi
    .spyOn(commands, "orchestra")
    .mockResolvedValueOnce({ status: "ok", data: JSON.stringify([[run.id, 1, run]]) })
    .mockResolvedValueOnce({ status: "ok", data: JSON.stringify([[run.id, 1, null]]) })
    .mockResolvedValueOnce({ status: "ok", data: "[]" })
    .mockResolvedValueOnce({ status: "ok", data: JSON.stringify([[run.id, 1, null]]) });
  const [panel, sidebar] = await Promise.all([listOrchestras(), listOrchestras()]);
  expect(panel).toBe(sidebar);
  expect(ipc).toHaveBeenCalledTimes(1);
  expect((await listOrchestras())[0]).toBe(panel[0]);
  expect(ipc).toHaveBeenLastCalledWith(JSON.stringify({ action: "list", known: { [run.id]: 1 } }));
  expect(await listOrchestras()).toEqual([]);
  await expect(listOrchestras()).rejects.toThrow("could not be read");
  expect(native).toHaveBeenCalled();
});

it("invalidates the run cache and includes context only when explicitly requested", async () => {
  using native = vi.spyOn(lifecycle, "hasNativeWindow").mockReturnValue(true);
  const run = { id: "cache-test", prompt: "review", parent, workers: [{ ...parent, id: "w" }] };
  using ipc = vi
    .spyOn(commands, "orchestra")
    .mockResolvedValueOnce({ status: "ok", data: JSON.stringify([[run.id, 1, run]]) })
    .mockResolvedValue({ status: "ok", data: "null" });
  await listOrchestras();
  await sendOrchestra(run.id, "w", "first");
  expect(ipc).toHaveBeenLastCalledWith(
    JSON.stringify({ action: "send", runId: run.id, nodeId: "w", message: "first" }),
  );
  await sendOrchestra(run.id, "w", "second", true);
  expect(ipc).toHaveBeenLastCalledWith(
    JSON.stringify({
      action: "send",
      runId: run.id,
      nodeId: "w",
      message: "second",
      includePrevious: true,
    }),
  );
  await deleteOrchestraWorker(run.id, "w");
  expect(ipc).toHaveBeenLastCalledWith(
    JSON.stringify({ action: "delete", runId: run.id, nodeId: "w" }),
  );
  ipc.mockResolvedValueOnce({ status: "ok", data: "[]" });
  await listOrchestras();
  expect(ipc).toHaveBeenLastCalledWith(JSON.stringify({ action: "list", known: {} }));
  expect(native).toHaveBeenCalled();
});

it("removes only settled workers, forgets the last run and never reuses an old answer by default", async () => {
  const run = await startOrchestra({ parent, workers: [parent, parent], prompt: "demo" });
  await expect(deleteOrchestraWorker(run.id, "worker-1")).rejects.toThrow("finish");
  await stopOrchestra(run.id);
  await expect(deleteOrchestraWorker(run.id, "parent")).rejects.toThrow("worker");
  await deleteOrchestraWorker(run.id, "worker-1");
  await expect(sendOrchestra(run.id, "worker-1", "oops")).rejects.toThrow("Unknown");
  const workers = async () => (await listOrchestras()).find((item) => item.id === run.id)?.workers;
  expect(await workers()).toMatchObject([{ id: "worker-2" }]);
  await sendOrchestra(run.id, "worker-2", "prior");
  await sendOrchestra(run.id, "worker-2", "fresh");
  expect((await workers())?.[0]?.output).not.toContain("prior");
  await sendOrchestra(run.id, "worker-2", "next", true);
  expect((await workers())?.[0]?.output).toContain("fresh");
  await deleteOrchestraWorker(run.id, "worker-2");
  expect(await workers()).toBeUndefined();
});
