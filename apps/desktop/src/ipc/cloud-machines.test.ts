// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, expect, it, vi } from "vitest";
import {
  type CloudMachineAsk,
  type CloudMachineView,
  tauriCloudMachines,
} from "./cloud-machines.ts";

afterEach(() => {
  vi.unstubAllGlobals();
});

it("passes the confirmed launch request and exact cleanup receipt through the generated IPC commands", async () => {
  const scope = { account: "012345678901", profile: "test", region: "eu-west-1" };
  const ask: CloudMachineAsk = {
    scope,
    worktree: "fixture-project",
    checkout: "/fixtures/task-a",
    imageId: "ami-12345678",
    instanceType: "t3.micro",
    subnetId: "subnet-12345678",
    securityGroupId: "sg-12345678",
    keyName: "fixture",
    ttlHours: 2,
  };
  const machine: CloudMachineView = {
    scope,
    worktree: "checkout-a-tag",
    projectId: ask.worktree,
    checkout: "/fixtures/task-a",
    instanceId: "i-12345678",
    clientToken: "launch-receipt",
    expiresAt: 2_100_000_000,
    address: "192.0.2.2",
  };
  const ssh = {
    configPath: "/fixtures/pinned key/config",
    hostKey: "ssh-ed25519 fixture",
    address: machine.address,
  };
  const calls: [string, unknown][] = [];
  vi.stubGlobal("window", { crypto: globalThis.crypto });
  mockIPC((command, args) => {
    calls.push([command, args]);
    switch (command) {
      case "cloud_machine_providers":
        return ["digitalocean"];
      case "cloud_machine_scopes":
        return [scope];
      case "cloud_machine_forget":
        return null;
      case "cloud_machine_list":
        return { machines: [machine], incomplete: true };
      case "cloud_machine_create":
        return machine;
      case "cloud_machine_ssh":
        return ssh;
      case "cloud_machine_terminate":
        return Promise.reject({ code: "cancelled", message: "Cancelled" });
      default:
        throw new Error(`Unexpected command ${command}`);
    }
  });
  await expect(tauriCloudMachines.providers()).resolves.toEqual(["digitalocean"]);
  await expect(tauriCloudMachines.scopes()).resolves.toEqual([scope]);
  await expect(tauriCloudMachines.forget(scope)).resolves.toBeUndefined();
  await expect(tauriCloudMachines.list(scope)).resolves.toEqual({
    machines: [machine],
    incomplete: true,
  });
  const receipt = await tauriCloudMachines.create(ask);
  expect(receipt).toEqual(machine);
  await expect(tauriCloudMachines.ssh(receipt)).resolves.toEqual(ssh);
  await expect(tauriCloudMachines.terminate(receipt)).rejects.toMatchObject({ code: "cancelled" });
  expect(calls).toEqual([
    ["cloud_machine_providers", {}],
    ["cloud_machine_scopes", {}],
    ["cloud_machine_forget", { scope }],
    ["cloud_machine_list", { scope }],
    ["cloud_machine_create", { ask }],
    ["cloud_machine_ssh", { machine, consoleLine: null }],
    ["cloud_machine_terminate", { machine }],
  ]);
});
