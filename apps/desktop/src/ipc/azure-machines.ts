// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  commands,
  type AzureAsk,
  type AzureInventory,
  type AzureMachine,
  type AzureScope,
  type AzureSsh,
  type CommandError,
} from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type { AzureAsk, AzureInventory, AzureMachine, AzureScope, AzureSsh };

export interface AzureClient {
  scopes(): Promise<AzureScope[]>;
  list(scope: AzureScope): Promise<AzureInventory>;
  create(ask: AzureAsk): Promise<AzureMachine>;
  ssh(machine: AzureMachine): Promise<AzureSsh>;
  cleanupPage(machine: AzureMachine): Promise<string>;
}
async function unwrap<T>(
  pending: Promise<{ status: "ok"; data: T } | { status: "error"; error: CommandError }>,
): Promise<T> {
  const result = await pending;
  if (result.status === "error") throw new SessionCommandError(result.error);
  return result.data;
}

export const azureMachines: AzureClient = {
  scopes: () => unwrap(commands.azureMachineScopes()),
  list: (scope) => unwrap(commands.azureMachineList(scope)),
  create: (ask) => unwrap(commands.azureMachineCreate(ask)),
  ssh: (machine) => unwrap(commands.azureMachineSsh(machine)),
  cleanupPage: (machine) => unwrap(commands.azureMachineCleanupPage(machine)),
};

export async function scanAzureLabs(client: AzureClient, notify: (message: string) => void) {
  try {
    const scopes = await client.scopes();
    let count = 0;
    let partial = 0;
    let failed = 0;
    let remaining = scopes.length;
    for (const scope of scopes) {
      try {
        // oxlint-disable-next-line no-await-in-loop -- limit startup to one local az process at a time
        const list = await client.list(scope);
        count += list.machines.length;
        if (list.incomplete) partial++;
      } catch {
        failed++;
      }
      remaining--;
      if (count || partial || failed) {
        const status = [
          `Azure DevTest Labs: ${count} verified worktree VM(s).`,
          partial && `Incomplete inventory in ${partial} lab(s).`,
          failed && `Could not check ${failed} lab(s).`,
          remaining && `Still checking ${remaining} lab(s).`,
          "Open Worktree machines to review.",
        ]
          .filter(Boolean)
          .join(" ");
        notify(status);
      }
    }
  } catch {
    notify("Could not read saved Azure lab scopes. Open Worktree machines to check a lab.");
  }
}
