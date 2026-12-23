// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
import { beforeEach, describe, expect, it, vi } from "vitest";
const calls = vi.hoisted(() => [] as [string, unknown[]][]);
const outcome = vi.hoisted(() => ({
  value: {
    status: "ok",
    data: { probes: [], defaultShell: null, agents: null, products: [] },
  } as unknown,
}));
const record = vi.hoisted(() => (name: string) => (...args: unknown[]) => {
  calls.push([name, args]);
  return Promise.resolve(outcome.value);
});
vi.mock("@tauri-apps/api/core", () => ({ Channel: vi.fn<() => void>() }));
vi.mock("./bindings.ts", () => ({
  commands: {
    inventoryGet: record("get"),
    preflightRun: record("run"),
    preflightOs: record("os"),
    hostDefaultShellSet: record("shell"),
  },
}));
const { tauriPreflight } = await import("./preflight.ts");
describe("preflight IPC", () => {
  beforeEach(() => {
    calls.length = 0;
    outcome.value = {
      status: "ok",
      data: { probes: [], defaultShell: null, agents: null, products: [] },
    };
  });
  it("does no work before an explicit call, and cache reads never request a probe", async () => {
    const client = tauriPreflight();
    expect(calls).toEqual([]);
    await client.get("web");
    expect(calls).toEqual([["get", ["web"]]]);
    await client.run("web");
    await client.os?.("web");
    await client.setDefaultShell("web", "/bin/fish");
    await client.setDefaultShell(null, null);
    expect(calls).toEqual([
      ["get", ["web"]],
      ["run", ["web"]],
      ["os", ["web"]],
      ["shell", ["web", "/bin/fish"]],
      ["shell", [null, null]],
    ]);
  });
  it("surfaces backend failure without trying a fresh check", async () => {
    outcome.value = {
      status: "error",
      error: { code: "store_failed", message: "state.db unavailable" },
    };
    await expect(tauriPreflight().get(null)).rejects.toMatchObject({
      message: "state.db unavailable",
      code: "store_failed",
    });
    expect(calls).toEqual([["get", [null]]]);
  });
});
