// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { expect, it, vi } from "vitest";
import { commands } from "./bindings.ts";
import * as lifecycle from "./lifecycle.ts";
import { listOrchestras, type OrchestraNode } from "./orchestra.ts";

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
