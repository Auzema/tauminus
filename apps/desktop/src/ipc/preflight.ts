// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later
import { commands, type InventoryView } from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";
export type { InventoryView } from "./bindings.ts";
export interface PreflightClient {
  get(hostId: string | null): Promise<InventoryView>;
  run(hostId: string | null): Promise<InventoryView>;
  /**
   * Reads only the system (the `os` group) over a connection that is already open. It
   * never logs in or prompts; a host with no open connection answers with a failed `os`
   * group. Absent in clients that cannot run it.
   */
  os?(hostId: string | null): Promise<InventoryView>;
  setDefaultShell(hostId: string | null, path: string | null): Promise<InventoryView>;
}
export function tauriPreflight(): PreflightClient {
  return {
    async get(hostId) {
      const result = await commands.inventoryGet(hostId);
      if (result.status === "error") throw new SessionCommandError(result.error);
      return result.data;
    },
    async run(hostId) {
      const result = await commands.preflightRun(hostId);
      if (result.status === "error") throw new SessionCommandError(result.error);
      return result.data;
    },
    async os(hostId) {
      const result = await commands.preflightOs(hostId);
      if (result.status === "error") throw new SessionCommandError(result.error);
      return result.data;
    },
    async setDefaultShell(hostId, path) {
      const result = await commands.hostDefaultShellSet(hostId, path);
      if (result.status === "error") throw new SessionCommandError(result.error);
      return result.data;
    },
  };
}
