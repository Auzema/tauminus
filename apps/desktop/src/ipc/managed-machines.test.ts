// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import { startupNotices } from "../app/startup-notices.ts";
import {
  type ManagedMachinesClient,
  managedMachines,
  managedServiceSettings,
  scanManagedMachines,
} from "./managed-machines.ts";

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
  await expect(managedMachines.create(ask, settings.endpoint)).resolves.toEqual(lease);
  await expect(managedMachines.list(settings.endpoint)).resolves.toEqual([lease]);
  await expect(managedMachines.ssh(leaseId, checkoutId, settings.endpoint)).resolves.toEqual(ssh);
  await expect(
    managedMachines.remove(leaseId, checkoutId, settings.endpoint),
  ).rejects.toMatchObject({
    code: "cancelled",
  });
  expect(calls).toEqual([
    ["managed_machine_settings", {}],
    ["managed_machine_create", { endpoint: settings.endpoint, ask }],
    ["managed_machine_list", { endpoint: settings.endpoint }],
    ["managed_machine_ssh", { endpoint: settings.endpoint, leaseId, checkoutId }],
    ["managed_machine_remove", { endpoint: settings.endpoint, leaseId, checkoutId }],
  ]);
});

it("finds active and pending leases on relaunch after a lost launch reply", async () => {
  vi.stubGlobal("window", { crypto: globalThis.crypto });
  const commands: string[] = [];
  const endpoint = "https://private-operator.example.test";
  const leases = [{ checkoutId: "private-checkout", leaseId: "private-active", status: "active" }];
  mockIPC((command) => {
    commands.push(command);
    if (command === "managed_machine_create") {
      leases.push({ checkoutId: "private-other", leaseId: "private-pending", status: "pending" });
      return Promise.reject({ code: "transport", message: "private operator diagnostic" });
    }
    if (command === "managed_machine_settings") return { endpoint };
    if (command === "managed_machine_list") return leases;
    if (command === "managed_machine_previous_leases") return { count: 0, incomplete: false };
    throw new Error(`Unexpected command ${command}`);
  });
  await expect(
    managedMachines.create({ projectId: "private-project", checkout: null, ttlHours: 1 }, endpoint),
  ).rejects.toBeDefined();
  const notify = vi.fn<(message: string) => void>();
  await scanManagedMachines(managedMachines, notify);
  expect(commands).toEqual([
    "managed_machine_create",
    "managed_machine_settings",
    "managed_machine_previous_leases",
    "managed_machine_list",
  ]);
  expect(notify).toHaveBeenCalledExactlyOnceWith(
    "2 outstanding managed VM leases. Open Worktree machines in the Hosts menu to review.",
  );
});

it.each([
  [null, [], false],
  ["https://operator.example.test", [], true],
] as const)(
  "stays quiet when there are no outstanding managed leases (%s)",
  async (endpoint, rows, shouldList) => {
    const list = vi.fn<ManagedMachinesClient["list"]>().mockResolvedValue([...rows]);
    const notify = vi.fn<(message: string) => void>();
    await scanManagedMachines({ settings: async () => ({ endpoint }), list }, notify, async () => ({
      count: 0,
      incomplete: false,
    }));
    expect(list).toHaveBeenCalledTimes(shouldList ? 1 : 0);
    expect(notify).not.toHaveBeenCalled();
  },
);

it.each(["settings", "list"])(
  "reports a %s failure without disclosing service details",
  async (failure) => {
    const error = new Error("private endpoint, credential and checkout");
    const settings = vi
      .fn<ManagedMachinesClient["settings"]>()
      .mockResolvedValue({ endpoint: "https://private.example.test" });
    const list = vi.fn<ManagedMachinesClient["list"]>().mockRejectedValue(error);
    if (failure === "settings") settings.mockRejectedValue(error);
    const notify = vi.fn<(message: string) => void>();
    await scanManagedMachines({ settings, list }, notify, async () => ({
      count: 0,
      incomplete: false,
    }));
    expect(notify).toHaveBeenCalledExactlyOnceWith(
      "Could not check managed VM leases. Open Worktree machines in the Hosts menu to retry.",
    );
    expect(list).toHaveBeenCalledTimes(failure === "settings" ? 0 : 1);
  },
);

it.each([false, true])(
  "shows the previous operator result with another endpoint selected (unavailable=%s)",
  async (unavailable) => {
    vi.stubGlobal("window", { crypto: globalThis.crypto });
    mockIPC((command) => {
      if (command === "managed_machine_settings") return { endpoint: "https://b.example.test" };
      if (command === "managed_machine_list") return [];
      if (command === "managed_machine_previous_leases") {
        if (unavailable) throw { code: "checkFailed", message: "private credential detail" };
        return { count: 1, incomplete: false };
      }
      throw new Error(command);
    });
    const notify = vi.fn<(message: string) => void>();
    await scanManagedMachines(managedMachines, notify);
    expect(notify).toHaveBeenCalledExactlyOnceWith(
      unavailable
        ? "Could not verify a previous managed VM operator. Restore its endpoint and credential in Settings and retry."
        : "1 outstanding managed VM lease at a previously selected operator. Select the owning endpoint in Settings to review or terminate a lease.",
    );
  },
);

it("shows the verified historical lease and retry notice together in the startup banner", async () => {
  vi.stubGlobal("window", { crypto: globalThis.crypto });
  mockIPC((command) => {
    if (command === "managed_machine_settings") return { endpoint: "https://b.example.test" };
    if (command === "managed_machine_list") return [];
    if (command === "managed_machine_previous_leases") return { count: 1, incomplete: true };
    throw new Error(command);
  });
  let visible: string | undefined;
  const notices = startupNotices(
    () => visible,
    (message) => {
      visible = message;
    },
  );
  await scanManagedMachines(managedMachines, notices("managed"));
  expect(visible).toBe(
    "1 outstanding managed VM lease at a previously selected operator. Select the owning endpoint in Settings to review or terminate a lease. Could not verify a previous managed VM operator. Restore its endpoint and credential in Settings and retry.",
  );
});

it("keeps concurrent startup results visible and replaces progress only for its source", () => {
  let visible: string | undefined;
  const channel = startupNotices(
    () => visible,
    (message) => {
      visible = message;
    },
  );
  const azure = channel("azure");
  const managed = channel("managed");
  const ec2 = channel("ec2");
  azure("Azure still checking.");
  managed("Managed VM leases found.");
  ec2("EC2 inventory incomplete.");
  azure("Azure finished.");
  expect(visible).toBe("Azure finished. Managed VM leases found. EC2 inventory incomplete.");
  visible = undefined;
  managed("Managed scan failed.");
  expect(visible).toBe("Managed scan failed.");
});

it("shows the startup retry notice when native settings reject invalid configuration", async () => {
  vi.stubGlobal("window", { crypto: globalThis.crypto });
  const calls: string[] = [];
  mockIPC((command) => {
    calls.push(command);
    if (command === "managed_machine_previous_leases") return { count: 0, incomplete: false };
    return Promise.reject({ code: "checkFailed", message: "private operator URL" });
  });
  const notify = vi.fn<(message: string) => void>();
  await scanManagedMachines(managedMachines, notify);
  expect(calls).toEqual(["managed_machine_settings", "managed_machine_previous_leases"]);
  expect(notify).toHaveBeenCalledExactlyOnceWith(
    "Could not check managed VM leases. Open Worktree machines in the Hosts menu to retry.",
  );
});

it("reopening Settings waits for the previous save and can recover after a refused write", async () => {
  vi.stubGlobal("window", { crypto: globalThis.crypto });
  const calls: string[] = [];
  const displayed = "https://operator.example.test";
  let release!: () => void;
  const pending = new Promise<void>((resolve) => {
    release = resolve;
  });
  let saved: string | null = null;
  mockIPC(async (command) => {
    calls.push(command);
    if (command === "managed_machine_set_endpoint") {
      if (saved !== null) throw { code: "checkFailed", message: "rejected" };
      await pending;
      saved = displayed;
    }
    return { endpoint: saved };
  });
  const write = managedServiceSettings.save(displayed);
  const reopened = managedServiceSettings.read();
  await vi.waitFor(() => expect(calls).toEqual(["managed_machine_set_endpoint"]));
  release();
  await expect(write).resolves.toEqual({ endpoint: displayed });
  await expect(reopened).resolves.toEqual({ endpoint: displayed });
  const refused = managedServiceSettings.save("bad endpoint");
  const afterFailure = managedServiceSettings.read();
  await expect(refused).rejects.toBeDefined();
  await expect(afterFailure).resolves.toEqual({ endpoint: displayed });
  expect(calls).toEqual([
    "managed_machine_set_endpoint",
    "managed_machine_settings",
    "managed_machine_set_endpoint",
    "managed_machine_settings",
  ]);
});
