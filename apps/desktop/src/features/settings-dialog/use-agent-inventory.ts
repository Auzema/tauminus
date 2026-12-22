// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useMemo, useState } from "react";

import type { InventoryView, PreflightClient } from "@/ipc/index.ts";

/** All three Settings pages can rescan a host. A read waits for its latest
 * scan, then takes the inventory the native service actually stored. */
function settingsPreflight(client: PreflightClient): PreflightClient & {
  readInventory: (host: string | null) => Promise<InventoryView>;
} {
  const rescans = new Map<string | null, Promise<InventoryView>>();
  return {
    get: (host) => client.get(host),
    setDefaultShell: (host, path) => client.setDefaultShell(host, path),
    run(host) {
      const result = client.run(host);
      rescans.set(host, result);
      return result;
    },
    async readInventory(host) {
      const scan = rescans.get(host);
      await scan;
      const stored = await client.get(host);
      if (rescans.get(host) !== scan) throw new Error("The host check changed. Rescan.");
      return stored;
    },
  };
}

/** The agent CLIs the selected host's latest completed check found. */
export function useAgentInventory(
  client: PreflightClient | undefined,
  host: string | null,
  visible: boolean,
) {
  const preflight = useMemo(() => client && settingsPreflight(client), [client]);
  const source = useMemo(
    () => ({ client: visible ? preflight : undefined, host }),
    [preflight, host, visible],
  );
  const [scan, setScan] = useState<{ source: typeof source }>();
  const request = scan?.source === source ? scan : source;
  const [result, setResult] = useState<{
    source: typeof source;
    request: typeof request;
    inventory?: InventoryView | undefined;
    error?: string;
  }>();

  useEffect(() => {
    if (!source.client) return undefined;
    let active = true;
    const response =
      request === source
        ? source.client.readInventory(source.host)
        : source.client.run(source.host);
    void response.then(
      (inventory) => {
        if (active) setResult({ source, request, inventory });
      },
      (reason: unknown) => {
        if (!active) return;
        const message = reason instanceof Error ? reason.message : String(reason);
        setResult((previous) => ({
          source,
          request,
          inventory: previous?.source === source ? previous.inventory : undefined,
          error: message || "The host check is unavailable.",
        }));
      },
    );
    return () => {
      active = false;
    };
  }, [request, source]);

  const current = result?.source === source ? result : undefined;
  return {
    inventory: current?.inventory,
    error: current?.error,
    busy: current?.request !== request,
    rescan: () => setScan({ source }),
    preflight,
  };
}

export type AgentInventoryCheck = ReturnType<typeof useAgentInventory>;
