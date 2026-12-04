// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type SessionInventoryView, commands } from "./bindings.ts";
import { SessionCommandError } from "./sessions.ts";

export type { SessionInventoryView } from "./bindings.ts";

/**
 * The tmux sessions of a saved host, as the backend keeps them. A scan asks
 * the host; `get` reads what is kept. Both answer with the sessions of the
 * last good scan and, when the last scan failed, its cause.
 */
export interface SessionInventoryClient {
  get(hostId: string): Promise<SessionInventoryView>;
  scan(hostId: string): Promise<SessionInventoryView>;
}

export function tauriSessionInventory(): SessionInventoryClient {
  return {
    async get(hostId) {
      const result = await commands.inventorySessionsGet(hostId);
      if (result.status === "error") throw new SessionCommandError(result.error);
      return result.data;
    },
    async scan(hostId) {
      const result = await commands.inventoryScan(hostId);
      if (result.status === "error") throw new SessionCommandError(result.error);
      return result.data;
    },
  };
}
