// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import { azureMachines, scanAzureLabs, type AzureAsk, type AzureClient } from "./azure-machines.ts";
it("startup preserves verified VMs when a second Azure lab is incomplete", async () => {
  const first = { subscription: "sub", group: "a", lab: "first" };
  const second = { ...first, lab: "second" };
  const machine = {
    scope: first,
    name: "one",
    identity: "immutable",
    launchToken: "token",
    checkout: "wt",
    expiry: 100,
  };
  const client = {
    scopes: vi.fn<AzureClient["scopes"]>().mockResolvedValue([first, second]),
    list: vi
      .fn<AzureClient["list"]>()
      .mockResolvedValueOnce({ machines: [machine], incomplete: false })
      .mockResolvedValueOnce({ machines: [], incomplete: true }),
    create: vi.fn<AzureClient["create"]>(),
    ssh: vi.fn<AzureClient["ssh"]>(),
    cleanupPage: vi.fn<AzureClient["cleanupPage"]>(),
  };
  const notify = vi.fn<(message: string) => void>();
  await scanAzureLabs(client, notify);
  expect(client.list).toHaveBeenNthCalledWith(1, first);
  expect(client.list).toHaveBeenNthCalledWith(2, second);
  expect(notify).toHaveBeenCalledWith(expect.stringContaining("1 verified worktree VM"));
  expect(notify).toHaveBeenCalledWith(expect.stringContaining("Incomplete inventory in 1 lab"));
  expect(client.create).not.toHaveBeenCalled();
});

afterEach(() => {
  vi.unstubAllGlobals();
});

it("passes the selected scope and VM receipt through the generated commands", async () => {
  const scope = { subscription: "fixture-subscription", group: "group", lab: "lab" };
  const ask: AzureAsk = {
    scope,
    project: "project",
    checkout: "/work/task",
    image: "publisher:offer:sku:version",
    size: "Standard_B2s",
    network: "labnet",
    subnet: "workers",
    login: "worker",
    publicKey: "fixture-key",
    ttlHours: 1,
  };
  const machine = {
    scope,
    name: "vm",
    identity: "fixture-identity",
    checkout: "checkout",
    launchToken: "token",
    expiry: 100,
  };
  const ssh = { address: "192.0.2.1", configPath: "/pins/config", hostKey: "fixture-host-key" };
  const calls: [string, unknown][] = [];
  vi.stubGlobal("window", { crypto: globalThis.crypto });
  mockIPC((command, args) => {
    calls.push([command, args]);
    switch (command) {
      case "azure_machine_scopes":
        return [scope];
      case "azure_machine_list":
        return { machines: [machine], incomplete: false };
      case "azure_machine_create":
        return machine;
      case "azure_machine_ssh":
        return ssh;
      case "azure_machine_cleanup_page":
        return Promise.reject({ code: "cancelled", message: "Cancelled" });
      default:
        throw new Error(`Unexpected command ${command}`);
    }
  });
  await expect(azureMachines.scopes()).resolves.toEqual([scope]);
  await expect(azureMachines.list(scope)).resolves.toEqual({
    machines: [machine],
    incomplete: false,
  });
  const receipt = await azureMachines.create(ask);
  expect(receipt).toEqual(machine);
  await expect(azureMachines.ssh(receipt)).resolves.toEqual(ssh);
  await expect(azureMachines.cleanupPage(receipt)).rejects.toMatchObject({
    code: "cancelled",
    message: "Cancelled",
  });
  expect(calls).toEqual([
    ["azure_machine_scopes", {}],
    ["azure_machine_list", { scope }],
    ["azure_machine_create", { ask }],
    ["azure_machine_ssh", { machine }],
    ["azure_machine_cleanup_page", { machine }],
  ]);
});

it("reports a verified VM while the next lab is pending and preserves it after a failure", async () => {
  const scope = { subscription: "sub", group: "group", lab: "first" };
  const machine = {
    scope,
    name: "vm",
    identity: "id",
    launchToken: "token",
    checkout: "wt",
    expiry: 100,
  };
  let fail!: (error: Error) => void;
  const pending = new Promise<Awaited<ReturnType<AzureClient["list"]>>>((_resolve, reject) => {
    fail = reject;
  });
  const client = {
    scopes: async () => [scope, { ...scope, lab: "pending" }],
    list: vi
      .fn<AzureClient["list"]>()
      .mockResolvedValueOnce({ machines: [machine], incomplete: false })
      .mockReturnValueOnce(pending),
    create: vi.fn<AzureClient["create"]>(),
    ssh: vi.fn<AzureClient["ssh"]>(),
    cleanupPage: vi.fn<AzureClient["cleanupPage"]>(),
  };
  const notify = vi.fn<(message: string) => void>();
  const scan = scanAzureLabs(client, notify);
  await vi.waitFor(() => expect(client.list).toHaveBeenCalledTimes(2));
  expect(notify).toHaveBeenLastCalledWith(
    expect.stringMatching(/1 verified worktree VM.*Still checking 1 lab/),
  );
  fail(new Error("Unavailable"));
  await scan;
  expect(notify).toHaveBeenLastCalledWith(
    expect.stringMatching(/1 verified worktree VM.*Could not check 1 lab/),
  );
});
