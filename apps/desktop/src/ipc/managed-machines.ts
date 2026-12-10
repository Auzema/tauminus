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
  list(): Promise<ManagedLease[]>;
  create(ask: ManagedAsk): Promise<ManagedLease>;
  ssh(leaseId: string, checkoutId: string): Promise<ManagedSsh>;
  remove(leaseId: string, checkoutId: string): Promise<void>;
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
  list: () => unwrap(commands.managedMachineList()),
  create: (ask) => unwrap(commands.managedMachineCreate(ask)),
  ssh: (leaseId, checkoutId) => unwrap(commands.managedMachineSsh(leaseId, checkoutId)),
  remove: async (leaseId, checkoutId) => {
    await unwrap(commands.managedMachineRemove(leaseId, checkoutId));
  },
};

export const managedServiceSettings = {
  read: () => managedMachines.settings(),
  save: (endpoint: string | null) => unwrap(commands.managedMachineSetEndpoint(endpoint)),
};

export async function scanManagedMachines(
  client: Pick<ManagedMachinesClient, "settings" | "list">,
  notify: (message: string) => void,
) {
  try {
    const { endpoint } = await client.settings();
    if (!endpoint) return;
    const leases = await client.list();
    if (leases.length) {
      notify(
        `${leases.length} outstanding managed VM lease${leases.length === 1 ? "" : "s"}. Open Worktree machines in the Hosts menu to review.`,
      );
    }
  } catch {
    notify("Could not check managed VM leases. Open Worktree machines in the Hosts menu to retry.");
  }
}
