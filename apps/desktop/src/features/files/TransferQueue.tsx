// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { displayPath } from "@/ipc/file-names.ts";
import { memo, useId } from "react";
import { ChevronRight, Close, Refresh, Reveal } from "@/design/icons.tsx";
import { visibleRouteText, visibleText } from "@/features/terminal/visible-text.ts";
import type { TransferView } from "@/ipc/index.ts";
import type { FilesState, FilesStore } from "./files-store.ts";
import { TransferRecovery } from "./TransferRecovery.tsx";
import {
  type TransferAction,
  actionsFor,
  isActive,
  isFinished,
  queueSummary,
  sizeText,
  statusText,
  transferDestination,
  transferHostName,
} from "./transfer-text.ts";

const CONFLICT_ACTIONS = [
  ["replace", "Replace"],
  ["skip", "Skip"],
  ["keepBoth", "Keep both"],
] as const;

/** Actions with a clear mark are icon buttons; Pause and Resume keep their word. */
const ICONS: Partial<Record<TransferAction, typeof Close>> = { retry: Refresh, cancel: Close };

/** The colour a row's state takes: done green, waiting amber, failed red. */
function tone(kind: TransferView["status"]["kind"]): string | undefined {
  if (kind === "completed") return "done";
  if (kind === "failed") return "failed";
  if (kind === "conflict" || kind === "paused" || kind === "queued") return "waiting";
  return undefined;
}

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
  const names = new Set<string>();
  const repeatedNames = new Set<string>();
  for (const { name } of transfers) {
    if (names.has(name)) repeatedNames.add(name);
    names.add(name);
  }
  const summary = queueSummary(transfers);
  const cancellable = transfers.filter(
    (row) => isActive(row.status.kind) || row.status.kind === "paused",
  );
  return (
    <section
      aria-label="Transfer queue"
      className="transfer-queue"
      data-open={expanded || undefined}
    >
      <div className="transfer-head">
        <button
          type="button"
          className="transfer-summary"
          aria-expanded={expanded}
          aria-controls={listId}
          onClick={toggle}
        >
          <ChevronRight aria-hidden="true" className="transfer-chev" />
          <span className="transfer-title">Transfers</span>
          <span className="transfer-sum-text">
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
        {expanded &&
          (cancellable.length > 1 || transfers.some((row) => isFinished(row.status.kind))) && (
            <div className="transfer-tools">
              {cancellable.length > 1 && (
                <button
                  className="tm-btn tm-btn-sm tm-btn-ghost"
                  type="button"
                  onClick={() => void store.cancelGroup(cancellable.map((t) => t.id))}
                >
                  Cancel all
                </button>
              )}
              {transfers.some((row) => isFinished(row.status.kind)) && (
                <button
                  className="tm-btn tm-btn-sm tm-btn-ghost"
                  type="button"
                  data-tip="Remove finished rows. Transferred files stay in their destination."
                  onClick={() => void store.clearHistory()}
                >
                  Clear history
                </button>
              )}
            </div>
          )}
      </div>
      <TransferRecovery
        store={store}
        hostNames={hostNames}
        queueState={JSON.stringify([
          expanded,
          transfers.map((row) => [row.id, row.status.kind, row.cleaning]),
        ])}
      />
      <div id={listId} hidden={!expanded} className="transfer-body">
        {typeof queueRead === "object" && <p role="alert">{visibleText(queueRead.error)}</p>}
        {queueRead === "ready" && transfers.length === 0 && (
          <p className="transfer-empty">No transfers in history yet.</p>
        )}
        <ul aria-label="Transfers" className="transfer-list">
          {expanded &&
            transfers.map((row) => (
              <TransferRow
                key={row.id}
                row={row}
                store={store}
                reveal={reveal}
                hostNames={hostNames}
                identifyByRoute={repeatedNames.has(row.name)}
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
  identifyByRoute,
}: {
  row: TransferView;
  identifyByRoute: boolean;
  store: FilesStore;
  reveal: (row: TransferView) => void;
  hostNames: ReadonlyMap<string, string>;
}) {
  const routeId = useId();
  const name = visibleRouteText(row.name);
  const dest = transferDestination(row);
  const srcHost = row.direction === "download" ? row.hosts[0] : undefined;
  const source = visibleRouteText(displayPath(row.source));
  const from = srcHost
    ? visibleRouteText(transferHostName(hostNames, srcHost)) + ": " + source
    : source;
  const route = `${from} → ${visibleRouteText(transferHostName(hostNames, dest.host))}: ${visibleRouteText(displayPath(dest.path))}`;
  const detail = identifyByRoute ? ", " + route : "";
  return (
    <li data-state={tone(row.status.kind)}>
      <span className="transfer-file">
        <strong>{name}</strong>
        <span id={routeId} className="transfer-route" title={route}>
          {route}
        </span>
      </span>
      <span className="transfer-size">
        {row.total === null ? "Size unknown" : sizeText(row.total)}
      </span>
      <progress
        aria-label={name + " progress" + detail}
        max={row.total || 1}
        value={
          row.status.kind === "completed"
            ? row.total || 1
            : row.total && row.done !== null
              ? row.done
              : undefined
        }
      />
      <span
        className={
          row.status.kind === "failed" ? "transfer-state transfer-failed" : "transfer-state"
        }
      >
        {row.status.kind === "transferring" && row.total && !row.note && !row.stopping
          ? "Transferring · "
          : ""}
        {visibleText(statusText(row))}
      </span>
      <span className="transfer-acts">
        {row.status.kind === "conflict" &&
          CONFLICT_ACTIONS.map(([choice, label]) => (
            <button
              key={choice}
              className="tm-btn tm-btn-sm"
              type="button"
              disabled={
                row.cleaning ||
                (choice === "replace" && row.status.kind === "conflict" && !row.status.can_replace)
              }
              aria-label={label + " " + name + detail}
              aria-describedby={routeId}
              onClick={() => void store.resolve(row.id, row.revision, choice)}
            >
              {label}
            </button>
          ))}
        {actionsFor(row).map((action) => {
          const Icon = ICONS[action];
          return Icon ? (
            <button
              type="button"
              className="tm-icon-btn tm-icon-btn-sm"
              key={action}
              aria-label={LABELS[action] + " " + name + detail}
              data-tip={LABELS[action]}
              onClick={() => void store[action](row.id)}
            >
              <Icon />
            </button>
          ) : (
            <button
              type="button"
              className="tm-btn tm-btn-sm tm-btn-ghost"
              key={action}
              aria-label={LABELS[action] + " " + name + detail}
              onClick={() => void store[action](row.id)}
            >
              {LABELS[action]}
            </button>
          );
        })}
        {row.status.kind === "completed" && !row.publicationPending && (
          <button
            type="button"
            className="tm-icon-btn"
            data-reveal-transfer={row.id}
            aria-label={"Reveal " + name + " in destination" + detail}
            data-tip="Reveal in destination"
            onClick={() => reveal(row)}
          >
            <Reveal />
          </button>
        )}
      </span>
    </li>
  );
});
