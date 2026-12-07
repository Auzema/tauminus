// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useSyncExternalStore } from "react";
import type { AppShell } from "@/app/shell.ts";
import type { FilesStore } from "./files-store.ts";
import type { ForwardsStore } from "@/features/forwards/forwards-store.ts";
import { sharedQueue } from "./shared-queue.ts";
import { queueSummary } from "./transfer-text.ts";

function TransferCounts({ queue, open }: { queue: FilesStore; open: () => void }) {
  const { transfers, queueRead } = useSyncExternalStore(queue.subscribe, queue.getSnapshot);
  useEffect(() => queue.watchQueue(false), [queue]);
  if (typeof queueRead === "object")
    return (
      <button type="button" onClick={open}>
        Transfer status unavailable
      </button>
    );
  const { count, failed } = queueSummary(transfers);
  return (
    <>
      {count > 0 && (
        <button type="button" onClick={open}>
          {count} {count === 1 ? "transfer" : "transfers"}
        </button>
      )}
      {failed > 0 && (
        <button type="button" onClick={open}>
          {failed} failed {failed === 1 ? "transfer" : "transfers"}
        </button>
      )}
    </>
  );
}

function TunnelCount({ store, open }: { store: ForwardsStore; open: () => void }) {
  const { running, statusError } = useSyncExternalStore(store.subscribe, store.getSnapshot);
  useEffect(() => store.watch(), [store]);
  if (statusError !== undefined) {
    return (
      <button type="button" onClick={open} title={statusError}>
        Tunnel status unavailable
      </button>
    );
  }
  const active = [...running.values()].filter((rule) => rule.port !== null);
  return (
    active.length > 0 && (
      <button type="button" onClick={open}>
        {active.length} {active.length === 1 ? "tunnel" : "tunnels"}
      </button>
    )
  );
}

export function WorkStatus({
  shell,
}: {
  shell: Pick<
    AppShell,
    "files" | "forwards" | "unlockVaultThen" | "openTransferQueue" | "openHostTools"
  >;
}) {
  return (
    <>
      {shell.files && (
        <TransferCounts
          queue={sharedQueue(shell.files, (retry) => shell.unlockVaultThen(retry))}
          open={() => shell.openTransferQueue()}
        />
      )}
      {shell.forwards && (
        <TunnelCount
          store={shell.forwards}
          open={() => shell.openHostTools(null, false, "Tunnels")}
        />
      )}
    </>
  );
}
