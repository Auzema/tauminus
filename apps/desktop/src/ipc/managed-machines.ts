// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  commands,
  type CommandError,
  type ManagedAsk,
  type ManagedLease,
  type ManagedSettings,
  type ManagedSsh,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type { ManagedLease };

export interface ManagedMachinesClient {
  settings(): Promise<ManagedSettings>;
  list(endpoint: string): Promise<ManagedLease[]>;
  create(ask: ManagedAsk, endpoint: string): Promise<ManagedLease>;
  ssh(leaseId: string, checkoutId: string, endpoint: string): Promise<ManagedSsh>;
  remove(leaseId: string, checkoutId: string, endpoint: string): Promise<void>;
}

async function unwrap<T>(
  pending: Promise<{ status: "ok"; data: T } | { status: "error"; error: CommandError }>,
): Promise<T> {
  const result = await pending;
  if (result.status === "error") throw new SessionCommandError(result.error);
  return result.data;
}

export const managedMachines: ManagedMachinesClient = {
  settings: () => unwrap(commands.managedMachineSettings()),
  list: (endpoint) => unwrap(commands.managedMachineList(endpoint)),
  create: (ask, endpoint) => unwrap(commands.managedMachineCreate(endpoint, ask)),
  ssh: (leaseId, checkoutId, endpoint) =>
    unwrap(commands.managedMachineSsh(endpoint, leaseId, checkoutId)),
  remove: async (leaseId, checkoutId, endpoint) => {
    await unwrap(commands.managedMachineRemove(endpoint, leaseId, checkoutId));
  },
};

// Settings can be closed and reopened while the native save is still in progress.
let pendingSettingsWrite: Promise<unknown> = Promise.resolve();
export const managedServiceSettings = {
  read: async () => {
    await pendingSettingsWrite;
    return managedMachines.settings();
  },
  save: (endpoint: string | null) => {
    const saved = pendingSettingsWrite.then(() =>
      unwrap(commands.managedMachineSetEndpoint(endpoint)),
    );
    pendingSettingsWrite = saved.catch(() => undefined);
    return saved;
  },
};

export async function scanManagedMachines(
  client: Pick<ManagedMachinesClient, "settings" | "list">,
  notify: (message: string) => void,
) {
  try {
    const { endpoint } = await client.settings();
    if (!endpoint) return;
    const leases = await client.list(endpoint);
    if (leases.length) {
      notify(
        `${leases.length} outstanding managed VM lease${leases.length === 1 ? "" : "s"}. Open Worktree machines in the Hosts menu to review.`,
      );
    }
  } catch {
    notify("Could not check managed VM leases. Open Worktree machines in the Hosts menu to retry.");
  }
}
