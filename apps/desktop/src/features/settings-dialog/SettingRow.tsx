// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { type CSSProperties, useId, useState } from "react";

import { Button, Select, Switch, TextInput } from "@/design/index.ts";
import type { SelectOption } from "@/design/index.ts";
import {
  type IdentityView,
  type SettingValue,
  type SettingView,
  settingFromSpec,
} from "@/ipc/index.ts";

import { FONT_FALLBACK } from "./appearance.ts";
import type { Entry } from "./catalog.ts";

/** When a change takes effect; a change that applies at once says nothing, as in the reference. */
const EFFECT: Record<SettingView["apply"], string | undefined> = {
  now: undefined,
  apply: "Applies after Apply",
  newSessions: "Applies in new sessions",
  reconnect: "Applies after reconnecting",
  restart: "Applies after restarting Tauminus",
};

/**
 * Where the shown value comes from, in words (spec 22.2-R3). As in the
 * reference, only Host scope says it: in App scope a value is the App's.
 */
function sourceNote(view: SettingView, hostName: string | undefined): string | undefined {
  if (hostName === undefined) return undefined;
  if (view.source === "host") return `Overridden for ${hostName}`;
  return view.source === "default" ? "Inherited from App (default)" : "Inherited from App";
}

/** The room a field leaves at its right for its unit. */
function unitWidth(unit: string): CSSProperties & Record<`--${string}`, string> {
  return { "--tm-unit-w": `${unit.length}ch` };
}

/** Ignore collapsed whitespace and invisible formatting when comparing saved names. */
function identityLabelKey(text: string): string {
  return text
    .replaceAll(/\p{Default_Ignorable_Code_Point}/gu, "")
    .trim()
    .replace(/\s+/gu, " ");
}

function identityOptions(identities: readonly IdentityView[], value: string): SelectOption[] {
  const labels = new Set<string>();
  const duplicates = new Set<string>();
  for (const { name } of identities) {
    const key = identityLabelKey(name);
    if (labels.has(key)) duplicates.add(key);
    labels.add(key);
  }
  const options: SelectOption[] = [{ value: "", label: "No default identity" }];
  for (const { id, name, user } of identities) {
    let label = name;
    let key = identityLabelKey(name);
    if (duplicates.has(key)) {
      const detail = user ? `${user}, ${id}` : id;
      // A literal name can already include another identity's qualifier.
      do {
        label += ` [${detail}]`;
        key = identityLabelKey(label);
      } while (labels.has(key));
      labels.add(key);
    }
    options.push({ value: id, label: `Vault · ${label}`, searchLabel: label });
  }
  if (!options.some((option) => option.value === value)) {
    options.push({ value, label: "Saved identity unavailable", disabled: true });
  }
  return options;
}

interface RowProps {
  entry: Entry;
  identities?: readonly IdentityView[] | undefined;
  /** `undefined` when the store has no such setting. */
  view: SettingView | undefined;
  /** The scope's host, when the scope is Host. */
  host: { id: string; name: string } | undefined;
  /** The value typed and not applied yet. */
  pending: SettingValue | undefined;
  error: string | undefined;
  fontAvailable: (family: string) => boolean;
  onChange: (value: SettingValue) => void;
  onOverride: () => void;
  overrideLabel?: string;
  onUseApp: () => void;
}

/** One setting: label, description, control, and what it says about its value. */
export function SettingRow({
  entry,
  identities,
  view,
  host,
  pending,
  error,
  fontAvailable,
  onChange,
  onOverride,
  overrideLabel,
  onUseApp,
}: RowProps) {
  const controlId = useId();
  const noteId = useId();
  if (!view) {
    return (
      <div className="tm-set-row">
        <div className="tm-set-text">
          <span className="tm-set-label">{entry.label}</span>
          <p className="tm-set-desc">{entry.description}</p>
          <p className="tm-set-meta">This build does not have this setting.</p>
        </div>
      </div>
    );
  }
  const current = settingFromSpec(view.value);
  const shown = pending ?? current;
  const inherited = host !== undefined && view.source !== "host";
  const selectHost = entry.id === "notify.mute" && host === undefined;
  const lockReason = selectHost
    ? "Select a host scope to mute it."
    : inherited
      ? "Inherited from App. Choose Override to change it."
      : undefined;
  const missing =
    entry.font && typeof shown === "string" && !fontAvailable(shown) ? shown : undefined;
  const control = (() => {
    const kind = view.kind;
    if (kind.type === "bool" && entry.id === "files.autoSave") {
      return (
        <Select
          id={controlId}
          value={shown ? "after" : "off"}
          options={[
            { value: "after", label: "After a short delay" },
            { value: "off", label: "Off" },
          ]}
          disabled={inherited}
          aria-describedby={noteId}
          onChange={(choice) => onChange(choice === "after")}
        />
      );
    }
    if (kind.type === "bool") {
      return (
        <Switch
          id={controlId}
          checked={shown === true}
          disabled={inherited || selectHost}
          {...(lockReason ? { reason: lockReason } : {})}
          onChange={onChange}
        />
      );
    }
    if (kind.type === "choice" || entry.id === "connections.identity") {
      const options: SelectOption[] =
        kind.type === "choice"
          ? kind.options.map((value) => {
              const reason = entry.unavailableOptions?.[value];
              const base = entry.optionLabels?.[value] ?? value;
              const label = entry.font && !fontAvailable(value) ? `${base} (not installed)` : base;
              return { value, label, ...(reason ? { disabled: true, reason } : {}) };
            })
          : identityOptions(identities ?? [], String(shown));
      return (
        <Select
          id={controlId}
          value={String(shown)}
          options={options}
          describeValue={entry.id === "connections.identity"}
          disabled={inherited}
          {...(lockReason ? { reason: lockReason } : {})}
          aria-describedby={noteId}
          onChange={onChange}
        />
      );
    }
    return (
      <TextControl
        id={controlId}
        describedBy={noteId}
        kind={kind}
        value={shown}
        unit={entry.unit}
        placeholder={entry.placeholder}
        validateText={entry.validateText}
        disabled={inherited}
        onChange={onChange}
      />
    );
  })();
  const source = sourceNote(view, host?.name);
  return (
    <div className="tm-set-row" data-inherited={inherited || undefined}>
      <div className="tm-set-text">
        <label htmlFor={controlId} className="tm-set-label">
          {entry.label}
        </label>
        <p className="tm-set-desc" data-tip={entry.description}>
          {entry.description}
        </p>
        <p id={noteId} className="tm-set-meta">
          {source ? (
            <span className={view.source === "host" ? "tm-set-over" : undefined}>{source}</span>
          ) : null}
          <span>{view.device || view.localOnly ? "This device only" : "Syncs"}</span>
          {EFFECT[view.apply] ? <span>{EFFECT[view.apply]}</span> : null}
          {pending !== undefined ? <span className="tm-set-pending">Not applied yet</span> : null}
          {missing ? (
            <span className="tm-set-warn">
              Not installed on this device. Showing {entry.fontFallback ?? FONT_FALLBACK}.
            </span>
          ) : null}
        </p>
        {error ? (
          <p className="tm-set-error" role="alert">
            {error}
          </p>
        ) : null}
      </div>
      <div className="tm-set-ctl">
        {control}
        {host ? (
          inherited ? (
            <Button size="sm" onClick={onOverride}>
              {overrideLabel ?? `Override for ${host.name}`}
            </Button>
          ) : (
            <Button size="sm" onClick={onUseApp}>
              Use app value
            </Button>
          )
        ) : null}
      </div>
    </div>
  );
}

function TextControl({
  id,
  describedBy,
  kind,
  validateText,
  value,
  unit,
  placeholder,
  disabled,
  onChange,
}: {
  id: string;
  describedBy: string;
  placeholder: string | undefined;
  validateText: Entry["validateText"];
  kind: Extract<SettingView["kind"], { type: "int" | "text" }>;
  value: SettingValue;
  unit: string | undefined;
  disabled: boolean;
  onChange: (value: SettingValue) => void;
}) {
  // The text typed while it is not a valid value. Otherwise the value shows.
  const [draft, setDraft] = useState<string>();
  const errorId = `${id}-error`;
  const validate = (text: string) => problem(kind, text) ?? validateText?.(text);
  const invalid = draft === undefined ? undefined : validate(draft);
  return (
    <span className="tm-set-num">
      <span className="tm-set-field" style={unit ? unitWidth(unit) : undefined}>
        <TextInput
          id={id}
          value={draft ?? String(value)}
          placeholder={placeholder}
          disabled={disabled}
          inputMode={kind.type === "int" ? "numeric" : undefined}
          aria-describedby={invalid ? `${describedBy} ${errorId}` : describedBy}
          aria-invalid={invalid ? true : undefined}
          onBlur={() => setDraft(undefined)}
          onChange={(e) => {
            const text = e.currentTarget.value;
            if (validate(text)) {
              setDraft(text);
              return;
            }
            setDraft(undefined);
            onChange(kind.type === "int" ? Number(text) : text);
          }}
        />
        {unit ? <span className="tm-set-unit">{unit}</span> : null}
      </span>
      {invalid ? (
        <span id={errorId} className="tm-set-error" role="alert">
          {invalid}
        </span>
      ) : null}
    </span>
  );
}

/** Why `text` is not a value of the setting, or `undefined` when it is one. */
function problem(
  kind: Extract<SettingView["kind"], { type: "int" | "text" }>,
  text: string,
): string | undefined {
  if (kind.type === "text") {
    return new TextEncoder().encode(text).length > kind.max
      ? `Use at most ${kind.max} bytes.`
      : undefined;
  }
  const n = Number(text);
  const ok =
    /^\s*[+-]?\d+\s*$/u.test(text) && Number.isSafeInteger(n) && n >= kind.min && n <= kind.max;
  return ok ? undefined : `Enter a whole number from ${kind.min} to ${kind.max}.`;
}
