// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type CloudMachineAsk,
  type CloudMachineInventory,
  type CloudMachineProvider,
  type CloudMachineScope,
  type CloudMachineSshView,
  type CloudMachineView,
  type CommandError,
  commands,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type {
  CloudMachineAsk,
  CloudMachineProvider,
  CloudMachineScope,
  CloudMachineSshView,
  CloudMachineView,
};

export interface CloudMachinesClient {
  providers(): Promise<CloudMachineProvider[]>;
  scopes(): Promise<CloudMachineScope[]>;
  forget(scope: CloudMachineScope): Promise<void>;
  list(scope: CloudMachineScope): Promise<CloudMachineInventory>;
  create(ask: CloudMachineAsk): Promise<CloudMachineView>;
  terminate(machine: CloudMachineView): Promise<void>;
  ssh(machine: CloudMachineView, consoleLine?: string): Promise<CloudMachineSshView>;
}

async function unwrap<T>(
  pending: Promise<{ status: "ok"; data: T } | { status: "error"; error: CommandError }>,
): Promise<T> {
  const result = await pending;
  if (result.status === "error") throw new SessionCommandError(result.error);
  return result.data;
}

export const tauriCloudMachines: CloudMachinesClient = {
  providers: () => unwrap(commands.cloudMachineProviders()),
  scopes: () => unwrap(commands.cloudMachineScopes()),
  forget: async (scope) => {
    await unwrap(commands.cloudMachineForget(scope));
  },
  list: (scope) => unwrap(commands.cloudMachineList(scope)),
  create: (ask) => unwrap(commands.cloudMachineCreate(ask)),
  terminate: async (machine) => {
    await unwrap(commands.cloudMachineTerminate(machine));
  },
  ssh: (machine, consoleLine) => unwrap(commands.cloudMachineSsh(machine, consoleLine ?? null)),
};
