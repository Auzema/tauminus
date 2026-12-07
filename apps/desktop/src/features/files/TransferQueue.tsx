// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { memo, useCallback } from "react";
import type { TransferView } from "@/ipc/index.ts";
import type { FilesStore } from "./files-store.ts";
import {
  type TransferAction,
  actionsFor,
  isActive,
  isFinished,
  statusText,
} from "./transfer-text.ts";
const BUTTON = "btn btn-sm text-xs";

export function Transfers({
  transfers,
  store,
}: {
  transfers: readonly TransferView[];
  store: FilesStore;
}) {
  const act = useCallback(
    (id: number, action: TransferAction) => {
      if (action === "pause") void store.pause(id);
      else if (action === "resume") void store.resume(id);
      else if (action === "retry") void store.retry(id);
      else void store.cancel(id);
    },
    [store],
  );
  if (transfers.length === 0) return null;
  const active = transfers.filter((t) => isActive(t.status.kind) || t.status.kind === "paused");
  const finished = transfers.filter((t) => isFinished(t.status.kind));
  return (
    <section aria-label="Transfer queue" className="border-t border-current/10 px-4 py-2">
      <div className="mb-1 flex items-center gap-2 text-xs">
        <span className="flex-1 opacity-70">
          {active.length} in the queue, {finished.length} finished
        </span>
        {active.length > 1 && (
          <button
            type="button"
            className={BUTTON}
            onClick={() => void store.cancelGroup(active.map((t) => t.id))}
          >
            Cancel all
          </button>
        )}
        {finished.length > 0 && (
          <button
            type="button"
            className={BUTTON}
            title="Removes the rows. Transferred files stay where they are."
            onClick={() => void store.clearHistory()}
          >
            Clear history
          </button>
        )}
      </div>
      <ul aria-label="Transfers" className="max-h-40 overflow-y-auto">
        {transfers.map((t) => (
          <TransferRow
            key={t.id}
            id={t.id}
            name={t.name}
            route={`${t.source} to ${t.destination}`}
            download={t.direction === "download"}
            share={t.total ? Math.round(((t.done ?? 0) / t.total) * 100) : 100}
            text={statusText(t)}
            actions={actionsFor(t).join(" ")}
            onAct={act}
          />
        ))}
      </ul>
    </section>
  );
}

const LABELS: Record<TransferAction, string> = {
  pause: "Pause",
  resume: "Resume",
  retry: "Retry",
  cancel: "Cancel",
};

// Each tick makes new objects for every transfer; rows get plain values so
// only those that moved draw again.
const TransferRow = memo(function TransferRow({
  id,
  name,
  route,
  download,
  share,
  text,
  actions,
  onAct,
}: {
  id: number;
  name: string;
  route: string;
  download: boolean;
  share: number;
  text: string;
  actions: string;
  onAct: (id: number, action: TransferAction) => void;
}) {
  return (
    <li className="flex items-center gap-3 py-0.5 text-xs">
      <span className="w-4 opacity-60">{download ? "↓" : "↑"}</span>
      <span className="w-48 truncate" title={route}>
        {name}
      </span>
      <progress max={100} value={share} className="h-1.5 w-40" aria-label={`${name} progress`} />
      <span className="min-w-0 flex-1 truncate opacity-80" title={text}>
        {text}
      </span>
      {actions
        .split(" ")
        .filter((a): a is TransferAction => a in LABELS)
        .map((action) => (
          <button
            key={action}
            type="button"
            className={BUTTON}
            aria-label={`${LABELS[action]} ${name}`}
            onClick={() => onAct(id, action)}
          >
            {LABELS[action]}
          </button>
        ))}
    </li>
  );
});
