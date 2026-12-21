// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useUiText } from "@/design/language.ts";
import { type CSSProperties, useId, useState } from "react";

import { composing, shown as onScreen } from "@/design/focus.ts";
import { Button, IconButton, Select, Switch, TextInput } from "@/design/index.ts";
import type { SelectOption } from "@/design/index.ts";
import {
  type IdentityView,
  type SettingValue,
  type SettingView,
  settingFromSpec,
  typographyStep,
} from "@/ipc/index.ts";

import { Minus, Plus, Undo } from "@/design/icons.tsx";
import "./number-stepper.css";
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
  appValue?: SettingValue | undefined;
  offline?: boolean;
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
  onChange: (value: SettingValue, direction?: -1 | 1) => void;
  onOverride: () => void;
  overrideLabel?: string;
  onUseApp: () => void;
}

/** One setting: label, description, control, and what it says about its value. */
export function SettingRow({
  entry,
  appValue,
  offline,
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
  const t = useUiText();
  const controlId = useId();
  const metaId = useId();
  const storageId = useId();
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
  const lockReason =
    offline && view.storedOnHost ? "Connect to this host to edit this setting." : undefined;
  const disabled = Boolean(lockReason);
  const missing =
    entry.font && typeof shown === "string" && !fontAvailable(shown) ? shown : undefined;
  const onHost = host && view.storedOnHost;
  const showStorage = onHost || entry.id === "agents.defaultRuntime";
  const storage = t(
    onHost ? "Stored on the host" : view.device || view.localOnly ? "This device only" : "Syncs",
  );
  const noteId = showStorage ? metaId : `${storageId} ${metaId}`;
  const control = (() => {
    const kind = view.kind;
    if (kind.type === "int" && typeof shown === "number" && view.default.int !== undefined) {
      return (
        <NumberStepper
          id={controlId}
          describedBy={noteId}
          entry={entry}
          kind={kind}
          value={shown}
          initial={view.default.int}
          pendingEdit={view.apply !== "now"}
          disabled={disabled}
          onChange={onChange}
        />
      );
    }
    if (kind.type === "bool" && entry.id === "files.autoSave") {
      return (
        <Select
          id={controlId}
          value={shown ? "after" : "off"}
          options={[
            { value: "after", label: "After a short delay" },
            { value: "off", label: "Off" },
          ]}
          disabled={disabled}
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
          disabled={disabled}
          aria-describedby={noteId}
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
              const icon =
                entry.id === "appearance.theme" ? (
                  <span className="tm-theme-sample" data-theme-sample={value} />
                ) : undefined;
              return { value, label, icon, ...(reason ? { disabled: true, reason } : {}) };
            })
          : identityOptions(identities ?? [], String(shown));
      return (
        <Select
          id={controlId}
          value={String(shown)}
          options={options}
          describeValue={entry.id === "connections.identity"}
          disabled={disabled}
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
        disabled={disabled}
        // An instant setting takes effect on each write (a shorter retention deletes
        // history), so it waits until the edit is done; a pending one waits for Apply.
        whenDone={view.apply === "now"}
        onChange={onChange}
      />
    );
  })();
  const app = inherited ? current : appValue;
  const valueLabel =
    entry.id === "connections.identity"
      ? (identities?.find((i) => i.id === app)?.name ?? (app ? "Unavailable" : "None"))
      : typeof app === "boolean"
        ? app
          ? "On"
          : "Off"
        : (app ?? "Unavailable");
  const effect = EFFECT[view.apply];
  return (
    <div className="tm-set-row" data-setting={entry.id}>
      <div className="tm-set-text">
        <label htmlFor={controlId} className="tm-set-label" data-tip={storage}>
          {entry.label}
        </label>
        {!showStorage && (
          <span hidden id={storageId}>
            {storage}
          </span>
        )}
        <p id={metaId} className="tm-set-meta">
          {host && !inherited && (
            <span className="tm-set-over" data-tip={`${t("App")}: ${valueLabel}`}>
              Custom
            </span>
          )}
          {host && (
            <span className="tm-sr">
              {inherited ? "Inherited from App" : "Host override"}. App value {valueLabel}
            </span>
          )}
          {lockReason && <span aria-hidden="true">{lockReason}</span>}
          {showStorage && <span>{storage}</span>}
          {effect ? <span>{t(effect)}</span> : null}
          {pending !== undefined ? <span>Not applied yet</span> : null}
          {missing ? (
            <span className="tm-set-warn">
              Not installed on this device. Showing {entry.fontFallback ?? FONT_FALLBACK}.
            </span>
          ) : null}
        </p>
        {host ? (
          inherited ? (
            <Button
              className="tm-set-link tm-set-pin"
              size="sm"
              variant="ghost"
              disabled={disabled || pending !== undefined}
              reason={lockReason ?? "Apply or discard the pending change first."}
              onClick={onOverride}
            >
              {overrideLabel ?? "Pin value"}
            </Button>
          ) : (
            <Button
              className="tm-set-link"
              size="sm"
              variant="ghost"
              disabled={disabled}
              {...(lockReason ? { reason: lockReason } : {})}
              onClick={onUseApp}
            >
              Use app value
            </Button>
          )
        ) : null}
        <p className="tm-set-desc" data-tip={entry.description}>
          {entry.description}
        </p>
        {error ? (
          <p className="tm-set-error" role="alert">
            {error}
          </p>
        ) : null}
      </div>
      <div className="tm-set-ctl">{control}</div>
    </div>
  );
}

function NumberStepper({
  id,
  describedBy,
  entry,
  kind,
  value,
  initial,
  pendingEdit,
  disabled,
  onChange,
}: {
  id: string;
  describedBy: string;
  entry: Entry;
  kind: Extract<SettingView["kind"], { type: "int" }>;
  value: number;
  initial: number;
  pendingEdit: boolean;
  disabled: boolean;
  onChange: (n: number, direction?: -1 | 1) => void;
}) {
  const t = useUiText();
  const [draft, setDraft] = useState<string>();
  const { min, max } = kind;
  const precision = typographyStep(entry.id);
  // Scrollback steps by 1000 but accepts any in-range integer typed by the user.
  const step = precision ?? (entry.id === "terminal.scrollback" ? 1000 : 1);
  const unit = entry.unit ?? "";
  const error =
    draft === undefined
      ? undefined
      : (problem(kind, draft) ??
        (precision && Number(draft) % precision ? `${t("Step size")} ${step}${unit}` : undefined));
  const current = draft === undefined || error ? value : Number(draft);
  const commit = (n: number, direction?: -1 | 1) => {
    setDraft(undefined);
    if (!disabled && n !== value && n >= min && n <= max)
      onChange(n, draft === undefined ? direction : undefined);
  };
  const button = (action: "Increase" | "Decrease" | "Reset", target: number) => (
    <IconButton
      size="sm"
      label={`${t(action)} ${entry.label}`}
      icon={action === "Reset" ? <Undo /> : action === "Increase" ? <Plus /> : <Minus />}
      disabled={disabled || target === current || target < min || target > max}
      onMouseDown={(e) => e.preventDefault()}
      onClick={() =>
        commit(target, action === "Increase" ? 1 : action === "Decrease" ? -1 : undefined)
      }
    />
  );
  return (
    <span className="tm-set-num">
      <span className="tm-number-stepper">
        {button("Reset", initial)}
        <span className="tm-number-control">
          {button("Decrease", Math.max(min, current - step))}
          <TextInput
            style={{ width: Math.max(4, String(max).length) + "ch" }}
            id={id}
            inputMode="numeric"
            {...(precision
              ? { type: "number", min, max, step, "aria-valuetext": current + unit }
              : { type: "text" })}
            disabled={disabled}
            aria-invalid={error ? true : undefined}
            aria-describedby={error ? `${describedBy} ${id}-error` : describedBy}
            value={draft ?? value}
            onFocus={(e) => {
              if (draft === undefined) e.currentTarget.select();
            }}
            onChange={(e) => {
              const text = e.currentTarget.value;
              if (!precision && pendingEdit && !problem(kind, text)) commit(Number(text));
              else setDraft(text);
            }}
            onBlur={(e) => {
              if (onScreen(e.currentTarget)) commit(current);
            }}
            onKeyDown={(e) => {
              if (composing(e.nativeEvent) || e.ctrlKey || e.metaKey || e.altKey) return;
              switch (e.key) {
                case "Enter":
                  commit(current);
                  break;
                case "ArrowUp":
                  commit(Math.min(max, current + step), 1);
                  break;
                case "ArrowDown":
                  commit(Math.max(min, current - step), -1);
                  break;
                case "Home":
                  if (!precision) return;
                  commit(min);
                  break;
                case "End":
                  if (!precision) return;
                  commit(max);
                  break;
                default:
                  return;
              }
              e.preventDefault();
            }}
          />
          {unit && <span aria-hidden="true">{unit}</span>}
          {button("Increase", Math.min(max, current + step))}
        </span>
      </span>
      {error && (
        <span id={`${id}-error`} className="tm-set-error" role="alert">
          {error}
        </span>
      )}
    </span>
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
  whenDone,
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
  /**
   * Write once the edit is done (leaving the field, or Enter outside input method
   * composition), not per keystroke. A field hidden or removed with an edit in it
   * was not left by the user, so the edit is not written: Escape or a press outside
   * closing the dialog drops it, and while the dialog asks Keep editing or Discard,
   * or a phone layout goes back to the group list, it stays a draft.
   */
  whenDone: boolean;
  onChange: (value: SettingValue) => void;
}) {
  // The text typed and not written: while it is not a valid value, or, when the
  // write waits until the edit is done, until then. Otherwise the value shows.
  const [draft, setDraft] = useState<string>();
  const errorId = `${id}-error`;
  const validate = (text: string) => problem(kind, text) ?? validateText?.(text);
  const invalid = draft === undefined ? undefined : validate(draft);
  const parse = (text: string): SettingValue => (kind.type === "int" ? Number(text) : text);
  const finish = () => {
    const done = draft !== undefined && !disabled && !validate(draft) ? parse(draft) : value;
    if (done !== value) onChange(done);
    setDraft(undefined);
  };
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
          onBlur={(e) => {
            if (!whenDone) setDraft(undefined);
            // Focus also leaves when the field is hidden under it, as when the
            // dialog shows its Discard question or a phone goes back to the
            // groups. Only a blur that leaves the field on screen finishes.
            else if (onScreen(e.currentTarget)) finish();
          }}
          onKeyDown={(e) => {
            // The Enter that confirms an input method candidate can come with
            // isComposing false and keyCode 229; only an ordinary Enter finishes.
            if (whenDone && e.key === "Enter" && !composing(e.nativeEvent)) finish();
          }}
          onChange={(e) => {
            const text = e.currentTarget.value;
            if (whenDone || validate(text)) {
              setDraft(text);
              return;
            }
            setDraft(undefined);
            onChange(parse(text));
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
