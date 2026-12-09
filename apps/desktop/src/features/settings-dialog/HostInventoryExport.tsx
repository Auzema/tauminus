// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useSyncExternalStore } from "react";

import { Button } from "@/design/index.ts";
import type { HostsStore } from "@/features/hosts/hosts-store.ts";
import type { HostsView } from "@/ipc/index.ts";

/** Include only inventory fields. Settings, notes and resolved targets can contain private data. */
function downloadInventory(view: HostsView) {
  const inventory = {
    version: 1,
    groups: view.groups.map(({ id, name, parent, settings }) => ({
      id,
      name,
      parent,
      port: settings.port ?? null,
    })),
    hosts: view.hosts.map(({ id, label, address, group, protocol, settings }) => ({
      id,
      label,
      address,
      group,
      protocol,
      port: settings.port ?? null,
    })),
  };
  const file = new Blob([JSON.stringify(inventory, null, 2), "\n"], { type: "application/json" });
  const url = URL.createObjectURL(file);
  const link = document.createElement("a");
  link.href = url;
  link.download = "tauminus-host-inventory.json";
  link.click();
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export function HostInventoryExport({ hosts }: { hosts: HostsStore }) {
  const { status, view } = useSyncExternalStore(hosts.subscribe, hosts.getSnapshot);
  return (
    <div className="tm-set-row">
      <div className="tm-set-text">
        <span className="tm-set-label">Saved host inventory</span>
        <p className="tm-set-desc">
          Download host names, addresses, protocols, configured ports and group membership as JSON.
          Credentials and notes are excluded.
        </p>
      </div>
      <div className="tm-set-ctl">
        <Button
          size="sm"
          disabled={status !== "ready"}
          {...(status === "loading" && { reason: "Loading saved hosts" })}
          {...(status === "failed" && { reason: "Saved hosts could not be loaded" })}
          onClick={() => downloadInventory(view)}
        >
          Export host inventory
        </Button>
      </div>
    </div>
  );
}
