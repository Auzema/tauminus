// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

// The fields for one slot's source: this vault, or a password manager.

import { type ReactNode, useId } from "react";

import { Select } from "@/design/Select.tsx";

import type { SecretRefSpec } from "@/ipc/index.ts";

import { Info } from "./Info.tsx";
import { blankReference, MANAGERS, managersFor, type Slot } from "./references.ts";

const FIELD = "tm-input";

/**
 * One slot's source. With "This vault" chosen it shows `children`, the
 * fields that store the secret here; with a manager, that manager's fields.
 */
export function SlotSource({
  label,
  slot,
  reference,
  like,
  onChange,
  children,
}: {
  label: string;
  slot: Slot;
  reference: SecretRefSpec | null | undefined;
  /** Another slot's reference, which a new one may start from. */
  like?: SecretRefSpec | undefined;
  onChange: (next: SecretRefSpec | null) => void;
  children: ReactNode;
}) {
  const id = useId();
  return (
    <fieldset aria-label={`${label} source`} className="tm-keys-slot">
      <div className="tm-keys-field">
        <span id={id}>{`${label} from`}</span>
        <Select
          aria-labelledby={id}
          value={reference?.manager ?? "here"}
          options={[
            { value: "here", label: "This vault" },
            ...managersFor(slot).map(({ value, label: name }) => ({ value, label: name })),
          ]}
          onChange={(value) => {
            const chosen = MANAGERS.find((m) => m.value === value);
            onChange(chosen ? blankReference(chosen.value, like) : null);
          }}
        />
      </div>
      {reference ? <ManagerFields reference={reference} onChange={onChange} /> : children}
    </fieldset>
  );
}

function ManagerFields({
  reference,
  onChange,
}: {
  reference: SecretRefSpec;
  onChange: (next: SecretRefSpec) => void;
}) {
  switch (reference.manager) {
    case "onePassword":
      return (
        <Text
          label="Secret reference"
          value={reference.reference}
          placeholder="op://vault/item/field"
          onChange={(value) => onChange({ ...reference, reference: value })}
          hint="1Password's Copy Secret Reference. Read with `op read` when a host asks for it."
        />
      );
    case "bitwarden":
      return (
        <Text
          label="Item id"
          value={reference.item}
          placeholder="xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx"
          onChange={(value) => onChange({ ...reference, item: value })}
          hint="The item's password, read with `bw get password`. Start Tauminus from a shell where `bw unlock` set BW_SESSION."
        />
      );
    default:
      return (
        <>
          <Text
            label="Vault address"
            value={reference.address}
            placeholder="https://vault.example.com:8200"
            onChange={(value) => onChange({ ...reference, address: value })}
          />
          <Text
            label="KV mount"
            value={reference.mount}
            onChange={(value) => onChange({ ...reference, mount: value })}
          />
          <Text
            label="Secret path"
            value={reference.path}
            placeholder="ssh/deploy"
            onChange={(value) => onChange({ ...reference, path: value })}
          />
          <Text
            label="Field"
            value={reference.field}
            onChange={(value) => onChange({ ...reference, field: value })}
            hint="Read with `vault kv get` and the token `vault login` keeps; that token goes to this address."
          />
        </>
      );
  }
}

function Text({
  label,
  value,
  placeholder,
  onChange,
  hint,
}: {
  label: string;
  value: string;
  placeholder?: string;
  onChange: (value: string) => void;
  /** Shown in the (i) tooltip beside the label. */
  hint?: string;
}) {
  const id = useId();
  // The (i) sits outside the <label>: a label names its first control.
  return (
    <div className="tm-keys-field">
      <span>
        <label htmlFor={id}>{label}</label>
        {hint && <Info label="Where to find it" text={hint} />}
      </span>
      <input
        id={id}
        required
        value={value}
        placeholder={placeholder}
        spellCheck={false}
        autoComplete="off"
        onChange={(e) => onChange(e.target.value)}
        className={FIELD}
      />
    </div>
  );
}
