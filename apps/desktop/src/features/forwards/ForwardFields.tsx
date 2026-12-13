// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useEffect, useId, useRef } from "react";

import { Select } from "@/design/Select.tsx";
import type { ForwardKindSpec } from "@/ipc/index.ts";

import {
  MAX_FORWARDS,
  type RuleError,
  type RuleField,
  type RuleRow,
  isKind,
  newRow,
  opensToNetwork,
} from "./rules.ts";

const FIELD = "tm-input";

const KINDS: { kind: ForwardKindSpec; name: string; hint: string }[] = [
  { kind: "local", name: "Local (-L)", hint: "Listen here, connect from the server" },
  { kind: "remote", name: "Remote (-R)", hint: "Listen on the server, connect from here" },
  {
    kind: "dynamic",
    name: "SOCKS (-D)",
    hint: "A SOCKS proxy here that reaches out from the server",
  },
];

/**
 * A host's forwarding rules in the host editor. `error` is the problem
 * `rulesToSave` found; it shows at the field it names. Each failed save
 * passes a new one, which opens the section and focuses that field again,
 * even after the section was closed with the same problem showing.
 */
export function ForwardFields({
  rows,
  onChange,
  error,
}: {
  rows: readonly RuleRow[];
  onChange: (rows: RuleRow[]) => void;
  error?: RuleError | undefined;
}) {
  const detailsRef = useRef<HTMLDetailsElement>(null);
  useEffect(() => {
    const details = detailsRef.current;
    if (!error || !details) return;
    details.open = true;
    details.querySelector<HTMLElement>('[aria-invalid="true"]')?.focus();
  }, [error]);
  const update = (index: number, patch: Partial<RuleRow>) =>
    onChange(rows.map((row, i) => (i === index ? { ...row, ...patch } : row)));
  return (
    <details
      ref={detailsRef}
      className="rounded border border-line bg-surface-2 px-3 py-2 mb-3"
      open={rows.length > 0}
    >
      <summary className="cursor-pointer select-none">
        Port forwarding{rows.length > 0 ? ` (${rows.length})` : ""}
      </summary>
      <div className="mt-2 flex flex-col gap-3">
        {rows.map((row, index) => (
          <RuleFields
            key={row.uid}
            row={row}
            error={error?.index === index ? error : undefined}
            onChange={(patch) => update(index, patch)}
            onRemove={() => onChange(rows.filter((_, i) => i !== index))}
          />
        ))}
        <div className="flex flex-wrap gap-2">
          {KINDS.map(({ kind, name, hint }) => (
            <button
              key={kind}
              type="button"
              title={hint}
              disabled={rows.length >= MAX_FORWARDS}
              className="tm-btn tm-btn-sm text-xs"
              onClick={() => onChange([...rows, newRow(kind)])}
            >
              Add {name}
            </button>
          ))}
        </div>
        <p className="text-xs opacity-60">
          Port 0 lets the system pick one. Start and stop rules from the command palette.
          {rows.length >= MAX_FORWARDS ? ` A host keeps at most ${MAX_FORWARDS} rules.` : ""}
        </p>
      </div>
    </details>
  );
}

function RuleFields({
  row,
  error,
  onChange,
  onRemove,
}: {
  row: RuleRow;
  /** This rule's problem, shown under the row of the field it names. */
  error: RuleError | undefined;
  onChange: (patch: Partial<RuleRow>) => void;
  onRemove: () => void;
}) {
  const custom = row.bind !== "loopback" && row.bind !== "any";
  const side = row.kind === "remote" ? "the server" : "this machine";
  const errorId = useId();
  /** Marks the field `error` names and ties it to the message. */
  const invalid = (field: RuleField) =>
    error?.field === field
      ? { "aria-invalid": true as const, "aria-describedby": errorId }
      : { "aria-invalid": undefined, "aria-describedby": undefined };
  /** The message, under the row that holds one of `fields`. */
  const message = (...fields: RuleField[]) =>
    error && fields.includes(error.field) ? (
      <p id={errorId} role="alert" className="mb-2 text-danger">
        {error.message}
      </p>
    ) : null;
  return (
    <fieldset className="rounded border border-current/10 p-2" aria-label={row.label || "New rule"}>
      <div className="mb-2 grid grid-cols-[1fr_9rem_auto] gap-2">
        <input
          aria-label="Rule name"
          value={row.label}
          onChange={(e) => onChange({ label: e.target.value })}
          placeholder="Name, as postgres"
          {...invalid("label")}
          className={FIELD}
        />
        <Select
          aria-label="Kind"
          value={row.kind}
          options={KINDS.map(({ kind, name }) => ({ value: kind, label: name }))}
          onChange={(kind) => {
            if (isKind(kind)) onChange({ kind });
          }}
        />
        <button
          type="button"
          aria-label="Remove rule"
          className="tm-btn tm-btn-ghost tm-btn-sm"
          onClick={onRemove}
        >
          ×
        </button>
      </div>
      {message("label")}
      <div className="mb-2 grid grid-cols-[9rem_1fr_6rem] gap-2">
        <Select
          aria-label={`Listen on ${side}`}
          value={custom ? "custom" : row.bind}
          options={[
            { value: "loopback", label: `Only ${side}` },
            { value: "any", label: "Every interface" },
            { value: "custom", label: "One address" },
          ]}
          onChange={(value) => onChange({ bind: value === "custom" ? "" : value })}
        />
        <input
          aria-label="Listen address"
          disabled={!custom}
          value={custom ? row.bind : ""}
          onChange={(e) => onChange({ bind: e.target.value })}
          placeholder={custom ? "192.168.1.5" : ""}
          spellCheck={false}
          {...invalid("bind")}
          className={`${FIELD} font-mono`}
        />
        <input
          aria-label="Listen port"
          value={row.port}
          onChange={(e) => onChange({ port: e.target.value })}
          inputMode="numeric"
          placeholder="port"
          {...invalid("port")}
          className={FIELD}
        />
      </div>
      {message("bind", "port")}
      {row.kind === "remote" && (
        <p className="mb-2 text-xs opacity-60">
          The server&apos;s GatewayPorts setting has the last word on where it listens.
        </p>
      )}
      {row.kind !== "dynamic" && (
        <div className="mb-2 grid grid-cols-[1fr_6rem] gap-2">
          <input
            aria-label={
              row.kind === "local"
                ? "Destination, as the server sees it"
                : "Destination, as this machine sees it"
            }
            value={row.toHost}
            onChange={(e) => onChange({ toHost: e.target.value })}
            placeholder="localhost"
            spellCheck={false}
            {...invalid("toHost")}
            className={`${FIELD} font-mono`}
          />
          <input
            aria-label="Destination port"
            value={row.toPort}
            onChange={(e) => onChange({ toPort: e.target.value })}
            inputMode="numeric"
            placeholder="port"
            {...invalid("toPort")}
            className={FIELD}
          />
        </div>
      )}
      {row.kind !== "dynamic" && message("toHost", "toPort")}
      <label className="flex items-center gap-2 text-xs">
        <input
          type="checkbox"
          checked={row.autoStart}
          onChange={(e) => onChange({ autoStart: e.target.checked })}
        />
        <span>Start when the host connects</span>
      </label>
      {row.bind.trim() && opensToNetwork(row.bind) && (
        <p className="mt-1 text-xs text-danger">
          Other machines on the network can use this tunnel.
        </p>
      )}
    </fieldset>
  );
}
