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

/** All three Settings pages can rescan a host. A runtime write waits for its
 * latest scan, then reads the inventory the native service actually stored. */
function settingsPreflight(client: PreflightClient): PreflightClient & {
  readRuntimeInventory: (host: string | null) => Promise<InventoryView>;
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
    async readRuntimeInventory(host) {
      const scan = rescans.get(host);
      await scan;
      const stored = await client.get(host);
      if (rescans.get(host) !== scan) throw new Error("The host check changed. Apply again.");
      return stored;
    },
  };
}

/** The inventory panel and runtime picker share the selected host's latest completed check. */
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
        ? source.client.readRuntimeInventory(source.host)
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
