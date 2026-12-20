// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type ReactNode,
  type Ref,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useRef,
  useState,
} from "react";

import { Select } from "@/design/Select.tsx";
import { Button } from "@/design/Button.tsx";
import type { VaultStore } from "@/features/vault/vault-store.ts";
import type { CsvField, CsvPreview, IdentityView, PreviewImportKind } from "@/ipc/index.ts";

import { type HostsStore, IMPORT_SOURCES, messageOf, puttyScanLimit } from "./hosts-store.ts";

const DESTINATIONS: Record<CsvField, string> = {
  name: "Name",
  host: "Host address",
  user: "User",
  port: "Port",
  group: "Folder",
  protocol: "Protocol",
  id: "Container ID",
  parent: "Parent ID",
  nodeType: "Node type",
};
function isField(value: string): value is CsvField {
  return Object.hasOwn(DESTINATIONS, value);
}

const PAGE = 50;

type ReviewedPreview = CsvPreview & { identities: Map<string, IdentityView> };

/** Opens the host review for a source chosen by the caller. */
export type FileImportHandle = { open: (kind: PreviewImportKind) => void };

export function FileImportForm({
  store,
  busy,
  onApplying,
  vault,
  ref,
}: {
  store: HostsStore;
  busy: boolean;
  onApplying?: (active: boolean) => void;
  vault: VaultStore;
  /** Given, the caller draws the source picker and opens a preview with `open`. */
  ref?: Ref<FileImportHandle>;
}) {
  const [kind, setKind] = useState<PreviewImportKind>("csv");
  const [preview, setPreview] = useState<ReviewedPreview>();
  const [chosen, setChosen] = useState(new Map<string, number>());
  const [page, setPage] = useState(0);
  const [importing, setImporting] = useState(false);
  useLayoutEffect(() => {
    if (!importing || !onApplying) return undefined;
    onApplying(true);
    return () => onApplying(false);
  }, [importing, onApplying]);
  const [working, setWorking] = useState(false);
  const selectionStarted = useRef(false);
  const [error, setError] = useState<string>();
  const owner = useRef<{ alive: boolean; token?: number }>({ alive: false });
  useEffect(() => {
    const current = owner.current;
    current.alive = true;
    return () => {
      current.alive = false;
      if (current.token !== undefined) void store.csvDiscard(current.token).catch(() => {});
    };
  }, [store]);

  const receive = async (next: CsvPreview, previous?: ReviewedPreview) => {
    if (!owner.current.alive) {
      void store.csvDiscard(next.previewId).catch(() => {});
      return;
    }
    owner.current.token = next.previewId;
    setPreview(undefined);
    const listed = next.rows.some((row) => row.identity !== null)
      ? await vault.fileImportIdentities(next.previewId)
      : [];
    const identities = new Map(listed.map((item) => [item.id, item]));
    if (!owner.current.alive || owner.current.token !== next.previewId) return;
    setPreview({ ...next, identities });
    const changed = new Set(next.changedIdentities);
    const selectedItems =
      previous && selectionStarted.current
        ? new Map(
            previous.rows
              .filter((row, at) => chosen.get(row.name) === at)
              .map((row) => [row.sourceItem, row]),
          )
        : undefined;
    const first = new Map<string, number>();
    next.rows.forEach((row, i) => {
      if (row.problem !== null || first.has(row.name)) return;
      if (selectedItems) {
        const old = selectedItems.get(row.sourceItem);
        if (
          !old ||
          old.name !== row.name ||
          old.address !== row.address ||
          old.user !== row.user ||
          old.port !== row.port ||
          old.identity !== row.identity ||
          (kind === "putty" &&
            (old.transport !== row.transport ||
              // The label hides the command, so matching labels cannot confirm the same route.
              row.transport === "Proxy command" ||
              old.jumps?.join("\0") !== row.jumps?.join("\0") ||
              old.keyOmitted !== row.keyOmitted ||
              old.proxyPasswordOmitted !== row.proxyPasswordOmitted)) ||
          (row.identity !== null &&
            (changed.has(row.identity) ||
              previous?.identities.get(row.identity)?.user !== identities.get(row.identity)?.user))
        )
          return;
      }
      first.set(row.name, i);
    });
    selectionStarted.current ||= next.rows.some((row) => row.problem === null);
    setChosen(first);
    setPage(0);
  };
  const run = async (action: () => Promise<void>) => {
    if (busy || working) return;
    setWorking(true);
    setError(undefined);
    try {
      await action();
    } catch (failure) {
      if (owner.current.alive && store.getSnapshot().backgroundImport?.kind !== "failed")
        setError(messageOf(failure));
    } finally {
      if (owner.current.alive) setWorking(false);
    }
  };
  const discard = async () => {
    if (owner.current.token !== undefined) await store.csvDiscard(owner.current.token);
    delete owner.current.token;
    if (owner.current.alive) setPreview(undefined);
  };
  const choose = async (source: PreviewImportKind) => {
    const previous = source === "putty" && kind === source ? preview : undefined;
    if (!previous) selectionStarted.current = false;
    await discard();
    if (!owner.current.alive) return;
    setKind(source);
    const next = await store.filePreview(source);
    if (next) await receive(next, previous);
  };
  const remap = async (at: number, field: CsvField | null) => {
    if (!preview) return;
    const fields = preview.columns.map((col, i) =>
      i === at ? field : col.field === field ? null : col.field,
    );
    await receive(await store.csvRemap(preview.previewId, fields), preview);
  };
  const apply = async () => {
    if (!preview) return;
    setImporting(true);
    try {
      await store.importSelectedFile(kind, preview.previewId, [...chosen.values()]);
    } finally {
      if (owner.current.alive) {
        setImporting(false);
      }
    }
    delete owner.current.token;
    if (owner.current.alive) setPreview(undefined);
  };
  useImperativeHandle(ref, () => ({ open: (source) => void run(() => choose(source)) }));
  const disabled = working || busy;
  const rows =
    kind === "csv" && !preview?.columns.some((column) => column.field === "host")
      ? []
      : (preview?.rows ?? []);
  const columns: ReactNode[] = [];
  const locked: ReactNode[] = [];
  if (kind === "csv") {
    preview?.columns.forEach((column, i) => {
      (column.locked ? locked : columns).push(
        <div
          // oxlint-disable-next-line react/no-array-index-key -- CSV headers can repeat. Their positions identify mappings.
          key={i}
          className="grid grid-cols-[minmax(0,45%)_minmax(0,1fr)] items-center gap-[1%]"
        >
          <span className="break-words">{column.name}</span>
          <Select
            aria-label={`Column ${i + 1}: ${column.name}`}
            disabled={disabled || column.locked}
            reason={column.locked ? "Credential columns cannot be imported" : "Import in progress"}
            value={column.field ?? ""}
            onChange={(value) => void run(() => remap(i, isField(value) ? value : null))}
            options={[
              { value: "", label: column.locked ? "Ignore credential" : "Ignore" },
              ...Object.entries(DESTINATIONS).map(([value, label]) => ({ value, label })),
            ]}
          />
        </div>,
      );
    });
  }
  return (
    <div className="mt-2 space-y-2 empty:hidden">
      {ref ? null : (
        <div className="flex flex-wrap gap-1">
          <Button size="sm" disabled={disabled} onClick={() => void run(() => choose("putty"))}>
            PuTTY on this computer
          </Button>
          <Button size="sm" disabled={disabled} onClick={() => void run(() => choose("mobaXterm"))}>
            MobaXterm (.ini, .mxtsessions)…
          </Button>
          <Button size="sm" disabled={disabled} onClick={() => void run(() => choose("csv"))}>
            A CSV file…
          </Button>
        </div>
      )}
      {error && <p role="alert">{error}</p>}
      {preview && (
        <section
          aria-label={(kind === "csv" ? "CSV" : IMPORT_SOURCES[kind]) + " import preview"}
          className="tm-file-preview space-y-2"
        >
          {kind === "csv" && (
            <fieldset className="tm-file-mapping grid min-w-0" aria-label="Map CSV columns">
              <div className="flex flex-wrap items-end justify-between gap-2">
                <div>
                  <h3>CSV import preview</h3>
                  Map CSV columns
                </div>
                <Button
                  size="sm"
                  className="mb-0.5"
                  disabled={disabled}
                  onClick={() =>
                    void run(async () => {
                      await receive(
                        await store.csvRemap(
                          preview.previewId,
                          preview.columns.map((column) => column.field),
                        ),
                        preview,
                      );
                    })
                  }
                >
                  Refresh preview
                </Button>
              </div>
              {columns}
              {locked.length > 0 && (
                <details className="mt-1">
                  <summary className="cursor-pointer py-1.5">
                    Ignored credential columns ({locked.length})
                  </summary>
                  <div className="grid gap-1">{locked}</div>
                </details>
              )}
            </fieldset>
          )}
          {preview.omittedColumns > 0 && (
            <p>{preview.omittedColumns} additional columns omitted.</p>
          )}
          {preview.omittedRows > 0 && (
            <p>
              {kind === "putty"
                ? puttyScanLimit(preview.omittedRows)
                : `${preview.omittedRows} additional rows omitted`}
              .
            </p>
          )}
          <fieldset>
            <legend>Choose hosts ({chosen.size} selected)</legend>
            {preview.rows.length === 0 && (
              <p>
                {kind === "putty"
                  ? "No PuTTY or KiTTY sessions in the reviewed entries."
                  : "No host rows in this file."}
              </p>
            )}
            {rows.slice(page * PAGE, (page + 1) * PAGE).map((row, offset) => {
              const i = page * PAGE + offset;
              const selected = chosen.get(row.name);
              const identity =
                row.identity === null ? undefined : preview.identities.get(row.identity);
              const user = identity?.user ?? (row.identity && !identity ? null : row.user);
              return (
                <label key={row.sourceItem} className="flex items-start gap-2 break-words">
                  <input
                    type="checkbox"
                    disabled={disabled || row.problem !== null}
                    checked={selected === i}
                    onChange={(event) => {
                      const next = new Map(chosen);
                      if (event.target.checked) next.set(row.name, i);
                      else next.delete(row.name);
                      setChosen(next);
                    }}
                  />
                  <span>
                    Item {row.sourceItem}: {row.name}
                    {row.address && `, ${user ? `${user}@` : ""}${row.address}:${row.port}`}
                    {identity && ` (vault identity ${identity.name}, ${identity.id})`}
                    {identity?.user && " (sign-in user from identity)"}
                    {identity?.user &&
                      row.user &&
                      row.user !== identity.user &&
                      ` (configured user ${row.user})`}
                    {identity && !user && " (local account)"}
                    {row.identity &&
                      !identity &&
                      ` (uses the account from vault identity ${row.identity} when set${row.user ? `, fallback ${row.user}` : ""})`}
                    {kind === "putty" &&
                      row.address &&
                      !row.problem &&
                      row.jumps &&
                      `, SSH route: ${[row.transport, ...row.jumps].filter(Boolean).join(" → ") || "direct"}`}
                    {row.group.length > 0 && `, folder ${row.group.join("/")}`}
                    {row.folderShortened && " (source folder shortened)"}
                    {row.keyOmitted && " (private key omitted: unsupported format)"}
                    {row.proxyPasswordOmitted && " (ProxyPassword omitted)"}
                    {!row.folderAvailable && " (requested folder cannot be created)"}
                    {row.problem && ` (${row.problem})`}
                    {selected !== undefined &&
                      selected !== i &&
                      ` (duplicate of item ${preview.rows[selected]?.sourceItem})`}
                  </span>
                </label>
              );
            })}
          </fieldset>
          {rows.length > PAGE && (
            <div className="flex gap-2">
              <Button size="sm" disabled={page === 0 || disabled} onClick={() => setPage(page - 1)}>
                Previous hosts
              </Button>
              <Button
                size="sm"
                disabled={(page + 1) * PAGE >= preview.rows.length || disabled}
                onClick={() => setPage(page + 1)}
              >
                Next hosts
              </Button>
            </div>
          )}
          <div className="tm-file-actions flex flex-wrap gap-2 border-t border-line pt-3">
            <Button
              size="sm"
              variant="primary"
              busy={importing}
              disabled={disabled || chosen.size === 0}
              onClick={() => void run(apply)}
            >
              Import selected hosts
            </Button>
            <Button size="sm" disabled={disabled} onClick={() => void run(discard)}>
              Cancel preview
            </Button>
          </div>
        </section>
      )}
    </div>
  );
}
