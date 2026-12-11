// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useMemo, useState } from "react";

import { installedNow, readPreflight } from "@/features/hosts/add-host-environment.ts";
import type { InventoryView, PreflightClient } from "@/ipc/index.ts";

export function tmuxUnavailable(inventory: InventoryView | undefined): string | undefined {
  if (!inventory) return "Check this host in Host tools to see whether tmux is available.";
  const facts = readPreflight(inventory);
  if (facts.os && /windows/iu.test(facts.os))
    return "tmux agent sessions require a POSIX SSH host.";
  const failed = inventory.probes.find(
    (probe) => probe.group === "runtimes" && probe.status === "failed",
  );
  if (failed) return failed.reason || "The host runtime check failed.";
  const tmux = installedNow(facts, "tmux");
  if (tmux) {
    if (
      !tmux.version?.trim() ||
      inventory.tmuxControl.reason === "tmux version check is unavailable"
    ) {
      return "Check the tmux version in Host tools.";
    }
    return undefined;
  }
  return (
    facts.tmuxUpdateReason ??
    facts.tmuxCheckReason ??
    (facts.runtimesUnchecked
      ? "Check this host in Host tools to see whether tmux is available."
      : "The host check found no tmux installation.")
  );
}

/** The inventory panel and runtime picker share the selected host's latest completed check. */
export function useAgentInventory(
  client: PreflightClient | undefined,
  host: string | null,
  visible: boolean,
) {
  // Apply can write drafts for hosts the user has since left. Keep the actual
  // check, including an in-flight or rejected rescan, for each visited host.
  const checks = useMemo(
    () => ({ client, byHost: new Map<string | null, Promise<InventoryView>>() }),
    [client],
  );
  const source = useMemo(
    () => ({ client: visible ? checks.client : undefined, host }),
    [checks, host, visible],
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
      request === source ? source.client.get(source.host) : source.client.run(source.host);
    checks.byHost.set(source.host, response);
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
  }, [checks, request, source]);

  const current = result?.source === source ? result : undefined;
  return {
    inventory: current?.inventory,
    error: current?.error,
    busy: current?.request !== request,
    rescan: () => setScan({ source }),
    latestForHost: async (id: string) => {
      const read = checks.byHost.get(id) ?? checks.client?.get(id);
      const inventory = await read;
      if (checks.byHost.has(id) && checks.byHost.get(id) !== read) {
        throw new Error("The host check changed. Apply again.");
      }
      return inventory;
    },
  };
}

export type AgentInventoryCheck = ReturnType<typeof useAgentInventory>;
