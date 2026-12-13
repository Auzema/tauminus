// SPDX-FileCopyrightText: 2026 Tauminus contributors
// SPDX-License-Identifier: GPL-3.0-or-later

import { useState, type FormEvent } from "react";
import type { SnippetView } from "@/ipc/index.ts";
import { Button } from "@/design/Button.tsx";
import { ArrowDown, Play } from "@/design/icons.tsx";
import { snippetTitle } from "./snippets-store.ts";

/** A blank variable keeps both Paste and Run disabled until every value is present. */
export function SnippetForm({
  snippet,
  action,
  onApply,
  onCancel,
  disabled,
  pending = false,
}: {
  snippet: SnippetView;
  action: string;
  onApply: (values: Record<string, string>) => void;
  onCancel: () => void;
  disabled: boolean;
  pending?: boolean;
}) {
  const [values, setValues] = useState<Record<string, string>>(() =>
    Object.fromEntries(snippet.variables.map((v) => [v.name, v.default ?? ""])),
  );
  const ready = !disabled && !pending && snippet.variables.every((v) => values[v.name]?.trim());
  const submit = (event: FormEvent) => {
    event.preventDefault();
    if (ready) onApply(values);
  };
  return (
    <form
      aria-label={action + " " + snippetTitle(snippet)}
      onSubmit={submit}
      className="tm-tt-form"
    >
      {snippet.variables.map((v) => (
        <label className="tm-tt-label" key={v.name}>
          {v.name}
          <input
            className="tm-input"
            value={values[v.name] ?? ""}
            required
            disabled={pending}
            onChange={(event) => setValues({ ...values, [v.name]: event.target.value })}
          />
        </label>
      ))}
      <div className="tm-tt-acts">
        <Button size="sm" onClick={onCancel}>
          Cancel
        </Button>
        <Button
          size="sm"
          type="submit"
          variant="primary"
          icon={action === "Paste" ? <ArrowDown /> : <Play />}
          disabled={!ready}
        >
          {action}
        </Button>
      </div>
    </form>
  );
}
