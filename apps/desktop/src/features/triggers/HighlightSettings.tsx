// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import {
  type Dispatch,
  type FormEvent,
  type SetStateAction,
  memo,
  useCallback,
  useEffect,
  useId,
  useState,
  useSyncExternalStore,
} from "react";

import type {
  ActionSpec,
  RuleSpec,
  StyleSpec,
  TriggerSetView,
  TriggersClient,
} from "@/ipc/index.ts";

import { HighlightFields } from "@/features/hosts/HostEditForm.tsx";
import { inheritedHighlightSets } from "@/features/hosts/host-edit.ts";
import { type HostsStore, messageOf } from "@/features/hosts/hosts-store.ts";
import type { TriggersStore } from "./triggers-store.ts";

const BUTTON = "tm-btn tm-btn-ghost tm-btn-sm";
const FIELD = "tm-input";

/** The terminal palette's colours, by the index rules store. */
const PALETTE_NAMES = [
  "Black",
  "Red",
  "Green",
  "Yellow",
  "Blue",
  "Magenta",
  "Cyan",
  "White",
  "Bright black",
  "Bright red",
  "Bright green",
  "Bright yellow",
  "Bright blue",
  "Bright magenta",
  "Bright cyan",
  "Bright white",
] as const;

export interface HighlightDraft {
  original: TriggerSetView | undefined;
  saving: boolean;
  name: string;
  rules: RuleSpec[];
}

const draftFor = (original?: TriggerSetView): HighlightDraft => ({
  original,
  saving: false,
  name: original?.name ?? "",
  rules: original?.rules ?? [NEW_RULE],
});

export function hasHighlightEdits(draft: HighlightDraft | undefined): boolean {
  if (!draft) return false;
  const initial = draftFor(draft.original);
  return (
    draft.name !== initial.name || JSON.stringify(draft.rules) !== JSON.stringify(initial.rules)
  );
}

/** Highlight sets: add, edit, delete, and choose those every session gets. */
export function HighlightSettings({
  store,
  hosts,
  hostId,
  draft,
  setDraft,
  leaveEditor,
}: {
  store: TriggersStore;
  hosts: HostsStore;
  hostId: string | undefined;
  draft: HighlightDraft | undefined;
  setDraft: Dispatch<SetStateAction<HighlightDraft | undefined>>;
  leaveEditor: (then: () => void) => void;
}) {
  const state = useSyncExternalStore(store.subscribe, store.getSnapshot);
  const { view } = useSyncExternalStore(hosts.subscribe, hosts.getSnapshot);
  const host = view.hosts.find((h) => h.id === hostId);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");
  useEffect(() => {
    if (!store.getSnapshot().loaded) void store.load();
  }, [store]);
  const assign = async (ids: readonly string[]) => {
    if (!host || saving) return;
    setSaving(true);
    setError("");
    try {
      await hosts.setHighlightSets(host.id, host.settings.triggers ?? [], ids);
    } catch (err) {
      setError(messageOf(err));
    } finally {
      setSaving(false);
    }
  };
  const edit = useCallback(
    (id: string) => {
      const set = store.getSnapshot().sets.find((s) => s.id === id);
      if (set && draft?.original?.id !== id) leaveEditor(() => setDraft(draftFor(set)));
    },
    [draft?.original?.id, store, setDraft, leaveEditor],
  );
  const remove = useCallback((id: string) => void store.remove(id), [store]);
  const setDefault = useCallback(
    (id: string, on: boolean) => void store.setDefault(id, on),
    [store],
  );

  return (
    <section aria-label="Highlights and triggers" className="tm-set-rows">
      <h3>Highlights and triggers</h3>
      {hostId === undefined ? (
        <>
          <div>
            <button
              type="button"
              className={BUTTON}
              onClick={() => leaveEditor(() => setDraft(draftFor()))}
            >
              New set
            </button>
          </div>
          {draft && (
            <SetEditor
              key={draft.original?.id ?? "new"}
              draft={draft}
              onChange={setDraft}
              client={store.client}
              onSave={async (input) => {
                const pending = { ...draft, saving: true };
                setDraft(pending);
                const saved = await store.save(input);
                setDraft((current) => {
                  if (current !== pending) return current;
                  return saved ? undefined : draft;
                });
              }}
              onCancel={() => leaveEditor(() => setDraft(undefined))}
            />
          )}
          {state.loaded && state.sets.length === 0 && !draft && (
            <p className="opacity-70">
              No highlight sets yet. A set colours what its patterns match in a terminal; attach it
              to hosts and groups in their settings, or apply it to every session here.
            </p>
          )}
          <ul aria-label="Highlight sets" className="flex flex-col gap-1">
            {state.sets.map((set) => (
              <SetRow
                key={set.id}
                id={set.id}
                name={set.name}
                rules={set.rules.length}
                isDefault={set.rank !== null && set.rank !== undefined}
                onEdit={edit}
                onDelete={remove}
                onDefault={setDefault}
              />
            ))}
          </ul>
        </>
      ) : host && state.loaded ? (
        <fieldset disabled={saving}>
          <legend>Sets for {host.label}</legend>
          <HighlightFields
            value={host.settings.triggers ?? []}
            sets={state.sets}
            inherited={inheritedHighlightSets(
              view.groups,
              host.group ?? "",
              host.settings.triggers ?? [],
            )}
            onChange={(ids) => void assign(ids)}
          />
        </fieldset>
      ) : null}
      {(error || state.error) && <p role="alert">{error || state.error}</p>}
    </section>
  );
}

const SetRow = memo(function SetRow({
  id,
  name,
  rules,
  isDefault,
  onEdit,
  onDelete,
  onDefault,
}: {
  id: string;
  name: string;
  rules: number;
  isDefault: boolean;
  onEdit: (id: string) => void;
  onDelete: (id: string) => void;
  onDefault: (id: string, on: boolean) => void;
}) {
  return (
    <li className="flex items-center gap-2">
      <span className="min-w-0 flex-1 truncate">{name}</span>
      <span className="text-xs opacity-60">
        {rules} {rules === 1 ? "rule" : "rules"}
      </span>
      <label className="flex items-center gap-1 text-xs">
        <input
          type="checkbox"
          checked={isDefault}
          onChange={(e) => onDefault(id, e.target.checked)}
          aria-label={`Apply ${name} to every session`}
        />
        Every session
      </label>
      <button
        type="button"
        className={BUTTON}
        aria-label={`Edit ${name}`}
        onClick={() => onEdit(id)}
      >
        Edit
      </button>
      <button
        type="button"
        className={BUTTON}
        aria-label={`Delete ${name}`}
        onClick={() => onDelete(id)}
      >
        Delete
      </button>
    </li>
  );
});

const NEW_STYLE: StyleSpec = { fg: "1", bg: null, line: false };

const NEW_RULE: RuleSpec = {
  name: "",
  pattern: "",
  enabled: true,
  action: { kind: "highlight", style: NEW_STYLE },
};

/** What each action is called in the editor. */
const ACTIONS: { kind: ActionSpec["kind"]; label: string }[] = [
  { kind: "highlight", label: "Colour the match" },
  { kind: "notify", label: "Notify me" },
  { kind: "capture", label: "Keep the line" },
  { kind: "send", label: "Send text" },
];

/** A fresh action of `kind`, keeping what carries over from `from`. */
function actionOf(kind: ActionSpec["kind"], from: ActionSpec): ActionSpec {
  switch (kind) {
    case "highlight":
      return { kind, style: from.kind === "highlight" ? from.style : NEW_STYLE };
    case "send":
      return from.kind === "send" ? from : { kind, text: "", enter: true };
    case "notify":
    case "capture":
    default:
      return { kind: kind === "capture" ? "capture" : "notify" };
  }
}

function SetEditor({
  draft,
  onChange,
  client,
  onSave,
  onCancel,
}: {
  draft: HighlightDraft;
  onChange: (draft: HighlightDraft) => void;
  client: TriggersClient;
  onSave: (input: { id?: string; name: string; rules: RuleSpec[] }) => Promise<void>;
  onCancel: () => void;
}) {
  const { name, rules, original: set, saving } = draft;
  const nameId = useId();
  const change = (at: number, rule: RuleSpec) =>
    onChange({ ...draft, rules: rules.map((r, i) => (i === at ? rule : r)) });
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (saving) return;
    void onSave({
      ...(set ? { id: set.id } : {}),
      name,
      // An unnamed rule is called by its pattern.
      rules: rules.map((r) => ({
        ...r,
        name: r.name.trim() || Array.from(r.pattern).slice(0, 64).join(""),
      })),
    });
  };
  return (
    <form
      aria-label={set ? `Edit ${set.name}` : "New highlight set"}
      onSubmit={submit}
      className="mb-4 flex flex-col gap-2 rounded-lg border border-line bg-surface-1 p-3"
    >
      <fieldset disabled={saving} className="contents">
        <label htmlFor={nameId} className="text-xs opacity-70">
          Name
        </label>
        <input
          id={nameId}
          value={name}
          onChange={(e) => onChange({ ...draft, name: e.target.value })}
          className={FIELD}
          placeholder="Errors and warnings"
        />
        <p className="text-xs opacity-70">
          Patterns are regular expressions; <code>(?i)</code> ignores case. An earlier rule wins
          where two colour the same text. Other actions run once for each finished line of output,
          not in full-screen programs; sent text goes through the prod guard, and is not sent at a
          password prompt.
        </p>
        <ol aria-label="Rules" className="flex flex-col gap-2">
          {rules.map((rule, at) => (
            <RuleEditor
              // oxlint-disable-next-line react/no-array-index-key -- rules have no ids; order is the identity
              key={at}
              index={at}
              rule={rule}
              client={client}
              onChange={(next) => change(at, next)}
              onRemove={() => onChange({ ...draft, rules: rules.filter((_, i) => i !== at) })}
            />
          ))}
        </ol>
        <div className="flex justify-between gap-2">
          <button
            type="button"
            className={BUTTON}
            onClick={() => onChange({ ...draft, rules: [...rules, NEW_RULE] })}
            disabled={rules.length >= 100}
          >
            Add rule
          </button>
          <div className="flex gap-1">
            <button type="button" className={BUTTON} onClick={onCancel}>
              Cancel
            </button>
            <button type="submit" className={BUTTON} disabled={name.trim() === ""}>
              Save
            </button>
          </div>
        </div>
      </fieldset>
    </form>
  );
}

function RuleEditor({
  index,
  rule,
  client,
  onChange,
  onRemove,
}: {
  index: number;
  rule: RuleSpec;
  client: TriggersClient;
  onChange: (rule: RuleSpec) => void;
  onRemove: () => void;
}) {
  const [checked, setChecked] = useState<{ pattern: string; problem: string | null }>();
  const problem = checked?.pattern === rule.pattern ? checked.problem : null;
  useEffect(() => {
    if (rule.pattern === "") return undefined;
    let current = true;
    const timer = setTimeout(() => {
      client
        .check(rule.pattern)
        .then((found) => {
          if (current) setChecked({ pattern: rule.pattern, problem: found });
        })
        .catch(() => {});
    }, 200);
    return () => {
      current = false;
      clearTimeout(timer);
    };
  }, [client, rule.pattern]);
  const problemId = useId();
  const label = `Rule ${index + 1}`;
  const { action } = rule;
  const style = (change: Partial<StyleSpec>) => {
    if (action.kind === "highlight") {
      onChange({ ...rule, action: { kind: "highlight", style: { ...action.style, ...change } } });
    }
  };
  return (
    <li
      aria-label={label}
      className="flex flex-col gap-1 rounded-lg border border-line bg-surface-2 p-2"
    >
      <div className="flex items-center gap-2">
        <input
          aria-label={`${label} pattern`}
          aria-invalid={problem ? true : undefined}
          aria-describedby={problem ? problemId : undefined}
          value={rule.pattern}
          onChange={(e) => onChange({ ...rule, pattern: e.target.value })}
          className={`${FIELD} flex-1 font-mono`}
          placeholder="ERROR|FATAL"
          spellCheck={false}
        />
        <input
          aria-label={`${label} name`}
          value={rule.name}
          onChange={(e) => onChange({ ...rule, name: e.target.value })}
          className={`${FIELD} w-40`}
          placeholder="Name"
        />
        <button type="button" className={BUTTON} aria-label={`Remove ${label}`} onClick={onRemove}>
          ×
        </button>
      </div>
      {problem && (
        <p id={problemId} role="alert" className="text-xs text-error">
          {problem}
        </p>
      )}
      <div className="flex flex-wrap items-center gap-3 text-xs">
        <select
          aria-label={`${label} action`}
          value={action.kind}
          onChange={(e) => {
            const kind = ACTIONS.find((a) => a.kind === e.target.value)?.kind;
            if (kind)
              onChange({
                ...rule,
                enabled: kind === "send" ? false : rule.enabled,
                action: actionOf(kind, action),
              });
          }}
          className="tm-input w-auto min-h-7 py-0.5 text-xs"
        >
          {ACTIONS.map((a) => (
            <option key={a.kind} value={a.kind}>
              {a.label}
            </option>
          ))}
        </select>
        {action.kind === "highlight" && (
          <>
            <ColourPicker
              label={`${label} text colour`}
              value={action.style.fg}
              onChange={(fg) => style({ fg })}
            >
              Text
            </ColourPicker>
            <ColourPicker
              label={`${label} background`}
              value={action.style.bg}
              onChange={(bg) => style({ bg })}
            >
              Background
            </ColourPicker>
            <label className="flex items-center gap-1">
              <input
                type="checkbox"
                checked={action.style.line === true}
                onChange={(e) => style({ line: e.target.checked })}
              />
              Whole line
            </label>
          </>
        )}
        {action.kind === "send" && (
          <>
            <input
              aria-label={`${label} text to send`}
              value={action.text}
              onChange={(e) => onChange({ ...rule, action: { ...action, text: e.target.value } })}
              className="tm-input min-h-7 min-w-0 flex-1 py-0.5 font-mono text-xs"
              placeholder="yes (never a password: keep those in the vault)"
              spellCheck={false}
            />
            <label className="flex items-center gap-1">
              <input
                type="checkbox"
                checked={action.enter}
                onChange={(e) =>
                  onChange({ ...rule, action: { ...action, enter: e.target.checked } })
                }
              />
              Then Enter
            </label>
          </>
        )}
        <label className="flex items-center gap-1">
          <input
            type="checkbox"
            aria-label={`Enable ${label}`}
            checked={rule.enabled}
            onChange={(e) => onChange({ ...rule, enabled: e.target.checked })}
          />
          On
        </label>
      </div>
    </li>
  );
}

/** A palette colour, an exact one, or none. */
function ColourPicker({
  label,
  value,
  onChange,
  children,
}: {
  label: string;
  value: string | null | undefined;
  onChange: (value: string | null) => void;
  children: string;
}) {
  const custom = typeof value === "string" && value.startsWith("#");
  return (
    <span className="flex items-center gap-1">
      {children}
      <select
        aria-label={label}
        value={custom ? "custom" : (value ?? "")}
        onChange={(e) => {
          const chosen = e.target.value;
          onChange(chosen === "" ? null : chosen === "custom" ? "#ff8800" : chosen);
        }}
        className="tm-input w-auto min-h-7 py-0.5 text-xs"
      >
        <option value="">None</option>
        {PALETTE_NAMES.map((name, index) => (
          <option key={name} value={String(index)}>
            {name}
          </option>
        ))}
        <option value="custom">Exact…</option>
      </select>
      {custom && (
        <input
          type="color"
          aria-label={`${label}, exact`}
          value={value}
          onChange={(e) => onChange(e.target.value)}
          className="h-5 w-8"
        />
      )}
    </span>
  );
}
