// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useMemo, useState } from "react";

import type { InventoryView, PreflightClient } from "@/ipc/index.ts";

/** The inventory panel and runtime picker share the selected host's latest completed check. */
export function useAgentInventory(client: PreflightClient | undefined, host: string | null) {
  const source = useMemo(() => ({ client, host }), [client, host]);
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
      request === source ? source.client.get(source.host) : source.client.run(source.host);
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
  };
}

export type AgentInventoryCheck = ReturnType<typeof useAgentInventory>;
