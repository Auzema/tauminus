// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import { managedMachines } from "./managed-machines.ts";

afterEach(() => vi.unstubAllGlobals());

it("keeps the selected checkout and lease identities on the desktop command boundary", async () => {
  vi.stubGlobal("window", { crypto: globalThis.crypto });
  const checkoutId = "ca".repeat(32);
  const leaseId = "ab".repeat(16);
  const lease = { checkoutId, leaseId, status: "active", expiresAt: 2_000_000_000 };
  const ask = { projectId: "local-project", checkout: "/fixture/sibling", ttlHours: 2 };
  const settings = { endpoint: "https://operator.example.test" };
  const ssh = { address: "192.0.2.7", hostKey: "fixture-key", configPath: "/fixture/pin" };
  const calls: [string, unknown][] = [];
  mockIPC((command, args) => {
    calls.push([command, args]);
    switch (command) {
      case "managed_machine_settings":
        return settings;
      case "managed_machine_create":
        return lease;
      case "managed_machine_list":
        return [lease];
      case "managed_machine_ssh":
        return ssh;
      case "managed_machine_remove":
        return Promise.reject({ code: "cancelled", message: "Cancelled" });
      default:
        throw new Error(`Unexpected command ${command}`);
    }
  });

  await expect(managedMachines.settings()).resolves.toEqual(settings);
  await expect(managedMachines.create(ask)).resolves.toEqual(lease);
  await expect(managedMachines.list()).resolves.toEqual([lease]);
  await expect(managedMachines.ssh(leaseId, checkoutId)).resolves.toEqual(ssh);
  await expect(managedMachines.remove(leaseId, checkoutId)).rejects.toMatchObject({
    code: "cancelled",
  });
  expect(calls).toEqual([
    ["managed_machine_settings", {}],
    ["managed_machine_create", { ask }],
    ["managed_machine_list", {}],
    ["managed_machine_ssh", { leaseId, checkoutId }],
    ["managed_machine_remove", { leaseId, checkoutId }],
  ]);
});
