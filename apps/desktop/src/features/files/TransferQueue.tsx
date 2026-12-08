// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { memo, useId } from "react";
import type { TransferView } from "@/ipc/index.ts";
import type { FilesState, FilesStore } from "./files-store.ts";
import {
  type TransferAction,
  actionsFor,
  isActive,
  isFinished,
  queueSummary,
  sizeText,
  statusText,
  transferDestination,
} from "./transfer-text.ts";

const LABELS: Record<TransferAction, string> = {
  pause: "Pause",
  resume: "Resume",
  retry: "Retry",
  cancel: "Cancel",
};

export function Transfers({
  transfers,
  queueRead,
  store,
  expanded,
  toggle,
  reveal,
  hostNames,
}: {
  transfers: readonly TransferView[];
  queueRead: FilesState["queueRead"];
  store: FilesStore;
  expanded: boolean;
  toggle: () => void;
  reveal: (row: TransferView) => void;
  hostNames: ReadonlyMap<string, string>;
}) {
  const listId = useId();
  const summary = queueSummary(transfers);
  const cancellable = transfers.filter(
    (row) => isActive(row.status.kind) || row.status.kind === "paused",
  );
  return (
    <section aria-label="Transfer queue" className="transfer-queue">
      <button
        type="button"
        className="transfer-summary"
        aria-expanded={expanded}
        aria-controls={listId}
        onClick={toggle}
      >
        <span aria-hidden="true">{expanded ? "▾" : "▸"}</span>
        <strong>Transfers</strong>
        <span>
          {queueRead === "ready"
            ? summary.text
            : queueRead === "loading"
              ? "Reading transfers…"
              : "Transfer status unavailable"}
        </span>
        {queueRead === "ready" && summary.failed > 0 && (
          <span className="transfer-failed">{summary.failed} failed</span>
        )}
      </button>
      <div id={listId} hidden={!expanded}>
        {typeof queueRead === "object" && <p role="alert">{queueRead.error}</p>}
        {cancellable.length > 1 && (
          <button
            className="tm-btn"
            type="button"
            onClick={() => void store.cancelGroup(cancellable.map((t) => t.id))}
          >
            Cancel all
          </button>
        )}
        {transfers.some((row) => isFinished(row.status.kind)) && (
          <button
            className="tm-btn"
            type="button"
            title="Remove finished rows. Transferred files stay in their destination."
            onClick={() => void store.clearHistory()}
          >
            Clear history
          </button>
        )}
        <ul aria-label="Transfers">
          {expanded &&
            transfers.map((row) => (
              <TransferRow
                key={row.id}
                row={row}
                store={store}
                reveal={reveal}
                hostNames={hostNames}
              />
            ))}
        </ul>
      </div>
    </section>
  );
}

const TransferRow = memo(function TransferRow({
  row,
  store,
  reveal,
  hostNames,
}: {
  row: TransferView;
  store: FilesStore;
  reveal: (row: TransferView) => void;
  hostNames: ReadonlyMap<string, string>;
}) {
  const dest = transferDestination(row);
  const hostName = (id: string) => hostNames.get(id) ?? (id || "This computer");
  const srcHost = row.direction === "download" ? row.hosts[0] : undefined;
  const source = srcHost ? hostName(srcHost) + ": " + row.source : row.source;
  const route = `${source} → ${hostName(dest.host)}: ${dest.path}`;
  return (
    <li>
      <strong>{row.name}</strong>
      <span className="transfer-route" title={route}>
        {route}
      </span>
      <span>{row.total === null ? "Size unknown" : sizeText(row.total)}</span>
      <progress
        aria-label={row.name + " progress"}
        max={row.total || 1}
        value={
          row.status.kind === "completed"
            ? row.total || 1
            : row.total && row.done !== null
              ? row.done
              : undefined
        }
      />
      <span className={row.status.kind === "failed" ? "transfer-failed" : undefined}>
        {row.status.kind === "transferring" && row.total && !row.note && !row.stopping
          ? "Transferring · "
          : ""}
        {statusText(row)}
      </span>
      {actionsFor(row).map((action) => (
        <button
          type="button"
          className="tm-btn"
          key={action}
          aria-label={LABELS[action] + " " + row.name}
          onClick={() => void store[action](row.id)}
        >
          {LABELS[action]}
        </button>
      ))}
      {row.status.kind === "completed" && !row.publicationPending && (
        <button
          type="button"
          className="tm-btn"
          data-reveal-transfer={row.id}
          aria-label={"Reveal " + row.name + " in destination"}
          onClick={() => reveal(row)}
        >
          Reveal in destination
        </button>
      )}
    </li>
  );
});
